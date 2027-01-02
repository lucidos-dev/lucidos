use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cc_bash_guard::{decide_kill, GuardDecision};
use crate::mcp_permission_server::{
    ask_one_question, prompt_permission, PermissionRequestBody, DENIED_BY_USER,
};
use crate::planned::PlannedState;
use crate::workspace::{BoxError, Workspace};

use lucidos_pi_tools::{
    permission_ask, PermissionAsk, PiTool, QUESTION_TOOL, READ_ONLY_REVIEW_ENV,
    SUBMIT_REVIEW_VERDICT_TOOL,
};

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum GateRequest {
    #[serde(rename_all = "camelCase")]
    ToolCall {
        tool: String,
        tool_call_id: String,
        #[serde(default)]
        input: Value,
    },
    #[serde(rename_all = "camelCase")]
    Question {
        tool_call_id: String,
        #[serde(default)]
        input: Value,
    },
    ToolResult {
        text: String,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
enum GateVerdict {
    Allow {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Deny {
        reason: String,
    },
}

impl GateVerdict {
    fn deny(reason: impl Into<String>) -> Self {
        GateVerdict::Deny {
            reason: reason.into(),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct QuestionOutcome {
    text: String,
    is_error: bool,
}

struct PermissionAnswer {
    allowed: bool,
    reason: Option<String>,
}

trait Engine {
    fn plan_state(&self) -> Result<PlannedState, String>;
    fn permission(
        &self,
        tool_call_id: &str,
        ask: &PermissionAsk,
    ) -> Result<PermissionAnswer, String>;
}

struct LiveEngine {
    workspace: Workspace,
    thread_id: String,
}

impl LiveEngine {
    fn from_env() -> Result<Self, BoxError> {
        Ok(Self {
            workspace: crate::workspace::resolve_from_env()?,
            thread_id: std::env::var("LUCIDOS_THREAD_ID")
                .map_err(|_| "LUCIDOS_THREAD_ID is not set")?,
        })
    }
}

impl Engine for LiveEngine {
    fn plan_state(&self) -> Result<PlannedState, String> {
        crate::planned::query_state(&self.workspace).map_err(|e| e.to_string())
    }

    fn permission(
        &self,
        tool_call_id: &str,
        ask: &PermissionAsk,
    ) -> Result<PermissionAnswer, String> {
        let client = crate::http::permission_prompt_client().map_err(|e| e.to_string())?;
        let body = PermissionRequestBody {
            thread_id: &self.thread_id,
            tool_use_id: tool_call_id,
            tool_name: ask.tool_name,
            input: &ask.input,
        };
        let answer = prompt_permission(&client, &self.workspace.base_url(), &body)?;
        Ok(PermissionAnswer {
            allowed: answer.allowed,
            reason: answer.reason,
        })
    }
}

/// INVARIANT: Every way out of this function that is not an explicit allow is a deny.
/// An unknown tool, an unreadable call and an unreachable engine all block.
/// The Claude Code hooks this mirrors fail open instead.
fn decide_tool_call(
    tool: &str,
    tool_call_id: &str,
    input: &Value,
    cwd: &Path,
    engine: &dyn Engine,
    read_only_review: bool,
) -> GateVerdict {
    let Some(tool) = PiTool::parse(tool) else {
        return GateVerdict::deny(format!(
            "Lucidos allows no pi tool named `{tool}` in a Pi session."
        ));
    };
    if matches!(tool, PiTool::SubmitReviewVerdict) && !read_only_review {
        return GateVerdict::deny(format!(
            "`{SUBMIT_REVIEW_VERDICT_TOOL}` is only available in read-only review sessions."
        ));
    }
    let ask = match permission_ask(tool, input, cwd) {
        Ok(Some(ask)) => ask,
        Ok(None) => return GateVerdict::Allow { path: None },
        Err(reason) => return GateVerdict::deny(reason),
    };
    let path = ask
        .path
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());

    match tool {
        PiTool::Bash => {
            let command = ask.input["command"].as_str().unwrap_or_default();
            if let GuardDecision::Block(reason) = decide_kill(command) {
                return GateVerdict::deny(reason);
            }
        }
        PiTool::Edit | PiTool::Write => {
            let file_path = path.as_deref().unwrap_or_default();
            if crate::cc_plan_gate::applies(ask.tool_name, file_path, cwd) {
                let refusal = match engine.plan_state() {
                    Ok(state) => {
                        crate::cc_plan_gate::state_refusal(&state, file_path, QUESTION_TOOL)
                    }
                    Err(cause) => Some(format!(
                        "Edit blocked: Lucidos could not check the implementation plan \
                         ({cause}). Wait a few seconds and retry the edit."
                    )),
                };
                if let Some(reason) = refusal {
                    return GateVerdict::deny(reason);
                }
            }
        }
        PiTool::Read => {
            if ask.path.as_deref().is_some_and(|p| resolves_inside(p, cwd)) {
                return GateVerdict::Allow { path };
            }
        }
        PiTool::AskUserQuestion | PiTool::SubmitReviewVerdict => {}
    }

    match engine.permission(tool_call_id, &ask) {
        Ok(PermissionAnswer { allowed: true, .. }) => GateVerdict::Allow { path },
        Ok(PermissionAnswer { reason, .. }) => {
            GateVerdict::deny(reason.unwrap_or_else(|| DENIED_BY_USER.to_string()))
        }
        Err(cause) => GateVerdict::deny(format!(
            "Lucidos could not check this call's permission ({cause}), so it did not run. \
             Wait a few seconds and retry it."
        )),
    }
}

/// INVARIANT: The folder and the deepest part of the path that exists are both resolved,
/// since a link inside the folder can point outside it. No link sits below a name that
/// does not exist. A path that does not resolve goes to the permission core.
fn resolves_inside(path: &Path, cwd: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let mut existing = path;
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => match existing.parent() {
                Some(parent) => existing = parent,
                None => return false,
            },
            Err(_) => return false,
        }
    }
    match (std::fs::canonicalize(existing), std::fs::canonicalize(cwd)) {
        (Ok(existing), Ok(cwd)) => existing.starts_with(cwd),
        _ => false,
    }
}

fn question_outcome(asked: Result<Value, String>) -> QuestionOutcome {
    match asked {
        Ok(result) => QuestionOutcome {
            text: result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            is_error: result["isError"].as_bool().unwrap_or(false),
        },
        Err(cause) => QuestionOutcome {
            text: cause,
            is_error: true,
        },
    }
}

fn ask_question(tool_call_id: &str, input: &Value) -> Result<Value, String> {
    let engine = LiveEngine::from_env().map_err(|e| e.to_string())?;
    let client = crate::http::permission_prompt_client().map_err(|e| e.to_string())?;
    ask_one_question(
        input,
        tool_call_id,
        &client,
        &engine.workspace.base_url(),
        &engine.thread_id,
    )
}

fn answer(raw: &str) -> String {
    let request = match serde_json::from_str::<GateRequest>(raw) {
        Ok(request) => request,
        Err(e) => {
            return verdict_json(&GateVerdict::deny(format!("gate: unreadable request: {e}")))
        }
    };
    match request {
        GateRequest::ToolCall {
            tool,
            tool_call_id,
            input,
        } => {
            let read_only_review = std::env::var(READ_ONLY_REVIEW_ENV).as_deref() == Ok("1");
            let verdict = match (std::env::current_dir(), LiveEngine::from_env()) {
                (Ok(cwd), Ok(engine)) => decide_tool_call(
                    &tool,
                    &tool_call_id,
                    &input,
                    &cwd,
                    &engine,
                    read_only_review,
                ),
                (Err(e), _) => GateVerdict::deny(format!("gate: no working folder: {e}")),
                (_, Err(e)) => GateVerdict::deny(format!("gate: no engine to ask: {e}")),
            };
            verdict_json(&verdict)
        }
        GateRequest::Question {
            tool_call_id,
            input,
        } => serde_json::to_string(&question_outcome(ask_question(&tool_call_id, &input)))
            .unwrap_or_default(),
        GateRequest::ToolResult { text } => {
            let note = crate::workspace_refusal_hook::other_workspaces().note(&text);
            serde_json::json!({ "note": note }).to_string()
        }
    }
}

fn verdict_json(verdict: &GateVerdict) -> String {
    serde_json::to_string(verdict).unwrap_or_default()
}

pub(crate) fn run() -> Result<(), BoxError> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    println!("{}", answer(&raw));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    struct FakeEngine {
        plan: Result<PlannedState, String>,
        permission: Result<(bool, Option<&'static str>), String>,
        asked: RefCell<Vec<(String, &'static str, Value)>>,
    }

    impl FakeEngine {
        fn allowing() -> Self {
            Self {
                plan: Ok(PlannedState::Satisfied),
                permission: Ok((true, None)),
                asked: RefCell::new(Vec::new()),
            }
        }
    }

    impl Engine for FakeEngine {
        fn plan_state(&self) -> Result<PlannedState, String> {
            self.plan.clone()
        }

        fn permission(
            &self,
            tool_call_id: &str,
            ask: &PermissionAsk,
        ) -> Result<PermissionAnswer, String> {
            self.asked.borrow_mut().push((
                tool_call_id.to_string(),
                ask.tool_name,
                ask.input.clone(),
            ));
            self.permission
                .clone()
                .map(|(allowed, reason)| PermissionAnswer {
                    allowed,
                    reason: reason.map(str::to_string),
                })
        }
    }

    struct Repo {
        dir: tempfile::TempDir,
    }

    impl Repo {
        fn with_plan_skill() -> Self {
            let repo = Self::plain();
            let skill = repo.dir.path().join(".claude/skills/implementation-plan");
            std::fs::create_dir_all(&skill).unwrap();
            std::fs::write(skill.join("SKILL.md"), "").unwrap();
            repo
        }

        fn plain() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn root(&self) -> String {
            self.dir.path().to_string_lossy().into_owned()
        }

        fn path(&self, relative: &str) -> String {
            self.dir
                .path()
                .join(relative)
                .to_string_lossy()
                .into_owned()
        }

        fn decide(&self, tool: &str, input: Value, engine: &FakeEngine) -> GateVerdict {
            decide_tool_call(tool, "call-1", &input, self.dir.path(), engine, false)
        }

        fn decide_review(&self, tool: &str, input: Value, engine: &FakeEngine) -> GateVerdict {
            decide_tool_call(tool, "call-1", &input, self.dir.path(), engine, true)
        }
    }

    fn denied(verdict: GateVerdict) -> String {
        match verdict {
            GateVerdict::Deny { reason } => reason,
            GateVerdict::Allow { .. } => panic!("expected a deny"),
        }
    }

    #[test]
    fn an_unknown_tool_is_refused_and_never_asked_about() {
        let repo = Repo::plain();
        let engine = FakeEngine::allowing();
        for tool in ["grep", "Bash", "powershell", ""] {
            let reason = denied(repo.decide(tool, json!({ "command": "ls" }), &engine));
            assert!(reason.contains("allows no pi tool"), "{reason}");
        }
        assert!(engine.asked.borrow().is_empty());
    }

    #[test]
    fn the_question_tool_is_allowed_without_the_permission_core() {
        let repo = Repo::plain();
        let engine = FakeEngine::allowing();
        let verdict = repo.decide(QUESTION_TOOL, json!({ "question": "Which?" }), &engine);
        assert_eq!(verdict, GateVerdict::Allow { path: None });
        assert!(engine.asked.borrow().is_empty());
    }

    #[test]
    fn the_review_verdict_tool_is_allowed_only_in_read_only_review_sessions() {
        let repo = Repo::plain();
        let engine = FakeEngine::allowing();
        let valid = json!({
            "status": "reviewed",
            "summary": "Clean.",
            "changed_files": ["src/lib.rs"],
            "findings": [],
        });

        let denied_normal = denied(repo.decide(SUBMIT_REVIEW_VERDICT_TOOL, valid.clone(), &engine));
        assert!(
            denied_normal.contains("read-only review"),
            "{denied_normal}"
        );

        let allowed = repo.decide_review(SUBMIT_REVIEW_VERDICT_TOOL, valid, &engine);
        assert_eq!(allowed, GateVerdict::Allow { path: None });

        let denied_bad =
            denied(repo.decide_review(SUBMIT_REVIEW_VERDICT_TOOL, json!("not-an-object"), &engine));
        assert!(denied_bad.contains("JSON object"), "{denied_bad}");
        assert!(engine.asked.borrow().is_empty());
    }

    #[test]
    fn a_bash_call_reaches_the_core_under_the_canonical_command_name() {
        let repo = Repo::plain();
        let engine = FakeEngine::allowing();
        let verdict = repo.decide("bash", json!({ "command": "ls -la" }), &engine);
        assert_eq!(verdict, GateVerdict::Allow { path: None });
        assert_eq!(
            *engine.asked.borrow(),
            [(
                "call-1".to_string(),
                "command_execution",
                json!({ "command": "ls -la", "cwd": repo.root() }),
            )]
        );
    }

    #[test]
    fn a_kill_that_would_catch_other_sessions_never_reaches_the_core() {
        let repo = Repo::plain();
        let engine = FakeEngine::allowing();
        for command in ["pkill -f cargo", "pkill -x pi", "killall claude"] {
            denied(repo.decide("bash", json!({ "command": command }), &engine));
        }
        assert!(engine.asked.borrow().is_empty());
    }

    #[test]
    fn the_claude_code_cd_guard_does_not_bind_pi() {
        let repo = Repo::plain();
        let engine = FakeEngine::allowing();
        let verdict = repo.decide(
            "bash",
            json!({ "command": "cd /tmp/dir && cat > file.html" }),
            &engine,
        );
        assert_eq!(verdict, GateVerdict::Allow { path: None });
    }

    #[test]
    fn an_edit_is_allowed_with_the_path_the_gate_judged() {
        let repo = Repo::with_plan_skill();
        let engine = FakeEngine::allowing();
        let verdict = repo.decide(
            "write",
            json!({ "path": "src/./a.rs", "content": "x" }),
            &engine,
        );
        assert_eq!(
            verdict,
            GateVerdict::Allow {
                path: Some(repo.path("src/a.rs"))
            }
        );
        assert_eq!(engine.asked.borrow()[0].1, "Write");
        assert_eq!(
            engine.asked.borrow()[0].2,
            json!({ "file_path": repo.path("src/a.rs"), "content": "x" })
        );
    }

    #[test]
    fn an_edit_without_an_approved_plan_is_refused_before_the_core() {
        let repo = Repo::with_plan_skill();
        for state in [
            PlannedState::Missing,
            PlannedState::Proposed,
            PlannedState::Changed,
            PlannedState::Unreadable,
        ] {
            let engine = FakeEngine {
                plan: Ok(state),
                ..FakeEngine::allowing()
            };
            let input = json!({ "path": "a.rs", "edits": [{ "oldText": "a", "newText": "b" }] });
            let reason = denied(repo.decide("edit", input, &engine));
            assert!(reason.starts_with("Edit blocked: "), "{reason}");
            assert!(!reason.contains("AskUserQuestion"), "{reason}");
            assert!(engine.asked.borrow().is_empty());
        }
    }

    #[test]
    fn a_plan_check_that_fails_blocks_the_edit() {
        let repo = Repo::with_plan_skill();
        let engine = FakeEngine {
            plan: Err("connection refused".to_string()),
            ..FakeEngine::allowing()
        };
        let reason =
            denied(repo.decide("write", json!({ "path": "a.rs", "content": "x" }), &engine));
        assert!(
            reason.contains("could not check the implementation plan"),
            "{reason}"
        );
        assert!(engine.asked.borrow().is_empty());
    }

    #[test]
    fn a_plan_file_and_a_repo_without_the_skill_skip_the_plan_gate() {
        let unreachable = || FakeEngine {
            plan: Err("must not be asked".to_string()),
            ..FakeEngine::allowing()
        };
        let with_skill = Repo::with_plan_skill();
        let verdict = with_skill.decide(
            "write",
            json!({ "path": "docs/plans/x.md", "content": "x" }),
            &unreachable(),
        );
        assert!(matches!(verdict, GateVerdict::Allow { .. }));

        let plain = Repo::plain();
        let verdict = plain.decide(
            "write",
            json!({ "path": "a.rs", "content": "x" }),
            &unreachable(),
        );
        assert!(matches!(verdict, GateVerdict::Allow { .. }));
    }

    #[test]
    fn a_read_inside_the_working_folder_needs_no_core_and_one_outside_does() {
        let repo = Repo::plain();
        std::fs::create_dir(repo.dir.path().join("src")).unwrap();
        std::fs::write(repo.dir.path().join("src/a.rs"), "").unwrap();
        let engine = FakeEngine::allowing();
        let inside = repo.decide("read", json!({ "path": "src/a.rs" }), &engine);
        assert_eq!(
            inside,
            GateVerdict::Allow {
                path: Some(repo.path("src/a.rs"))
            }
        );
        assert!(engine.asked.borrow().is_empty());

        for outside in ["/etc/hosts", "../sibling/a.rs", "src/../../a.rs"] {
            repo.decide("read", json!({ "path": outside }), &engine);
        }
        let asked = engine.asked.borrow();
        assert_eq!(asked.len(), 3);
        assert!(asked.iter().all(|(_, name, _)| *name == "Read"));
        assert_eq!(asked[0].2, json!({ "file_path": "/etc/hosts" }));
    }

    #[cfg(unix)]
    #[test]
    fn a_read_through_a_link_that_leaves_the_working_folder_asks_the_core() {
        let repo = Repo::plain();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("secret"), "").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), repo.dir.path().join("out")).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join("gone"),
            repo.dir.path().join("dangling"),
        )
        .unwrap();
        let engine = FakeEngine::allowing();

        for path in ["out/secret", "out/missing.rs", "dangling"] {
            repo.decide("read", json!({ "path": path }), &engine);
        }

        let asked = engine.asked.borrow();
        assert_eq!(asked.len(), 3);
        assert_eq!(asked[0].2, json!({ "file_path": repo.path("out/secret") }));
    }

    #[test]
    fn a_read_of_a_missing_file_inside_the_working_folder_needs_no_core() {
        let repo = Repo::plain();
        std::fs::write(repo.dir.path().join("a.rs"), "").unwrap();
        let engine = FakeEngine::allowing();

        for path in ["missing.rs", "no-folder/missing.rs", "a.rs/below-a-file"] {
            let verdict = repo.decide("read", json!({ "path": path }), &engine);
            assert_eq!(
                verdict,
                GateVerdict::Allow {
                    path: Some(repo.path(path))
                },
                "{path}"
            );
        }
        assert!(engine.asked.borrow().is_empty());
    }

    #[test]
    fn a_path_form_pi_would_rewrite_is_refused() {
        let repo = Repo::plain();
        let engine = FakeEngine::allowing();
        for path in ["~/.bashrc", "@a.rs", "file:///etc/hosts", "a\u{00a0}b"] {
            for (tool, input) in [
                ("read", json!({ "path": path })),
                ("write", json!({ "path": path, "content": "x" })),
            ] {
                denied(repo.decide(tool, input, &engine));
            }
        }
        assert!(engine.asked.borrow().is_empty());
    }

    #[test]
    fn a_core_denial_and_a_core_failure_both_block() {
        let repo = Repo::plain();
        let refused = FakeEngine {
            permission: Ok((false, Some("Refused by the command guard: no"))),
            ..FakeEngine::allowing()
        };
        let reason = denied(repo.decide("bash", json!({ "command": "ls" }), &refused));
        assert_eq!(reason, "Refused by the command guard: no");

        let silent = FakeEngine {
            permission: Ok((false, None)),
            ..FakeEngine::allowing()
        };
        let reason = denied(repo.decide("bash", json!({ "command": "ls" }), &silent));
        assert_eq!(reason, DENIED_BY_USER);

        let down = FakeEngine {
            permission: Err("HTTP failed: connection refused".to_string()),
            ..FakeEngine::allowing()
        };
        let reason = denied(repo.decide("bash", json!({ "command": "ls" }), &down));
        assert!(
            reason.contains("could not check this call's permission"),
            "{reason}"
        );
    }

    #[test]
    fn an_unreadable_request_is_a_deny_verdict() {
        for raw in [
            "",
            "not json",
            r#"{"kind":"other"}"#,
            r#"{"kind":"tool_call"}"#,
        ] {
            let verdict: Value = serde_json::from_str(&answer(raw)).unwrap();
            assert_eq!(verdict["decision"], "deny", "{raw}");
            assert!(verdict["reason"].as_str().unwrap().starts_with("gate: "));
        }
    }

    #[test]
    fn a_verdict_writes_the_shape_the_extension_reads() {
        assert_eq!(
            verdict_json(&GateVerdict::Allow { path: None }),
            r#"{"decision":"allow"}"#
        );
        assert_eq!(
            verdict_json(&GateVerdict::Allow {
                path: Some("/a".to_string())
            }),
            r#"{"decision":"allow","path":"/a"}"#
        );
        assert_eq!(
            verdict_json(&GateVerdict::deny("no")),
            r#"{"decision":"deny","reason":"no"}"#
        );
    }

    #[test]
    fn a_question_outcome_carries_the_answer_or_the_error() {
        let answered = question_outcome(Ok(
            json!({ "content": [{ "type": "text", "text": "Blue" }] }),
        ));
        assert_eq!(
            serde_json::to_value(&answered).unwrap(),
            json!({ "text": "Blue", "isError": false })
        );
        let refused = question_outcome(Ok(json!({
            "content": [{ "type": "text", "text": "Card not shown." }],
            "isError": true,
        })));
        assert!(refused.is_error);
        let failed = question_outcome(Err("missing question".to_string()));
        assert_eq!(
            failed,
            QuestionOutcome {
                text: "missing question".to_string(),
                is_error: true
            }
        );
    }

    #[test]
    fn a_request_reads_the_extension_payload() {
        let call: GateRequest = serde_json::from_value(json!({
            "kind": "tool_call",
            "tool": "bash",
            "toolCallId": "call-1",
            "input": { "command": "ls" },
        }))
        .unwrap();
        assert!(matches!(
            call,
            GateRequest::ToolCall { tool, tool_call_id, input }
                if tool == "bash" && tool_call_id == "call-1" && input == json!({ "command": "ls" })
        ));
        let question: GateRequest = serde_json::from_value(json!({
            "kind": "question",
            "toolCallId": "call-2",
            "input": { "question": "Which?" },
        }))
        .unwrap();
        assert!(
            matches!(question, GateRequest::Question { tool_call_id, .. } if tool_call_id == "call-2")
        );
    }
}
