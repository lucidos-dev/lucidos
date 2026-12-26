//! A judge's clearance of one conservative workspace-floor match.
//!
//! The floor answers `Unproven` when only conservative evidence matched. The
//! floor judge may then clear that one command, and every later floor read for
//! the same request honours the clearance (plan
//! `docs/plans/2026-12-23-judge-clears-unproven-workspace-floor.md`).

use super::{catastrophic_reason_for_modes, Catastrophe};
use crate::llm::tool_names as tn;
use crate::ports::guard::CommandKind;
use std::path::{Path, PathBuf};

/// INVARIANT: Binds the command's language, its raw text and the root, never a
/// tool label. Only the floor judge mints one, and it never clears `Proven`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloorClearance {
    kind: CommandKind,
    command: String,
    root: Option<PathBuf>,
}

impl FloorClearance {
    pub(in crate::engine) fn cleared_by_judge(
        kind: CommandKind,
        command: &str,
        root: Option<&Path>,
    ) -> Self {
        Self {
            kind,
            command: command.to_string(),
            root: root.map(Path::to_path_buf),
        }
    }

    pub(super) fn binds(&self, kind: CommandKind, command: &str, root: Option<&Path>) -> bool {
        self.kind == kind && self.command == command && self.root.as_deref() == root
    }
}

/// The floor's language for a tool: Python only for the Python tools.
pub fn floor_language(tool_name: &str) -> CommandKind {
    match tool_name {
        tn::RUN_PYTHON | tn::RUN_PYTHON_BACKGROUND => CommandKind::Python,
        _ => CommandKind::Shell,
    }
}

/// The workspace floor for `command`, honouring `clearance` for an `Unproven`
/// match it binds.
pub(super) fn floor_verdict(
    kind: CommandKind,
    command: &str,
    root: Option<&Path>,
    clearance: Option<&FloorClearance>,
) -> Option<Catastrophe> {
    match catastrophic_reason_for_modes(command, root, kind == CommandKind::Python) {
        Some(Catastrophe::Unproven(_))
            if clearance.is_some_and(|c| c.binds(kind, command, root)) =>
        {
            None
        }
        found => found,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNPROVEN: &str = "pg_ctl -D \"$DATA\" stop # lucidos_fixture";
    const PROVEN: &str = "rm -rf /";

    #[test]
    fn a_binding_clearance_clears_only_an_unproven_match() {
        let root = Path::new("/tmp/floor-clearance-root");
        assert!(matches!(
            floor_verdict(CommandKind::Shell, UNPROVEN, Some(root), None),
            Some(Catastrophe::Unproven(_))
        ));
        let clearance = FloorClearance::cleared_by_judge(CommandKind::Shell, UNPROVEN, Some(root));
        assert_eq!(
            floor_verdict(CommandKind::Shell, UNPROVEN, Some(root), Some(&clearance)),
            None
        );
    }

    #[test]
    fn a_clearance_for_another_command_language_or_root_does_not_bind() {
        let root = Path::new("/tmp/floor-clearance-root");
        let other = Path::new("/tmp/floor-clearance-other");
        let clearance = FloorClearance::cleared_by_judge(CommandKind::Shell, UNPROVEN, Some(root));
        let changed = format!("{UNPROVEN} ");
        for (kind, command, root) in [
            (CommandKind::Shell, changed.as_str(), Some(root)),
            (CommandKind::Shell, UNPROVEN, Some(other)),
            (CommandKind::Shell, UNPROVEN, None),
        ] {
            assert!(
                floor_verdict(kind, command, root, Some(&clearance)).is_some(),
                "{kind:?} {command} {root:?}"
            );
        }
        assert!(!clearance.binds(CommandKind::Python, UNPROVEN, Some(root)));
    }

    #[test]
    fn a_clearance_never_clears_a_proven_match() {
        let clearance = FloorClearance::cleared_by_judge(CommandKind::Shell, PROVEN, None);
        assert!(matches!(
            floor_verdict(CommandKind::Shell, PROVEN, None, Some(&clearance)),
            Some(Catastrophe::Proven(_))
        ));
    }
}
