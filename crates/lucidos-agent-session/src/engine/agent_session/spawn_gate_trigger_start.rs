use serde_json::Value;
use uuid::Uuid;

use crate::engine::event_bus::BusEvent;
use crate::engine::permission::{action_wire, Action, PermissionChoice, PermissionRequest};
use crate::engine::ports::agent_session::trigger_start_card;
use crate::engine::question_park_sql::{overtaken_trigger_start_sql, CARD_EVENT_TYPES_SQL};
use crate::engine::start_failure::StartAwaitsOwner;
use crate::engine::thread_events::{
    AnswerKind, CancelCause, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::engine::LucidosEngine;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub(super) async fn park(
    engine: &LucidosEngine,
    thread_id: Uuid,
    origin_id: Uuid,
    trigger_id: Option<&str>,
) -> Result<(), BoxError> {
    let _turn = engine.turn_start_gate.hold(thread_id).await;
    let open: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM events q
          WHERE q.aggregate_id = $1 AND q.event_type IN ({CARD_EVENT_TYPES_SQL})
            AND q.payload->'permission_request'->>'action' = $2
            AND q.payload->>'channel' = $3
            AND NOT {overtaken}
            AND NOT EXISTS (SELECT 1 FROM events a
                WHERE a.aggregate_id = q.aggregate_id AND a.sequence > q.sequence
                  AND a.event_type = 'UserQuestionAnswered'
                  AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id'))",
        overtaken = overtaken_trigger_start_sql("q"),
    ))
    .bind(thread_id.to_string())
    .bind(action_wire(Action::StartTriggerCodingAgent)?)
    .bind(EventChannel::CODING_AGENT.as_str())
    .fetch_one(engine.pool())
    .await?;
    if !open {
        let Some(trigger_id) = trigger_id else {
            return Ok(());
        };
        let card = trigger_start_card(&engine.trigger_configs, thread_id, trigger_id, true)
            .ok_or("The trigger changed before Lucidos could request coding agent permission.")?;
        crate::engine::thread_events::permission::request::raise_request_for_turn(
            &engine.event_bus,
            thread_id,
            card,
            EventChannel::CODING_AGENT,
            origin_id,
        )
        .await?;
    }
    Err(Box::new(StartAwaitsOwner))
}

type AnsweredStart = (Uuid, String, Uuid, Value, Value, Option<Value>);

async fn answered_starts(
    engine: &LucidosEngine,
    thread_id: Option<Uuid>,
    card_id: Option<&str>,
) -> Result<Vec<AnsweredStart>, BoxError> {
    // INVARIANT: Each answer owes one outcome. A later continuation or terminal settles it,
    // even on threads that already had several cards and sessions.
    Ok(sqlx::query_as(&format!(
        "SELECT q.thread_id, q.payload->>'tool_use_id', (q.payload->>'request_event_id')::uuid,
                q.payload->'permission_request', a.payload->'answer', a.payload->'actor'
           FROM events q
           JOIN events a ON a.aggregate_id = q.aggregate_id
                AND a.event_type = 'UserQuestionAnswered'
                AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id'
           JOIN thread_summaries t ON t.thread_id = q.thread_id
          WHERE q.event_type = 'UserQuestionAsked'
            AND q.payload->'permission_request'->>'action' = $1
            AND q.payload->>'channel' = $2
            AND q.payload ? 'request_event_id'
            AND ($3::uuid IS NULL OR q.thread_id = $3)
            AND ($4::text IS NULL OR q.payload->>'tool_use_id' = $4)
            AND t.archive_state IS DISTINCT FROM 'archived'
            AND NOT {overtaken}
            AND NOT EXISTS (SELECT 1 FROM events b
                WHERE b.aggregate_id = q.aggregate_id
                  AND b.sequence > a.sequence
                  AND b.event_type IN ('ContinuationRequested', 'ContinuationStarted'))",
        overtaken = overtaken_trigger_start_sql("q"),
    ))
    .bind(action_wire(Action::StartTriggerCodingAgent)?)
    .bind(EventChannel::CODING_AGENT.as_str())
    .bind(thread_id)
    .bind(card_id)
    .fetch_all(engine.pool())
    .await?)
}

pub(crate) async fn recover_answers(engine: &LucidosEngine) {
    match answered_starts(engine, None, None).await {
        Ok(rows) => {
            for (thread_id, card_id, ..) in rows {
                settle_answer(engine, thread_id, &card_id).await;
            }
        }
        Err(e) => crate::log_legacy!("[SpawnGate] Could not recover trigger start answers: {e}"),
    }
}

pub(crate) async fn settle_answer(engine: &LucidosEngine, thread_id: Uuid, card_id: &str) {
    if let Err(e) = act_on_answer(engine, thread_id, card_id).await {
        crate::log_legacy!(
            "[SpawnGate] Could not settle trigger start card {card_id} on thread {thread_id}: {e}"
        );
    }
}

async fn act_on_answer(
    engine: &LucidosEngine,
    thread_id: Uuid,
    card_id: &str,
) -> Result<(), BoxError> {
    let _turn = engine.turn_start_gate.hold(thread_id).await;
    let Some((_, _, origin_id, request, answer, actor)) =
        answered_starts(engine, Some(thread_id), Some(card_id))
            .await?
            .pop()
    else {
        return Ok(());
    };
    let request: PermissionRequest = serde_json::from_value(request)?;
    let actor: Option<MessageOrigin> = actor.map(serde_json::from_value).transpose()?;
    let allowed = match serde_json::from_value::<AnswerKind>(answer)? {
        AnswerKind::Canceled => false,
        AnswerKind::Selected { option_id }
            if matches!(actor, Some(MessageOrigin::Device { .. })) =>
        {
            match request.choices.get(&option_id) {
                Some(
                    PermissionChoice::Grant { .. }
                    | PermissionChoice::GrantTriggerCodingAgent { .. },
                ) => true,
                Some(PermissionChoice::Refuse) => false,
                _ => return Err("Invalid trigger start choice".into()),
            }
        }
        _ => return Err("Invalid trigger start answer".into()),
    };
    let meta = EventMeta {
        request_event_id: Some(origin_id),
        channel: Some(EventChannel::CODING_AGENT),
        actor,
        ..EventMeta::NONE
    };
    if allowed {
        // INVARIANT: The dispatcher waits on a starting claim to release, then runs the live gate.
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ContinuationRequested {
                    reason: crate::engine::continuation_reason::OWNER_ALLOWED_START_REASON.into(),
                },
                meta,
            })
            .await?
            .ok_or("The trigger start continuation did not persist")?;
    } else {
        crate::engine::thread_events::emit_response_canceled(
            &engine.event_bus,
            engine.pool(),
            thread_id,
            CancelCause::Refused,
            String::new(),
            Vec::new(),
            None,
            None,
            meta,
            "[SpawnGate] ResponseCanceled (trigger start)",
        )
        .await;
    }
    Ok(())
}
