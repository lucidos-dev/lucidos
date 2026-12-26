//! Approval setup at pairing: the pairing grant, from a signed mint to a
//! grant-backed passkey enrollment (ADR 0883, ADR 0647, ADR 0615).

use super::tests::{build_attestation_object, build_client_data, test_signing_key};
use super::*;
use crate::pairing::{Minter, PairingAnswer, PairingChannel, PairingIntent};
use crate::server::{ApprovalSetupKey, PairedDevice, PairingOutcome};
use lucidos_gateway_stamp::owner_approval::{
    body_sha256_hex, OwnerApprovalCardKind, PAIRING_MINT_DECISION,
};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::SigningKey;
use tower::ServiceExt as _;

const NOW: i64 = 1_700_000_000;
const ORIGIN: &str = "http://localhost:3000";
const RP_ID: &str = "localhost";
const UV: u8 = 0x45;
const NO_UV: u8 = 0x41;
const MINTER_ID: &str = "device-1";
const MINTER_COOKIE_VALUE: &str = "cred-phone";
const PHONE_QUERY: &str = "label=Test%20phone";

struct SessionKey {
    id: String,
    signer: SigningKey,
    spki: String,
}

impl SessionKey {
    fn new(seed: u8, id: &str) -> Self {
        let (signer, spki) = test_signing_key(seed);
        Self {
            id: id.into(),
            signer,
            spki,
        }
    }

    fn offer(&self) -> ApprovalSetupKey {
        ApprovalSetupKey {
            approval_key_id: self.id.clone(),
            public_key_spki: self.spki.clone(),
        }
    }

    fn sign(&self, payload: &[u8]) -> String {
        let signature: Signature = self.signer.sign(payload);
        URL_SAFE_NO_PAD.encode(signature.to_bytes())
    }
}

fn holds_grant(reg: &ApprovalKeyRegistry, device_id: &str) -> bool {
    reg.inner
        .lock()
        .unwrap()
        .pairing_grants
        .contains_key(device_id)
}

/// A finished passkey ceremony for `device_id` that offers `key` as its
/// session key, plus the challenge the gateway issued.
fn ceremony(
    reg: &ApprovalKeyRegistry,
    device_id: &str,
    key: &SessionKey,
    cred_id: &[u8],
    flags: u8,
    now: i64,
) -> (WebAuthnEnrollFinishRequest, String) {
    let opts = reg
        .begin_webauthn_enrollment(device_id, "Phone", RP_ID, ORIGIN, false, now)
        .unwrap();
    let (_, client_data_json) = build_client_data("webauthn.create", &opts.challenge, ORIGIN);
    let (passkey, _) = test_signing_key(41);
    let request = WebAuthnEnrollFinishRequest {
        challenge_id: opts.challenge_id,
        credential_id: URL_SAFE_NO_PAD.encode(cred_id),
        client_data_json,
        attestation_object: build_attestation_object(
            RP_ID,
            flags,
            cred_id,
            passkey.verifying_key(),
        ),
        approval_key_id: Some(key.id.clone()),
        approval_public_key_spki: Some(key.spki.clone()),
        defer_listing: false,
        pairing_grant_signature: None,
    };
    (request, opts.challenge)
}

fn proof(signer: &SessionKey, challenge: &str, cred_id: &[u8]) -> Option<String> {
    Some(signer.sign(&canonical_pairing_setup_payload(
        challenge,
        &URL_SAFE_NO_PAD.encode(cred_id),
    )))
}

/// Enroll on `device_id` with a proof from `signer`. `true` when it
/// committed, `false` when it fell back to OOB staging.
fn enroll(
    reg: &ApprovalKeyRegistry,
    device_id: &str,
    key: &SessionKey,
    signer: Option<&SessionKey>,
    cred_id: &[u8],
    now: i64,
) -> bool {
    let (mut request, challenge) = ceremony(reg, device_id, key, cred_id, UV, now);
    request.pairing_grant_signature = signer.and_then(|s| proof(s, &challenge, cred_id));
    let result = reg
        .finish_webauthn_enrollment(device_id, &request, now)
        .unwrap();
    assert_eq!(result.enrolled, result.pending_oob.is_none());
    result.enrolled
}

#[test]
fn a_grant_backed_enrollment_commits_the_passkey_and_the_session_key() {
    let reg = ApprovalKeyRegistry::new_ephemeral();
    let key = SessionKey::new(11, "ak_phone");
    reg.grant_pairing_setup("dev-a", &key.id, &key.spki, NOW)
        .unwrap();

    let (mut request, challenge) = ceremony(&reg, "dev-a", &key, b"cred-a", UV, NOW);
    request.pairing_grant_signature = proof(&key, &challenge, b"cred-a");
    let result = reg
        .finish_webauthn_enrollment("dev-a", &request, NOW)
        .unwrap();

    assert!(result.enrolled);
    assert!(result.pending_oob.is_none());
    assert_eq!(result.approval_key.unwrap().approval_key_id, key.id);
    assert!(reg.status("dev-a", Some(RP_ID), NOW).enrolled);
    assert_eq!(reg.status("dev-a", None, NOW).active_key_count, 1);
    assert!(!holds_grant(&reg, "dev-a"));
}

#[test]
fn a_grant_is_single_use_bound_to_its_device_and_expires() {
    let reg = ApprovalKeyRegistry::new_ephemeral();
    let key = SessionKey::new(11, "ak_phone");

    reg.grant_pairing_setup("dev-a", &key.id, &key.spki, NOW)
        .unwrap();
    assert!(!enroll(&reg, "dev-b", &key, Some(&key), b"cred-b", NOW));
    assert!(holds_grant(&reg, "dev-a"), "another device spends nothing");

    assert!(enroll(&reg, "dev-a", &key, Some(&key), b"cred-a", NOW));
    assert!(!enroll(&reg, "dev-a", &key, Some(&key), b"cred-a2", NOW));
    assert_eq!(reg.status("dev-a", None, NOW).credential_ids.len(), 1);

    reg.grant_pairing_setup("dev-c", &key.id, &key.spki, NOW)
        .unwrap();
    let expired = NOW + PAIRING_GRANT_TTL_SECS;
    assert!(!enroll(&reg, "dev-c", &key, Some(&key), b"cred-c", expired));
}

#[test]
fn only_a_proof_from_the_bound_private_key_spends_the_grant() {
    let reg = ApprovalKeyRegistry::new_ephemeral();
    let bound = SessionKey::new(11, "ak_phone");
    let other = SessionKey::new(12, "ak_other");
    let renamed = SessionKey::new(11, "ak_renamed");
    reg.grant_pairing_setup("dev-a", &bound.id, &bound.spki, NOW)
        .unwrap();

    assert!(!enroll(&reg, "dev-a", &other, Some(&other), b"cred-1", NOW));
    assert!(!enroll(&reg, "dev-a", &bound, None, b"cred-2", NOW));
    assert!(!enroll(&reg, "dev-a", &bound, Some(&other), b"cred-3", NOW));
    assert!(!enroll(
        &reg,
        "dev-a",
        &renamed,
        Some(&renamed),
        b"cred-4",
        NOW
    ));
    assert!(holds_grant(&reg, "dev-a"));
    assert!(!reg.status("dev-a", None, NOW).enrolled);

    assert!(enroll(&reg, "dev-a", &bound, Some(&bound), b"cred-5", NOW));
}

#[test]
fn a_proof_over_another_challenge_or_credential_spends_nothing() {
    let reg = ApprovalKeyRegistry::new_ephemeral();
    let key = SessionKey::new(11, "ak_phone");
    reg.grant_pairing_setup("dev-a", &key.id, &key.spki, NOW)
        .unwrap();

    let (mut request, challenge) = ceremony(&reg, "dev-a", &key, b"cred-a", UV, NOW);
    request.pairing_grant_signature = proof(&key, &challenge, b"cred-other");
    let result = reg
        .finish_webauthn_enrollment("dev-a", &request, NOW)
        .unwrap();
    assert!(!result.enrolled);

    let (mut request, _) = ceremony(&reg, "dev-a", &key, b"cred-a", UV, NOW);
    request.pairing_grant_signature = proof(&key, "another-challenge", b"cred-a");
    let result = reg
        .finish_webauthn_enrollment("dev-a", &request, NOW)
        .unwrap();
    assert!(!result.enrolled);
    assert!(holds_grant(&reg, "dev-a"));
}

#[test]
fn a_grant_backed_enrollment_keeps_every_webauthn_check() {
    let reg = ApprovalKeyRegistry::new_ephemeral();
    let key = SessionKey::new(11, "ak_phone");
    reg.grant_pairing_setup("dev-a", &key.id, &key.spki, NOW)
        .unwrap();

    let (mut request, challenge) = ceremony(&reg, "dev-a", &key, b"cred-a", NO_UV, NOW);
    request.pairing_grant_signature = proof(&key, &challenge, b"cred-a");
    let err = reg
        .finish_webauthn_enrollment("dev-a", &request, NOW)
        .unwrap_err();
    assert!(matches!(err, RegistryError::Forbidden(_)), "{err:?}");

    let (mut request, challenge) = ceremony(&reg, "dev-a", &key, b"cred-a", UV, NOW);
    let (_, foreign) = build_client_data("webauthn.create", &challenge, "https://evil.example");
    request.client_data_json = foreign;
    request.pairing_grant_signature = proof(&key, &challenge, b"cred-a");
    let err = reg
        .finish_webauthn_enrollment("dev-a", &request, NOW)
        .unwrap_err();
    assert!(matches!(err, RegistryError::Forbidden(_)), "{err:?}");

    assert!(holds_grant(&reg, "dev-a"));
    assert!(!reg.status("dev-a", None, NOW).enrolled);
}

#[test]
fn a_first_passkey_confirmed_by_code_spends_the_grant() {
    let reg = ApprovalKeyRegistry::new_ephemeral();
    let key = SessionKey::new(11, "ak_phone");
    reg.grant_pairing_setup("dev-a", &key.id, &key.spki, NOW)
        .unwrap();

    let other_tab = SessionKey::new(12, "ak_other_tab");
    let (request, _) = ceremony(&reg, "dev-a", &other_tab, b"cred-oob", UV, NOW);
    let code = reg
        .finish_webauthn_enrollment("dev-a", &request, NOW)
        .unwrap()
        .pending_oob
        .expect("enrollment without a proof waits for a code")
        .code;
    reg.confirm_oob(&code, OobConfirmer::LocalProcess, NOW)
        .unwrap();

    assert!(!holds_grant(&reg, "dev-a"));
    assert!(!enroll(&reg, "dev-a", &key, Some(&key), b"cred-grant", NOW));
    assert_eq!(reg.status("dev-a", None, NOW).credential_ids.len(), 1);
}

#[test]
fn revoking_a_device_clears_its_grant() {
    let reg = ApprovalKeyRegistry::new_ephemeral();
    let key = SessionKey::new(11, "ak_phone");
    reg.grant_pairing_setup("dev-a", &key.id, &key.spki, NOW)
        .unwrap();
    reg.revoke_device("dev-a");
    assert!(!holds_grant(&reg, "dev-a"));
    assert!(!enroll(&reg, "dev-a", &key, Some(&key), b"cred-a", NOW));
}

fn seeded_state() -> GatewayState {
    let state = GatewayState::for_tests();
    state
        .seed_device_for_test(auth::PairedDevice {
            id: MINTER_ID.into(),
            label: "My MacBook".into(),
            credential_digest: auth::digest(MINTER_COOKIE_VALUE),
            paired_at: "2020-01-01T00:00:00Z".into(),
            last_seen_at: None,
        })
        .unwrap();
    state
}

fn cookie_for(state: &GatewayState, credential: &str) -> String {
    format!("{}={credential}", state.device_cookie_name())
}

/// A live attested approval key on the minting device.
fn attested_minter_key(state: &GatewayState) -> SessionKey {
    let key = SessionKey::new(21, "ak_mac");
    state
        .approval_keys()
        .register_local(MINTER_ID, &key.id, &key.spki, now_secs())
        .unwrap();
    key
}

fn mint_signature(
    signer: &SessionKey,
    key_id: &str,
    kind: OwnerApprovalCardKind,
    query: &str,
    nonce: &str,
) -> Vec<(&'static str, String)> {
    let digest = body_sha256_hex(query.as_bytes());
    let binding = OwnerApprovalBinding {
        card_kind: kind,
        thread_id: "",
        card_or_request_id: &digest,
        decision: PAIRING_MINT_DECISION,
        persist_scope: "",
        always_deny: false,
    };
    let timestamp = now_secs() as u64;
    vec![
        (HEADER_APPROVAL_KEY_ID, key_id.to_string()),
        (HEADER_APPROVAL_NONCE, nonce.to_string()),
        (HEADER_APPROVAL_TIMESTAMP, timestamp.to_string()),
        (
            HEADER_APPROVAL_SIGNATURE,
            signer.sign(&binding.canonical_client_payload(nonce, timestamp)),
        ),
    ]
}

fn signed_by(key: &SessionKey, query: &str, nonce: &str) -> Vec<(&'static str, String)> {
    mint_signature(
        key,
        &key.id,
        OwnerApprovalCardKind::PairingMint,
        query,
        nonce,
    )
}

async fn call(
    state: &GatewayState,
    path: &str,
    cookie: Option<&str>,
    headers: &[(&'static str, String)],
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = axum::extract::Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    builder = match cookie {
        Some(cookie) => builder.header(header::COOKIE, cookie),
        None => builder.header(auth::HEADER_LOCAL_TOKEN, state.local_token()),
    };
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let response = crate::server::gateway_router(state.clone())
        .oneshot(builder.body(axum::body::Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn mint(
    state: &GatewayState,
    query: &str,
    cookie: Option<&str>,
    headers: &[(&'static str, String)],
) -> (StatusCode, serde_json::Value) {
    let path = format!("/~/api/v1/auth/pairing-code?{query}");
    call(state, &path, cookie, headers, None).await
}

/// Redeem over HTTP as the pairing screen does, offering `key`.
async fn redeem(
    state: &GatewayState,
    secret: &str,
    label: &str,
    key: &SessionKey,
) -> (StatusCode, serde_json::Value) {
    let body = serde_json::json!({
        "code": secret,
        "label": label,
        "approval_key": {
            "approval_key_id": key.id,
            "public_key_spki": key.spki,
        },
    });
    call(state, "/~/api/v1/auth/pair", None, &[], Some(body)).await
}

fn secret_of(minted: &serde_json::Value) -> &str {
    minted["secret"]
        .as_str()
        .expect("the mint returned a secret")
}

fn device_id_of(state: &GatewayState, label: &str) -> String {
    state
        .paired_devices()
        .devices
        .into_iter()
        .find(|d| d.label == label)
        .unwrap()
        .id
}

fn paired(outcome: PairingOutcome) -> PairedDevice {
    match outcome {
        PairingOutcome::Paired(device) => device,
        _ => panic!("the device did not pair"),
    }
}

#[tokio::test]
async fn a_signed_mint_redeemed_by_its_secret_lets_the_new_shell_enroll_without_oob() {
    let state = seeded_state();
    let minter_key = attested_minter_key(&state);
    let headers = signed_by(&minter_key, PHONE_QUERY, "nonce_mint_aaaaaaaaaaaa");
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let (status, minted) = mint(&state, PHONE_QUERY, Some(&cookie), &headers).await;
    assert_eq!(status, StatusCode::OK, "{minted}");

    let phone_key = SessionKey::new(31, "ak_new_phone");
    let (status, reply) = redeem(&state, secret_of(&minted), "Test phone", &phone_key).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["approval_setup"], true);

    let phone = device_id_of(&state, "Test phone");
    let reg = state.approval_keys();
    let now = now_secs();
    assert!(enroll(
        reg,
        &phone,
        &phone_key,
        Some(&phone_key),
        b"cred-phone",
        now
    ));
}

#[tokio::test]
async fn renewal_requires_a_local_mint_and_rotates_the_matching_device_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("passkeys.json");
    let state = GatewayState::for_tests().with_approval_storage_for_test(path.clone());
    let key = SessionKey::new(31, "ak_desktop");
    let (_, code) = mint(&state, "", None, &[]).await;
    let (_, first) = redeem(&state, secret_of(&code), "Desktop", &key).await;
    let id = first["device_id"].as_str().unwrap();
    let query = format!("replaces={id}");
    let header = "x-lucidos-renewal-token";
    let proof = [(header, first["renewal_token"].as_str().unwrap().to_owned())];
    let original = state.paired_devices().devices.remove(0);
    let reg = state.approval_keys();
    let now = now_secs();
    let (request, _) = ceremony(reg, id, &key, b"cred-first", UV, now);
    let staged = reg.finish_webauthn_enrollment(id, &request, now).unwrap();
    reg.confirm_oob(
        &staged.pending_oob.unwrap().code,
        OobConfirmer::LocalProcess,
        now,
    )
    .unwrap();
    assert!(reg.has_passkey(id));
    assert!(reg.status(id, None, now).active_key_count > 0);
    let seeded = seeded_state();
    let cookie = cookie_for(&seeded, MINTER_COOKIE_VALUE);
    for (gateway, q, caller, headers) in [
        (
            &state,
            query.as_str(),
            None,
            &[(header, "wrong".to_owned())],
        ),
        (&seeded, query.as_str(), Some(cookie.as_str()), &proof),
        (&seeded, "replaces=unknown", None, &proof),
        (
            &seeded,
            format!("replaces={MINTER_ID}").as_str(),
            None,
            &proof,
        ),
    ] {
        let (status, _) = mint(gateway, q, caller, headers).await;
        assert!(status.is_client_error());
    }
    let renewal = || async {
        let (_, code) = mint(&state, &query, None, &proof).await;
        let secret = secret_of(&code);
        assert_eq!(
            redeem(&state, secret, "Other", &key).await.0,
            StatusCode::ACCEPTED
        );
        let (_, request) = state.pairing_requests().remove(0);
        assert_eq!(request.label, "Renews Desktop");
        state
            .answer_pairing_request(&request.id, PairingAnswer::Allow)
            .unwrap();
        redeem(&state, secret, "Other", &key).await
    };
    let log = state.log_path_for_test();
    let saved_log = log.with_extension("held");
    std::fs::rename(&log, &saved_log).unwrap();
    std::fs::create_dir(&log).unwrap();
    assert!(state.touch_device(id, chrono::Utc::now() + chrono::Duration::days(2)));
    assert!(renewal().await.0.is_server_error());
    std::fs::remove_dir(&log).unwrap();
    std::fs::rename(&saved_log, &log).unwrap();
    assert!(state.directory().sequence > state.replayed_for_test().sequence);
    assert_eq!(
        state.replayed_for_test().devices.devices[0].credential_digest,
        original.credential_digest
    );
    assert!(reg.has_passkey(id));
    assert!(reg.status(id, None, now).active_key_count > 0);
    let load = || {
        ApprovalKeyRegistry::with_storage(path.clone(), state.replayed_for_test().approval_epochs)
    };
    assert!(load().has_passkey(id));

    let saved = path.with_extension("held");
    std::fs::rename(&path, &saved).unwrap();
    std::fs::create_dir(&path).unwrap();
    let (status, second) = renewal().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["device_id"], id);
    assert!(!reg.has_passkey(id));
    assert_eq!(reg.status(id, None, now).active_key_count, 0);
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&saved, &path).unwrap();
    assert!(!load().has_passkey(id));

    let (request, _) = ceremony(reg, id, &key, b"cred-renewed", UV, now);
    let staged = reg.finish_webauthn_enrollment(id, &request, now).unwrap();
    reg.confirm_oob(
        &staged.pending_oob.unwrap().code,
        OobConfirmer::LocalProcess,
        now,
    )
    .unwrap();
    assert!(load().has_passkey(id));
    assert_ne!(second["renewal_token"], first["renewal_token"]);
    let devices = state.paired_devices().devices;
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].label, original.label);
    assert_ne!(devices[0].credential_digest, original.credential_digest);
    assert!(mint(&state, &query, None, &proof).await.0.is_client_error());
    state.revoke_device(id).unwrap();
    let current = [(header, second["renewal_token"].as_str().unwrap().to_owned())];
    assert!(mint(&state, &query, None, &current)
        .await
        .0
        .is_client_error());
}

#[tokio::test]
async fn unsigned_local_and_remote_mints_pair_but_grant_nothing() {
    let phone_key = SessionKey::new(31, "ak_new_phone");

    let unpaired = GatewayState::for_tests();
    let (_, minted) = mint(&unpaired, "label=First", None, &[]).await;
    let (status, reply) = redeem(&unpaired, secret_of(&minted), "First", &phone_key).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["approval_setup"], false,
        "a local mint, no device paired"
    );

    let state = seeded_state();
    let minter_key = attested_minter_key(&state);
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let (_, minted) = mint(&state, "label=Cookie", Some(&cookie), &[]).await;
    let (_, reply) = redeem(&state, secret_of(&minted), "Cookie", &phone_key).await;
    assert_eq!(reply["approval_setup"], false, "an unsigned device mint");

    let signed = signed_by(&minter_key, "label=Local", "nonce_local_aaaaaaaaaaa");
    let (status, minted) = mint(&state, "label=Local", None, &signed).await;
    assert_eq!(status, StatusCode::OK, "{minted}");
    let (status, _) = redeem(&state, secret_of(&minted), "Local", &phone_key).await;
    assert_eq!(status, StatusCode::ACCEPTED, "a local mint waits for Allow");
    let (_, request) = state.pairing_requests().into_iter().next().unwrap();
    assert!(state
        .answer_pairing_request(&request.id, PairingAnswer::Allow)
        .unwrap());
    let (_, reply) = redeem(&state, secret_of(&minted), "Local", &phone_key).await;
    assert_eq!(reply["approval_setup"], false, "a local mint, even signed");

    let secret = state
        .mint_pairing(PairingIntent {
            minter: Minter::RemoteDevice,
            ..PairingIntent::labelled("Remote")
        })
        .unwrap()
        .secret;
    let offer = phone_key.offer();
    let outcome = state
        .redeem_pairing(&secret, PairingChannel::Public, None, Some(&offer))
        .unwrap();
    assert!(!paired(outcome).approval_setup, "a remote-gateway mint");
}

#[tokio::test]
async fn a_forged_wrong_kind_tampered_or_partial_mint_signature_is_refused() {
    let state = seeded_state();
    let minter_key = attested_minter_key(&state);
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let forger = SessionKey::new(22, "ak_forger");
    let wrong_kind = OwnerApprovalCardKind::DiagnosticSend;
    let refusals = [
        (
            "forged",
            PHONE_QUERY,
            mint_signature(
                &forger,
                &minter_key.id,
                OwnerApprovalCardKind::PairingMint,
                PHONE_QUERY,
                "nonce_forged_aaaaaaaaaa",
            ),
        ),
        (
            "wrong kind",
            PHONE_QUERY,
            mint_signature(
                &minter_key,
                &minter_key.id,
                wrong_kind,
                PHONE_QUERY,
                "nonce_kind_aaaaaaaaaaaa",
            ),
        ),
        (
            "tampered query",
            "label=Somebody%20else",
            signed_by(&minter_key, PHONE_QUERY, "nonce_tamper_aaaaaaaaaa"),
        ),
    ];
    for (case, sent_query, headers) in refusals {
        let (status, body) = mint(&state, sent_query, Some(&cookie), &headers).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
        assert_eq!(body["reason"], REASON_APPROVAL_SIGNATURE_INVALID, "{case}");
        assert!(body.get("secret").is_none(), "{case}");
    }

    let mut partial = signed_by(&minter_key, PHONE_QUERY, "nonce_part_aaaaaaaaaaaa");
    partial.pop();
    let (status, body) = mint(&state, PHONE_QUERY, Some(&cookie), &partial).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "partial headers: {body}");
    assert_eq!(body["reason"], REASON_APPROVAL_SIGNATURE_INVALID);
}

#[tokio::test]
async fn a_replayed_mint_signature_is_refused() {
    let state = seeded_state();
    let minter_key = attested_minter_key(&state);
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let good = signed_by(&minter_key, PHONE_QUERY, "nonce_replay_aaaaaaaaaa");
    let (status, _) = mint(&state, PHONE_QUERY, Some(&cookie), &good).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = mint(&state, PHONE_QUERY, Some(&cookie), &good).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["reason"], REASON_APPROVAL_SIGNATURE_INVALID);
}

#[tokio::test]
async fn a_mint_signed_by_a_key_the_gateway_does_not_know_is_refused_not_downgraded() {
    let state = seeded_state();
    let stale = SessionKey::new(23, "ak_before_restart");
    let headers = signed_by(&stale, PHONE_QUERY, "nonce_stale_aaaaaaaaaaa");
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let (status, body) = mint(&state, PHONE_QUERY, Some(&cookie), &headers).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["reason"], REASON_APPROVAL_ATTESTATION_REQUIRED);
    assert!(body.get("secret").is_none());
}

#[tokio::test]
async fn only_a_secret_redemption_of_a_signed_mint_grants() {
    let state = seeded_state();
    let minter_key = attested_minter_key(&state);
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let offer = SessionKey::new(31, "ak_new_phone").offer();
    let lan = PairingChannel::Local {
        source: "192.168.1.20".parse().unwrap(),
    };

    let typed_headers = signed_by(&minter_key, "label=Typed", "nonce_typed_aaaaaaaaaaa");
    let (_, typed) = mint(&state, "label=Typed", Some(&cookie), &typed_headers).await;
    let scan_headers = signed_by(&minter_key, "label=Scanned", "nonce_scan_aaaaaaaaaaaa");
    let (_, scanned) = mint(&state, "label=Scanned", Some(&cookie), &scan_headers).await;

    let code = typed["code"].as_str().unwrap();
    let outcome = state.redeem_pairing(code, lan, None, Some(&offer)).unwrap();
    assert!(
        !paired(outcome).approval_setup,
        "a typed code grants nothing"
    );
    let outcome = state
        .redeem_pairing(secret_of(&scanned), lan, None, Some(&offer))
        .unwrap();
    assert!(paired(outcome).approval_setup);
}

#[tokio::test]
async fn a_signed_secret_redemption_without_a_session_key_grants_nothing() {
    let state = seeded_state();
    let minter_key = attested_minter_key(&state);
    let headers = signed_by(&minter_key, PHONE_QUERY, "nonce_nokey_aaaaaaaaaaa");
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let (_, minted) = mint(&state, PHONE_QUERY, Some(&cookie), &headers).await;
    let outcome = state
        .redeem_pairing(secret_of(&minted), PairingChannel::Public, None, None)
        .unwrap();
    assert!(!paired(outcome).approval_setup);
}

#[tokio::test]
async fn revoking_a_paired_device_through_the_gateway_clears_its_grant() {
    let state = seeded_state();
    let minter_key = attested_minter_key(&state);
    let headers = signed_by(&minter_key, PHONE_QUERY, "nonce_revoke_aaaaaaaaaa");
    let cookie = cookie_for(&state, MINTER_COOKIE_VALUE);
    let (_, minted) = mint(&state, PHONE_QUERY, Some(&cookie), &headers).await;
    let phone_key = SessionKey::new(31, "ak_new_phone");
    let (_, reply) = redeem(&state, secret_of(&minted), "Test phone", &phone_key).await;
    assert_eq!(reply["approval_setup"], true);

    let phone = device_id_of(&state, "Test phone");
    assert!(holds_grant(state.approval_keys(), &phone));
    assert!(state.revoke_device(&phone).unwrap());
    assert!(!holds_grant(state.approval_keys(), &phone));
}

#[tokio::test]
async fn the_host_bootstrap_gives_a_persistent_passkey_that_mints_a_granting_qr() {
    let state = GatewayState::for_tests();
    let browser_key = SessionKey::new(31, "ak_first_browser");
    let cli_secret = state
        .mint_pairing(PairingIntent::labelled("First browser"))
        .unwrap()
        .secret;
    let offer = browser_key.offer();
    let first = paired(
        state
            .redeem_pairing(&cli_secret, PairingChannel::Public, None, Some(&offer))
            .unwrap(),
    );
    assert!(!first.approval_setup, "the CLI's pairing is no owner proof");

    let browser = device_id_of(&state, "First browser");
    let reg = state.approval_keys();
    let now = now_secs();
    let (request, _) = ceremony(reg, &browser, &browser_key, b"cred-first", UV, now);
    let staged = reg
        .finish_webauthn_enrollment(&browser, &request, now)
        .unwrap();
    let code = staged
        .pending_oob
        .expect("enrollment waits for a host code")
        .code;
    reg.confirm_oob(&code, OobConfirmer::LocalProcess, now)
        .unwrap();

    let next_session = SessionKey::new(32, "ak_next_session");
    let assertion = reg.begin_webauthn_assertion(
        &browser,
        &WebAuthnAssertOptionsRequest {
            approval_key_id: next_session.id.clone(),
            public_key_spki: next_session.spki.clone(),
        },
        RP_ID,
        ORIGIN,
        now,
    );
    assert!(
        assertion.is_ok(),
        "the passkey outlives the session: {assertion:?}"
    );

    let cookie = cookie_for(&state, &first.credential);
    let headers = signed_by(&browser_key, PHONE_QUERY, "nonce_boot_aaaaaaaaaaaa");
    let (status, minted) = mint(&state, PHONE_QUERY, Some(&cookie), &headers).await;
    assert_eq!(status, StatusCode::OK, "{minted}");
    let phone_key = SessionKey::new(33, "ak_new_phone");
    let (_, reply) = redeem(&state, secret_of(&minted), "Test phone", &phone_key).await;
    assert_eq!(reply["approval_setup"], true);
}
