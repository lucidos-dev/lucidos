use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};

use super::error::ApiError;
use super::AppState;
use crate::core::oauth::CallbackRoute;
use crate::core::oauth_callback::{browser_for_device, BrowserContext};
use crate::engine::provider_host::{ChatGptPlanStatus, StartedSignIn};
use crate::llm::provider_factory::SignOutOutcome;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/providers/chatgpt-plan", get(status))
        .route("/providers/chatgpt-plan/sign-in", post(sign_in))
        .route("/providers/chatgpt-plan/sign-out", post(sign_out))
}

async fn status(State(state): State<AppState>) -> Result<Json<ChatGptPlanStatus>, ApiError> {
    state
        .engine
        .workspace_providers
        .chatgpt_plan_status(&state.pool, &state.engine.provider_context)
        .await
        .map(Json)
        .map_err(ApiError::db)
}

fn requesting_browser(
    browser: Option<Extension<BrowserContext>>,
    headers: &HeaderMap,
) -> Option<BrowserContext> {
    browser.map(|b| b.0).or_else(|| {
        headers
            .get(crate::core::subprocess_origin::HEADER_DEVICE_ID)
            .and_then(|v| v.to_str().ok())
            .and_then(browser_for_device)
    })
}

async fn sign_in(
    State(state): State<AppState>,
    browser: Option<Extension<BrowserContext>>,
    headers: HeaderMap,
) -> Result<Json<StartedSignIn>, ApiError> {
    let actor = super::actor::require_user_actor(&headers, &state.pool, None).await?;
    let route = CallbackRoute::for_browser(requesting_browser(browser, &headers));
    state
        .engine
        .workspace_providers
        .chatgpt_plan_sign_in(
            &state.pool,
            &state.engine.event_bus,
            &state.engine.workspace_name(),
            route,
            Some(actor),
        )
        .await
        .map(Json)
        .map_err(|e| ApiError::bad_request(e.to_string()))
}

#[derive(serde::Deserialize)]
struct SignOutParams {
    #[serde(default)]
    forget_account: bool,
}

async fn sign_out(
    State(state): State<AppState>,
    Query(params): Query<SignOutParams>,
    headers: HeaderMap,
) -> Result<Json<SignOutOutcome>, ApiError> {
    let actor = super::actor::require_user_actor(&headers, &state.pool, None).await?;
    state
        .engine
        .workspace_providers
        .chatgpt_plan_sign_out(
            &state.pool,
            &state.engine.event_bus,
            params.forget_account,
            Some(actor),
        )
        .await
        .map(Json)
        .map_err(|e| ApiError::internal(e.to_string()))
}
