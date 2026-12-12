use serde::{Deserialize, Serialize};
use std::io::Read;

use crate::http::{permission_prompt_client, ConnectRetry, EngineClient};
use crate::workspace::{resolve_from_env, BoxError};
use lucidos_gateway_constants::RESTORE_GENERATION_CHANGED;

#[derive(Debug, Deserialize)]
pub(crate) struct HookPayload {
    pub(crate) session_id: String,
    pub(crate) tool_use_id: String,
    pub(crate) tool_input: ToolInput,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ToolInput {
    pub(crate) questions: serde_json::Value,
}

pub(crate) fn parse_hook_payload(raw: &str) -> Result<HookPayload, BoxError> {
    serde_json::from_str(raw).map_err(Into::into)
}

#[derive(Serialize)]
struct AskUserQuestionRequestBody<'a> {
    thread_id: &'a str,
    tool_use_id: &'a str,
    session_id: &'a str,
    questions: serde_json::Value,
}

#[derive(Deserialize)]
struct AskUserQuestionResponseBody {
    questions: serde_json::Value,
    answers: serde_json::Value,
    #[serde(default)]
    refusal: Option<String>,
    #[serde(default)]
    quiet: bool,
}

pub(crate) const QUIET_ANSWER_NOTE: &str = "The user picked a quiet option: \
    end your turn now. Write no reply and do no further work.";

pub(crate) fn run() -> Result<(), BoxError> {
    println!("{}", output_for(ask()));
    Ok(())
}

fn output_for(asked: Result<AskUserQuestionResponseBody, BoxError>) -> String {
    match asked {
        Ok(AskUserQuestionResponseBody {
            refusal: Some(reason),
            ..
        }) => build_refusal_output(&reason),
        Ok(resp) => build_hook_output(&resp.questions, &resp.answers, resp.quiet),
        Err(e) => build_refusal_output(&card_not_shown_reason("AskUserQuestion", e.as_ref())),
    }
}

#[derive(Debug)]
struct WorkspaceRestored;

impl std::fmt::Display for WorkspaceRestored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(RESTORE_GENERATION_CHANGED)
    }
}

impl std::error::Error for WorkspaceRestored {}

pub(crate) fn card_not_shown_reason(
    tool: &str,
    cause: &(dyn std::error::Error + 'static),
) -> String {
    if cause.is::<WorkspaceRestored>() {
        return format!(
            "The workspace was restored ({cause}), so this question card did not open. \
             End this turn and ask the user to start a fresh turn. \
             Review any retained work before submitting the question again in that turn."
        );
    }
    format!(
        "The question tool failed, and no answer came back ({cause}). \
         Do not ask in prose instead: a question in your reply never reaches the user as a card. \
         Fix what the error names, wait about 30 seconds, then call {tool} again. \
         If the same error comes back twice, stop and tell the user the question tool is failing."
    )
}

pub(crate) fn post_question<R: serde::de::DeserializeOwned>(
    client: &EngineClient,
    endpoint: &str,
    body: &impl Serialize,
) -> Result<R, BoxError> {
    let resp = client
        .post(endpoint)
        .json(body)
        .send_with_connect_retry()
        .map_err(|e| format!("request to the engine failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp
            .text()
            .unwrap_or_else(|e| format!("body unreadable: {e}"));
        if status == reqwest::StatusCode::CONFLICT
            && serde_json::from_str::<serde_json::Value>(&text)
                .is_ok_and(|body| body["reason"].as_str() == Some(RESTORE_GENERATION_CHANGED))
        {
            return Err(WorkspaceRestored.into());
        }
        return Err(format!("engine answered {status}: {}", text.trim()).into());
    }
    resp.json()
        .map_err(|e| format!("engine answer unreadable: {e}").into())
}

fn ask() -> Result<AskUserQuestionResponseBody, BoxError> {
    let workspace = resolve_from_env()?;
    let thread_id = std::env::var("LUCIDOS_THREAD_ID")
        .map_err(|_| "LUCIDOS_THREAD_ID env var required for ask-user-question-hook")?;

    let mut stdin_buf = String::new();
    std::io::stdin().read_to_string(&mut stdin_buf)?;
    let payload = parse_hook_payload(&stdin_buf)?;

    let body = AskUserQuestionRequestBody {
        thread_id: &thread_id,
        tool_use_id: &payload.tool_use_id,
        session_id: &payload.session_id,
        questions: payload.tool_input.questions,
    };

    let endpoint = format!("{}/api/v1/internal/ask-user-question", workspace.base_url());
    post_question(&permission_prompt_client()?, &endpoint, &body)
}

fn build_refusal_output(reason: &str) -> String {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
    .to_string()
}

fn build_hook_output(
    questions: &serde_json::Value,
    answers: &serde_json::Value,
    quiet: bool,
) -> String {
    let mut output = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "allow",
            "updatedInput": {
                "questions": questions,
                "answers": answers,
            }
        }
    });
    if quiet {
        output["continue"] = serde_json::Value::Bool(false);
        output["stopReason"] = serde_json::Value::from(QUIET_ANSWER_NOTE);
    }
    output.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hook_payload_extracts_questions_and_tool_use_id() {
        let raw = r#"{
            "session_id": "sid-1",
            "tool_use_id": "toolu_abc",
            "tool_input": {
                "questions": [{
                    "question": "What is your favorite color?",
                    "header": "Fav color",
                    "multiSelect": false,
                    "options": [
                        {"label": "Red", "description": "warm"},
                        {"label": "Blue", "description": "cool"}
                    ]
                }]
            }
        }"#;
        let parsed = parse_hook_payload(raw).expect("valid payload");
        assert_eq!(parsed.tool_use_id, "toolu_abc");
        assert_eq!(parsed.session_id, "sid-1");
        assert_eq!(
            parsed.tool_input.questions.as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(
            parsed.tool_input.questions[0]["question"],
            "What is your favorite color?"
        );
    }

    #[test]
    fn parse_hook_payload_keeps_every_option_field_for_the_engine() {
        let raw = r#"{
            "session_id": "sid-1",
            "tool_use_id": "toolu_abc",
            "tool_input": {
                "questions": [{
                    "question": "Which one?",
                    "multiSelect": false,
                    "options": [{
                        "label": "Thinner lines",
                        "description": "calmest",
                        "preview": "![Thinner lines](artifacts/thin.png)"
                    }]
                }]
            }
        }"#;
        let parsed = parse_hook_payload(raw).expect("valid payload");
        assert_eq!(
            parsed.tool_input.questions[0]["options"][0]["preview"],
            "![Thinner lines](artifacts/thin.png)"
        );
    }

    #[test]
    fn build_hook_output_echoes_questions_and_includes_answers() {
        let questions = serde_json::json!([{
            "question": "Q1?",
            "header": "h1",
            "multiSelect": false,
            "options": [{"label":"A","description":""}]
        }]);
        let answers = serde_json::json!({"Q1?": "A"});
        let output = build_hook_output(&questions, &answers, false);
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert!(parsed.get("continue").is_none(), "{parsed}");
        assert_eq!(parsed["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "allow");
        assert_eq!(
            parsed["hookSpecificOutput"]["updatedInput"]["questions"],
            questions
        );
        assert_eq!(
            parsed["hookSpecificOutput"]["updatedInput"]["answers"],
            answers
        );
    }

    #[test]
    fn a_failed_request_denies_the_call_instead_of_falling_through() {
        let output = output_for(Err("engine answered 500 Internal Server Error".into()));
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        let hook = &parsed["hookSpecificOutput"];
        assert_eq!(hook["permissionDecision"], "deny");
        let reason = hook["permissionDecisionReason"].as_str().unwrap();
        assert!(reason.contains("500 Internal Server Error"), "{reason}");
        assert!(reason.contains("call AskUserQuestion again"), "{reason}");
        assert!(reason.contains("Do not ask in prose"), "{reason}");
        assert!(reason.contains("same error comes back twice"), "{reason}");
    }

    #[test]
    fn post_question_keeps_the_engine_error_text() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut stream, &mut buf);
            let body = "fill in the question text";
            let _ = write!(
                stream,
                "HTTP/1.1 500 Internal Server Error\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        let err = post_question::<serde_json::Value>(
            &EngineClient::without_generation(reqwest::blocking::Client::new()),
            &format!("http://127.0.0.1:{port}/x"),
            &serde_json::json!({}),
        )
        .expect_err("a 500 is an error")
        .to_string();
        assert!(err.contains("500"), "{err}");
        assert!(err.contains("fill in the question text"), "{err}");
    }

    #[test]
    fn an_answer_allows_the_call_and_an_engine_refusal_denies_it() {
        let answered = output_for(Ok(AskUserQuestionResponseBody {
            questions: serde_json::json!([]),
            answers: serde_json::json!({"Q?": "A"}),
            refusal: None,
            quiet: false,
        }));
        let parsed: serde_json::Value = serde_json::from_str(&answered).unwrap();
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "allow");

        let refused = output_for(Ok(AskUserQuestionResponseBody {
            questions: serde_json::json!([]),
            answers: serde_json::json!({}),
            refusal: Some("Question card not shown.".into()),
            quiet: false,
        }));
        let parsed: serde_json::Value = serde_json::from_str(&refused).unwrap();
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            parsed["hookSpecificOutput"]["permissionDecisionReason"],
            "Question card not shown."
        );
    }

    #[test]
    fn a_quiet_answer_allows_the_call_and_stops_the_turn() {
        let answers = serde_json::json!({"Q?": "Leave it"});
        let quiet = output_for(Ok(AskUserQuestionResponseBody {
            questions: serde_json::json!([]),
            answers: answers.clone(),
            refusal: None,
            quiet: true,
        }));
        let parsed: serde_json::Value = serde_json::from_str(&quiet).unwrap();
        assert_eq!(parsed["continue"], false);
        assert_eq!(parsed["stopReason"], QUIET_ANSWER_NOTE);
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "allow");
        assert_eq!(
            parsed["hookSpecificOutput"]["updatedInput"]["answers"],
            answers
        );
    }

    #[test]
    fn a_refusal_denies_the_call_with_the_reason() {
        let parsed: serde_json::Value =
            serde_json::from_str(&build_refusal_output("Question card not shown.")).unwrap();
        assert_eq!(parsed["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            parsed["hookSpecificOutput"]["permissionDecisionReason"],
            "Question card not shown."
        );
        assert!(parsed["hookSpecificOutput"].get("updatedInput").is_none());
    }
}
