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

const SIGN_IN_AGENT_REFUSAL: &str = "Only the owner can sign in to GitHub Copilot, because models \
     then run on that account. Ask the user to open Settings → Providers → GitHub Copilot.";

async fn device_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<DeviceStartRequest>>,
) -> Result<Json<GitHubCopilotSignInState>, ApiError> {
    super::actor::require_attested_owner(&headers, SIGN_IN_AGENT_REFUSAL)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::gateway_stamp::test_support::stamped_device_headers;
    use crate::api::permission_requests::test_fixtures::{agent_headers, permission_test_state};
    use crate::test_support::{boot_mock_engine, setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn only_the_attested_owner_starts_a_sign_in() {
        let (pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
        let start = |headers: HeaderMap| {
            let state = state.clone();
            async move {
                let body = DeviceStartRequest {
                    domain: Some("evil.example".into()),
                };
                device_start(State(state), headers, Some(Json(body)))
                    .await
                    .map(|_| ())
                    .expect_err("a foreign address never starts a sign-in")
            }
        };

        let agent = start(agent_headers(Some(uuid::Uuid::new_v4()))).await;
        let unattested = start(HeaderMap::new()).await;
        let owner = start(stamped_device_headers("owner-phone")).await;

        pool.close().await;
        teardown_test_db(&db).await;
        assert_eq!(agent.status, StatusCode::FORBIDDEN);
        assert!(
            agent.message.contains("Settings → Providers"),
            "{}",
            agent.message
        );
        assert_eq!(unattested.status, StatusCode::FORBIDDEN);
        assert_eq!(owner.status, StatusCode::BAD_REQUEST, "{}", owner.message);
        assert!(owner.message.contains(".ghe.com"), "{}", owner.message);
    }
}
