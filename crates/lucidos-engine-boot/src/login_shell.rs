//! `lucidos-engine login-shell <shell> <args…>`: the login shell, inside the
//! agent sandbox. The gateway starts it, since the engine owns the policy.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;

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
pub fn become_shell(mut args: impl Iterator<Item = OsString>) -> String {
    let Some(shell) = args.next() else {
        return format!("{LOGIN_SHELL_COMMAND}: expected a shell");
    };
    let error = match login_shell_command(Path::new(&shell)) {
        Ok(mut command) => command.args(args).exec(),
        Err(error) => error,
    };
    format!(
        "{LOGIN_SHELL_COMMAND}: could not start {}: {error}",
        shell.display()
    )
}
