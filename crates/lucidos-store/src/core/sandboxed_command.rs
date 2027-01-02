//! The command type that every agent-steered spawn goes through.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::sync::Arc;

use lucidos_agent_sandbox::docker;
use tokio::process::{Child, Command};

pub use lucidos_events::core::command_setup::CommandSetup;

/// A command that may run agent-steered code. Only `Sandbox::command` mints
/// one, so a spawn site that takes it cannot skip the sandbox.
///
/// INVARIANT: It hands out no mutable tokio command. A start from one would run
/// the caller's loader variables outside the sandbox.
#[derive(Debug)]
pub struct SandboxedCommand {
    command: Command,
    /// The program that a sandbox starts. `None` for a bare command.
    confined: Option<OsString>,
    private: Option<PrivateDefaults>,
    /// The *Docker relay* socket that stands in for the owner's daemon.
    docker: Option<Arc<Path>>,
}

/// What a coding agent's command gets whatever its caller sets.
#[derive(Debug, Clone)]
struct PrivateDefaults {
    scratch: PathBuf,
    compile_wrapper: Option<PathBuf>,
}

/// What would lead `docker` past the relay.
const OTHER_DOCKER_VARIABLES: [&str; 4] = [
    "DOCKER_CONTEXT",
    "DOCKER_TLS",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CERT_PATH",
];

impl SandboxedCommand {
    pub(super) fn bare(command: Command) -> Self {
        Self {
            command,
            confined: None,
            private: None,
            docker: None,
        }
    }

    pub(super) fn confined(command: Command, program: &OsStr, docker: Option<Arc<Path>>) -> Self {
        Self {
            command,
            confined: Some(program.to_os_string()),
            private: None,
            docker,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(arg);
        self
    }

    pub fn args(&mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> &mut Self {
        self.command.args(args);
        self
    }

    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.command.env(name, value);
        self
    }

    pub fn envs(
        &mut self,
        vars: impl IntoIterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>,
    ) -> &mut Self {
        self.command.envs(vars);
        self
    }

    pub fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.command.env_remove(name);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.command.env_clear();
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.command.current_dir(dir);
        self
    }

    pub fn stdin(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.command.stdin(stdio);
        self
    }

    pub fn stdout(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.command.stdout(stdio);
        self
    }

    pub fn stderr(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.command.stderr(stdio);
        self
    }

    pub fn kill_on_drop(&mut self, kill: bool) -> &mut Self {
        self.command.kill_on_drop(kill);
        self
    }

    #[cfg(unix)]
    pub fn process_group(&mut self, group: i32) -> &mut Self {
        self.command.process_group(group);
        self
    }

    pub fn spawn(&mut self) -> io::Result<Child> {
        self.ready()?.spawn()
    }

    pub fn output(&mut self) -> impl Future<Output = io::Result<Output>> + use<> {
        let started = self.ready().map(|command| command.output());
        async move { started?.await }
    }

    pub fn status(&mut self) -> impl Future<Output = io::Result<ExitStatus>> + use<> {
        let started = self.ready().map(|command| command.status());
        async move { started?.await }
    }

    /// Waits on the calling thread, for a caller outside any runtime.
    pub fn blocking_status(&mut self) -> io::Result<ExitStatus> {
        self.ready()?.as_std_mut().status()
    }

    pub(super) fn private_defaults(&mut self, root: &Path, compile_wrapper: Option<PathBuf>) {
        self.private = Some(PrivateDefaults {
            scratch: root.to_owned(),
            compile_wrapper,
        });
        self.hold_private_defaults();
    }

    fn hold_private_defaults(&mut self) {
        if let Some(held) = &self.private {
            let wrapper = held.compile_wrapper.as_deref();
            apply_private_defaults(&mut self.command, &held.scratch, wrapper);
        }
    }

    fn ready(&mut self) -> io::Result<&mut Command> {
        self.hold_private_defaults();
        if let Some(program) = self.confined.clone() {
            // The sandbox would report it as an ordinary exit.
            if self.is_missing(&program) {
                return Err(io::ErrorKind::NotFound.into());
            }
            self.hold_loader_variables();
        }
        self.point_docker_at_relay();
        Ok(&mut self.command)
    }

    /// INVARIANT: This runs at the start, so no variable of the caller wins over it.
    /// A daemon on another machine is left as the owner set it up. A setup that
    /// cannot be read may name one of this machine.
    fn point_docker_at_relay(&mut self) {
        let Some(relay) = self.docker.clone() else {
            return;
        };
        let own: HashMap<&OsStr, Option<&OsStr>> = self.as_std().get_envs().collect();
        let var = |name: &str| match own.get(OsStr::new(name)) {
            Some(value) => value.map(OsStr::to_os_string),
            None => std::env::var_os(name),
        };
        if let Ok(setup) = lucidos_installs::docker_setup::owner_setup(&var) {
            if docker::daemon_at(&setup.host, None) == docker::OwnerDaemon::Elsewhere {
                return;
            }
        }
        let mut address = OsString::from("unix://");
        address.push(relay.as_os_str());
        self.command.env("DOCKER_HOST", address);
        for name in OTHER_DOCKER_VARIABLES {
            self.command.env_remove(name);
        }
    }

    fn hold_loader_variables(&mut self) {
        let held: Vec<(OsString, OsString, OsString)> = self
            .as_std()
            .get_envs()
            .filter_map(|(name, value)| {
                let held = lucidos_agent_sandbox::held_name(name)?;
                Some((name.to_os_string(), held, value?.to_os_string()))
            })
            .collect();
        for (name, held, value) in held {
            self.command.env_remove(name).env(held, value);
        }
    }

    /// Whether `program` is found nowhere that the start would look.
    fn is_missing(&self, program: &OsStr) -> bool {
        let base = self.as_std().get_current_dir();
        let exists = |path: PathBuf| base.map_or(path.clone(), |base| base.join(&path)).exists();
        if Path::new(program).components().count() != 1 || Path::new(program).is_absolute() {
            return !exists(program.into());
        }
        let own = self.as_std().get_envs().find(|(name, _)| *name == "PATH");
        let path = match own {
            Some((_, value)) => value.map(OsStr::to_os_string),
            None => std::env::var_os("PATH"),
        };
        const DEFAULT: &str = "/bin:/usr/bin";
        !std::env::split_paths(&path.unwrap_or_default())
            .chain(std::env::split_paths(DEFAULT))
            .any(|dir| exists(dir.join(program)))
    }
}

/// Without a `compile_wrapper`, the empty value keeps Cargo's own configuration
/// from naming one.
pub fn apply_private_defaults(
    cmd: &mut impl CommandSetup,
    root: &Path,
    compile_wrapper: Option<&Path>,
) {
    for key in ["TMPDIR", "TEMP", "TMP", "CLAUDE_CODE_TMPDIR"] {
        cmd.env(key, root);
    }
    cmd.env("TMPPREFIX", root.join("zsh"));
    let wrapper = compile_wrapper.map_or(OsStr::new(""), Path::as_os_str);
    cmd.env("RUSTC_WRAPPER", wrapper);
}

/// To read the command as it stands. A start needs a mutable one.
impl std::ops::Deref for SandboxedCommand {
    type Target = Command;

    fn deref(&self) -> &Command {
        &self.command
    }
}

impl CommandSetup for SandboxedCommand {
    fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env(name, value)
    }

    fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.env_remove(name)
    }

    #[cfg(unix)]
    fn process_group(&mut self, group: i32) -> &mut Self {
        self.process_group(group)
    }

    fn as_std(&self) -> &std::process::Command {
        self.command.as_std()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn private_defaults_win_after_user_overrides_and_reach_children() {
        let scratch = tempfile::tempdir().unwrap();
        let mut cmd = SandboxedCommand::bare(Command::new("bash"));
        cmd.private_defaults(scratch.path(), None);
        cmd.env_clear()
            .env("TMPDIR", "/var/tmp")
            .env("RUSTC_WRAPPER", "sccache")
            .env("XDG_CACHE_HOME", "unchanged")
            .env("EXPECTED", scratch.path())
            .arg("-ec")
            .arg(
                r#"
            test "$TMPDIR" = "$EXPECTED"
            test "$TMP" = "$TEMP" && test "$TMP" = "$EXPECTED"
            test "$TMPPREFIX" = "$EXPECTED/zsh"
            test "$CLAUDE_CODE_TMPDIR" = "$EXPECTED"
            test "${RUSTC_WRAPPER-unset}" = ''
            test "$XDG_CACHE_HOME" = unchanged
            python3 - <<'PY'
import os, tempfile
with tempfile.NamedTemporaryFile() as f:
    assert os.path.dirname(f.name) == os.environ['EXPECTED']
PY
            "#,
            );
        assert!(cmd.status().await.unwrap().success());
    }

    #[test]
    fn a_compile_wrapper_wins_over_what_the_caller_sets() {
        let mut cmd = SandboxedCommand::bare(Command::new("true"));
        cmd.private_defaults(Path::new("/scratch"), Some("/server/sccache".into()));
        cmd.env("RUSTC_WRAPPER", "sccache");
        cmd.ready().unwrap();
        let mut vars = cmd.as_std().get_envs();
        let wrapper = vars.find(|(name, _)| *name == "RUSTC_WRAPPER").unwrap();
        assert_eq!(wrapper.1, Some(OsStr::new("/server/sccache")));
    }

    fn confined(program: &str) -> SandboxedCommand {
        SandboxedCommand::confined(Command::new("/bin/true"), program.as_ref(), None)
    }

    #[test]
    fn a_loader_variable_is_held_only_for_a_sandbox() {
        let value = |command: &SandboxedCommand, name: &str| {
            let mut vars = command.as_std().get_envs();
            vars.find(|(key, _)| *key == name)
                .and_then(|(_, value)| value.map(OsStr::to_os_string))
        };
        let mut held = confined("true");
        held.env("LD_PRELOAD", "/x.so").env("PLAIN", "1");
        held.ready().unwrap();
        assert_eq!(value(&held, "LD_PRELOAD"), None);
        assert_eq!(value(&held, "PLAIN"), Some("1".into()));
        let name = lucidos_agent_sandbox::held_name("LD_PRELOAD".as_ref()).unwrap();
        assert_eq!(value(&held, name.to_str().unwrap()), Some("/x.so".into()));

        let mut bare = SandboxedCommand::bare(Command::new("true"));
        bare.env("LD_PRELOAD", "/x.so");
        bare.ready().unwrap();
        assert_eq!(value(&bare, "LD_PRELOAD"), Some("/x.so".into()));
    }

    #[test]
    fn a_missing_program_is_found_out_before_the_start() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool"), "").unwrap();
        let missing = |program: &str, path: Option<&Path>| {
            let mut command = confined(program);
            command.current_dir(dir.path());
            if let Some(path) = path {
                command.env("PATH", path);
            }
            command.ready().is_err()
        };
        assert!(!missing("true", None));
        assert!(
            !missing("true", Some(dir.path())),
            "the default is searched"
        );
        assert!(missing("tool", None));
        assert!(!missing("tool", Some(dir.path())));
        assert!(!missing("./tool", None));
        assert!(missing("./other", None));
        assert!(missing("/nonexistent/tool", None));
    }
}
