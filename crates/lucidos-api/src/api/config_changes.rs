use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use uuid::Uuid;

use super::error::ApiError;
use super::AppState;
use crate::engine::ports::boot::{ConfigUndoError, ConfigUndoOutcome};

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/config-changes/:event_id/undo", post(undo))
}

async fn undo(
    State(state): State<AppState>,
    Path(event_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None).await?;
    let owner_permitted = super::triggers::refuse_unowned_grant(&headers, true).is_ok();
    match state
        .engine
        .undo_config_change(event_id, actor, owner_permitted)
        .await
    {
        Ok(ConfigUndoOutcome::Undone) => Ok(Json(serde_json::json!({ "undone": true }))),
        Ok(ConfigUndoOutcome::NotFound) => {
            Err(ApiError::not_found("No config change has this event id."))
        }
        Ok(ConfigUndoOutcome::NotUndoable) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "This change cannot be undone. Change it back by hand.",
        )
        .with_reason("not_undoable")),
        Ok(ConfigUndoOutcome::NeedsOwner) => {
            super::triggers::refuse_unowned_grant(&headers, true)?;
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "Only the owner can undo this trigger change.",
            ))
        }
        Ok(ConfigUndoOutcome::MovedOn) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "The config has changed since, so there is nothing to undo.",
        )
        .with_reason("moved_on")),
        Err(ConfigUndoError::Db(e)) => Err(ApiError::db(e)),
        Err(ConfigUndoError::Apply(msg)) => Err(ApiError::internal(msg)),
    }
}
