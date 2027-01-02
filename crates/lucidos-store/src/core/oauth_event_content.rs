//! Exact-value masking for publishable event content. Wire fields and event
//! identity are not free-form JSON keys.

use super::{mask_json_strings, redact_secret_bytes, MIN_REDACTABLE_SECRET_LEN};
use serde_json::Value;

pub fn json_has_content(value: &Value) -> bool {
    match value {
        Value::String(text) => text.len() >= MIN_REDACTABLE_SECRET_LEN,
        Value::Array(items) => items.iter().any(json_has_content),
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| key.len() >= MIN_REDACTABLE_SECRET_LEN || json_has_content(value)),
        _ => false,
    }
}

fn invalid_content() -> sqlx::Error {
    sqlx::Error::Protocol(
        "Event content contains an OAuth credential that cannot be safely redacted. Remove it and retry.".into(),
    )
}

/// Returns a replacement only when the complete source text contained a match.
pub fn mask_text(text: &str, secrets: &[String]) -> Result<Option<String>, sqlx::Error> {
    let Some(masked) = redact_secret_bytes(text.as_bytes(), secrets) else {
        return Ok(None);
    };
    let masked = String::from_utf8(masked).expect("redaction preserves UTF-8");
    if matches_secret(&masked, secrets) {
        return Err(invalid_content());
    }
    Ok(Some(masked))
}

fn matches_secret(text: &str, secrets: &[String]) -> bool {
    secrets
        .iter()
        .any(|secret| secret.len() >= MIN_REDACTABLE_SECRET_LEN && text.contains(secret))
}

pub fn mask_json(value: &mut Value, secrets: &[String]) -> Result<bool, sqlx::Error> {
    if secrets.is_empty() {
        return Ok(false);
    }
    let changed = std::cell::Cell::new(false);
    mask_json_strings(value, &|text| {
        redact_secret_bytes(text.as_bytes(), secrets).map(|masked| {
            changed.set(true);
            String::from_utf8(masked).expect("redaction preserves UTF-8")
        })
    });
    // A stored value could itself overlap the replacement marker or a
    // collision suffix. Never report success if that leaves a match behind.
    if changed.get() && contains_secret(value, secrets, true) {
        return Err(invalid_content());
    }
    Ok(changed.get())
}

fn contains_secret(value: &Value, secrets: &[String], check_keys: bool) -> bool {
    let matches = |text: &str| matches_secret(text, secrets);
    match value {
        Value::String(text) => matches(text),
        Value::Array(items) => items
            .iter()
            .any(|item| contains_secret(item, secrets, check_keys)),
        Value::Object(map) => map.iter().any(|(key, item)| {
            (check_keys && matches(key)) || contains_secret(item, secrets, check_keys)
        }),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Identity,
    Text,
    Json,
    Structure,
    Origin,
    Check,
}

/// Top-level fields, never keys in an arbitrary extension map. Fields that
/// carry commands or another typed contract aren't rewritten as if they were
/// display text. Unclassified content must pass the exact-value check.
fn thread_field(event_type: &str, key: &str) -> Field {
    match key {
        "actor" | "origin" => Field::Origin,
        "type"
        | "channel"
        | "mode"
        | "coding_agent"
        | "device_id"
        | "request_event_id"
        | "request_id"
        | "tool_use_id"
        | "parent_tool_use_id"
        | "api_call_id"
        | "request_tool_use_id"
        | "initial_coding_agent"
        | "model"
        | "provider"
        | "reasoning_effort"
        | "task_id"
        | "session_id"
        | "cc_session_id"
        | "cc_thread_id"
        | "trigger_id"
        | "change_id"
        | "repo_id"
        | "checkpoint_id"
        | "voice_session_id"
        | "parent_thread_id"
        | "spawning_event_id"
        | "user_image_hashes"
        | "image_hashes"
        | "images"
        | "hash"
        | "branch"
        | "branch_name"
        | "mime" => Field::Identity,
        "name"
            if matches!(
                event_type,
                "ToolCalled"
                    | "ToolResult"
                    | "CodingAgentToolCalled"
                    | "CodingAgentToolResult"
                    | "ClaudeCodeToolCalled"
                    | "ClaudeCodeToolResult"
            ) =>
        {
            Field::Identity
        }
        "command"
            if matches!(
                event_type,
                "BackgroundBashStarted" | "BackgroundBashCompleted"
            ) =>
        {
            Field::Text
        }
        "reason" if event_type == "LlmCallRetried" => Field::Text,
        "text" | "content" | "stdout" | "stderr" | "description" | "image_description"
        | "error" | "summary" | "result_summary" | "result" | "title" | "child_thread_title"
        | "thread_title" | "prompt" | "message" | "notes" | "document" | "diff" | "queries"
        | "arguments_summary" => Field::Text,
        "args"
            if matches!(
                event_type,
                "ToolCalled" | "CodingAgentToolCalled" | "ClaudeCodeToolCalled"
            ) =>
        {
            Field::Json
        }
        "answer" | "compose" | "sections" | "items" | "question" | "questions" | "options" => {
            Field::Structure
        }
        "kind" | "option_id" | "option_ids" => Field::Identity,
        _ => Field::Check,
    }
}

fn has_text(value: &Value) -> bool {
    match value {
        Value::String(text) => text.len() >= MIN_REDACTABLE_SECRET_LEN,
        Value::Array(items) => items.iter().any(has_text),
        Value::Object(map) => map.values().any(has_text),
        _ => false,
    }
}

fn origin_field(refused: bool, key: &str) -> Field {
    match key {
        "title" | "user_agent" | "label" | "name" | "pairing_label" | "claimed_device_id"
        | "claimed_workspace" => Field::Text,
        "reason" if refused => Field::Text,
        "remote_start" | "verdict" => Field::Origin,
        _ => Field::Identity,
    }
}

fn is_refused_origin(payload: &Value) -> bool {
    payload.get("kind").and_then(Value::as_str) == Some("refused")
}

pub fn mask_origin(payload: &mut Value, secrets: &[String]) -> Result<bool, sqlx::Error> {
    let refused = is_refused_origin(payload);
    mask_fields(payload, secrets, &|key| origin_field(refused, key))
}

/// The persisted actor is engine metadata, not a free-form extension field.
pub fn mask_stored_domain(payload: &mut Value, secrets: &[String]) -> Result<bool, sqlx::Error> {
    let key = crate::engine::event_bus::SystemEvent::ACTOR_KEY;
    let actor = payload.as_object_mut().and_then(|map| map.remove(key));
    let mut changed = mask_json(payload, secrets)?;
    if let Some(mut actor) = actor {
        changed |= mask_origin(&mut actor, secrets)?;
        payload[key] = actor;
    }
    Ok(changed)
}

fn system_field(event_type: &str, key: &str) -> Field {
    match key {
        "actor" | "origin" => Field::Origin,
        "id" | "entry_id" | "app_id" | "workspace_id" | "event_id" | "thread_id"
        | "message_event_id" | "trigger_id" | "event_type" | "device_id" | "repo_id" | "mode"
        | "kind" | "type" | "content_hash" | "image_hashes" | "provider" | "model" | "model_id"
        | "version" | "restart_id" | "check_id" => Field::Identity,
        "text" | "title" | "body" | "message" | "error" | "summary" | "result_summary"
        | "detail" | "search_query" | "wrong_fact" | "correction" | "build_error" | "tail"
        | "description" | "prompt" | "file_context" | "subject" => Field::Text,
        "status" | "phase" | "level" | "source_type" | "branch" => Field::Identity,
        "request" | "compose" | "snapshot" | "restorations"
            if matches!(
                event_type,
                "ThreadQueued" | "OrdinarySubmissionAccepted" | "DraftSubmissionAccepted"
            ) =>
        {
            Field::Structure
        }
        _ => Field::Check,
    }
}

fn fields_have_content(payload: &Value, field: &dyn Fn(&str) -> Field) -> bool {
    match payload {
        Value::Object(map) => map.iter().any(|(key, value)| match field(key) {
            Field::Identity => false,
            Field::Text => has_text(value),
            Field::Json | Field::Check => json_has_content(value),
            Field::Structure => fields_have_content(value, field),
            Field::Origin => {
                let refused = is_refused_origin(value);
                fields_have_content(value, &|key| origin_field(refused, key))
            }
        }),
        Value::Array(items) => items.iter().any(|item| fields_have_content(item, field)),
        Value::String(_) => has_text(payload),
        _ => false,
    }
}

pub const MASK_LOOKUP_FAILURE: &str = "Could not load OAuth redaction values for the model round";

pub fn thread_has_content(event_type: &str, payload: &Value) -> bool {
    // The engine must be able to settle this failure even when masks are unavailable.
    let fixed_failure = crate::engine::thread_events::ThreadEvent::RUN_FAILURE_EVENT_TYPES
        .contains(&event_type)
        && payload.get("error").and_then(Value::as_str) == Some(MASK_LOOKUP_FAILURE);
    fields_have_content(payload, &|key| {
        if fixed_failure && key == "error" {
            Field::Identity
        } else {
            thread_field(event_type, key)
        }
    })
}

fn system_fields<'a>(event_type: &str, payload: &'a Value) -> &'a Value {
    if payload.get("type").and_then(Value::as_str) == Some(event_type) {
        if let Some(data) = payload.get("data") {
            return data;
        }
    }
    payload
}

pub fn system_has_content(event_type: &str, payload: &Value) -> bool {
    fields_have_content(system_fields(event_type, payload), &|key| {
        system_field(event_type, key)
    })
}

/// Redact content without rewriting the envelope or normalizing legacy rows.
/// Live typed emitters additionally check that the result round-trips.
pub fn mask_thread(
    event_type: &str,
    payload: &mut Value,
    secrets: &[String],
) -> Result<bool, sqlx::Error> {
    mask_fields(payload, secrets, &|key| thread_field(event_type, key))
}

/// Sanitize rows from a thread-only query before projecting their content.
pub async fn mask_thread_rows<E: super::events::HasEventPayload>(
    pool: &sqlx::PgPool,
    rows: &mut [E],
) -> Result<(), sqlx::Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let secrets = super::credentials::stored_oauth_values(pool).await?;
    for row in rows {
        let event_type = row.event_type().to_owned();
        mask_public_event(true, &event_type, row.payload_mut(), &secrets)?;
    }
    Ok(())
}

/// Read-only projection. Ingress must not rewrite the stored retry proof.
pub fn mask_public_event(
    has_thread: bool,
    event_type: &str,
    payload: &mut Value,
    secrets: &[String],
) -> Result<bool, sqlx::Error> {
    use crate::engine::{event_bus::SystemEvent, thread_events::ThreadEvent};

    if has_thread && ThreadEvent::is_reserved_type_name(event_type) {
        mask_thread(event_type, payload, secrets)
    } else if SystemEvent::is_reserved_type_name(event_type) {
        mask_fields(system_fields_mut(event_type, payload), secrets, &|key| {
            if event_type == "OrdinarySubmissionAccepted" && key == "intent" {
                Field::Structure
            } else {
                system_field(event_type, key)
            }
        })
    } else {
        mask_stored_domain(payload, secrets)
    }
}

pub fn mask_system(
    event_type: &str,
    payload: &mut Value,
    secrets: &[String],
) -> Result<bool, sqlx::Error> {
    mask_fields(system_fields_mut(event_type, payload), secrets, &|key| {
        system_field(event_type, key)
    })
}

fn system_fields_mut<'a>(event_type: &str, payload: &'a mut Value) -> &'a mut Value {
    if payload.get("type").and_then(Value::as_str) == Some(event_type)
        && payload.get("data").is_some()
    {
        &mut payload["data"]
    } else {
        payload
    }
}

fn mask_fields(
    payload: &mut Value,
    secrets: &[String],
    field: &dyn Fn(&str) -> Field,
) -> Result<bool, sqlx::Error> {
    if secrets.is_empty() {
        return Ok(false);
    }
    let mut changed = false;
    if let Value::Object(map) = payload {
        for (key, value) in map {
            match field(key) {
                Field::Identity => {}
                Field::Json => changed |= mask_json(value, secrets)?,
                Field::Structure => changed |= mask_fields(value, secrets, field)?,
                Field::Origin => changed |= mask_origin(value, secrets)?,
                Field::Text
                    if value.is_string()
                        || value
                            .as_array()
                            .is_some_and(|items| items.iter().all(Value::is_string)) =>
                {
                    changed |= mask_json(value, secrets)?;
                }
                Field::Text | Field::Check if contains_secret(value, secrets, true) => {
                    return Err(invalid_content());
                }
                Field::Text | Field::Check => {}
            }
        }
    } else if let Value::Array(items) = payload {
        for value in items {
            changed |= mask_fields(value, secrets, field)?;
        }
    } else if payload.is_string() {
        changed |= mask_json(payload, secrets)?;
    }
    Ok(changed)
}
