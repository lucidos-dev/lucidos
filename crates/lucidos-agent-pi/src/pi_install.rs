//! Owner-only Settings controls for the machine-wide managed pi.
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::managed_binary::{InstallError, Status};
use crate::managed;
use crate::runtime::agent_driver::AgentRouteContext;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};

fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": message.into() }))).into_response()
}

fn error(error: InstallError) -> Response {
    api_error(
        if matches!(error, InstallError::Busy) {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        },
        managed::spec().error_message(&error),
    )
}

async fn status(State(state): State<AgentRouteContext>) -> Result<Json<Status>, Response> {
    status_at(&state, &managed::root().map_err(error)?)
        .await
        .map(Json)
}

async fn status_at(state: &AgentRouteContext, root: &std::path::Path) -> Result<Status, Response> {
    let path = crate::prefs::CODING_AGENT_PI_PATH
        .try_read(&state.pool)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut status = managed::spec().status(
        root,
        path.as_deref(),
        managed::settings_provider_available(root, &state.engine.model_routes()).await,
        managed::spec().archive.is_some(),
    );
    if path.is_some() {
        if let Some(binary) = &status.path {
            status.installed_version = state.engine.probe_coding_agent_version("Pi", binary).await;
        }
    }
    Ok(status)
}

const OWNER_MESSAGE: &str =
    "Only the owner installs or removes managed Pi, in Settings → Coding agents. An agent cannot do this.";

async fn install(
    State(state): State<AgentRouteContext>,
    headers: HeaderMap,
) -> Result<Json<Status>, Response> {
    (state.attest_owner)(&headers, OWNER_MESSAGE).map_err(|response| *response)?;
    let root = managed::root().map_err(error)?;
    install_at(
        &state,
        &headers,
        &root,
        &managed::spec().download_source(&root),
    )
    .await
}

async fn install_at(
    state: &AgentRouteContext,
    headers: &HeaderMap,
    root: &std::path::Path,
    base: &str,
) -> Result<Json<Status>, Response> {
    let actor = (state.owner_actor)(headers.clone(), OWNER_MESSAGE).await?;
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
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(error)?;
    status_at(state, root).await.map(Json)
}

async fn remove(
    State(state): State<AgentRouteContext>,
    headers: HeaderMap,
) -> Result<Json<Status>, Response> {
    (state.attest_owner)(&headers, OWNER_MESSAGE).map_err(|response| *response)?;
    remove_at(&state, &headers, &managed::root().map_err(error)?).await
}

async fn remove_at(
    state: &AgentRouteContext,
    headers: &HeaderMap,
    root: &std::path::Path,
) -> Result<Json<Status>, Response> {
    let actor = (state.owner_actor)(headers.clone(), OWNER_MESSAGE).await?;
    managed::spec().remove(root).map_err(error)?;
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

pub(super) fn router(context: AgentRouteContext) -> Router {
    Router::new()
        .route("/coding-agents/pi/status", get(status))
        .route("/coding-agents/pi/install", post(install))
        .route("/coding-agents/pi/remove", post(remove))
        .with_state(context)
}

#[cfg(test)]
#[path = "pi_install_tests.rs"]
pub(crate) mod tests;
