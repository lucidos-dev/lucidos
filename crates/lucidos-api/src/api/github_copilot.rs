use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use super::error::ApiError;
use super::AppState;
use crate::engine::provider_host::{GitHubCopilotSignInState, GitHubCopilotStatus};
use crate::llm::github_copilot::normalize_enterprise_domain;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/providers/github-copilot/status", get(status))
        .route("/providers/github-copilot/device/start", post(device_start))
        .route("/providers/github-copilot/device/poll", post(device_poll))
        .route("/providers/github-copilot/sign-out", post(sign_out))
}

async fn status(State(state): State<AppState>) -> Result<Json<GitHubCopilotStatus>, ApiError> {
    state
        .engine
        .workspace_providers
        .github_copilot_status(&state.pool)
        .await
        .map(Json)
        .map_err(|e| ApiError::internal(e.to_string()))
}

#[derive(Default, Deserialize)]
struct DeviceStartRequest {
    #[serde(default)]
    domain: Option<String>,
}

async fn device_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<DeviceStartRequest>>,
) -> Result<Json<GitHubCopilotSignInState>, ApiError> {
    let actor = super::actor::require_user_actor(&headers, &state.pool, None).await?;
    let raw_domain = body.and_then(|Json(req)| req.domain);
    let normalized =
        normalize_enterprise_domain(raw_domain.as_deref()).map_err(ApiError::bad_request)?;
    state
        .engine
        .workspace_providers
        .github_copilot_device_start(
            &state.pool,
            &state.engine.event_bus,
            normalized,
            Some(actor),
        )
        .await
        .map(Json)
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))
}

async fn device_poll(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<GitHubCopilotStatus>, ApiError> {
    let actor = super::actor::require_user_actor(&headers, &state.pool, None).await?;
    state
        .engine
        .workspace_providers
        .github_copilot_device_poll(&state.pool, &state.engine.event_bus, Some(actor))
        .await
        .map(Json)
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))
}

async fn sign_out(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = super::actor::require_user_actor(&headers, &state.pool, None).await?;
    let signed_out = state
        .engine
        .workspace_providers
        .github_copilot_sign_out(&state.pool, &state.engine.event_bus, Some(actor))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(serde_json::json!({ "signed_out": signed_out })))
}
