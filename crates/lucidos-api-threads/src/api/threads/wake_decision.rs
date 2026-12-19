use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};

use crate::api::AppState;
use crate::engine::ports::chat::{record_wake_decision, WakeDecision};
use crate::engine::thread_events::{ActorMode, EventMeta, MessageOrigin, ThreadEvent, WakeMode};
use crate::llm::tools::WAKE_ARG;

use super::actions::refuse_an_agent_from_another_thread;
use super::parse_thread_id;

pub(super) const WAKE_DECISION_IS_THE_CALLERS: &str = "A thread can only decide whether its \
    own report wakes its parent, and the id in the path is not the calling thread. Drop the \
    id: `lucidos wake-parent` already acts on the thread you are running in.";

#[derive(serde::Deserialize)]
pub(in crate::api) struct WakeDecisionBody {
    wake: bool,
    #[serde(default)]
    decision: bool,
}

pub(in crate::api) async fn record_thread_wake_decision(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<WakeDecisionBody>, JsonRejection>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let thread_uuid = parse_thread_id(&thread_id)?;
    refuse_an_agent_from_another_thread(&headers, thread_uuid, WAKE_DECISION_IS_THE_CALLERS)?;
    let Json(body) = body.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!(
                "The body must be {{\"{WAKE_ARG}\": true}} or {{\"{WAKE_ARG}\": false}}: \
                 whether your parent must act on this turn's report now. {e}"
            ),
        )
    })?;
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None)
        .await
        .map_err(|e| (e.status, e.message))?;
    if body.decision {
        if !body.wake {
            return Err((
                StatusCode::BAD_REQUEST,
                "A decision report needs `wake: true`.".into(),
            ));
        }
        return record_decision_report(&state, thread_uuid, actor).await;
    }
    let row: Option<(Option<uuid::Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT parent_thread_id, wake_mode FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_uuid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some((Some(_), Some(mode))) = &row {
        if let Some(mode) = WakeMode::parse(mode) {
            return Ok(Json(serde_json::json!({
                "status": "declared",
                "message": WakeDecision::declared_ack(mode),
            })));
        }
    }
    match row.map(|(parent, _)| parent) {
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                format!("No thread {thread_id} in this workspace."),
            ))
        }
        Some(None) => {
            return Err((
                StatusCode::CONFLICT,
                "This thread has no parent thread to wake. Only a sub-thread decides whether \
                 its report wakes its parent."
                    .to_string(),
            ))
        }
        Some(Some(_)) => {}
    }
    let decision = WakeDecision::from_wake(body.wake);
    record_wake_decision(&state.engine.event_bus, thread_uuid, decision, Some(actor))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "status": match decision {
            WakeDecision::Requested => "wake",
            WakeDecision::NotRequested => "file",
        },
        "message": decision.ack(),
    })))
}

async fn record_decision_report(
    state: &AppState,
    thread_id: uuid::Uuid,
    actor: MessageOrigin,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !matches!(actor, MessageOrigin::Api { mode: ActorMode::Agent, source_thread_id: Some(id), .. } if id == thread_id)
    {
        return Err((
            StatusCode::FORBIDDEN,
            "Only an authenticated integrated sub-thread can report its own decision.".into(),
        ));
    }
    const REFUSAL: &str = "A decision report needs an active integrated sub-thread owing a report in `wake` or `wake-when-all-done` mode.";
    let recorded = state.engine.event_bus.emit_with_meta_and_mutation(
        thread_id,
        ThreadEvent::ParentWakeRequested { decision: true },
        EventMeta::with_actor(Some(actor)),
        move |tx| Box::pin(async move {
            let allowed: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM thread_summaries WHERE thread_id = $1 \
                   AND is_coding_agent AND coding_agent_integrated AND parent_callback_pending \
                   AND parent_thread_id IS NOT NULL AND successor_thread_id IS NULL \
                   AND NOT is_stopped_child AND wake_mode IN ($2, $3) AND status = ANY($4))"
            )
            .bind(thread_id)
            .bind(WakeMode::Wake.as_str())
            .bind(WakeMode::WakeWhenAllDone.as_str())
            .bind(crate::core::store::active_thread_statuses())
            .fetch_one(tx)
            .await?;
            if !allowed {
                return Err(sqlx::Error::InvalidArgument(REFUSAL.into()));
            }
            Ok(())
        }),
    ).await.map_err(|error| {
        if matches!(error.downcast_ref::<sqlx::Error>(), Some(sqlx::Error::InvalidArgument(message)) if message == REFUSAL) {
            (StatusCode::CONFLICT, REFUSAL.into())
        } else {
            (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        }
    })?;
    if !recorded {
        return Err((StatusCode::CONFLICT, REFUSAL.into()));
    }
    Ok(Json(serde_json::json!({
        "status": "decision",
        "message": "Recorded a decision report for this turn. End with the choice and options. The report does not hand up a commit. An event wait still takes precedence.",
    })))
}
