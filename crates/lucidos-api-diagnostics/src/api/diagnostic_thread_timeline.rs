use crate::core::{credentials::stored_oauth_values, oauth_event_content};
use crate::engine::thread_events::ThreadEvent;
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
            "SELECT EXISTS(SELECT 1 FROM events WHERE thread_id = $1 AND id = $2 AND event_type = ANY($3))",
        )
        .bind(context.thread_id)
        .bind(failed_event)
        .bind(ThreadEvent::RUN_FAILURE_EVENT_TYPES)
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
    let secrets = stored_oauth_values(pool).await?;
    rows.reverse();
    let records = rows
        .into_iter()
        .map(|row| {
            let id: Uuid = row.try_get("id")?;
            let ts: DateTime<Utc> = row.try_get("created")?;
            let kind: String = row.try_get("event_type")?;
            let mut payload: Option<Value> = row.try_get("payload")?;
            if let Some(value) = &mut payload {
                oauth_event_content::mask_json(value, &secrets)?;
            }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponseFailureCode {
    SpendCapReached,
    WorktreeTimeout,
    WorktreeFailed,
    GitTimeout,
    GitFailed,
    SandboxUnavailable,
    AgentSpawnFailed,
    AgentExitedStartup,
    AgentExitedMidTurn,
    DatabasePoolTimeout,
    ConfigInvalid,
    RequestTimeout,
}

impl ResponseFailureCode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SpendCapReached => "spend_cap_reached",
            Self::WorktreeTimeout => "worktree_timeout",
            Self::WorktreeFailed => "worktree_failed",
            Self::GitTimeout => "git_timeout",
            Self::GitFailed => "git_failed",
            Self::SandboxUnavailable => "sandbox_unavailable",
            Self::AgentSpawnFailed => "agent_spawn_failed",
            Self::AgentExitedStartup => "agent_exited_startup",
            Self::AgentExitedMidTurn => "agent_exited_mid_turn",
            Self::DatabasePoolTimeout => "database_pool_timeout",
            Self::ConfigInvalid => "config_invalid",
            Self::RequestTimeout => "request_timeout",
        }
    }
}

/// INVARIANT: Return only closed-vocabulary static tokens, never free text,
/// paths, branch names, app IDs, or secrets (ADRs 0717, 0880).
pub(super) fn classify_response_failure(
    fields: &serde_json::Map<String, Value>,
) -> Option<&'static str> {
    if fields.get("spend_cap").is_some_and(|v| !v.is_null()) {
        return Some(ResponseFailureCode::SpendCapReached.as_str());
    }
    let error = fields
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    let is_timeout = error
        .as_deref()
        .is_some_and(|msg| msg.contains("timed out") || msg.contains("timeout"));

    if let Some(msg) = error.as_deref() {
        if msg.contains("worktree") {
            return Some(if is_timeout {
                ResponseFailureCode::WorktreeTimeout.as_str()
            } else {
                ResponseFailureCode::WorktreeFailed.as_str()
            });
        }
        if msg.contains("git ") || msg.contains("sparse-checkout") || msg.contains("read-tree") {
            return Some(if is_timeout {
                ResponseFailureCode::GitTimeout.as_str()
            } else {
                ResponseFailureCode::GitFailed.as_str()
            });
        }
        if msg.contains("sandbox") {
            return Some(ResponseFailureCode::SandboxUnavailable.as_str());
        }
        if msg.contains("pool timed out") || (msg.contains("database") && is_timeout) {
            return Some(ResponseFailureCode::DatabasePoolTimeout.as_str());
        }
        if msg.contains("refusing to spawn")
            || msg.contains("failed to spawn")
            || msg.contains("could not spawn")
            || msg.contains("spawn failed")
        {
            return Some(ResponseFailureCode::AgentSpawnFailed.as_str());
        }
    }

    if let Some(exit) = parse_agent_exit(fields) {
        return Some(match exit.stage {
            crate::engine::thread_events::CodingAgentExitStage::Startup => {
                ResponseFailureCode::AgentExitedStartup.as_str()
            }
            crate::engine::thread_events::CodingAgentExitStage::MidTurn => {
                ResponseFailureCode::AgentExitedMidTurn.as_str()
            }
        });
    }

    if error
        .as_deref()
        .is_some_and(|msg| msg.contains("failed to start the coding agent"))
    {
        return Some(ResponseFailureCode::AgentSpawnFailed.as_str());
    }

    if is_timeout {
        return Some(ResponseFailureCode::RequestTimeout.as_str());
    }
    if error.as_deref().is_some_and(|msg| {
        msg.contains("not configured") || (msg.contains("missing") && msg.contains("config"))
    }) {
        return Some(ResponseFailureCode::ConfigInvalid.as_str());
    }
    None
}

fn parse_agent_exit(
    fields: &serde_json::Map<String, Value>,
) -> Option<crate::engine::thread_events::CodingAgentExit> {
    fields.get("agent_exit").cloned().and_then(|value| {
        serde_json::from_value::<crate::engine::thread_events::CodingAgentExit>(value).ok()
    })
}

pub(super) fn response_failed_fragments(fields: &serde_json::Map<String, Value>) -> Vec<Fragment> {
    let mut parts = Vec::new();
    let provider_code = fields
        .get("provider_error")
        .cloned()
        .and_then(|value| {
            serde_json::from_value::<crate::engine::thread_events::ProviderError>(value).ok()
        })
        .filter(|error| {
            !matches!(
                error.kind(),
                crate::engine::thread_events::ProviderErrorCode::Other(_)
            )
        })
        .map(|error| error.code);

    if let Some(code) = provider_code {
        parts.push(Fragment::Shareable {
            text: format!(" code={code}"),
        });
    } else if let Some(code) = classify_response_failure(fields) {
        parts.push(Fragment::literal(" code="));
        parts.push(Fragment::literal(code));
    }

    if let Some(exit) = parse_agent_exit(fields) {
        let stage = match exit.stage {
            crate::engine::thread_events::CodingAgentExitStage::Startup => "startup",
            crate::engine::thread_events::CodingAgentExitStage::MidTurn => "mid_turn",
        };
        parts.push(Fragment::literal(" exit_stage="));
        parts.push(Fragment::literal(stage));
        if let Some(code) = exit.code {
            parts.push(Fragment::value(&code, format!(" exit_code={code}")));
        }
    }

    if fields.get("spend_cap").is_some_and(|v| !v.is_null()) {
        parts.push(Fragment::literal(" spend_cap=true"));
    }

    parts
}

fn sandbox_mode_str(mode: crate::engine::thread_events::SandboxMode) -> &'static str {
    match mode {
        crate::engine::thread_events::SandboxMode::Enforced => "enforced",
        crate::engine::thread_events::SandboxMode::Inherited => "inherited",
        crate::engine::thread_events::SandboxMode::OwnerOptedOut => "owner-opted-out",
        crate::engine::thread_events::SandboxMode::PermittedOutside => "permitted-outside",
    }
}

fn continuity_kind_str(value: &Value) -> Option<&'static str> {
    match value.get("kind").and_then(Value::as_str)? {
        "first" => Some("first"),
        "resumed" => Some("resumed"),
        "fresh" => Some("fresh"),
        "handoff" => Some("handoff"),
        _ => None,
    }
}

fn known_reasoning_effort(value: &Value) -> Option<&'static str> {
    let raw = value.as_str()?;
    crate::llm::reasoning::EFFORT_LADDER
        .iter()
        .copied()
        .find(|known| *known == raw)
}

fn session_started_fragments(fields: &serde_json::Map<String, Value>) -> Vec<Fragment> {
    let mut parts = Vec::new();
    let kind = fields
        .get("coding_agent_kind")
        .cloned()
        .and_then(|value| {
            serde_json::from_value::<crate::engine::thread_events::CodingAgentKind>(value).ok()
        })
        .unwrap_or_default();
    parts.push(Fragment::literal(" kind="));
    parts.push(Fragment::literal(kind.as_str()));

    if let Some(agent) = fields.get("coding_agent").cloned().and_then(|value| {
        serde_json::from_value::<crate::engine::thread_events::CodingAgent>(value).ok()
    }) {
        parts.push(Fragment::literal(" agent="));
        parts.push(Fragment::literal(agent.as_str()));
    }
    if let Some(sandbox) = fields.get("sandbox").cloned().and_then(|value| {
        serde_json::from_value::<crate::engine::thread_events::SandboxMode>(value).ok()
    }) {
        parts.push(Fragment::literal(" sandbox="));
        parts.push(Fragment::literal(sandbox_mode_str(sandbox)));
    }
    if let Some(continuity) = fields.get("continuity").and_then(continuity_kind_str) {
        parts.push(Fragment::literal(" continuity="));
        parts.push(Fragment::literal(continuity));
    }
    parts
}

fn settings_changed_fragments(fields: &serde_json::Map<String, Value>) -> Vec<Fragment> {
    let mut parts = Vec::new();
    if let Some(agent) = fields
        .get("coding_agent")
        .or_else(|| fields.get("agent"))
        .cloned()
        .and_then(|value| {
            serde_json::from_value::<crate::engine::thread_events::CodingAgent>(value).ok()
        })
    {
        parts.push(Fragment::literal(" agent="));
        parts.push(Fragment::literal(agent.as_str()));
    }
    if let Some(effort) = fields
        .get("reasoning_effort")
        .and_then(known_reasoning_effort)
    {
        parts.push(Fragment::literal(" effort="));
        parts.push(Fragment::literal(effort));
    }
    parts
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
            if ThreadEvent::RUN_FAILURE_EVENT_TYPES.contains(&kind) {
                parts.push(Fragment::literal(" status=failed"));
                parts.extend(response_failed_fragments(fields));
            }
            if kind == "SessionStarted" {
                parts.extend(session_started_fragments(fields));
            }
            if kind == "CodingAgentSettingsChanged" {
                parts.extend(settings_changed_fragments(fields));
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

    #[test]
    fn response_failed_emits_closed_vocabulary_codes_and_exit_metadata() {
        let cases = [
            (
                serde_json::json!({
                    "error": "Failed to create sparse-checkout app worktree: git checkout PRIVATE_BRANCH_MARKER timed out after 30s"
                }),
                vec!["status=failed", "code=worktree_timeout"],
            ),
            (
                serde_json::json!({
                    "error": "Failed to create git worktree for PRIVATE_APP_MARKER",
                    "agent_exit": {"stage": "startup", "code": 1},
                }),
                vec![
                    "status=failed",
                    "code=worktree_failed",
                    "exit_stage=startup",
                    "exit_code=1",
                ],
            ),
            (
                serde_json::json!({
                    "error": "PRIVATE_MID_TURN_CRASH",
                    "agent_exit": {"stage": "mid_turn", "code": 137},
                }),
                vec![
                    "status=failed",
                    "code=agent_exited_mid_turn",
                    "exit_stage=mid_turn",
                    "exit_code=137",
                ],
            ),
            (
                serde_json::json!({
                    "error": "PRIVATE_SPEND_CAP_MSG",
                    "spend_cap": {"scope": "workspace", "reset_at": "PRIVATE_DATE"},
                }),
                vec!["status=failed", "code=spend_cap_reached", "spend_cap=true"],
            ),
            (
                serde_json::json!({
                    "error": "PRIVATE_SANDBOX_PATH sandbox unavailable"
                }),
                vec!["status=failed", "code=sandbox_unavailable"],
            ),
            (
                serde_json::json!({
                    "error": "Failed to start the coding agent: configured binary /Users/me/PRIVATE_DIR/claude does not exist or is not a file"
                }),
                vec!["status=failed", "code=agent_spawn_failed"],
            ),
            (
                serde_json::json!({
                    "error": "Failed to start the coding agent: PRIVATE_STARTUP_ERR",
                    "agent_exit": {"stage": "startup", "code": 1},
                }),
                vec![
                    "status=failed",
                    "code=agent_exited_startup",
                    "exit_stage=startup",
                    "exit_code=1",
                ],
            ),
        ];

        for (payload, expected_tokens) in cases {
            let row = record(Uuid::nil(), Utc::now(), "ResponseFailed", Some(payload), 0);
            let rendered = row.render(Destination::Maintainer);
            for token in expected_tokens {
                assert!(
                    rendered.contains(token),
                    "expected `{token}` in `{rendered}`"
                );
            }
            assert!(
                !rendered.contains("PRIVATE_"),
                "leaked private marker in `{rendered}`"
            );
        }
    }

    #[test]
    fn session_started_and_settings_changed_emit_only_safe_enums() {
        let session = record(
            Uuid::nil(),
            Utc::now(),
            "SessionStarted",
            Some(serde_json::json!({
                "session_id": "PRIVATE_SESSION_ID",
                "branch": "PRIVATE_BRANCH_NAME",
                "coding_agent_kind": "app",
                "coding_agent_folder": "data/apps/PRIVATE_APP_ID",
                "app_id": "PRIVATE_APP_ID",
                "coding_agent": "claude-code",
                "sandbox": "enforced",
                "continuity": {
                    "kind": "handoff",
                    "checkpoint": "PRIVATE_CHECKPOINT",
                    "opening": "narrative",
                    "message": "PRIVATE_HANDOFF_BODY",
                },
            })),
            0,
        );
        let rendered = session.render(Destination::Maintainer);
        for token in [
            "kind=app",
            "agent=claude-code",
            "sandbox=enforced",
            "continuity=handoff",
        ] {
            assert!(
                rendered.contains(token),
                "expected `{token}` in `{rendered}`"
            );
        }
        assert!(
            !rendered.contains("PRIVATE_"),
            "leaked private marker: {rendered}"
        );

        let default_kind = record(
            Uuid::nil(),
            Utc::now(),
            "SessionStarted",
            Some(serde_json::json!({
                "session_id": "PRIVATE_SID",
                "coding_agent": "pi",
            })),
            0,
        );
        let rendered_default = default_kind.render(Destination::Maintainer);
        assert!(rendered_default.contains("kind=lucidos"));
        assert!(rendered_default.contains("agent=pi"));
        assert!(!rendered_default.contains("PRIVATE_"));

        let settings = record(
            Uuid::nil(),
            Utc::now(),
            "CodingAgentSettingsChanged",
            Some(serde_json::json!({
                "model": "PRIVATE_MODEL_MARKER",
                "reasoning_effort": "high",
                "coding_agent": "codex",
                "cc_session_id": "PRIVATE_CC_SID",
                "claude_config_dir": "/Users/me/PRIVATE_DIR",
            })),
            0,
        );
        let rendered_settings = settings.render(Destination::Maintainer);
        assert!(rendered_settings.contains("agent=codex"));
        assert!(rendered_settings.contains("effort=high"));
        assert!(!rendered_settings.contains("PRIVATE_"));

        let unknown_effort = record(
            Uuid::nil(),
            Utc::now(),
            "CodingAgentSettingsChanged",
            Some(serde_json::json!({
                "reasoning_effort": "PRIVATE_EFFORT_MARKER",
                "coding_agent": "claude-code",
            })),
            0,
        );
        let rendered_unknown = unknown_effort.render(Destination::Maintainer);
        assert!(rendered_unknown.contains("agent=claude-code"));
        assert!(!rendered_unknown.contains("effort="));
        assert!(!rendered_unknown.contains("PRIVATE_"));
    }
}
