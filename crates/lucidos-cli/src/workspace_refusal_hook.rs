use std::io::Read;

use lucidos_home::write_refusal::{OtherWorkspaces, OTHER_WORKSPACES_ENV};
use serde_json::{json, Value};

use crate::workspace::BoxError;

/// The fields that hold what a tool answered. Its input may quote a refusal.
const RESULT_FIELDS: [&str; 2] = ["tool_response", "error"];

pub(crate) fn other_workspaces() -> OtherWorkspaces {
    OtherWorkspaces::from_env(
        std::env::var_os(OTHER_WORKSPACES_ENV),
        std::env::var_os("LUCIDOS_WORKSPACE").map(Into::into),
    )
}

/// The note for the first string in a structured result that needs one.
fn note_in(others: &OtherWorkspaces, result: &Value) -> Option<&'static str> {
    match result {
        Value::String(text) => others.note(text),
        Value::Array(items) => items.iter().find_map(|item| note_in(others, item)),
        Value::Object(fields) => fields.values().find_map(|field| note_in(others, field)),
        _ => None,
    }
}

fn answer(others: &OtherWorkspaces, raw: &str) -> Option<Value> {
    let payload: Value = serde_json::from_str(raw).ok()?;
    let note = RESULT_FIELDS
        .iter()
        .find_map(|field| note_in(others, &payload[field]))?;
    Some(json!({"hookSpecificOutput": {
        "hookEventName": payload["hook_event_name"],
        "additionalContext": note,
    }}))
}

/// Never fails a tool call: it only adds text to one that already ran.
pub(crate) fn run() -> Result<u8, BoxError> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    if let Some(answer) = answer(&other_workspaces(), &raw) {
        println!("{answer}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_home::write_refusal::OTHER_WORKSPACE_REFUSED;

    const REFUSAL: &str = "rm: cannot remove '/w/other/data': Permission denied";

    fn answered(payload: Value) -> Option<Value> {
        let others = OtherWorkspaces::from_env(Some("/w/other".into()), Some("/w/own".into()));
        answer(&others, &payload.to_string())
    }

    #[test]
    fn each_agents_result_shape_gets_the_text() {
        for (event, field, result) in [
            ("PostToolUseFailure", "error", json!(REFUSAL)),
            (
                "PostToolUse",
                "tool_response",
                json!({"stdout": "", "stderr": REFUSAL}),
            ),
            ("PostToolUse", "tool_response", json!(REFUSAL)),
            (
                "PostToolUse",
                "tool_response",
                json!({"exit": 0, "parts": [{"text": REFUSAL}]}),
            ),
        ] {
            let output = answered(json!({"hook_event_name": event, field: result})).unwrap();
            let output = &output["hookSpecificOutput"];
            assert_eq!(output["hookEventName"], event);
            assert_eq!(output["additionalContext"], OTHER_WORKSPACE_REFUSED);
        }
    }

    #[test]
    fn an_ordinary_result_and_a_quoted_command_stay_silent() {
        for payload in [
            json!({"hook_event_name": "PostToolUse", "tool_response": "ok"}),
            json!({"hook_event_name": "PostToolUse", "tool_response": "ok",
                "tool_input": {"command": REFUSAL}}),
            json!("not an object"),
        ] {
            assert_eq!(answered(payload), None);
        }
    }
}
