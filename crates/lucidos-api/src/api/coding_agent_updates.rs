//! Settings and header controls for managed coding agents.

use std::collections::HashSet;

use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;

use super::{actor, error::ApiError, AppState};
use crate::engine::coding_agent_updates::{self as updates, AgentUpdateStatus, AgentVersion};
use crate::engine::managed_binary::InstallError;
use crate::engine::thread_events::MessageOrigin;

const OWNER_MESSAGE: &str =
    "Only the owner can check, install, remove, or skip coding agent updates in Settings → Coding agents.";

async fn owner(state: &AppState, headers: &HeaderMap) -> Result<MessageOrigin, ApiError> {
    actor::require_attested_owner(headers, OWNER_MESSAGE)?;
    actor::require_user_actor(headers, &state.pool, None).await
}

fn internal(error: impl std::fmt::Display) -> ApiError {
    ApiError::internal(error.to_string())
}

fn install_error(error: InstallError) -> ApiError {
    if matches!(error, InstallError::Busy) {
        ApiError::new(StatusCode::CONFLICT, error.to_string())
    } else {
        ApiError::bad_request(error.to_string())
    }
}

async fn list(State(state): State<AppState>) -> Result<Json<Vec<AgentUpdateStatus>>, ApiError> {
    updates::statuses(&state.engine)
        .await
        .map(Json)
        .map_err(internal)
}

async fn check(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    owner(&state, &headers).await?;
    updates::check(&state.engine, true).await.map_err(|error| {
        match error.downcast::<InstallError>() {
            Ok(install) => install_error(*install),
            Err(error) => internal(error),
        }
    })?;
    Ok(StatusCode::NO_CONTENT)
}

fn validate_versions(state: &AppState, versions: &[AgentVersion]) -> Result<(), ApiError> {
    let mut seen = HashSet::new();
    if versions.is_empty()
        || versions.iter().any(|item| {
            !updates::supported(&state.engine, &item.agent) || !seen.insert(item.agent.as_str())
        })
    {
        return Err(ApiError::bad_request(
            "Supply one version for each selected coding agent",
        ));
    }
    Ok(())
}

async fn skip(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(versions): Json<Vec<AgentVersion>>,
) -> Result<StatusCode, ApiError> {
    owner(&state, &headers).await?;
    validate_versions(&state, &versions)?;
    updates::skip(&state.engine, &versions)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct InstallRequest {
    version: Option<semver::Version>,
}

async fn install(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent): Path<String>,
    request: Option<Json<InstallRequest>>,
) -> Result<StatusCode, ApiError> {
    let actor = owner(&state, &headers).await?;
    if !updates::supported(&state.engine, &agent) {
        return Err(ApiError::not_found("Unknown managed coding agent"));
    }
    let version = request.and_then(|Json(body)| body.version);
    // INVARIANT: A device disconnect does not cut a machine-wide install.
    tokio::spawn(async move {
        updates::install(&state.engine, &agent, version.as_ref(), Some(actor)).await
    })
    .await
    .map_err(internal)?
    .map_err(install_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn install_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(versions): Json<Vec<AgentVersion>>,
) -> Result<StatusCode, ApiError> {
    let actor = owner(&state, &headers).await?;
    validate_versions(&state, &versions)?;
    tokio::spawn(async move {
        let results = futures::future::join_all(versions.iter().map(|item| {
            let engine = &state.engine;
            let actor = actor.clone();
            async move {
                let result =
                    updates::install(engine, &item.agent, Some(&item.version), Some(actor)).await;
                (item, result)
            }
        }))
        .await;
        let errors: Vec<_> = results
            .into_iter()
            .filter_map(|(item, result)| {
                result.err().map(|error| {
                    let driver = state.engine.agent_registry().get_by_str(&item.agent);
                    error.describe(
                        driver.map_or(item.agent.as_str(), |driver| driver.display_name()),
                    )
                })
            })
            .collect();
        if errors.is_empty() {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(ApiError::bad_request(errors.join("\n")))
        }
    })
    .await
    .map_err(internal)?
}

async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent): Path<String>,
) -> Result<StatusCode, ApiError> {
    let actor = owner(&state, &headers).await?;
    if !updates::supported(&state.engine, &agent) {
        return Err(ApiError::not_found("Unknown managed coding agent"));
    }
    updates::remove(&state.engine, &agent, actor)
        .await
        .map_err(install_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/coding-agents/updates", get(list))
        .route("/coding-agents/updates/check", post(check))
        .route("/coding-agents/updates/skip", post(skip))
        .route("/coding-agents/updates/install-all", post(install_all))
        .route("/coding-agents/:agent/install", post(install))
        .route("/coding-agents/:agent/remove", post(remove))
        .layer(DefaultBodyLimit::max(16 * 1024))
}
