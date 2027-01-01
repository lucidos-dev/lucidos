use crate::live_connections::{Access, LiveConnections};
use std::borrow::Cow;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};

use lucidos_gateway_base::engine_hop::{self, Credential, EngineAddress};
use lucidos_gateway_stamp::StampKey;

pub(crate) const HEADER_CALLER_KIND: &str = "x-lucidos-caller-kind";

fn caller_kind(headers: &HeaderMap, extensions: &axum::http::Extensions) -> &'static str {
    if extensions
        .get::<lucidos_gateway_base::auth::AuthenticatedDevice>()
        .is_some()
        || headers.contains_key(header::ORIGIN)
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
    {
        "browser"
    } else if extensions
        .get::<lucidos_gateway_base::auth::AuthenticatedLocalProcess>()
        .is_some()
        || extensions
            .get::<lucidos_gateway_base::auth::AgentRestoreCaller>()
            .is_some()
        || extensions
            .get::<crate::workspace_calls::AttestedWorkspaceCall>()
            .is_some()
        || extensions
            .get::<crate::diagnostic_transport::AttestedDiagnosticDelivery>()
            .is_some()
    {
        "local-process"
    } else {
        "external"
    }
}

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

pub(crate) fn is_hop_by_hop(name: &HeaderName) -> bool {
    let n = name.as_str();
    HOP_BY_HOP.iter().any(|h| n.eq_ignore_ascii_case(h))
}

pub(crate) fn gateway_owns_header(name: &HeaderName, keep_handover: bool) -> bool {
    let n = name.as_str();
    if crate::diagnostic_transport::owns_header(n)
        || name == header::HOST
        || name == header::CONTENT_LENGTH
        || n.eq_ignore_ascii_case("x-forwarded-prefix")
        || n.eq_ignore_ascii_case("x-forwarded-host")
        || n.eq_ignore_ascii_case(HEADER_CALLER_KIND)
        || n.eq_ignore_ascii_case(lucidos_gateway_base::auth::HEADER_DEVICE_ID)
        || n.eq_ignore_ascii_case(lucidos_gateway_base::auth::HEADER_DEVICE_LABEL)
        || n.eq_ignore_ascii_case(lucidos_gateway_stamp::HEADER_GATEWAY_STAMP)
        || n.eq_ignore_ascii_case(lucidos_gateway_stamp::HEADER_DEVICE_SESSION)
        || n.eq_ignore_ascii_case(
            lucidos_gateway_stamp::owner_approval::HEADER_OWNER_APPROVAL_STAMP,
        )
        || n.eq_ignore_ascii_case(
            lucidos_gateway_stamp::owner_approval::HEADER_OWNER_APPROVAL_KEY_ID,
        )
        || n.eq_ignore_ascii_case(lucidos_gateway_stamp::HEADER_CALLER_WORKSPACE)
        || n.eq_ignore_ascii_case(lucidos_gateway_stamp::HEADER_CALLER_THREAD)
        || n.eq_ignore_ascii_case(lucidos_gateway_stamp::HEADER_CALLER_VERDICT)
        || n.eq_ignore_ascii_case(crate::workspace_calls::HEADER_RELAYED_CALL_SIGNATURE)
        || n.eq_ignore_ascii_case(lucidos_gateway_base::auth::HEADER_LOCAL_TOKEN)
        || n.eq_ignore_ascii_case(lucidos_gateway_base::auth::HEADER_HOOK_SOCKET_TOKEN)
        || n.eq_ignore_ascii_case(lucidos_engine_socket::CREDENTIAL_HEADER)
        || n.eq_ignore_ascii_case(crate::gateway_protocol::HEADER_GATEWAY_CREDENTIAL)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_CLAIM)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_SIGNATURE)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_LOCAL_BROWSER)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_BROWSER_ORIGIN)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_BROWSER_ORIGIN_SIGNATURE)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_DIAGNOSTIC_OWNER)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_DIAGNOSTIC_APPROVAL)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_DIAGNOSTIC_APPROVAL_NONCE)
        || n.eq_ignore_ascii_case(crate::relay::HEADER_RELAY_CONTRACT)
        || n.eq_ignore_ascii_case(crate::relay_navigation::WAIT_HEADER)
        || crate::relay::RELAY_USER_HEADERS
            .iter()
            .any(|h| n.eq_ignore_ascii_case(h))
        || crate::relay::RELAY_OWNER_APPROVAL_HEADERS
            .iter()
            .any(|h| n.eq_ignore_ascii_case(h))
        || n.eq_ignore_ascii_case(crate::oauth_callback::HEADER_LOCAL_BROWSER)
        || n.eq_ignore_ascii_case(lucidos_gateway_constants::HEADER_BROWSER_ORIGIN)
        || n.eq_ignore_ascii_case(lucidos_gateway_constants::HEADER_BROWSER_ORIGIN_STAMP)
    {
        return true;
    }
    if keep_handover {
        if n.eq_ignore_ascii_case("connection") || n.eq_ignore_ascii_case("upgrade") {
            return false;
        }
        if name == header::ORIGIN {
            return true;
        }
    }
    is_hop_by_hop(name)
}

pub(crate) fn origin_authority_matches_host(origin: &str, host: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    let Some(origin_host) = url.host_str() else {
        return false;
    };
    let origin_authority = match url.port_or_known_default() {
        Some(port) => format!("{origin_host}:{port}"),
        None => origin_host.to_string(),
    };
    let host = host.trim();
    if origin_authority.eq_ignore_ascii_case(host) {
        return true;
    }
    url.scheme() == "https" && url.port().is_none() && origin_host.eq_ignore_ascii_case(host)
}

pub(crate) fn foreign_origin(headers: &HeaderMap) -> Option<&str> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    let ours = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|host| origin_authority_matches_host(origin, host));
    (!ours).then_some(origin)
}

pub(crate) fn vouches_for_origin(headers: &HeaderMap) -> bool {
    headers.contains_key(header::ORIGIN)
        && !headers.contains_key("sec-fetch-site")
        && foreign_origin(headers).is_none()
}

pub(crate) fn is_websocket_upgrade(req: &axum::extract::Request) -> bool {
    let hands_over = req
        .headers()
        .get(header::CONNECTION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        });
    let websocket = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    hands_over && websocket
}

pub fn strip_prefix<'a>(path_and_query: &'a str, slug: &str) -> Option<&'a str> {
    let prefix = format!("/{slug}");
    let rest = path_and_query.strip_prefix(&prefix)?;
    if rest.is_empty() {
        None
    } else if rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

fn strip_frame_capability(path_and_query: &str) -> Cow<'_, str> {
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    let Some((_, stripped)) = lucidos_frame_capability::split(path) else {
        return Cow::Borrowed(path_and_query);
    };
    match query {
        Some(query) => Cow::Owned(format!("{stripped}?{query}")),
        None => Cow::Borrowed(stripped),
    }
}

const MAX_APPROVAL_BODY_BYTES: usize = 256 * 1024;

enum ApprovalRoute<'a> {
    AnswerQuestion { thread_id: &'a str },
    CommandPermission,
    McpPermission,
    CodingAgentPermission,
}

fn match_owner_approval_route(rest: &str) -> Option<ApprovalRoute<'_>> {
    let path = rest.split('?').next().unwrap_or(rest);
    if path == "/api/v1/command-permission/consent" {
        return Some(ApprovalRoute::CommandPermission);
    }
    if path == "/api/v1/mcp-permission/consent" {
        return Some(ApprovalRoute::McpPermission);
    }
    if path == "/api/v1/mcp/consent" {
        return Some(ApprovalRoute::CodingAgentPermission);
    }
    let after = path.strip_prefix("/api/v1/threads/")?;
    let thread_id = after.strip_suffix("/answer-question")?;
    if !thread_id.is_empty() && !thread_id.contains('/') {
        return Some(ApprovalRoute::AnswerQuestion { thread_id });
    }
    None
}

fn has_approval_signature_headers(headers: &HeaderMap) -> bool {
    use lucidos_gateway_stamp::owner_approval::{
        HEADER_APPROVAL_KEY_ID, HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE,
        HEADER_APPROVAL_TIMESTAMP,
    };
    headers.contains_key(HEADER_APPROVAL_KEY_ID)
        || headers.contains_key(HEADER_APPROVAL_NONCE)
        || headers.contains_key(HEADER_APPROVAL_TIMESTAMP)
        || headers.contains_key(HEADER_APPROVAL_SIGNATURE)
}

fn approval_error_response(reason: &str, message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({
            "error": message,
            "reason": reason,
        })),
    )
        .into_response()
}

struct OwnedApprovalBinding {
    card_kind: lucidos_gateway_stamp::owner_approval::OwnerApprovalCardKind,
    thread_id: String,
    card_or_request_id: String,
    decision: String,
    persist_scope: String,
    always_deny: bool,
}

impl OwnedApprovalBinding {
    fn as_ref(&self) -> lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding<'_> {
        lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding {
            card_kind: self.card_kind,
            thread_id: &self.thread_id,
            card_or_request_id: &self.card_or_request_id,
            decision: &self.decision,
            persist_scope: &self.persist_scope,
            always_deny: self.always_deny,
        }
    }
}

fn extract_owner_approval_binding(
    route: ApprovalRoute<'_>,
    headers: &HeaderMap,
    body_bytes: &[u8],
) -> Result<OwnedApprovalBinding, String> {
    use lucidos_gateway_stamp::owner_approval::{OwnerApprovalCardKind, HEADER_APPROVAL_THREAD_ID};

    let json: serde_json::Value = serde_json::from_slice(body_bytes)
        .map_err(|_| "malformed approval JSON body".to_string())?;
    let header_thread_id = headers
        .get(HEADER_APPROVAL_THREAD_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    match route {
        ApprovalRoute::AnswerQuestion { thread_id } => {
            let tool_use_id = json
                .get("tool_use_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing tool_use_id".to_string())?;
            let answer = json
                .get("answer")
                .ok_or_else(|| "missing answer".to_string())?;
            let decision = canonical_answer_decision(answer)?;
            Ok(OwnedApprovalBinding {
                card_kind: OwnerApprovalCardKind::AnswerQuestion,
                thread_id: thread_id.to_string(),
                card_or_request_id: tool_use_id.to_string(),
                decision,
                persist_scope: String::new(),
                always_deny: false,
            })
        }
        ApprovalRoute::CommandPermission
        | ApprovalRoute::McpPermission
        | ApprovalRoute::CodingAgentPermission => {
            let request_id = json
                .get("request_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing request_id".to_string())?;
            let allowed = json
                .get("allowed")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| "missing allowed boolean".to_string())?;
            let persist_scope = json
                .get("persist_scope")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let raw_always_deny = json
                .get("always_deny")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let (card_kind, always_deny) = match route {
                ApprovalRoute::CommandPermission => (
                    OwnerApprovalCardKind::CommandPermission,
                    raw_always_deny && !allowed,
                ),
                ApprovalRoute::McpPermission => (OwnerApprovalCardKind::McpPermission, false),
                ApprovalRoute::CodingAgentPermission => (
                    OwnerApprovalCardKind::CodingAgentPermission,
                    raw_always_deny && !allowed,
                ),
                ApprovalRoute::AnswerQuestion { .. } => unreachable!(),
            };
            Ok(OwnedApprovalBinding {
                card_kind,
                thread_id: header_thread_id,
                card_or_request_id: request_id.to_string(),
                decision: if allowed { "allow" } else { "deny" }.to_string(),
                persist_scope,
                always_deny,
            })
        }
    }
}

fn canonical_answer_decision(answer: &serde_json::Value) -> Result<String, String> {
    let kind = answer
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing answer.kind".to_string())?;
    match kind {
        "Selected" => {
            let option_id = answer
                .get("option_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing answer.option_id".to_string())?;
            Ok(format!("selected:{option_id}"))
        }
        "FreeText" => {
            let text = answer
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing answer.text".to_string())?;
            Ok(format!("free-text:{text}"))
        }
        "MultiSelected" => {
            let ids: Vec<&str> = answer
                .get("option_ids")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "missing answer.option_ids".to_string())?
                .iter()
                .filter_map(|v| v.as_str())
                .collect();
            let text = answer.get("text").and_then(|v| v.as_str()).unwrap_or("");
            Ok(format!("multi-selected:{}:{text}", ids.join(",")))
        }
        "HookInput" => {
            let value = answer.get("value").and_then(|v| v.as_str()).unwrap_or("");
            let create = answer
                .get("create")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Ok(format!("hook-input:{create}:{value}"))
        }
        "Canceled" => Ok("canceled".to_string()),
        "Superseded" => Ok("superseded".to_string()),
        _ => Err(format!("unknown answer.kind: {kind}")),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) enum VerifiedOwnerApproval {
    None,
    Verified {
        key_id: String,
        binding_digest: String,
        now: u64,
    },
}

pub(crate) async fn verify_client_owner_approval(
    method: &axum::http::Method,
    rest: &str,
    headers: &HeaderMap,
    device: Option<&lucidos_gateway_base::auth::AuthenticatedDevice>,
    approval_keys: Option<&std::sync::Arc<crate::approval_keys::ApprovalKeyRegistry>>,
    body: Body,
) -> Result<(Body, VerifiedOwnerApproval), Response> {
    use lucidos_gateway_stamp::owner_approval::{
        HEADER_APPROVAL_KEY_ID, HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE,
        HEADER_APPROVAL_TIMESTAMP, REASON_APPROVAL_ATTESTATION_REQUIRED,
        REASON_APPROVAL_SIGNATURE_INVALID,
    };

    if method != axum::http::Method::POST {
        return Ok((body, VerifiedOwnerApproval::None));
    }
    let Some(route) = match_owner_approval_route(rest) else {
        return Ok((body, VerifiedOwnerApproval::None));
    };
    if !has_approval_signature_headers(headers) {
        return Ok((body, VerifiedOwnerApproval::None));
    }

    let is_answer_question = matches!(route, ApprovalRoute::AnswerQuestion { .. });

    let Some(device) = device else {
        if is_answer_question {
            return Ok((body, VerifiedOwnerApproval::None));
        }
        return Err(approval_error_response(
            REASON_APPROVAL_ATTESTATION_REQUIRED,
            "permission verification requires a paired device session",
        ));
    };
    let Some(approval_keys) = approval_keys else {
        if is_answer_question {
            return Ok((body, VerifiedOwnerApproval::None));
        }
        return Err(approval_error_response(
            REASON_APPROVAL_ATTESTATION_REQUIRED,
            "gateway owner-approval verification is unavailable",
        ));
    };

    let header_str = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let (Some(key_id), Some(nonce), Some(ts_str), Some(signature)) = (
        header_str(HEADER_APPROVAL_KEY_ID),
        header_str(HEADER_APPROVAL_NONCE),
        header_str(HEADER_APPROVAL_TIMESTAMP),
        header_str(HEADER_APPROVAL_SIGNATURE),
    ) else {
        return Err(approval_error_response(
            REASON_APPROVAL_SIGNATURE_INVALID,
            "incomplete owner-approval signature headers",
        ));
    };
    let timestamp = ts_str.parse::<u64>().map_err(|_| {
        approval_error_response(
            REASON_APPROVAL_SIGNATURE_INVALID,
            "invalid owner-approval timestamp header",
        )
    })?;

    let bytes = axum::body::to_bytes(body, MAX_APPROVAL_BODY_BYTES)
        .await
        .map_err(|_| {
            approval_error_response(
                REASON_APPROVAL_SIGNATURE_INVALID,
                "could not read approval request body",
            )
        })?;
    let binding = extract_owner_approval_binding(route, headers, &bytes)
        .map_err(|msg| approval_error_response(REASON_APPROVAL_SIGNATURE_INVALID, &msg))?;

    let now = chrono::Utc::now().timestamp();
    let binding_ref = binding.as_ref();
    let digest =
        match approval_keys.verify_approval_signature(&crate::approval_keys::VerifyApprovalInput {
            device_id: &device.id,
            key_id,
            nonce,
            timestamp,
            signature_b64: signature,
            binding: &binding_ref,
            now,
        }) {
            Ok(digest) => digest,
            Err(crate::approval_keys::ApprovalVerifyError::AttestationRequired(_))
                if is_answer_question =>
            {
                // Forward unstamped so the engine's card check admits
                // ordinary questions without forcing re-attestation after restart.
                return Ok((Body::from(bytes), VerifiedOwnerApproval::None));
            }
            Err(err) => return Err(approval_error_response(err.reason(), err.message())),
        };

    Ok((
        Body::from(bytes),
        VerifiedOwnerApproval::Verified {
            key_id: key_id.to_string(),
            binding_digest: digest,
            now: u64::try_from(now.max(0)).unwrap_or(0),
        },
    ))
}

struct OwnerApprovalProxyInput<'a> {
    method: &'a axum::http::Method,
    rest: &'a str,
    headers: &'a HeaderMap,
    device: Option<&'a lucidos_gateway_base::auth::AuthenticatedDevice>,
    relayed: Option<&'a crate::relay::RelayedOwnerApproval>,
    slug: &'a str,
    stamp_key: Option<&'a StampKey>,
    approval_keys: Option<&'a std::sync::Arc<crate::approval_keys::ApprovalKeyRegistry>>,
}

async fn maybe_verify_owner_approval(
    input: &OwnerApprovalProxyInput<'_>,
    body: Body,
) -> Result<(Body, Vec<(&'static str, String)>), Response> {
    use lucidos_gateway_stamp::owner_approval::{
        HEADER_OWNER_APPROVAL_KEY_ID, HEADER_OWNER_APPROVAL_STAMP,
        REASON_APPROVAL_ATTESTATION_REQUIRED, REASON_APPROVAL_SIGNATURE_INVALID,
    };

    if input.method != axum::http::Method::POST {
        return Ok((body, Vec::new()));
    }
    let Some(route) = match_owner_approval_route(input.rest) else {
        return Ok((body, Vec::new()));
    };

    if let Some(relayed) = input.relayed {
        let Some(device) = input.device else {
            return Err(approval_error_response(
                REASON_APPROVAL_ATTESTATION_REQUIRED,
                "permission verification requires a paired device session",
            ));
        };
        let Some(stamp_key) = input.stamp_key else {
            return Err(approval_error_response(
                REASON_APPROVAL_ATTESTATION_REQUIRED,
                "gateway owner-approval verification is unavailable",
            ));
        };
        let Some(approval_keys) = input.approval_keys else {
            return Err(approval_error_response(
                REASON_APPROVAL_ATTESTATION_REQUIRED,
                "gateway owner-approval verification is unavailable",
            ));
        };
        let bytes = axum::body::to_bytes(body, MAX_APPROVAL_BODY_BYTES)
            .await
            .map_err(|_| {
                approval_error_response(
                    REASON_APPROVAL_SIGNATURE_INVALID,
                    "could not read approval request body",
                )
            })?;
        let binding = extract_owner_approval_binding(route, input.headers, &bytes)
            .map_err(|msg| approval_error_response(REASON_APPROVAL_SIGNATURE_INVALID, &msg))?;
        let actual_digest = binding.as_ref().digest();
        if !lucidos_gateway_base::auth::ct_eq(&actual_digest, &relayed.binding_digest) {
            return Err(approval_error_response(
                REASON_APPROVAL_SIGNATURE_INVALID,
                "relayed approval binding does not match request body",
            ));
        }
        let now_i64 = chrono::Utc::now().timestamp();
        approval_keys
            .consume_relayed_nonce(&device.id, &relayed.nonce, relayed.claim_issued_at, now_i64)
            .map_err(|err| approval_error_response(err.reason(), err.message()))?;
        let now = u64::try_from(now_i64.max(0)).unwrap_or(0);
        let claim = lucidos_gateway_stamp::Claim::OwnerApproval {
            workspace_id: input.slug,
            device_id: &device.id,
            approval_key_id: &relayed.approval_key_id,
            binding_digest: &actual_digest,
        };
        let stamp = stamp_key.sign(claim, now);
        return Ok((
            Body::from(bytes),
            vec![
                (HEADER_OWNER_APPROVAL_STAMP, stamp),
                (
                    HEADER_OWNER_APPROVAL_KEY_ID,
                    relayed.approval_key_id.clone(),
                ),
            ],
        ));
    }

    let (body, verified) = verify_client_owner_approval(
        input.method,
        input.rest,
        input.headers,
        input.device,
        input.approval_keys,
        body,
    )
    .await?;

    let VerifiedOwnerApproval::Verified {
        key_id,
        binding_digest,
        now,
    } = verified
    else {
        return Ok((body, Vec::new()));
    };

    let (Some(device), Some(stamp_key)) = (input.device, input.stamp_key) else {
        return Err(approval_error_response(
            REASON_APPROVAL_ATTESTATION_REQUIRED,
            "gateway owner-approval verification is unavailable",
        ));
    };

    let claim = lucidos_gateway_stamp::Claim::OwnerApproval {
        workspace_id: input.slug,
        device_id: &device.id,
        approval_key_id: &key_id,
        binding_digest: &binding_digest,
    };
    let stamp = stamp_key.sign(claim, now);
    Ok((
        body,
        vec![
            (HEADER_OWNER_APPROVAL_STAMP, stamp),
            (HEADER_OWNER_APPROVAL_KEY_ID, key_id),
        ],
    ))
}

/// What the gateway brings to one engine hop: its credentials, and where an
/// upgrade registers its socket under the authenticated device.
pub struct Hop<'a> {
    pub local_token: &'a str,
    pub stamp_key: Option<&'a StampKey>,
    pub connections: &'a std::sync::Arc<LiveConnections>,
    pub still_paired: &'a (dyn Fn(&str) -> bool + Sync),
    pub approval_keys: Option<&'a std::sync::Arc<crate::approval_keys::ApprovalKeyRegistry>>,
}

pub async fn proxy(
    engine: &EngineAddress,
    slug: &str,
    prefix: &str,
    boot_label: &str,
    hop: &Hop<'_>,
    req: axum::extract::Request,
) -> Response {
    let Hop {
        local_token,
        stamp_key,
        approval_keys,
        ..
    } = *hop;
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_string();

    let Some(rest) = strip_prefix(&path_and_query, slug) else {
        return Response::builder()
            .status(StatusCode::TEMPORARY_REDIRECT)
            .header(header::LOCATION, prefix)
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    };
    let rest = strip_frame_capability(rest);
    let rest = rest.as_ref();

    if is_websocket_upgrade(&req) {
        return proxy_upgrade(engine, rest, slug, prefix, hop, req).await;
    }

    let (parts, body) = req.into_parts();
    let (body, approval_stamp_headers) = match maybe_verify_owner_approval(
        &OwnerApprovalProxyInput {
            method: &parts.method,
            rest,
            headers: &parts.headers,
            device: parts
                .extensions
                .get::<lucidos_gateway_base::auth::AuthenticatedDevice>(),
            relayed: parts.extensions.get::<crate::relay::RelayedOwnerApproval>(),
            slug,
            stamp_key,
            approval_keys,
        },
        body,
    )
    .await
    {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let origin_vouched = vouches_for_origin(&parts.headers);
    let mut upstream = Request::builder().method(parts.method).uri(rest);
    upstream = upstream.header(
        HEADER_CALLER_KIND,
        caller_kind(&parts.headers, &parts.extensions),
    );
    for (name, value) in &parts.headers {
        let consumed = origin_vouched && name == header::ORIGIN;
        if !consumed && !gateway_owns_header(name, false) {
            upstream = upstream.header(name, value);
        }
    }
    upstream = upstream.header("x-forwarded-prefix", prefix);
    for (name, value) in crate::oauth_callback::browser_headers(&parts.extensions, slug, stamp_key)
    {
        upstream = upstream.header(name, value);
    }
    if let Some(device) = parts
        .extensions
        .get::<lucidos_gateway_base::auth::AuthenticatedDevice>()
    {
        for (name, value) in device.forwarded_headers(slug, stamp_key) {
            upstream = upstream.header(name, value);
        }
    }
    for (name, value) in approval_stamp_headers {
        upstream = upstream.header(name, value);
    }
    if let Some(call) = parts
        .extensions
        .get::<crate::workspace_calls::AttestedWorkspaceCall>()
    {
        for (name, value) in call.forwarded_headers(slug, stamp_key) {
            upstream = upstream.header(name, value);
        }
    }
    if let Some(delivery) = parts
        .extensions
        .get::<crate::diagnostic_transport::AttestedDiagnosticDelivery>()
    {
        for (name, value) in delivery.forwarded_headers(slug, stamp_key) {
            upstream = upstream.header(name, value);
        }
    }
    let Ok(upstream) = upstream.body(body) else {
        return (StatusCode::BAD_REQUEST, "malformed request").into_response();
    };

    let upstream = match engine_hop::send(engine, upstream, Credential::Local(local_token)).await {
        Ok(r) => r,
        Err(e) if e.is_foreign() => {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] proxy {} -> {} refused: {}",
                request_path_for_log(&path_and_query),
                engine,
                e
            );
            return (
                StatusCode::BAD_GATEWAY,
                "the engine socket is not this user's",
            )
                .into_response();
        }
        Err(e) => {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] proxy {} -> {} failed: {}",
                request_path_for_log(&path_and_query),
                engine,
                e
            );
            if crate::auth_api::is_nested_frame(&parts.headers) {
                return frame_starting_page();
            }
            return starting_page(boot_label);
        }
    };

    let (parts, body) = upstream.into_parts();
    let mut resp = Response::builder().status(parts.status);
    for (name, value) in &parts.headers {
        if is_hop_by_hop(name) {
            continue;
        }
        resp = resp.header(name, value);
    }
    resp.body(Body::new(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(crate) fn request_path_for_log(target: &str) -> &str {
    target.split(['?', '#']).next().unwrap_or_default()
}

async fn proxy_upgrade(
    engine: &EngineAddress,
    rest: &str,
    slug: &str,
    prefix: &str,
    hop: &Hop<'_>,
    mut req: axum::extract::Request,
) -> Response {
    let Hop {
        local_token,
        stamp_key,
        ..
    } = *hop;
    if let Some(origin) = foreign_origin(req.headers()) {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] websocket upgrade to /{}{} refused: it came from {}, and this gateway \
             is reached at {:?}",
            slug,
            request_path_for_log(rest),
            origin,
            req.headers().get(header::HOST),
        );
        return (
            StatusCode::FORBIDDEN,
            "cross-origin websocket handshakes are not allowed",
        )
            .into_response();
    }

    let Some(client_upgrade) = req.extensions_mut().remove::<hyper::upgrade::OnUpgrade>() else {
        return (StatusCode::BAD_REQUEST, "not an upgradeable connection").into_response();
    };

    let mut upstream = Request::builder().method(req.method().clone()).uri(rest);
    upstream = upstream.header(
        HEADER_CALLER_KIND,
        caller_kind(req.headers(), req.extensions()),
    );
    for (name, value) in req.headers() {
        if !gateway_owns_header(name, true) {
            upstream = upstream.header(name, value);
        }
    }
    upstream = upstream.header("x-forwarded-prefix", prefix);
    for (name, value) in crate::oauth_callback::browser_headers(req.extensions(), slug, stamp_key) {
        upstream = upstream.header(name, value);
    }
    let device = req
        .extensions()
        .get::<lucidos_gateway_base::auth::AuthenticatedDevice>()
        .cloned();
    if let Some(device) = &device {
        for (name, value) in device.forwarded_headers(slug, stamp_key) {
            upstream = upstream.header(name, value);
        }
    }
    let Ok(upstream) = upstream.body(Body::empty()) else {
        return (StatusCode::BAD_REQUEST, "malformed upgrade request").into_response();
    };

    let engine_response =
        match engine_hop::send_upgrade(engine, upstream, Credential::Local(local_token)).await {
            Ok(r) => r,
            Err(e) if e.is_unreachable() => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] websocket upgrade to {}{} could not connect: {}",
                    engine,
                    request_path_for_log(rest),
                    e
                );
                return (StatusCode::SERVICE_UNAVAILABLE, "engine unreachable").into_response();
            }
            Err(e) => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] websocket upgrade to {}{} failed: {}",
                    engine,
                    request_path_for_log(rest),
                    e
                );
                return (StatusCode::BAD_GATEWAY, "upgrade request failed").into_response();
            }
        };

    if engine_response.status() != StatusCode::SWITCHING_PROTOCOLS {
        let (parts, body) = engine_response.into_parts();
        let mut out = Response::builder().status(parts.status);
        for (name, value) in parts.headers.iter() {
            if !is_hop_by_hop(name) {
                out = out.header(name, value);
            }
        }
        return out
            .body(Body::new(body))
            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
    }

    let mut out = Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
    for (name, value) in engine_response.headers().iter() {
        out = out.header(name, value);
    }
    let upstream_upgrade = hyper::upgrade::on(engine_response);

    let splice = tokio::spawn(async move {
        let (client_io, engine_io) = match tokio::try_join!(client_upgrade, upstream_upgrade) {
            Ok(pair) => pair,
            Err(e) => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] websocket upgrade never completed: {}",
                    e
                );
                return;
            }
        };
        splice_websocket(
            &mut hyper_util::rt::TokioIo::new(client_io),
            &mut hyper_util::rt::TokioIo::new(engine_io),
        )
        .await;
    });
    if let Some(device) = device {
        let access = vec![Access::Device(device.id.clone())];
        track_websocket(splice, hop.connections, access, || {
            (hop.still_paired)(&device.id)
        });
    }

    out.body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(crate) async fn splice_websocket(
    client: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
    upstream: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
) {
    if let Err(e) = tokio::io::copy_bidirectional(client, upstream).await {
        if e.kind() != std::io::ErrorKind::ConnectionReset
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            lucidos_gateway_base::log_legacy!("[Gateway] websocket relay ended: {}", e);
        }
    }
}

pub(crate) fn track_websocket(
    mut splice: tokio::task::JoinHandle<()>,
    connections: &std::sync::Arc<LiveConnections>,
    access: Vec<Access>,
    still_held: impl FnOnce() -> bool,
) {
    let mut registration = connections.register(access, still_held);
    tokio::spawn(async move {
        tokio::select! {
            _ = &mut splice => {}
            () = registration.ended() => splice.abort(),
        }
    });
}

pub fn starting_page(label: &str) -> Response {
    boot_splash_response(
        splash_page_html(label, Some(STARTING_POLL_SECS), false),
        STARTING_POLL_SECS,
    )
}

pub(crate) fn remote_opening_page(slug: &str, quiet: bool) -> Response {
    let label = if quiet {
        app_notification_status()
    } else {
        &format!("Opening {slug}…")
    };
    boot_splash_response(
        render_splash(label, None, false, Splash::RemoteOpening { quiet }),
        STARTING_POLL_SECS,
    )
}

pub fn client_upgrade_page(script: &str) -> Response {
    let html = splash_page_html("Updating remote workspace access…", None, true)
        .replace("</head>", &format!("<script>{script}</script></head>"));
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

pub fn failed_page(message: &str) -> Response {
    boot_splash_response(
        splash_page_html(message, None, true),
        FAILED_RETRY_AFTER_SECS,
    )
}

pub(crate) fn boot_failure_page(message: &str, source: &str) -> Response {
    boot_splash_response(
        render_splash(message, None, true, Splash::BootFailure { source }),
        FAILED_RETRY_AFTER_SECS,
    )
}

pub fn stalled_page() -> Response {
    boot_splash_response(
        splash_page_html(
            "This is taking longer than expected.",
            Some(STALLED_POLL_SECS),
            true,
        ),
        STALLED_POLL_SECS,
    )
}

const STARTING_POLL_SECS: u32 = 2;
const STALLED_POLL_SECS: u32 = 10;
const FAILED_RETRY_AFTER_SECS: u32 = 60;

pub fn frame_starting_page() -> Response {
    frame_page(STARTING_POLL_SECS)
}

pub fn frame_stalled_page() -> Response {
    frame_page(STALLED_POLL_SECS)
}

pub fn frame_failed_page() -> Response {
    frame_page(FAILED_RETRY_AFTER_SECS)
}

fn frame_page(refresh_secs: u32) -> Response {
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="refresh" content="{refresh_secs}"><meta name="color-scheme" content="light dark"></head><body></body></html>"#
    );
    waiting_response(refresh_secs)
        .body(Body::from(html))
        .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
}

fn boot_splash_response(html: String, retry_after: u32) -> Response {
    waiting_response(retry_after)
        .header("x-lucidos-boot-splash", HeaderValue::from_static("1"))
        .body(Body::from(html))
        .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
}

fn waiting_response(retry_after: u32) -> axum::http::response::Builder {
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )
        .header(header::RETRY_AFTER, HeaderValue::from(retry_after))
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
}

fn splash_page_html(label: &str, refresh_secs: Option<u32>, escape: bool) -> String {
    render_splash(label, refresh_secs, escape, Splash::Boot)
}

enum Splash<'a> {
    Boot,
    BootFailure { source: &'a str },
    RemoteOpening { quiet: bool },
}

fn render_splash(
    label: &str,
    refresh_secs: Option<u32>,
    escape: bool,
    splash: Splash<'_>,
) -> String {
    const HEAD_A: &str = r##"><head><meta charset="utf-8">
"##;
    const HEAD_B: &str = r##"
<link rel="icon" type="image/svg+xml" href="data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'><defs><radialGradient id='g' gradientUnits='userSpaceOnUse' cx='30' cy='22' r='125'><stop offset='0' stop-color='%232d83e0'/><stop offset='1' stop-color='%230a4ea8'/></radialGradient></defs><rect width='100' height='100' rx='22' fill='url(%23g)'/><g transform='translate(13 13) scale(0.74)' fill='%23fff'><rect x='17' y='17' width='29' height='29' rx='7'/><rect x='17' y='54' width='29' height='29' rx='7'/><rect x='54' y='54' width='29' height='29' rx='7'/><path d='M68.5 12 C71 25 74 28.5 87 31 C74 33.5 71 37 68.5 50 C66 37 63 33.5 50 31 C63 28.5 66 25 68.5 12 Z'/></g></svg>">
<title>"##;
    const STYLE_OPEN: &str = r##"</title>
<style>
"##;
    const GATEWAY_CSS_AND_BODY: &str = r##"
html,body{margin:0;height:100%}
/* Paint the gradient on the root with a base colour + fixed attachment so it
covers the whole viewport, the iOS standalone-PWA bottom safe-area / overscroll
region included. The fixed, viewport-sized .boot-splash element leaves that strip
uncovered, and iOS fills it with the flat BASE COLOUR rather than the gradient
image, so the base is what is actually seen there, butted against the gradient
above it. #145eb9 is the gradient's own colour at the seam (progress 0.70, the
mean across the bottom edge, which runs 0.62 to 0.84 and is aspect-independent);
the 100%-stop #0a4ea8 that used to sit here read as a darker band. Keep this in
step with index.html's FOUC script, which paints <html> for the same reason. */
html{background:#145eb9 radial-gradient(125% 125% at 30% 22%,#2d83e0 0%,#0a4ea8 100%) no-repeat fixed}
/* The deviations from the shared splash stylesheet above, and nothing else.
Every size, color, font and animation comes from there. */
/* 1. The app's status is always one short line (nowrap + ellipsis). These labels
are sentences (a boot phase, or the reason a workspace cannot open), so let them
wrap rather than truncate. The status hangs below the mark, out of flow, so a
wrapped label grows downward and the mark stays where the app document puts it. */
.boot-splash-status{height:auto;white-space:normal;overflow:visible}
/* 2. This page can still be replaced by a reload (the no-script refresh, a new
kind of page, the swap to the app) and every reload restarts its animations, so
a breathe would snap back to full opacity. Overriding animation-NAME alone reuses the shared
timing: the reveal on first paint, then the mark simply stands there. The
workspace document, which does not reload, picks the breathe up when it takes
over. Scoped away from reduced motion because these rules sit after the shared
sheet and would otherwise put a name back on the animation it silences there.
`:where` keeps the scope weightless, so the cascade is what it was unscoped. */
:where(:root:not([data-motion="reduce"])) .boot-splash-mark{animation-name:boot-mark-reveal}
:where(:root:not([data-motion="reduce"])) .boot-splash-formed .boot-splash-mark{animation-name:none}
</style>
<script>(function(){
  var s=location.pathname.split('/')[1],d=document.documentElement;
  function pref(k){try{return localStorage.getItem(s&&s!=='~'?'ws:'+s+':'+k:k)}catch(e){return null}}
  var k='lucidos-motion',v=pref(k),r=v==='reduce'||(v!=='full'&&matchMedia('(prefers-reduced-motion: reduce)').matches);
  d.setAttribute('data-motion',r?'reduce':'full');
  if(d.hasAttribute('data-boot-splash-quiet')){
    var t=pref('lucidos-theme-mode'),light=t==='light'||(t!=='dark'&&matchMedia('(prefers-color-scheme: light)').matches);
    d.setAttribute('data-theme-mode',light?'light':'dark');
    d.style.colorScheme=light?'light':'dark';
  }
})()</script>
</head>
<body>
"##;
    const HANDOVER: &str = r##"<script>try{var f=sessionStorage.getItem('lucidos-splash-mark-formed')==='1';sessionStorage.setItem('lucidos-splash-mark-formed','1');if(f){document.querySelector('.boot-splash').classList.add('boot-splash-formed')}}catch(e){}</script>"##;
    const ESCAPE_LINK: &str =
        r##"<a class="boot-splash-escape" href="/~/?pick">Back to workspaces</a>"##;
    let escape_html = if escape { ESCAPE_LINK } else { "" };
    let (diagnostic_link, diagnostics) = if let Splash::BootFailure { source } = splash {
        (
            format!(
                r##"<a class="boot-splash-escape" href="#send-diagnostics" data-diagnostic-source="{}">Send diagnostics</a>"##,
                escape_html_text(source)
            ),
            concat!(
                include_str!("diagnostic_splash.html"),
                "<script>",
                include_str!("diagnostic_splash.js"),
                "</script>"
            ),
        )
    } else {
        (String::new(), "")
    };
    let (refresh_html, poll_attrs) = match refresh_secs {
        Some(secs) => (
            format!(r#"<noscript><meta http-equiv="refresh" content="{secs}"></noscript>"#),
            format!(
                r#" data-poll-secs="{secs}" data-ready-label="{}""#,
                escape_html_text(app_status_text())
            ),
        ),
        None => (String::new(), String::new()),
    };
    let opening = matches!(splash, Splash::RemoteOpening { .. });
    let quiet = matches!(splash, Splash::RemoteOpening { quiet: true });
    let label = escape_html_text(label);
    let title = if opening {
        &label
    } else if refresh_secs.is_some() {
        "Starting…"
    } else {
        "Cannot open workspace"
    };
    let (root_attr, cover_class, status_class, mark, handover) = if quiet {
        (
            " data-boot-splash-quiet",
            " boot-splash-quiet",
            " notification-progress-status",
            "",
            "",
        )
    } else {
        ("", "", "", app_mark_svg(), HANDOVER)
    };
    let poller = if opening {
        &opening_wait_script()
    } else {
        SPLASH_POLLER
    };
    let noscript = if opening {
        format!("<noscript>{ESCAPE_LINK}</noscript>")
    } else {
        String::new()
    };
    let css = app_splash_css();
    let device_meta = app_device_meta();
    format!(
        "<!doctype html><html{root_attr}{HEAD_A}{refresh_html}\n{device_meta}{HEAD_B}{title}{STYLE_OPEN}{css}{GATEWAY_CSS_AND_BODY}\
         <div class=\"boot-splash{cover_class}\"{poll_attrs}>\n{mark}\n<div class=\"boot-splash-foot\">\n\
         <div class=\"boot-splash-status boot-splash-status-shown{status_class}\" role=\"status\" aria-live=\"polite\">{label}</div>\n\
         {escape_html}{diagnostic_link}{noscript}\n</div>\n</div>\n{handover}\n{poller}\n{diagnostics}\n</body></html>"
    )
}

fn opening_wait_script() -> String {
    let header = crate::relay_navigation::WAIT_HEADER;
    format!(
        r#"<script>(function(){{
  function wait() {{
    fetch(location.href, {{headers: {{'{header}': '1'}}, cache: 'no-store', redirect: 'manual'}})
      .then(function() {{ location.reload(); }}, function() {{ setTimeout(wait, 1000); }});
  }}
  wait();
}})()</script>"#
    )
}

const SPLASH_POLLER: &str = r##"<script>(function(){var splash=document.querySelector('.boot-splash'),secs=Number(splash&&splash.getAttribute('data-poll-secs'));if(!secs)return;var every=secs*1000;if(!window.fetch||!window.DOMParser){setTimeout(function(){location.reload()},every);return}var status=splash.querySelector('.boot-splash-status'),ready=splash.getAttribute('data-ready-label'),swap;function reload(){location.reload()}function still(){return document.documentElement.getAttribute('data-motion')==='reduce'}function kind(doc){var s=doc.querySelector('.boot-splash');return s?s.getAttribute('data-poll-secs')+(s.querySelector('.boot-splash-escape')?'+escape':''):''}var mine=kind(document);function show(text,then){if(!status||text===status.textContent){if(then)then();return}clearTimeout(swap);status.classList.add('boot-splash-status-swap');swap=setTimeout(function(){status.textContent=text;status.classList.remove('boot-splash-status-swap');if(then)setTimeout(then,still()?0:300)},still()?0:150)}function poll(){fetch(location.href,{headers:{Accept:'text/html'},cache:'no-store'}).then(function(r){if(!r.headers.get('x-lucidos-boot-splash'))return r.ok&&ready?show(ready,reload):reload();return r.text().then(function(html){var doc=new DOMParser().parseFromString(html,'text/html');if(kind(doc)!==mine)return reload();var next=doc.querySelector('.boot-splash-status');if(next)show(next.textContent);setTimeout(poll,every)})}).catch(function(){setTimeout(poll,every)})}setTimeout(poll,every)})()</script>"##;

const APP_INDEX_HTML: &str = include_str!("../../lucidos-app/index.html");

const CSS_START: &str = "/* lucidos-boot-splash-css-start */";
const CSS_END: &str = "/* lucidos-boot-splash-css-end */";
const MARK_START: &str = "<!-- lucidos-boot-splash-mark-start -->";
const MARK_END: &str = "<!-- lucidos-boot-splash-mark-end -->";
const STATUS_OPEN: &str =
    r#"<div class="boot-splash-status boot-splash-status-shown" role="status" aria-live="polite">"#;

fn app_splash_css() -> &'static str {
    slice_between(APP_INDEX_HTML, CSS_START, CSS_END).unwrap_or("")
}

fn app_mark_svg() -> &'static str {
    slice_between(APP_INDEX_HTML, MARK_START, MARK_END).unwrap_or("")
}

fn app_status_text() -> &'static str {
    slice_between(APP_INDEX_HTML, STATUS_OPEN, "</div>").unwrap_or("")
}

fn app_notification_status() -> &'static str {
    slice_between(APP_INDEX_HTML, "var notificationStatusText = '", "'")
        .expect("the app shell supplies the notification label")
}

fn app_device_meta() -> String {
    APP_INDEX_HTML
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.starts_with(r#"<meta name="viewport""#)
                || line.starts_with(r#"<meta name="apple-mobile-web-app-"#)
                || line.starts_with(r#"<meta name="theme-color""#)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn slice_between<'a>(haystack: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = haystack.find(open)? + open.len();
    let end = haystack[start..].find(close)? + start;
    Some(&haystack[start..end])
}

fn escape_html_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
const TEST_LOCAL_TOKEN: &str = "gateway-own-token";

#[cfg(test)]
fn always_paired(_: &str) -> bool {
    true
}

#[cfg(test)]
fn test_hop(stamp_key: Option<&StampKey>) -> Hop<'_> {
    static CONNECTIONS: std::sync::LazyLock<std::sync::Arc<LiveConnections>> =
        std::sync::LazyLock::new(Default::default);
    Hop {
        local_token: TEST_LOCAL_TOKEN,
        stamp_key,
        connections: &CONNECTIONS,
        still_paired: &always_paired,
        approval_keys: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_prefix_handles_root_and_subpaths() {
        assert_eq!(strip_prefix("/dev/", "dev"), Some("/"));
        assert_eq!(
            strip_prefix("/dev/api/v1/events", "dev"),
            Some("/api/v1/events")
        );
        assert_eq!(
            strip_prefix("/dev/assets/x.js?v=1", "dev"),
            Some("/assets/x.js?v=1")
        );
        assert_eq!(strip_prefix("/dev", "dev"), None);
    }

    #[test]
    fn strip_prefix_rejects_foreign_slugs() {
        assert_eq!(strip_prefix("/devx/foo", "dev"), None);
        assert_eq!(strip_prefix("/other/foo", "dev"), None);
        assert_eq!(strip_prefix("/api/v1/health", "dev"), None);
    }

    #[test]
    fn the_app_splash_stylesheet_and_mark_are_extractable() {
        for marker in [CSS_START, CSS_END, MARK_START, MARK_END] {
            assert_eq!(APP_INDEX_HTML.matches(marker).count(), 1, "{marker}");
        }
        let css = app_splash_css();
        assert!(css.contains(".boot-splash-mark"), "{css}");
        assert!(css.contains("@keyframes boot-mark-reveal"), "{css}");
        assert!(css.contains("@keyframes boot-mark-breathe"), "{css}");
        let mark = app_mark_svg();
        assert!(mark.contains(r#"<svg class="boot-splash-mark""#), "{mark}");
        assert!(mark.contains("<rect"), "{mark}");
        assert!(mark.contains("</svg>"), "{mark}");
    }

    #[test]
    fn a_waiting_page_hands_over_on_the_app_documents_status() {
        assert_eq!(APP_INDEX_HTML.matches(STATUS_OPEN).count(), 1);
        let text = app_status_text();
        assert!(!text.trim().is_empty(), "the app's baked status must lift");
        assert!(!text.contains('<') && !text.contains('\n'), "{text}");
        let stamp = format!(r#"data-ready-label="{}""#, escape_html_text(text));
        assert!(splash_page_html("Starting engine…", Some(2), false).contains(&stamp));
        assert!(splash_page_html("Taking longer", Some(10), true).contains(&stamp));
        assert!(!splash_page_html("Cannot open", None, true).contains(r#"data-ready-label=""#));
    }

    #[test]
    fn splash_page_is_built_from_the_app_splash_not_a_copy_of_it() {
        let html = splash_page_html("Starting engine", Some(2), true);
        assert!(html.contains(app_splash_css()), "{html}");
        assert!(html.contains(app_mark_svg()), "{html}");
        assert!(html.contains(r#"<div class="boot-splash""#), "{html}");
        assert!(app_splash_css().contains(".boot-splash-foot"));
        let foot = html
            .split(r#"<div class="boot-splash-foot">"#)
            .nth(1)
            .expect("the page must carry the shared foot");
        assert!(foot.trim_start().starts_with(STATUS_OPEN), "{html}");
        assert!(foot.contains("Back to workspaces"), "{html}");
        let tail = html.split("</style>").next().unwrap_or_default();
        let tail = tail.split("html,body{margin:0").nth(1).unwrap_or_default();
        let tail = strip_css_comments(tail);
        assert!(!tail.contains("rem"), "{tail}");
        assert!(!tail.contains("font-"), "{tail}");
    }

    #[test]
    fn splash_page_lays_out_in_the_app_documents_viewport() {
        let app_tag = |prefix: &str| {
            APP_INDEX_HTML
                .lines()
                .map(str::trim)
                .find(|line| line.starts_with(prefix))
                .unwrap_or_else(|| panic!("index.html must declare {prefix}"))
        };
        let viewport = app_tag(r#"<meta name="viewport""#);
        assert!(viewport.contains("viewport-fit=cover"), "{viewport}");
        let html = splash_page_html("Starting engine…", Some(2), false);
        assert!(html.contains(viewport), "{html}");
        assert_eq!(
            html.matches(r#"<meta name="viewport""#).count(),
            1,
            "{html}"
        );
        let status_bar = app_tag(r#"<meta name="apple-mobile-web-app-status-bar-style""#);
        assert!(html.contains(status_bar), "{html}");
        let theme_color = app_tag(r#"<meta name="theme-color""#);
        assert!(html.contains(theme_color), "{html}");
        assert_eq!(
            html.matches(r#"<meta name="theme-color""#).count(),
            1,
            "{html}"
        );
    }

    #[test]
    fn splash_page_carries_no_ios_status_bar_strip() {
        assert!(!APP_INDEX_HTML.contains("status-bar-fill"));
        let html = splash_page_html("Starting engine…", Some(2), false);
        assert!(!html.contains("status-bar-fill"), "{html}");
        assert!(!html.contains("data-ios-status-bar"), "{html}");
    }

    #[test]
    fn splash_page_resolves_motion_before_the_splash_paints() {
        let html = splash_page_html("Starting engine", Some(2), false);
        let contract = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/lucidos-sdk/src/appearance.ts"
        ))
        .expect("packages/lucidos-sdk/src/appearance.ts must exist");
        assert!(
            contract.contains("export const MOTION_STORAGE_KEY = 'lucidos-motion';"),
            "the page reads the mirror under the contract's key"
        );
        assert!(html.contains("'ws:'+s+':'+k"), "{html}");
        assert!(html.contains("k='lucidos-motion'"), "{html}");
        let set = html
            .find("setAttribute('data-motion'")
            .expect("the page must set data-motion");
        let splash = html.find(r#"<div class="boot-splash""#).unwrap();
        assert!(
            set < splash,
            "data-motion must be set before the splash markup"
        );
        assert!(html.contains(
            r#":where(:root:not([data-motion="reduce"])) .boot-splash-mark{animation-name:boot-mark-reveal}"#
        ));
        assert!(!html.contains("prefers-reduced-motion:no-preference"));
    }

    #[test]
    fn escape_link_is_styled_by_the_shared_sheet_not_a_local_copy() {
        assert!(
            app_splash_css().contains(".boot-splash-escape"),
            "the shared sheet must own the escape link's appearance"
        );
        let html = splash_page_html("This is taking longer than expected.", Some(10), true);
        let tail = html.split("</style>").next().unwrap_or_default();
        let tail = tail.split("html,body{margin:0").nth(1).unwrap_or_default();
        assert!(
            !strip_css_comments(tail).contains(".boot-splash-escape"),
            "{tail}"
        );
    }

    #[test]
    fn splash_canvas_base_colour_matches_the_app_document() {
        let app_base = APP_INDEX_HTML
            .split("<body style=\"background:")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .expect("index.html body must paint the boot canvas");
        assert!(
            app_base.starts_with('#') && app_base.len() == 7,
            "unexpected base colour in index.html: {app_base}"
        );
        let html = splash_page_html("Starting engine", Some(2), false);
        assert!(
            html.contains(&format!("html{{background:{app_base} radial-gradient(")),
            "gateway canvas base drifted from index.html ({app_base}): {html}"
        );
    }

    fn strip_css_comments(css: &str) -> String {
        let mut out = String::new();
        let mut rest = css;
        while let Some(open) = rest.find("/*") {
            out.push_str(&rest[..open]);
            rest = match rest[open..].find("*/") {
                Some(close) => &rest[open + close + 2..],
                None => "",
            };
        }
        out.push_str(rest);
        out
    }

    #[test]
    fn splash_keeps_the_mark_built_across_every_document_in_a_boot() {
        for html in [
            splash_page_html("Starting engine", Some(2), false),
            splash_page_html("This is taking longer than expected.", Some(10), true),
        ] {
            assert!(
                html.contains("sessionStorage.setItem('lucidos-splash-mark-formed','1')"),
                "{html}"
            );
            assert!(
                html.contains("sessionStorage.getItem('lucidos-splash-mark-formed')"),
                "{html}"
            );
            assert!(
                html.contains("classList.add('boot-splash-formed')"),
                "{html}"
            );
            assert!(
                html.contains(".boot-splash-formed .boot-splash-mark{animation-name:none}"),
                "{html}"
            );
        }
    }

    #[test]
    fn starting_splash_renders_the_phase_label_and_has_no_escape_link() {
        let html = splash_page_html("Running migrations…", Some(2), false);
        assert!(html.contains("Running migrations…"));
        assert!(html.contains(r#"data-poll-secs="2""#));
        assert!(!html.contains("<a "));
        assert!(!html.contains("/~/?pick"));
        assert!(!html.contains("Back to workspaces"));
        assert!(!html.contains("boot-escape"));
        assert!(!html.contains("show-escape"));
        assert!(!html.contains("lucidos-boot-since"));
    }

    #[test]
    fn a_new_phase_crossfades_in_place_rather_than_reloading() {
        let html = splash_page_html("Recovering sessions…", Some(2), false);
        assert!(
            html.contains(r#"<noscript><meta http-equiv="refresh" content="2"></noscript>"#),
            "{html}"
        );
        assert_eq!(html.matches("http-equiv=\"refresh\"").count(), 1, "{html}");
        assert!(html.contains(r#"data-poll-secs="2""#), "{html}");
        assert!(html.contains(SPLASH_POLLER), "{html}");
        assert!(SPLASH_POLLER.contains("boot-splash-status-swap"));
        assert!(app_splash_css().contains(".boot-splash-status.boot-splash-status-swap"));
    }

    #[test]
    fn retrying_splash_states_the_reason_and_keeps_refreshing() {
        let resp = starting_page(
            &lucidos_gateway_base::boot_failure::BootFailure::retrying(
                "The Docker daemon is not running yet.",
                2,
                5,
            )
            .message(),
        );
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let html = splash_page_html(
            "The Docker daemon is not running yet. Retrying… (attempt 2 of 5)",
            Some(2),
            false,
        );
        assert!(
            html.contains("The Docker daemon is not running yet."),
            "{html}"
        );
        assert!(html.contains("Retrying… (attempt 2 of 5)"), "{html}");
        assert!(html.contains(r#"data-poll-secs="2""#), "{html}");
        assert!(html.contains("<title>Starting…</title>"), "{html}");
    }

    #[test]
    fn stalled_splash_has_manual_escape_link_and_slower_refresh() {
        let html = splash_page_html("This is taking longer than expected.", Some(10), true);
        assert!(html.contains("This is taking longer than expected."));
        assert!(html.contains(r#"data-poll-secs="10""#));
        assert!(html.contains(r#"<noscript><meta http-equiv="refresh" content="10"></noscript>"#));
        assert!(html.contains(r##"href="/~/?pick""##));
        assert!(html.contains("Back to workspaces"));
        assert!(!html.contains("show-escape"));
        assert!(!html.contains("lucidos-boot-since"));
    }

    #[test]
    fn stalled_page_is_503_with_boot_splash_marker() {
        let resp = stalled_page();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()
                .get("x-lucidos-boot-splash")
                .map(|v| v.to_str().unwrap()),
            Some("1")
        );
    }

    #[test]
    fn terminal_boot_splash_offers_a_gateway_only_diagnostic_dialog() {
        let html = render_splash(
            "Could not start",
            None,
            true,
            Splash::BootFailure {
                source: "workspace-a",
            },
        );
        assert!(html.contains(r#"data-diagnostic-source="workspace-a""#));
        assert!(html.contains("Back to workspaces"));
        assert!(html.contains("/~/api/v1/diagnostic-bundles"));
        assert!(html.contains("data-diagnostic-dialog"));
        assert!(!splash_page_html("Starting", Some(2), false).contains("data-diagnostic-dialog"));
    }

    #[test]
    fn failure_splash_states_the_cause_with_no_refresh_but_an_escape_link() {
        let html = splash_page_html(
            "Lucidos 0.15.0 cannot open this workspace: its database was created by a \
             newer version of Lucidos.",
            None,
            true,
        );
        assert!(
            html.contains("its database was created by a newer version"),
            "{html}"
        );
        assert!(!html.contains("http-equiv=\"refresh\""), "{html}");
        assert!(!html.contains(r#"data-poll-secs=""#), "{html}");
        assert!(
            html.contains("<title>Cannot open workspace</title>"),
            "{html}"
        );
        assert!(!html.contains("Starting…"), "{html}");
        assert!(html.contains(r##"href="/~/?pick""##));
        assert!(html.contains("Back to workspaces"));
    }

    #[test]
    fn splash_escapes_html_in_the_label() {
        let html = splash_page_html(r#"<script>alert("x")</script> & 'quoted'"#, None, false);
        assert_eq!(
            html.matches("<script>").count(),
            3,
            "raw tag survived: {html}"
        );
        assert!(
            html.contains(
                "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;quoted&#39;"
            ),
            "{html}"
        );
    }

    #[test]
    fn failed_page_is_503_with_boot_splash_marker() {
        let resp = failed_page("Lucidos 0.15.0 cannot open this workspace.");
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()
                .get("x-lucidos-boot-splash")
                .map(|v| v.to_str().unwrap()),
            Some("1")
        );
    }

    #[test]
    fn hop_by_hop_predicate_matches_framing_headers() {
        assert!(is_hop_by_hop(&HeaderName::from_static("connection")));
        assert!(is_hop_by_hop(&HeaderName::from_static("transfer-encoding")));
        assert!(is_hop_by_hop(&HeaderName::from_static("upgrade")));
        assert!(!is_hop_by_hop(&HeaderName::from_static("content-type")));
        assert!(!is_hop_by_hop(&HeaderName::from_static("content-encoding")));
    }
}

#[cfg(test)]
mod proxy_tests {
    use super::*;
    use lucidos_gateway_base::boot_phase::DEFAULT_LABEL;
    use lucidos_gateway_base::engine_hop::test_engine;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const TEST_DEVICE_LABEL: &str = "Café iPhone";
    pub(super) const TEST_DEVICE_LABEL_HEADER: &str = "x-lucidos-device-label: caf%c3%a9%20iphone";

    pub(super) fn test_device(id: &str) -> lucidos_gateway_base::auth::AuthenticatedDevice {
        lucidos_gateway_base::auth::AuthenticatedDevice {
            id: id.into(),
            label: TEST_DEVICE_LABEL.into(),
        }
    }

    async fn capturing_upstream() -> (
        tempfile::TempDir,
        EngineAddress,
        Arc<tokio::sync::Mutex<String>>,
    ) {
        let dir = test_engine::scratch();
        let (listener, addr) = test_engine::bind(&dir);
        let captured = Arc::new(tokio::sync::Mutex::new(String::new()));
        let c = captured.clone();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                *c.lock().await = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
                let _ = sock.flush().await;
            }
        });
        (dir, addr, captured)
    }

    fn request(method: &str, uri: &str, body: Body) -> axum::extract::Request {
        axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .body(body)
            .unwrap()
    }

    #[tokio::test]
    async fn restore_provenance_survives_consumed_origin_and_replaces_forgery() {
        for local in [false, true] {
            let (_dir, target, captured) = capturing_upstream().await;
            let mut req = axum::http::Request::builder()
                .method("POST")
                .uri("/dev/api/v1/chat/stream")
                .header("host", "gateway.example:5252")
                .header("origin", "http://gateway.example:5252")
                .header(HEADER_CALLER_KIND, "local-process")
                .body(Body::empty())
                .unwrap();
            if local {
                req.extensions_mut()
                    .insert(lucidos_gateway_base::auth::AuthenticatedLocalProcess);
            }
            let response =
                proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
            assert_eq!(response.status(), StatusCode::OK);
            let got = captured.lock().await.to_lowercase();
            assert!(!got.contains("\r\norigin:"));
            assert!(got.contains("x-lucidos-caller-kind: browser\r\n"));
            assert!(!got.contains("x-lucidos-caller-kind: local-process"));
        }
    }

    #[test]
    fn restore_provenance_is_owned_on_both_transports_and_requires_authentication() {
        let name = HeaderName::from_static(HEADER_CALLER_KIND);
        assert!(gateway_owns_header(&name, false));
        assert!(gateway_owns_header(&name, true));
        let mut extensions = axum::http::Extensions::new();
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_CALLER_KIND, "local-process".parse().unwrap());
        assert_eq!(caller_kind(&headers, &extensions), "external");
        extensions.insert(lucidos_gateway_base::auth::AuthenticatedLocalProcess);
        assert_eq!(caller_kind(&headers, &extensions), "local-process");
        let mut agent = axum::http::Extensions::new();
        agent.insert(lucidos_gateway_base::auth::AgentRestoreCaller);
        assert_eq!(caller_kind(&headers, &agent), "local-process");
        extensions.insert(test_device("paired"));
        assert_eq!(caller_kind(&headers, &extensions), "browser");
    }

    #[tokio::test]
    async fn adds_forwarded_prefix_and_keeps_accept_encoding() {
        let (_dir, target, captured) = capturing_upstream().await;
        let req = axum::http::Request::builder()
            .method("GET")
            .uri("/dev/")
            .header("accept-encoding", "gzip, br")
            .header("accept-language", "en-US")
            .body(Body::empty())
            .unwrap();
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            got.contains("x-forwarded-prefix: /dev/"),
            "the forwarded prefix must be added; upstream saw:\n{got}"
        );
        assert!(
            got.contains("accept-encoding"),
            "accept-encoding must be forwarded (compression stays intact); upstream saw:\n{got}"
        );
        assert!(
            got.contains("accept-language"),
            "other request headers must pass through; upstream saw:\n{got}"
        );
    }

    #[tokio::test]
    async fn the_frame_capability_segment_never_reaches_the_engine() {
        let (_dir, target, captured) = capturing_upstream().await;
        let resp = proxy(
            &target,
            "dev",
            "/dev/",
            DEFAULT_LABEL,
            &test_hop(None),
            request(
                "GET",
                "/dev/~cap/6a0b~site-publisher~00/app/x/s.css?v=2",
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.clone();
        assert!(
            got.starts_with("GET /app/x/s.css?v=2 "),
            "the capability must be stripped and the query kept; upstream saw:\n{got}"
        );
        assert!(
            !got.contains("~cap"),
            "no trace of the pass may reach the engine; upstream saw:\n{got}"
        );
    }

    #[test]
    fn stripping_a_capability_leaves_an_ordinary_path_alone() {
        for path in [
            "/api/v1/sdk.js",
            "/data/artifacts/x.png?t=1",
            "/~cap",
            "/~cap/tok",
            "/",
        ] {
            assert_eq!(strip_frame_capability(path), path, "{path}");
        }
    }

    #[test]
    fn the_capability_is_cut_out_of_the_path_and_never_out_of_the_query() {
        assert_eq!(
            strip_frame_capability("/~cap/tok/data/x.png?to=/a/b"),
            "/data/x.png?to=/a/b"
        );
        assert_eq!(
            strip_frame_capability("/~cap/tok?x=/y/data/z"),
            "/~cap/tok?x=/y/data/z"
        );
    }

    #[tokio::test]
    async fn strips_client_spoofed_forwarded_prefix() {
        let (_dir, target, captured) = capturing_upstream().await;
        let req = axum::http::Request::builder()
            .method("GET")
            .uri("/dev/")
            .header("x-forwarded-prefix", "/evil/")
            .body(Body::empty())
            .unwrap();
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            got.contains("x-forwarded-prefix: /dev/"),
            "the gateway's own prefix must be forwarded; upstream saw:\n{got}"
        );
        assert!(
            !got.contains("/evil/"),
            "a client-spoofed x-forwarded-prefix must be stripped; upstream saw:\n{got}"
        );
    }

    #[tokio::test]
    async fn strips_client_spoofed_forwarded_host() {
        let (_dir, target, captured) = capturing_upstream().await;
        let req = axum::http::Request::builder()
            .method("GET")
            .uri("/dev/")
            .header("host", "gateway.example:5251")
            .header("x-forwarded-host", "evil.example")
            .body(Body::empty())
            .unwrap();
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            !got.contains("x-forwarded-host"),
            "a client-spoofed x-forwarded-host must be stripped and not re-injected; upstream saw:\n{got}"
        );
        assert!(
            !got.contains("evil.example"),
            "the forged forwarded-host value must not reach the upstream; upstream saw:\n{got}"
        );
    }

    async fn upstream_saw_post(host: &str, origin: &str, sec_fetch_site: Option<&str>) -> String {
        let (_dir, target, captured) = capturing_upstream().await;
        let mut builder = axum::http::Request::builder()
            .method("POST")
            .uri("/dev/api/v1/notification/read")
            .header("host", host)
            .header("origin", origin);
        if let Some(site) = sec_fetch_site {
            builder = builder.header("sec-fetch-site", site);
        }
        let req = builder.body(Body::empty()).unwrap();
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let seen = captured.lock().await;
        seen.to_lowercase()
    }

    #[tokio::test]
    async fn our_own_page_on_plain_http_reaches_the_engine_with_no_origin() {
        let got = upstream_saw_post("100.70.0.1:5252", "http://100.70.0.1:5252", None).await;
        assert!(
            !got.contains("origin:"),
            "a vouched Origin must be consumed; upstream saw:\n{got}"
        );
    }

    #[tokio::test]
    async fn a_foreign_origin_still_reaches_the_engine_to_be_refused() {
        for origin in [
            "http://100.70.0.1:5251",
            "https://evil.example",
            "http://100.70.0.1",
            "null",
        ] {
            let got = upstream_saw_post("100.70.0.1:5252", origin, None).await;
            assert!(
                got.contains(&format!("origin: {origin}")),
                "a foreign Origin must be forwarded verbatim; upstream saw:\n{got}"
            );
        }
    }

    #[tokio::test]
    async fn with_fetch_metadata_the_engine_gets_both_headers() {
        let got =
            upstream_saw_post("name.ts.net", "https://name.ts.net", Some("same-origin")).await;
        assert!(got.contains("origin: https://name.ts.net"), "{got}");
        assert!(got.contains("sec-fetch-site: same-origin"), "{got}");
    }

    #[test]
    fn an_origin_with_no_host_is_not_vouched_for() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "http://100.70.0.1:5252".parse().unwrap());
        assert!(!vouches_for_origin(&headers));
        headers.insert(header::HOST, "100.70.0.1:5252".parse().unwrap());
        assert!(vouches_for_origin(&headers));
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(!vouches_for_origin(&headers));
    }

    #[tokio::test]
    async fn the_gateway_vouches_for_its_own_hop() {
        let (_dir, target, captured) = capturing_upstream().await;
        let req = request("GET", "/dev/api/v1/threads/list", Body::empty());
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            got.contains(&format!(
                "{}: {TEST_LOCAL_TOKEN}",
                lucidos_gateway_base::auth::HEADER_LOCAL_TOKEN
            )),
            "the gateway's own credential must reach the engine; upstream saw:\n{got}"
        );
    }

    #[tokio::test]
    async fn a_client_cannot_supply_either_engine_credential() {
        for spoofed in [
            lucidos_gateway_base::auth::HEADER_LOCAL_TOKEN,
            lucidos_gateway_base::auth::HEADER_HOOK_SOCKET_TOKEN,
        ] {
            let (_dir, target, captured) = capturing_upstream().await;
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/dev/api/v1/data/config/apis.json")
                .header(spoofed, "client-forged-secret")
                .body(Body::empty())
                .unwrap();
            let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
            assert_eq!(resp.status(), StatusCode::OK);
            let got = captured.lock().await.to_lowercase();
            assert!(
                !got.contains("client-forged-secret"),
                "a client-supplied {spoofed} must be stripped; upstream saw:\n{got}"
            );
        }
    }

    #[tokio::test]
    async fn the_hook_socket_token_is_never_injected_on_the_proxy_path() {
        let (_dir, target, captured) = capturing_upstream().await;
        let req = request("GET", "/dev/", Body::empty());
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            !got.contains(lucidos_gateway_base::auth::HEADER_HOOK_SOCKET_TOKEN),
            "the hook socket token has no business on this path; upstream saw:\n{got}"
        );
    }

    #[tokio::test]
    async fn forwards_the_authenticated_device_id() {
        let (_dir, target, captured) = capturing_upstream().await;
        let mut req = request("GET", "/dev/", Body::empty());
        req.extensions_mut().insert(test_device("device-1"));
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            got.contains("x-lucidos-device-id: device-1"),
            "the authenticated device id must reach the engine; upstream saw:\n{got}"
        );
        assert!(
            got.contains(TEST_DEVICE_LABEL_HEADER),
            "the pairing label must reach the engine, percent-encoded; upstream saw:\n{got}"
        );
    }

    #[tokio::test]
    async fn strips_client_spoofed_device_id() {
        let (_dir, target, captured) = capturing_upstream().await;
        let mut req = axum::http::Request::builder()
            .method("GET")
            .uri("/dev/")
            .header("x-lucidos-device-id", "someone-elses-device")
            .header("x-lucidos-device-label", "someone-elses-label")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(test_device("device-1"));
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            got.contains("x-lucidos-device-id: device-1"),
            "the gateway's own device id must be forwarded; upstream saw:\n{got}"
        );
        assert!(
            !got.contains("someone-elses-device"),
            "a client-spoofed device id must be stripped; upstream saw:\n{got}"
        );
        assert!(
            !got.contains("someone-elses-label") && got.contains(TEST_DEVICE_LABEL_HEADER),
            "a client-spoofed label must be replaced by the gateway's; upstream saw:\n{got}"
        );
    }

    #[tokio::test]
    async fn forwards_no_device_id_without_an_authenticated_one() {
        let (_dir, target, captured) = capturing_upstream().await;
        let req = axum::http::Request::builder()
            .method("GET")
            .uri("/dev/")
            .header("x-lucidos-device-id", "unproven-device")
            .header("x-lucidos-device-label", "unproven-label")
            .body(Body::empty())
            .unwrap();
        let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        assert!(
            !got.contains("x-lucidos-device-id") && !got.contains("x-lucidos-device-label"),
            "no authenticated device means no forwarded id or label; upstream saw:\n{got}"
        );
    }

    fn captured_stamp(got: &str) -> Option<String> {
        got.lines().find_map(|line| {
            line.strip_prefix(&format!(
                "{}: ",
                lucidos_gateway_stamp::HEADER_GATEWAY_STAMP
            ))
            .map(|v| v.trim().to_string())
        })
    }

    #[tokio::test]
    async fn signs_the_authenticated_device_for_the_engine() {
        let (_dir, target, captured) = capturing_upstream().await;
        let key = StampKey::generate().unwrap();
        let mut req = request("GET", "/dev/", Body::empty());
        req.extensions_mut().insert(test_device("device-1"));
        let resp = proxy(
            &target,
            "dev",
            "/dev/",
            DEFAULT_LABEL,
            &test_hop(Some(&key)),
            req,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        let stamp = captured_stamp(&got).expect("the forwarded device carries a stamp");
        let claim = |device_id| lucidos_gateway_stamp::Claim::Device {
            workspace_id: "dev",
            device_id,
        };
        assert!(key.verify_now(&stamp, claim("device-1")), "{stamp}");
        assert!(!key.verify_now(&stamp, claim("device-2")), "{stamp}");
    }

    #[tokio::test]
    async fn strips_a_client_stamp_and_signs_nothing_without_a_key() {
        for device in [None, Some("device-1")] {
            let (_dir, target, captured) = capturing_upstream().await;
            let mut req = axum::http::Request::builder()
                .method("GET")
                .uri("/dev/")
                .header(lucidos_gateway_stamp::HEADER_GATEWAY_STAMP, "v1.1.forged")
                .body(Body::empty())
                .unwrap();
            if let Some(id) = device {
                req.extensions_mut().insert(test_device(id));
            }
            let resp = proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await;
            assert_eq!(resp.status(), StatusCode::OK);
            let got = captured.lock().await.to_lowercase();
            assert_eq!(
                captured_stamp(&got),
                None,
                "{device:?}: upstream saw:\n{got}"
            );
        }
    }

    #[tokio::test]
    async fn strips_a_client_workspace_call_claim() {
        let (_dir, target, captured) = capturing_upstream().await;
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/dev/api/v1/chat/stream")
            .header(lucidos_gateway_stamp::HEADER_CALLER_WORKSPACE, "work2")
            .header(lucidos_gateway_stamp::HEADER_CALLER_THREAD, "t1")
            .header(lucidos_gateway_stamp::HEADER_CALLER_VERDICT, "allowed")
            .header(lucidos_gateway_stamp::HEADER_DIAGNOSTIC_ORIGIN, "source")
            .header(lucidos_gateway_stamp::HEADER_DIAGNOSTIC_DELIVERY, "once")
            .header(
                lucidos_gateway_stamp::HEADER_DIAGNOSTIC_DIGEST,
                "a".repeat(64),
            )
            .header("x-lucidos-diagnostic-relay-signature", "forged")
            .body(Body::empty())
            .unwrap();
        let key = StampKey::generate().unwrap();
        let resp = proxy(
            &target,
            "dev",
            "/dev/",
            DEFAULT_LABEL,
            &test_hop(Some(&key)),
            req,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = captured.lock().await.to_lowercase();
        for name in [
            lucidos_gateway_stamp::HEADER_DIAGNOSTIC_ORIGIN,
            lucidos_gateway_stamp::HEADER_DIAGNOSTIC_DELIVERY,
            lucidos_gateway_stamp::HEADER_DIAGNOSTIC_DIGEST,
            "x-lucidos-diagnostic-relay-signature",
            lucidos_gateway_stamp::HEADER_CALLER_WORKSPACE,
            lucidos_gateway_stamp::HEADER_CALLER_THREAD,
            lucidos_gateway_stamp::HEADER_CALLER_VERDICT,
        ] {
            assert!(!got.contains(name), "{name}: upstream saw:\n{got}");
        }
        assert_eq!(captured_stamp(&got), None, "upstream saw:\n{got}");
    }

    #[tokio::test]
    async fn no_trailing_slash_redirects() {
        let resp = proxy(
            &test_engine::unreachable(&test_engine::scratch()),
            "dev",
            "/dev/",
            DEFAULT_LABEL,
            &test_hop(None),
            request("GET", "/dev", Body::empty()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(resp.headers().get(header::LOCATION).unwrap(), "/dev/");
    }

    #[tokio::test]
    async fn unreachable_engine_serves_starting_page_with_boot_label() {
        let dir = test_engine::scratch();
        let target = test_engine::unreachable(&dir);
        let resp = proxy(
            &target,
            "dev",
            "/dev/",
            "Running migrations…",
            &test_hop(None),
            request("GET", "/dev/", Body::empty()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(resp.headers().get(header::RETRY_AFTER).unwrap(), "2");
        assert_eq!(resp.headers().get("x-lucidos-boot-splash").unwrap(), "1");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&body);
        assert!(
            html.contains("Running migrations…"),
            "the connect-failure splash must render the passed boot phase label"
        );
    }

    #[tokio::test]
    async fn an_unreachable_engine_gives_a_frame_the_quiet_page_not_the_splash() {
        let dir = test_engine::scratch();
        let req = axum::http::Request::builder()
            .method("GET")
            .uri("/dev/app/clock/")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "iframe")
            .body(Body::empty())
            .unwrap();
        let resp = proxy(
            &test_engine::unreachable(&dir),
            "dev",
            "/dev/",
            "Starting engine…",
            &test_hop(None),
            req,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(resp.headers().get("x-lucidos-boot-splash").is_none());
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&body);
        assert!(!html.contains("boot-splash"), "{html}");
        assert!(!html.contains("Starting engine"), "{html}");
        assert!(
            html.contains(&format!(
                r#"<meta http-equiv="refresh" content="{STARTING_POLL_SECS}">"#
            )),
            "the frame must reload itself without a fetch: {html}"
        );
    }

    #[tokio::test]
    async fn a_response_streams_through_chunk_by_chunk() {
        use futures::StreamExt as _;
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        let held = Arc::new(std::sync::Mutex::new(Some(held)));
        let app = axum::Router::new().route(
            "/api/v1/events",
            axum::routing::get(move || {
                let held = held.lock().unwrap().take().expect("one request");
                async move {
                    let first = futures::stream::once(async {
                        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data: one\n\n"))
                    });
                    let second = futures::stream::once(async move {
                        let _ = held.await;
                        Ok(axum::body::Bytes::from_static(b"data: two\n\n"))
                    });
                    Body::from_stream(first.chain(second))
                }
            }),
        );
        let dir = test_engine::scratch();
        let engine = test_engine::serve(&dir, app);
        let resp = proxy(
            &engine,
            "dev",
            "/dev/",
            DEFAULT_LABEL,
            &test_hop(None),
            request("GET", "/dev/api/v1/events", Body::empty()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body().into_data_stream();
        let first = body.next().await.expect("a first chunk").expect("readable");
        assert_eq!(&first[..], b"data: one\n\n");
        release.send(()).expect("the engine is still streaming");
        let second = body
            .next()
            .await
            .expect("a second chunk")
            .expect("readable");
        assert_eq!(&second[..], b"data: two\n\n");
    }

    #[tokio::test]
    async fn a_strangers_engine_socket_receives_nothing_and_answers_502() {
        let dir = test_engine::scratch();
        let (target, recorded) = test_engine::record_one(&dir);
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/dev/api/v1/chat")
            .header(header::COOKIE, "lucidos_device=paired-secret")
            .body(Body::from("private message"))
            .unwrap();
        let resp = proxy(
            &target.held_by_a_stranger(),
            "dev",
            "/dev/",
            DEFAULT_LABEL,
            &test_hop(None),
            req,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert!(resp.headers().get("x-lucidos-boot-splash").is_none());
        assert!(
            recorded.await.expect("recorder").is_empty(),
            "a stranger's socket must read zero bytes"
        );
    }
}

#[cfg(test)]
mod upgrade_tests {
    use super::proxy_tests::{test_device, TEST_DEVICE_LABEL_HEADER};
    use super::*;
    use lucidos_gateway_base::boot_phase::DEFAULT_LABEL;
    use lucidos_gateway_base::engine_hop::test_engine;
    use std::sync::Arc;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn upgrade_request_bytes(path: &str, extra: &str) -> String {
        format!(
            "GET {path} HTTP/1.1\r\n\
             Host: gateway.example\r\n\
             Connection: keep-alive, Upgrade\r\n\
             Upgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             {extra}\r\n"
        )
    }

    async fn read_head(sock: &mut (impl AsyncRead + Unpin)) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while sock.read_exact(&mut byte).await.is_ok() {
            head.push(byte[0]);
            if head.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&head).into_owned()
    }

    async fn upgrading_upstream() -> (
        tempfile::TempDir,
        EngineAddress,
        Arc<tokio::sync::Mutex<String>>,
    ) {
        let dir = test_engine::scratch();
        let (listener, addr) = test_engine::bind(&dir);
        let captured = Arc::new(tokio::sync::Mutex::new(String::new()));
        let c = captured.clone();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            *c.lock().await = read_head(&mut sock).await.to_lowercase();
            let _ = sock
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\n\
                      Upgrade: websocket\r\n\
                      Connection: Upgrade\r\n\
                      Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n",
                )
                .await;
            let mut buf = vec![0u8; 1024];
            while let Ok(n) = sock.read(&mut buf).await {
                if n == 0 || sock.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        });
        (dir, addr, captured)
    }

    async fn gateway_serving(target: EngineAddress, device: Option<&'static str>) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().fallback(move |mut req: axum::extract::Request| {
            let target = target.clone();
            async move {
                if let Some(id) = device {
                    req.extensions_mut().insert(test_device(id));
                }
                proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &test_hop(None), req).await
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        port
    }

    async fn upgrade_through(port: u16, extra: &str) -> (String, tokio::net::TcpStream) {
        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        client
            .write_all(upgrade_request_bytes("/dev/api/v1/ws-echo", extra).as_bytes())
            .await
            .unwrap();
        let head = read_head(&mut client).await;
        (head, client)
    }

    #[tokio::test]
    async fn an_upgrade_crosses_the_gateway_and_bytes_flow_both_ways() {
        let (_dir, upstream, captured) = upgrading_upstream().await;
        let gw = gateway_serving(upstream, None).await;
        let (head, mut client) = upgrade_through(gw, "").await;

        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        assert!(
            head.to_lowercase().contains("sec-websocket-accept:"),
            "the engine's handshake answer must reach the client: {head}"
        );

        client.write_all(b"\x82\x03abc").await.unwrap();
        let mut back = [0u8; 5];
        client.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"\x82\x03abc");

        let got = captured.lock().await.clone();
        assert!(got.contains("get /api/v1/ws-echo http/1.1"), "{got}");
        assert!(got.contains("upgrade: websocket"), "{got}");
        assert!(got.contains("sec-websocket-key:"), "{got}");
        assert!(got.contains("x-forwarded-prefix: /dev/"), "{got}");
    }

    async fn watched_gateway(
        target: EngineAddress,
        connections: Arc<LiveConnections>,
        paired: Arc<std::sync::atomic::AtomicBool>,
    ) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().fallback(move |mut req: axum::extract::Request| {
            let target = target.clone();
            let connections = connections.clone();
            let paired = paired.clone();
            async move {
                req.extensions_mut().insert(test_device("device-1"));
                let still_paired = move |_: &str| paired.load(std::sync::atomic::Ordering::SeqCst);
                let hop = Hop {
                    local_token: TEST_LOCAL_TOKEN,
                    stamp_key: None,
                    connections: &connections,
                    still_paired: &still_paired,
                    approval_keys: None,
                };
                proxy(&target, "dev", "/dev/", DEFAULT_LABEL, &hop, req).await
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        port
    }

    async fn closes_soon(client: &mut tokio::net::TcpStream) -> bool {
        let mut buf = [0u8; 16];
        matches!(
            tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut buf)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    #[tokio::test]
    async fn revoking_the_device_closes_its_open_splice() {
        let (_dir, upstream, _captured) = upgrading_upstream().await;
        let connections = Arc::new(LiveConnections::default());
        let paired = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let gw = watched_gateway(upstream, connections.clone(), paired).await;
        let (head, mut client) = upgrade_through(gw, "").await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        client.write_all(b"\x82\x03abc").await.unwrap();
        let mut back = [0u8; 5];
        client.read_exact(&mut back).await.unwrap();
        assert_eq!(connections.count("device-1"), 1);

        assert_eq!(connections.abort_device("device-1"), 1);
        assert!(
            closes_soon(&mut client).await,
            "the revoked device's socket closes"
        );
    }

    #[tokio::test]
    async fn a_revoke_inside_the_auth_to_registration_window_still_closes_the_splice() {
        let (_dir, upstream, _captured) = upgrading_upstream().await;
        let connections = Arc::new(LiveConnections::default());
        let revoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gw = watched_gateway(upstream, connections.clone(), revoked).await;
        let (head, mut client) = upgrade_through(gw, "").await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        assert!(
            closes_soon(&mut client).await,
            "a splice for a device revoked after its auth check never stays open"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            connections.count("device-1"),
            0,
            "the ended splice leaves the map"
        );
    }

    #[tokio::test]
    async fn the_handover_headers_survive_the_upgrade_path() {
        let (_dir, upstream, captured) = upgrading_upstream().await;
        let gw = gateway_serving(upstream, None).await;
        let (head, _client) = upgrade_through(gw, "").await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        let got = captured.lock().await.clone();
        assert!(got.contains("connection:"), "{got}");
        assert!(got.contains("upgrade: websocket"), "{got}");
    }

    #[tokio::test]
    async fn the_upgrade_path_forwards_the_authenticated_device() {
        let (_dir, upstream, captured) = upgrading_upstream().await;
        let gw = gateway_serving(upstream, Some("device-1")).await;
        let (head, _client) = upgrade_through(gw, "").await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        let got = captured.lock().await.clone();
        assert!(got.contains("x-lucidos-device-id: device-1"), "{got}");
        assert!(got.contains(TEST_DEVICE_LABEL_HEADER), "{got}");
    }

    #[tokio::test]
    async fn the_upgrade_path_strips_a_spoofed_device_id_and_prefix() {
        let (_dir, upstream, captured) = upgrading_upstream().await;
        let gw = gateway_serving(upstream, Some("device-1")).await;
        let (head, _client) = upgrade_through(
            gw,
            "x-lucidos-device-id: someone-elses-device\r\n\
             x-lucidos-device-label: someone-elses-label\r\n\
             x-forwarded-prefix: /evil/\r\n\
             x-forwarded-host: evil.example\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        let got = captured.lock().await.clone();
        assert!(got.contains("x-lucidos-device-id: device-1"), "{got}");
        assert!(!got.contains("someone-elses-device"), "{got}");
        assert!(!got.contains("someone-elses-label"), "{got}");
        assert!(got.contains(TEST_DEVICE_LABEL_HEADER), "{got}");
        assert!(got.contains("x-forwarded-prefix: /dev/"), "{got}");
        assert!(!got.contains("/evil/"), "{got}");
        assert!(!got.contains("evil.example"), "{got}");
    }

    #[tokio::test]
    async fn an_upgrade_with_no_authenticated_device_forwards_none() {
        let (_dir, upstream, captured) = upgrading_upstream().await;
        let gw = gateway_serving(upstream, None).await;
        let (head, _client) = upgrade_through(
            gw,
            "x-lucidos-device-id: unproven-device\r\n\
             x-lucidos-device-label: unproven-label\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        let got = captured.lock().await.clone();
        assert!(!got.contains("x-lucidos-device-id"), "{got}");
        assert!(!got.contains("x-lucidos-device-label"), "{got}");
    }

    #[tokio::test]
    async fn a_handshake_from_our_own_page_upgrades_and_leaves_its_origin_here() {
        let (_dir, upstream, captured) = upgrading_upstream().await;
        let gw = gateway_serving(upstream, None).await;
        let (head, _client) = upgrade_through(gw, "Origin: https://gateway.example\r\n").await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        let got = captured.lock().await.clone();
        assert!(
            !got.contains("origin:"),
            "the engine would refuse a handshake carrying one: {got}"
        );
    }

    #[tokio::test]
    async fn a_handshake_from_another_page_is_refused_and_the_engine_never_dialled() {
        let (_dir, upstream, captured) = upgrading_upstream().await;
        let gw = gateway_serving(upstream, None).await;
        for origin in ["http://localhost:5252", "https://gateway.example:10000"] {
            let (head, _client) = upgrade_through(gw, &format!("Origin: {origin}\r\n")).await;
            assert!(head.starts_with("HTTP/1.1 403"), "{origin}: {head}");
        }
        assert!(
            captured.lock().await.is_empty(),
            "a refused handshake must not reach the engine at all"
        );
    }

    #[test]
    fn a_default_port_is_filled_in_before_comparing() {
        assert!(origin_authority_matches_host(
            "https://name.ts.net",
            "name.ts.net"
        ));
        assert!(origin_authority_matches_host(
            "https://name.ts.net:10000",
            "name.ts.net:10000"
        ));
        assert!(origin_authority_matches_host(
            "http://LOCALHOST:5251",
            "localhost:5251"
        ));
        assert!(!origin_authority_matches_host(
            "http://localhost:5252",
            "localhost:5251"
        ));
        assert!(!origin_authority_matches_host("not a url", "localhost"));
    }

    #[test]
    fn a_portless_host_matches_the_default_port_and_no_other() {
        assert!(!origin_authority_matches_host(
            "https://name.ts.net:10000",
            "name.ts.net"
        ));
        assert!(origin_authority_matches_host(
            "https://name.ts.net:443",
            "name.ts.net"
        ));
        assert!(!origin_authority_matches_host(
            "http://name.ts.net",
            "name.ts.net"
        ));
        assert!(!origin_authority_matches_host(
            "http://name.ts.net:443",
            "name.ts.net"
        ));
    }

    #[tokio::test]
    async fn an_upgrade_to_a_strangers_socket_sends_nothing_and_answers_502() {
        let dir = test_engine::scratch();
        let (upstream, recorded) = test_engine::record_one(&dir);
        let gw = gateway_serving(upstream.held_by_a_stranger(), Some("device-1")).await;
        let (head, _client) = upgrade_through(gw, "").await;
        assert!(head.starts_with("HTTP/1.1 502"), "{head}");
        assert!(
            recorded.await.expect("recorder").is_empty(),
            "a stranger's socket must read zero bytes"
        );
    }

    #[tokio::test]
    async fn a_declined_upgrade_forwards_the_engines_own_answer() {
        let dir = test_engine::scratch();
        let (listener, upstream) = test_engine::bind(&dir);
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                read_head(&mut sock).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nno socket")
                    .await;
                let _ = sock.flush().await;
            }
        });
        let gw = gateway_serving(upstream, None).await;
        let (head, _client) = upgrade_through(gw, "").await;
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    }

    #[tokio::test]
    async fn an_unreachable_engine_answers_503_rather_than_a_boot_splash() {
        let dir = test_engine::scratch();
        let gw = gateway_serving(test_engine::unreachable(&dir), None).await;
        let (head, _client) = upgrade_through(gw, "").await;
        assert!(head.starts_with("HTTP/1.1 503"), "{head}");
        assert!(!head.to_lowercase().contains("text/html"), "{head}");
    }

    #[test]
    fn a_connection_list_still_names_the_upgrade() {
        let req = |conn: &str, upgrade: &str| {
            axum::http::Request::builder()
                .uri("/dev/api/v1/ws-echo")
                .header(header::CONNECTION, conn)
                .header(header::UPGRADE, upgrade)
                .body(Body::empty())
                .unwrap()
        };
        assert!(is_websocket_upgrade(&req(
            "keep-alive, Upgrade",
            "websocket"
        )));
        assert!(is_websocket_upgrade(&req("Upgrade", "WebSocket")));
        assert!(!is_websocket_upgrade(&req("keep-alive", "websocket")));
        assert!(!is_websocket_upgrade(&req("Upgrade", "h2c")));
        let plain = axum::http::Request::builder()
            .uri("/dev/")
            .body(Body::empty())
            .unwrap();
        assert!(!is_websocket_upgrade(&plain));
    }

    #[test]
    fn the_two_paths_differ_only_in_the_handover_and_the_origin() {
        for owned in [
            header::HOST.as_str(),
            header::CONTENT_LENGTH.as_str(),
            "x-forwarded-prefix",
            "x-forwarded-host",
            lucidos_gateway_base::auth::HEADER_DEVICE_ID,
            lucidos_gateway_stamp::HEADER_GATEWAY_STAMP,
            lucidos_gateway_stamp::HEADER_DEVICE_SESSION,
            crate::relay_navigation::WAIT_HEADER,
            lucidos_gateway_constants::HEADER_BROWSER_ORIGIN,
            lucidos_gateway_constants::HEADER_BROWSER_ORIGIN_STAMP,
            crate::relay::HEADER_RELAY_BROWSER_ORIGIN,
            crate::relay::HEADER_RELAY_BROWSER_ORIGIN_SIGNATURE,
            "transfer-encoding",
            "te",
        ] {
            let name = HeaderName::from_static(owned);
            assert!(gateway_owns_header(&name, false), "{owned}");
            assert!(gateway_owns_header(&name, true), "{owned}");
        }
        for handover in ["connection", "upgrade"] {
            let name = HeaderName::from_static(handover);
            assert!(gateway_owns_header(&name, false), "{handover}");
            assert!(!gateway_owns_header(&name, true), "{handover}");
        }
        let origin = HeaderName::from_static("origin");
        assert!(!gateway_owns_header(&origin, false));
        assert!(gateway_owns_header(&origin, true));
        for forwarded in [
            "accept-encoding",
            "sec-websocket-key",
            "cookie",
            "sec-fetch-site",
        ] {
            let name = HeaderName::from_static(forwarded);
            assert!(!gateway_owns_header(&name, false), "{forwarded}");
            assert!(!gateway_owns_header(&name, true), "{forwarded}");
        }
    }
    #[test]
    fn request_logs_omit_credentials_in_queries_and_fragments() {
        for target in [
            "/demo/?pair=01234567",
            "/demo/#pair=01234567",
            "/demo/?x=1&pair=secret",
        ] {
            assert_eq!(request_path_for_log(target), "/demo/");
        }
        assert_eq!(
            request_path_for_log("/demo/api/v1/health"),
            "/demo/api/v1/health"
        );
    }

    #[tokio::test]
    async fn proxy_verifies_and_stamps_owner_approval_and_rejects_replay() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        use lucidos_gateway_stamp::owner_approval::{
            OwnerApprovalBinding, OwnerApprovalCardKind, HEADER_APPROVAL_KEY_ID,
            HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE, HEADER_APPROVAL_THREAD_ID,
            HEADER_APPROVAL_TIMESTAMP, HEADER_OWNER_APPROVAL_KEY_ID, HEADER_OWNER_APPROVAL_STAMP,
        };
        use p256::ecdsa::signature::Signer;
        use p256::ecdsa::{Signature, SigningKey};
        use p256::pkcs8::EncodePublicKey;

        let stamp_key = StampKey::generate().unwrap();
        let registry =
            std::sync::Arc::new(crate::approval_keys::ApprovalKeyRegistry::new_ephemeral());
        let sk = SigningKey::from_bytes(&[42u8; 32].into()).unwrap();
        let spki =
            URL_SAFE_NO_PAD.encode(sk.verifying_key().to_public_key_der().unwrap().as_bytes());
        let now = chrono::Utc::now().timestamp();
        registry
            .register_local("dev-proxy", "ak_proxy_1", &spki, now)
            .unwrap();

        let thread_id = "11111111-1111-1111-1111-111111111111";
        let body_bytes = serde_json::json!({
            "request_id": "req-42",
            "allowed": true,
            "persist_scope": "narrow",
            "always_deny": false
        })
        .to_string()
        .into_bytes();
        let binding = OwnerApprovalBinding {
            card_kind: OwnerApprovalCardKind::CommandPermission,
            thread_id,
            card_or_request_id: "req-42",
            decision: "allow",
            persist_scope: "narrow",
            always_deny: false,
        };
        let nonce = "nonce_proxy_0123456789";
        let ts = u64::try_from(now).unwrap();
        let sig: Signature = sk.sign(&binding.canonical_client_payload(nonce, ts));
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());

        let mut headers = HeaderMap::new();
        headers.insert(HEADER_APPROVAL_KEY_ID, "ak_proxy_1".parse().unwrap());
        headers.insert(HEADER_APPROVAL_NONCE, nonce.parse().unwrap());
        headers.insert(HEADER_APPROVAL_TIMESTAMP, ts.to_string().parse().unwrap());
        headers.insert(HEADER_APPROVAL_SIGNATURE, sig_b64.parse().unwrap());
        headers.insert(HEADER_APPROVAL_THREAD_ID, thread_id.parse().unwrap());

        let device = test_device("dev-proxy");

        // First call succeeds and mints a verified OwnerApproval stamp.
        let (_, stamped_headers) = maybe_verify_owner_approval(
            &OwnerApprovalProxyInput {
                method: &axum::http::Method::POST,
                rest: "/api/v1/command-permission/consent",
                headers: &headers,
                device: Some(&device),
                relayed: None,
                slug: "dev",
                stamp_key: Some(&stamp_key),
                approval_keys: Some(&registry),
            },
            Body::from(body_bytes.clone()),
        )
        .await
        .expect("valid signed approval should succeed");
        let stamp_val = stamped_headers
            .iter()
            .find(|(k, _)| *k == HEADER_OWNER_APPROVAL_STAMP)
            .map(|(_, v)| v.as_str())
            .expect("permission stamp header");
        let key_hdr = stamped_headers
            .iter()
            .find(|(k, _)| *k == HEADER_OWNER_APPROVAL_KEY_ID)
            .map(|(_, v)| v.as_str())
            .expect("permission key id header");
        assert_eq!(key_hdr, "ak_proxy_1");
        let expected_digest = binding.digest();
        assert!(stamp_key.verify(
            stamp_val,
            lucidos_gateway_stamp::Claim::OwnerApproval {
                workspace_id: "dev",
                device_id: "dev-proxy",
                approval_key_id: "ak_proxy_1",
                binding_digest: &expected_digest,
            },
            ts,
        ));

        // Replaying the same nonce is refused with 403 approval_signature_invalid.
        let replay = maybe_verify_owner_approval(
            &OwnerApprovalProxyInput {
                method: &axum::http::Method::POST,
                rest: "/api/v1/command-permission/consent",
                headers: &headers,
                device: Some(&device),
                relayed: None,
                slug: "dev",
                stamp_key: Some(&stamp_key),
                approval_keys: Some(&registry),
            },
            Body::from(body_bytes.clone()),
        )
        .await
        .unwrap_err();
        assert_eq!(replay.status(), StatusCode::FORBIDDEN);

        // Relayed permission attestation with matching body digest mints a local stamp once.
        let relayed_claim = crate::relay::RelayedOwnerApproval {
            approval_key_id: "ak_remote_1".into(),
            binding_digest: expected_digest.clone(),
            nonce: "rn_0123456789abcdef".into(),
            claim_issued_at: chrono::Utc::now().timestamp(),
        };
        let (_, relayed_headers) = maybe_verify_owner_approval(
            &OwnerApprovalProxyInput {
                method: &axum::http::Method::POST,
                rest: "/api/v1/command-permission/consent",
                headers: &headers,
                device: Some(&device),
                relayed: Some(&relayed_claim),
                slug: "dev",
                stamp_key: Some(&stamp_key),
                approval_keys: Some(&registry),
            },
            Body::from(body_bytes.clone()),
        )
        .await
        .expect("relayed approval with matching body should succeed");
        assert!(relayed_headers
            .iter()
            .any(|(k, v)| *k == HEADER_OWNER_APPROVAL_KEY_ID && v == "ak_remote_1"));

        // Replaying the same relayed approval nonce on the receiving gateway returns 403.
        let relayed_replay = maybe_verify_owner_approval(
            &OwnerApprovalProxyInput {
                method: &axum::http::Method::POST,
                rest: "/api/v1/command-permission/consent",
                headers: &headers,
                device: Some(&device),
                relayed: Some(&relayed_claim),
                slug: "dev",
                stamp_key: Some(&stamp_key),
                approval_keys: Some(&registry),
            },
            Body::from(body_bytes.clone()),
        )
        .await
        .unwrap_err();
        assert_eq!(relayed_replay.status(), StatusCode::FORBIDDEN);

        // Revoking the device immediately returns 403 on consent routes.
        registry.revoke_device("dev-proxy");
        let after_revoke = maybe_verify_owner_approval(
            &OwnerApprovalProxyInput {
                method: &axum::http::Method::POST,
                rest: "/api/v1/command-permission/consent",
                headers: &headers,
                device: Some(&device),
                relayed: None,
                slug: "dev",
                stamp_key: Some(&stamp_key),
                approval_keys: Some(&registry),
            },
            Body::from(body_bytes),
        )
        .await
        .unwrap_err();
        assert_eq!(after_revoke.status(), StatusCode::FORBIDDEN);

        // On answer-question, a missing/expired key after gateway restart is
        // forwarded unstamped so ordinary questions still succeed at the engine.
        let q_body = serde_json::json!({
            "tool_use_id": "tu_plain",
            "answer": { "kind": "Selected", "option_id": "yes" }
        })
        .to_string()
        .into_bytes();
        let (_, unstamped) = maybe_verify_owner_approval(
            &OwnerApprovalProxyInput {
                method: &axum::http::Method::POST,
                rest: "/api/v1/threads/11111111-1111-1111-1111-111111111111/answer-question",
                headers: &headers,
                device: Some(&device),
                relayed: None,
                slug: "dev",
                stamp_key: Some(&stamp_key),
                approval_keys: Some(&registry),
            },
            Body::from(q_body),
        )
        .await
        .expect("stale key on answer-question should pass through unstamped");
        assert!(unstamped.is_empty());
    }
}
