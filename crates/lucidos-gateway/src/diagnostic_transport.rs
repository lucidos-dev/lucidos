use crate::{
    gateway_protocol::{AuthenticatedGateway, HEADER_GATEWAY_CREDENTIAL},
    server::GatewayState,
};
use axum::{
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension,
};
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_stamp::{
    DiagnosticDelivery, StampKey, HEADER_DIAGNOSTIC_DELIVERY, HEADER_DIAGNOSTIC_DIGEST,
    HEADER_DIAGNOSTIC_ORIGIN, HEADER_GATEWAY_STAMP,
};

const HEADER_SIGNATURE: &str = "x-lucidos-diagnostic-relay-signature";

#[derive(Debug, Clone)]
pub(crate) struct AttestedDiagnosticDelivery(DiagnosticDelivery);

impl AttestedDiagnosticDelivery {
    pub(crate) fn forwarded_headers(
        &self,
        target: &str,
        key: Option<&StampKey>,
    ) -> Vec<(&'static str, String)> {
        let mut headers = self.0.headers();
        if let Some(key) = key {
            headers.push((HEADER_GATEWAY_STAMP, key.sign_now(self.0.claim(target))));
        }
        headers
    }
}

pub(crate) fn owns_header(name: &str) -> bool {
    [
        HEADER_DIAGNOSTIC_ORIGIN,
        HEADER_DIAGNOSTIC_DELIVERY,
        HEADER_DIAGNOSTIC_DIGEST,
        HEADER_SIGNATURE,
    ]
    .iter()
    .any(|owned| name.eq_ignore_ascii_case(owned))
}

fn claimed(headers: &HeaderMap) -> Option<DiagnosticDelivery> {
    let get = |name| headers.get(name).and_then(|v| v.to_str().ok());
    DiagnosticDelivery::new(
        get(HEADER_DIAGNOSTIC_ORIGIN)?,
        get(HEADER_DIAGNOSTIC_DELIVERY)?,
        get(HEADER_DIAGNOSTIC_DIGEST)?,
    )
}

fn relayed_text(delivery: &DiagnosticDelivery, target: &str, issued_at: i64) -> String {
    [
        "diagnostic-delivery/v1",
        &issued_at.to_string(),
        target,
        delivery.origin(),
        delivery.delivery_key(),
        delivery.body_digest(),
    ]
    .map(|field| urlencoding::encode(field).into_owned())
    .join("|")
}

fn verified_relay(
    target: &str,
    pairing_id: &str,
    headers: &HeaderMap,
    credential: &str,
    now: i64,
) -> Option<AttestedDiagnosticDelivery> {
    let delivery = claimed(headers)?;
    let (issued, mac) = headers
        .get(HEADER_SIGNATURE)?
        .to_str()
        .ok()?
        .split_once('.')?;
    let issued = issued.parse::<i64>().ok()?;
    if now.abs_diff(issued) > crate::relay::CLAIM_MAX_SKEW_SECS {
        return None;
    }
    if !lucidos_gateway_base::auth::ct_eq(
        mac,
        &crate::relay::sign(credential, &relayed_text(&delivery, target, issued)),
    ) {
        return None;
    }
    use sha2::{Digest, Sha256};
    let identity = serde_json::to_vec(&(pairing_id, delivery.origin())).ok()?;
    let origin = format!("paired:{:x}", Sha256::digest(identity));
    DiagnosticDelivery::new(&origin, delivery.delivery_key(), delivery.body_digest())
        .map(AttestedDiagnosticDelivery)
}

pub(crate) fn delivery(
    origin: &str,
    id: &str,
    bytes: &[u8],
) -> Result<DiagnosticDelivery, ApiError> {
    use sha2::{Digest, Sha256};
    DiagnosticDelivery::new(origin, id, &format!("{:x}", Sha256::digest(bytes)))
        .ok_or_else(|| ApiError::internal("Invalid diagnostic delivery identity").unchanged())
}

pub(crate) async fn send_local(
    state: &GatewayState,
    target: &str,
    claim: DiagnosticDelivery,
    bytes: Vec<u8>,
) -> Result<(), ApiError> {
    use axum::body::Body;
    use lucidos_gateway_base::engine_hop::{self, Credential};
    let address = state
        .engine_address(target)
        .ok_or_else(|| unavailable("The receiving workspace is not running").unchanged())?;
    let key = state.stamp_key(target).ok_or_else(|| {
        unavailable("The receiving workspace cannot verify diagnostic deliveries").unchanged()
    })?;
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/diagnostic-bundles");
    for (name, value) in AttestedDiagnosticDelivery(claim).forwarded_headers(target, Some(&key)) {
        request = request.header(name, value);
    }
    let request = request
        .body(Body::from(bytes))
        .map_err(|_| ApiError::internal("Invalid diagnostic delivery request").unchanged())?;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        engine_hop::send(&address, request, Credential::None),
    )
    .await
    .map_err(|_| unavailable("The receiving workspace did not answer"))?
    .map_err(|_| unavailable("The receiving workspace is unreachable"))?;
    accepted(response.status(), response.headers())
}

pub(crate) async fn send_paired(
    state: &GatewayState,
    remote: &crate::remote_gateways::RemoteGateway,
    target: &str,
    claim: DiagnosticDelivery,
    bytes: Vec<u8>,
) -> Result<(), ApiError> {
    use crate::gateway_protocol::GATEWAY_API_PREFIX;
    use lucidos_gateway_stamp::{is_plain_target, WORKSPACE_CALLS_PATH};
    if !is_plain_target(target) {
        return Err(ApiError::bad_request("Invalid paired workspace identifier").unchanged());
    }
    if !state
        .remote_gateways()
        .contains_pairing(&remote.name, &remote.pairing_id)
    {
        return Err(unavailable("The receiving pairing changed").unchanged());
    }
    let path = format!("{GATEWAY_API_PREFIX}{WORKSPACE_CALLS_PATH}/{target}/diagnostic-bundles");
    let mut request = state
        .peer_connection()
        .request(remote, reqwest::Method::POST, &path)
        .map_err(|_| unavailable("The paired gateway is unavailable").unchanged())?;
    for (name, value) in relay_headers(
        &claim,
        target,
        &remote.credential,
        chrono::Utc::now().timestamp(),
    ) {
        request = request.header(name, value);
    }
    let response = request
        .timeout(std::time::Duration::from_secs(30))
        .body(bytes)
        .send()
        .await
        .map_err(|_| unavailable("The paired gateway did not answer"))?;
    accepted(response.status(), response.headers())
}

fn relay_headers(
    claim: &DiagnosticDelivery,
    target: &str,
    credential: &str,
    now: i64,
) -> Vec<(&'static str, String)> {
    let mut headers = claim.headers();
    let mac = crate::relay::sign(credential, &relayed_text(claim, target, now));
    headers.push((HEADER_SIGNATURE, format!("{now}.{mac}")));
    headers
}

fn unavailable(message: &str) -> ApiError {
    ApiError::bad_gateway(message)
}

fn accepted(status: StatusCode, headers: &HeaderMap) -> Result<(), ApiError> {
    if status.is_success() {
        return Ok(());
    }
    if status == StatusCode::SERVICE_UNAVAILABLE
        && headers
            .get(crate::server::WORKSPACE_STATE_HEADER)
            .and_then(|value| value.to_str().ok())
            == Some(crate::server::WORKSPACE_STOPPED)
    {
        return Err(unavailable("The receiving workspace is not running").unchanged());
    }
    let error = unavailable(&format!(
        "The receiving workspace refused diagnostics (HTTP {})",
        status.as_u16()
    ));
    Err(if status.is_client_error() {
        error.unchanged()
    } else {
        error
    })
}

pub(crate) async fn receive(
    State(state): State<GatewayState>,
    Extension(gateway): Extension<AuthenticatedGateway>,
    Path(target): Path<String>,
    mut req: Request,
) -> Response {
    let credential = req
        .headers()
        .get(HEADER_GATEWAY_CREDENTIAL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let Some(delivery) = verified_relay(
        &target,
        &gateway.pairing_id,
        req.headers(),
        credential,
        chrono::Utc::now().timestamp(),
    ) else {
        return ApiError::unauthorized("The diagnostic delivery signature does not verify")
            .into_response();
    };
    // INVARIANT: A report names a registered workspace ID, never a directory alias.
    if !state
        .registered_workspaces()
        .iter()
        .any(|ws| ws.id == target)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(uri) = format!("/{target}/api/v1/diagnostic-bundles").parse() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    *req.uri_mut() = uri;
    req.extensions_mut()
        .remove::<lucidos_gateway_base::auth::AuthenticatedDevice>();
    req.extensions_mut().insert(delivery);
    crate::server::serve_workspace(&state, &target, &format!("/{target}/"), req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn headers() -> HeaderMap {
        let delivery = DiagnosticDelivery::new("source", "once", &"a".repeat(64)).unwrap();
        let mut headers = HeaderMap::new();
        for (name, value) in relay_headers(&delivery, "target", "credential", 1000) {
            headers.insert(name, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn relay_signature_binds_diagnostic_delivery_and_expires() {
        assert!(verified_relay("target", "pairing-a", &headers(), "credential", 1000).is_some());
        for (target, credential, now) in [
            ("other", "credential", 1000),
            ("target", "wrong", 1000),
            ("target", "credential", 2000),
        ] {
            assert!(verified_relay(target, "pairing-a", &headers(), credential, now).is_none());
        }
        for (name, value) in [
            (HEADER_DIAGNOSTIC_ORIGIN, "other".into()),
            (HEADER_DIAGNOSTIC_DELIVERY, "twice".into()),
            (HEADER_DIAGNOSTIC_DIGEST, "b".repeat(64)),
        ] {
            let mut headers = headers();
            headers.insert(name, value.parse().unwrap());
            assert!(verified_relay("target", "pairing-a", &headers, "credential", 1000).is_none());
        }
    }

    #[test]
    fn relay_origins_are_scoped_to_the_authenticated_pairing() {
        let a = verified_relay("target", "pairing-a", &headers(), "credential", 1000).unwrap();
        let retry = verified_relay("target", "pairing-a", &headers(), "credential", 1000).unwrap();
        let b = verified_relay("target", "pairing-b", &headers(), "credential", 1000).unwrap();
        assert_eq!(a.0.origin(), retry.0.origin());
        assert_ne!(a.0.origin(), b.0.origin());
        assert_ne!(a.0.origin(), "source");
        assert_eq!(a.0.delivery_key(), "once");
        assert_eq!(a.0.body_digest(), "a".repeat(64));
    }

    #[test]
    fn proxy_stamp_is_for_target_and_never_a_chat_claim() {
        let delivery =
            verified_relay("target", "pairing-a", &headers(), "credential", 1000).unwrap();
        let key = StampKey::generate().unwrap();
        let headers = delivery.forwarded_headers("target-id", Some(&key));
        let stamp = &headers
            .iter()
            .find(|(name, _)| *name == HEADER_GATEWAY_STAMP)
            .unwrap()
            .1;
        assert!(key.verify_now(stamp, delivery.0.claim("target-id")));
        assert!(!key.verify_now(stamp, delivery.0.claim("target")));
        assert!(!key.verify_now(
            stamp,
            lucidos_gateway_stamp::Claim::WorkspaceCall {
                target_workspace: "target-id",
                caller_workspace: "source",
                caller_thread_id: "once",
                verdict: delivery.0.body_digest(),
            }
        ));
    }

    #[tokio::test]
    async fn accepted_marks_stopped_paired_and_client_refusals_unchanged() {
        let mut stopped = HeaderMap::new();
        stopped.insert(
            crate::server::WORKSPACE_STATE_HEADER,
            crate::server::WORKSPACE_STOPPED.parse().unwrap(),
        );
        let unchanged = |response: Response| async move {
            let body: serde_json::Value = serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            body.get("changed").and_then(serde_json::Value::as_bool)
        };
        assert_eq!(
            unchanged(
                accepted(StatusCode::SERVICE_UNAVAILABLE, &stopped)
                    .unwrap_err()
                    .into_response()
            )
            .await,
            Some(false)
        );
        assert_eq!(
            unchanged(
                accepted(StatusCode::BAD_REQUEST, &HeaderMap::new())
                    .unwrap_err()
                    .into_response()
            )
            .await,
            Some(false)
        );
        assert_eq!(
            unchanged(
                accepted(StatusCode::SERVICE_UNAVAILABLE, &HeaderMap::new())
                    .unwrap_err()
                    .into_response()
            )
            .await,
            None
        );
    }
}
