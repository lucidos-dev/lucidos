use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::core::{store, EventRow};
use crate::engine::continuation_reason::AUTO_RESUME_AFTER_SWITCH_REASON;
use crate::{turn_activity_events, turn_terminal_events};

pub const TURN_ENDED_EVENT_TYPES_SQL: &str = "'CodingAgentIdled','ResponseGenerated',\
    'ResponseCanceled','ResponseFailed','SessionEnded','ThreadArchived'";
/// INVARIANT: These session ends keep a branch's turn running.
/// Legacy ends with no reason still close the turn.
pub const SESSION_ENDED_MID_TURN_REASONS_SQL: &str = "'stale_resume','shutdown'";
pub const TURN_PROGRESSION_EVENT_TYPES_SQL: &str = "'SessionStarted','CodingAgentUserMessageSent',\
    'MessageReceived','CodingAgentPromptSent','CodingAgentToolCalled',\
    'CodingAgentTextStreamed','ContinuationStarted'";
#[macro_export]
macro_rules! chat_start_events {
    () => {
        "'MessageReceived','TriggerStarted','ChildThreadCompleted'"
    };
}

pub use crate::chat_start_events;
pub const RESTORE_REQUEST_TYPES_SQL: &str =
    "'MessageReceived','CodingAgentUserMessageSent','TriggerStarted','ChildThreadCompleted'";
const TOOL_TYPES_SQL: &str = "'ToolCalled','ToolResult'";

static TURN_EVENT_TYPES: LazyLock<Vec<&str>> = LazyLock::new(|| {
    [
        TURN_ENDED_EVENT_TYPES_SQL,
        TURN_PROGRESSION_EVENT_TYPES_SQL,
        chat_start_events!(),
        TOOL_TYPES_SQL,
        RESTORE_REQUEST_TYPES_SQL,
        turn_activity_events!(),
        turn_terminal_events!(),
    ]
    .into_iter()
    .flat_map(|list| list.split(',').map(|kind| kind.trim().trim_matches('\'')))
    .collect()
});

#[path = "turn_state_backfill.rs"]
mod backfill;
pub use backfill::{backfill_after_serving, backfill_done, rebuild_locked, try_lock_for_deletion};

static EVENT_FLAGS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        r#"event_type IN ({progression}) AS progressing,
           event_type IN ({ended})
               AND NOT (event_type = 'SessionEnded'
                        AND COALESCE(payload->>'reason', '') IN ({mid_turn})) AS ended,
           event_type = 'SessionStarted' AND NULLIF(payload->>'branch','') IS NOT NULL AS carries_branch,
           (event_type IN ({restore_requests}) OR
            (event_type = 'ContinuationStarted' AND payload->>'reason' IS DISTINCT FROM $4)) AS restore_request,
           event_type IN ({chat_starts}) AS chat_starts,
           event_type IN ({activity}) AS active,
           event_type IN ({terminal}) AS terminal,
           event_type IN ({tools}) AS is_tool"#,
        progression = TURN_PROGRESSION_EVENT_TYPES_SQL,
        ended = TURN_ENDED_EVENT_TYPES_SQL,
        mid_turn = SESSION_ENDED_MID_TURN_REASONS_SQL,
        restore_requests = RESTORE_REQUEST_TYPES_SQL,
        chat_starts = chat_start_events!(),
        activity = turn_activity_events!(),
        terminal = turn_terminal_events!(),
        tools = TOOL_TYPES_SQL,
    )
});

pub fn contributes(event_type: &str) -> bool {
    TURN_EVENT_TYPES.contains(&event_type)
}

pub fn canonical_thread_key(aggregate_id: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(aggregate_id).ok()?;
    (id.to_string() == aggregate_id).then_some(id)
}

#[derive(sqlx::FromRow)]
struct ToolAppend {
    thread_id: Uuid,
    created: DateTime<Utc>,
    latest: DateTime<Utc>,
    payload: serde_json::Value,
}

async fn write_states(
    conn: &mut PgConnection,
    event_id: Uuid,
    sequence: i64,
    aggregate_thread: Option<Uuid>,
) -> Result<Option<ToolAppend>, sqlx::Error> {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        format!(
            r#"
WITH incoming AS (
    SELECT *, $3::uuid AS aggregate_thread,
           {flags}
      FROM events WHERE sequence = $2 AND id = $1
), saved AS (
    INSERT INTO thread_turn_states AS old (
        thread_id, branch, branch_sequence, lifecycle_sequence, lifecycle_running,
        restore_request_sequence, chat_start, chat_activity, chat_terminal,
        fire_id, fire_sequence, terminal_id, terminal_sequence, terminal_created, tool_created
    )
    SELECT key.id,
           CASE WHEN key.by_thread AND e.carries_branch THEN e.payload->>'branch' END,
           CASE WHEN key.by_thread AND e.carries_branch THEN e.sequence END,
           CASE WHEN key.by_thread AND (e.progressing OR e.ended) THEN e.sequence END,
           CASE WHEN key.by_thread AND (e.progressing OR e.ended) THEN e.progressing END,
           CASE WHEN key.by_aggregate AND e.restore_request THEN e.sequence END,
           CASE WHEN key.by_aggregate AND e.aggregate = 'thread' AND e.chat_starts THEN e.created END,
           CASE WHEN key.by_aggregate AND e.aggregate = 'thread' AND e.active THEN e.created END,
           CASE WHEN key.by_aggregate AND e.aggregate = 'thread' AND e.terminal THEN e.created END,
           CASE WHEN key.by_aggregate AND e.event_type = 'TriggerStarted' THEN e.id END,
           CASE WHEN key.by_aggregate AND e.event_type = 'TriggerStarted' THEN e.sequence END,
           CASE WHEN key.by_aggregate AND e.terminal THEN e.id END,
           CASE WHEN key.by_aggregate AND e.terminal THEN e.sequence END,
           CASE WHEN key.by_aggregate AND e.terminal THEN e.created END,
           CASE WHEN key.by_thread AND e.is_tool THEN e.created END
    FROM incoming e
    CROSS JOIN LATERAL (
        SELECT id, COALESCE(id = e.thread_id, false) AS by_thread,
               COALESCE(id = e.aggregate_thread, false) AS by_aggregate
        FROM (SELECT e.thread_id AS id UNION SELECT e.aggregate_thread) ids
        WHERE id IS NOT NULL
    ) key
    ORDER BY key.id
    ON CONFLICT (thread_id) DO UPDATE SET
        branch = CASE WHEN EXCLUDED.branch_sequence > old.branch_sequence OR old.branch_sequence IS NULL
                      THEN EXCLUDED.branch ELSE old.branch END,
        branch_sequence = GREATEST(old.branch_sequence, EXCLUDED.branch_sequence),
        lifecycle_running = CASE WHEN EXCLUDED.lifecycle_sequence > old.lifecycle_sequence OR old.lifecycle_sequence IS NULL
                                 THEN EXCLUDED.lifecycle_running ELSE old.lifecycle_running END,
        lifecycle_sequence = GREATEST(old.lifecycle_sequence, EXCLUDED.lifecycle_sequence),
        restore_request_sequence = GREATEST(old.restore_request_sequence, EXCLUDED.restore_request_sequence),
        chat_start = GREATEST(old.chat_start, EXCLUDED.chat_start),
        chat_activity = GREATEST(old.chat_activity, EXCLUDED.chat_activity),
        chat_terminal = GREATEST(old.chat_terminal, EXCLUDED.chat_terminal),
        fire_id = CASE WHEN EXCLUDED.fire_sequence > old.fire_sequence OR old.fire_sequence IS NULL
                       THEN EXCLUDED.fire_id ELSE old.fire_id END,
        fire_sequence = GREATEST(old.fire_sequence, EXCLUDED.fire_sequence),
        terminal_id = CASE WHEN EXCLUDED.terminal_sequence > old.terminal_sequence OR old.terminal_sequence IS NULL
                           THEN EXCLUDED.terminal_id ELSE old.terminal_id END,
        terminal_created = CASE WHEN EXCLUDED.terminal_sequence > old.terminal_sequence OR old.terminal_sequence IS NULL
                                THEN EXCLUDED.terminal_created ELSE old.terminal_created END,
        terminal_sequence = GREATEST(old.terminal_sequence, EXCLUDED.terminal_sequence),
        tool_created = GREATEST(old.tool_created, EXCLUDED.tool_created)
    RETURNING thread_id, tool_created
)
SELECT e.thread_id, e.created, s.tool_created AS latest,
       jsonb_build_object('name', e.payload->'name', 'tool_called_event_id', e.payload->'tool_called_event_id') AS payload
FROM incoming e JOIN saved s USING (thread_id)
WHERE e.is_tool
"#,
            flags = *EVENT_FLAGS_SQL,
        )
    });
    sqlx::query_as(&SQL)
        .bind(event_id)
        .bind(sequence)
        .bind(aggregate_thread)
        .bind(AUTO_RESUME_AFTER_SWITCH_REASON)
        .fetch_optional(conn)
        .await
}

async fn insert_call(
    conn: &mut PgConnection,
    event_id: Uuid,
    thread_id: Uuid,
    name: &str,
    created: DateTime<Utc>,
    sequence: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO open_tool_calls (event_id, thread_id, name, created, sequence) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event_id)
    .bind(thread_id)
    .bind(name)
    .bind(created)
    .bind(sequence)
    .execute(conn)
    .await?;
    Ok(())
}

async fn rebuild_tool_calls(conn: &mut PgConnection, thread_id: Uuid) -> Result<(), sqlx::Error> {
    let events: Vec<EventRow> = sqlx::query_as(
        "SELECT id, event_type, created, thread_id, sequence, \
         jsonb_build_object('name', payload->'name', 'tool_called_event_id', payload->'tool_called_event_id') AS payload \
         FROM events WHERE thread_id = $1 AND event_type IN ('ToolCalled','ToolResult') \
         ORDER BY created, sequence",
    )
    .bind(thread_id)
    .fetch_all(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM open_tool_calls WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&mut *conn)
        .await?;
    let orphans: std::collections::HashMap<_, _> = store::find_orphan_tool_called_ids(&events)
        .into_iter()
        .collect();
    for event in &events {
        if let Some(name) = orphans.get(&event.id) {
            insert_call(
                conn,
                event.id,
                thread_id,
                name,
                event.created,
                event.sequence.expect("persisted tool event has a sequence"),
            )
            .await?;
        }
    }
    Ok(())
}

pub(super) async fn project(
    conn: &mut PgConnection,
    event_id: Uuid,
    sequence: i64,
    event_type: &str,
    aggregate_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    if !contributes(event_type) {
        return Ok(());
    }
    let aggregate_thread = aggregate_id.and_then(canonical_thread_key);
    let Some(ToolAppend {
        thread_id,
        created,
        latest,
        payload,
    }) = write_states(conn, event_id, sequence, aggregate_thread).await?
    else {
        return Ok(());
    };
    // INVARIANT: The old pairing walks by created, then sequence.
    if created < latest {
        return rebuild_tool_calls(conn, thread_id).await;
    }

    let name = payload.get("name").and_then(serde_json::Value::as_str);
    if event_type == "ToolCalled" {
        return insert_call(
            conn,
            event_id,
            thread_id,
            name.unwrap_or("unknown"),
            created,
            sequence,
        )
        .await;
    }
    if let Some(id) = store::tool_called_event_id_of(&payload) {
        sqlx::query("DELETE FROM open_tool_calls WHERE thread_id = $1 AND event_id = $2")
            .bind(thread_id)
            .bind(id)
            .execute(conn)
            .await?;
    } else {
        sqlx::query(
            "DELETE FROM open_tool_calls WHERE event_id = (\
               SELECT event_id FROM open_tool_calls WHERE thread_id = $1 \
               ORDER BY (name = $2) DESC, created DESC, sequence DESC LIMIT 1)",
        )
        .bind(thread_id)
        .bind(name.unwrap_or(""))
        .execute(conn)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "turn_state_tests.rs"]
mod tests;
