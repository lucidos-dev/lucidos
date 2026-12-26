//! Resolve the actor (`MessageOrigin`) for an inbound HTTP request.
//!
//! Every mutating endpoint stamps emitted events with an actor. Cross-workspace
//! caller fields travel in the request body (`CallerOrigin`), not headers.
//!
//! Resolution order for `Human` mode (see ADR 0169):
//! 1. Verified `X-Lucidos-Agent-Origin-Token` -> `Api { mode: Agent, source_thread_id }`.
//!    Each spawn gets a thread-bound token `"<thread>@<depth>@<trigger>.<mac>"`
//!    signed under a per-startup secret, authenticating both thread and chain depth.
//! 2. `caller` set -> `Workspace` (display hint only, never authorization).
//! 3. Gateway-stamped `device_id` -> `Device`; unstamped -> `UnattestedCaller`.
//! 4. Verified `X-Lucidos-Local-Token` -> `UnattestedCaller` in `Engine` mode.
//! 5. No credential -> `None` ([`require_user_actor`] refuses unattributed writes).
//!
//! For `Agent` or `Engine` mode: `Workspace` when `caller` is set, else
//! `ThreadLink` when `parent_thread_id` is set, else `None`.
//! Unverified tokens downgrade to `NotSubprocess`. Trigger and depth token
//! rules live in ADR 0137 and ADR 0138.

use crate::core::subprocess_origin::{
    subprocess_origin, SubprocessOrigin, HEADER_AGENT_ORIGIN_TOKEN, HEADER_DEVICE_ID,
};
use crate::engine::thread_events::{ActorMode, MessageOrigin, ThreadDirection};
use sqlx::PgPool;
use uuid::Uuid;

/// Cross-workspace origin info, extracted from request body `caller_*` fields.
/// `Some(_)` means this is a cross-workspace POST; `None` means same-workspace.
/// Mutual exclusion vs `parent_thread_id` is enforced upstream by
/// `validate_mode_and_spawn`, so this doesn't need to defend against both.
#[derive(Debug, Clone)]
pub struct CallerOrigin {
    pub workspace: String,
    pub thread_id: Option<Uuid>,
    pub event_id: Option<Uuid>,
    /// Upstream actor mode (Human/Agent/Engine of the calling workspace).
    pub mode: ActorMode,
}

pub fn build_message_origin(
    headers: &axum::http::HeaderMap,
    mode: ActorMode,
    device_id: Option<&str>,
    parent_thread_id: Option<Uuid>,
    parent_thread_title: Option<String>,
    spawning_event_id: Option<Uuid>,
    caller: Option<CallerOrigin>,
) -> Option<MessageOrigin> {
    if let Some(owning_agent) = super::owning_agent() {
        return Some(owning_agent);
    }
    let user_agent = header_str(headers, "user-agent");
    if let SubprocessOrigin::Subprocess {
        source_thread_id,
        emitting_trigger_id,
        event_hook,
        ..
    } = subprocess_origin(headers)
    {
        return Some(match event_hook {
            Some(slug) => MessageOrigin::EventHook { slug },
            None => MessageOrigin::Api {
                user_agent,
                mode: ActorMode::Agent,
                source_thread_id,
                emitting_trigger_id,
            },
        });
    }
    let local_token = super::local_auth::is_local_process(headers);
    // Another workspace is a claim like a device id: only the gateway's stamp
    // over the caller, its thread and its verdict makes it more.
    if let Some(c) = caller {
        return Some(
            match super::gateway_stamp::workspace_call_verdict(headers, &c.workspace, c.thread_id) {
                Some(verdict) => {
                    let route = super::routed_origin();
                    MessageOrigin::Workspace {
                        workspace: c.workspace,
                        caller_gateway: route.as_ref().map(|r| r.caller_gateway.clone()),
                        routing_gateway: route.as_ref().map(|r| r.routing_gateway.clone()),
                        thread_id: c.thread_id,
                        event_id: c.event_id,
                        user_agent,
                        mode: c.mode,
                        verdict: Some(verdict),
                        remote_start: route.and_then(|r| r.remote_start),
                    }
                }
                None => MessageOrigin::UnattestedCaller {
                    mode: c.mode,
                    user_agent,
                    claimed_device_id: device_id.map(str::to_string),
                    claimed_local_token: local_token,
                    claimed_workspace: Some(c.workspace),
                    claimed_thread_id: c.thread_id,
                },
            },
        );
    }
    match mode {
        ActorMode::Human => {
            match device_id {
                // Only a stamp makes a device id more than typed text.
                Some(id) if super::gateway_stamp::device_is_stamped(headers, id) => {
                    Some(MessageOrigin::Device {
                        device_id: id.to_string(),
                    })
                }
                Some(id) => Some(MessageOrigin::UnattestedCaller {
                    mode,
                    user_agent,
                    claimed_device_id: Some(id.to_string()),
                    claimed_local_token: local_token,
                    claimed_workspace: None,
                    claimed_thread_id: None,
                }),
                None if local_token => Some(super::local_auth::local_process_origin(user_agent)),
                // Nobody. Not the user: a caller presenting no credential has
                // said nothing about itself, and naming it human is the
                // inversion ADR 0169 removes. `require_user_actor` turns this
                // into a refusal for a handler that must know who is acting.
                None => None,
            }
        }
        ActorMode::Agent | ActorMode::Engine => {
            // No caller → must be same-workspace parent-thread spawn.
            parent_thread_id.map(|id| MessageOrigin::ThreadLink {
                thread_id: id,
                title: parent_thread_title,
                spawning_event_id,
                mode,
                direction: ThreadDirection::Parent,
            })
        }
    }
}

/// The actor for a `User`-initiated mutating endpoint with no parent-thread
/// context (apply/discard/revert, settings writes, etc.).
///
/// `device_id_override` lets a handler that receives the device id in the
/// request body (per-device preferences) supply it; otherwise the
/// `x-lucidos-device-id` header does.
pub fn user_actor(
    headers: &axum::http::HeaderMap,
    device_id_override: Option<&str>,
) -> Option<MessageOrigin> {
    let header_did = header_str(headers, HEADER_DEVICE_ID);
    let effective_did = device_id_override.or(header_did.as_deref());
    build_message_origin(
        headers,
        ActorMode::Human,
        effective_did,
        None,
        None,
        None,
        None,
    )
}

/// What a caller is told when it presented no identity at all.
///
/// It names the four credentials rather than the one this route wanted,
/// because the caller does not know which class the engine put it in. Each is
/// something the right caller already holds, so the message is a route back
/// rather than a wall.
pub const UNIDENTIFIED_CALLER: &str =
    "This request carries no identity, so the engine cannot record who is acting. \
     Present one of four credentials: the thread-bound origin token a Lucidos-spawned \
     subprocess is given, the machine-local token file, an \
     x-lucidos-device-id header for a registered device, or a caller_workspace body \
     field for a call from another workspace.";

pub const ORIGIN_TOKEN_STALE: &str = "This engine does not recognise this origin token. \
     The engine may have restarted since it was issued. \
     Work that outlives a restart cannot write. Run it again.";

async fn device_is_evidence(pool: &PgPool, device_id: &str) -> bool {
    match crate::core::DeviceStore::is_registered(pool, device_id).await {
        Ok(exists) => exists,
        Err(e) => {
            crate::log_legacy!(
                "[Actor] device lookup for '{}' failed ({}); treating it as registered so a \
                 database blip cannot refuse real work",
                device_id,
                e
            );
            true
        }
    }
}

/// The device id a request claims: `body`, else the `x-lucidos-device-id`
/// header. [`require_user_actor`] reads it, so a per-device route can name the
/// device it writes for.
///
/// Blank-filter EACH source before falling back, never the winner afterwards.
/// A present-but-blank body field would otherwise shadow a good header.
pub fn claimed_device_id<'a>(
    body: Option<&'a str>,
    headers: &'a axum::http::HeaderMap,
) -> Option<&'a str> {
    body.and_then(blank_filtered)
        .or_else(|| header_device_id(headers))
}

/// [`claimed_device_id`] with the header first. Through the gateway that is
/// the device it authenticated, so a body cannot name another person's device.
/// Every chat send reads it. On a team gateway its device names the speaker
/// (ADR 0649), and a re-paired window's stale body id cannot shadow it.
pub fn authenticated_device_id<'a>(
    body: Option<&'a str>,
    headers: &'a axum::http::HeaderMap,
) -> Option<&'a str> {
    header_device_id(headers).or_else(|| body.and_then(blank_filtered))
}

fn header_device_id(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(HEADER_DEVICE_ID)
        .and_then(|v| v.to_str().ok())
        .and_then(blank_filtered)
}

fn blank_filtered(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

/// [`user_actor`], refusing rather than returning nobody.
///
/// The one gate every mutating handler asks. A second spelling of it is how
/// four routes drifted apart before ADR 0169, so callers take this and never
/// re-derive the check.
///
/// **A device id must be stamped or name a registered device.** Attribution
/// accepts any id and a gate cannot. An unstamped id naming nothing is
/// suppressed rather than refused, so the caller falls through to its other
/// credentials. An unstamped id naming a registered device is an
/// `UnattestedCaller`: identified, and never the owner.
///
/// 401 rather than 403: the caller may retry with a credential, and nothing
/// here says its identity would be insufficient. That is a later question, and
/// ADR 0168 clause 4 owns it.
pub async fn require_user_actor(
    headers: &axum::http::HeaderMap,
    pool: &PgPool,
    device_id_override: Option<&str>,
) -> Result<MessageOrigin, super::error::ApiError> {
    let device_id = match claimed_device_id(device_id_override, headers) {
        Some(id)
            if super::gateway_stamp::device_is_stamped(headers, id)
                || device_is_evidence(pool, id).await =>
        {
            Some(id)
        }
        _ => None,
    };
    build_message_origin(headers, ActorMode::Human, device_id, None, None, None, None).ok_or_else(
        || {
            if headers.contains_key(HEADER_AGENT_ORIGIN_TOKEN) {
                super::error::ApiError::new(
                    axum::http::StatusCode::UNAUTHORIZED,
                    ORIGIN_TOKEN_STALE,
                )
                .with_reason("origin_token_stale")
            } else {
                super::error::ApiError::new(
                    axum::http::StatusCode::UNAUTHORIZED,
                    UNIDENTIFIED_CALLER,
                )
            }
        },
    )
}

/// Why a request was refused at the owner-device gate.
pub enum OwnerGateRefusal {
    AppDocument,
    NotAPerson,
    DeviceUnconfirmed,
}

impl OwnerGateRefusal {
    pub fn render(self, act: &str) -> super::error::ApiError {
        let (reason, message) = match self {
            Self::AppDocument => (
                "owner_gate_app_document",
                format!("This page cannot {act}, even with the owner's device id. \
                         Use the control in the Lucidos UI."),
            ),
            Self::NotAPerson => (
                "owner_gate_not_a_person",
                format!("Only the workspace owner can {act}, using the Lucidos UI. \
                         No agent or script may press that button, on any authority. \
                         If the owner asked you, tell them it is theirs to do and where to find it."),
            ),
            Self::DeviceUnconfirmed => (
                "owner_gate_device_unconfirmed",
                format!("Lucidos could not confirm this device, so it did not {act}. \
                         Try again in a moment."),
            ),
        };
        super::error::ApiError::new(axum::http::StatusCode::FORBIDDEN, message).with_reason(reason)
    }
}

/// [`require_user_actor`], narrowed to the workspace owner at an attested device.
///
/// Gate in front of irreversible, owner-only actions (ADR 0192). Only a
/// gateway-stamped `Device` passes; subprocess tokens, machine-local tokens,
/// unstamped device ids, fail-open probes, and app documents are refused.
///
/// A stamped device with no row yet is registered here and admitted.
/// `device_id_override` supplies a device outside headers, and `act` names the
/// action in refusals. Unidentified callers receive the attribution error.
pub async fn require_owner_device(
    headers: &axum::http::HeaderMap,
    pool: &PgPool,
    event_bus: &crate::engine::event_bus::EventBus,
    device_id_override: Option<&str>,
    act: &str,
) -> Result<MessageOrigin, super::error::ApiError> {
    if !super::browser_origin::browser_request_allowed(headers)
        || !super::secret_reveal::reveal_request_allowed(
            headers,
            super::secret_reveal::RefererRule::WhenPresent,
        )
    {
        crate::log_legacy!(
            "[Actor] Refusing an owner-only action from an app document or device session"
        );
        return Err(OwnerGateRefusal::AppDocument.render(act));
    }
    // Deliberately NOT the `thread_reach` ladder. That gate admits a thread
    // acting outside its own subtree on the owner's standing instruction. Any
    // thread whose newest turn-start event has a `Device` actor carries one.
    // So an agent working inside a turn the user opened would inherit this.
    let actor = require_user_actor(headers, pool, device_id_override).await?;
    if matches!(actor, MessageOrigin::UnattestedCaller { .. }) {
        return Err(super::owner_door::unattested());
    }
    let MessageOrigin::Device { device_id, .. } = &actor else {
        crate::log_legacy!(
            "[Actor] Refusing an owner-only action: the caller is {:?}, not a registered device",
            actor
        );
        return Err(OwnerGateRefusal::NotAPerson.render(act));
    };
    match crate::core::DeviceStore::is_registered(pool, device_id).await {
        Ok(true) => Ok(actor),
        Ok(false) => {
            let registered = crate::core::DeviceStore::register(
                pool,
                event_bus,
                device_id,
                header_str(headers, "user-agent").as_deref(),
                Some(actor.clone()),
            )
            .await;
            if let Err(e) = registered {
                crate::log_legacy!(
                    "[Actor] Refusing an owner-only action: device '{}' could not be registered: {}",
                    device_id,
                    e
                );
                return Err(OwnerGateRefusal::DeviceUnconfirmed.render(act));
            }
            Ok(actor)
        }
        Err(_) => {
            crate::log_legacy!(
                "[Actor] Refusing an owner-only action: device '{}' could not be confirmed",
                device_id
            );
            Err(OwnerGateRefusal::DeviceUnconfirmed.render(act))
        }
    }
}

/// What an unattested caller is told at a route only the owner may use.
pub const NOT_ATTESTED_AS_OWNER: &str =
    "Only the workspace owner may do this. Use the Lucidos app, or use a trigger \
     so the job runs as an agent.";

/// Who a caller's credentials say it is, at a door only the owner may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerAttestation {
    /// A device the gateway stamped, the machine-local token while
    /// `local_auth` says it proves the owner.
    Owner,
    /// A Lucidos-spawned subprocess: an agent, a script, an event hook's
    /// script, or the `lucidos` CLI one of them runs. Also the owning agent of
    /// a machine-made workspace, which is an agent and never the owner.
    Agent,
    /// Every other caller, the *unattested caller*.
    Unattested,
}

/// Read a caller's credentials as [`OwnerAttestation`].
pub fn owner_attestation(headers: &axum::http::HeaderMap) -> OwnerAttestation {
    match user_actor(headers, None) {
        Some(MessageOrigin::Device { .. })
        | Some(MessageOrigin::Api {
            mode: ActorMode::Engine,
            source_thread_id: None,
            emitting_trigger_id: None,
            ..
        }) => OwnerAttestation::Owner,
        Some(MessageOrigin::Api {
            mode: ActorMode::Agent,
            ..
        })
        | Some(MessageOrigin::EventHook { .. })
        | Some(MessageOrigin::OwningAgent { .. }) => OwnerAttestation::Agent,
        _ => OwnerAttestation::Unattested,
    }
}

/// Pass only a caller its credentials attest as the workspace owner.
///
/// For a route only a person may use: a human-only setting, a confirmed send,
/// a secret reveal. An agent gets `agent_refusal`, written for the agent
/// reading it. An unattested caller is refused.
///
/// **A layer, not a boundary.** A process running as the owner can still
/// rewrite Lucidos's own files. Only an OS sandbox closes that.
///
/// 403: the caller identified itself, and the answer is still no.
pub fn require_attested_owner(
    headers: &axum::http::HeaderMap,
    agent_refusal: impl Into<String>,
) -> Result<(), super::error::ApiError> {
    let refusal = match owner_attestation(headers) {
        OwnerAttestation::Owner => return Ok(()),
        OwnerAttestation::Agent => {
            super::error::ApiError::new(axum::http::StatusCode::FORBIDDEN, agent_refusal)
        }
        OwnerAttestation::Unattested => super::owner_door::unattested(),
    };
    crate::log_legacy!(
        "[Actor] Stopped a caller not attested as the owner: {}",
        refusal.message
    );
    Err(refusal)
}

/// [`require_user_actor`], shaped for a handler that returns a bare `Response`.
///
/// The same refusal, rendered rather than propagated. A handler that has not
/// adopted `ApiError` still gates BEFORE it mutates. Leaving the check to its
/// emit would run it after the write had landed.
pub async fn require_user_actor_response(
    headers: &axum::http::HeaderMap,
    pool: &PgPool,
) -> Result<MessageOrigin, axum::response::Response> {
    use axum::response::IntoResponse as _;
    require_user_actor(headers, pool, None)
        .await
        .map_err(|e| e.into_response())
}

// INVARIANT: `DualSupport` and `LUCIDOS_ENFORCE_OWNER_APPROVAL` are a tracked
// temporary rollback toggle (`docs/temporary-measures.md`,
// "`LUCIDOS_ENFORCE_OWNER_APPROVAL` dual-support rollback toggle"). Delete both
// once enforcing mode has held across two production releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerApprovalMode {
    /// Phase 2 dual-support mode: verify any presented owner-approval claim
    /// and log telemetry when a cookie-only request arrives without one.
    DualSupport,
    /// Enforcing mode: refuse any permission-card answer lacking a valid
    /// gateway-stamped owner-approval claim.
    Enforcing,
}

fn parse_owner_approval_mode(value: Option<&str>) -> OwnerApprovalMode {
    let disabled = value.map(str::trim).is_some_and(|v| {
        v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
    });
    if disabled {
        OwnerApprovalMode::DualSupport
    } else {
        OwnerApprovalMode::Enforcing
    }
}

pub fn owner_approval_mode() -> OwnerApprovalMode {
    let val = std::env::var("LUCIDOS_ENFORCE_OWNER_APPROVAL").ok();
    parse_owner_approval_mode(val.as_deref())
}

pub fn approval_thread_id(card_thread: Option<Uuid>, headers: &axum::http::HeaderMap) -> String {
    if let Some(id) = card_thread {
        return id.to_string();
    }
    headers
        .get(lucidos_gateway_stamp::owner_approval::HEADER_APPROVAL_THREAD_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

pub async fn require_owner_approval(
    headers: &axum::http::HeaderMap,
    pool: &PgPool,
    event_bus: &crate::engine::event_bus::EventBus,
    binding: &lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding<'_>,
    act: &str,
) -> Result<MessageOrigin, super::error::ApiError> {
    require_owner_approval_with_mode(
        headers,
        pool,
        event_bus,
        binding,
        act,
        owner_approval_mode(),
    )
    .await
}

pub async fn require_owner_approval_with_mode(
    headers: &axum::http::HeaderMap,
    pool: &PgPool,
    event_bus: &crate::engine::event_bus::EventBus,
    binding: &lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding<'_>,
    act: &str,
    mode: OwnerApprovalMode,
) -> Result<MessageOrigin, super::error::ApiError> {
    use super::gateway_stamp::OwnerApprovalVerification;
    use lucidos_gateway_stamp::owner_approval::{
        REASON_APPROVAL_ATTESTATION_REQUIRED, REASON_APPROVAL_SIGNATURE_INVALID,
    };

    let actor = require_owner_device(headers, pool, event_bus, None, act)
        .await
        .map_err(|mut refusal| {
            refusal.status = axum::http::StatusCode::FORBIDDEN;
            refusal
        })?;
    let MessageOrigin::Device { ref device_id } = actor else {
        return Err(OwnerGateRefusal::NotAPerson.render(act));
    };

    match super::gateway_stamp::verify_owner_approval(headers, device_id, binding) {
        OwnerApprovalVerification::Verified { .. } => Ok(actor),
        OwnerApprovalVerification::Invalid => {
            crate::log_legacy!(
                "[Actor] Refusing permission-card '{}' on thread '{}': invalid or mismatched owner-approval claim for device '{}'",
                binding.card_kind.as_str(),
                binding.thread_id,
                device_id
            );
            Err(super::error::ApiError::new(
                axum::http::StatusCode::FORBIDDEN,
                format!(
                    "The permission signature could not be verified to {act}. \
                     Retry from the Lucidos shell."
                ),
            )
            .with_reason(REASON_APPROVAL_SIGNATURE_INVALID))
        }
        OwnerApprovalVerification::Missing => match mode {
            OwnerApprovalMode::Enforcing => {
                crate::log_legacy!(
                    "[Actor] Refusing permission-card '{}' on thread '{}' for device '{}': missing owner-approval claim",
                    binding.card_kind.as_str(),
                    binding.thread_id,
                    device_id
                );
                Err(super::error::ApiError::new(
                    axum::http::StatusCode::FORBIDDEN,
                    format!(
                        "Permission attestation is required to {act}. \
                         Confirm your session in the Lucidos shell and retry."
                    ),
                )
                .with_reason(REASON_APPROVAL_ATTESTATION_REQUIRED))
            }
            OwnerApprovalMode::DualSupport => {
                crate::log_legacy!(
                    "[Actor] Telemetry: permission-card '{}' on thread '{}' answered by device '{}' without owner-approval claim (dual-support mode)",
                    binding.card_kind.as_str(),
                    binding.thread_id,
                    device_id
                );
                Ok(actor)
            }
        },
    }
}

pub async fn answering_actor(
    pool: &PgPool,
    event_bus: &crate::engine::event_bus::EventBus,
    headers: &axum::http::HeaderMap,
    thread_id: Uuid,
    tool_use_id: &str,
    answer: &crate::engine::thread_events::AnswerKind,
) -> Result<Option<MessageOrigin>, super::error::ApiError> {
    answering_actor_with_mode(
        pool,
        event_bus,
        headers,
        thread_id,
        tool_use_id,
        answer,
        owner_approval_mode(),
    )
    .await
}

pub async fn answering_actor_with_mode(
    pool: &PgPool,
    event_bus: &crate::engine::event_bus::EventBus,
    headers: &axum::http::HeaderMap,
    thread_id: Uuid,
    tool_use_id: &str,
    answer: &crate::engine::thread_events::AnswerKind,
    mode: OwnerApprovalMode,
) -> Result<Option<MessageOrigin>, super::error::ApiError> {
    use lucidos_gateway_stamp::owner_approval::{OwnerApprovalBinding, OwnerApprovalCardKind};

    let strict =
        crate::engine::ports::event_wait::engine_card_strict_approval(pool, thread_id, tool_use_id)
            .await
            .map_err(|e| {
                super::error::ApiError::new(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Could not read the question card: {e}"),
                )
            })?;
    let Some(strict) = strict else {
        return Ok(user_actor(headers, None));
    };
    let mode = if strict {
        OwnerApprovalMode::Enforcing
    } else {
        mode
    };
    let thread_str = thread_id.to_string();
    let decision = answer.canonical_approval_decision();
    let binding = OwnerApprovalBinding {
        card_kind: OwnerApprovalCardKind::AnswerQuestion,
        thread_id: &thread_str,
        card_or_request_id: tool_use_id,
        decision: &decision,
        persist_scope: "",
        always_deny: false,
    };
    require_owner_approval_with_mode(
        headers,
        pool,
        event_bus,
        &binding,
        "answer a permission request",
        mode,
    )
    .await
    .map(Some)
}

fn header_str(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

#[cfg(test)]
mod owner_approval_mode_tests {
    use super::{parse_owner_approval_mode, OwnerApprovalMode};

    #[test]
    fn parses_rollback_values_and_defaults_to_enforcing() {
        for raw in ["0", "false", "FALSE", "off", "OFF", " off "] {
            assert_eq!(
                parse_owner_approval_mode(Some(raw)),
                OwnerApprovalMode::DualSupport,
                "expected DualSupport for {raw:?}"
            );
        }
        for raw in [None, Some(""), Some("1"), Some("true"), Some("on")] {
            assert_eq!(
                parse_owner_approval_mode(raw),
                OwnerApprovalMode::Enforcing,
                "expected Enforcing for {raw:?}"
            );
        }
    }
}
