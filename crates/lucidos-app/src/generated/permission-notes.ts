// AUTO-GENERATED. Do not edit by hand.
// Regenerate: ./scripts/codegen.sh
//
// Source of truth: the constant each export names, in
// crates/lucidos-events/src/engine/thread_events/tool_grant.rs.

export const JUDGE_FAILURE_NOTICE_TITLE = "Command judge failed — asking you instead";
export const UNSAVED_GRANT_NOTE = "Allowed once. The longer permission could not be saved, so Lucidos will ask again.";
export const SECRET_READ_NOTE = "This reads Lucidos's private files. No grant can cover that, so it can only be allowed once.";
export const STANDING_DENY_UNAVAILABLE_NOTE = "Couldn’t check Always deny rules. Review this command before allowing it once.";
export const STANDING_DENY_UNAVAILABLE_SECRET_READ_NOTE = "Couldn’t check Always deny rules. Review this command before allowing it once. This reads Lucidos’s private files.";
export const UNPROVEN_WORKSPACE_DESTRUCTION_NOTE = "The command guard can’t rule out that this deletes a Lucidos workspace or its database. Review it before allowing it once.";
export const UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE = "The command guard can’t rule out that this deletes a Lucidos workspace or its database, because {concern}. Review it before allowing it once.";
export const MAY_DELETE_NOTE = "It may delete {target}.";
