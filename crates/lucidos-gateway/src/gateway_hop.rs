//! The gateway hops: a device on gateway A acts on gateway B through A.
//!
//! A serves `/~/api/v1/remote-gateways/<name><path>/*` to its own devices. It
//! forwards each call to B's `/~/api/gateway/v1<path>/*` with its gateway
//! credential. A claim names the calling device, signed like a relay claim
//! but for the hop's fixed claim prefix. B serves the call only while its
//! pairing record for A carries the hop's grant.
//!
//! Three hops share this code. [`MANAGE`] reaches B's users and devices (ADR
//! 0656). [`CONTROL`] creates, starts, stops and restores B's workspaces (ADR
//! 0811). [`ADMIN`] reaches the rest of B's Settings Gateway group, and its
//! grant implies the other two. [`forward`] is A's half, [`receiver`] is B's.

use std::time::Duration;

use axum::body::Body;
use axum::extract::{OriginalUri, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;

use crate::diagnostic_report::{accepts_send_progress, SEND_PROGRESS_MEDIA};
use crate::gateway_protocol::{
    AuthenticatedGateway, ADMIN_PATH, ADMIN_PROTOCOL, CONTROL_PATH, CONTROL_PROTOCOL,
    DIAGNOSTIC_ADMIN_PROTOCOL, GATEWAY_API_PREFIX, HEADER_GATEWAY_CREDENTIAL, MANAGE_PATH,
    MANAGE_PROTOCOL,
};
use crate::relay::{self, ClaimRefusal, RelayClaim};
use crate::remote_gateways::RemoteGateway;
use crate::server::GatewayState;
use lucidos_gateway_base::auth::AuthenticatedDevice;

/// One hop: where it lives, what B checks, and what A passes through.
pub struct Hop {
    /// Relative to [`GATEWAY_API_PREFIX`] on B, and to the remote gateway's
    /// own root on A.
    pub path: &'static str,
    pub claim_prefix: &'static str,
    /// The first `GATEWAY_PROTOCOL` whose B serves this hop.
    pub min_protocol: u32,
    /// B's refusal kind when the pairing lacks the grant.
    pub not_granted_kind: &'static str,
    /// What the grant lets A's devices do, completing "does not let devices
    /// on A ...".
    grant_scope: &'static str,
    /// Completes "is too old for ...".
    capability: &'static str,
    granted: fn(&AuthenticatedGateway) -> bool,
    max_body_bytes: usize,
    timeout: Duration,
    /// Request headers A copies to B, beside `Content-Type`.
    request_headers: &'static [HeaderName],
    /// Response headers A copies back, beside `Content-Type` and `Location`.
    response_headers: &'static [HeaderName],
    routes: fn() -> Router<GatewayState>,
}

/// B's users and devices (ADR 0656).
pub static MANAGE: Hop = Hop {
    path: MANAGE_PATH,
    claim_prefix: "/~/manage/",
    min_protocol: MANAGE_PROTOCOL,
    not_granted_kind: "manage-not-granted",
    grant_scope: "manage its users and devices",
    capability: "managing its users and devices from here",
    granted: AuthenticatedGateway::manages,
    // Every allowed call sends a name, an email or a user id.
    max_body_bytes: 64 * 1024,
    timeout: crate::peer_connection::PEER_TIMEOUT,
    request_headers: &[],
    response_headers: &[],
    routes: manage_routes,
};

/// B's workspaces: create, start, stop and restore (ADR 0811).
pub static CONTROL: Hop = Hop {
    path: CONTROL_PATH,
    claim_prefix: "/~/control/",
    min_protocol: CONTROL_PROTOCOL,
    not_granted_kind: "control-not-granted",
    grant_scope: "create, start, stop or restore its workspaces",
    capability: "creating or restoring workspaces from here",
    granted: AuthenticatedGateway::controls,
    // One restore chunk, and room for its headers' worth of slack.
    max_body_bytes: MAX_CHUNK_BYTES + 64 * 1024,
    // A chunk crosses the link from A to B within one request.
    timeout: Duration::from_secs(300),
    request_headers: &crate::restore_upload::TUS_REQUEST_HEADERS,
    response_headers: &crate::restore_upload::TUS_RESPONSE_HEADERS,
    routes: crate::control::hop_routes,
};

/// The rest of B's Settings Gateway group: status, updates, network,
/// diagnostics, and gateway pairing. Grant switches stay off it, so nothing on
/// A sets a grant.
pub static ADMIN: Hop = Hop {
    path: ADMIN_PATH,
    claim_prefix: "/~/admin/",
    min_protocol: ADMIN_PROTOCOL,
    not_granted_kind: "admin-not-granted",
    grant_scope: "manage it as a device paired with it would",
    capability: "managing it from here",
    granted: |gateway| gateway.may_admin,
    // Every allowed call sends a setting, a name, an id, or a report request.
    max_body_bytes: 64 * 1024,
    // Covers 120s diagnostic report builds/uploads plus hop overhead.
    timeout: Duration::from_secs(135),
    request_headers: &[],
    response_headers: &[header::CONTENT_DISPOSITION, header::CACHE_CONTROL],
    routes: admin_routes,
};

/// The largest restore chunk the client sends: `FIRST_CHUNK_BYTES` in
/// `resumableUpload.ts`. A forwards exactly one chunk per request (ADR 0811).
pub const MAX_CHUNK_BYTES: usize = 32 * 1024 * 1024;

/// Response header naming the resolved remote gateway pairing ID on diagnostic
/// options calls, so the client binds its approval signature to that pairing.
pub const HEADER_REMOTE_PAIRING_ID: &str = "x-lucidos-remote-pairing-id";

/// A's refusal when B predates the hop.
pub const REASON_TOO_OLD: &str = "remote-gateway-too-old";

/// A's answer when B refuses A's credential or claim.
pub const REASON_REMOTE_REFUSED: &str = "remote-refused";

/// A's answer when B answers with something other than JSON or plain text.
pub const REASON_UNEXPECTED_ANSWER: &str = "remote-unexpected-answer";

fn manage_routes() -> Router<GatewayState> {
    Router::new()
        .merge(crate::auth_api::device_routes())
        .merge(crate::users_api::routes())
}

/// Laid out like A's own `/~/api/v1`, so a page swaps only its base.
fn admin_routes() -> Router<GatewayState> {
    Router::new()
        .nest("/control", crate::control::admin_hop_routes())
        .nest(
            "/auth",
            manage_routes().merge(crate::gateway_protocol::admin_hop_routes()),
        )
        .nest(
            "/diagnostic-bundles",
            crate::diagnostic_report::admin_hop_routes(),
        )
}

/// Who called through a hop, for a handler that records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HopCaller {
    /// The calling device's id, namespaced by pairing as the relay names it
    /// to this gateway's engines.
    pub device_id: String,
    pub device: String,
    pub gateway: String,
    /// True when the forwarding gateway signed a diagnostic owner attestation
    /// for this claim.
    pub diagnostic_owner: bool,
}

/// B's router for `hop`, nested at its path behind `require_gateway`.
///
/// Exactly the hop's allow-list (ADRs 0656, 0811). Everything else answers
/// 404.
pub fn receiver(hop: &'static Hop) -> Router<GatewayState> {
    (hop.routes)()
        .route_layer(middleware::from_fn_with_state(hop, require_grant))
        .fallback(|| async { StatusCode::NOT_FOUND })
}

impl Hop {
    /// B's check of a claim: signed by the presented credential, fresh, for
    /// this hop's prefix, and naming a device.
    pub fn verify_claim(
        &self,
        headers: &HeaderMap,
        credential: &str,
        now: i64,
    ) -> Result<RelayClaim, ClaimRefusal> {
        let claim = relay::verify_signed_claim(headers, credential, now, |prefix| {
            prefix == self.claim_prefix
        })?;
        if claim.device.is_none() {
            return Err(ClaimRefusal::NoDevice);
        }
        Ok(claim)
    }

    fn name(&self) -> &'static str {
        self.path.trim_start_matches('/')
    }
}

/// B's line naming who changed something through a hop, or `None` for a call
/// that only reads. A restore chunk is a `PATCH`, and its commit names it.
pub fn attribution(
    hop: &Hop,
    method: &Method,
    path: &str,
    device: &str,
    gateway: &str,
) -> Option<String> {
    if matches!(*method, Method::GET | Method::HEAD | Method::PATCH) {
        return None;
    }
    Some(format!(
        "[Gateway] {} {method} {path} by '{device}' via '{gateway}'",
        hop.name()
    ))
}

/// Refuse a call from a pairing without the hop's grant, or without a good
/// claim. The handlers then see no device of B's own, so a call never counts
/// as the caller revoking itself.
async fn require_grant(State(hop): State<&'static Hop>, mut req: Request, next: Next) -> Response {
    let Some(gateway) = req.extensions().get::<AuthenticatedGateway>().cloned() else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !(hop.granted)(&gateway) {
        return refusal(
            StatusCode::FORBIDDEN,
            hop.not_granted_kind,
            format!(
                "This gateway does not let devices on '{}' {}. \
                 On this gateway, open Settings, Access, Paired gateways and turn it on.",
                gateway.label, hop.grant_scope
            ),
        );
    }
    let credential = req
        .headers()
        .get(HEADER_GATEWAY_CREDENTIAL)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    let claim = match hop.verify_claim(req.headers(), credential, now) {
        Ok(claim) => claim,
        Err(refused) => {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] refused a {} call from '{}': {}",
                hop.name(),
                gateway.label,
                refused.message()
            );
            return refusal(
                StatusCode::UNAUTHORIZED,
                "bad-claim",
                refused.message().to_string(),
            );
        }
    };
    let Some(device) = claim.device else {
        return refusal(
            StatusCode::UNAUTHORIZED,
            "bad-claim",
            ClaimRefusal::NoDevice.message().to_string(),
        );
    };
    if let Some(line) = attribution(
        hop,
        req.method(),
        req.uri().path(),
        &device.label,
        &gateway.label,
    ) {
        lucidos_gateway_base::log_legacy!("{line}");
    }
    let diagnostic_owner = relay::stamped_diagnostic_owner(req.headers(), credential);
    req.extensions_mut().remove::<AuthenticatedDevice>();
    req.extensions_mut().insert(HopCaller {
        device_id: relay::namespaced_device_id(&gateway.pairing_id, &device.id),
        device: device.label,
        gateway: gateway.label.clone(),
        diagnostic_owner,
    });
    next.run(req).await
}

/// A typed refusal: the sentence for a person, and a kind for the UI.
fn refusal(status: StatusCode, reason_kind: &str, reason: String) -> Response {
    (
        status,
        axum::Json(serde_json::json!({
            "error": reason,
            "reason_kind": reason_kind,
        })),
    )
        .into_response()
}

/// A's route for the manage hop.
pub async fn forward_manage(
    state: State<GatewayState>,
    path: Path<(String, String)>,
    original: OriginalUri,
    req: Request,
) -> Response {
    forward(&MANAGE, state, path, original, req).await
}

/// A's route for the admin hop.
pub async fn forward_admin(
    state: State<GatewayState>,
    path: Path<(String, String)>,
    original: OriginalUri,
    req: Request,
) -> Response {
    forward(&ADMIN, state, path, original, req).await
}

/// A's route for the control hop.
pub async fn forward_control(
    state: State<GatewayState>,
    path: Path<(String, String)>,
    original: OriginalUri,
    req: Request,
) -> Response {
    forward(&CONTROL, state, path, original, req).await
}

/// A's half: forward a device's call to remote gateway `name`, and pass B's
/// answer back.
async fn forward(
    hop: &'static Hop,
    State(state): State<GatewayState>,
    Path((name, _)): Path<(String, String)>,
    OriginalUri(original): OriginalUri,
    req: Request,
) -> Response {
    let own_root = format!("/~/api/v1/remote-gateways/{name}{}", hop.path);
    let Some(rest) = original
        .path()
        .strip_prefix(&own_root)
        .filter(|rest| rest.starts_with('/'))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if crate::auth_api::carries_a_dot_segment(original.path()) {
        return refusal(
            StatusCode::BAD_REQUEST,
            "bad-path",
            format!("a {} path cannot hold a dot segment", hop.name()),
        );
    }
    let Some(device) = req.extensions().get::<AuthenticatedDevice>().cloned() else {
        return refusal(
            StatusCode::FORBIDDEN,
            "no-device",
            "only a paired device may act on a remote gateway".into(),
        );
    };
    let is_diagnostics = hop.path == ADMIN_PATH
        && (rest == "/diagnostic-bundles" || rest.starts_with("/diagnostic-bundles/"));
    let allow_binary_download = hop.path == ADMIN_PATH
        && req.method() == Method::POST
        && rest == "/diagnostic-bundles/download";
    let allow_send_progress = hop.path == ADMIN_PATH
        && req.method() == Method::POST
        && rest == "/diagnostic-bundles/send"
        && accepts_send_progress(req.headers());
    if is_diagnostics && !crate::diagnostic_report::is_owner_device(&state, &device, req.headers())
    {
        return refusal(
            StatusCode::FORBIDDEN,
            "no-device",
            "An owner device must confirm diagnostic reports".into(),
        );
    }
    let Some(remote) = state
        .remote_gateways()
        .list()
        .into_iter()
        .find(|g| g.name == name)
    else {
        return refusal(
            StatusCode::NOT_FOUND,
            "no-remote-gateway",
            format!("no remote gateway called '{name}'"),
        );
    };
    let (min_protocol, capability) = if is_diagnostics {
        (DIAGNOSTIC_ADMIN_PROTOCOL, "sending diagnostics from here")
    } else {
        (hop.min_protocol, hop.capability)
    };
    if let Err(response) = ensure_protocol(min_protocol, capability, &state, &remote).await {
        return response;
    }
    // Sign only once the body is in, so a slow upload cannot age the claim.
    let (parts, body) = req.into_parts();
    let is_diagnostic_options = is_diagnostics
        && parts.method == axum::http::Method::GET
        && rest == "/diagnostic-bundles/options";
    let Ok(body) = axum::body::to_bytes(body, hop.max_body_bytes).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let diagnostic_approval = if is_diagnostics && parts.method == axum::http::Method::POST {
        match crate::diagnostic_report::verify_admin_hop_export_approval(
            &state,
            &device.id,
            &parts.headers,
            rest,
            &remote.pairing_id,
            &body,
        ) {
            Ok(verified) => verified,
            Err(err) => return err.into_response(),
        }
    } else {
        None
    };
    let Some((claim, mut claim_headers)) = relay::signed_claim_headers(
        &state,
        &remote.credential,
        hop.claim_prefix.to_string(),
        Some(device),
    ) else {
        return refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the hop claim is not a header value".into(),
        );
    };
    if is_diagnostics {
        let Ok(stamp) =
            HeaderValue::from_str(&relay::sign_diagnostic_owner(&remote.credential, &claim))
        else {
            return refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the diagnostic owner stamp is not a header value".into(),
            );
        };
        claim_headers.insert(relay::HEADER_RELAY_DIAGNOSTIC_OWNER, stamp);
    }
    if let Some((action, body_sha256, nonce)) = diagnostic_approval {
        let Ok(stamp) = HeaderValue::from_str(&relay::sign_diagnostic_approval(
            &remote.credential,
            &claim,
            action.decision(),
            &body_sha256,
            &nonce,
        )) else {
            return refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the diagnostic approval stamp is not a header value".into(),
            );
        };
        let Ok(nonce_header) = HeaderValue::from_str(&nonce) else {
            return refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the diagnostic approval nonce is not a header value".into(),
            );
        };
        claim_headers.insert(relay::HEADER_RELAY_DIAGNOSTIC_APPROVAL, stamp);
        claim_headers.insert(relay::HEADER_RELAY_DIAGNOSTIC_APPROVAL_NONCE, nonce_header);
    }
    let b_root = format!("{GATEWAY_API_PREFIX}{}", hop.path);
    let path = match original.query() {
        Some(query) => format!("{b_root}{rest}?{query}"),
        None => format!("{b_root}{rest}"),
    };
    let mut upstream = match state
        .peer_connection()
        .request(&remote, parts.method, &path)
    {
        Ok(request) => request.headers(claim_headers),
        Err(reason) => return refusal(StatusCode::INTERNAL_SERVER_ERROR, "internal", reason),
    };
    for name in std::iter::once(&header::CONTENT_TYPE).chain(hop.request_headers) {
        if let Some(value) = parts.headers.get(name) {
            upstream = upstream.header(name, value);
        }
    }
    if allow_send_progress {
        for value in parts.headers.get_all(header::ACCEPT) {
            upstream = upstream.header(header::ACCEPT, value);
        }
    }
    let unreachable = || {
        refusal(
            StatusCode::BAD_GATEWAY,
            "transport",
            format!("The remote gateway '{name}' could not be reached"),
        )
    };
    let response = match upstream.body(body).timeout(hop.timeout).send().await {
        Ok(response) => response,
        Err(e) => {
            let e = e.without_url();
            lucidos_gateway_base::log_legacy!(
                "[Gateway] {} call to remote gateway '{name}' failed: {}",
                hop.name(),
                crate::external_address::error_chain(&e)
            );
            return unreachable();
        }
    };
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return refusal(
            StatusCode::BAD_GATEWAY,
            REASON_REMOTE_REFUSED,
            format!("The remote gateway '{name}' no longer accepts this gateway"),
        );
    }
    let headers = response.headers().clone();
    let Some(body_kind) = inert_body_kind(&headers, allow_binary_download, allow_send_progress)
    else {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] refused a {} answer from remote gateway '{name}': {:?}",
            hop.name(),
            headers.get(header::CONTENT_TYPE)
        );
        // A proxy's own page for a body cap. Keep the 413, so the client
        // halves its chunk (ADR 0810).
        if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE {
            return refusal(
                StatusCode::PAYLOAD_TOO_LARGE,
                REASON_UNEXPECTED_ANSWER,
                format!("Something in front of the remote gateway '{name}' refused a request this large"),
            );
        }
        return refusal(
            StatusCode::BAD_GATEWAY,
            REASON_UNEXPECTED_ANSWER,
            format!("The remote gateway '{name}' answered with something other than data"),
        );
    };
    let body = match body_kind {
        InertBody::SendProgress => {
            let progress = Body::from_stream(response.bytes_stream());
            state
                .while_held(remote.access(), progress.into_response())
                .into_body()
        }
        InertBody::Buffered => match response.bytes().await {
            Ok(bytes) => Body::from(bytes),
            Err(_) => return unreachable(),
        },
    };
    let mut out = Response::builder()
        .status(status)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if is_diagnostic_options && status.is_success() {
        if let Ok(value) = HeaderValue::from_str(&remote.pairing_id) {
            out = out.header(HEADER_REMOTE_PAIRING_ID, value);
        }
    }
    for name in std::iter::once(&header::CONTENT_TYPE).chain(hop.response_headers) {
        if let Some(value) = headers.get(name) {
            out = out.header(name, value);
        }
    }
    if let Some(location) = headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix(&b_root))
        .filter(|rest| rest.starts_with('/'))
        .and_then(|rest| HeaderValue::from_str(&format!("{own_root}{rest}")).ok())
    {
        out = out.header(header::LOCATION, location);
    }
    out.body(body)
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

enum InertBody {
    Buffered,
    SendProgress,
}

/// Only diagnostic routes may return a download attachment or a progress stream.
fn inert_body_kind(
    headers: &HeaderMap,
    allow_binary_download: bool,
    allow_send_progress: bool,
) -> Option<InertBody> {
    let has_disposition = headers.contains_key(header::CONTENT_DISPOSITION);
    let Some(content_type) = headers.get(header::CONTENT_TYPE) else {
        return (!has_disposition).then_some(InertBody::Buffered);
    };
    let media = content_type.to_str().ok()?.split(';').next()?.trim();
    if !has_disposition {
        if media.eq_ignore_ascii_case("application/json")
            || media.eq_ignore_ascii_case("text/plain")
        {
            return Some(InertBody::Buffered);
        }
        if allow_send_progress && media.eq_ignore_ascii_case(SEND_PROGRESS_MEDIA) {
            return Some(InertBody::SendProgress);
        }
    }
    if !allow_binary_download {
        return None;
    }
    let attachment = headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            let lower = v.trim_start().to_ascii_lowercase();
            lower == "attachment" || lower.starts_with("attachment;")
        });
    (attachment
        && (media.eq_ignore_ascii_case("application/octet-stream")
            || media.eq_ignore_ascii_case("application/zstd")))
    .then_some(InertBody::Buffered)
}

/// Refuse with [`REASON_TOO_OLD`] unless B serves `min_protocol`.
///
/// A learns B's protocol at pairing and on each rotation, so a B updated
/// since then still reads as old. A then asks B's health and keeps the newer
/// number, so it asks only until B is new enough.
async fn ensure_protocol(
    min_protocol: u32,
    capability: &'static str,
    state: &GatewayState,
    remote: &RemoteGateway,
) -> Result<(), Response> {
    if remote.gateway_protocol >= min_protocol {
        return Ok(());
    }
    let name = &remote.name;
    let health = state
        .peer_connection()
        .health_with_headers(&remote.address, &remote.headers)
        .await
        .map_err(|reason| refusal(StatusCode::BAD_GATEWAY, "transport", reason))?;
    let protocol = health
        .get("gateway_protocol")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or(0);
    if protocol > remote.gateway_protocol {
        if let Err(e) = state.remote_gateways().set_protocol(name, protocol) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not record the protocol of remote gateway '{name}': {e}"
            );
        }
    }
    if protocol >= min_protocol {
        return Ok(());
    }
    Err(refusal(
        StatusCode::CONFLICT,
        REASON_TOO_OLD,
        format!("The remote gateway '{name}' is too old for {capability}. Update it first.",),
    ))
}

#[cfg(test)]
#[path = "manage_hop_tests.rs"]
mod manage_tests;

#[cfg(test)]
#[path = "control_hop_tests.rs"]
mod control_tests;

#[cfg(test)]
#[path = "admin_hop_tests.rs"]
mod admin_tests;
