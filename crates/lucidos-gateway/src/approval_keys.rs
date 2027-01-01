//! Owner-approval ephemeral key registry, attestation verifiers, and HTTP routes
//! (ADR 0883).

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use lucidos_gateway_stamp::owner_approval::{
    canonical_pairing_setup_payload, is_valid_approval_key_id, is_valid_approval_nonce,
    OwnerApprovalBinding, APPROVAL_SIGNATURE_WINDOW_SECS, HEADER_APPROVAL_KEY_ID,
    HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE, HEADER_APPROVAL_TIMESTAMP,
    REASON_APPROVAL_ATTESTATION_REQUIRED, REASON_APPROVAL_SIGNATURE_INVALID,
};

use crate::server::GatewayState;
use lucidos_gateway_base::auth::{self, Authorization};
use lucidos_gateway_tls as tls;

pub const APPROVAL_KEY_TTL_SECS: i64 = 12 * 60 * 60;
const CHALLENGE_TTL_SECS: i64 = 300;
const OOB_TTL_SECS: i64 = 300;
const PAIRING_GRANT_TTL_SECS: i64 = 15 * 60;
const SECONDS_PER_MINUTE: i64 = 60;
const MAX_KEYS_PER_DEVICE: usize = 16;
const WEBAUTHN_ASSERT_DOMAIN: &[u8] = b"lucidos/webauthn-assert/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AttestationKind {
    WebAuthn,
    TauriIpc,
    OutOfBand,
    PairingGrant,
}

#[derive(Debug, Clone)]
struct RegisteredApprovalKey {
    verifying_key: VerifyingKey,
    #[allow(dead_code)]
    attestation_kind: AttestationKind,
    registered_at: i64,
    expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredWebAuthnCredential {
    credential_id_b64: String,
    public_key_sec1_b64: String,
    sign_count: u32,
    rp_id: String,
    enrolled_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval_epoch: Option<u64>,
}

#[derive(Debug, Clone)]
enum WebAuthnChallengeKind {
    Enrollment {
        replace: bool,
        approval_epoch: Option<u64>,
    },
    Assertion {
        approval_key_id: String,
        verifying_key: VerifyingKey,
    },
}

#[derive(Debug, Clone)]
struct PendingWebAuthnChallenge {
    device_id: String,
    challenge: Vec<u8>,
    kind: WebAuthnChallengeKind,
    rp_id: String,
    expected_origin: String,
    expires_at: i64,
}

#[derive(Debug, Clone)]
struct PendingWebAuthnCredential {
    credential: StoredWebAuthnCredential,
    replace: bool,
}

struct VerifiedWebAuthnAssertion<'a> {
    device_id: &'a str,
    credential_id_b64: &'a str,
    rp_id: &'a str,
    public_key_sec1_b64: &'a str,
    sign_count: u32,
    approval_key_id: &'a str,
    ephemeral_vk: VerifyingKey,
}

#[derive(Debug, Clone)]
struct PendingOobConfirmation {
    device_id: String,
    approval_key: Option<(String, VerifyingKey)>,
    pending_webauthn_credential: Option<PendingWebAuthnCredential>,
    expires_at: i64,
    listed: bool,
    confirmed: bool,
    key_expires_at: Option<i64>,
}

/// The right a freshly paired shell holds to enroll its first passkey with no
/// OOB code. Memory only: a restart drops it, so losing it fails closed.
#[derive(Debug, Clone)]
struct PairingGrant {
    approval_key_id: String,
    verifying_key: VerifyingKey,
    expires_at: i64,
}

#[derive(Default)]
struct RegistryInner {
    keys: HashMap<(String, String), RegisteredApprovalKey>,
    spent_nonces: HashMap<(String, String), i64>,
    webauthn_credentials: HashMap<String, Vec<StoredWebAuthnCredential>>,
    credential_generation: u64,
    approval_epochs: BTreeMap<String, u64>,
    challenges: HashMap<String, PendingWebAuthnChallenge>,
    oob_by_code: HashMap<String, PendingOobConfirmation>,
    oob_by_id: HashMap<String, String>,
    pairing_grants: HashMap<String, PairingGrant>,
}

impl RegistryInner {
    fn live_oob_mut(
        &mut self,
        device_id: &str,
        confirmation_id: &str,
        now: i64,
    ) -> Result<(&str, &mut PendingOobConfirmation), RegistryError> {
        let not_found =
            || RegistryError::NotFound("no pending confirmation for this device".into());
        let code = self.oob_by_id.get(confirmation_id).ok_or_else(not_found)?;
        let pending = self
            .oob_by_code
            .get_mut(code)
            .filter(|pending| pending.device_id == device_id && pending.expires_at > now)
            .ok_or_else(not_found)?;
        Ok((code, pending))
    }
}

pub struct ApprovalKeyRegistry {
    inner: Mutex<RegistryInner>,
    persist_lock: Mutex<()>,
    storage_path: Option<PathBuf>,
    pending_oob_changed: watch::Sender<()>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalVerifyError {
    AttestationRequired(String),
    SignatureInvalid(String),
}

impl ApprovalVerifyError {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::AttestationRequired(_) => REASON_APPROVAL_ATTESTATION_REQUIRED,
            Self::SignatureInvalid(_) => REASON_APPROVAL_SIGNATURE_INVALID,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::AttestationRequired(m) | Self::SignatureInvalid(m) => m,
        }
    }
}

impl From<ApprovalVerifyError> for lucidos_gateway_base::error::ApiError {
    fn from(err: ApprovalVerifyError) -> Self {
        Self::forbidden(err.message())
            .with_reason(err.reason())
            .unchanged()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    BadRequest(String),
    Forbidden(String),
    AttestationRequired(String),
    Conflict(String),
    NotFound(String),
}

impl RegistryError {
    fn into_response(self) -> Response {
        let (status, message, reason) = match self {
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, m, None),
            Self::Forbidden(m) => (StatusCode::FORBIDDEN, m, None),
            Self::AttestationRequired(m) => (
                StatusCode::FORBIDDEN,
                m,
                Some(REASON_APPROVAL_ATTESTATION_REQUIRED),
            ),
            Self::Conflict(m) => (StatusCode::CONFLICT, m, None),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, m, None),
        };
        let body = match reason {
            Some(reason) => serde_json::json!({ "error": message, "reason": reason }),
            None => serde_json::json!({ "error": message }),
        };
        (status, Json(body)).into_response()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RegisteredKeySummary {
    pub approval_key_id: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalKeyStatus {
    pub enrolled: bool,
    pub credential_ids: Vec<String>,
    pub active_key_count: usize,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct WebAuthnEnrollOptionsRequest {
    #[serde(default)]
    pub replace: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WebAuthnEnrollOptions {
    pub challenge_id: String,
    pub challenge: String,
    pub rp_id: String,
    pub user_id: String,
    pub user_name: String,
    pub exclude_credentials: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebAuthnEnrollFinishRequest {
    pub challenge_id: String,
    pub credential_id: String,
    pub client_data_json: String,
    pub attestation_object: String,
    #[serde(default)]
    pub approval_key_id: Option<String>,
    #[serde(default)]
    pub approval_public_key_spki: Option<String>,
    #[serde(default)]
    pub defer_listing: bool,
    /// The bound session key's signature over
    /// [`canonical_pairing_setup_payload`]. Spends the device's pairing grant.
    #[serde(default)]
    pub pairing_grant_signature: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WebAuthnEnrollResult {
    pub enrolled: bool,
    pub credential_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_key: Option<RegisteredKeySummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_oob: Option<OobRequestResult>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebAuthnAssertOptionsRequest {
    pub approval_key_id: String,
    pub public_key_spki: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WebAuthnAssertOptions {
    pub challenge_id: String,
    pub challenge: String,
    pub rp_id: String,
    pub allow_credentials: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebAuthnAssertFinishRequest {
    pub challenge_id: String,
    pub credential_id: String,
    pub client_data_json: String,
    pub authenticator_data: String,
    pub signature: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RegisterLocalRequest {
    pub device_id: String,
    pub approval_key_id: String,
    pub public_key_spki: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OobRequestBody {
    pub approval_key_id: String,
    pub public_key_spki: String,
    #[serde(default)]
    pub defer_listing: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OobRequestResult {
    pub confirmation_id: String,
    pub code: String,
    pub expires_in_secs: i64,
    pub listing_deferred: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OobStatusResult {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OobConfirmBody {
    pub code: String,
}

#[derive(Serialize)]
struct PendingOobRow {
    device_id: String,
    device_label: String,
    expires_in_mins: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OobConfirmResult {
    pub confirmed: bool,
    pub device_id: String,
    pub approval_key_id: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OobConfirmer<'a> {
    LocalProcess,
    AttestedDevice {
        device_id: &'a str,
        key_id: &'a str,
        nonce: &'a str,
        timestamp: u64,
        signature_b64: &'a str,
    },
}

pub fn canonical_oob_confirm_payload(
    normalized_code: &str,
    nonce: &str,
    timestamp: u64,
) -> Vec<u8> {
    format!("lucidos-oob-confirm-v1\n{normalized_code}\n{nonce}\n{timestamp}").into_bytes()
}

impl Default for ApprovalKeyRegistry {
    fn default() -> Self {
        Self::new_ephemeral()
    }
}

/// The four owner-approval signature headers of one request.
pub(crate) struct SignedApprovalHeaders<'a> {
    pub key_id: &'a str,
    pub nonce: &'a str,
    pub timestamp: u64,
    pub signature_b64: &'a str,
}

/// The request's approval signature headers. `Ok(None)` when it carries none
/// of them; a partial or malformed set is an invalid signature.
pub(crate) fn read_approval_headers(
    headers: &HeaderMap,
) -> Result<Option<SignedApprovalHeaders<'_>>, ApprovalVerifyError> {
    let read = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    match (
        read(HEADER_APPROVAL_KEY_ID),
        read(HEADER_APPROVAL_NONCE),
        read(HEADER_APPROVAL_TIMESTAMP),
        read(HEADER_APPROVAL_SIGNATURE),
    ) {
        (None, None, None, None) => Ok(None),
        (Some(key_id), Some(nonce), Some(timestamp), Some(signature_b64)) => {
            let timestamp = timestamp.parse::<u64>().map_err(|_| {
                ApprovalVerifyError::SignatureInvalid(
                    "Invalid owner-approval timestamp header".into(),
                )
            })?;
            Ok(Some(SignedApprovalHeaders {
                key_id,
                nonce,
                timestamp,
                signature_b64,
            }))
        }
        _ => Err(ApprovalVerifyError::SignatureInvalid(
            "Incomplete owner-approval signature headers".into(),
        )),
    }
}

pub struct VerifyApprovalInput<'a> {
    pub device_id: &'a str,
    pub key_id: &'a str,
    pub nonce: &'a str,
    pub timestamp: u64,
    pub signature_b64: &'a str,
    pub binding: &'a OwnerApprovalBinding<'a>,
    pub now: i64,
}

impl ApprovalKeyRegistry {
    pub fn new_ephemeral() -> Self {
        Self {
            inner: Mutex::new(RegistryInner::default()),
            persist_lock: Mutex::new(()),
            storage_path: None,
            pending_oob_changed: watch::Sender::new(()),
        }
    }

    pub fn with_storage(path: PathBuf, approval_epochs: BTreeMap<String, u64>) -> Self {
        let mut inner = RegistryInner {
            approval_epochs,
            ..RegistryInner::default()
        };
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(mut creds) =
                serde_json::from_str::<HashMap<String, Vec<StoredWebAuthnCredential>>>(&raw)
            {
                creds.retain(|id, keys| {
                    let epoch = inner.approval_epochs.get(id).copied();
                    keys.retain(|key| key.approval_epoch == epoch);
                    !keys.is_empty()
                });
                inner.webauthn_credentials = creds;
            }
        }
        Self {
            inner: Mutex::new(inner),
            persist_lock: Mutex::new(()),
            storage_path: Some(path),
            pending_oob_changed: watch::Sender::new(()),
        }
    }

    fn persist_current_credentials(&self) {
        let _persist_guard = self.persist_lock.lock().unwrap();
        let snapshot = self.inner.lock().unwrap().webauthn_credentials.clone();
        if let Err(e) = self.write_credentials(&snapshot) {
            lucidos_gateway_base::log_legacy!("[Gateway] {e}");
        }
    }

    fn write_credentials(
        &self,
        snapshot: &HashMap<String, Vec<StoredWebAuthnCredential>>,
    ) -> Result<(), String> {
        if let Some(path) = &self.storage_path {
            let json = serde_json::to_vec_pretty(snapshot).map_err(|e| e.to_string())?;
            lucidos_gateway_base::atomic_file::write_owner_only(path, &json)
                .map_err(|e| format!("could not persist WebAuthn credentials: {e}"))?;
        }
        Ok(())
    }

    pub(crate) fn renew_pairing(
        &self,
        device_id: &str,
        commit: impl FnOnce() -> Result<u64, String>,
    ) -> Result<(), String> {
        let removed = {
            let mut guard = self.inner.lock().unwrap();
            // INVARIANT: The logged epoch invalidates stale passkeys on replay, even if cleanup fails.
            let epoch = commit()?;
            guard.approval_epochs.insert(device_id.to_string(), epoch);
            self.clear_device(&mut guard, device_id)
        };
        if removed {
            self.persist_current_credentials();
        }
        Ok(())
    }

    pub(crate) fn has_passkey(&self, device_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .webauthn_credentials
            .get(device_id)
            .is_some_and(|keys| !keys.is_empty())
    }

    pub(crate) fn passkey_snapshot(&self) -> (u64, std::collections::HashSet<String>) {
        let guard = self.inner.lock().unwrap();
        (
            guard.credential_generation,
            guard
                .webauthn_credentials
                .iter()
                .filter(|(_, credentials)| !credentials.is_empty())
                .map(|(id, _)| id.clone())
                .collect(),
        )
    }

    pub fn status(&self, device_id: &str, rp_id: Option<&str>, now: i64) -> ApprovalKeyStatus {
        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        let creds: Vec<StoredWebAuthnCredential> = guard
            .webauthn_credentials
            .get(device_id)
            .map(|list| {
                list.iter()
                    .filter(|c| rp_id.is_none_or(|rp| c.rp_id.eq_ignore_ascii_case(rp)))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let active_key_count = guard
            .keys
            .keys()
            .filter(|(dev, _)| dev == device_id)
            .count();
        ApprovalKeyStatus {
            enrolled: !creds.is_empty(),
            credential_ids: creds.into_iter().map(|c| c.credential_id_b64).collect(),
            active_key_count,
        }
    }

    pub fn register_local(
        &self,
        device_id: &str,
        approval_key_id: &str,
        public_key_spki_b64: &str,
        now: i64,
    ) -> Result<RegisteredKeySummary, RegistryError> {
        let verifying_key = parse_approval_key_input(approval_key_id, public_key_spki_b64)?;
        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        let summary = insert_key(
            &mut guard,
            device_id,
            approval_key_id,
            verifying_key,
            AttestationKind::TauriIpc,
            now,
        );
        Ok(summary)
    }

    pub fn begin_webauthn_enrollment(
        &self,
        device_id: &str,
        user_name: &str,
        rp_id: &str,
        expected_origin: &str,
        replace: bool,
        now: i64,
    ) -> Result<WebAuthnEnrollOptions, RegistryError> {
        let challenge = random_bytes::<32>()
            .map_err(|e| RegistryError::BadRequest(format!("entropy unavailable: {e}")))?;
        let challenge_id = random_id("we_")
            .map_err(|e| RegistryError::BadRequest(format!("entropy unavailable: {e}")))?;
        // Distinct random user handle per enrollment prevents discoverable-key
        // authenticators from overwriting an existing passkey before OOB confirms.
        let user_id = random_bytes::<16>()
            .map_err(|e| RegistryError::BadRequest(format!("entropy unavailable: {e}")))?;

        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        let exclude_credentials = if replace {
            Vec::new()
        } else {
            guard
                .webauthn_credentials
                .get(device_id)
                .map(|list| {
                    list.iter()
                        .filter(|c| c.rp_id.eq_ignore_ascii_case(rp_id))
                        .map(|c| c.credential_id_b64.clone())
                        .collect()
                })
                .unwrap_or_default()
        };
        let approval_epoch = guard.approval_epochs.get(device_id).copied();
        guard.challenges.insert(
            challenge_id.clone(),
            PendingWebAuthnChallenge {
                device_id: device_id.to_string(),
                challenge: challenge.to_vec(),
                kind: WebAuthnChallengeKind::Enrollment {
                    replace,
                    approval_epoch,
                },
                rp_id: rp_id.to_string(),
                expected_origin: expected_origin.to_string(),
                expires_at: now + CHALLENGE_TTL_SECS,
            },
        );

        Ok(WebAuthnEnrollOptions {
            challenge_id,
            challenge: URL_SAFE_NO_PAD.encode(challenge),
            rp_id: rp_id.to_string(),
            user_id: URL_SAFE_NO_PAD.encode(user_id),
            user_name: user_name.to_string(),
            exclude_credentials,
        })
    }

    pub fn finish_webauthn_enrollment(
        &self,
        device_id: &str,
        req: &WebAuthnEnrollFinishRequest,
        now: i64,
    ) -> Result<WebAuthnEnrollResult, RegistryError> {
        let pending = {
            let mut guard = self.inner.lock().unwrap();
            prune_expired(&mut guard, now);
            guard.challenges.remove(&req.challenge_id)
        }
        .ok_or_else(|| {
            RegistryError::Forbidden("WebAuthn enrollment challenge missing or expired".into())
        })?;

        let (replace, approval_epoch) = match pending.kind {
            WebAuthnChallengeKind::Enrollment {
                replace,
                approval_epoch,
            } if pending.device_id == device_id => (replace, approval_epoch),
            _ => {
                return Err(RegistryError::Forbidden(
                    "WebAuthn enrollment challenge does not match this device".into(),
                ));
            }
        };

        let client_data_bytes = decode_b64(&req.client_data_json)
            .ok_or_else(|| RegistryError::Forbidden("invalid clientDataJSON encoding".into()))?;
        verify_client_data(
            &client_data_bytes,
            "webauthn.create",
            &pending.challenge,
            &pending.expected_origin,
        )?;

        let attestation_bytes = decode_b64(&req.attestation_object)
            .ok_or_else(|| RegistryError::Forbidden("invalid attestationObject encoding".into()))?;
        let auth_data = extract_auth_data_from_attestation(&attestation_bytes)?;
        let parsed = parse_enrollment_auth_data(&auth_data, &pending.rp_id)?;

        let req_cred_id = decode_b64(&req.credential_id)
            .ok_or_else(|| RegistryError::Forbidden("invalid credential_id encoding".into()))?;
        if !ct_eq_bytes(&req_cred_id, &parsed.credential_id) {
            return Err(RegistryError::Forbidden(
                "credential_id does not match attestation authData".into(),
            ));
        }

        let initial_key = match (&req.approval_key_id, &req.approval_public_key_spki) {
            (Some(key_id), Some(spki)) => {
                Some((key_id.clone(), parse_approval_key_input(key_id, spki)?))
            }
            (None, None) => None,
            _ => {
                return Err(RegistryError::BadRequest(
                    "approval_key_id and approval_public_key_spki must be sent together".into(),
                ))
            }
        };

        let credential_id_b64 = URL_SAFE_NO_PAD.encode(&parsed.credential_id);
        let pending_credential = PendingWebAuthnCredential {
            credential: StoredWebAuthnCredential {
                credential_id_b64: credential_id_b64.clone(),
                public_key_sec1_b64: URL_SAFE_NO_PAD.encode(&parsed.public_key_sec1),
                sign_count: parsed.sign_count,
                rp_id: pending.rp_id,
                enrolled_at: now,
                approval_epoch,
            },
            replace,
        };

        if let (Some(signature_b64), Some((key_id, key))) =
            (&req.pairing_grant_signature, &initial_key)
        {
            let proof = PairingGrantProof {
                approval_key_id: key_id,
                verifying_key: key,
                challenge_b64: &URL_SAFE_NO_PAD.encode(&pending.challenge),
                signature_b64,
            };
            if let Some(summary) =
                self.enroll_with_pairing_grant(device_id, &proof, &pending_credential, now)
            {
                return Ok(WebAuthnEnrollResult {
                    enrolled: true,
                    credential_id: credential_id_b64,
                    approval_key: Some(summary),
                    pending_oob: None,
                });
            }
        }

        // Never commit a WebAuthn credential or session key on cookie alone.
        let pending_oob = self.stage_oob(
            device_id,
            initial_key,
            Some(pending_credential),
            req.defer_listing,
            now,
        )?;
        Ok(WebAuthnEnrollResult {
            enrolled: false,
            credential_id: credential_id_b64,
            approval_key: None,
            pending_oob: Some(pending_oob),
        })
    }

    /// Let `device_id` enroll its first passkey with no OOB code, once, within
    /// [`PAIRING_GRANT_TTL_SECS`], from the shell holding this session key.
    pub fn grant_pairing_setup(
        &self,
        device_id: &str,
        approval_key_id: &str,
        public_key_spki_b64: &str,
        now: i64,
    ) -> Result<(), RegistryError> {
        let verifying_key = parse_approval_key_input(approval_key_id, public_key_spki_b64)?;
        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        guard.pairing_grants.insert(
            device_id.to_string(),
            PairingGrant {
                approval_key_id: approval_key_id.to_string(),
                verifying_key,
                expires_at: now + PAIRING_GRANT_TTL_SECS,
            },
        );
        Ok(())
    }

    /// Commit a verified enrollment on the device's pairing grant. `None`
    /// leaves the grant unspent and sends the caller to OOB staging.
    fn enroll_with_pairing_grant(
        &self,
        device_id: &str,
        proof: &PairingGrantProof<'_>,
        credential: &PendingWebAuthnCredential,
        now: i64,
    ) -> Option<RegisteredKeySummary> {
        let signature = decode_b64(proof.signature_b64).and_then(|b| parse_ecdsa_signature(&b))?;
        let payload = canonical_pairing_setup_payload(
            proof.challenge_b64,
            &credential.credential.credential_id_b64,
        );
        let summary = {
            let mut guard = self.inner.lock().unwrap();
            prune_expired(&mut guard, now);
            let grant = guard.pairing_grants.get(device_id)?;
            let bound = grant.approval_key_id == proof.approval_key_id
                && grant.verifying_key == *proof.verifying_key;
            if !bound
                || credential.credential.approval_epoch
                    != guard.approval_epochs.get(device_id).copied()
                || grant.verifying_key.verify(&payload, &signature).is_err()
            {
                return None;
            }
            commit_webauthn_credential(&mut guard, device_id, credential.clone());
            insert_key(
                &mut guard,
                device_id,
                proof.approval_key_id,
                *proof.verifying_key,
                AttestationKind::PairingGrant,
                now,
            )
        };
        self.persist_current_credentials();
        Some(summary)
    }

    pub fn begin_webauthn_assertion(
        &self,
        device_id: &str,
        req: &WebAuthnAssertOptionsRequest,
        rp_id: &str,
        expected_origin: &str,
        now: i64,
    ) -> Result<WebAuthnAssertOptions, RegistryError> {
        let verifying_key = parse_approval_key_input(&req.approval_key_id, &req.public_key_spki)?;
        let spki_bytes = decode_b64(&req.public_key_spki).unwrap_or_default();
        let nonce = random_bytes::<32>()
            .map_err(|e| RegistryError::BadRequest(format!("entropy unavailable: {e}")))?;
        let challenge_id = random_id("wa_")
            .map_err(|e| RegistryError::BadRequest(format!("entropy unavailable: {e}")))?;

        let mut hasher = Sha256::new();
        hasher.update(WEBAUTHN_ASSERT_DOMAIN);
        hasher.update(nonce);
        hasher.update(req.approval_key_id.as_bytes());
        hasher.update(&spki_bytes);
        let challenge = hasher.finalize().to_vec();

        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        let allow_credentials: Vec<String> = guard
            .webauthn_credentials
            .get(device_id)
            .map(|list| {
                list.iter()
                    .filter(|c| c.rp_id.eq_ignore_ascii_case(rp_id))
                    .map(|c| c.credential_id_b64.clone())
                    .collect()
            })
            .unwrap_or_default();
        if allow_credentials.is_empty() {
            return Err(RegistryError::Conflict(
                "no WebAuthn credential enrolled for this device on this origin".into(),
            ));
        }
        guard.challenges.insert(
            challenge_id.clone(),
            PendingWebAuthnChallenge {
                device_id: device_id.to_string(),
                challenge: challenge.clone(),
                kind: WebAuthnChallengeKind::Assertion {
                    approval_key_id: req.approval_key_id.clone(),
                    verifying_key,
                },
                rp_id: rp_id.to_string(),
                expected_origin: expected_origin.to_string(),
                expires_at: now + CHALLENGE_TTL_SECS,
            },
        );

        Ok(WebAuthnAssertOptions {
            challenge_id,
            challenge: URL_SAFE_NO_PAD.encode(&challenge),
            rp_id: rp_id.to_string(),
            allow_credentials,
        })
    }

    pub fn finish_webauthn_assertion(
        &self,
        device_id: &str,
        req: &WebAuthnAssertFinishRequest,
        now: i64,
    ) -> Result<RegisteredKeySummary, RegistryError> {
        let pending = {
            let mut guard = self.inner.lock().unwrap();
            prune_expired(&mut guard, now);
            guard.challenges.remove(&req.challenge_id)
        }
        .ok_or_else(|| {
            RegistryError::Forbidden("WebAuthn assertion challenge missing or expired".into())
        })?;

        let (approval_key_id, ephemeral_vk) = match pending.kind {
            WebAuthnChallengeKind::Assertion {
                approval_key_id,
                verifying_key,
            } if pending.device_id == device_id => (approval_key_id, verifying_key),
            _ => {
                return Err(RegistryError::Forbidden(
                    "WebAuthn assertion challenge does not match this device".into(),
                ))
            }
        };

        let client_data_bytes = decode_b64(&req.client_data_json)
            .ok_or_else(|| RegistryError::Forbidden("invalid clientDataJSON encoding".into()))?;
        verify_client_data(
            &client_data_bytes,
            "webauthn.get",
            &pending.challenge,
            &pending.expected_origin,
        )?;

        let auth_data = decode_b64(&req.authenticator_data)
            .ok_or_else(|| RegistryError::Forbidden("invalid authenticatorData encoding".into()))?;
        let sign_count = verify_assertion_auth_data(&auth_data, &pending.rp_id)?;

        let sig_bytes = decode_b64(&req.signature)
            .ok_or_else(|| RegistryError::Forbidden("invalid signature encoding".into()))?;
        let signature = parse_ecdsa_signature(&sig_bytes)
            .ok_or_else(|| RegistryError::Forbidden("malformed WebAuthn signature".into()))?;

        let req_cred_id = decode_b64(&req.credential_id)
            .ok_or_else(|| RegistryError::Forbidden("invalid credential_id encoding".into()))?;
        let req_cred_b64 = URL_SAFE_NO_PAD.encode(&req_cred_id);

        let (cred_vk, verified_public_key_sec1_b64, prev_count) = {
            let guard = self.inner.lock().unwrap();
            let cred = guard
                .webauthn_credentials
                .get(device_id)
                .and_then(|list| {
                    list.iter().find(|c| {
                        c.credential_id_b64 == req_cred_b64
                            && c.rp_id.eq_ignore_ascii_case(&pending.rp_id)
                    })
                })
                .ok_or_else(|| {
                    RegistryError::Forbidden("unknown WebAuthn credential for this device".into())
                })?;
            let sec1 = decode_b64(&cred.public_key_sec1_b64)
                .ok_or_else(|| RegistryError::Forbidden("stored credential key invalid".into()))?;
            let vk = VerifyingKey::from_sec1_bytes(&sec1)
                .map_err(|_| RegistryError::Forbidden("stored credential key invalid".into()))?;
            (vk, cred.public_key_sec1_b64.clone(), cred.sign_count)
        };

        if prev_count > 0 && sign_count > 0 && sign_count <= prev_count {
            return Err(RegistryError::Forbidden(
                "WebAuthn authenticator sign count did not advance".into(),
            ));
        }

        let client_data_hash = Sha256::digest(&client_data_bytes);
        let mut signed_payload = Vec::with_capacity(auth_data.len() + 32);
        signed_payload.extend_from_slice(&auth_data);
        signed_payload.extend_from_slice(&client_data_hash);

        cred_vk
            .verify(&signed_payload, &signature)
            .map_err(|_| RegistryError::Forbidden("WebAuthn assertion signature invalid".into()))?;

        self.commit_verified_webauthn_assertion(
            VerifiedWebAuthnAssertion {
                device_id,
                credential_id_b64: &req_cred_b64,
                rp_id: &pending.rp_id,
                public_key_sec1_b64: &verified_public_key_sec1_b64,
                sign_count,
                approval_key_id: &approval_key_id,
                ephemeral_vk,
            },
            now,
        )
    }

    fn commit_verified_webauthn_assertion(
        &self,
        assertion: VerifiedWebAuthnAssertion<'_>,
        now: i64,
    ) -> Result<RegisteredKeySummary, RegistryError> {
        let summary = {
            let mut guard = self.inner.lock().unwrap();
            let cred = guard
                .webauthn_credentials
                .get_mut(assertion.device_id)
                .and_then(|list| {
                    list.iter_mut().find(|c| {
                        c.credential_id_b64 == assertion.credential_id_b64
                            && c.rp_id.eq_ignore_ascii_case(assertion.rp_id)
                            && c.public_key_sec1_b64 == assertion.public_key_sec1_b64
                    })
                })
                .ok_or_else(|| {
                    RegistryError::Forbidden("unknown WebAuthn credential for this device".into())
                })?;
            if cred.sign_count > 0
                && assertion.sign_count > 0
                && assertion.sign_count <= cred.sign_count
            {
                return Err(RegistryError::Forbidden(
                    "WebAuthn authenticator sign count did not advance".into(),
                ));
            }
            if assertion.sign_count > cred.sign_count {
                cred.sign_count = assertion.sign_count;
            }
            insert_key(
                &mut guard,
                assertion.device_id,
                assertion.approval_key_id,
                assertion.ephemeral_vk,
                AttestationKind::WebAuthn,
                now,
            )
        };
        self.persist_current_credentials();

        Ok(summary)
    }

    pub fn request_oob_confirmation(
        &self,
        device_id: &str,
        req: &OobRequestBody,
        now: i64,
    ) -> Result<OobRequestResult, RegistryError> {
        let verifying_key = parse_approval_key_input(&req.approval_key_id, &req.public_key_spki)?;
        self.stage_oob(
            device_id,
            Some((req.approval_key_id.clone(), verifying_key)),
            None,
            req.defer_listing,
            now,
        )
    }

    fn stage_oob(
        &self,
        device_id: &str,
        approval_key: Option<(String, VerifyingKey)>,
        pending_webauthn_credential: Option<PendingWebAuthnCredential>,
        defer_listing: bool,
        now: i64,
    ) -> Result<OobRequestResult, RegistryError> {
        let confirmation_id = random_id("oob_")
            .map_err(|e| RegistryError::BadRequest(format!("entropy unavailable: {e}")))?;
        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        if pending_webauthn_credential.as_ref().is_some_and(|pending| {
            pending.credential.approval_epoch != guard.approval_epochs.get(device_id).copied()
        }) {
            return Err(RegistryError::Forbidden(
                "The pairing changed during passkey enrollment".into(),
            ));
        }
        let code = loop {
            let code = random_8_digits()
                .map_err(|e| RegistryError::BadRequest(format!("entropy unavailable: {e}")))?;
            if !guard.oob_by_code.contains_key(&code) {
                break code;
            }
        };
        let display_code = format!("{}-{}", &code[..4], &code[4..]);
        guard
            .oob_by_id
            .insert(confirmation_id.clone(), code.clone());
        guard.oob_by_code.insert(
            code,
            PendingOobConfirmation {
                device_id: device_id.to_string(),
                approval_key,
                pending_webauthn_credential,
                expires_at: now + OOB_TTL_SECS,
                // A browser announces only after it has the code. A lost response leaves no row.
                listed: !defer_listing,
                confirmed: false,
                key_expires_at: None,
            },
        );
        if !defer_listing {
            self.notify_pending_oob_changed();
        }

        Ok(OobRequestResult {
            confirmation_id,
            code: display_code,
            expires_in_secs: OOB_TTL_SECS,
            listing_deferred: defer_listing,
        })
    }

    pub(crate) fn notify_pending_oob_changed(&self) {
        self.pending_oob_changed.send_replace(());
    }

    fn pending_oob(&self, viewer: &str, now: i64) -> BTreeMap<String, i64> {
        let guard = self.inner.lock().unwrap();
        let mut devices: BTreeMap<String, i64> = BTreeMap::new();
        for pending in guard.oob_by_code.values().filter(|pending| {
            pending.listed
                && pending.device_id != viewer
                && !pending.confirmed
                && pending.expires_at > now
        }) {
            let expires_at = devices.entry(pending.device_id.clone()).or_default();
            *expires_at = (*expires_at).max(pending.expires_at);
        }
        devices
    }

    fn announce_oob(
        &self,
        device_id: &str,
        confirmation_id: &str,
        now: i64,
    ) -> Result<(), RegistryError> {
        let mut guard = self.inner.lock().unwrap();
        let (_, pending) = guard.live_oob_mut(device_id, confirmation_id, now)?;
        if !pending.listed && !pending.confirmed {
            pending.listed = true;
            self.notify_pending_oob_changed();
        }
        Ok(())
    }

    fn cancel_oob(
        &self,
        device_id: &str,
        confirmation_id: &str,
        now: i64,
    ) -> Result<(), RegistryError> {
        let mut guard = self.inner.lock().unwrap();
        let (code, pending) = guard.live_oob_mut(device_id, confirmation_id, now)?;
        if pending.confirmed {
            return Err(RegistryError::Conflict(
                "This approval session was already confirmed".into(),
            ));
        }
        let listed = pending.listed;
        let code = code.to_owned();
        guard.oob_by_id.remove(confirmation_id);
        guard.oob_by_code.remove(&code);
        if listed {
            self.notify_pending_oob_changed();
        }
        Ok(())
    }

    pub fn oob_status(&self, device_id: &str, confirmation_id: &str, now: i64) -> OobStatusResult {
        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        let pending = guard
            .oob_by_id
            .get(confirmation_id)
            .and_then(|code| guard.oob_by_code.get(code))
            .filter(|pending| pending.device_id == device_id);
        match pending {
            None => OobStatusResult {
                status: "expired".into(),
                listed: None,
                approval_key_id: None,
                expires_at: None,
            },
            Some(pending) if pending.confirmed => OobStatusResult {
                status: "confirmed".into(),
                listed: None,
                approval_key_id: pending.approval_key.as_ref().map(|(id, _)| id.clone()),
                expires_at: pending.key_expires_at,
            },
            Some(pending) => OobStatusResult {
                status: "pending".into(),
                listed: Some(pending.listed),
                approval_key_id: None,
                expires_at: None,
            },
        }
    }

    pub fn confirm_oob(
        &self,
        raw_code: &str,
        confirmer: OobConfirmer<'_>,
        now: i64,
    ) -> Result<OobConfirmResult, RegistryError> {
        let normalized: String = raw_code.chars().filter(|c| c.is_ascii_digit()).collect();
        if normalized.len() != 8 {
            return Err(RegistryError::BadRequest(
                "confirmation code must be 8 digits".into(),
            ));
        }

        let (result, persisted_change) = {
            let mut guard = self.inner.lock().unwrap();
            prune_expired(&mut guard, now);
            let pending = guard.oob_by_code.get(&normalized).cloned().ok_or_else(|| {
                RegistryError::NotFound("confirmation code not found or expired".into())
            })?;

            if let OobConfirmer::AttestedDevice {
                device_id: confirmer_id,
                key_id,
                nonce,
                timestamp,
                signature_b64,
            } = confirmer
            {
                if confirmer_id == pending.device_id {
                    return Err(RegistryError::Forbidden(
                        "a device cannot confirm its own approval key".into(),
                    ));
                }
                if !is_valid_approval_key_id(key_id) || !is_valid_approval_nonce(nonce) {
                    return Err(RegistryError::Forbidden(
                        "confirming another device requires a valid signed approval header".into(),
                    ));
                }
                let now_u64 = u64::try_from(now.max(0)).unwrap_or(0);
                if now_u64.abs_diff(timestamp) > APPROVAL_SIGNATURE_WINDOW_SECS {
                    return Err(RegistryError::Forbidden(
                        "confirmation signature timestamp is outside the freshness window".into(),
                    ));
                }
                let Some(entry) = guard
                    .keys
                    .get(&(confirmer_id.to_string(), key_id.to_string()))
                else {
                    return Err(RegistryError::AttestationRequired(
                        "confirming another device requires an attested approval session or the local CLI"
                            .into(),
                    ));
                };
                if entry.expires_at <= now {
                    return Err(RegistryError::AttestationRequired(
                        "confirming device approval key has expired".into(),
                    ));
                }
                let sig_bytes = decode_b64(signature_b64).ok_or_else(|| {
                    RegistryError::Forbidden("invalid confirmation signature encoding".into())
                })?;
                let signature = parse_ecdsa_signature(&sig_bytes).ok_or_else(|| {
                    RegistryError::Forbidden("malformed ECDSA P-256 confirmation signature".into())
                })?;
                let payload = canonical_oob_confirm_payload(&normalized, nonce, timestamp);
                entry
                    .verifying_key
                    .verify(&payload, &signature)
                    .map_err(|_| {
                        RegistryError::Forbidden(
                            "confirming device signature did not verify".into(),
                        )
                    })?;
                let nonce_key = (confirmer_id.to_string(), nonce.to_string());
                if guard.spent_nonces.contains_key(&nonce_key) {
                    return Err(RegistryError::Forbidden(
                        "confirmation signature nonce was already used".into(),
                    ));
                }
                guard
                    .spent_nonces
                    .insert(nonce_key, now + (APPROVAL_SIGNATURE_WINDOW_SECS as i64) * 2);
            }

            if pending.confirmed {
                return Ok(OobConfirmResult {
                    confirmed: true,
                    device_id: pending.device_id,
                    approval_key_id: pending.approval_key.map(|(id, _)| id).unwrap_or_default(),
                    expires_at: pending
                        .key_expires_at
                        .unwrap_or(now + APPROVAL_KEY_TTL_SECS),
                });
            }

            let mut persisted_change = false;
            if let Some(pending_cred) = pending.pending_webauthn_credential {
                commit_webauthn_credential(&mut guard, &pending.device_id, pending_cred);
                persisted_change = true;
            }

            let (approval_key_id, expires_at) =
                if let Some((key_id, verifier)) = pending.approval_key {
                    let summary = insert_key(
                        &mut guard,
                        &pending.device_id,
                        &key_id,
                        verifier,
                        AttestationKind::OutOfBand,
                        now,
                    );
                    (summary.approval_key_id, summary.expires_at)
                } else {
                    (String::new(), now + APPROVAL_KEY_TTL_SECS)
                };

            if let Some(entry) = guard.oob_by_code.get_mut(&normalized) {
                entry.confirmed = true;
                entry.key_expires_at = Some(expires_at);
            }
            self.pending_oob_changed.send_replace(());

            (
                OobConfirmResult {
                    confirmed: true,
                    device_id: pending.device_id,
                    approval_key_id,
                    expires_at,
                },
                persisted_change,
            )
        };

        if persisted_change {
            self.persist_current_credentials();
        }

        Ok(result)
    }

    pub fn verify_approval_signature(
        &self,
        input: &VerifyApprovalInput<'_>,
    ) -> Result<String, ApprovalVerifyError> {
        let VerifyApprovalInput {
            device_id,
            key_id,
            nonce,
            timestamp,
            signature_b64,
            binding,
            now,
        } = *input;
        if !is_valid_approval_key_id(key_id) {
            return Err(ApprovalVerifyError::SignatureInvalid(
                "invalid approval key id".into(),
            ));
        }

        let verifying_key = {
            let mut guard = self.inner.lock().unwrap();
            prune_expired(&mut guard, now);
            let Some(entry) = guard.keys.get(&(device_id.to_string(), key_id.to_string())) else {
                return Err(ApprovalVerifyError::AttestationRequired(
                    "approval key is not registered or has expired".into(),
                ));
            };
            if entry.expires_at <= now {
                return Err(ApprovalVerifyError::AttestationRequired(
                    "approval key has expired".into(),
                ));
            }
            entry.verifying_key
        };

        if !is_valid_approval_nonce(nonce) {
            return Err(ApprovalVerifyError::SignatureInvalid(
                "invalid approval nonce".into(),
            ));
        }

        let now_u64 = u64::try_from(now.max(0)).unwrap_or(0);
        if now_u64.abs_diff(timestamp) > APPROVAL_SIGNATURE_WINDOW_SECS {
            return Err(ApprovalVerifyError::SignatureInvalid(
                "approval signature timestamp is outside the freshness window".into(),
            ));
        }

        let sig_bytes = decode_b64(signature_b64).ok_or_else(|| {
            ApprovalVerifyError::SignatureInvalid("invalid approval signature encoding".into())
        })?;
        let signature = parse_ecdsa_signature(&sig_bytes).ok_or_else(|| {
            ApprovalVerifyError::SignatureInvalid("malformed ECDSA P-256 approval signature".into())
        })?;
        let payload = binding.canonical_client_payload(nonce, timestamp);
        verifying_key.verify(&payload, &signature).map_err(|_| {
            ApprovalVerifyError::SignatureInvalid("owner-approval signature did not verify".into())
        })?;

        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        // Re-check key presence after signature verification in case of concurrent revoke.
        if !guard
            .keys
            .contains_key(&(device_id.to_string(), key_id.to_string()))
        {
            return Err(ApprovalVerifyError::AttestationRequired(
                "approval key was revoked".into(),
            ));
        }
        let nonce_key = (device_id.to_string(), nonce.to_string());
        if guard.spent_nonces.contains_key(&nonce_key) {
            return Err(ApprovalVerifyError::SignatureInvalid(
                "approval signature nonce was already used".into(),
            ));
        }
        guard
            .spent_nonces
            .insert(nonce_key, now + (APPROVAL_SIGNATURE_WINDOW_SECS as i64) * 2);

        Ok(binding.digest())
    }

    /// Consume a relayed approval nonce once on the receiving gateway so a
    /// relayed permission request cannot be replayed within the relay claim
    /// validity window.
    pub fn consume_relayed_nonce(
        &self,
        device_id: &str,
        nonce: &str,
        claim_issued_at: i64,
        now: i64,
    ) -> Result<(), ApprovalVerifyError> {
        if !is_valid_approval_nonce(nonce) {
            return Err(ApprovalVerifyError::SignatureInvalid(
                "invalid relayed approval nonce".into(),
            ));
        }
        if now.abs_diff(claim_issued_at) > crate::relay::CLAIM_MAX_SKEW_SECS {
            return Err(ApprovalVerifyError::SignatureInvalid(
                "relayed approval claim is outside the freshness window".into(),
            ));
        }
        let mut guard = self.inner.lock().unwrap();
        prune_expired(&mut guard, now);
        let nonce_key = (format!("relay:{device_id}"), nonce.to_string());
        if guard.spent_nonces.contains_key(&nonce_key) {
            return Err(ApprovalVerifyError::SignatureInvalid(
                "relayed approval nonce was already used".into(),
            ));
        }
        let retention = (crate::relay::CLAIM_MAX_SKEW_SECS as i64) * 2 + 1;
        guard.spent_nonces.insert(nonce_key, now + retention);
        Ok(())
    }

    pub fn revoke_device(&self, device_id: &str) {
        let removed = self.clear_device(&mut self.inner.lock().unwrap(), device_id);
        if removed {
            self.persist_current_credentials();
        }
    }

    fn clear_device(&self, guard: &mut RegistryInner, device_id: &str) -> bool {
        guard.keys.retain(|(dev, _), _| dev != device_id);
        guard.spent_nonces.retain(|(dev, _), _| dev != device_id);
        guard.challenges.retain(|_, c| c.device_id != device_id);
        guard.oob_by_code.retain(|_, o| o.device_id != device_id);
        let surviving_codes: std::collections::HashSet<String> =
            guard.oob_by_code.keys().cloned().collect();
        guard
            .oob_by_id
            .retain(|_, code| surviving_codes.contains(code));
        guard.pairing_grants.remove(device_id);
        self.pending_oob_changed.send_replace(());
        let removed = guard.webauthn_credentials.remove(device_id).is_some();
        guard.credential_generation += u64::from(removed);
        removed
    }
}

struct PairingGrantProof<'a> {
    approval_key_id: &'a str,
    verifying_key: &'a VerifyingKey,
    challenge_b64: &'a str,
    signature_b64: &'a str,
}

fn commit_webauthn_credential(
    guard: &mut RegistryInner,
    device_id: &str,
    pending: PendingWebAuthnCredential,
) {
    guard.credential_generation += 1;
    // A pairing grant covers only the first passkey, however it commits.
    guard.pairing_grants.remove(device_id);
    let list = guard
        .webauthn_credentials
        .entry(device_id.to_string())
        .or_default();
    if pending.replace {
        list.retain(|c| !c.rp_id.eq_ignore_ascii_case(&pending.credential.rp_id));
        list.push(pending.credential);
    } else if let Some(existing) = list.iter_mut().find(|c| {
        c.credential_id_b64 == pending.credential.credential_id_b64
            && c.rp_id.eq_ignore_ascii_case(&pending.credential.rp_id)
    }) {
        *existing = pending.credential;
    } else {
        list.push(pending.credential);
    }
}

fn insert_key(
    guard: &mut RegistryInner,
    device_id: &str,
    approval_key_id: &str,
    verifying_key: VerifyingKey,
    attestation_kind: AttestationKind,
    now: i64,
) -> RegisteredKeySummary {
    let device_keys: Vec<(String, i64)> = guard
        .keys
        .iter()
        .filter(|((dev, _), _)| dev == device_id)
        .map(|((_, kid), entry)| (kid.clone(), entry.registered_at))
        .collect();
    if device_keys.len() >= MAX_KEYS_PER_DEVICE {
        if let Some((oldest_id, _)) = device_keys.into_iter().min_by_key(|(_, ts)| *ts) {
            guard.keys.remove(&(device_id.to_string(), oldest_id));
        }
    }
    let expires_at = now + APPROVAL_KEY_TTL_SECS;
    guard.keys.insert(
        (device_id.to_string(), approval_key_id.to_string()),
        RegisteredApprovalKey {
            verifying_key,
            attestation_kind,
            registered_at: now,
            expires_at,
        },
    );
    RegisteredKeySummary {
        approval_key_id: approval_key_id.to_string(),
        expires_at,
    }
}

fn prune_expired(guard: &mut RegistryInner, now: i64) {
    guard.keys.retain(|_, v| v.expires_at > now);
    guard.spent_nonces.retain(|_, exp| *exp > now);
    guard.challenges.retain(|_, c| c.expires_at > now);
    guard.oob_by_code.retain(|_, o| o.expires_at > now);
    guard.pairing_grants.retain(|_, g| g.expires_at > now);
    let live_codes: std::collections::HashSet<String> = guard.oob_by_code.keys().cloned().collect();
    guard.oob_by_id.retain(|_, code| live_codes.contains(code));
}

fn parse_approval_key_input(
    approval_key_id: &str,
    public_key_spki_b64: &str,
) -> Result<VerifyingKey, RegistryError> {
    if !is_valid_approval_key_id(approval_key_id) {
        return Err(RegistryError::BadRequest(
            "invalid approval_key_id format".into(),
        ));
    }
    let spki = decode_b64(public_key_spki_b64)
        .ok_or_else(|| RegistryError::BadRequest("invalid public_key_spki encoding".into()))?;
    VerifyingKey::from_public_key_der(&spki).map_err(|_| {
        RegistryError::BadRequest("public_key_spki is not a valid ECDSA P-256 SPKI key".into())
    })
}

fn parse_ecdsa_signature(bytes: &[u8]) -> Option<Signature> {
    if bytes.len() == 64 {
        Signature::from_slice(bytes).ok()
    } else {
        Signature::from_der(bytes).ok()
    }
}

fn decode_b64(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| URL_SAFE.decode(trimmed))
        .or_else(|_| STANDARD.decode(trimmed))
        .ok()
}

fn random_bytes<const N: usize>() -> std::io::Result<[u8; N]> {
    let mut buf = [0u8; N];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf)
}

fn random_id(prefix: &str) -> std::io::Result<String> {
    let bytes = random_bytes::<16>()?;
    Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

pub(crate) fn random_relay_nonce() -> std::io::Result<String> {
    random_id("rn_")
}

fn random_8_digits() -> std::io::Result<String> {
    let val = u64::from_be_bytes(random_bytes::<8>()?) % 100_000_000;
    Ok(format!("{val:08}"))
}

#[derive(Deserialize)]
struct ClientDataJson {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn verify_client_data(
    bytes: &[u8],
    expected_type: &str,
    expected_challenge: &[u8],
    expected_origin: &str,
) -> Result<(), RegistryError> {
    let parsed: ClientDataJson = serde_json::from_slice(bytes)
        .map_err(|_| RegistryError::Forbidden("malformed WebAuthn clientDataJSON".into()))?;
    if parsed.kind != expected_type {
        return Err(RegistryError::Forbidden(
            "unexpected WebAuthn clientDataJSON type".into(),
        ));
    }
    let got_challenge = decode_b64(&parsed.challenge)
        .ok_or_else(|| RegistryError::Forbidden("invalid clientDataJSON challenge".into()))?;
    if !ct_eq_bytes(&got_challenge, expected_challenge) {
        return Err(RegistryError::Forbidden(
            "WebAuthn challenge mismatch".into(),
        ));
    }
    if parsed.origin != expected_origin {
        return Err(RegistryError::Forbidden("WebAuthn origin mismatch".into()));
    }
    Ok(())
}

struct ParsedEnrollmentAuthData {
    credential_id: Vec<u8>,
    public_key_sec1: Vec<u8>,
    sign_count: u32,
}

fn verify_auth_data_prefix(auth_data: &[u8], rp_id: &str) -> Result<(u8, u32), RegistryError> {
    if auth_data.len() < 37 {
        return Err(RegistryError::Forbidden(
            "WebAuthn authenticatorData too short".into(),
        ));
    }
    let expected_rp_hash = Sha256::digest(rp_id.as_bytes());
    if !ct_eq_bytes(&auth_data[0..32], &expected_rp_hash) {
        return Err(RegistryError::Forbidden(
            "WebAuthn rpIdHash mismatch".into(),
        ));
    }
    let flags = auth_data[32];
    let up = flags & 0x01 != 0;
    let uv = flags & 0x04 != 0;
    if !up {
        return Err(RegistryError::Forbidden(
            "WebAuthn user-presence flag is required".into(),
        ));
    }
    if !uv {
        return Err(RegistryError::Forbidden(
            "WebAuthn user-verification (UV) flag is required".into(),
        ));
    }
    let sign_count =
        u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
    Ok((flags, sign_count))
}

fn verify_assertion_auth_data(auth_data: &[u8], rp_id: &str) -> Result<u32, RegistryError> {
    let (_, sign_count) = verify_auth_data_prefix(auth_data, rp_id)?;
    Ok(sign_count)
}

fn parse_enrollment_auth_data(
    auth_data: &[u8],
    rp_id: &str,
) -> Result<ParsedEnrollmentAuthData, RegistryError> {
    let (flags, sign_count) = verify_auth_data_prefix(auth_data, rp_id)?;
    if flags & 0x40 == 0 {
        return Err(RegistryError::Forbidden(
            "WebAuthn attested credential data missing".into(),
        ));
    }
    // Skip 37-byte header + 16-byte AAGUID = 53 bytes before 2-byte credIdLen.
    if auth_data.len() < 55 {
        return Err(RegistryError::Forbidden(
            "WebAuthn attested credential data truncated".into(),
        ));
    }
    let cred_len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
    let cred_end = 55 + cred_len;
    if cred_len == 0 || auth_data.len() <= cred_end {
        return Err(RegistryError::Forbidden(
            "WebAuthn credential id truncated".into(),
        ));
    }
    let credential_id = auth_data[55..cred_end].to_vec();
    let cose_bytes = &auth_data[cred_end..];
    let public_key_sec1 = parse_cose_ec2_p256(cose_bytes)?;
    // Confirm the extracted point is a valid P-256 curve point.
    VerifyingKey::from_sec1_bytes(&public_key_sec1)
        .map_err(|_| RegistryError::Forbidden("WebAuthn COSE key is not on P-256".into()))?;
    Ok(ParsedEnrollmentAuthData {
        credential_id,
        public_key_sec1,
        sign_count,
    })
}

fn extract_auth_data_from_attestation(cbor: &[u8]) -> Result<Vec<u8>, RegistryError> {
    let mut cursor = CborCursor::new(cbor);
    let pairs = cursor.read_map_len()?;
    for _ in 0..pairs {
        let key = cursor.read_value()?;
        let val = cursor.read_value()?;
        if matches!(key, CborValue::Text(ref s) if s == "authData") {
            if let CborValue::Bytes(bytes) = val {
                return Ok(bytes);
            }
            return Err(RegistryError::Forbidden(
                "attestationObject authData is not a byte string".into(),
            ));
        }
    }
    Err(RegistryError::Forbidden(
        "attestationObject missing authData".into(),
    ))
}

fn parse_cose_ec2_p256(cbor: &[u8]) -> Result<Vec<u8>, RegistryError> {
    let mut cursor = CborCursor::new(cbor);
    let pairs = cursor.read_map_len()?;
    let mut kty = None;
    let mut alg = None;
    let mut crv = None;
    let mut x = None;
    let mut y = None;
    for _ in 0..pairs {
        let key = cursor.read_value()?;
        let val = cursor.read_value()?;
        match (key, val) {
            (CborValue::Int(1), CborValue::Int(v)) => kty = Some(v),
            (CborValue::Int(3), CborValue::Int(v)) => alg = Some(v),
            (CborValue::Int(-1), CborValue::Int(v)) => crv = Some(v),
            (CborValue::Int(-2), CborValue::Bytes(b)) => x = Some(b),
            (CborValue::Int(-3), CborValue::Bytes(b)) => y = Some(b),
            _ => {}
        }
    }
    if kty != Some(2) || alg != Some(-7) || crv != Some(1) {
        return Err(RegistryError::Forbidden(
            "only COSE ES256 (EC2 P-256) WebAuthn credentials are supported".into(),
        ));
    }
    let (Some(x), Some(y)) = (x, y) else {
        return Err(RegistryError::Forbidden(
            "COSE P-256 key missing x or y coordinate".into(),
        ));
    };
    if x.len() != 32 || y.len() != 32 {
        return Err(RegistryError::Forbidden(
            "COSE P-256 coordinates must be 32 bytes each".into(),
        ));
    }
    let mut sec1 = Vec::with_capacity(65);
    sec1.push(0x04);
    sec1.extend_from_slice(&x);
    sec1.extend_from_slice(&y);
    Ok(sec1)
}

enum CborValue {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    Other,
}

struct CborCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CborCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_byte(&mut self) -> Result<u8, RegistryError> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| RegistryError::Forbidden("truncated CBOR input".into()))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], RegistryError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| RegistryError::Forbidden("CBOR length overflow".into()))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| RegistryError::Forbidden("truncated CBOR payload".into()))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_uint(&mut self, ai: u8) -> Result<u64, RegistryError> {
        match ai {
            0..=23 => Ok(ai as u64),
            24 => Ok(self.read_byte()? as u64),
            25 => {
                let s = self.read_slice(2)?;
                Ok(u16::from_be_bytes([s[0], s[1]]) as u64)
            }
            26 => {
                let s = self.read_slice(4)?;
                Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as u64)
            }
            27 => {
                let s = self.read_slice(8)?;
                Ok(u64::from_be_bytes([
                    s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                ]))
            }
            _ => Err(RegistryError::Forbidden(
                "unsupported CBOR additional info".into(),
            )),
        }
    }

    fn read_map_len(&mut self) -> Result<usize, RegistryError> {
        let head = self.read_byte()?;
        if (head >> 5) != 5 {
            return Err(RegistryError::Forbidden("expected CBOR map".into()));
        }
        let len = self.read_uint(head & 0x1f)?;
        usize::try_from(len)
            .ok()
            .filter(|&n| n <= 1024)
            .ok_or_else(|| RegistryError::Forbidden("CBOR map too large".into()))
    }

    fn read_value(&mut self) -> Result<CborValue, RegistryError> {
        self.read_value_depth(0)
    }

    fn read_value_depth(&mut self, depth: usize) -> Result<CborValue, RegistryError> {
        if depth > 16 {
            return Err(RegistryError::Forbidden("CBOR nesting too deep".into()));
        }
        let head = self.read_byte()?;
        let major = head >> 5;
        let ai = head & 0x1f;
        match major {
            0 => {
                let v = self.read_uint(ai)?;
                i64::try_from(v)
                    .map(CborValue::Int)
                    .map_err(|_| RegistryError::Forbidden("CBOR integer out of range".into()))
            }
            1 => {
                let v = self.read_uint(ai)?;
                let signed = i64::try_from(v)
                    .map(|n| -1 - n)
                    .map_err(|_| RegistryError::Forbidden("CBOR integer out of range".into()))?;
                Ok(CborValue::Int(signed))
            }
            2 => {
                let len = usize::try_from(self.read_uint(ai)?)
                    .map_err(|_| RegistryError::Forbidden("CBOR byte length overflow".into()))?;
                Ok(CborValue::Bytes(self.read_slice(len)?.to_vec()))
            }
            3 => {
                let len = usize::try_from(self.read_uint(ai)?)
                    .map_err(|_| RegistryError::Forbidden("CBOR text length overflow".into()))?;
                let s = std::str::from_utf8(self.read_slice(len)?)
                    .map_err(|_| RegistryError::Forbidden("invalid UTF-8 in CBOR text".into()))?;
                Ok(CborValue::Text(s.to_string()))
            }
            4 => {
                let len = usize::try_from(self.read_uint(ai)?)
                    .map_err(|_| RegistryError::Forbidden("CBOR array length overflow".into()))?;
                for _ in 0..len {
                    self.read_value_depth(depth + 1)?;
                }
                Ok(CborValue::Other)
            }
            5 => {
                let len = usize::try_from(self.read_uint(ai)?)
                    .map_err(|_| RegistryError::Forbidden("CBOR map length overflow".into()))?;
                for _ in 0..len {
                    self.read_value_depth(depth + 1)?;
                    self.read_value_depth(depth + 1)?;
                }
                Ok(CborValue::Other)
            }
            6 => {
                let _tag = self.read_uint(ai)?;
                self.read_value_depth(depth + 1)
            }
            7 => {
                if ai >= 24 {
                    let _ = self.read_uint(ai)?;
                }
                Ok(CborValue::Other)
            }
            _ => Err(RegistryError::Forbidden("invalid CBOR major type".into())),
        }
    }
}

pub fn routes() -> Router<GatewayState> {
    Router::new()
        .route("/approval-keys/status", get(http_status))
        .route("/approval-keys/register-local", post(http_register_local))
        .route(
            "/approval-keys/webauthn/enroll/options",
            post(http_webauthn_enroll_options),
        )
        .route(
            "/approval-keys/webauthn/enroll/finish",
            post(http_webauthn_enroll_finish),
        )
        .route(
            "/approval-keys/webauthn/assert/options",
            post(http_webauthn_assert_options),
        )
        .route(
            "/approval-keys/webauthn/assert/finish",
            post(http_webauthn_assert_finish),
        )
        .route("/approval-keys/oob/request", post(http_oob_request))
        .route(
            "/approval-keys/oob/request/:confirmation_id",
            delete(http_oob_cancel).put(http_oob_announce),
        )
        .route("/approval-keys/oob/pending", get(http_oob_pending))
        .route(
            "/approval-keys/oob/pending/events",
            get(http_oob_pending_events),
        )
        .route(
            "/approval-keys/oob/status/:confirmation_id",
            get(http_oob_status),
        )
        .route("/approval-keys/oob/confirm", post(http_oob_confirm))
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn require_paired_device(
    state: &GatewayState,
    connection: &tls::Connection,
    headers: &HeaderMap,
) -> Result<(String, String), Box<Response>> {
    let form = auth::CookieForm::of(headers, connection);
    match state.authorize(headers, form) {
        Authorization::Device { id, label } => Ok((id, label)),
        _ => Err(Box::new(
            (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "a paired device session is required"
                })),
            )
                .into_response(),
        )),
    }
}

fn extract_webauthn_origin_and_rp_id(
    headers: &HeaderMap,
) -> Result<(String, String), RegistryError> {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RegistryError::Forbidden("WebAuthn requests must carry an Origin header".into())
        })?;

    let (scheme, rest) = origin
        .split_once("://")
        .ok_or_else(|| RegistryError::Forbidden("malformed Origin header for WebAuthn".into()))?;
    let host_port = rest.split('/').next().unwrap_or("");
    let host = strip_port(host_port);
    if host.is_empty() {
        return Err(RegistryError::Forbidden(
            "Origin header missing host for WebAuthn".into(),
        ));
    }
    let allowed = scheme.eq_ignore_ascii_case("https")
        || (scheme.eq_ignore_ascii_case("http")
            && (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"));
    if !allowed {
        return Err(RegistryError::Forbidden(
            "WebAuthn requires HTTPS or localhost".into(),
        ));
    }
    Ok((origin.to_string(), host.to_ascii_lowercase()))
}

fn strip_port(host_port: &str) -> &str {
    if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    }
}

fn extract_request_rp_id(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    if let Ok((_, rp_id)) = extract_webauthn_origin_and_rp_id(headers) {
        return Some(rp_id);
    }
    if let Some(host_port) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let host = strip_port(host_port);
        if !host.is_empty() {
            return Some(host.to_ascii_lowercase());
        }
    }
    let authority = uri.authority()?.as_str().trim();
    let host = strip_port(authority);
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

async fn http_status(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    let rp_id = extract_request_rp_id(&headers, &uri);
    Json(
        state
            .approval_keys()
            .status(&device_id, rp_id.as_deref(), now_secs()),
    )
    .into_response()
}

async fn http_register_local(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Json(body): Json<RegisterLocalRequest>,
) -> Response {
    let form = auth::CookieForm::of(&headers, &connection);
    if !matches!(state.authorize(&headers, form), Authorization::LocalProcess) {
        return RegistryError::Forbidden(
            "local approval-key attestation requires the machine-local token".into(),
        )
        .into_response();
    }
    if !state.device_is_paired(&body.device_id) {
        return RegistryError::Forbidden("device is not paired".into()).into_response();
    }
    match state.approval_keys().register_local(
        &body.device_id,
        &body.approval_key_id,
        &body.public_key_spki,
        now_secs(),
    ) {
        Ok(summary) => {
            let result = state.record(|directory| {
                if directory.user_of_device(&body.device_id).is_none() { return Err("device is not paired".into()); }
                Ok(vec![lucidos_gateway_base::gateway_event_log::GatewayEvent::DesktopApprovalKeyRegistered { device_id: body.device_id.clone() }])
            });
            if !matches!(result, Ok(Ok(_))) {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            Json(summary).into_response()
        }
        Err(err) => err.into_response(),
    }
}

async fn http_webauthn_enroll_options(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    body: Option<Json<WebAuthnEnrollOptionsRequest>>,
) -> Response {
    let (device_id, label) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    let (origin, rp_id) = match extract_webauthn_origin_and_rp_id(&headers) {
        Ok(pair) => pair,
        Err(err) => return err.into_response(),
    };
    let user_name = if label.trim().is_empty() {
        device_id.clone()
    } else {
        label
    };
    let replace = body.is_some_and(|Json(req)| req.replace);
    match state.approval_keys().begin_webauthn_enrollment(
        &device_id,
        &user_name,
        &rp_id,
        &origin,
        replace,
        now_secs(),
    ) {
        Ok(opts) => Json(opts).into_response(),
        Err(err) => err.into_response(),
    }
}

async fn http_webauthn_enroll_finish(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Json(body): Json<WebAuthnEnrollFinishRequest>,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    match state
        .approval_keys()
        .finish_webauthn_enrollment(&device_id, &body, now_secs())
    {
        Ok(res) => {
            if res.enrolled {
                crate::users_api::signal_engines(&state);
            }
            Json(res).into_response()
        }
        Err(err) => err.into_response(),
    }
}

async fn http_webauthn_assert_options(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Json(body): Json<WebAuthnAssertOptionsRequest>,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    let (origin, rp_id) = match extract_webauthn_origin_and_rp_id(&headers) {
        Ok(pair) => pair,
        Err(err) => return err.into_response(),
    };
    match state.approval_keys().begin_webauthn_assertion(
        &device_id,
        &body,
        &rp_id,
        &origin,
        now_secs(),
    ) {
        Ok(opts) => Json(opts).into_response(),
        Err(err) => err.into_response(),
    }
}

async fn http_webauthn_assert_finish(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Json(body): Json<WebAuthnAssertFinishRequest>,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    match state
        .approval_keys()
        .finish_webauthn_assertion(&device_id, &body, now_secs())
    {
        Ok(summary) => Json(summary).into_response(),
        Err(err) => err.into_response(),
    }
}

async fn http_oob_request(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Json(body): Json<OobRequestBody>,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    match state
        .approval_keys()
        .request_oob_confirmation(&device_id, &body, now_secs())
    {
        Ok(res) => Json(res).into_response(),
        Err(err) => err.into_response(),
    }
}

async fn http_oob_announce(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Path(confirmation_id): Path<String>,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    match state
        .approval_keys()
        .announce_oob(&device_id, &confirmation_id, now_secs())
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => err.into_response(),
    }
}

async fn http_oob_cancel(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Path(confirmation_id): Path<String>,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    match state
        .approval_keys()
        .cancel_oob(&device_id, &confirmation_id, now_secs())
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => err.into_response(),
    }
}

fn pending_oob_snapshot(
    state: &GatewayState,
    viewer: &str,
) -> Option<(Vec<PendingOobRow>, Option<tokio::time::Instant>)> {
    let now = chrono::Utc::now();
    let now_secs = now.timestamp();
    let pending = state.approval_keys().pending_oob(viewer, now_secs);
    let directory = state.directory();
    let devices = directory.devices.devices;
    if !devices.iter().any(|device| device.id == viewer) {
        return None;
    }
    let mut next = None;
    let rows = devices
        .into_iter()
        .filter_map(|device| {
            let expires_at = *pending.get(&device.id)?;
            let expires_in_mins =
                (expires_at - now_secs + SECONDS_PER_MINUTE - 1) / SECONDS_PER_MINUTE;
            let next_change = expires_at - (expires_in_mins - 1) * SECONDS_PER_MINUTE;
            next = Some(next.map_or(next_change, |other: i64| other.min(next_change)));
            let device_label = directory
                .device_names
                .get(&device.id)
                .cloned()
                .unwrap_or(device.label);
            Some(PendingOobRow {
                device_id: device.id,
                device_label,
                expires_in_mins,
            })
        })
        .collect();
    let deadline = next.map(|next| {
        let millis = next * 1000 - chrono::Utc::now().timestamp_millis();
        tokio::time::Instant::now() + Duration::from_millis(millis.max(0) as u64)
    });
    Some((rows, deadline))
}

async fn http_oob_pending(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
) -> Response {
    let (viewer, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    let Some((rows, _)) = pending_oob_snapshot(&state, &viewer) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(rows)).into_response()
}

async fn http_oob_pending_events(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
) -> Response {
    let (viewer, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    let rx = state.approval_keys().pending_oob_changed.subscribe();
    let stream = futures::stream::unfold(
        (state, viewer, rx, None),
        |(state, viewer, mut rx, previous)| async move {
            if let Some(deadline) = previous {
                tokio::select! {
                    result = rx.changed() => result.ok()?,
                    () = async {
                        if let Some(at) = deadline {
                            tokio::time::sleep_until(at).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {},
                }
            }
            rx.borrow_and_update();
            let (rows, deadline) = pending_oob_snapshot(&state, &viewer)?;
            let data = serde_json::to_string(&rows).expect("pending approval rows serialize");
            Some((
                Ok::<_, Infallible>(Event::default().data(data)),
                (state, viewer, rx, Some(deadline)),
            ))
        },
    );
    (
        [(header::CACHE_CONTROL, "no-store")],
        Sse::new(stream).keep_alive(KeepAlive::default()),
    )
        .into_response()
}

async fn http_oob_status(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Path(confirmation_id): Path<String>,
) -> Response {
    let (device_id, _) = match require_paired_device(&state, &connection, &headers) {
        Ok(d) => d,
        Err(resp) => return *resp,
    };
    Json(
        state
            .approval_keys()
            .oob_status(&device_id, &confirmation_id, now_secs()),
    )
    .into_response()
}

async fn http_oob_confirm(
    State(state): State<GatewayState>,
    connection: tls::Connection,
    headers: HeaderMap,
    Json(body): Json<OobConfirmBody>,
) -> Response {
    let form = auth::CookieForm::of(&headers, &connection);
    let confirmed = |res: OobConfirmResult| {
        crate::users_api::signal_engines(&state);
        Json(res).into_response()
    };
    match state.authorize(&headers, form) {
        Authorization::LocalProcess => match state.approval_keys().confirm_oob(
            &body.code,
            OobConfirmer::LocalProcess,
            now_secs(),
        ) {
            Ok(res) => confirmed(res),
            Err(err) => err.into_response(),
        },
        Authorization::Device { id, .. } => {
            let read_hdr = |name: &str| {
                headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            };
            let (Some(key_id), Some(nonce), Some(ts_str), Some(signature_b64)) = (
                read_hdr(HEADER_APPROVAL_KEY_ID),
                read_hdr(HEADER_APPROVAL_NONCE),
                read_hdr(HEADER_APPROVAL_TIMESTAMP),
                read_hdr(HEADER_APPROVAL_SIGNATURE),
            ) else {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "confirming another device requires a signed approval session",
                        "reason": REASON_APPROVAL_ATTESTATION_REQUIRED,
                    })),
                )
                    .into_response();
            };
            let Ok(timestamp) = ts_str.parse::<u64>() else {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "invalid confirmation signature timestamp",
                        "reason": REASON_APPROVAL_SIGNATURE_INVALID,
                    })),
                )
                    .into_response();
            };
            match state.approval_keys().confirm_oob(
                &body.code,
                OobConfirmer::AttestedDevice {
                    device_id: &id,
                    key_id,
                    nonce,
                    timestamp,
                    signature_b64,
                },
                now_secs(),
            ) {
                Ok(res) => confirmed(res),
                Err(err) => err.into_response(),
            }
        }
        _ => RegistryError::Forbidden(
            "confirming an approval key requires local CLI or another attested device".into(),
        )
        .into_response(),
    }
}

#[cfg(test)]
#[path = "pairing_grant_tests.rs"]
mod pairing_grant_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_gateway_stamp::owner_approval::OwnerApprovalCardKind;
    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::SigningKey;
    use p256::pkcs8::EncodePublicKey;

    pub(super) fn test_signing_key(seed: u8) -> (SigningKey, String) {
        let mut bytes = [seed; 32];
        bytes[0] = seed.max(1);
        let sk = SigningKey::from_bytes(&bytes.into()).unwrap();
        let spki = sk.verifying_key().to_public_key_der().unwrap();
        (sk, URL_SAFE_NO_PAD.encode(spki.as_bytes()))
    }

    fn encode_cbor_uint(out: &mut Vec<u8>, major: u8, val: u64) {
        let m = major << 5;
        if val <= 23 {
            out.push(m | (val as u8));
        } else if val <= u8::MAX as u64 {
            out.push(m | 24);
            out.push(val as u8);
        } else if val <= u16::MAX as u64 {
            out.push(m | 25);
            out.extend_from_slice(&(val as u16).to_be_bytes());
        } else {
            out.push(m | 26);
            out.extend_from_slice(&(val as u32).to_be_bytes());
        }
    }

    fn encode_cbor_negint(out: &mut Vec<u8>, val: i64) {
        assert!(val < 0);
        encode_cbor_uint(out, 1, (-1 - val) as u64);
    }

    fn encode_cose_p256(vk: &VerifyingKey) -> Vec<u8> {
        let sec1 = vk.to_encoded_point(false);
        let x = sec1.x().unwrap();
        let y = sec1.y().unwrap();
        let mut out = Vec::new();
        encode_cbor_uint(&mut out, 5, 5); // map(5)
                                          // 1: 2 (kty = EC2)
        encode_cbor_uint(&mut out, 0, 1);
        encode_cbor_uint(&mut out, 0, 2);
        // 3: -7 (alg = ES256)
        encode_cbor_uint(&mut out, 0, 3);
        encode_cbor_negint(&mut out, -7);
        // -1: 1 (crv = P-256)
        encode_cbor_negint(&mut out, -1);
        encode_cbor_uint(&mut out, 0, 1);
        // -2: x
        encode_cbor_negint(&mut out, -2);
        encode_cbor_uint(&mut out, 2, x.len() as u64);
        out.extend_from_slice(x);
        // -3: y
        encode_cbor_negint(&mut out, -3);
        encode_cbor_uint(&mut out, 2, y.len() as u64);
        out.extend_from_slice(y);
        out
    }

    pub(super) fn build_attestation_object(
        rp_id: &str,
        flags: u8,
        cred_id: &[u8],
        vk: &VerifyingKey,
    ) -> String {
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(&Sha256::digest(rp_id.as_bytes()));
        auth_data.push(flags);
        auth_data.extend_from_slice(&1u32.to_be_bytes());
        auth_data.extend_from_slice(&[0u8; 16]); // AAGUID
        auth_data.extend_from_slice(&(cred_id.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(cred_id);
        auth_data.extend_from_slice(&encode_cose_p256(vk));

        let mut cbor = Vec::new();
        encode_cbor_uint(&mut cbor, 5, 2); // map(2)
                                           // "fmt": "none"
        encode_cbor_uint(&mut cbor, 3, 3);
        cbor.extend_from_slice(b"fmt");
        encode_cbor_uint(&mut cbor, 3, 4);
        cbor.extend_from_slice(b"none");
        // "authData": bytes
        encode_cbor_uint(&mut cbor, 3, 8);
        cbor.extend_from_slice(b"authData");
        encode_cbor_uint(&mut cbor, 2, auth_data.len() as u64);
        cbor.extend_from_slice(&auth_data);
        URL_SAFE_NO_PAD.encode(cbor)
    }

    pub(super) fn build_client_data(
        kind: &str,
        challenge_b64: &str,
        origin: &str,
    ) -> (Vec<u8>, String) {
        let json = serde_json::json!({
            "type": kind,
            "challenge": challenge_b64,
            "origin": origin,
        })
        .to_string()
        .into_bytes();
        let b64 = URL_SAFE_NO_PAD.encode(&json);
        (json, b64)
    }

    fn sample_binding() -> OwnerApprovalBinding<'static> {
        OwnerApprovalBinding {
            card_kind: OwnerApprovalCardKind::CommandPermission,
            thread_id: "11111111-1111-1111-1111-111111111111",
            card_or_request_id: "req-1",
            decision: "allow",
            persist_scope: "narrow",
            always_deny: false,
        }
    }

    #[test]
    fn webauthn_enrollment_and_assertion_require_uv_and_matching_challenge() {
        let reg = ApprovalKeyRegistry::new_ephemeral();
        let now = 1_700_000_000;
        let (passkey_sk, _) = test_signing_key(7);
        let (ephemeral_sk, ephemeral_spki) = test_signing_key(9);
        let cred_id = b"cred-device-1";

        // Enrollment without UV (flags = UP | AT = 0x41) is refused.
        let opts = reg
            .begin_webauthn_enrollment(
                "dev-1",
                "Mac",
                "localhost",
                "http://localhost:3000",
                false,
                now,
            )
            .unwrap();
        let (_, cd_b64) =
            build_client_data("webauthn.create", &opts.challenge, "http://localhost:3000");
        let no_uv_att =
            build_attestation_object("localhost", 0x41, cred_id, passkey_sk.verifying_key());
        let err = reg
            .finish_webauthn_enrollment(
                "dev-1",
                &WebAuthnEnrollFinishRequest {
                    challenge_id: opts.challenge_id,
                    credential_id: URL_SAFE_NO_PAD.encode(cred_id),
                    client_data_json: cd_b64,
                    attestation_object: no_uv_att,
                    approval_key_id: None,
                    approval_public_key_spki: None,
                    defer_listing: false,
                    pairing_grant_signature: None,
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, RegistryError::Forbidden(_)));

        // Enrollment with UV stages an OOB confirmation code and grants no
        // authority until confirmed out-of-band.
        let opts = reg
            .begin_webauthn_enrollment(
                "dev-1",
                "Mac",
                "localhost",
                "http://localhost:3000",
                false,
                now,
            )
            .unwrap();
        let (_, cd_b64) =
            build_client_data("webauthn.create", &opts.challenge, "http://localhost:3000");
        let uv_att =
            build_attestation_object("localhost", 0x45, cred_id, passkey_sk.verifying_key());
        let staged = reg
            .finish_webauthn_enrollment(
                "dev-1",
                &WebAuthnEnrollFinishRequest {
                    challenge_id: opts.challenge_id,
                    credential_id: URL_SAFE_NO_PAD.encode(cred_id),
                    client_data_json: cd_b64,
                    attestation_object: uv_att,
                    approval_key_id: Some("ak_initial_1".into()),
                    approval_public_key_spki: Some(ephemeral_spki.clone()),
                    defer_listing: true,
                    pairing_grant_signature: None,
                },
                now,
            )
            .unwrap();
        assert!(!staged.enrolled);
        assert!(staged.approval_key.is_none());
        let pending_oob = staged
            .pending_oob
            .expect("enrollment should stage an OOB confirmation code");
        assert!(pending_oob.listing_deferred);
        assert!(reg.pending_oob("dev-other", now).is_empty());
        assert_eq!(
            reg.oob_status("dev-1", &pending_oob.confirmation_id, now)
                .listed,
            Some(false)
        );
        reg.announce_oob("dev-1", &pending_oob.confirmation_id, now)
            .unwrap();
        assert_eq!(
            reg.oob_status("dev-1", &pending_oob.confirmation_id, now)
                .listed,
            Some(true)
        );
        assert_eq!(
            reg.oob_status("dev-other", &pending_oob.confirmation_id, now)
                .listed,
            None
        );
        assert!(reg.pending_oob("dev-other", now).contains_key("dev-1"));

        // Before OOB confirmation, neither the credential nor the key is active.
        let status_before = reg.status("dev-1", Some("localhost"), now);
        assert!(!status_before.enrolled);
        assert_eq!(status_before.active_key_count, 0);
        assert!(matches!(
            reg.begin_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertOptionsRequest {
                    approval_key_id: "ak_session_1".into(),
                    public_key_spki: ephemeral_spki.clone(),
                },
                "localhost",
                "http://localhost:3000",
                now,
            ),
            Err(RegistryError::Conflict(_))
        ));

        // Out-of-band confirmation commits the credential and activates the initial key.
        reg.confirm_oob(&pending_oob.code, OobConfirmer::LocalProcess, now)
            .unwrap();
        let status_after = reg.status("dev-1", Some("localhost"), now);
        assert!(status_after.enrolled);
        assert_eq!(status_after.active_key_count, 1);

        // Assertion with wrong challenge is refused.
        let assert_opts = reg
            .begin_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertOptionsRequest {
                    approval_key_id: "ak_session_1".into(),
                    public_key_spki: ephemeral_spki.clone(),
                },
                "localhost",
                "http://localhost:3000",
                now,
            )
            .unwrap();
        let (wrong_cd, wrong_cd_b64) = build_client_data(
            "webauthn.get",
            "wrong_challenge_value",
            "http://localhost:3000",
        );
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(&Sha256::digest(b"localhost"));
        auth_data.push(0x05); // UP | UV
        auth_data.extend_from_slice(&2u32.to_be_bytes());
        let mut to_sign = auth_data.clone();
        to_sign.extend_from_slice(&Sha256::digest(&wrong_cd));
        let sig: Signature = passkey_sk.sign(&to_sign);
        let err = reg
            .finish_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertFinishRequest {
                    challenge_id: assert_opts.challenge_id,
                    credential_id: URL_SAFE_NO_PAD.encode(cred_id),
                    client_data_json: wrong_cd_b64,
                    authenticator_data: URL_SAFE_NO_PAD.encode(&auth_data),
                    signature: URL_SAFE_NO_PAD.encode(sig.to_der().as_bytes()),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, RegistryError::Forbidden(_)));

        // Assertion with valid challenge + UV registers the ephemeral key.
        let assert_opts = reg
            .begin_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertOptionsRequest {
                    approval_key_id: "ak_session_1".into(),
                    public_key_spki: ephemeral_spki,
                },
                "localhost",
                "http://localhost:3000",
                now,
            )
            .unwrap();
        let (cd_bytes, cd_b64) = build_client_data(
            "webauthn.get",
            &assert_opts.challenge,
            "http://localhost:3000",
        );
        let mut to_sign = auth_data.clone();
        to_sign.extend_from_slice(&Sha256::digest(&cd_bytes));
        let sig: Signature = passkey_sk.sign(&to_sign);
        let summary = reg
            .finish_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertFinishRequest {
                    challenge_id: assert_opts.challenge_id,
                    credential_id: URL_SAFE_NO_PAD.encode(cred_id),
                    client_data_json: cd_b64,
                    authenticator_data: URL_SAFE_NO_PAD.encode(&auth_data),
                    signature: URL_SAFE_NO_PAD.encode(sig.to_der().as_bytes()),
                },
                now,
            )
            .unwrap();
        assert_eq!(summary.approval_key_id, "ak_session_1");

        // The registered ephemeral key now verifies signed approvals.
        let binding = sample_binding();
        let nonce = "nonce_0123456789abcdef";
        let payload = binding.canonical_client_payload(nonce, now as u64);
        let approval_sig: Signature = ephemeral_sk.sign(&payload);
        let digest = reg
            .verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-1",
                key_id: "ak_session_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &URL_SAFE_NO_PAD.encode(approval_sig.to_bytes()),
                binding: &binding,
                now,
            })
            .unwrap();
        assert_eq!(digest, binding.digest());
    }

    #[test]
    fn signature_binds_every_field_rejects_replay_and_stale_timestamps() {
        let reg = ApprovalKeyRegistry::new_ephemeral();
        let now = 1_700_000_000;
        let (sk, spki) = test_signing_key(11);
        reg.register_local("dev-1", "ak_local_1", &spki, now)
            .unwrap();

        let base = sample_binding();
        let nonce = "nonce_aaaaaaaaaaaaaaaa";
        let payload = base.canonical_client_payload(nonce, now as u64);
        let sig: Signature = sk.sign(&payload);
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());

        // Mutating any bound field fails verification.
        let mut mutated = base.clone();
        mutated.decision = "deny";
        assert!(matches!(
            reg.verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-1",
                key_id: "ak_local_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &sig_b64,
                binding: &mutated,
                now,
            }),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));

        let mut mutated_scope = base.clone();
        mutated_scope.persist_scope = "broad";
        assert!(matches!(
            reg.verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-1",
                key_id: "ak_local_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &sig_b64,
                binding: &mutated_scope,
                now,
            }),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));

        let mut mutated_thread = base.clone();
        mutated_thread.thread_id = "22222222-2222-2222-2222-222222222222";
        assert!(matches!(
            reg.verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-1",
                key_id: "ak_local_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &sig_b64,
                binding: &mutated_thread,
                now,
            }),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));

        // First valid use succeeds.
        assert!(reg
            .verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-1",
                key_id: "ak_local_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &sig_b64,
                binding: &base,
                now,
            })
            .is_ok());

        // Replaying the same nonce is rejected.
        assert!(matches!(
            reg.verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-1",
                key_id: "ak_local_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &sig_b64,
                binding: &base,
                now,
            }),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));

        // Stale timestamp outside freshness window is rejected.
        let stale_ts = (now as u64) - APPROVAL_SIGNATURE_WINDOW_SECS - 5;
        let stale_nonce = "nonce_bbbbbbbbbbbbbbbb";
        let stale_payload = base.canonical_client_payload(stale_nonce, stale_ts);
        let stale_sig: Signature = sk.sign(&stale_payload);
        assert!(matches!(
            reg.verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-1",
                key_id: "ak_local_1",
                nonce: stale_nonce,
                timestamp: stale_ts,
                signature_b64: &URL_SAFE_NO_PAD.encode(stale_sig.to_bytes()),
                binding: &base,
                now,
            }),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));
    }

    #[test]
    fn oob_confirmation_requires_local_cli_or_signed_other_device() {
        let reg = ApprovalKeyRegistry::new_ephemeral();
        let now = 1_700_000_000;
        let (sk, spki) = test_signing_key(13);

        let pending = reg
            .request_oob_confirmation(
                "dev-lan",
                &OobRequestBody {
                    approval_key_id: "ak_lan_1".into(),
                    public_key_spki: spki,
                    defer_listing: false,
                },
                now,
            )
            .unwrap();

        let normalized_code: String = pending
            .code
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        let self_nonce = "nonce_self_confirm_00001";
        let self_payload = canonical_oob_confirm_payload(&normalized_code, self_nonce, now as u64);
        let self_sig: Signature = sk.sign(&self_payload);
        // Same device cannot confirm its own code even with a signature.
        let err = reg
            .confirm_oob(
                &pending.code,
                OobConfirmer::AttestedDevice {
                    device_id: "dev-lan",
                    key_id: "ak_lan_1",
                    nonce: self_nonce,
                    timestamp: now as u64,
                    signature_b64: &URL_SAFE_NO_PAD.encode(self_sig.to_bytes()),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, RegistryError::Forbidden(_)));

        // Another unattested device cannot confirm.
        let err = reg
            .confirm_oob(
                &pending.code,
                OobConfirmer::AttestedDevice {
                    device_id: "dev-unattested",
                    key_id: "ak_missing",
                    nonce: "nonce_unattested_000001",
                    timestamp: now as u64,
                    signature_b64: &URL_SAFE_NO_PAD.encode(self_sig.to_bytes()),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, RegistryError::AttestationRequired(_)));

        // Local CLI confirms the code.
        let confirmed = reg
            .confirm_oob(&pending.code, OobConfirmer::LocalProcess, now)
            .unwrap();
        assert!(confirmed.confirmed);
        assert_eq!(confirmed.device_id, "dev-lan");

        let status = reg.oob_status("dev-lan", &pending.confirmation_id, now);
        assert_eq!(status.status, "confirmed");

        let binding = sample_binding();
        let nonce = "nonce_cccccccccccccccc";
        let payload = binding.canonical_client_payload(nonce, now as u64);
        let sig: Signature = sk.sign(&payload);
        assert!(reg
            .verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-lan",
                key_id: "ak_lan_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &URL_SAFE_NO_PAD.encode(sig.to_bytes()),
                binding: &binding,
                now,
            })
            .is_ok());

        // Second device requests OOB confirmation with its P-256 public key.
        let (sk2, spki2) = test_signing_key(29);
        let pending2 = reg
            .request_oob_confirmation(
                "dev-http-lan",
                &OobRequestBody {
                    approval_key_id: "ak_http_lan_1".into(),
                    public_key_spki: spki2,
                    defer_listing: false,
                },
                now,
            )
            .unwrap();
        let norm2: String = pending2
            .code
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        // Attested device with wrong signature (signed by wrong key) is rejected.
        let bad_payload =
            canonical_oob_confirm_payload(&norm2, "nonce_bad_sig_00000001", now as u64);
        let bad_sig: Signature = sk2.sign(&bad_payload);
        let err = reg
            .confirm_oob(
                &pending2.code,
                OobConfirmer::AttestedDevice {
                    device_id: "dev-lan",
                    key_id: "ak_lan_1",
                    nonce: "nonce_bad_sig_00000001",
                    timestamp: now as u64,
                    signature_b64: &URL_SAFE_NO_PAD.encode(bad_sig.to_bytes()),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, RegistryError::Forbidden(_)));

        // Attested device proving possession of its active key can confirm.
        let good_nonce = "nonce_good_oob_0000001";
        let good_payload = canonical_oob_confirm_payload(&norm2, good_nonce, now as u64);
        let good_sig: Signature = sk.sign(&good_payload);
        let confirmed2 = reg
            .confirm_oob(
                &pending2.code,
                OobConfirmer::AttestedDevice {
                    device_id: "dev-lan",
                    key_id: "ak_lan_1",
                    nonce: good_nonce,
                    timestamp: now as u64,
                    signature_b64: &URL_SAFE_NO_PAD.encode(good_sig.to_bytes()),
                },
                now,
            )
            .unwrap();
        assert!(confirmed2.confirmed);

        // Replaying the same confirmation signature nonce is rejected.
        let replay = reg
            .confirm_oob(
                &pending2.code,
                OobConfirmer::AttestedDevice {
                    device_id: "dev-lan",
                    key_id: "ak_lan_1",
                    nonce: good_nonce,
                    timestamp: now as u64,
                    signature_b64: &URL_SAFE_NO_PAD.encode(good_sig.to_bytes()),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(replay, RegistryError::Forbidden(_)));

        // Relayed nonce consumption enforces freshness and single-use replay
        // protection across the full relay claim skew window.
        let skew = crate::relay::CLAIM_MAX_SKEW_SECS as i64;
        let max_forward_issued_at = now + skew;
        assert!(reg
            .consume_relayed_nonce(
                "peer:dev-1",
                "relay_nonce_0123456789",
                max_forward_issued_at,
                now,
            )
            .is_ok());
        assert!(matches!(
            reg.consume_relayed_nonce(
                "peer:dev-1",
                "relay_nonce_0123456789",
                max_forward_issued_at,
                now + 121,
            ),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));
        assert!(matches!(
            reg.consume_relayed_nonce(
                "peer:dev-1",
                "relay_nonce_0123456789",
                max_forward_issued_at,
                now + skew * 2,
            ),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));
        // Past the retention boundary, the claim itself is outside freshness.
        assert!(matches!(
            reg.consume_relayed_nonce(
                "peer:dev-1",
                "relay_nonce_0123456789",
                max_forward_issued_at,
                now + skew * 2 + 1,
            ),
            Err(ApprovalVerifyError::SignatureInvalid(_))
        ));
    }

    #[test]
    fn revoking_device_immediately_invalidates_its_approval_keys() {
        let reg = ApprovalKeyRegistry::new_ephemeral();
        let now = 1_700_000_000;
        let (sk, spki) = test_signing_key(17);
        reg.register_local("dev-rev", "ak_rev_1", &spki, now)
            .unwrap();

        reg.revoke_device("dev-rev");

        let binding = sample_binding();
        let nonce = "nonce_dddddddddddddddd";
        let payload = binding.canonical_client_payload(nonce, now as u64);
        let sig: Signature = sk.sign(&payload);
        let err = reg
            .verify_approval_signature(&VerifyApprovalInput {
                device_id: "dev-rev",
                key_id: "ak_rev_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &URL_SAFE_NO_PAD.encode(sig.to_bytes()),
                binding: &binding,
                now,
            })
            .unwrap_err();
        assert!(matches!(err, ApprovalVerifyError::AttestationRequired(_)));
    }

    #[tokio::test]
    async fn pending_oob_routes_follow_the_live_set_without_exposing_codes() {
        use futures::{Stream, StreamExt as _};
        use tower::ServiceExt as _;

        async fn frame(
            stream: &mut (impl Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
        ) -> serde_json::Value {
            let bytes = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
                .await
                .expect("snapshot timed out")
                .expect("stream closed")
                .unwrap();
            let payload = std::str::from_utf8(&bytes).unwrap();
            serde_json::from_str(payload.strip_prefix("data: ").unwrap().trim_end()).unwrap()
        }

        let state = GatewayState::for_tests();
        let pair = |label: &str| {
            let secret = state
                .mint_pairing(crate::pairing::PairingIntent {
                    minter: crate::pairing::Minter::PairedDevice,
                    ..crate::pairing::PairingIntent::labelled(label)
                })
                .unwrap()
                .secret;
            let crate::server::PairingOutcome::Paired(crate::server::PairedDevice {
                credential: cred,
                ..
            }) = state
                .redeem_pairing(&secret, crate::pairing::PairingChannel::Public, None, None)
                .unwrap()
            else {
                panic!("expected a paired device");
            };
            let id = state
                .paired_devices()
                .devices
                .into_iter()
                .find(|dev| dev.label == label)
                .unwrap()
                .id;
            (id, format!("{}={cred}", state.device_cookie_name()))
        };
        let (viewer, viewer_cookie) = pair("Test tablet");
        let (waiting, waiting_cookie) = pair("Test laptop");
        let route_with_body =
            |cookie: Option<&str>, method: &str, suffix: &str, body: Option<serde_json::Value>| {
                let mut request = axum::extract::Request::builder()
                    .method(method)
                    .uri(format!("/~/api/v1/auth/approval-keys/oob/{suffix}"));
                request = match cookie {
                    Some(cookie) => request.header(header::COOKIE, cookie),
                    None => request.header(auth::HEADER_LOCAL_TOKEN, state.local_token()),
                };
                let body = body.map_or_else(axum::body::Body::empty, |json| {
                    axum::body::Body::from(json.to_string())
                });
                crate::server::gateway_router(state.clone()).oneshot(
                    request
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(body)
                        .unwrap(),
                )
            };
        let route = |cookie, method, suffix| route_with_body(cookie, method, suffix, None);
        for path in ["pending", "pending/events"] {
            assert_eq!(
                route(Some("invalid"), "GET", path).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }

        let (_, public_key_spki) = test_signing_key(23);
        let request = |device: &str, now| {
            state
                .approval_keys()
                .request_oob_confirmation(
                    device,
                    &OobRequestBody {
                        approval_key_id: "ak_pending".into(),
                        public_key_spki: public_key_spki.clone(),
                        defer_listing: false,
                    },
                    now,
                )
                .unwrap()
        };
        let snapshot = |cookie| route(Some(cookie), "GET", "pending");
        let subscribe = |cookie| route(Some(cookie), "GET", "pending/events");
        let now = now_secs();
        request(&viewer, now);
        let first = request(&waiting, now);
        let expected = serde_json::json!([{
            "device_id": waiting, "device_label": "Test laptop", "expires_in_mins": OOB_TTL_SECS / SECONDS_PER_MINUTE,
        }]);
        for _ in 0..2 {
            let response = snapshot(&viewer_cookie).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                expected
            );
        }
        for path in ["pending", "pending/events"] {
            assert_eq!(
                route(None, "GET", path).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        let response = subscribe(&viewer_cookie).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        assert_eq!(frame(&mut stream).await, expected);

        state
            .record(|directory| directory.name_device(&waiting, Some("Test travel laptop")))
            .unwrap()
            .unwrap();
        let mut renamed = expected;
        renamed[0]["device_label"] = serde_json::json!("Test travel laptop");
        assert_eq!(frame(&mut stream).await, renamed);

        state
            .approval_keys()
            .confirm_oob(&first.code, OobConfirmer::LocalProcess, now_secs())
            .unwrap();
        let empty = serde_json::json!([]);
        assert_eq!(frame(&mut stream).await, empty);
        let confirmed_path = format!("request/{}", first.confirmation_id);
        assert_eq!(
            route(Some(&waiting_cookie), "DELETE", &confirmed_path)
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            route(Some(&viewer_cookie), "DELETE", &confirmed_path)
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let mut reconnected = subscribe(&viewer_cookie)
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        assert_eq!(frame(&mut reconnected).await, empty);
        drop(reconnected);

        let response = route_with_body(Some(&waiting_cookie), "POST", "request", Some(serde_json::json!({
            "approval_key_id": "ak_pending", "public_key_spki": public_key_spki, "defer_listing": true,
        }))).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let staged: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(staged["listing_deferred"], true);
        let cancel_path = format!("request/{}", staged["confirmation_id"].as_str().unwrap());
        assert_eq!(
            route(Some(&viewer_cookie), "PUT", &cancel_path)
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let mut late = subscribe(&viewer_cookie)
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        assert_eq!(frame(&mut late).await, empty);
        drop(late);
        assert_eq!(
            route(Some(&waiting_cookie), "PUT", &cancel_path)
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(frame(&mut stream).await[0]["device_id"], waiting);
        assert_eq!(
            route(Some(&viewer_cookie), "DELETE", &cancel_path)
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            route(Some(&waiting_cookie), "DELETE", &cancel_path)
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(frame(&mut stream).await, empty);
        assert_eq!(
            route(Some(&waiting_cookie), "PUT", &cancel_path)
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert!(state
            .approval_keys()
            .confirm_oob(
                staged["code"].as_str().unwrap(),
                OobConfirmer::LocalProcess,
                now_secs()
            )
            .is_err());

        let expires_at = now_secs() + 2;
        request(&waiting, expires_at - OOB_TTL_SECS);
        assert_eq!(frame(&mut stream).await[0]["expires_in_mins"], 1);
        assert_eq!(frame(&mut stream).await, empty);

        request(&waiting, now_secs());
        assert_eq!(frame(&mut stream).await[0]["device_id"], waiting);
        assert!(state.revoke_device(&waiting).unwrap());
        assert_eq!(frame(&mut stream).await, empty);
        assert!(state.revoke_device(&viewer).unwrap());
        let end = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
            .await
            .unwrap();
        assert!(
            matches!(end, Some(Err(_))),
            "a revoked viewer's stream is cut"
        );
    }

    #[tokio::test]
    async fn http_register_local_refuses_cookie_only_and_clears_on_gateway_revoke() {
        use tower::ServiceExt as _;

        let state = GatewayState::for_tests();
        let secret = state
            .mint_pairing(crate::pairing::PairingIntent::labelled("MacBook"))
            .unwrap()
            .secret;
        let crate::server::PairingOutcome::Paired(crate::server::PairedDevice {
            credential: cred,
            ..
        }) = state
            .redeem_pairing(&secret, crate::pairing::PairingChannel::Public, None, None)
            .unwrap()
        else {
            panic!("expected PairingOutcome::Paired");
        };
        let device_id = state.paired_devices().devices[0].id.clone();
        let (sk, spki) = test_signing_key(23);
        let payload_json = serde_json::json!({
            "device_id": device_id,
            "approval_key_id": "ak_http_1",
            "public_key_spki": spki,
        })
        .to_string();

        // Cookie-only caller is refused with 403.
        let cookie_req = axum::extract::Request::builder()
            .method("POST")
            .uri("/~/api/v1/auth/approval-keys/register-local")
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                header::COOKIE,
                format!("{}={cred}", state.device_cookie_name()),
            )
            .body(axum::body::Body::from(payload_json.clone()))
            .unwrap();
        let cookie_resp = crate::server::gateway_router(state.clone())
            .oneshot(cookie_req)
            .await
            .unwrap();
        assert_eq!(cookie_resp.status(), StatusCode::FORBIDDEN);

        // Local-token caller succeeds.
        let local_req = axum::extract::Request::builder()
            .method("POST")
            .uri("/~/api/v1/auth/approval-keys/register-local")
            .header(header::CONTENT_TYPE, "application/json")
            .header(auth::HEADER_LOCAL_TOKEN, state.local_token())
            .body(axum::body::Body::from(payload_json))
            .unwrap();
        let local_resp = crate::server::gateway_router(state.clone())
            .oneshot(local_req)
            .await
            .unwrap();
        assert_eq!(local_resp.status(), StatusCode::OK);

        // Revoking the device via GatewayState immediately invalidates its approval keys.
        assert!(state.revoke_device(&device_id).unwrap());
        let binding = sample_binding();
        let now = now_secs();
        let nonce = "nonce_eeeeeeeeeeeeeeee";
        let sig: Signature = sk.sign(&binding.canonical_client_payload(nonce, now as u64));
        let err = state
            .approval_keys()
            .verify_approval_signature(&VerifyApprovalInput {
                device_id: &device_id,
                key_id: "ak_http_1",
                nonce,
                timestamp: now as u64,
                signature_b64: &URL_SAFE_NO_PAD.encode(sig.to_bytes()),
                binding: &binding,
                now,
            })
            .unwrap_err();
        assert!(matches!(err, ApprovalVerifyError::AttestationRequired(_)));

        let att_resp = RegistryError::AttestationRequired("re-attest".into()).into_response();
        assert_eq!(att_resp.status(), StatusCode::FORBIDDEN);
        let att_bytes = axum::body::to_bytes(att_resp.into_body(), 1024)
            .await
            .unwrap();
        let att_json: serde_json::Value = serde_json::from_slice(&att_bytes).unwrap();
        assert_eq!(att_json["reason"], REASON_APPROVAL_ATTESTATION_REQUIRED);
    }

    #[test]
    fn webauthn_credentials_are_scoped_by_rp_id_and_replaced_only_after_oob() {
        let reg = ApprovalKeyRegistry::new_ephemeral();
        let now = 1_700_000_000;
        let (sk_a1, _) = test_signing_key(21);
        let (sk_b1, _) = test_signing_key(22);
        let (sk_a2, _) = test_signing_key(23);
        let (_, ephemeral_spki) = test_signing_key(24);
        let cred_a1 = b"cred-host-a-1";
        let cred_b1 = b"cred-host-b-1";
        let cred_a2 = b"cred-host-a-2";

        let enroll = |rp_id: &str,
                      origin: &str,
                      cred_id: &[u8],
                      sk: &p256::ecdsa::SigningKey,
                      replace: bool| {
            let opts = reg
                .begin_webauthn_enrollment("dev-1", "iPhone", rp_id, origin, replace, now)
                .unwrap();
            let (_, cd_b64) = build_client_data("webauthn.create", &opts.challenge, origin);
            let att = build_attestation_object(rp_id, 0x45, cred_id, sk.verifying_key());
            let staged = reg
                .finish_webauthn_enrollment(
                    "dev-1",
                    &WebAuthnEnrollFinishRequest {
                        challenge_id: opts.challenge_id,
                        credential_id: URL_SAFE_NO_PAD.encode(cred_id),
                        client_data_json: cd_b64,
                        attestation_object: att,
                        approval_key_id: None,
                        approval_public_key_spki: None,
                        defer_listing: false,
                        pairing_grant_signature: None,
                    },
                    now,
                )
                .unwrap();
            (opts.exclude_credentials, staged.pending_oob.unwrap())
        };

        let (_, oob_a1) = enroll("lan.local", "https://lan.local", cred_a1, &sk_a1, false);
        reg.confirm_oob(&oob_a1.code, OobConfirmer::LocalProcess, now)
            .unwrap();

        let status_a = reg.status("dev-1", Some("lan.local"), now);
        assert!(status_a.enrolled);
        assert_eq!(
            status_a.credential_ids,
            vec![URL_SAFE_NO_PAD.encode(cred_a1)]
        );

        let status_b = reg.status("dev-1", Some("tail.ts.net"), now);
        assert!(!status_b.enrolled);
        assert!(status_b.credential_ids.is_empty());

        assert!(matches!(
            reg.begin_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertOptionsRequest {
                    approval_key_id: "ak_b_1".into(),
                    public_key_spki: ephemeral_spki.clone(),
                },
                "tail.ts.net",
                "https://tail.ts.net",
                now,
            ),
            Err(RegistryError::Conflict(_))
        ));

        let (exclude_b, oob_b1) =
            enroll("tail.ts.net", "https://tail.ts.net", cred_b1, &sk_b1, false);
        assert!(exclude_b.is_empty());
        reg.confirm_oob(&oob_b1.code, OobConfirmer::LocalProcess, now)
            .unwrap();

        let assert_a = reg
            .begin_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertOptionsRequest {
                    approval_key_id: "ak_a_1".into(),
                    public_key_spki: ephemeral_spki.clone(),
                },
                "lan.local",
                "https://lan.local",
                now,
            )
            .unwrap();
        assert_eq!(
            assert_a.allow_credentials,
            vec![URL_SAFE_NO_PAD.encode(cred_a1)]
        );

        // Cross-rp_id credential cannot satisfy an assertion challenge for lan.local.
        let (cd_bytes, cd_b64) =
            build_client_data("webauthn.get", &assert_a.challenge, "https://lan.local");
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(&Sha256::digest(b"lan.local"));
        auth_data.push(0x05);
        auth_data.extend_from_slice(&1u32.to_be_bytes());
        let cd_hash = Sha256::digest(&cd_bytes);
        let mut to_sign = auth_data.clone();
        to_sign.extend_from_slice(&cd_hash);
        let sig_b: Signature = sk_b1.sign(&to_sign);
        let cross_err = reg
            .finish_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertFinishRequest {
                    challenge_id: assert_a.challenge_id,
                    credential_id: URL_SAFE_NO_PAD.encode(cred_b1),
                    client_data_json: cd_b64,
                    authenticator_data: URL_SAFE_NO_PAD.encode(&auth_data),
                    signature: URL_SAFE_NO_PAD.encode(sig_b.to_der().as_bytes()),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(cross_err, RegistryError::Forbidden(_)));

        // Re-enrolling on lan.local with replace=true clears exclude_credentials,
        // mints a distinct user_id, and leaves stored credentials untouched until OOB.
        let opts_a2_preview = reg
            .begin_webauthn_enrollment(
                "dev-1",
                "iPhone",
                "lan.local",
                "https://lan.local",
                true,
                now,
            )
            .unwrap();
        let opts_a2_other = reg
            .begin_webauthn_enrollment(
                "dev-1",
                "iPhone",
                "lan.local",
                "https://lan.local",
                true,
                now,
            )
            .unwrap();
        assert_ne!(opts_a2_preview.user_id, opts_a2_other.user_id);

        let (exclude_replace, oob_a2) =
            enroll("lan.local", "https://lan.local", cred_a2, &sk_a2, true);
        assert!(exclude_replace.is_empty());
        assert_eq!(
            reg.status("dev-1", Some("lan.local"), now).credential_ids,
            vec![URL_SAFE_NO_PAD.encode(cred_a1)]
        );

        reg.confirm_oob(&oob_a2.code, OobConfirmer::LocalProcess, now)
            .unwrap();
        assert_eq!(
            reg.status("dev-1", Some("lan.local"), now).credential_ids,
            vec![URL_SAFE_NO_PAD.encode(cred_a2)]
        );
        assert_eq!(
            reg.status("dev-1", Some("tail.ts.net"), now).credential_ids,
            vec![URL_SAFE_NO_PAD.encode(cred_b1)]
        );

        // Concurrent ordinary enrollments (replace=false) preserve both credentials
        // instead of silently dropping the first one.
        let (sk_b2, _) = test_signing_key(25);
        let cred_b2 = b"cred-host-b-2";
        let (_, oob_b2) = enroll("tail.ts.net", "https://tail.ts.net", cred_b2, &sk_b2, false);
        reg.confirm_oob(&oob_b2.code, OobConfirmer::LocalProcess, now)
            .unwrap();
        assert_eq!(
            reg.status("dev-1", Some("tail.ts.net"), now).credential_ids,
            vec![
                URL_SAFE_NO_PAD.encode(cred_b1),
                URL_SAFE_NO_PAD.encode(cred_b2),
            ]
        );
    }

    #[test]
    fn assertion_finish_rejects_credential_replaced_before_commit_and_scopes_sign_count() {
        let dir = tempfile::tempdir().unwrap();
        let storage_path = dir.path().join("approval-webauthn.json");
        let reg = ApprovalKeyRegistry::with_storage(storage_path.clone(), BTreeMap::new());
        let now = 1_700_000_000;
        let (sk_old, _) = test_signing_key(31);
        let (sk_other_rp, _) = test_signing_key(32);
        let (sk_new, _) = test_signing_key(33);
        let (_, ephemeral_spki) = test_signing_key(34);
        let shared_cred_id = b"shared-cred-id";
        let new_cred_id = b"replaced-cred-id";

        let enroll_and_confirm = |rp_id: &str,
                                  origin: &str,
                                  cred_id: &[u8],
                                  sk: &p256::ecdsa::SigningKey,
                                  replace: bool| {
            let opts = reg
                .begin_webauthn_enrollment("dev-1", "iPhone", rp_id, origin, replace, now)
                .unwrap();
            let (_, cd_b64) = build_client_data("webauthn.create", &opts.challenge, origin);
            let att = build_attestation_object(rp_id, 0x45, cred_id, sk.verifying_key());
            let staged = reg
                .finish_webauthn_enrollment(
                    "dev-1",
                    &WebAuthnEnrollFinishRequest {
                        challenge_id: opts.challenge_id,
                        credential_id: URL_SAFE_NO_PAD.encode(cred_id),
                        client_data_json: cd_b64,
                        attestation_object: att,
                        approval_key_id: None,
                        approval_public_key_spki: None,
                        defer_listing: false,
                        pairing_grant_signature: None,
                    },
                    now,
                )
                .unwrap();
            reg.confirm_oob(
                &staged.pending_oob.unwrap().code,
                OobConfirmer::LocalProcess,
                now,
            )
            .unwrap();
        };

        enroll_and_confirm(
            "host-a.test",
            "https://host-a.test",
            shared_cred_id,
            &sk_old,
            false,
        );
        enroll_and_confirm(
            "host-b.test",
            "https://host-b.test",
            shared_cred_id,
            &sk_other_rp,
            false,
        );

        // Asserting on host-b.test updates only host-b.test's sign_count.
        let assert_b = reg
            .begin_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertOptionsRequest {
                    approval_key_id: "ak_host_b".into(),
                    public_key_spki: ephemeral_spki.clone(),
                },
                "host-b.test",
                "https://host-b.test",
                now,
            )
            .unwrap();
        let (cd_b_bytes, cd_b_b64) =
            build_client_data("webauthn.get", &assert_b.challenge, "https://host-b.test");
        let mut auth_b = Vec::new();
        auth_b.extend_from_slice(&Sha256::digest(b"host-b.test"));
        auth_b.push(0x05);
        auth_b.extend_from_slice(&7u32.to_be_bytes());
        let mut to_sign_b = auth_b.clone();
        to_sign_b.extend_from_slice(&Sha256::digest(&cd_b_bytes));
        let sig_b: Signature = sk_other_rp.sign(&to_sign_b);
        reg.finish_webauthn_assertion(
            "dev-1",
            &WebAuthnAssertFinishRequest {
                challenge_id: assert_b.challenge_id,
                credential_id: URL_SAFE_NO_PAD.encode(shared_cred_id),
                client_data_json: cd_b_b64,
                authenticator_data: URL_SAFE_NO_PAD.encode(&auth_b),
                signature: URL_SAFE_NO_PAD.encode(sig_b.to_der().as_bytes()),
            },
            now,
        )
        .unwrap();

        {
            let guard = reg.inner.lock().unwrap();
            let creds = guard.webauthn_credentials.get("dev-1").unwrap();
            let a = creds.iter().find(|c| c.rp_id == "host-a.test").unwrap();
            let b = creds.iter().find(|c| c.rp_id == "host-b.test").unwrap();
            assert_eq!(a.sign_count, 1);
            assert_eq!(b.sign_count, 7);
        }

        // Start an assertion for host-a.test, then replace host-a.test before finish.
        let assert_a = reg
            .begin_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertOptionsRequest {
                    approval_key_id: "ak_host_a_stale".into(),
                    public_key_spki: ephemeral_spki.clone(),
                },
                "host-a.test",
                "https://host-a.test",
                now,
            )
            .unwrap();
        enroll_and_confirm(
            "host-a.test",
            "https://host-a.test",
            new_cred_id,
            &sk_new,
            true,
        );

        let (cd_a_bytes, cd_a_b64) =
            build_client_data("webauthn.get", &assert_a.challenge, "https://host-a.test");
        let mut auth_a = Vec::new();
        auth_a.extend_from_slice(&Sha256::digest(b"host-a.test"));
        auth_a.push(0x05);
        auth_a.extend_from_slice(&2u32.to_be_bytes());
        let mut to_sign_a = auth_a.clone();
        to_sign_a.extend_from_slice(&Sha256::digest(&cd_a_bytes));
        let sig_a: Signature = sk_old.sign(&to_sign_a);
        let err = reg
            .finish_webauthn_assertion(
                "dev-1",
                &WebAuthnAssertFinishRequest {
                    challenge_id: assert_a.challenge_id,
                    credential_id: URL_SAFE_NO_PAD.encode(shared_cred_id),
                    client_data_json: cd_a_b64,
                    authenticator_data: URL_SAFE_NO_PAD.encode(&auth_a),
                    signature: URL_SAFE_NO_PAD.encode(sig_a.to_der().as_bytes()),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, RegistryError::Forbidden(_)));

        // Rotating the public key for the same credential_id before commit
        // must fail closed without advancing sign_count or issuing a key.
        let (sk_rotated, _) = test_signing_key(35);
        let (ephemeral_sk, _) = test_signing_key(36);
        let retired_pk_b64 =
            URL_SAFE_NO_PAD.encode(sk_new.verifying_key().to_encoded_point(false).as_bytes());
        enroll_and_confirm(
            "host-a.test",
            "https://host-a.test",
            new_cred_id,
            &sk_rotated,
            false,
        );
        let rotated_err = reg
            .commit_verified_webauthn_assertion(
                VerifiedWebAuthnAssertion {
                    device_id: "dev-1",
                    credential_id_b64: &URL_SAFE_NO_PAD.encode(new_cred_id),
                    rp_id: "host-a.test",
                    public_key_sec1_b64: &retired_pk_b64,
                    sign_count: 9,
                    approval_key_id: "ak_rotated_stale",
                    ephemeral_vk: *ephemeral_sk.verifying_key(),
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(rotated_err, RegistryError::Forbidden(_)));
        {
            let guard = reg.inner.lock().unwrap();
            assert!(!guard
                .keys
                .contains_key(&("dev-1".to_string(), "ak_rotated_stale".to_string())));
            let a = guard
                .webauthn_credentials
                .get("dev-1")
                .unwrap()
                .iter()
                .find(|c| c.rp_id == "host-a.test")
                .unwrap();
            assert_eq!(a.sign_count, 1);
        }

        // Reload from disk and confirm the replacement persisted cleanly.
        let reloaded = ApprovalKeyRegistry::with_storage(storage_path, BTreeMap::new());
        assert_eq!(
            reloaded
                .status("dev-1", Some("host-a.test"), now)
                .credential_ids,
            vec![URL_SAFE_NO_PAD.encode(new_cred_id)]
        );
        assert_eq!(
            reloaded
                .status("dev-1", Some("host-b.test"), now)
                .credential_ids,
            vec![URL_SAFE_NO_PAD.encode(shared_cred_id)]
        );
    }

    #[test]
    fn extract_request_rp_id_checks_origin_host_and_http2_uri_authority() {
        let relative_uri: Uri = "/~/api/v1/auth/approval-keys/status".parse().unwrap();
        let h2_uri: Uri = "https://Phone-Host.TS.Net:3443/~/api/v1/auth/approval-keys/status"
            .parse()
            .unwrap();
        let ipv6_uri: Uri = "https://[::1]:8443/~/api/v1/auth/approval-keys/status"
            .parse()
            .unwrap();

        // HTTP/2 same-origin GET carries :authority in the URI and no Origin or Host header.
        assert_eq!(
            extract_request_rp_id(&HeaderMap::new(), &h2_uri).as_deref(),
            Some("phone-host.ts.net")
        );
        assert_eq!(
            extract_request_rp_id(&HeaderMap::new(), &ipv6_uri).as_deref(),
            Some("::1")
        );

        // Host header takes precedence over URI authority when both are present.
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "My-Mac.TS.Net:3443".parse().unwrap());
        assert_eq!(
            extract_request_rp_id(&headers, &h2_uri).as_deref(),
            Some("my-mac.ts.net")
        );

        // Origin header takes precedence over Host and URI authority.
        headers.insert(
            header::ORIGIN,
            "https://Other.Example.Com:8443".parse().unwrap(),
        );
        assert_eq!(
            extract_request_rp_id(&headers, &h2_uri).as_deref(),
            Some("other.example.com")
        );

        assert_eq!(
            extract_request_rp_id(&HeaderMap::new(), &relative_uri),
            None
        );
    }
}
