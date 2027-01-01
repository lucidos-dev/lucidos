use std::sync::LazyLock;

use uuid::Uuid;

use crate::engine::continuation_reason::{
    AUTO_RESUME_AFTER_SWITCH_REASON, LANE_MODEL_RETRY_REASON, OWNER_ALLOWED_START_REASON,
    USER_CLICKED_CONTINUE_REASON,
};
use crate::engine::event_bus::late_failure::forwarded_to_a_session_sql;
use crate::engine::replay_inputs::rebuilt_inputs;
use crate::engine::thread_events::EventMeta;
use crate::engine::thread_stop::{
    CHILD_REPORT_OFFERED_SQL, NOT_TAKEN_SQL, OWED_ROW_COLUMNS, UNSETTLED_INPUT_SQL,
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
    "SupersededRunFailed",
    "ResponseGenerated",
    "ResponseCanceled",
    "ResponseAborted",
    "CodingAgentInputRead",
];

const SWITCH_SEARCHED_EVENT_TYPES: &[&str] = &[
    "MessageReceived",
    "ChildThreadCompleted",
    "ResponseFailed",
    "SupersededRunFailed",
    "ResponseGenerated",
    "ResponseCanceled",
    "ResponseAborted",
    "CodingAgentInputRead",
    "CodingAgentTextStreamed",
    "CodingAgentThoughtStreamed",
    "CodingAgentToolCalled",
];

const SEARCH_WINDOW: i64 = 100;

/// INVARIANT: SQL for "a resume still owes message `m` on thread `$1`". The agent has not
/// read it, the user has not removed it, and no next session redelivers it.
static OWED_MESSAGE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "({UNSETTLED_INPUT_SQL} AND NOT {forwarded} AND NOT EXISTS ( \
             SELECT 1 FROM events d \
              WHERE d.thread_id = $1 \
                AND d.event_type = 'CodingAgentInputDiscarded' \
                AND d.payload->>'input_event_id' = m.id::text))",
        forwarded = forwarded_to_a_session_sql("m"),
    )
});

#[doc(hidden)]
pub type Row = (Uuid, String, serde_json::Value);

/// INVARIANT: Only a lane retry reports a failed read. Its timer asks again, so it
/// never runs without the messages it could not read.
pub async fn resume_input(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    continue_reason: Option<&str>,
) -> Result<Option<UndeliveredInput>, sqlx::Error> {
    resume_input_before(pool, thread_id, continue_reason, None).await
}

async fn resume_input_before(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    continue_reason: Option<&str>,
    before: Option<i64>,
) -> Result<Option<UndeliveredInput>, sqlx::Error> {
    if continue_reason == Some(LANE_MODEL_RETRY_REASON) {
        return input_since_engaged(pool, thread_id, before).await;
    }
    if agent_never_engaged(pool, thread_id).await {
        return Ok(unengaged_input(pool, thread_id, before).await);
    }
    let owed = match continue_reason {
        Some(USER_CLICKED_CONTINUE_REASON) => Owed::FailedStarts,
        Some(OWNER_ALLOWED_START_REASON) => Owed::ParkedStart,
        Some(AUTO_RESUME_AFTER_SWITCH_REASON) => {
            return Ok(switch_cut_input(pool, thread_id, before).await);
        }
        _ => return Ok(None),
    };
    Ok(owed_input(pool, thread_id, owed, before).await)
}

pub struct ParkedStartSource {
    pub reason: Option<String>,
    pub input: Option<UndeliveredInput>,
    /// The model a `ContinueOnMeteredBilling` card bound when it parked the attempt.
    /// The owner approved billing for this model, so the replay runs on it.
    pub model_override: Option<String>,
    /// Explicit per-message `reasoning_effort` override captured when a
    /// `ContinueOnMeteredBilling` card parked the attempt (never an effective default).
    pub reasoning_effort_override: Option<String>,
}

pub async fn parked_start_source(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    attempt_id: Uuid,
) -> Result<ParkedStartSource, sqlx::Error> {
    // INVARIANT: Each trigger approval points back to the attempt it parked.
    // Follow the chain to the original input after multiple approvals.
    let (id, event_type, payload, sequence): (Uuid, String, serde_json::Value, i64) =
        sqlx::query_as(
            "WITH RECURSIVE attempts AS (
             SELECT id, event_type, payload, sequence FROM events
              WHERE thread_id = $1 AND id = $2
             UNION ALL
             SELECT e.id, e.event_type, e.payload, e.sequence FROM attempts a
               JOIN events e ON e.id = (a.payload->>'request_event_id')::uuid
              WHERE a.event_type = 'ContinuationRequested' AND a.payload->>'reason' = $3
                AND e.thread_id = $1 AND e.sequence < a.sequence
         )
         SELECT id, event_type, payload, sequence FROM attempts ORDER BY sequence LIMIT 1",
        )
        .bind(thread_id)
        .bind(attempt_id)
        .bind(OWNER_ALLOWED_START_REASON)
        .fetch_one(pool)
        .await?;
    let reason = payload["reason"].as_str();
    let prior = if event_type == "ContinuationRequested" {
        resume_input_before(pool, thread_id, reason, Some(sequence)).await?
    } else {
        None
    };
    let prior_ids: Vec<String> = prior
        .iter()
        .flat_map(|input| input.event_ids.iter().map(Uuid::to_string))
        .collect();
    let pending: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
        "SELECT e.id, e.payload FROM events e
          WHERE e.thread_id = $1 AND e.sequence >= $2
            AND (e.event_type IN ('MessageReceived', 'PromptInjected')
                OR (e.id = $3 AND e.event_type = 'CodingAgentPromptSent'))
            AND NOT EXISTS (
                SELECT 1 FROM events settled
                 WHERE settled.thread_id = $1 AND settled.sequence > e.sequence
                   AND ((settled.event_type = 'CodingAgentInputRead'
                         AND settled.payload->>'input_event_id' = e.id::text)
                     OR (settled.event_type = 'QueuedMessageRemoved'
                         AND settled.payload->>'removed_message_id' = e.id::text)))
            AND NOT (e.event_type = 'PromptInjected' AND (
                COALESCE(e.payload->>'injected_message_id' = ANY($4::text[]), false)
                OR EXISTS (
                    SELECT 1 FROM events message
                     WHERE message.thread_id = $1 AND message.sequence >= $2
                       AND message.event_type = 'MessageReceived'
                       AND message.id::text = e.payload->>'injected_message_id')))
          ORDER BY e.sequence",
    )
    .bind(thread_id)
    .bind(sequence)
    .bind(id)
    .bind(prior_ids)
    .fetch_all(pool)
    .await?;
    let input = joined(
        pending
            .iter()
            .map(|(id, payload)| (*id, text_of(payload), payload)),
    );
    let input = match (prior, input) {
        (Some(mut prior), Some(pending)) => {
            prior.text = [prior.text, pending.text]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            prior.image_hashes.extend(pending.image_hashes);
            prior.event_ids.extend(pending.event_ids);
            Some(prior)
        }
        (prior, pending) => prior.or(pending),
    };
    let billing_target = parked_metered_billing_target(pool, thread_id, attempt_id).await?;
    let (model_override, reasoning_effort_override) = match billing_target {
        Some(target) => (Some(target.model), target.reasoning_effort_override),
        None => (None, None),
    };
    Ok(ParkedStartSource {
        reason: reason.map(str::to_owned),
        input,
        model_override,
        reasoning_effort_override,
    })
}

async fn parked_metered_billing_target(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    attempt_id: Uuid,
) -> Result<Option<crate::engine::permission::metered_billing::MeteredBillingTarget>, sqlx::Error> {
    let action = crate::engine::permission::action_wire(
        crate::engine::permission::Action::ContinueOnMeteredBilling,
    )
    .unwrap_or_else(|_| "continue-on-metered-billing".to_string());
    let breadths: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE attempts AS (
             SELECT id, event_type, payload, sequence FROM events
              WHERE thread_id = $1 AND id = $2
             UNION ALL
             SELECT e.id, e.event_type, e.payload, e.sequence FROM attempts a
               JOIN events e ON e.id = (a.payload->>'request_event_id')::uuid
              WHERE a.event_type = 'ContinuationRequested' AND a.payload->>'reason' = $3
                AND e.thread_id = $1 AND e.sequence < a.sequence
         )
         SELECT q.payload->'permission_request'->>'breadth'
           FROM events q
          WHERE q.thread_id = $1
            AND q.event_type = 'UserQuestionAsked'
            AND q.payload->'permission_request'->>'action' = $4
            AND q.payload->>'request_event_id' IN (SELECT id::text FROM attempts)
            AND q.payload->'permission_request'->>'breadth' IS NOT NULL
          ORDER BY q.sequence DESC",
    )
    .bind(thread_id)
    .bind(attempt_id)
    .bind(OWNER_ALLOWED_START_REASON)
    .bind(action)
    .fetch_all(pool)
    .await?;
    Ok(breadths.into_iter().find_map(|breadth| {
        crate::engine::permission::metered_billing::MeteredBillingTarget::from_breadth(&breadth)
            .ok()
    }))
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
                "[Recovery] Could not tell whether the agent of thread {thread_id} engaged: {e}"
            );
            false
        })
}

/// INVARIANT: The messages a resume still owes that arrived after the agent last took
/// anything in, oldest first, whoever wrote them (see [`OWED_MESSAGE_SQL`]).
async fn input_since_engaged(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    before: Option<i64>,
) -> Result<Option<UndeliveredInput>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT m.id, m.event_type, m.payload FROM events m \
          WHERE m.thread_id = $1 AND m.event_type = 'MessageReceived' \
            AND ($2::bigint IS NULL OR m.sequence < $2) \
            AND {owed_message} \
            AND m.sequence > COALESCE(( \
                SELECT MAX(g.sequence) FROM events g \
                 WHERE g.thread_id = $1 AND g.event_type IN ({AGENT_ENGAGED_EVENT_TYPES})), 0) \
          ORDER BY m.sequence",
        owed_message = *OWED_MESSAGE_SQL,
    ))
    .bind(thread_id)
    .bind(before)
    .fetch_all(pool)
    .await?;
    Ok(joined(
        rows.iter()
            .map(|(id, _, payload)| (*id, text_of(payload), payload)),
    ))
}

async fn unengaged_input(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    before: Option<i64>,
) -> Option<UndeliveredInput> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT m.id, m.event_type, m.payload FROM events m \
          WHERE m.thread_id = $1 AND m.event_type = 'MessageReceived' \
            AND ($3::bigint IS NULL OR m.sequence < $3) \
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
    .bind(before)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[Recovery] Could not read the messages of unengaged thread {thread_id}: {e}"
        );
        Vec::new()
    });
    joined(
        rows.iter()
            .map(|(id, _, payload)| (*id, text_of(payload), payload)),
    )
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owed {
    FailedStarts,
    ParkedStart,
}

/// INVARIANT: Replay unread human messages and work openings across failed starts, oldest first.
/// The next session redelivers forwarded follow-ups separately (`stranded_follow_ups`).
pub async fn undelivered_input(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<UndeliveredInput> {
    owed_input(pool, thread_id, Owed::FailedStarts, None).await
}

async fn owed_input(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    owed: Owed,
    before: Option<i64>,
) -> Option<UndeliveredInput> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT m.id, m.event_type, m.payload FROM events m \
          WHERE m.thread_id = $1 AND m.event_type = ANY($2::text[]) \
            AND ($4::bigint IS NULL OR m.sequence < $4) \
            AND (m.event_type <> 'ResponseFailed' OR m.payload->'agent_exit'->>'stage' IS DISTINCT FROM 'startup') \
            AND (m.event_type <> 'MessageReceived' OR {owed_message}) \
          ORDER BY m.sequence DESC LIMIT $3",
        owed_message = *OWED_MESSAGE_SQL,
    ))
    .bind(thread_id)
    .bind(SEARCHED_EVENT_TYPES)
    .bind(SEARCH_WINDOW)
    .bind(before)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[Recovery] Could not read thread {thread_id} for an undelivered message: {e}"
        );
        Vec::new()
    });
    owed_input_from(&rows, owed)
}

/// INVARIANT: Unread follow-up inputs cut by a switch before the agent engaged.
/// Stops at the newest engagement or terminal event so already-read turns keep
/// the bare switch-resume prompt.
async fn switch_cut_input(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    before: Option<i64>,
) -> Option<UndeliveredInput> {
    let sql = format!(
        "SELECT {OWED_ROW_COLUMNS} FROM events m \
          WHERE m.thread_id = $1 AND m.event_type = ANY($2::text[]) \
            AND ($4::bigint IS NULL OR m.sequence < $4) \
            AND (m.event_type <> 'MessageReceived' OR {owed_message}) \
            AND NOT (m.event_type = 'ChildThreadCompleted' AND ( \
                  NOT ({UNSETTLED_INPUT_SQL} AND {NOT_TAKEN_SQL}) \
                  OR {CHILD_REPORT_OFFERED_SQL} \
                  OR EXISTS ( \
                      SELECT 1 FROM events d \
                       WHERE d.thread_id = $1 \
                         AND d.event_type = 'CodingAgentInputDiscarded' \
                         AND d.payload->>'input_event_id' = m.id::text))) \
          ORDER BY m.sequence DESC LIMIT $3",
        owed_message = *OWED_MESSAGE_SQL,
    );
    let rows: Vec<crate::core::EventRow> = sqlx::query_as(&sql)
        .bind(thread_id)
        .bind(SWITCH_SEARCHED_EVENT_TYPES)
        .bind(SEARCH_WINDOW)
        .bind(before)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| {
            crate::log_legacy!(
                "[Recovery] Could not read thread {thread_id} for switch-cut input: {e}"
            );
            Vec::new()
        });
    let mut collected = Vec::new();
    let mut failed_starter = None;
    for row in rows {
        if failed_starter == Some(row.id) {
            break;
        }
        match row.event_type.as_str() {
            "ResponseAborted" if row.payload["cause"].as_str() == Some("engine_shutdown") => {}
            "SupersededRunFailed" if starter_of(&row.payload).is_some() => {
                failed_starter = failed_starter.or(starter_of(&row.payload));
            }
            "MessageReceived" | "ChildThreadCompleted" => collected.push(row),
            _ => break,
        }
    }
    if collected.is_empty() {
        return None;
    }
    collected.reverse();
    let rebuilt = rebuilt_inputs(pool, collected).await;
    joined(
        rebuilt
            .iter()
            .map(|r| (r.row.id, r.text.as_str(), &r.row.payload)),
    )
}

#[doc(hidden)]
pub fn owed_input_from(newest_first: &[Row], owed: Owed) -> Option<UndeliveredInput> {
    let parked = owed == Owed::ParkedStart;
    let mut messages = Vec::new();
    let mut failed_starter = None;
    for (id, event_type, payload) in newest_first {
        if failed_starter == Some(*id) {
            break;
        }
        match event_type.as_str() {
            "ResponseFailed" | "SupersededRunFailed" if parked || is_start_failure(payload) => {}
            "SupersededRunFailed" if starter_of(payload).is_some() => {
                failed_starter = failed_starter.or(starter_of(payload));
            }
            "MessageReceived" if parked || is_work_input(payload) => {
                messages.push((*id, text_of(payload), payload));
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

/// The input that started a late-failed run. Messages after it were never that run's.
fn starter_of(payload: &serde_json::Value) -> Option<Uuid> {
    EventMeta::from_payload(payload).request_event_id
}

fn is_work_input(payload: &serde_json::Value) -> bool {
    use crate::engine::thread_events::{EngineReason, MessageOrigin};
    use serde::Deserialize;
    if payload["origin"]["kind"] == "engine" {
        return matches!(
            MessageOrigin::deserialize(&payload["origin"]),
            Ok(MessageOrigin::Engine {
                reason: EngineReason::SuccessorSession | EngineReason::MergeConflict
            })
        );
    }
    payload["mode"].as_str().unwrap_or("human") == "human"
}

fn text_of(payload: &serde_json::Value) -> &str {
    payload["text"].as_str().unwrap_or("")
}
