use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
pub(crate) struct AskUserQuestionResponseBody {
    #[serde(default)]
    pub(crate) questions: serde_json::Value,
    pub(crate) answers: serde_json::Value,
    pub(crate) refusal: Option<String>,
    #[serde(default)]
    quiet: bool,
    pub(crate) quiet_note: Option<String>,
}

pub(crate) fn run() -> Result<(), BoxError> {
    println!("{}", output_for(ask()));
    Ok(())
}

fn output_for(asked: Result<(Value, AskUserQuestionResponseBody), BoxError>) -> String {
    asked
        .and_then(|(native, response)| build_hook_output(native, response))
        .unwrap_or_else(|e| {
            build_refusal_output(&card_not_shown_reason("AskUserQuestion", e.as_ref()))
        })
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
    read_question_response(resp)
}

pub(crate) fn read_question_response<R: serde::de::DeserializeOwned>(
    resp: reqwest::blocking::Response,
) -> Result<R, BoxError> {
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

fn ask() -> Result<(Value, AskUserQuestionResponseBody), BoxError> {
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
    let response = post_question(&permission_prompt_client()?, &endpoint, &body)?;
    Ok((body.questions, response))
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

fn single_question_text(batch: &Value) -> Option<&str> {
    let [one] = batch.as_array()?.as_slice() else {
        return None;
    };
    one["question"].as_str()
}

fn build_hook_output(
    questions: Value,
    response: AskUserQuestionResponseBody,
) -> Result<String, BoxError> {
    if let Some(reason) = response.refusal {
        return Ok(build_refusal_output(&reason));
    }
    // Claude Code validates updatedInput again. Echo exactly what it accepted,
    // and move only a resolved card's answer to the native lookup key.
    let mut answers = response.answers;
    if questions != response.questions {
        let mismatch = "expected one native question, one resolved question and its answer";
        let native = single_question_text(&questions).ok_or(mismatch)?;
        let resolved = single_question_text(&response.questions).ok_or(mismatch)?;
        let answer = answers
            .as_object_mut()
            .filter(|map| map.len() == 1)
            .and_then(|map| map.remove(resolved))
            .ok_or(mismatch)?;
        answers = json!({(native): answer});
    }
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
    if response.quiet {
        output["continue"] = Value::Bool(false);
        if let Some(note) = response.quiet_note {
            output["stopReason"] = Value::from(note);
        }
    }
    Ok(output.to_string())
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
            "question": "Q1?\n",
            "header": "h1",
            "multiSelect": false,
            "options": [{"label":"A","description":""}]
        }]);
        let answers = serde_json::json!({"Q1?\n": "A"});
        let parsed = hook(&questions, &questions, &answers);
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

    fn hook(native: &Value, questions: &Value, answers: &Value) -> Value {
        let response =
            serde_json::from_value(json!({"questions":questions, "answers":answers})).unwrap();
        serde_json::from_str(&output_for(Ok((native.clone(), response)))).unwrap()
    }

    #[test]
    fn mismatched_batches_are_denied_without_partial_answers() {
        let native = json!([{"question":"qcard-example"}]);
        let result = hook(
            &native,
            &json!([{"question":"A"},{"question":"B"}]),
            &json!({"A":"Yes"}),
        );
        let hook = &result["hookSpecificOutput"];
        assert_eq!(hook["permissionDecision"], "deny");
        assert!(hook.get("updatedInput").is_none());
        assert!(hook["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("call AskUserQuestion again"));
    }

    fn check_prepared_answer(id: &str, text: &str, answer: &str) {
        let native = json!([{"question": id, "header": "Card", "multiSelect": false,
            "options": [{"label":"A","description":"First"},{"label":"B","description":"Second"}]}]);
        let questions = json!([{"question": text, "options": [
            {"label": "Approve", "emits": {"event_type": "ExampleDecisionRecorded"}},
            {"label": "Later", "quiet": true, "quiet_reply": "Saved."}
        ]}]);
        let answers = json!({(text): answer});
        let output = hook(&native, &questions, &answers);
        let updated = &output["hookSpecificOutput"]["updatedInput"];
        assert_eq!(updated["questions"], native);
        assert_eq!(updated["answers"], json!({(id): answer}));
    }

    #[test]
    fn long_prepared_card_echoes_the_native_id() {
        check_prepared_answer("qcard-1", &"Approve the plan? ".repeat(500), "Approve");
        check_prepared_answer(
            "qcard-example",
            &"x".repeat(2509),
            "Implement in a fresh session",
        );
    }

    #[test]
    fn short_prepared_card_also_echoes_the_exact_native_text() {
        for answer in ["  My reply\nwith details.  ", "A, B", "(canceled)"] {
            check_prepared_answer(" qcard-example\n", &"x".repeat(1900), answer);
        }
    }

    #[test]
    fn permission_request_echoes_the_native_id() {
        check_prepared_answer("permission-request:example", " Allow this? ", "Allow once");
    }

    #[test]
    fn ordinary_batches_keep_duplicate_keys_and_canceled_answers() {
        for (second, answers) in [
            ("Q?", json!({"Q?":"A", "Q? (#2)":"B"})),
            ("Next?", json!({"Q?":"A", "Next?":"(canceled)"})),
        ] {
            let questions = json!([{"question":"Q?"},{"question":second}]);
            let output = hook(&questions, &questions, &answers);
            let updated = &output["hookSpecificOutput"]["updatedInput"];
            assert_eq!(updated["answers"], answers);
            assert_eq!(updated["questions"], questions);
        }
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
    fn an_engine_refusal_denies_the_call() {
        let refused = output_for(Ok((
            json!([]),
            AskUserQuestionResponseBody {
                questions: serde_json::json!([]),
                answers: serde_json::json!({}),
                refusal: Some("Question card not shown.".into()),
                quiet: false,
                quiet_note: None,
            },
        )));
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
        let note = "The engine's quiet note.";
        let questions = json!([{"question":"Q?"}]);
        let quiet = output_for(Ok((
            questions.clone(),
            AskUserQuestionResponseBody {
                questions,
                answers: answers.clone(),
                refusal: None,
                quiet: true,
                quiet_note: Some(note.into()),
            },
        )));
        let parsed: serde_json::Value = serde_json::from_str(&quiet).unwrap();
        assert_eq!(parsed["continue"], false);
        assert_eq!(parsed["stopReason"], note);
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
