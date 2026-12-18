use crate::api::{
    gateway_stamp,
    permission_requests::{self, Spent},
    ApiError, AppState,
};
use crate::core::subprocess_origin::{subprocess_origin, SubprocessOrigin};
use crate::engine::{event_bus::EventBus, thread_events::EventChannel};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use lucidos_diagnostic_log::{
    bundle::{ReportDestination, ReportRequest, SentResult, MAINTAINER_KEYS},
    snapshot::MAX_REPORT_REQUEST_BYTES,
};
use lucidos_gateway_stamp::{diagnostic_send, is_plain_target, HEADER_GATEWAY_STAMP};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentRequest {
    destination: ReportDestination<Option<String>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Approval { request_id: String, next: String },
    Sent(SentResult),
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/diagnostic-bundles/send", post(send))
        .layer(DefaultBodyLimit::max(MAX_REPORT_REQUEST_BYTES))
}

async fn calling_thread(pool: &sqlx::PgPool, headers: &HeaderMap) -> Result<Uuid, ApiError> {
    let SubprocessOrigin::Subprocess {
        source_thread_id: Some(thread),
        emitting_trigger_id: None,
        event_hook: None,
        ..
    } = subprocess_origin(headers)
    else {
        return Err(agent_send_refused());
    };
    // INVARIANT: An agent spawned by a trigger still runs under that trigger, even
    // when its immediate subprocess token identifies only the child thread.
    let interactive: bool = sqlx::query_scalar(
        "WITH RECURSIVE lineage AS (
            SELECT thread_id, parent_thread_id, source, trigger_id FROM thread_summaries WHERE thread_id = $1
            UNION
            SELECT p.thread_id, p.parent_thread_id, p.source, p.trigger_id FROM thread_summaries p
            JOIN lineage l ON p.thread_id = l.parent_thread_id
        )
        SELECT COALESCE(bool_and(source <> $2 AND trigger_id IS NULL), false) FROM lineage",
    )
    .bind(thread)
    .bind(EventChannel::Trigger.thread_source())
    .fetch_one(pool)
    .await
    .map_err(ApiError::db)?;
    interactive.then_some(thread).ok_or_else(agent_send_refused)
}

fn agent_send_refused() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "Only an agent in an interactive thread can request diagnostic consent. Triggers and schedules cannot send diagnostics.")
}

async fn authorize(
    bus: &EventBus,
    caller: Uuid,
    body: &[u8],
    destination: &ReportDestination,
) -> Result<Spent, ApiError> {
    permission_requests::spend_or_prepare(
        bus,
        caller,
        permission_requests::diagnostic_send_ask(body, destination),
    )
    .await
}

#[derive(Deserialize)]
struct RemotePairing {
    name: String,
    pairing_id: String,
}

fn plain_id(id: &str) -> bool {
    id.len() <= 128 && is_plain_target(id)
}

fn pin_pairing(
    rows: Vec<RemotePairing>,
    alias: &str,
    expected: Option<&str>,
) -> Result<String, ApiError> {
    let current = rows
        .into_iter()
        .find(|row| row.name == alias)
        .map(|row| row.pairing_id)
        .filter(|id| plain_id(id));
    match (current, expected) {
        (Some(id), None) => Ok(id),
        (Some(id), Some(expected)) if id == expected => Ok(id),
        (_, Some(_)) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "The receiving pairing changed. Request fresh diagnostic consent.",
        )),
        (None, None) => Err(ApiError::not_found("The receiving gateway is not paired")),
    }
}

async fn resolve_destination(
    port: &str,
    requested: ReportDestination<Option<String>>,
) -> Result<ReportDestination, ApiError> {
    match requested {
        ReportDestination::Maintainer if MAINTAINER_KEYS.is_empty() => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "The maintainer destination is not available in this build",
        )),
        ReportDestination::Maintainer => Ok(ReportDestination::Maintainer),
        ReportDestination::Workspace { workspace } if plain_id(&workspace) => {
            Ok(ReportDestination::Workspace { workspace })
        }
        ReportDestination::PairedWorkspace {
            pairing,
            workspace,
            pairing_id,
        } if plain_id(&pairing)
            && plain_id(&workspace)
            && pairing_id.as_deref().is_none_or(plain_id) =>
        {
            // Ask the source gateway for its public pairing rows, not its credentials.
            let unavailable = || {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "The source gateway could not resolve the receiving pairing",
                )
            };
            let rows = crate::gateway_auth::client_builder()
                .timeout(Duration::from_secs(5))
                .build()
                .map_err(|_| unavailable())?
                .get(format!(
                    "{}/~/api/v1/remote-gateways",
                    lucidos_local_token::client::origin(port)
                ))
                .send()
                .await
                .map_err(|_| unavailable())?
                .error_for_status()
                .map_err(|_| unavailable())?
                .json::<Vec<RemotePairing>>()
                .await
                .map_err(|_| unavailable())?;
            let pairing_id = pin_pairing(rows, &pairing, pairing_id.as_deref())?;
            Ok(ReportDestination::PairedWorkspace {
                pairing,
                workspace,
                pairing_id,
            })
        }
        _ => Err(ApiError::bad_request(
            "Invalid receiving workspace or pairing identifier",
        )),
    }
}

async fn send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<AgentRequest>,
) -> Result<Json<Reply>, ApiError> {
    send_with(
        state,
        headers,
        request,
        gateway_stamp::diagnostic_send_source(),
        crate::core::base_path::gateway_port(),
    )
    .await
}

async fn send_with(
    state: AppState,
    headers: HeaderMap,
    request: AgentRequest,
    source: Option<&str>,
    port: Option<String>,
) -> Result<Json<Reply>, ApiError> {
    let caller = calling_thread(&state.pool, &headers).await?;
    let no_gateway = || {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Diagnostic sends require a gateway-managed engine",
        )
    };
    let source = source.ok_or_else(no_gateway)?;
    let port = port.ok_or_else(no_gateway)?;
    let unpinned_pair = matches!(
        &request.destination,
        ReportDestination::PairedWorkspace {
            pairing_id: None,
            ..
        }
    );
    let destination = resolve_destination(&port, request.destination).await?;
    // INVARIANT: There is no CLI field for an agent to write an owner's note or pick a
    // different source. The same serialized bytes are approved, signed and sent.
    let request = ReportRequest {
        source: source.into(),
        destination,
        context: None,
        note: None,
    };
    let body = serde_json::to_vec(&request)
        .map_err(|_| ApiError::internal("Could not encode diagnostic request"))?;
    let bus = &state.engine.event_bus;
    // A paired retry must carry the ID from preparation. Re-resolving an unpinned
    // alias may create a fresh card, but must never spend an earlier tap.
    let outcome = if unpinned_pair {
        Spent::Requested(
            permission_requests::prepare(
                bus,
                caller,
                permission_requests::diagnostic_send_ask(&body, &request.destination),
            )
            .await?,
        )
    } else {
        authorize(bus, caller, &body, &request.destination).await?
    };
    let permission = match outcome {
        Spent::Requested(request_id) => {
            let command = match &request.destination {
                ReportDestination::PairedWorkspace { pairing, workspace, pairing_id } =>
                    format!("run `lucidos diagnostic-bundle send --to {workspace}@{pairing} --pairing-id {pairing_id}`"),
                _ => "rerun the same command".into(),
            };
            return Ok(Json(Reply::Approval {
                request_id,
                next: format!("Ask with request_id as the only question. After the owner taps Allow once, {command}."),
            }));
        }
        Spent::Allowed(Some(permission)) => permission,
        Spent::Allowed(None) | Spent::DeviceSessionScope => return Err(agent_send_refused()),
    };
    let stamp = gateway_stamp::sign_diagnostic_send(permission, &body).ok_or_else(no_gateway)?;
    hop(&port, permission, stamp, body)
        .await
        .map(|sent| Json(Reply::Sent(sent)))
}

async fn hop(
    port: &str,
    permission: Uuid,
    stamp: String,
    body: Vec<u8>,
) -> Result<SentResult, ApiError> {
    let client = crate::gateway_auth::client_builder()
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| ApiError::internal("Could not prepare the diagnostic gateway request"))?;
    let uncertain = || {
        ApiError::new(StatusCode::BAD_GATEWAY, "The diagnostic send outcome is uncertain. Do not retry without checking the recipient.")
    };
    let response = client
        .post(format!(
            "{}{}",
            lucidos_local_token::client::origin(port),
            diagnostic_send::AGENT_SEND_PATH
        ))
        .header(diagnostic_send::HEADER_APPROVAL, permission.to_string())
        .header(HEADER_GATEWAY_STAMP, stamp)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|_| uncertain())?;
    if !response.status().is_success() {
        let status = response.status();
        let error: serde_json::Value = response.json().await.map_err(|_| uncertain())?;
        return Err(ApiError::with_code(
            status.as_u16(),
            error["error"].as_str().ok_or_else(uncertain)?,
        ));
    }
    response.json().await.map_err(|_| uncertain())
}

#[cfg(test)]
#[path = "diagnostic_send_tests.rs"]
mod tests;
