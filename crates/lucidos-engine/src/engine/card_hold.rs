use std::sync::Arc;

use uuid::Uuid;

use super::question_park_sql::{open_posted_card_before_sql, open_posted_card_sql};
use super::thread_events::{AnswerKind, MessageOrigin, ThreadEvent};
use super::LucidosEngine;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

static CLOSED_CARD_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT c.sequence FROM events c \
         WHERE {open_before} AND NOT {open_now} \
         ORDER BY c.sequence LIMIT 1",
        open_before = open_posted_card_before_sql("c", "$1", "$2"),
        open_now = open_posted_card_sql("c", "$1"),
    )
});

const RESOLVED_PROMPT_SQL: &str = "SELECT p.sequence FROM events p, events r \
     WHERE r.aggregate_id = $1 AND r.sequence = $2 AND p.aggregate_id = $1 \
       AND p.sequence < $2 AND p.payload->>'request_id' = r.payload->>'request_id' \
       AND p.payload ? 'request_id' \
     ORDER BY p.sequence LIMIT 1";

#[doc(hidden)]
pub async fn closed_card_posted_at(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    event: &ThreadEvent,
    closing: i64,
) -> Result<Option<i64>, sqlx::Error> {
    let sql = if super::event_bus::prompt_resolution_id(event).is_some() {
        RESOLVED_PROMPT_SQL
    } else {
        CLOSED_CARD_SQL.as_str()
    };
    sqlx::query_scalar(sql)
        .bind(thread_id.to_string())
        .bind(closing)
        .fetch_optional(pool)
        .await
}

fn answer_starts_own_resume(event: &ThreadEvent) -> bool {
    matches!(
        event,
        ThreadEvent::UserQuestionAnswered {
            answer,
            quiet: false,
            ..
        } if !matches!(answer, AnswerKind::Canceled | AnswerKind::Superseded)
    )
}

/// INVARIANT: The owner dismissing a card is a Stop (the Stop endpoint closes the open
/// card first), so it hands over nothing. Read from the closing event itself:
/// the Stop's own `ResponseCanceled` may land after this runs. Held wakes stay
/// owed and reach the next turn the owner starts.
fn owner_dismissed_card(event: &ThreadEvent, actor: Option<&MessageOrigin>) -> bool {
    matches!(
        event,
        ThreadEvent::UserQuestionAnswered {
            answer: AnswerKind::Canceled,
            ..
        }
    ) && matches!(actor, Some(MessageOrigin::Device { .. }))
}

pub async fn release_held_wakes(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    event: &ThreadEvent,
    actor: Option<&MessageOrigin>,
    closing: i64,
) -> Result<(), BoxError> {
    if owner_dismissed_card(event, actor) {
        return Ok(());
    }
    let Some(posted) = closed_card_posted_at(engine.pool(), thread_id, event, closing).await?
    else {
        return Ok(());
    };
    let since = last_turn_start_before(engine.pool(), thread_id, posted).await?;
    hand_over_held_wakes_with_policy(engine, thread_id, since, !answer_starts_own_resume(event))
        .await
}

async fn last_turn_start_before(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    before: i64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE thread_id = $1 \
           AND event_type IN ('CodingAgentInputRead', 'ChatTurnSettingsResolved') \
           AND sequence < $2",
    )
    .bind(thread_id)
    .bind(before)
    .fetch_one(pool)
    .await
}

pub async fn hand_over_held_wakes(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    since: i64,
) -> Result<(), BoxError> {
    hand_over_held_wakes_with_policy(engine, thread_id, since, true).await
}

async fn hand_over_held_wakes_with_policy(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    since: i64,
    allow_idle_offer_start: bool,
) -> Result<(), BoxError> {
    if !crate::core::store::thread_hold::may_start_turn(engine.pool(), thread_id).await {
        return Ok(());
    }
    let is_coding_agent = super::thread_agent(engine.pool(), thread_id).await?
        == Some(super::ThreadAgent::CodingAgent);
    let waits =
        super::thread_hold::unread_wait_reentries_since(engine.pool(), thread_id, since).await?;
    let delivered_waits = !waits.is_empty();
    for reentry in waits {
        engine
            .run_wait_reentry(thread_id, reentry, is_coding_agent)
            .await;
    }
    let delivered_offers = if is_coding_agent {
        deliver_owed_child_report_offers(engine, thread_id, allow_idle_offer_start).await?
    } else {
        false
    };
    if is_coding_agent
        && !delivered_waits
        && !delivered_offers
        && reports_filed_since(engine, thread_id, since).await?
    {
        engine.request_report_read(thread_id, None).await?;
    }
    engine.agent_host().spawn_successor_start(engine, thread_id);
    Ok(())
}

async fn thread_accepts_offer_delivery(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM thread_summaries \
          WHERE thread_id = $1 AND is_coding_agent = TRUE \
            AND state IS DISTINCT FROM 'discarded' \
            AND archive_state IS DISTINCT FROM 'archived' \
            AND successor_thread_id IS NULL)",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
}

pub async fn deliver_owed_child_report_offers(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    allow_idle_start: bool,
) -> Result<bool, BoxError> {
    deliver_owed_child_report_offers_since(engine, thread_id, 0, allow_idle_start).await
}

async fn deliver_owed_child_report_offers_since(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    since_sequence: i64,
    allow_idle_start: bool,
) -> Result<bool, BoxError> {
    if !crate::core::store::thread_hold::may_start_turn(engine.pool(), thread_id).await
        || !thread_accepts_offer_delivery(engine.pool(), thread_id).await?
    {
        return Ok(false);
    }
    let owed = super::thread_stop::owed_offered_child_reports_since(
        engine.pool(),
        thread_id,
        since_sequence,
    )
    .await?;
    if owed.is_empty() {
        return Ok(false);
    }
    {
        let mut sessions = engine.agent_sessions.lock().await;
        if let Some(session) = sessions.get_mut(&thread_id).filter(|s| s.is_live()) {
            super::thread_stop::queue_held_inputs(session, owed, |_| false);
            return Ok(true);
        }
    }
    if !allow_idle_start {
        // INVARIANT: The closing answer already emitted `ContinuationRequested`
        // (`answered_after_idle`), whose startup `stranded_follow_ups` delivers
        // every unsettled offer without racing `has_live_subprocess`.
        return Ok(true);
    }
    let Some(first) = owed.into_iter().next() else {
        return Ok(false);
    };
    let Some(card_id) = first.origin_event_id else {
        return Ok(false);
    };
    let engine = Arc::clone(engine);
    let text = first.text;
    tokio::spawn(async move {
        if !crate::core::store::thread_hold::may_start_turn(engine.pool(), thread_id).await {
            return;
        }
        match thread_accepts_offer_delivery(engine.pool(), thread_id).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                crate::log_legacy!(
                    "[ChildReports] Could not check thread {} before delivering offered report {}: {}",
                    thread_id,
                    card_id,
                    error
                );
                return;
            }
        }
        if super::thread_stop::child_report_is_settled(engine.pool(), thread_id, card_id).await {
            return;
        }
        if let Err(error) = engine
            .agent_host()
            .process_message_with_steps(
                &engine,
                &text,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(true),
                None,
                Some(thread_id),
                None,
                None,
                None,
                None,
                None,
                None,
                super::thread_events::ActorMode::Agent,
                None,
                None,
                Some(super::PreEmittedOrigin::EngineReentry(card_id)),
                None,
                None,
                None,
                super::FollowUpUrgency::Normal,
                None,
                None,
            )
            .await
        {
            crate::log_legacy!(
                "[ChildReports] Could not deliver unsettled offered report {} on thread {}: {}",
                card_id,
                thread_id,
                error
            );
        }
    });
    Ok(true)
}

/// INVARIANT: Boot sweep for coding-agent threads that ended cleanly idle while
/// `ChildReportTakeOffered` cards remained unsettled. Skips pre-restore history
/// and recovering threads. Only cleanly idle, active, unheld, non-stopped
/// threads wake, so crash loops stay impossible.
pub async fn refire_owed_child_report_offers_at_boot(
    engine: &Arc<LucidosEngine>,
    recovering_threads: &[Uuid],
) -> usize {
    // INVARIANT: Restored offered cards are history on every boot, including
    // after the first-boot marker is gone. An unknown floor refuses wakes.
    let floor = match crate::core::snapshot::boundary::read(engine.pool()).await {
        Ok(boundary) => boundary.map_or(0, |boundary| boundary.event_sequence),
        Err(error) => {
            crate::log_legacy!(
                "[ChildReports] restore boundary unavailable; skipping boot offer sweep: {}",
                error
            );
            return 0;
        }
    };
    let candidates: Vec<Uuid> = match sqlx::query_scalar(&format!(
        "SELECT DISTINCT p.thread_id \
         FROM thread_summaries p \
         JOIN events o ON o.thread_id = p.thread_id \
         WHERE p.is_coding_agent = TRUE \
           AND p.state IS DISTINCT FROM 'discarded' \
           AND p.archive_state IS DISTINCT FROM 'archived' \
           AND p.successor_thread_id IS NULL \
           AND p.status = {} \
           AND o.event_type = 'ChildReportTakeOffered' \
           AND o.sequence > $1 \
         ORDER BY p.thread_id",
        super::thread_lifecycle::ThreadStatus::Idle.sql_literal(),
    ))
    .bind(floor)
    .fetch_all(engine.pool())
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            crate::log_legacy!(
                "[ChildReports] boot offer sweep query failed: {}; skipping sweep this boot",
                error
            );
            return 0;
        }
    };

    let mut woken = 0usize;
    for thread_id in candidates {
        if recovering_threads.contains(&thread_id) {
            continue;
        }
        match deliver_owed_child_report_offers_since(engine, thread_id, floor, true).await {
            Ok(true) => {
                crate::log_legacy!(
                    "[ChildReports] Woke cleanly idle thread {} on boot for unsettled offered child report(s)",
                    thread_id
                );
                woken += 1;
            }
            Ok(false) => {}
            Err(error) => {
                crate::log_legacy!(
                    "[ChildReports] Boot offer recovery failed for thread {}: {}",
                    thread_id,
                    error
                );
            }
        }
    }
    woken
}

async fn reports_filed_since(
    engine: &LucidosEngine,
    thread_id: Uuid,
    since: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events WHERE thread_id = $1 \
           AND event_type IN ('ChildReportFiled', 'ChildThreadCompleted') AND sequence > $2)",
    )
    .bind(thread_id)
    .bind(since)
    .fetch_one(engine.pool())
    .await
}
