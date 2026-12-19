use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use futures::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::Instant;

use crate::gateway_protocol::{AuthenticatedGateway, GATEWAY_API_PREFIX};
use crate::server::GatewayState;
use lucidos_gateway_base::error::ApiError;

pub(crate) const REGISTER_PATH: &str = "/badge-return-route";
pub(crate) const LOOKUP_PATH: &str = "/badge-unread-total";
const BADGE_TIMEOUT: Duration = Duration::from_millis(1300);
const CALLBACK_TRANSIT_ALLOWANCE: Duration = Duration::from_millis(200);
const REPLY_ALLOWANCE: Duration = Duration::from_millis(25);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BadgeRecipient {
    badge_device_id: String,
}

impl AsRef<str> for BadgeRecipient {
    fn as_ref(&self) -> &str {
        &self.badge_device_id
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BadgeHint {
    pairing_id: String,
    receipt: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct UnreadTotal {
    total: Option<u64>,
}

pub(crate) async fn register_with_peers(state: &GatewayState, address: Option<&str>) {
    let path = format!("{GATEWAY_API_PREFIX}{REGISTER_PATH}");
    stream::iter(state.remote_gateways().list())
        .filter(|peer| std::future::ready(peer.trusted_pairing))
        .for_each_concurrent(4, |peer| {
            let path = &path;
            async move {
                if let Ok(request) =
                    state
                        .peer_connection()
                        .request(&peer, reqwest::Method::PUT, path)
                {
                    // A failed registration is retried on the next pass.
                    let _ = request
                        .timeout(BADGE_TIMEOUT)
                        .header("content-type", "application/json")
                        .body(serde_json::to_vec(&address).expect("serializable address"))
                        .send()
                        .await;
                }
            }
        })
        .await;
}

pub(crate) async fn register(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(address): Json<Option<String>>,
) -> Result<StatusCode, ApiError> {
    let gateway = state
        .paired_gateways()
        .authenticate(&headers, false)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::unauthorized("This gateway is not paired here."))?;
    let address = address
        .as_deref()
        .map(|address| {
            if address.len() > 2048 {
                return Err(ApiError::bad_request("Invalid badge callback address."));
            }
            crate::remote_gateways::valid_address(address).map_err(ApiError::bad_request)
        })
        .transpose()?;
    if !state
        .paired_gateways()
        .set_badge_address(&gateway.pairing_id, address)
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::unauthorized("This gateway is no longer paired."));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn redeem(
    State(state): State<GatewayState>,
    Extension(gateway): Extension<AuthenticatedGateway>,
    Path(receipt): Path<String>,
) -> Result<Json<BadgeRecipient>, ApiError> {
    state
        .paired_gateways()
        .with_badge_receipts(&gateway.pairing_id, |receipts| {
            receipts.redeem(
                &receipt,
                &gateway.pairing_id,
                "",
                lucidos_gateway_stamp::now_unix(),
            )
        })
        .map_err(ApiError::forbidden)?
        .map(Json)
        .ok_or_else(|| ApiError::not_found("This badge receipt is expired or already spent."))
}

struct PendingReceipt<'a> {
    state: &'a GatewayState,
    id: &'a str,
}

impl Drop for PendingReceipt<'_> {
    fn drop(&mut self) {
        self.state.paired_gateways().discard_badge_receipt(self.id);
    }
}

pub(crate) async fn unread_total(state: &GatewayState, device: &str) -> Option<u64> {
    let (pairing, device) = device.split_once(':')?;
    let peer = state
        .paired_gateways()
        .list()
        .into_iter()
        .find(|peer| peer.id == pairing)?;
    let address = peer
        .badge_address
        .or_else(|| peer.return_route.map(|route| route.address))?;
    let request = state
        .peer_connection()
        .return_request(&address, &format!("{GATEWAY_API_PREFIX}{LOOKUP_PATH}"))
        .ok()?;
    let receipt = state
        .paired_gateways()
        .with_badge_receipts(pairing, |receipts| {
            receipts.issue(
                pairing,
                "",
                BadgeRecipient {
                    badge_device_id: device.into(),
                },
                lucidos_gateway_stamp::now_unix(),
            )
        })
        .ok()?
        .ok()?;
    let hint = BadgeHint {
        pairing_id: pairing.into(),
        receipt,
    };
    let _receipt = PendingReceipt {
        state,
        id: &hint.receipt,
    };
    let reply = request
        .timeout(BADGE_TIMEOUT)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&hint).expect("serializable badge hint"))
        .send()
        .await
        .ok()?;
    read_badge_reply::<UnreadTotal>(reply).await?.total
}

pub(crate) async fn receive(
    State(state): State<GatewayState>,
    Json(hint): Json<BadgeHint>,
) -> Result<Json<UnreadTotal>, ApiError> {
    let deadline = Instant::now() + (BADGE_TIMEOUT - CALLBACK_TRANSIT_ALLOWANCE);
    let current_pairing = || {
        state
            .remote_gateways()
            .list()
            .into_iter()
            .find(|peer| peer.trusted_pairing && peer.pairing_id == hint.pairing_id)
    };
    let peer = current_pairing().ok_or_else(|| ApiError::forbidden("Unknown trusted pairing."))?;
    if !lucidos_gateway_stamp::is_plain_target(&hint.receipt) || hint.receipt.len() > 256 {
        return Err(ApiError::bad_request("Invalid badge receipt."));
    }
    let response = state
        .peer_connection()
        .request(
            &peer,
            reqwest::Method::POST,
            &format!("{GATEWAY_API_PREFIX}/badge-receipts/{}", hint.receipt),
        )
        .map_err(ApiError::bad_gateway)?
        .timeout(deadline.saturating_duration_since(Instant::now()))
        .send()
        .await
        .map_err(|_| ApiError::bad_gateway("Could not redeem the badge receipt."))?;
    let recipient = read_badge_reply::<BadgeRecipient>(response)
        .await
        .ok_or_else(|| ApiError::forbidden("Invalid badge receipt."))?;
    let total = match crate::control::paired_badge_device(&state, &recipient.badge_device_id) {
        Some(device) => {
            let remote_timeout = deadline
                .saturating_duration_since(Instant::now())
                .saturating_sub(REPLY_ALLOWANCE);
            tokio::time::timeout_at(
                deadline,
                crate::control::unread_total_for_device(&state, Some(&device), remote_timeout),
            )
            .await
            .ok()
            .flatten()
        }
        None => None,
    };
    if current_pairing().as_ref() != Some(&peer) {
        return Err(ApiError::forbidden("The trusted pairing changed."));
    }
    let total = total.filter(|_| {
        crate::control::paired_badge_device(&state, &recipient.badge_device_id).is_some()
    });
    Ok(Json(UnreadTotal { total }))
}

async fn read_badge_reply<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Option<T> {
    let mut response = response.error_for_status().ok()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > 4096 {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::return_access::Receipts;

    #[test]
    fn badge_receipts_are_single_use_and_separate_from_agent_receipts() {
        let mut badge = Receipts::default();
        let mut agent = Receipts::<String>::default();
        let badge_id = badge
            .issue(
                "peer",
                "",
                BadgeRecipient {
                    badge_device_id: "install".into(),
                },
                100,
            )
            .unwrap();
        let agent_id = agent.issue("peer", "", "{}".into(), 100).unwrap();
        assert!(agent.redeem(&badge_id, "peer", "", 101).is_none());
        assert!(badge.redeem(&agent_id, "peer", "", 101).is_none());
        assert!(badge.redeem(&badge_id, "other-peer", "", 101).is_none());
        assert_eq!(
            badge.redeem(&badge_id, "peer", "", 101).unwrap().as_ref(),
            "install"
        );
        assert!(badge.redeem(&badge_id, "peer", "", 101).is_none());
    }
}
