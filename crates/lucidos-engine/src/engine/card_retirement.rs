use std::sync::Arc;

use uuid::Uuid;

use super::agent_question::{answer_pending_question, AnswerResult};
use super::permission::{action_wire, Action};
use super::question_park_sql::{
    coding_trigger_start_card_sql, open_posted_card_sql, overtaken_trigger_start_sql,
    waiting_queued_card_sql, TRIGGER_START_SETTLED_EVENT_TYPES,
};
use super::thread_events::{AnswerKind, ThreadEvent};
use super::LucidosEngine;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const TURN_END_EVENT_TYPES: &[&str] = &[
    "CodingAgentIdled",
    "ResponseGenerated",
    "ResponseFailed",
    "ResponseCanceled",
    "ResponseAborted",
    "SessionEnded",
];

enum Retirement<'a> {
    Archived,
    TurnEnded(i64),
    OvertakenStart,
    LegacySteps(&'a [String]),
}

static WAITING_CARDS_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT q.aggregate_id, q.payload->>'tool_use_id' FROM events q \
         WHERE q.aggregate_id IS NOT NULL AND ($1::text IS NULL OR q.aggregate_id = $1) \
           AND ({open} OR {queued}) \
           AND ($2::bigint IS NULL OR (NOT {trigger_start} AND COALESCE( \
                 (q.payload->'permission_request'->>'holds_a_turn')::boolean, false) \
                 AND (q.sequence < $2 OR EXISTS (SELECT 1 FROM events queued \
                     WHERE queued.aggregate_id = q.aggregate_id \
                       AND queued.event_type = 'UserQuestionQueued' \
                       AND queued.payload->>'tool_use_id' = q.payload->>'tool_use_id' \
                       AND queued.sequence < $2)))) \
           AND ($3::text[] IS NULL OR q.payload->'permission_request'->>'action' = ANY($3)) \
           AND ($4 = false OR {overtaken}) \
         ORDER BY q.sequence",
        open = open_posted_card_sql("q", "q.aggregate_id"),
        queued = waiting_queued_card_sql("q"),
        trigger_start = coding_trigger_start_card_sql("q"),
        overtaken = overtaken_trigger_start_sql("q"),
    )
});

pub async fn retire_unwanted_cards(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    event: &ThreadEvent,
    seq: i64,
) -> Result<(), BoxError> {
    if TRIGGER_START_SETTLED_EVENT_TYPES.contains(&event.event_type()) {
        retire_overtaken_trigger_starts(engine, Some(thread_id)).await?;
    }
    let retirement = match event.event_type() {
        "ThreadArchived" => Retirement::Archived,
        t if TURN_END_EVENT_TYPES.contains(&t) => Retirement::TurnEnded(seq),
        _ => return Ok(()),
    };
    retire_waiting(engine, Some(thread_id), retirement).await
}

pub async fn retire_overtaken_trigger_starts(
    engine: &Arc<LucidosEngine>,
    thread_id: Option<Uuid>,
) -> Result<(), BoxError> {
    retire_waiting(engine, thread_id, Retirement::OvertakenStart).await
}

pub async fn retire_step_cards(engine: &Arc<LucidosEngine>) -> Result<(), BoxError> {
    let actions = Action::ENGINE_STEPS
        .into_iter()
        .map(action_wire)
        .collect::<Result<Vec<_>, _>>()?;
    retire_waiting(engine, None, Retirement::LegacySteps(&actions)).await
}

async fn retire_waiting(
    engine: &Arc<LucidosEngine>,
    thread_id: Option<Uuid>,
    retirement: Retirement<'_>,
) -> Result<(), BoxError> {
    let actions = match retirement {
        Retirement::LegacySteps(actions) => Some(actions),
        _ => None,
    };
    // A promoted card retains the turn it belonged to when it first queued.
    let turn_end_seq = match retirement {
        Retirement::TurnEnded(seq) => Some(seq),
        _ => None,
    };
    let cards: Vec<(String, String)> = sqlx::query_as(&WAITING_CARDS_SQL)
        .bind(thread_id.map(|id| id.to_string()))
        .bind(turn_end_seq)
        .bind(actions)
        .bind(matches!(retirement, Retirement::OvertakenStart))
        .fetch_all(engine.pool())
        .await?;
    supersede(engine, cards).await;
    Ok(())
}

/// Close waiting cards, each named by its thread and its `tool_use_id`.
pub(super) async fn supersede(engine: &Arc<LucidosEngine>, cards: Vec<(String, String)>) {
    for (thread, id) in cards {
        let Ok(thread_id) = Uuid::parse_str(&thread) else {
            continue;
        };
        if let AnswerResult::Conflict(reason) =
            answer_pending_question(engine, thread_id, id.clone(), AnswerKind::Superseded, None)
                .await
        {
            crate::log_legacy!("[CardRetirement] Card {id} on {thread_id} stays: {reason}");
        }
    }
}
