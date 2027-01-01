use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use uuid::Uuid;

use super::error::ApiError;
use super::AppState;
use crate::engine::ports::boot::{
    ConfigUndoCheck, ConfigUndoError, ConfigUndoNeed, ConfigUndoOutcome,
};

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/config-changes/:event_id/undo", post(undo))
}

async fn undo(
    State(state): State<AppState>,
    Path(event_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None).await?;
    let need = match state
        .engine
        .config_undo_need(event_id)
        .await
        .map_err(undo_error)?
    {
        ConfigUndoCheck::NotFound => return Err(not_found()),
        ConfigUndoCheck::NotUndoable => return Err(not_undoable()),
        ConfigUndoCheck::Needs(need) => need,
    };
    require_direct_authority(&state, &headers, &need).await?;
    match state
        .engine
        .undo_config_change(event_id, actor, &need)
        .await
        .map_err(undo_error)?
    {
        ConfigUndoOutcome::Undone => Ok(Json(serde_json::json!({ "undone": true }))),
        ConfigUndoOutcome::NotFound => Err(not_found()),
        ConfigUndoOutcome::NotUndoable => Err(not_undoable()),
        ConfigUndoOutcome::MovedOn => Err(ApiError::new(
            StatusCode::CONFLICT,
            "The config has changed since, so there is nothing to undo.",
        )
        .with_reason("moved_on")),
    }
}

/// INVARIANT: Each arm runs the check of the route that makes the same change
/// directly, so an undo never does what its caller could not.
async fn require_direct_authority(
    state: &AppState,
    headers: &HeaderMap,
    need: &ConfigUndoNeed,
) -> Result<(), ApiError> {
    let forbidden = |reason: String| ApiError::new(StatusCode::FORBIDDEN, reason);
    match need {
        ConfigUndoNeed::Caller => Ok(()),
        ConfigUndoNeed::PermissionGrant => {
            super::thread_reach::require_owner_for_permission_grant(headers)
        }
        ConfigUndoNeed::ServiceAccount => {
            super::onepassword::require_owner(state, headers).await?;
            Ok(())
        }
        ConfigUndoNeed::CredentialEnvName(name) => {
            super::settings::validate_env_name_for(headers, name)
                .map_err(|rejection| forbidden(rejection.message(name)))
        }
        ConfigUndoNeed::Trigger(trigger) => {
            super::triggers::refuse_unowned_grant(headers, trigger.owner_grant)?;
            super::triggers::refuse_agent_trigger_raise(state, headers, trigger.ceiling)
                .await
                .map_err(forbidden)?;
            let Some(pick) = &trigger.chat_pick else {
                return Ok(());
            };
            super::triggers::refuse_agent_chat_pick(
                state,
                headers,
                pick.model.as_deref(),
                pick.reasoning_effort.as_deref(),
                pick.provider.as_deref(),
                pick.continuing,
            )
            .await
            .map_err(forbidden)
        }
    }
}

fn not_found() -> ApiError {
    ApiError::not_found("No config change has this event id.")
}

fn not_undoable() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "This change cannot be undone. Change it back by hand.",
    )
    .with_reason("not_undoable")
}

fn undo_error(error: ConfigUndoError) -> ApiError {
    match error {
        ConfigUndoError::Db(e) => ApiError::db(e),
        ConfigUndoError::Apply(msg) => ApiError::internal(msg),
    }
}
