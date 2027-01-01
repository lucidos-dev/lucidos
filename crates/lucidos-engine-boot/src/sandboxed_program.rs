//! `lucidos-engine sandboxed-program <program> <args…>`: a program that an agent
//! can replace, inside the agent sandbox. Lucidos starts it this way for itself,
//! since the engine owns the policy.

use std::ffi::OsString;
use std::path::Path;

use lucidos_engine::core::agent_sandbox::replaceable_program_command;
use lucidos_home::programs;

use crate::login_shell::become_program;

/// Whether `argument` asks for such a program.
pub fn is_asked_by(argument: &str) -> bool {
    argument == programs::SANDBOXED_COMMAND
}

/// Turns this process into the program that `args` name. It returns only when
/// that fails.
pub fn run(args: impl Iterator<Item = OsString>) -> String {
    become_program(programs::SANDBOXED_COMMAND, args, |program| {
        replaceable_program_command(Path::new(program))
    })
}

/// Prepares how this process starts programs of the machine: which binary can
/// confine one, which Docker is the owner's, and how `tailscale` starts.
pub fn prepare() {
    match std::env::current_exe() {
        Ok(engine) => programs::set_engine(engine),
        Err(error) => lucidos_core::log_legacy!(@Engine,
            "[Startup] WARNING: could not find this engine's own file ({error}). Programs that an \
             agent can replace will not start."
        ),
    }
    lucidos_core::lucidos_tailscale::set_starter(programs::unprivileged);
    if let Err(error) = lucidos_installs::docker_setup::saved_or_first() {
        lucidos_core::log_legacy!(@Engine,
            "[Startup] WARNING: could not save which Docker is yours: {error}"
        );
    }
}
