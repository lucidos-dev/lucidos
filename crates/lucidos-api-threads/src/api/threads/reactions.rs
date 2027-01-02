use super::actions::refuse_an_agent_from_another_thread;
use crate::api::{actor::require_user_actor, error::ApiError, AppState};
use crate::engine::thread_events::MessageOrigin;
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use lucidos_core::engine::event_bus::reactions::{ReactionAdd, Refusal};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

async fn caller(
    state: &AppState,
    headers: &HeaderMap,
    thread: Uuid,
) -> Result<MessageOrigin, ApiError> {
    if !crate::core::prefs::REACTIONS_ENABLED
        .read(&state.pool)
        .await
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Emoji reactions are off. Turn them on in Settings, under Appearance & Behavior.",
        ));
    }
    refuse_an_agent_from_another_thread(
        headers,
        thread,
        "Agents can only react in their own thread.",
    )
    .map_err(|(status, message)| ApiError::new(status, message))?;
    require_user_actor(headers, &state.pool, None).await
}

fn error(err: Box<dyn std::error::Error + Send + Sync>) -> ApiError {
    let status = match err.downcast_ref::<Refusal>() {
        Some(Refusal::Forbidden) => StatusCode::FORBIDDEN,
        Some(Refusal::Conflict) => StatusCode::CONFLICT,
        Some(Refusal::NotFound) => StatusCode::NOT_FOUND,
        Some(Refusal::Invalid(_)) => StatusCode::BAD_REQUEST,
        None => return ApiError::internal(format!("Could not process reactions: {err}")),
    };
    ApiError::new(status, err.to_string())
}

pub(super) async fn list(
    State(state): State<AppState>,
    Path(thread): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let actor = caller(&state, &headers, thread).await?;
    let groups = state
        .engine
        .event_bus
        .reactions(thread, &actor)
        .await
        .map_err(error)?;
    let current_target = state
        .engine
        .event_bus
        .current_reaction_target(thread, &actor)
        .await
        .map_err(error)?;
    Ok(Json(
        json!({"reactions":groups, "current_target":current_target}),
    ))
}

pub(super) async fn add(
    State(state): State<AppState>,
    Path(thread): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<ReactionAdd>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let actor = caller(&state, &headers, thread).await?;
    let Json(add) = body.map_err(|e| ApiError::bad_request(e.to_string()))?;
    let id = state
        .engine
        .event_bus
        .add_reaction(thread, actor, add)
        .await
        .map_err(error)?;
    Ok(Json(json!({"reaction_event_id":id})))
}

#[derive(Serialize, Deserialize)]
pub(super) struct Remove {
    reaction_event_ids: Vec<Uuid>,
}

pub(super) async fn remove(
    State(state): State<AppState>,
    Path(thread): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<Remove>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let actor = caller(&state, &headers, thread).await?;
    let Json(remove) = body.map_err(|e| ApiError::bad_request(e.to_string()))?;
    state
        .engine
        .event_bus
        .remove_reactions(thread, actor, remove.reaction_event_ids)
        .await
        .map_err(error)?;
    Ok(Json(json!({"status":"ok"})))
}
