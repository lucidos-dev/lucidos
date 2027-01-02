use serde::Deserialize;
use std::io::Read;
use std::path::Path;

use crate::planned::{query_state, PlannedState, OPTION_BOUND_RECIPE};
use crate::workspace::{resolve_from_env, BoxError};

#[derive(Debug, Deserialize)]
struct HookPayload {
    #[serde(default)]
    tool_name: String,
    tool_input: ToolInput,
}

#[derive(Debug, Deserialize)]
struct ToolInput {
    #[serde(default)]
    file_path: String,
}

pub(crate) fn is_gated_tool(name: &str) -> bool {
    matches!(name, "Edit" | "Write")
}

fn plan_skill_available(cwd: &Path) -> bool {
    cwd.join(".claude/skills/implementation-plan/SKILL.md")
        .is_file()
}

pub(crate) fn is_plan_artifact(file_path: &str) -> bool {
    file_path.contains("docs/plans/")
}

fn is_symlink_path(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_symlink(),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            false
        }
        Err(_) => true,
    }
}

fn path_matches_canonical_worktree_handoff(path: &Path, cwd: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Some(file_name) = path.file_name() else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    if file_name != "handoff.md" || parent.file_name() != Some(std::ffi::OsStr::new(".lucidos")) {
        return false;
    }
    let Some(grandparent) = parent.parent() else {
        return false;
    };
    let Ok(canon_cwd) = std::fs::canonicalize(cwd) else {
        return false;
    };
    grandparent == canon_cwd
        || std::fs::canonicalize(grandparent).is_ok_and(|canon_gp| canon_gp == canon_cwd)
}

pub(crate) fn is_handoff_narrative(file_path: &str, cwd: &Path) -> bool {
    let target = Path::new(".lucidos/handoff.md");
    let path = Path::new(file_path);
    let normalized = path.strip_prefix(".").unwrap_or(path);
    let matches_path = normalized == target
        || path == cwd.join(target)
        || path_matches_canonical_worktree_handoff(path, cwd);
    matches_path && !is_symlink_path(&cwd.join(".lucidos")) && !is_symlink_path(&cwd.join(target))
}

const CC_QUESTION_TOOL: &str = "AskUserQuestion";

fn changed_reason() -> String {
    format!(
        "Edit blocked: the plan changed after approval. Restore and commit the approved plan \
         text to reuse the approval. If the plan needs to change, mark the revision and ask for \
         approval. {OPTION_BOUND_RECIPE}"
    )
}

const UNREADABLE_REASON: &str = "Edit blocked: Lucidos could not verify the implementation plan. \
     Check the branch and committed plan file, then retry `lucidos planned state`.";

pub(crate) fn applies(tool_name: &str, file_path: &str, cwd: &Path) -> bool {
    is_gated_tool(tool_name)
        && !file_path.is_empty()
        && !is_plan_artifact(file_path)
        && !is_handoff_narrative(file_path, cwd)
        && plan_skill_available(cwd)
}

pub(crate) fn state_refusal(
    state: &PlannedState,
    file_path: &str,
    question_tool: &str,
) -> Option<String> {
    match state {
        PlannedState::Satisfied => None,
        PlannedState::Proposed => Some(awaiting_approval_reason(file_path, question_tool)),
        PlannedState::Missing => Some(missing_marker_reason(file_path)),
        PlannedState::Changed => Some(changed_reason()),
        PlannedState::Unreadable => Some(UNREADABLE_REASON.to_string()),
    }
}

fn missing_marker_reason(file_path: &str) -> String {
    format!(
        "Edit blocked: this branch has no implementation-plan marker yet. Before editing source, \
         decide: if this is complex work (cross-layer, or any routing / topology / storage / \
         security / migration / process change, ADR- or design-backed, or anything beyond a local \
         bug fix), run the `implementation-plan` skill first — it writes docs/plans/<date>-<slug>.md \
         and records a `proposed` marker for the user to approve. If this is a genuinely local fix, \
         acknowledge it with `lucidos planned mark --simple \"<one-line reason>\"`. ONLY IF NOBODY \
         CAN BE ASKED (an unattended run, such as the nightly security pass) and this is a security \
         fix confined to a few named files with a regression test, take the bounded lane instead: \
         `lucidos planned mark --security-fix \"<finding + the test that proves the fix>\" --files \
         <comma-separated repo-relative paths>`. Apply then refuses the branch if it touches \
         anything outside that list, so anything wider stays gated: write the plan, leave the \
         marker `proposed`, and report that you are blocked on a decision. Then retry your edit to \
         `{path}`.",
        path = file_path,
    )
}

fn awaiting_approval_reason(file_path: &str, question_tool: &str) -> String {
    format!(
        "Edit blocked: the implementation plan on this branch is awaiting the user's approval. \
         Do NOT re-run the `implementation-plan` skill: the plan is already recorded. ASK FOR \
         APPROVAL WITH THE `{question_tool}` TOOL. Put the plan summary on the card's question \
         itself, in short markdown with the ask on its last line: the user never sees a message \
         that also calls a tool. Run the approval checkpoint in the `implementation-plan` skill \
         (§ Asking for approval) and offer the options it prints. {OPTION_BOUND_RECIPE} With no fresh session to offer, \
         that is `Approve` / `Request changes`, a floor: if the plan offers a real fork, that \
         fork takes the second slot and `Request changes` is dropped rather than carried as a \
         third. Approval is a DECISION question, not a post-work confirmation: \
         this very hook is blocking your edits until it is answered, so asking in plain prose \
         leaves the thread idle. Once the user taps an approving option, run `lucidos planned \
         approve` to unblock implementation, then retry your edit to `{path}`. A tapped fork is \
         an approval: revise the plan file to that variant, re-commit, then run `lucidos planned \
         approve`. A fork pick does not re-mark. A typed reply that asks, suggests or questions \
         is a request for changes, not an approval: the engine refuses `lucidos planned approve` \
         until the user taps an approving option or types a plain approval. For changes, revise \
         the plan file under docs/plans/, run `lucidos planned mark --plan <path>` again, \
         re-commit, and ask again: the card carries what changed, and the plan file holds the \
         rest (the marker stays `proposed` until approved).",
        path = file_path,
    )
}

fn deny_envelope(reason: &str) -> String {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
    .to_string()
}

pub(crate) fn run() -> Result<(), BoxError> {
    let mut buf = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
        eprintln!("cc-plan-gate: stdin read failed, allowing: {}", e);
        return Ok(());
    }
    let payload: HookPayload = match serde_json::from_str(&buf) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cc-plan-gate: payload parse failed, allowing: {}", e);
            return Ok(());
        }
    };
    let file_path = &payload.tool_input.file_path;
    let cwd = match std::env::current_dir() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cc-plan-gate: cwd failed, allowing: {}", e);
            return Ok(());
        }
    };
    if !applies(&payload.tool_name, file_path, &cwd) {
        return Ok(());
    }

    let ws = match resolve_from_env() {
        Ok(ws) => ws,
        Err(e) => {
            eprintln!("cc-plan-gate: workspace resolve failed, allowing: {}", e);
            return Ok(());
        }
    };

    match query_state(&ws) {
        Ok(state) => {
            if let Some(reason) = state_refusal(&state, file_path, CC_QUESTION_TOOL) {
                println!("{}", deny_envelope(&reason));
            }
        }
        Err(e) => eprintln!("cc-plan-gate: engine check failed, allowing: {}", e),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn cc_refusal(state: &PlannedState) -> String {
        state_refusal(state, "/tmp/x.rs", CC_QUESTION_TOOL).unwrap()
    }

    #[test]
    fn is_gated_tool_recognises_edit_and_write_only() {
        assert!(is_gated_tool("Edit"));
        assert!(is_gated_tool("Write"));
        assert!(!is_gated_tool("Read"));
        assert!(!is_gated_tool("Bash"));
        assert!(!is_gated_tool(""));
    }

    #[test]
    fn plan_artifact_exempts_docs_plans_writes() {
        assert!(is_plan_artifact(
            "/wt/docs/plans/2026-06-18-enforce-plan.md"
        ));
        assert!(is_plan_artifact("docs/plans/x.md"));
        assert!(!is_plan_artifact("/wt/crates/lucidos-engine/src/lib.rs"));
        assert!(!is_plan_artifact("/wt/docs/adr/0001.md"));
    }

    #[test]
    fn deny_json_uses_documented_envelope_and_names_recovery() {
        let reason = cc_refusal(&PlannedState::Missing);
        let parsed: Value = serde_json::from_str(&deny_envelope(&reason)).expect("valid JSON");
        assert_eq!(parsed["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            parsed["hookSpecificOutput"]["permissionDecisionReason"],
            reason.as_str()
        );
        assert!(
            reason.contains("/tmp/x.rs"),
            "reason must name the file so the retry targets the same path: {reason}"
        );
        assert!(
            reason.contains("implementation-plan"),
            "reason must name the skill: {reason}"
        );
        assert!(
            reason.contains("lucidos planned mark --simple"),
            "reason must offer the local-fix escape: {reason}"
        );
        for needle in [
            "ONLY IF NOBODY CAN BE ASKED",
            "lucidos planned mark --security-fix",
            "--files",
            "blocked on a decision",
        ] {
            assert!(
                reason.contains(needle),
                "reason must name the bounded security-fix lane and its bound \
                 (missing {needle:?}): {reason}"
            );
        }
    }

    #[test]
    fn awaiting_approval_json_directs_to_approve_not_replan() {
        let reason = cc_refusal(&PlannedState::Proposed);
        assert!(
            reason.contains("/tmp/x.rs"),
            "reason must name the file: {reason}"
        );
        assert!(
            reason.contains("lucidos planned approve"),
            "awaiting-approval reason must name the approve command: {reason}"
        );
        assert!(
            reason.contains("approval"),
            "awaiting-approval reason must mention approval: {reason}"
        );
        assert!(
            reason.contains("Do NOT re-run"),
            "awaiting-approval reason must tell the agent not to re-plan: {reason}"
        );
        for needle in [
            "`AskUserQuestion`",
            "`Approve` / `Request changes`",
            "DECISION question",
            "that fork takes the second slot",
            "A tapped fork is an approval",
            "A fork pick does not re-mark",
            "A typed reply that asks, suggests or questions is a request for changes",
            "Put the plan summary on the card's question itself",
        ] {
            assert!(
                reason.contains(needle),
                "awaiting-approval reason must route approval through the question tool \
                 (missing {needle:?}): {reason}"
            );
        }
    }

    #[test]
    fn awaiting_approval_points_at_the_skills_checkpoint() {
        let out = cc_refusal(&PlannedState::Proposed);
        assert!(out.contains("approval checkpoint in the `implementation-plan` skill"));
        assert!(!out.contains("lucidos successor"), "{out}");
    }

    #[test]
    fn both_approval_reasons_name_the_option_bound_recipe() {
        for state in [PlannedState::Proposed, PlannedState::Changed] {
            let reason = cc_refusal(&state);
            assert!(
                reason.contains("option-bound approval recipe"),
                "{state:?}: {reason}"
            );
        }
    }

    #[test]
    fn an_approved_plan_refuses_nothing_and_every_other_state_refuses() {
        assert_eq!(
            state_refusal(&PlannedState::Satisfied, "/tmp/x.rs", CC_QUESTION_TOOL),
            None
        );
        for state in [
            PlannedState::Proposed,
            PlannedState::Missing,
            PlannedState::Changed,
            PlannedState::Unreadable,
        ] {
            assert!(cc_refusal(&state).starts_with("Edit blocked: "));
        }
    }

    #[test]
    fn the_approval_reason_names_the_callers_question_tool() {
        let reason =
            state_refusal(&PlannedState::Proposed, "/tmp/x.rs", "ask_user_question").unwrap();
        assert!(
            reason.contains("WITH THE `ask_user_question` TOOL"),
            "{reason}"
        );
        assert!(!reason.contains(CC_QUESTION_TOOL), "{reason}");
    }

    #[test]
    fn the_gate_applies_to_source_edits_in_a_repo_with_the_plan_skill() {
        let repo = tempfile::tempdir().unwrap();
        assert!(!applies("Edit", "/wt/src/lib.rs", repo.path()));
        let skill = repo.path().join(".claude/skills/implementation-plan");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "").unwrap();
        assert!(applies("Edit", "/wt/src/lib.rs", repo.path()));
        assert!(applies("Write", "/wt/src/lib.rs", repo.path()));
        assert!(!applies("Read", "/wt/src/lib.rs", repo.path()));
        assert!(!applies("Edit", "", repo.path()));
        assert!(!applies("Edit", "/wt/docs/plans/x.md", repo.path()));
        assert!(!applies("Write", ".lucidos/handoff.md", repo.path()));
        assert!(!applies("Write", "./.lucidos/handoff.md", repo.path()));
        let abs_handoff = repo.path().join(".lucidos/handoff.md");
        assert!(!applies(
            "Write",
            abs_handoff.to_str().unwrap(),
            repo.path()
        ));
        let canon_handoff = std::fs::canonicalize(repo.path())
            .unwrap()
            .join(".lucidos/handoff.md");
        assert!(!applies(
            "Write",
            canon_handoff.to_str().unwrap(),
            repo.path()
        ));
        assert!(applies("Write", "sub/.lucidos/handoff.md", repo.path()));
        assert!(applies("Write", "/other/.lucidos/handoff.md", repo.path()));
        assert!(applies("Write", ".lucidos/other.md", repo.path()));
        assert!(applies("Write", ".lucidos/../src/lib.rs", repo.path()));
    }

    #[cfg(unix)]
    #[test]
    fn handoff_exemption_handles_symlinked_worktree_root_and_rejects_target_symlinks() {
        use std::os::unix::fs::symlink;

        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("real-wt");
        let skill = repo.join(".claude/skills/implementation-plan");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "").unwrap();

        let alias = base.path().join("alias-wt");
        symlink(&repo, &alias).unwrap();
        let canon_repo = std::fs::canonicalize(&repo).unwrap();
        let via_alias = alias.join(".lucidos/handoff.md");
        assert!(!applies("Write", via_alias.to_str().unwrap(), &canon_repo));

        std::fs::create_dir_all(repo.join("src")).unwrap();
        let src_file = repo.join("src/lib.rs");
        std::fs::write(&src_file, "").unwrap();
        std::fs::create_dir_all(repo.join(".lucidos")).unwrap();
        symlink(&src_file, repo.join(".lucidos/handoff.md")).unwrap();
        assert!(applies("Write", ".lucidos/handoff.md", &repo));
        assert!(applies(
            "Write",
            repo.join(".lucidos/handoff.md").to_str().unwrap(),
            &repo
        ));

        std::fs::remove_dir_all(repo.join(".lucidos")).unwrap();
        symlink(repo.join("src"), repo.join(".lucidos")).unwrap();
        assert!(applies("Write", ".lucidos/handoff.md", &repo));
    }

    #[test]
    fn parse_hook_payload_extracts_file_path_and_tool_name() {
        let raw = r#"{ "tool_name": "Edit", "tool_input": { "file_path": "/a/b.rs" } }"#;
        let payload: HookPayload = serde_json::from_str(raw).expect("valid payload");
        assert_eq!(payload.tool_name, "Edit");
        assert_eq!(payload.tool_input.file_path, "/a/b.rs");
    }

    #[test]
    fn parse_hook_payload_tolerates_missing_fields() {
        let raw = r#"{ "tool_input": { } }"#;
        let payload: HookPayload = serde_json::from_str(raw).expect("valid payload");
        assert_eq!(payload.tool_name, "");
        assert_eq!(payload.tool_input.file_path, "");
    }
}
