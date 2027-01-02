//! Postgres tools inside the container that runs the database. A source install
//! uses them when an agent can replace every installed one.

use std::io;
use std::process::Command;

use crate::programs;

/// Where Postgres listens inside its container.
const OWN_PORT: u16 = 5432;

/// What a tool in the container takes from the environment of its `docker`.
const PASSED: [&str; 4] = ["PGUSER", "PGPASSWORD", "PGDATABASE", "PGOPTIONS"];

/// Tells an engine which container runs its database. Whoever started that
/// container sets it.
pub const CONTAINER_ENV: &str = "LUCIDOS_DATABASE_CONTAINER";

/// The Postgres server that a client tool is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server<'a> {
    /// The one that Lucidos runs in this container.
    Ours(&'a str),
    /// Any other one. Nothing tells which container it is in, if any.
    Other,
}

/// A Postgres client tool of a source install.
///
/// The container's own tool comes before a later one on `PATH`, which may be
/// too old for the database.
///
/// INVARIANT: No tool that an agent can replace gets the password of a database
/// that Lucidos runs.
pub fn postgres_tool(name: &str, server: Server) -> io::Result<Command> {
    if let Some(container) = holding_tool(name, server) {
        return client_tool(container, name);
    }
    let program = programs::first(name).or_else(|| programs::fixed(name));
    Ok(Command::new(program.unwrap_or_else(|| name.into())))
}

/// The container whose own `name` serves a [`postgres_tool`] call, if one does.
pub fn holding_tool<'a>(name: &str, server: Server<'a>) -> Option<&'a str> {
    match server {
        Server::Ours(container) if programs::first(name).is_none() => Some(container),
        _ => None,
    }
}

/// `tool` in `container`, connected to the Postgres beside it. Set `PGUSER` and
/// the like on the command as for an installed tool.
///
/// INVARIANT: It sees no file of this machine. Dumps go through its standard
/// input and output.
pub fn client_tool(container: &str, tool: &str) -> io::Result<Command> {
    let mut command = programs::docker()?;
    command.args(["exec", "-i", "-e", "PGHOST=127.0.0.1", "-e"]);
    command.arg(format!("PGPORT={OWN_PORT}"));
    for name in PASSED {
        command.args(["-e", name]);
    }
    command.args([container, tool]);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No answer from Docker may turn this into an installed tool.
    #[test]
    fn a_tool_for_our_own_database_runs_in_its_container() {
        let held = |server| holding_tool("lucidos-absent-tool", server);
        assert_eq!(held(Server::Ours("pg")), Some("pg"));
        assert_eq!(held(Server::Other), None);
    }
}
