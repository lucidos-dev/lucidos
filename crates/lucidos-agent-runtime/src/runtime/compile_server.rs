//! The sccache server that sandboxed agents share. The engine starts it, in a
//! sandbox that opens every worktree.
//!
//! INVARIANT: No agent starts it. A server writes the build output of each
//! client and keeps the sandbox it started in. One started by an agent would
//! fail every build outside that agent's worktree.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use lucidos_store::core::agent_sandbox::{
    scratch_parent, AgentSandbox, CompileServerScope, Sandbox, COMPILE_WRAPPER as WRAPPER,
    SANDBOXED_ENV,
};
use lucidos_store::core::subprocess_secrets::withheld_env;
use lucidos_store::core::EnvironmentVariableStore;

use super::spawn_env::{
    find_on_path, port_refused, spawn_below_engine, AGENT_SCCACHE_CACHE_SIZE,
    SANDBOXED_AGENTS_SCCACHE,
};
use crate::engine::managed_binary::lock_named_wait;

const LOCK: &str = "server.lock";
const RECORD: &str = "server.json";
const START_LIMIT: Duration = Duration::from_secs(10);
/// How long the whole step may hold up a session start.
const ENSURE_LIMIT: Duration = Duration::from_secs(40);
/// Long enough for a quiet session, and a server still ends after an uninstall.
const IDLE_SECS: &str = "86400";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Record {
    pid: u32,
    port: u16,
    program: PathBuf,
    scope: CompileServerScope,
}

impl Record {
    fn runs(&self) -> bool {
        super::pty::is_alive(self.pid) && !port_refused(self.port)
    }
}

fn home_dir() -> Option<PathBuf> {
    lucidos_home::path().map(|home| lucidos_home::compile_server_dir_in(&home))
}

/// Whether no server of this module runs. An unreadable record says nothing.
pub(super) fn is_gone() -> bool {
    home_dir().is_none_or(|dir| {
        read_record(&dir).is_ok_and(|record| record.is_none_or(|record| !record.runs()))
    })
}

/// Start the server for a build in `workspace`, unless a fitting one runs. A
/// failure is only logged, since agents then compile without the cache.
pub async fn ensure(pool: &sqlx::PgPool, sandbox: &Sandbox, workspace: &Path) {
    let shared = sandbox.is_enforced() && sandbox.compile_cache() == AgentSandbox::Shared;
    if !shared || std::env::var_os(SANDBOXED_ENV).is_some() {
        return;
    }
    let path = std::env::var_os("PATH");
    let on_path = |name: &str| find_on_path(OsStr::new(name), path.as_deref());
    let (Some(program), Some(_bash)) = (on_path("sccache"), on_path("bash")) else {
        return;
    };
    let (Some(dir), Some(cache_root)) = (home_dir(), crate::paths::user_cache_root()) else {
        return;
    };
    let server = Server {
        dir,
        cache: cache_root.join(SANDBOXED_AGENTS_SCCACHE.dir_name),
        program,
        env: EnvironmentVariableStore::spawn_pairs(pool, "CompileServer").await,
    };
    let (known_to, sandbox) = (workspace.to_path_buf(), sandbox.clone());
    // INVARIANT: The step outlives the limit, so no server runs without a record.
    let started = tokio::spawn(async move {
        let scope = move |known: &_| CompileServerScope::on_this_machine(&known_to, known);
        server.ensure(&sandbox, scope).await
    });
    match tokio::time::timeout(ENSURE_LIMIT, started).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(e))) => crate::log_legacy!("[CompileServer] Not started: {e}"),
        Ok(Err(e)) => crate::log_legacy!("[CompileServer] Not started: {e}"),
        Err(_) => crate::log_legacy!("[CompileServer] Not started in time"),
    }
}

struct Server {
    dir: PathBuf,
    cache: PathBuf,
    program: PathBuf,
    env: Vec<(String, String)>,
}

impl Server {
    /// `scope_with` takes the workspaces an earlier engine recorded.
    async fn ensure(
        &self,
        sandbox: &Sandbox,
        scope_with: impl FnOnce(&BTreeSet<PathBuf>) -> io::Result<CompileServerScope> + Send + 'static,
    ) -> io::Result<()> {
        let dir = self.dir.clone();
        let (_lock, recorded, scope) = blocking(move || {
            let lock = lock_named_wait(&dir, LOCK).map_err(io::Error::other)?;
            let recorded = read_record(&dir)?;
            let known = recorded.as_ref().map(|r| r.scope.all());
            let scope = scope_with(&known.unwrap_or_default())?;
            Ok((lock, recorded, scope))
        })
        .await?;
        if let Some(recorded) = recorded.filter(Record::runs) {
            if recorded.scope == scope && recorded.program == self.program {
                return Ok(());
            }
            self.stop(sandbox, recorded.port).await?;
        }
        if self.stray_uses_the_cache(sandbox).await {
            self.stop(sandbox, SANDBOXED_AGENTS_SCCACHE.port).await?;
        }
        let record = self.start(sandbox, scope).await?;
        crate::log_legacy!(
            "[CompileServer] Started on port {} for {} workspaces",
            record.port,
            record.scope.workspaces.len()
        );
        let (dir, script) = (
            self.dir.clone(),
            wrapper_script(&self.program, record.port, &scratch_parent()?),
        );
        blocking(move || {
            replace(&dir.join(RECORD), &serde_json::to_vec(&record)?, 0o600)?;
            replace(&dir.join(WRAPPER), script.as_bytes(), 0o755)
        })
        .await
    }

    async fn start(&self, sandbox: &Sandbox, scope: CompileServerScope) -> io::Result<Record> {
        // A workspace inside the system temp folder closes that folder to new entries.
        let temp = self.cache.with_extension("tmp");
        for dir in [&self.cache, &temp] {
            std::fs::create_dir_all(dir)?;
        }
        let (outer, given) = (sandbox.clone(), scope.clone());
        let confined = blocking(move || outer.for_compile_server(&given)).await?;
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        let mut cmd = confined.command(&self.program)?;
        for name in withheld_env() {
            cmd.env_remove(name);
        }
        cmd.env("SCCACHE_IDLE_TIMEOUT", IDLE_SECS)
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .env("SCCACHE_START_SERVER", "1")
            .env("SCCACHE_NO_DAEMON", "1")
            .env("SCCACHE_SERVER_PORT", port.to_string())
            .env("SCCACHE_DIR", &self.cache)
            .env("TMPDIR", &temp)
            .env("SCCACHE_CACHE_SIZE", AGENT_SCCACHE_CACHE_SIZE)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_below_engine(&mut cmd)?;
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("the server ended at once"))?;
        let deadline = Instant::now() + START_LIMIT;
        while port_refused(port) {
            if let Some(status) = child.try_wait()? {
                return Err(io::Error::other(format!("the server ended with {status}")));
            }
            if Instant::now() > deadline {
                let _ = child.kill().await;
                return Err(io::Error::other("the server did not answer"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::spawn(async move {
            let ended = child.wait().await;
            crate::log_legacy!("[CompileServer] Ended: {ended:?}");
        });
        Ok(Record {
            pid,
            port,
            program: self.program.clone(),
            scope,
        })
    }

    /// Whether a server on the agents' known port writes this cache, as one of
    /// an older Lucidos does. Another user's server names another folder.
    async fn stray_uses_the_cache(&self, sandbox: &Sandbox) -> bool {
        let port = SANDBOXED_AGENTS_SCCACHE.port;
        if port_refused(port) {
            return false;
        }
        match self
            .ask(sandbox, port, &["--show-stats", "--stats-format", "json"])
            .await
        {
            Ok(stats) => stats.contains(&*self.cache.to_string_lossy()),
            Err(e) => {
                crate::log_legacy!("[CompileServer] Port {port} did not say who it is: {e}");
                false
            }
        }
    }

    /// Clients of a server that ends compile on their own.
    async fn stop(&self, sandbox: &Sandbox, port: u16) -> io::Result<()> {
        let asked = self.ask(sandbox, port, &["--stop-server"]).await;
        let deadline = Instant::now() + START_LIMIT;
        while !port_refused(port) {
            if Instant::now() > deadline {
                return Err(io::Error::other(format!(
                    "the old server on port {port} still runs: {asked:?}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    async fn ask(&self, sandbox: &Sandbox, port: u16, args: &[&str]) -> io::Result<String> {
        let mut cmd = sandbox.command(&self.program)?;
        for name in withheld_env() {
            cmd.env_remove(name);
        }
        cmd.args(args)
            .env("SCCACHE_SERVER_PORT", port.to_string())
            .current_dir("/")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(START_LIMIT, cmd.output())
            .await
            .map_err(io::Error::other)??;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// INVARIANT: With no server there, it runs the compiler itself. The real client
/// would start a server inside the sandbox of its agent.
///
/// The server sees no private scratch. So a build there skips it, and so does a
/// C compiler, which writes its temp files to the client's `TMPDIR`.
fn wrapper_script(program: &Path, port: u16, scratch: &Path) -> String {
    let quoted = |path: &Path| path.display().to_string().replace('\'', r"'\''");
    let (program, scratch) = (quoted(program), quoted(scratch));
    format!(
        "#!/usr/bin/env bash\n\
         scratch='{scratch}' shared=1\n\
         case \"${{1##*/}}\" in rustc | clippy-driver) ;; *) shared= ;; esac\n\
         for word in \"$PWD/\" \"$@\"; do\n    \
             case \"$word\" in *\"$scratch\"/*) shared= ;; esac\n\
         done\n\
         if [ -n \"$shared\" ] && (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null; then\n    \
             SCCACHE_SERVER_PORT={port} exec '{program}' \"$@\"\n\
         fi\n\
         exec \"$@\"\n"
    )
}

fn read_record(dir: &Path) -> io::Result<Option<Record>> {
    match std::fs::read(dir.join(RECORD)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn replace(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    file.persist(path)?;
    Ok(())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

#[cfg(all(test, unix))]
#[path = "compile_server_tests.rs"]
mod tests;
