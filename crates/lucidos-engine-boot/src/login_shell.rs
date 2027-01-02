//! `lucidos-engine login-shell <shell> <args…>`: the login shell, inside the
//! agent sandbox. The gateway starts it, since the engine owns the policy.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use lucidos_engine::core::agent_sandbox::login_shell_command;
use lucidos_gateway_constants::LOGIN_SHELL_COMMAND;

/// Whether `argument` asks for the login shell.
pub fn is_asked_by(argument: &str) -> bool {
    argument == LOGIN_SHELL_COMMAND
}

/// Turns this process into the login shell that `args` name. It returns only
/// when that fails.
///
/// INVARIANT: The process id stays the same, so the caller's time limit stops
/// the shell and all it started.
pub fn become_shell(args: impl Iterator<Item = OsString>) -> String {
    become_program(LOGIN_SHELL_COMMAND, args, |shell| {
        login_shell_command(Path::new(shell))
    })
}

pub(crate) fn become_program(
    asked: &str,
    mut args: impl Iterator<Item = OsString>,
    confined: impl FnOnce(&OsString) -> std::io::Result<Command>,
) -> String {
    let Some(program) = args.next() else {
        return format!("{asked}: expected a program");
    };
    let error = match confined(&program) {
        Ok(mut command) => command.args(args).exec(),
        Err(error) => error,
    };
    format!("{asked}: could not start {}: {error}", program.display())
}
