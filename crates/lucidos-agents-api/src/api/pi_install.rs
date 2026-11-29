//! Owner-only Settings controls for the machine-wide managed pi.
use super::{error::ApiError, AppState};
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::pi_install::{self, managed};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};

fn error(error: pi_install::InstallError) -> ApiError {
    ApiError::new(
        if matches!(error, pi_install::InstallError::Busy) {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        },
        error.to_string(),
    )
}

async fn status(State(state): State<AppState>) -> Result<Json<managed::Status>, ApiError> {
    status_at(&state, &managed::root().map_err(error)?)
        .await
        .map(Json)
}

async fn status_at(state: &AppState, root: &std::path::Path) -> Result<managed::Status, ApiError> {
    let path = crate::core::prefs::CODING_AGENT_PI_PATH
        .try_read(&state.pool)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut status = managed::status(
        root,
        path.as_deref(),
        managed::settings_provider_available(root, &state.engine.model_routes()).await,
        pi_install::pin::for_target().is_some(),
    );
    if let Some(path) = path {
        let binary = state
            .engine
            .agent_backend
            .detect_agent_binary_with_version(crate::runtime::CodingAgent::Pi, Some(&path))
            .await;
        status.installed_version = binary.version;
    }
    Ok(status)
}

fn require_owner(headers: &HeaderMap) -> Result<(), ApiError> {
    super::actor::require_attested_owner(headers,
        "Only the owner installs or removes managed Pi, in Settings → Coding agents. An agent cannot do this.")
}

async fn install(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<managed::Status>, ApiError> {
    require_owner(&headers)?;
    let root = managed::root().map_err(error)?;
    install_at(&state, &headers, &root, &managed::download_source(&root)).await
}

async fn install_at(
    state: &AppState,
    headers: &HeaderMap,
    root: &std::path::Path,
    base: &str,
) -> Result<Json<managed::Status>, ApiError> {
    require_owner(headers)?;
    let actor = super::actor::require_user_actor(headers, &state.pool, None).await?;
    // INVARIANT: The install runs in its own task. A caller that disconnects must
    // not cut it before its terminal event, which every other client waits for.
    let install = {
        let (state, root, base) = (state.clone(), root.to_path_buf(), base.to_owned());
        tokio::spawn(async move {
            managed::install(&root, &base, false, &state.engine.event_bus, Some(actor)).await
        })
    };
    install
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(error)?;
    status_at(state, root).await.map(Json)
}

async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<managed::Status>, ApiError> {
    require_owner(&headers)?;
    remove_at(&state, &headers, &managed::root().map_err(error)?).await
}

async fn remove_at(
    state: &AppState,
    headers: &HeaderMap,
    root: &std::path::Path,
) -> Result<Json<managed::Status>, ApiError> {
    require_owner(headers)?;
    let actor = super::actor::require_user_actor(headers, &state.pool, None).await?;
    managed::remove(root).map_err(error)?;
    state
        .engine
        .event_bus
        .emit_or_log(
            BusEvent::System(SystemEvent::PiRemoved { actor: Some(actor) }),
            "[Pi] PiRemoved",
        )
        .await;
    status_at(state, root).await.map(Json)
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/coding-agents/pi/status", get(status))
        .route("/coding-agents/pi/install", post(install))
        .route("/coding-agents/pi/remove", post(remove))
}

#[cfg(test)]
#[path = "pi_install_tests.rs"]
mod tests;
