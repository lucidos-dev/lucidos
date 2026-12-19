use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::core::coding_agent::AgentId;
use crate::engine::continuation_reason::OWNER_ALLOWED_START_REASON;
use crate::engine::event_bus::BusEvent;
use crate::engine::permission::metered_billing::{metered_billing_card, MeteredBillingTarget};
use crate::engine::permission::{action_wire, Action, PermissionChoice, PermissionRequest};
use crate::engine::question_park_sql::{overtaken_trigger_start_sql, CARD_EVENT_TYPES_SQL};
use crate::engine::session_copy::SideQuestionFailure;
use crate::engine::start_failure::StartAwaitsOwner;
use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingMode, BillingProvider,
};
use crate::engine::thread_events::{
    AnswerKind, CancelCause, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::engine::LucidosEngine;
use crate::llm::model_registry::{self, ModelRegistry};
use crate::runtime::CodingAgent;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const SIDE_QUESTION_REFUSAL: &str = "This thread's model moved from a plan provider to metered \
     billing. Confirm or pick another model on the main thread before asking a side question.";
const SIDE_QUESTION_UNVERIFIED_REFUSAL: &str =
    "Lucidos could not verify which provider would bill \
     this thread's model now, and it last ran on plan billing. Reconnect that provider or pick \
     another model on the main thread.";

pub(crate) fn model_matches(
    registry: &ModelRegistry,
    pinned_model: &str,
    observed_model: &str,
) -> bool {
    if observed_model == pinned_model {
        return true;
    }
    if model_registry::routing_for(registry, pinned_model)
        .is_some_and(|entry| entry.routes.iter().any(|r| r.wire_id == observed_model))
    {
        return true;
    }
    model_registry::routing_for(registry, observed_model)
        .is_some_and(|entry| entry.routes.iter().any(|r| r.wire_id == pinned_model))
}

fn model_label_for(registry: &ModelRegistry, model: &str) -> String {
    model_registry::routing_for(registry, model)
        .map(|entry| entry.label)
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| model.to_string())
}

/// Find the latest served Pi billing attribution for `target_model` on `thread_id`.
///
/// INVARIANT: Only launches corroborated by a launch-bounded main `Turn`
/// `ContextCaptured` (never `SideQuestion`, never rejected dispatches) count as
/// served billing history. Legacy `CodingAgentBillingObserved` rows without
/// `model` match their request-anchored `CodingAgentSettingsChanged`, and their
/// capture must name that model too. A row that records `model` is the authority:
/// its capture may carry a provider's versioned served id.
pub(crate) async fn latest_served_billing_for_model(
    pool: &PgPool,
    registry: &ModelRegistry,
    thread_id: Uuid,
    target_model: &str,
) -> Result<Option<(BillingProvider, BillingMode)>, BoxError> {
    let tid = thread_id.to_string();
    let rows: Vec<(i64, Value)> = sqlx::query_as(
        "SELECT sequence, payload FROM events
          WHERE aggregate_id = $1
            AND event_type = 'CodingAgentBillingObserved'
            AND payload->>'coding_agent' = 'pi'
          ORDER BY sequence DESC",
    )
    .bind(&tid)
    .fetch_all(pool)
    .await?;

    let mut upper_seq: Option<i64> = None;
    for (seq, payload) in rows {
        let next_upper = upper_seq;
        upper_seq = Some(seq);

        let attribution: BillingAttribution = match payload
            .get("attribution")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
        {
            Ok(Some(attr)) => attr,
            _ => continue,
        };
        let BillingAttribution::Known {
            provider: obs_provider,
            ..
        } = attribution
        else {
            continue;
        };
        let obs_billing_mode = attribution.billing_mode();
        let req_id = payload
            .get("request_event_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let obs_model = payload
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let launched_model_recorded = obs_model.is_some();
        let effective_obs_model = match obs_model {
            Some(model) => model,
            None => match legacy_launched_model(pool, &tid, seq, req_id.as_deref()).await? {
                Some(model) => model,
                None => continue,
            },
        };
        if !model_matches(registry, target_model, &effective_obs_model) {
            continue;
        }
        let capture_model = (!launched_model_recorded).then_some(target_model);
        if has_served_turn_capture(
            pool,
            registry,
            &tid,
            seq,
            next_upper,
            capture_model,
            obs_provider,
            req_id.as_deref(),
        )
        .await?
        {
            return Ok(Some((obs_provider, obs_billing_mode)));
        }
    }
    Ok(None)
}

async fn legacy_launched_model(
    pool: &PgPool,
    tid: &str,
    obs_seq: i64,
    req_id: Option<&str>,
) -> Result<Option<String>, BoxError> {
    if let Some(req_id) = req_id {
        let model: Option<String> = sqlx::query_scalar(
            "SELECT payload->>'model' FROM events
              WHERE aggregate_id = $1
                AND event_type = 'CodingAgentSettingsChanged'
                AND sequence <= $2
                AND payload->>'request_event_id' = $3
                AND payload->>'model' IS NOT NULL
              ORDER BY sequence DESC
              LIMIT 1",
        )
        .bind(tid)
        .bind(obs_seq)
        .bind(req_id)
        .fetch_optional(pool)
        .await?
        .flatten();
        return Ok(model);
    }
    let model: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'model' FROM events
          WHERE aggregate_id = $1
            AND event_type = 'CodingAgentSettingsChanged'
            AND sequence <= $2
            AND payload->>'model' IS NOT NULL
          ORDER BY sequence DESC
          LIMIT 1",
    )
    .bind(tid)
    .bind(obs_seq)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok(model)
}

#[allow(clippy::too_many_arguments)]
async fn has_served_turn_capture(
    pool: &PgPool,
    registry: &ModelRegistry,
    tid: &str,
    obs_seq: i64,
    next_obs_seq: Option<i64>,
    capture_model: Option<&str>,
    obs_provider: BillingProvider,
    req_id: Option<&str>,
) -> Result<bool, BoxError> {
    let provider_id = obs_provider.id();
    let captures: Vec<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT payload->>'model', payload->>'provider', payload->>'request_event_id'
           FROM events
          WHERE aggregate_id = $1
            AND event_type = 'ContextCaptured'
            AND sequence > $2
            AND ($3::bigint IS NULL OR sequence < $3)
            AND COALESCE(payload->>'purpose', 'turn') = 'turn'",
    )
    .bind(tid)
    .bind(obs_seq)
    .bind(next_obs_seq)
    .fetch_all(pool)
    .await?;

    Ok(captures.into_iter().any(|(model, provider, cap_req_id)| {
        let provider_ok = provider.as_deref() == Some(provider_id);
        let model_ok = capture_model.is_none_or(|expected| {
            model
                .as_deref()
                .is_some_and(|m| model_matches(registry, expected, m))
        });
        let req_ok = match req_id {
            Some(expected) => cap_req_id.as_deref() == Some(expected),
            None => true,
        };
        provider_ok && model_ok && req_ok
    }))
}

/// Only an agent that bills through the workspace's provider routes can move a
/// thread from a plan to metered billing. An agent on its own CLI account cannot.
fn bills_through_workspace_routes(engine: &LucidosEngine, agent: &AgentId) -> bool {
    engine
        .agent_registry()
        .uses_workspace_provider_routes(agent)
}

async fn current_route_billing(
    engine: &LucidosEngine,
    agent: &AgentId,
    model: &str,
) -> BillingAttribution {
    let routes = engine.model_routes();
    match engine.agent_registry().get(agent) {
        Some(driver) => {
            driver
                .billing_attribution(engine.pool(), &routes, Some(model))
                .await
        }
        None => BillingAttribution::default(),
    }
}

async fn attempt_chain_ids(
    pool: &PgPool,
    thread_id: Uuid,
    origin_id: Uuid,
) -> Result<Vec<String>, BoxError> {
    let ids: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE attempts AS (
             SELECT id, event_type, payload, sequence FROM events
              WHERE thread_id = $1 AND id = $2
             UNION ALL
             SELECT e.id, e.event_type, e.payload, e.sequence FROM attempts a
               JOIN events e ON e.id = (a.payload->>'request_event_id')::uuid
              WHERE a.event_type = 'ContinuationRequested' AND a.payload->>'reason' = $3
                AND e.thread_id = $1 AND e.sequence < a.sequence
         )
         SELECT id::text FROM attempts",
    )
    .bind(thread_id)
    .bind(origin_id)
    .bind(OWNER_ALLOWED_START_REASON)
    .fetch_all(pool)
    .await?;
    if ids.is_empty() {
        Ok(vec![origin_id.to_string()])
    } else {
        Ok(ids)
    }
}

async fn has_approved_target(
    pool: &PgPool,
    thread_id: Uuid,
    origin_id: Uuid,
    model: &str,
    target_provider: BillingProvider,
) -> Result<bool, BoxError> {
    let chain = attempt_chain_ids(pool, thread_id, origin_id).await?;
    let rows: Vec<(Value, Value, Option<Value>)> = sqlx::query_as(
        "SELECT q.payload->'permission_request', a.payload->'answer', a.payload->'actor'
           FROM events q
           JOIN events a ON a.aggregate_id = q.aggregate_id
                AND a.sequence > q.sequence
                AND a.event_type = 'UserQuestionAnswered'
                AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id'
          WHERE q.thread_id = $1
            AND q.event_type = 'UserQuestionAsked'
            AND q.payload->'permission_request'->>'action' = $2
            AND q.payload->>'channel' = $3
            AND q.payload->>'request_event_id' = ANY($4::text[])
          ORDER BY a.sequence DESC",
    )
    .bind(thread_id)
    .bind(action_wire(Action::ContinueOnMeteredBilling)?)
    .bind(EventChannel::CODING_AGENT.as_str())
    .bind(&chain)
    .fetch_all(pool)
    .await?;

    for (req_val, ans_val, actor_val) in rows {
        let actor: Option<MessageOrigin> = actor_val
            .map(serde_json::from_value)
            .transpose()
            .ok()
            .flatten();
        if !matches!(actor, Some(MessageOrigin::Device { .. })) {
            continue;
        }
        // INVARIANT: Only the owner's newest answer in the attempt chain speaks for it, so an
        // older grant never outranks the provider the latest tap named.
        let (Ok(request), Ok(answer)) = (
            serde_json::from_value::<PermissionRequest>(req_val),
            serde_json::from_value::<AnswerKind>(ans_val),
        ) else {
            return Ok(false);
        };
        return Ok(grants_target(&request, answer, model, target_provider));
    }
    Ok(false)
}

fn grants_target(
    request: &PermissionRequest,
    answer: AnswerKind,
    model: &str,
    target_provider: BillingProvider,
) -> bool {
    let AnswerKind::Selected { option_id } = answer else {
        return false;
    };
    matches!(
        request.choices.get(&option_id),
        Some(PermissionChoice::Grant { .. })
    ) && request
        .breadth
        .as_deref()
        .and_then(|breadth| MeteredBillingTarget::from_breadth(breadth).ok())
        .is_some_and(|target| {
            target.model == model && target.target_provider == target_provider.id()
        })
}

async fn has_open_metered_billing_card(pool: &PgPool, thread_id: Uuid) -> Result<bool, BoxError> {
    Ok(sqlx::query_scalar(&format!(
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
    .bind(action_wire(Action::ContinueOnMeteredBilling)?)
    .bind(EventChannel::CODING_AGENT.as_str())
    .fetch_one(pool)
    .await?)
}

/// Gate a route-billed coding-agent turn when the caller already holds `turn_start_gate`.
///
/// Returns `Ok(approved_billing_provider)` when the turn may proceed, or
/// `Err(StartAwaitsOwner)` after raising/holding an owner consent card.
pub(crate) async fn gate_holding_turn_start(
    engine: &LucidosEngine,
    thread_id: Uuid,
    origin_id: Uuid,
    coding_agent: CodingAgent,
    model: Option<&str>,
    explicit_effort: Option<&str>,
) -> Result<Option<BillingProvider>, BoxError> {
    let agent = coding_agent.agent_id();
    if !bills_through_workspace_routes(engine, &agent) {
        return Ok(None);
    }
    let Some(model) = model.filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    let current = current_route_billing(engine, &agent, model).await;
    let target = known_provider(&current);
    if let Some(target_provider) = target {
        if current.billing_mode() != BillingMode::TokenMetered {
            return Ok(Some(target_provider));
        }
    }
    let prior =
        latest_served_billing_for_model(engine.pool(), engine.model_registry(), thread_id, model)
            .await?;
    let Some((prior_provider, BillingMode::Plan)) = prior else {
        return Ok(target);
    };
    // INVARIANT: An unpinned launch may reach a metered endpoint, so plan history with
    // unverifiable billing refuses the turn rather than launching without a pin.
    let Some(target_provider) = target else {
        return Err(
            unverified_billing_message(engine.model_registry(), model, prior_provider).into(),
        );
    };
    if has_approved_target(engine.pool(), thread_id, origin_id, model, target_provider).await? {
        return Ok(Some(target_provider));
    }
    if !has_open_metered_billing_card(engine.pool(), thread_id).await? {
        let model_label = model_label_for(engine.model_registry(), model);
        let target = MeteredBillingTarget {
            model: model.to_owned(),
            prior_provider: prior_provider.id().to_owned(),
            target_provider: target_provider.id().to_owned(),
            reasoning_effort_override: explicit_effort.map(str::to_owned),
        };
        let card = metered_billing_card(
            thread_id,
            &model_label,
            prior_provider.label(),
            target_provider.label(),
            &target,
        )?;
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

pub(crate) async fn gate(
    engine: &LucidosEngine,
    thread_id: Uuid,
    origin_id: Uuid,
    coding_agent: CodingAgent,
    model: Option<&str>,
    explicit_effort: Option<&str>,
) -> Result<Option<BillingProvider>, BoxError> {
    if !bills_through_workspace_routes(engine, &coding_agent.agent_id()) {
        return Ok(None);
    }
    let _turn = engine.turn_start_gate.hold(thread_id).await;
    gate_holding_turn_start(
        engine,
        thread_id,
        origin_id,
        coding_agent,
        model,
        explicit_effort,
    )
    .await
}

pub(crate) async fn check_side_question(
    engine: &LucidosEngine,
    thread_id: Uuid,
    agent: &AgentId,
    model: Option<&str>,
) -> Result<Option<BillingProvider>, SideQuestionFailure> {
    if !bills_through_workspace_routes(engine, agent) {
        return Ok(None);
    }
    let Some(model) = model.filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    let current = current_route_billing(engine, agent, model).await;
    let target = known_provider(&current);
    if let Some(target_provider) = target {
        if current.billing_mode() != BillingMode::TokenMetered {
            return Ok(Some(target_provider));
        }
    }
    let prior =
        latest_served_billing_for_model(engine.pool(), engine.model_registry(), thread_id, model)
            .await
            .map_err(|e| {
                SideQuestionFailure::Failed(format!("Could not verify billing history: {e}"))
            })?;
    if !matches!(prior, Some((_, BillingMode::Plan))) {
        return Ok(target);
    }
    Err(SideQuestionFailure::Refused(match target {
        Some(_) => SIDE_QUESTION_REFUSAL,
        None => SIDE_QUESTION_UNVERIFIED_REFUSAL,
    }))
}

fn known_provider(attribution: &BillingAttribution) -> Option<BillingProvider> {
    match attribution {
        BillingAttribution::Known { provider, .. } => Some(*provider),
        _ => None,
    }
}

fn unverified_billing_message(
    registry: &ModelRegistry,
    model: &str,
    prior_provider: BillingProvider,
) -> String {
    format!(
        "Lucidos could not verify which provider would bill {} now. It last ran on {} plan billing. \
         Reconnect {} or pick another model.",
        model_label_for(registry, model),
        prior_provider.label(),
        prior_provider.label(),
    )
}

/// Retire any open `ContinueOnMeteredBilling` card when the user picks a different
/// model in the composer rung picker (called while `turn_start_gate` is held).
pub(crate) async fn retire_open_for_model_change(
    engine: &LucidosEngine,
    thread_id: Uuid,
    new_model: &str,
    actor: Option<MessageOrigin>,
) -> Result<bool, BoxError> {
    let rows: Vec<(String, Option<Uuid>, Value)> = sqlx::query_as(&format!(
        "SELECT q.payload->>'tool_use_id',
                (q.payload->>'request_event_id')::uuid,
                q.payload->'permission_request'
           FROM events q
          WHERE q.aggregate_id = $1
            AND q.event_type IN ({CARD_EVENT_TYPES_SQL})
            AND q.payload->'permission_request'->>'action' = $2
            AND q.payload->>'channel' = $3
            AND NOT {overtaken}
            AND NOT EXISTS (SELECT 1 FROM events a
                WHERE a.aggregate_id = q.aggregate_id AND a.sequence > q.sequence
                  AND a.event_type = 'UserQuestionAnswered'
                  AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id')
          ORDER BY q.sequence",
        overtaken = overtaken_trigger_start_sql("q"),
    ))
    .bind(thread_id.to_string())
    .bind(action_wire(Action::ContinueOnMeteredBilling)?)
    .bind(EventChannel::CODING_AGENT.as_str())
    .fetch_all(engine.pool())
    .await?;

    let mut retired = false;
    for (tool_use_id, origin_id, req_val) in rows {
        let Ok(request) = serde_json::from_value::<PermissionRequest>(req_val) else {
            continue;
        };
        let Some(breadth) = request.breadth.as_deref() else {
            continue;
        };
        let Ok(target) = MeteredBillingTarget::from_breadth(breadth) else {
            continue;
        };
        if target.model == new_model {
            continue;
        }
        let persisted = engine
            .event_bus
            .emit_card_answer(
                thread_id,
                ThreadEvent::UserQuestionAnswered {
                    tool_use_id: tool_use_id.clone(),
                    answer: AnswerKind::Superseded,
                    quiet: false,
                    compose: None,
                },
                EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    ..EventMeta::NONE
                },
                None,
                Vec::new(),
            )
            .await?;
        if persisted {
            retired = true;
            crate::engine::thread_events::emit_response_canceled(
                &engine.event_bus,
                engine.pool(),
                thread_id,
                CancelCause::UserStop,
                String::new(),
                Vec::new(),
                None,
                None,
                EventMeta {
                    request_event_id: origin_id,
                    channel: Some(EventChannel::CODING_AGENT),
                    actor: actor.clone(),
                    ..EventMeta::NONE
                },
                "[SpawnGate] ResponseCanceled (metered billing model re-pick)",
            )
            .await;
        }
    }
    Ok(retired)
}

type AnsweredStart = (Uuid, String, Uuid, Value, Value, Option<Value>);

async fn answered_starts(
    engine: &LucidosEngine,
    thread_id: Option<Uuid>,
    card_id: Option<&str>,
) -> Result<Vec<AnsweredStart>, BoxError> {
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
    .bind(action_wire(Action::ContinueOnMeteredBilling)?)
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
        Err(e) => crate::log_legacy!("[SpawnGate] Could not recover metered billing answers: {e}"),
    }
}

pub(crate) async fn settle_answer(engine: &LucidosEngine, thread_id: Uuid, card_id: &str) {
    if let Err(e) = act_on_answer(engine, thread_id, card_id).await {
        crate::log_legacy!(
            "[SpawnGate] Could not settle metered billing card {card_id} on thread {thread_id}: {e}"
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
        AnswerKind::Superseded => return Ok(()),
        AnswerKind::Canceled => false,
        AnswerKind::Selected { option_id }
            if matches!(actor, Some(MessageOrigin::Device { .. })) =>
        {
            match request.choices.get(&option_id) {
                Some(PermissionChoice::Grant { .. }) => true,
                Some(PermissionChoice::Refuse) => false,
                _ => return Err("Invalid metered billing choice".into()),
            }
        }
        _ => return Err("Invalid metered billing answer".into()),
    };
    let meta = EventMeta {
        request_event_id: Some(origin_id),
        channel: Some(EventChannel::CODING_AGENT),
        actor,
        ..EventMeta::NONE
    };
    if allowed {
        // INVARIANT: The dispatcher waits for a starting claim to release, then runs the live gate.
        // That gate re-verifies the target provider and raises a replacement card if it drifted.
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ContinuationRequested {
                    reason: OWNER_ALLOWED_START_REASON.into(),
                },
                meta,
            })
            .await?
            .ok_or("The metered billing continuation did not persist")?;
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
            "[SpawnGate] ResponseCanceled (metered billing)",
        )
        .await;
    }
    Ok(())
}

#[cfg(test)]
#[path = "spawn_gate_metered_billing_tests.rs"]
mod tests;
