//! The store's own git: outside the sandbox, with none of the owner's config.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use lucidos_home::programs;
use tokio::process::Command;

use crate::{SourceStore, StoreError};

pub(crate) const QUICK: Duration = Duration::from_secs(30);
pub(crate) const MERGE: Duration = Duration::from_secs(120);
pub(crate) const NETWORK: Duration = Duration::from_secs(120);
/// The first import carries the whole history.
pub(crate) const WHOLE_HISTORY: Duration = Duration::from_secs(900);

/// Where a clean command looks for programs: the system folders, then the
/// inherited `PATH` without any folder an agent can write.
pub(crate) fn search_path() -> OsString {
    let mut path = OsString::from(programs::SYSTEM_FOLDERS);
    path.push(":");
    path.push(programs::fixed_path());
    path
}
const NO_FILE: &str = "/dev/null";

/// Git in the owner's checkout. An agent can write that repository, so an
/// implementation runs every command inside the git sandbox.
#[async_trait::async_trait]
pub trait CheckoutGit: Send + Sync {
    async fn git(
        &self,
        args: &[&str],
        stdin: Option<File>,
        stdout: Option<File>,
        timeout: Duration,
    ) -> Result<Output, String>;
}

/// Git in the checkout for a launch from the owner's terminal, where no sandbox
/// is around.
///
/// INVARIANT: Object, ref and config reads only. With these settings such a
/// command starts no program that the checkout's own files name.
pub struct OfflineCheckout(pub PathBuf);

#[async_trait::async_trait]
impl CheckoutGit for OfflineCheckout {
    async fn git(
        &self,
        args: &[&str],
        stdin: Option<File>,
        stdout: Option<File>,
        timeout: Duration,
    ) -> Result<Output, String> {
        let git = programs::system("git").map_err(|e| format!("git did not start: {e}"))?;
        let mut cmd = Command::from(git);
        cmd.args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(&self.0)
        .env("GIT_NO_LAZY_FETCH", "1")
        // Git before 2.45 ignores that name. An empty list allows no transport.
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(stdin.map_or_else(Stdio::null, Stdio::from))
        .stdout(stdout.map_or_else(Stdio::piped, Stdio::from))
        .stderr(Stdio::piped())
        .kill_on_drop(true);
        let child = cmd.spawn().map_err(|e| format!("git did not start: {e}"))?;
        match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(out) => out.map_err(|e| e.to_string()),
            Err(_) => Err(format!(
                "git {} took more than {}s",
                args.first().unwrap_or(&""),
                timeout.as_secs()
            )),
        }
    }
}

/// How one call differs from a plain local command.
#[derive(Default)]
pub(crate) struct Call<'a> {
    pub(crate) config: &'a [String],
    pub(crate) envs: &'a [(&'a str, OsString)],
    pub(crate) stdin: Option<File>,
    /// Where git runs, for a command that leaves files in its folder.
    pub(crate) dir: Option<&'a Path>,
    pub(crate) timeout: Option<Duration>,
}

impl SourceStore {
    /// A question about commits the store holds, answered outside the sandbox.
    pub async fn read_git(&self, args: &[&str]) -> Result<Output, StoreError> {
        self.git(args).await
    }

    pub(crate) async fn git(&self, args: &[&str]) -> Result<Output, StoreError> {
        self.git_call(args, Call::default()).await
    }

    pub(crate) async fn git_call(
        &self,
        args: &[&str],
        call: Call<'_>,
    ) -> Result<Output, StoreError> {
        let cmd = self.git_command("git", args, &call)?;
        run(cmd, args[0], call.stdin, call.timeout.unwrap_or(QUICK)).await
    }

    /// `git` is a name or a path, refused when an agent can replace it.
    pub(crate) fn git_command(
        &self,
        git: &str,
        args: &[&str],
        call: &Call<'_>,
    ) -> std::io::Result<Command> {
        Ok(self.git_command_from(programs::system(git)?, args, call))
    }

    /// Git as `program`, which the caller has already resolved.
    pub(crate) fn git_command_from(
        &self,
        program: std::process::Command,
        args: &[&str],
        call: &Call<'_>,
    ) -> Command {
        let mut cmd = self.cleaned(program, call.dir.unwrap_or(self.root()));
        cmd.env("GIT_DIR", self.repository());
        for setting in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "gc.autoDetach=false",
            "protocol.allow=never",
        ] {
            cmd.args(["-c", setting]);
        }
        for setting in call.config {
            cmd.args(["-c", setting]);
        }
        cmd.args(args).envs(call.envs.iter().cloned());
        cmd
    }

    /// Trimmed stdout of a command that must succeed.
    pub(crate) async fn git_text(&self, args: &[&str]) -> Result<String, StoreError> {
        text(args[0], self.git(args).await?)
    }

    /// A program with no inherited environment: agents can write the files a
    /// home folder's settings name.
    pub(crate) fn clean_command(&self, program: &str, dir: &Path) -> std::io::Result<Command> {
        Ok(self.cleaned(programs::system(program)?, dir))
    }

    fn cleaned(&self, program: std::process::Command, dir: &Path) -> Command {
        let no_home = self.root().join("no-home");
        let mut cmd = Command::from(program);
        cmd.current_dir(dir)
            .env_clear()
            .env("PATH", search_path())
            .env("HOME", &no_home)
            .env("XDG_CONFIG_HOME", &no_home)
            .env("TMPDIR", self.root().join(crate::SCRATCH_DIR))
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", NO_FILE)
            .env("GIT_CONFIG_GLOBAL", NO_FILE)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    pub(crate) async fn init_repository(
        &self,
        checkout: &dyn CheckoutGit,
    ) -> Result<(), StoreError> {
        let repository = self.repository();
        if !repository.join("HEAD").try_exists()? {
            let format = checkout_text(checkout, &["rev-parse", "--show-object-format"]).await?;
            let format = format!("--object-format={format}");
            let repository = repository.to_string_lossy();
            self.git_text(&["init", "-q", "--bare", "--template=", &format, &repository])
                .await?;
        }
        self.copy_shallow_boundary(checkout).await
    }

    /// INVARIANT: Only at the setup, where the owner confirms the commit. The
    /// checkout's list is agent-writable, and it hides the history behind it.
    async fn copy_shallow_boundary(&self, checkout: &dyn CheckoutGit) -> Result<(), StoreError> {
        let shallow = checkout_text(checkout, &["rev-parse", "--is-shallow-repository"]).await?;
        if shallow != "true" {
            return Ok(());
        }
        let list = checkout_text(
            checkout,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "shallow",
            ],
        )
        .await?;
        let boundary = std::fs::read_to_string(PathBuf::from(list))?;
        if !boundary.lines().all(crate::is_object_id) {
            return Err(StoreError::Mismatch(
                "the checkout's list of shallow commits is not readable".into(),
            ));
        }
        Ok(std::fs::write(self.repository().join("shallow"), boundary)?)
    }

    pub(crate) async fn point_trusted_ref_at(&self, commit: &str) -> Result<(), StoreError> {
        self.git_text(&["update-ref", TRUSTED_REF, commit])
            .await
            .map(drop)
    }
}

/// Keeps the trusted history from git's cleanup, and lets the next import skip it.
pub(crate) const TRUSTED_REF: &str = "refs/lucidos/trusted-main";
pub(crate) const CANDIDATE_REF: &str = "refs/lucidos/candidate";

pub(crate) async fn checkout_text(
    checkout: &dyn CheckoutGit,
    args: &[&str],
) -> Result<String, StoreError> {
    let out = checkout
        .git(args, None, None, QUICK)
        .await
        .map_err(StoreError::Unavailable)?;
    text(args[0], out)
}

pub(crate) fn text(what: &str, out: Output) -> Result<String, StoreError> {
    if !out.status.success() {
        return Err(failed(what, &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn failed(what: &str, out: &Output) -> StoreError {
    StoreError::Unavailable(format!("git {what} failed: {}", stderr(out)))
}

pub(crate) fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_string()
}

pub(crate) async fn run(
    mut cmd: tokio::process::Command,
    what: &str,
    stdin: Option<File>,
    timeout: Duration,
) -> Result<Output, StoreError> {
    cmd.stdin(stdin.map_or_else(Stdio::null, Stdio::from))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(StoreError::Unavailable(format!(
            "{what} did not start: {e}"
        ))),
        Err(_) => Err(StoreError::Unavailable(format!(
            "{what} took more than {}s",
            timeout.as_secs()
        ))),
    }
}
