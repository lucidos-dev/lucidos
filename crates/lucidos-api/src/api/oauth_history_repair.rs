use super::{
    permission_requests::{self, Ask},
    ApiError, AppState,
};
use crate::core::store::oauth_history_repair::{self, RepairError, RepairMode, RepairSelection};
use crate::engine::{
    event_bus::EventBus,
    permission::{live_permission, spend, thread_user, Lifetime, PermissionRow},
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    expected_workspace_id: String,
    thread_id: Uuid,
    first_sequence: i64,
    last_sequence: i64,
    #[serde(default)]
    apply: bool,
}

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/maintenance/oauth-history-repair", post(repair))
}

async fn repair(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Result<Response, ApiError> {
    // A process can ask only on its own authenticated thread. Neither a
    // local token nor an agent origin alone gives access to the scan.
    let caller = permission_requests::calling_agent_thread(&headers)?;
    let workspace = super::snapshots::restore_workspace_identity()?;
    run_selection(&state.engine.event_bus, caller, &workspace, request).await
}

async fn run_selection(
    bus: &EventBus,
    caller: Uuid,
    workspace: &str,
    request: Request,
) -> Result<Response, ApiError> {
    if request.expected_workspace_id != workspace {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "OAuth history repair workspace does not match",
        ));
    }
    let selection = RepairSelection::new(
        request.thread_id,
        request.first_sequence,
        request.last_sequence,
    )
    .map_err(repair_error)?;
    let mode = if request.apply {
        RepairMode::Apply
    } else {
        RepairMode::DryRun
    };
    let ask = permission_requests::oauth_history_repair_ask(workspace, selection, mode);
    let Some(grant) = find_grant(bus, caller, &ask).await? else {
        let request_id = permission_requests::prepare(bus, caller, ask).await?;
        return Ok(permission_requests::permission_required(&request_id));
    };
    if !spend(bus, &grant).await {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "OAuth history repair approval could not be spent",
        ));
    }
    let report = oauth_history_repair::repair(bus.pool(), selection, mode)
        .await
        .map_err(repair_error)?;
    // Log only the bound scope and committed counts. Authority is already
    // recorded by the permission grant/spend, even if the operation failed.
    log_legacy!("[OAuthHistoryRepair] workspace={} thread={} range={}..={} mode={} permission={} scanned={} matched={} changed={} preview_matched={} preview_changed={}",
        workspace, selection.thread(), selection.first(), selection.last(), mode.as_str(), grant.permission_id,
        report.scanned_events, report.matched_events, report.changed_events, report.preview_matched, report.preview_changed);
    Ok(Json(report).into_response())
}

async fn find_grant(
    bus: &EventBus,
    caller: Uuid,
    ask: &Ask,
) -> Result<Option<PermissionRow>, ApiError> {
    let grant = live_permission(
        bus.pool(),
        &thread_user(caller),
        ask.action,
        Some(&ask.breadth),
    )
    .await
    .map_err(|_| ApiError::internal("OAuth history repair approval unavailable"))?;
    Ok(grant.filter(|row| {
        row.lifetime == Lifetime::Once.wire()
            && row.granted_in_thread_id == Some(caller)
            && row.holder_kind == "thread"
            && row.holder_id.as_deref() == Some(caller.to_string().as_str())
            && row.breadth.as_deref() == Some(ask.breadth.as_str())
    }))
}

fn repair_error(error: RepairError) -> ApiError {
    let status = match &error {
        RepairError::InvalidRange | RepairError::TooManyRows => StatusCode::BAD_REQUEST,
        RepairError::ThreadNotFound => StatusCode::NOT_FOUND,
        RepairError::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    ApiError::new(status, error.to_string())
}

#[cfg(test)]
#[path = "oauth_history_repair_tests.rs"]
mod tests;
