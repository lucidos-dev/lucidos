use uuid::Uuid;

use crate::engine::continuation_reason::{
    OWNER_ALLOWED_START_REASON, USER_CLICKED_CONTINUE_REASON,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndeliveredInput {
    pub text: String,
    pub image_hashes: Vec<String>,
    /// INVARIANT: The owed inputs' event ids. The resume's first prompt carries them, so
    /// its read settles each one.
    pub event_ids: Vec<Uuid>,
}

const SEARCHED_EVENT_TYPES: &[&str] = &[
    "MessageReceived",
    "ResponseFailed",
    "ResponseGenerated",
    "ResponseCanceled",
    "ResponseAborted",
    "CodingAgentInputRead",
];

const SEARCH_WINDOW: i64 = 100;

#[doc(hidden)]
pub type Row = (Uuid, String, serde_json::Value);

pub async fn resume_input(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    continue_reason: Option<&str>,
) -> Option<UndeliveredInput> {
    if agent_never_engaged(pool, thread_id).await {
        return unengaged_input(pool, thread_id).await;
    }
    match continue_reason {
        Some(USER_CLICKED_CONTINUE_REASON) => undelivered_input(pool, thread_id).await,
        Some(OWNER_ALLOWED_START_REASON) => owed_input(pool, thread_id, Owed::ParkedStart).await,
        _ => None,
    }
}

/// INVARIANT: The events that prove the agent took an input in: it read one, or it
/// answered. A session that opened and died first leaves none of them, however
/// far its spawn got (`SessionStarted` is written before the first read).
const AGENT_ENGAGED_EVENT_TYPES: &str = "'CodingAgentInputRead','CodingAgentTextStreamed',\
    'CodingAgentThoughtStreamed','CodingAgentToolCalled','ResponseGenerated'";

pub fn agent_never_engaged_sql(id_expr: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM events g \
          WHERE g.aggregate_id = {id_expr} \
            AND g.event_type IN ({AGENT_ENGAGED_EVENT_TYPES}))"
    )
}

/// INVARIANT: Whether the agent never took an input in. An unreadable answer counts as
/// no, so a failed probe never replays a prompt.
async fn agent_never_engaged(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
    sqlx::query_scalar(&format!("SELECT {}", agent_never_engaged_sql("$1")))
        .bind(thread_id.to_string())
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| {
            crate::log_legacy!(
                "[Recovery] Could not tell whether the agent of thread {} engaged: {}",
                thread_id,
                e
            );
            false
        })
}

async fn unengaged_input(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<UndeliveredInput> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT m.id, m.event_type, m.payload FROM events m \
          WHERE m.thread_id = $1 AND m.event_type = 'MessageReceived' \
            AND NOT EXISTS ( \
                SELECT 1 FROM events t \
                 WHERE t.thread_id = $1 \
                   AND t.event_type = 'QueuedMessageRemoved' \
                   AND t.payload->>'removed_message_id' = m.id::text) \
            AND NOT EXISTS ( \
                SELECT 1 FROM events r \
                 JOIN events a ON a.id::text = r.payload->>'request_event_id' \
                   AND a.thread_id = $1 \
                 WHERE r.thread_id = $1 \
                   AND r.event_type = 'ResponseCanceled' \
                   AND r.payload->>'cause' = $2 \
                   AND a.sequence >= m.sequence) \
          ORDER BY m.sequence ASC",
    )
    .bind(thread_id)
    .bind(crate::engine::thread_events::CancelCause::Refused.as_str())
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[Recovery] Could not read the messages of unengaged thread {}: {}",
            thread_id,
            e
        );
        Vec::new()
    });
    joined(rows.iter().map(|(id, _, payload)| {
        (
            *id,
            payload.get("text").and_then(|t| t.as_str()).unwrap_or(""),
            payload,
        )
    }))
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owed {
    FailedStarts,
    ParkedStart,
}

/// INVARIANT: The human messages the thread's latest failed starts left unread, oldest
/// first, or `None` when the agent read everything it was sent.
///
/// Reads backward from the newest event. A start failure and a human message
/// are skipped or collected. Anything else (another terminal, or the agent
/// reading an input) means the agent saw everything before it, so the search
/// ends there. A follow-up a session forwarded is left out: the next session
/// redelivers it (`stranded_follow_ups`).
pub async fn undelivered_input(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<UndeliveredInput> {
    owed_input(pool, thread_id, Owed::FailedStarts).await
}

async fn owed_input(pool: &sqlx::PgPool, thread_id: Uuid, owed: Owed) -> Option<UndeliveredInput> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT e.id, e.event_type, e.payload FROM events e \
          WHERE e.thread_id = $1 AND e.event_type = ANY($2::text[]) \
            AND NOT (e.event_type = 'MessageReceived' AND EXISTS ( \
                  SELECT 1 FROM events p \
                   WHERE p.thread_id = $1 \
                     AND p.event_type = 'CodingAgentPromptSent' \
                     AND p.payload->>'input_event_id' = e.id::text)) \
          ORDER BY e.sequence DESC LIMIT $3",
    )
    .bind(thread_id)
    .bind(SEARCHED_EVENT_TYPES)
    .bind(SEARCH_WINDOW)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[Recovery] Could not read thread {} for an undelivered message: {}",
            thread_id,
            e
        );
        Vec::new()
    });
    owed_input_from(&rows, owed)
}

#[doc(hidden)]
pub fn owed_input_from(newest_first: &[Row], owed: Owed) -> Option<UndeliveredInput> {
    let parked = owed == Owed::ParkedStart;
    let mut messages = Vec::new();
    for (id, event_type, payload) in newest_first {
        match event_type.as_str() {
            "ResponseFailed" if parked || is_start_failure(payload) => {}
            "MessageReceived" if parked || is_human(payload) => {
                let text = payload.get("text").and_then(|t| t.as_str()).unwrap_or("");
                messages.push((*id, text, payload));
            }
            _ => break,
        }
    }
    messages.reverse();
    joined(messages.into_iter())
}

fn joined<'a>(
    inputs: impl Iterator<Item = (Uuid, &'a str, &'a serde_json::Value)>,
) -> Option<UndeliveredInput> {
    let mut texts = Vec::new();
    let mut image_hashes = Vec::new();
    let mut event_ids = Vec::new();
    for (id, text, payload) in inputs {
        event_ids.push(id);
        if !text.is_empty() {
            texts.push(text);
        }
        image_hashes.extend(
            payload
                .get("user_image_hashes")
                .and_then(|h| h.as_array())
                .into_iter()
                .flatten()
                .filter_map(|h| h.as_str().map(str::to_string)),
        );
    }
    if event_ids.is_empty() {
        return None;
    }
    Some(UndeliveredInput {
        text: texts.join("\n\n"),
        image_hashes,
        event_ids,
    })
}

fn is_start_failure(payload: &serde_json::Value) -> bool {
    payload["agent_exit"]["stage"] == "startup"
}

fn is_human(payload: &serde_json::Value) -> bool {
    payload
        .get("mode")
        .and_then(|m| m.as_str())
        .unwrap_or("human")
        == "human"
}
