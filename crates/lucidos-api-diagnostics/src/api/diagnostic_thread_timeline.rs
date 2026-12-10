use chrono::{DateTime, Utc};
use lucidos_diagnostic_log::{
    bundle::{Missing, ReportContext},
    snapshot::{ThreadTimeline, MAX_EVENT_PAYLOAD_BYTES, MAX_THREAD_EVENTS},
    writer::Record,
    Fragment, Line,
};
use serde_json::Value;
use sqlx::Row;
use std::{collections::HashSet, sync::LazyLock};
use uuid::Uuid;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub(super) async fn collect(
    pool: &sqlx::PgPool,
    context: ReportContext,
) -> Result<ThreadTimeline, Error> {
    if let Some(failed_event) = context.failed_event_id {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM events WHERE thread_id = $1 AND id = $2 AND event_type = 'ResponseFailed')",
        )
        .bind(context.thread_id)
        .bind(failed_event)
        .fetch_one(pool)
        .await?;
        if !valid {
            return Ok(ThreadTimeline::Missing(Missing::Invalid));
        }
    }
    let mut rows = sqlx::query(
        "SELECT id, created, event_type, character_length(payload::text) AS chars,
           CASE WHEN octet_length(payload::text) <= $3 THEN payload END AS payload
         FROM events WHERE thread_id = $1 ORDER BY created DESC, sequence DESC LIMIT $2",
    )
    .bind(context.thread_id)
    .bind(MAX_THREAD_EVENTS)
    .bind(MAX_EVENT_PAYLOAD_BYTES)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(ThreadTimeline::Missing(Missing::NotPresent));
    }
    rows.reverse();
    let records = rows
        .into_iter()
        .map(|row| {
            let id: Uuid = row.try_get("id")?;
            let ts: DateTime<Utc> = row.try_get("created")?;
            let kind: String = row.try_get("event_type")?;
            let payload: Option<Value> = row.try_get("payload")?;
            let chars: i32 = row.try_get("chars")?;
            Ok(record(id, ts, &kind, payload, chars.max(0) as usize))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(ThreadTimeline::Available(records))
}

pub(super) fn mask_payload_secrets(value: Value) -> Value {
    use lucidos_diagnostic_log::sanitize::sanitize;
    match value {
        Value::String(text) => Value::String(sanitize(&text)),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (sanitize(&key), mask_payload_secrets(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(mask_payload_secrets).collect()),
        other => other,
    }
}

fn record(
    id: Uuid,
    ts: DateTime<Utc>,
    raw_kind: &str,
    payload: Option<Value>,
    chars: usize,
) -> Record {
    static KINDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
        crate::engine::thread_lifecycle::all_persisted_event_types()
            .into_iter()
            .collect()
    });
    let kind = KINDS.get(raw_kind).copied().unwrap_or("Unknown");
    let mut parts = vec![
        Fragment::literal(kind),
        Fragment::value(&id, format!(" {id}")),
    ];
    if let Some(mut data) = payload {
        if let Some(fields) = data.as_object_mut() {
            fields.remove("type");
            if let Some(duration) = fields.get("duration_ms").and_then(Value::as_u64) {
                parts.push(Fragment::value(
                    &duration,
                    format!(" duration_ms={duration}"),
                ));
            }
            if matches!(kind, "ToolResult" | "CodingAgentToolResult") {
                if let Some(success) = fields.get("success").and_then(Value::as_bool) {
                    parts.push(Fragment::literal(if success {
                        " status=ok"
                    } else {
                        " status=failed"
                    }));
                }
            }
            if matches!(
                kind,
                "ToolCalled" | "ToolResult" | "CodingAgentToolCalled" | "CodingAgentToolResult"
            ) {
                if let Some(Value::String(name)) = fields.remove("name") {
                    parts.push(Fragment::literal(" "));
                    let built_in = if matches!(kind, "ToolCalled" | "ToolResult") {
                        crate::llm::tools::is_built_in_tool_name(&name)
                    } else {
                        crate::core::cc_builtin_tool_label(&name, &Value::Null).is_some()
                    };
                    if built_in {
                        parts.push(Fragment::Shareable { text: name });
                    } else {
                        parts.push(Fragment::private_tool_name(&name));
                    }
                }
            }
            if kind == "ResponseFailed" {
                parts.push(Fragment::literal(" status=failed"));
                if let Some(error) = fields.get("provider_error").cloned().and_then(|value| {
                    serde_json::from_value::<crate::engine::thread_events::ProviderError>(value)
                        .ok()
                }) {
                    if !matches!(
                        error.kind(),
                        crate::engine::thread_events::ProviderErrorCode::Other(_)
                    ) {
                        parts.push(Fragment::Shareable {
                            text: format!(" code={}", error.code),
                        });
                    }
                }
            }
        }
        if let Some(fields) = data.as_object() {
            for (key, value) in fields {
                let chars = value
                    .as_str()
                    .map_or_else(|| value.to_string().chars().count(), |s| s.chars().count());
                parts.push(Fragment::literal(" "));
                parts.push(Fragment::Private {
                    text: format!(
                        "{}={}",
                        lucidos_diagnostic_log::sanitize::sanitize(key),
                        mask_payload_secrets(value.clone())
                    ),
                    chars,
                });
            }
        }
    } else {
        parts.extend([
            Fragment::literal(" "),
            Fragment::Private {
                text: "[payload omitted: exceeds snapshot bound]".into(),
                chars,
            },
        ]);
    }
    Record {
        ts: ts.to_rfc3339(),
        pid: 0,
        label: String::new(),
        msg: String::new(),
        line: Some(Line::typed("thread event", parts)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_diagnostic_log::Destination;

    #[test]
    fn thread_payload_keeps_only_allowlisted_metadata_for_maintainer() {
        let secret = "thread-marker-with-\"a-quote";
        lucidos_diagnostic_log::sanitize::register_secret_values([secret.into()]);
        let row = record(
            Uuid::nil(),
            Utc::now(),
            "ToolCalled",
            Some(serde_json::json!({
                "name": "mcp__PRIVATE_TOOL_MARKER",
                "args": {"prompt": "PRIVATE_PROMPT_MARKER", "nested": [secret]},
                "status": "PRIVATE_STATUS_MARKER",
            })),
            0,
        );
        assert!(row.render(Destination::Maintainer).contains("<tool>"));
        assert!(!row.render(Destination::Maintainer).contains("PRIVATE_"));
        let owner = row.render(Destination::Owner);
        assert!(owner.contains("PRIVATE_PROMPT_MARKER"));
        assert!(owner.contains("PRIVATE_TOOL_MARKER"));
        assert!(owner.contains("[REDACTED]"));
        assert!(!owner.contains("thread-marker-with"));
    }

    #[test]
    fn coding_agent_mcp_names_are_private_in_the_rendered_timeline() {
        for kind in ["CodingAgentToolCalled", "CodingAgentToolResult"] {
            let name = "mcp__example_server__example_tool";
            let row = record(
                Uuid::nil(),
                Utc::now(),
                kind,
                Some(serde_json::json!({"name": name})),
                0,
            );
            assert!(!row.render(Destination::Maintainer).contains(name));
            assert!(row.render(Destination::Owner).contains(name));
        }
    }

    #[test]
    fn failure_code_is_shareable_only_when_known() {
        for (code, shareable) in [
            ("rate_limit_exceeded", true),
            ("PRIVATE_PROVIDER_MARKER", false),
        ] {
            let row = record(
                Uuid::nil(),
                Utc::now(),
                "ResponseFailed",
                Some(serde_json::json!({
                    "error": "PRIVATE_ERROR_MARKER",
                    "provider_error": {"code": code, "detail": "PRIVATE_DETAIL_MARKER"},
                })),
                0,
            );
            let rendered = row.render(Destination::Maintainer);
            assert_eq!(rendered.contains(code), shareable);
            assert!(!rendered.contains("PRIVATE_"));
            assert!(rendered.contains("status=failed"));
        }
    }
}
