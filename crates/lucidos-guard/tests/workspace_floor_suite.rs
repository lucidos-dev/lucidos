//! Verdicts of the workspace floor. Each command is parser input: no test runs
//! one.

use lucidos_guard::engine::command_guard::{
    floor_shell_verdict, Catastrophe, WORKSPACE_FLOOR_REASON,
};
use std::path::{Path, PathBuf};

#[path = "workspace_floor_tests/held_values.rs"]
mod held_values;
#[path = "workspace_floor_tests/older_values.rs"]
mod older_values;
#[path = "workspace_floor_tests/operations.rs"]
mod operations;
#[path = "workspace_floor_tests/passed.rs"]
mod passed;
#[path = "workspace_floor_tests/python_targets.rs"]
mod python_targets;
#[path = "workspace_floor_tests/readings.rs"]
mod readings;
#[path = "workspace_floor_tests/rsync.rs"]
mod rsync;
#[path = "workspace_floor_tests/shell_and_python.rs"]
mod shell_and_python;
#[path = "workspace_floor_tests/word_lists.rs"]
mod word_lists;

const PROVEN: Option<Catastrophe> = Some(Catastrophe::Proven(WORKSPACE_FLOOR_REASON));
const UNPROVEN: Option<Catastrophe> = Some(Catastrophe::Unproven(WORKSPACE_FLOOR_REASON));

fn create_workspace(parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    std::fs::create_dir_all(root.join(".lucidos")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    root
}

/// The commands whose verdict in `cwd` differs from `expected`.
fn wrong_verdicts<'a>(
    commands: &[&'a str],
    cwd: &Path,
    expected: Option<Catastrophe>,
) -> Vec<&'a str> {
    commands
        .iter()
        .copied()
        .filter(|command| floor_shell_verdict(command, Some(cwd), &[], None) != expected)
        .collect()
}
