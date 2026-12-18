use std::time::Duration;

use axum::extract::State;
use axum::middleware;
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Serialize;

use crate::gateway_protocol::{
    ListedWorkspace, GATEWAY_API_PREFIX, HEADER_CLAIM_REFUSED, HEADER_DEVICE_UNREAD,
    WORKSPACES_CLAIM_PREFIX, WORKSPACES_PATH,
};
use crate::remote_gateways::RemoteGateway;
use crate::server::GatewayState;

const LIST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct RemoteGatewayListing {
    pub gateway: String,
    pub host: String,
    pub pairing_id: String,
    pub last_seen_at: Option<String>,
    #[serde(flatten)]
    pub listing: Listing,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Listing {
    Reachable {
        workspaces: Vec<ListedWorkspace>,
    },
    Unreachable {
        reason: String,
        reason_kind: ReasonKind,
    },
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum ReasonKind {
    Timeout,
    Refused,
    Tls,
    Revoked,
    Incompatible,
}

pub fn transport_reason(error: &reqwest::Error) -> ReasonKind {
    if error.is_timeout() {
        return ReasonKind::Timeout;
    }
    let chain = crate::external_address::error_chain(error).to_lowercase();
    if chain.contains("certificate") || chain.contains("tls") {
        ReasonKind::Tls
    } else {
        ReasonKind::Refused
    }
}

pub fn router() -> Router<GatewayState> {
    Router::new()
        .route("/", get(list))
        .route_layer(middleware::from_fn(crate::control::control_authz))
}

async fn list(
    State(state): State<GatewayState>,
    device: Option<Extension<lucidos_gateway_base::auth::AuthenticatedDevice>>,
) -> Json<Vec<RemoteGatewayListing>> {
    let device = device.map(|Extension(d)| d);
    Json(list_for_device(&state, device.as_ref()).await)
}

pub(crate) async fn list_for_device(
    state: &GatewayState,
    device: Option<&lucidos_gateway_base::auth::AuthenticatedDevice>,
) -> Vec<RemoteGatewayListing> {
    list_for_device_with_timeout(state, device, LIST_TIMEOUT).await
}

pub(crate) async fn list_for_device_with_timeout(
    state: &GatewayState,
    device: Option<&lucidos_gateway_base::auth::AuthenticatedDevice>,
    timeout: Duration,
) -> Vec<RemoteGatewayListing> {
    let client = state.peer_connection().clone();
    let listings = state.remote_gateways().list().into_iter().map(|gateway| {
        let client = client.clone();
        let state = state.clone();
        let device = device.cloned();
        async move {
            let deadline = tokio::time::Instant::now() + timeout;
            let listing = match fetch(&state, &client, &gateway, device.as_ref(), timeout).await {
                Ok((mut workspaces, device_scoped)) => {
                    if !device_scoped {
                        futures::future::join_all(workspaces.iter_mut().map(|workspace| {
                            let device = device.as_ref();
                            let client = &client;
                            let state = &state;
                            let gateway = &gateway;
                            async move {
                                workspace.unread_count = None;
                                if workspace.health == crate::stack::Health::Healthy {
                                    if let Some(device) = device {
                                        workspace.unread_count = tokio::time::timeout_at(
                                            deadline,
                                            inbox_count(
                                                state,
                                                client,
                                                gateway,
                                                &workspace.id,
                                                device,
                                            ),
                                        )
                                        .await
                                        .ok()
                                        .flatten();
                                    }
                                }
                            }
                        }))
                        .await;
                    }
                    state.remote_gateways().last_seen.lock().unwrap().insert(
                        format!("{}@{}", gateway.pairing_id, gateway.address),
                        chrono::Utc::now().to_rfc3339(),
                    );
                    Listing::Reachable { workspaces }
                }
                Err((reason_kind, reason)) => Listing::Unreachable {
                    reason,
                    reason_kind,
                },
            };
            let last_seen_at = state
                .remote_gateways()
                .last_seen
                .lock()
                .unwrap()
                .get(&format!("{}@{}", gateway.pairing_id, gateway.address))
                .cloned();
            RemoteGatewayListing {
                host: reqwest::Url::parse(&gateway.address)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_default(),
                last_seen_at,
                pairing_id: gateway.pairing_id,
                gateway: gateway.name,
                listing,
            }
        }
    });
    futures::future::join_all(listings).await
}

async fn fetch(
    state: &GatewayState,
    client: &crate::peer_connection::PeerConnection,
    gateway: &RemoteGateway,
    device: Option<&lucidos_gateway_base::auth::AuthenticatedDevice>,
    timeout: Duration,
) -> Result<(Vec<ListedWorkspace>, bool), (ReasonKind, String)> {
    match fetch_once(state, client, gateway, device, timeout).await {
        Err(FetchError::ClaimRefused) if device.is_some() => {
            fetch_once(state, client, gateway, None, timeout)
                .await
                .map_err(|e| match e {
                    FetchError::ClaimRefused => (
                        ReasonKind::Refused,
                        format!("{} refused the workspace request", gateway.address),
                    ),
                    FetchError::Failed(err) => err,
                })
        }
        Ok(res) => Ok(res),
        Err(FetchError::ClaimRefused) => Err((
            ReasonKind::Refused,
            format!("{} refused the workspace request", gateway.address),
        )),
        Err(FetchError::Failed(err)) => Err(err),
    }
}

enum FetchError {
    ClaimRefused,
    Failed((ReasonKind, String)),
}

async fn fetch_once(
    state: &GatewayState,
    client: &crate::peer_connection::PeerConnection,
    gateway: &RemoteGateway,
    device: Option<&lucidos_gateway_base::auth::AuthenticatedDevice>,
    timeout: Duration,
) -> Result<(Vec<ListedWorkspace>, bool), FetchError> {
    if gateway.gateway_protocol < 1 {
        return Err(FetchError::Failed((
            ReasonKind::Incompatible,
            "Update the remote gateway to a compatible Lucidos version".into(),
        )));
    }
    let mut request = client
        .request(
            gateway,
            reqwest::Method::GET,
            &format!("{GATEWAY_API_PREFIX}{WORKSPACES_PATH}"),
        )
        .map_err(|e| FetchError::Failed((ReasonKind::Refused, e)))?
        .timeout(timeout);
    if let Some(device) = device {
        if let Some((_, headers)) = crate::relay::signed_claim_headers(
            state,
            &gateway.credential,
            WORKSPACES_CLAIM_PREFIX.to_string(),
            Some(device.clone()),
        ) {
            request = request.headers(headers);
        }
    }
    let response = request.send().await.map_err(|e| {
        FetchError::Failed((
            transport_reason(&e),
            format!(
                "could not reach {}: {}",
                gateway.address,
                crate::external_address::error_chain(&e)
            ),
        ))
    })?;
    match response.status() {
        status if status.is_success() => {
            let device_scoped = device.is_some()
                && response
                    .headers()
                    .get(HEADER_DEVICE_UNREAD)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.trim() == "1");
            let bytes = response
                .bytes()
                .await
                .map_err(|e| FetchError::Failed((transport_reason(&e), e.to_string())))?;
            let workspaces = serde_json::from_slice(&bytes).map_err(|_| {
                FetchError::Failed((
                    ReasonKind::Incompatible,
                    format!("{} answered with an unreadable list", gateway.address),
                ))
            })?;
            Ok((workspaces, device_scoped))
        }
        reqwest::StatusCode::UNAUTHORIZED => {
            if response
                .headers()
                .get(HEADER_CLAIM_REFUSED)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim() == "1")
            {
                return Err(FetchError::ClaimRefused);
            }
            Err(FetchError::Failed((
                ReasonKind::Revoked,
                format!(
                    "{} no longer grants this gateway access. Remove it here and pair again",
                    gateway.address
                ),
            )))
        }
        status => Err(FetchError::Failed((
            ReasonKind::Refused,
            format!("{} answered HTTP {}", gateway.address, status.as_u16()),
        ))),
    }
}

async fn inbox_count(
    state: &GatewayState,
    client: &crate::peer_connection::PeerConnection,
    gateway: &RemoteGateway,
    slug: &str,
    device: &lucidos_gateway_base::auth::AuthenticatedDevice,
) -> Option<u64> {
    if !lucidos_gateway_base::registry::is_valid_id(slug) {
        return None;
    }
    let (_, headers) = crate::relay::signed_claim_headers(
        state,
        &gateway.credential,
        format!("/{slug}@{}/", gateway.name),
        Some(device.clone()),
    )?;
    let path = format!(
        "{GATEWAY_API_PREFIX}{}/{slug}/api/v1/notifications?limit=0",
        crate::relay::RELAY_PATH
    );
    let response = client
        .request(gateway, reqwest::Method::GET, &path)
        .ok()?
        .headers(headers)
        .timeout(LIST_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    serde_json::from_slice::<serde_json::Value>(&response.bytes().await.ok()?)
        .ok()?
        .get("unread_count")?
        .as_u64()
}

#[cfg(test)]
#[path = "remote_workspaces_tests.rs"]
mod tests;
