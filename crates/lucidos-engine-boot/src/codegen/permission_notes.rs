use lucidos_core::engine::thread_events as notes;

use super::{quoted, REGENERATE};

pub(super) fn render() -> String {
    let mut out = String::new();
    out.push_str("// AUTO-GENERATED. Do not edit by hand.\n");
    out.push_str(&format!("// Regenerate: {REGENERATE}\n"));
    out.push_str("//\n");
    out.push_str("// Source of truth: the constant each export names, in\n");
    out.push_str("// crates/lucidos-events/src/engine/thread_events/tool_grant.rs.\n\n");
    for (name, text) in [
        (
            "JUDGE_FAILURE_NOTICE_TITLE",
            notes::JUDGE_FAILURE_NOTICE_TITLE,
        ),
        ("UNSAVED_GRANT_NOTE", notes::UNSAVED_GRANT_NOTE),
        ("SECRET_READ_NOTE", notes::SECRET_READ_NOTE),
        (
            "STANDING_DENY_UNAVAILABLE_NOTE",
            notes::STANDING_DENY_UNAVAILABLE_NOTE,
        ),
        (
            "STANDING_DENY_UNAVAILABLE_SECRET_READ_NOTE",
            notes::STANDING_DENY_UNAVAILABLE_SECRET_READ_NOTE,
        ),
        (
            "UNPROVEN_WORKSPACE_DESTRUCTION_NOTE",
            notes::UNPROVEN_WORKSPACE_DESTRUCTION_NOTE,
        ),
        (
            "UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE",
            notes::UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE,
        ),
        ("MAY_DELETE_NOTE", notes::MAY_DELETE_NOTE),
    ] {
        out.push_str(&format!("export const {name} = {};\n", quoted(text)));
    }
    out
}
