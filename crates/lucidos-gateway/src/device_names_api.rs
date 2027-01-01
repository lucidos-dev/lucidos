//! Device identity on the gateway: every device's typed name and pairing
//! label, the one source every workspace engine resolves names from (ADR 0825).

use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};

use crate::server::GatewayState;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use lucidos_gateway_base::auth::AuthenticatedLocalProcess;
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_base::gateway_event_log::{
    Access, Approval, DeviceAccess, ImportedDeviceName, Tombstone,
};

pub const DEVICE_NAMES_PATH: &str = "/device-names";

/// INVARIANT: Reachable by a paired device and through the manage hop, like the
/// rest of B's devices (ADR 0656).
pub fn routes() -> Router<GatewayState> {
    Router::new()
        .route(DEVICE_NAMES_PATH, get(list))
        .route("/device-directory", get(list))
        .route("/devices/:id/name", put(rename))
}

/// INVARIANT: A local process only. An engine hands over the names its
/// workspace held, once, and no device or hop may bulk-write names.
pub fn import_routes() -> Router<GatewayState> {
    Router::new().route("/device-names/import", post(import))
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceNamesBody {
    pub devices: Vec<DeviceAccess>,
    pub version: String,
    pub tombstones: Vec<Tombstone>,
}

fn body(state: &GatewayState) -> Json<DeviceNamesBody> {
    let directory = state.directory();
    let mut devices = directory.device_identities();
    let (generation, passkeys) = state.approval_keys().passkey_snapshot();
    for device in &mut devices {
        if matches!(device.access, Some(Access::PairedHere { .. })) && passkeys.contains(&device.id)
        {
            device.approval = Some(Approval::Passkey);
        }
    }
    let mut body = DeviceNamesBody {
        devices,
        tombstones: directory.tombstones,
        version: String::new(),
    };
    // Include the projected facts: crossing the stale threshold needs no event.
    let digest = lucidos_gateway_base::auth::digest(
        &serde_json::to_string(&body).expect("directory serializes"),
    );
    body.version = format!("\"{}-{generation}-{digest}\"", directory.sequence);
    Json(body)
}

async fn list(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    let snapshot = body(&state);
    let tag = snapshot.version.clone();
    let response = if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v == tag.as_str())
    {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        snapshot.into_response()
    };
    (
        [
            (header::ETAG, tag),
            (header::CACHE_CONTROL, "private, no-cache".into()),
        ],
        response,
    )
        .into_response()
}

#[derive(Deserialize)]
struct RenameBody {
    name: Option<String>,
}

async fn rename(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    Json(request): Json<RenameBody>,
) -> Result<Json<DeviceNamesBody>, ApiError> {
    state
        .record(|d| d.name_device(&id, request.name.as_deref()))
        .map_err(ApiError::internal)?
        .map_err(ApiError::bad_request)?;
    Ok(body(&state))
}

#[derive(Deserialize)]
struct ImportBody {
    devices: Vec<ImportedDeviceName>,
}

async fn import(
    State(state): State<GatewayState>,
    local: Option<Extension<AuthenticatedLocalProcess>>,
    Json(request): Json<ImportBody>,
) -> Result<Json<DeviceNamesBody>, ApiError> {
    if local.is_none() {
        return Err(ApiError::forbidden(
            "a device-name import needs a local process",
        ));
    }
    let imported = state
        .record(|d| Ok(d.import_device_names(&request.devices)))
        .map_err(ApiError::internal)?
        .map_err(ApiError::bad_request)?;
    if !imported.is_empty() {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] imported {} device name(s) from a workspace",
            imported.len()
        );
    }
    Ok(body(&state))
}

#[cfg(test)]
#[path = "device_names_api_tests.rs"]
mod tests;
