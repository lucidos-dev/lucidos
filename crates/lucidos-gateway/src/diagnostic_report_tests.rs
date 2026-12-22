use super::*;
use crate::server::PairingOutcome;
use axum::{body::Bytes, http::Request};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use lucidos_diagnostic_log::bundle::{Bundle, Missing, Source};
use lucidos_gateway_base::engine_hop::test_engine;
use lucidos_gateway_stamp::owner_approval::{
    HEADER_APPROVAL_KEY_ID, HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE,
    HEADER_APPROVAL_TIMESTAMP, REASON_APPROVAL_SIGNATURE_INVALID,
};
use lucidos_gateway_stamp::{StampKey, HEADER_GATEWAY_STAMP};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::EncodePublicKey;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use tower::ServiceExt;

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

fn register_test_approval_key(state: &GatewayState, device_id: &str) -> (String, SigningKey) {
    let signing_key = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let spki = signing_key
        .verifying_key()
        .to_public_key_der()
        .expect("encode spki");
    let key_id = format!(
        "ak_diag_{}",
        NONCE_SEQ.fetch_add(1, AtomicOrdering::Relaxed)
    );
    state
        .approval_keys()
        .register_local(
            device_id,
            &key_id,
            &STANDARD.encode(spki.as_bytes()),
            chrono::Utc::now().timestamp(),
        )
        .expect("register test approval key");
    (key_id, signing_key)
}

fn sign_export_headers(
    builder: axum::http::request::Builder,
    key_id: &str,
    signing_key: &SigningKey,
    action: DiagnosticExportAction,
    source: &str,
    body: &[u8],
) -> axum::http::request::Builder {
    let nonce = format!(
        "diag_nonce_{:016x}",
        NONCE_SEQ.fetch_add(1, AtomicOrdering::Relaxed)
    );
    let ts = chrono::Utc::now().timestamp() as u64;
    let body_digest = body_sha256_hex(body);
    let binding = OwnerApprovalBinding {
        card_kind: action.card_kind(),
        thread_id: source,
        card_or_request_id: &body_digest,
        decision: action.decision(),
        persist_scope: "",
        always_deny: false,
    };
    let payload = binding.canonical_client_payload(&nonce, ts);
    let sig: Signature = signing_key.sign(&payload);
    builder
        .header(HEADER_APPROVAL_KEY_ID, key_id)
        .header(HEADER_APPROVAL_NONCE, nonce)
        .header(HEADER_APPROVAL_TIMESTAMP, ts.to_string())
        .header(HEADER_APPROVAL_SIGNATURE, STANDARD.encode(sig.to_bytes()))
}

#[tokio::test]
async fn unsigned_mutated_or_replayed_export_requests_are_refused() {
    let _serial = ENABLED_REPORT_TESTS.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    let source = Workspace::gateway_provisioned("broken".into(), "Broken".into(), 17180);
    std::fs::create_dir_all(source.resolve_dir(state.app_data())).unwrap();
    state.register_for_test(source);
    state.register_for_test(Workspace::gateway_provisioned(
        "target".into(),
        "Target".into(),
        17181,
    ));
    let credential = "diagnostic-approval-owner";
    state
        .seed_device_for_test(auth::PairedDevice {
            id: "device-approval".into(),
            label: "Owner".into(),
            credential_digest: auth::digest(credential),
            paired_at: "2026-01-01T00:00:00Z".into(),
            last_seen_at: None,
        })
        .unwrap();
    let (key_id, signing_key) = register_test_approval_key(&state, "device-approval");
    let gateway = router()
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth_api::enforce,
        ))
        .with_state(state.clone());

    let payload = r#"{"source":"broken","destination":{"kind":"workspace","workspace":"target"}}"#;
    let mutated = r#"{"source":"broken","destination":{"kind":"workspace","workspace":"target"},"note":"tampered"}"#;

    // 1. Pre-upgrade open app document: paired cookie + same-origin + spoofed shell Referer,
    //    no ADR 0883 approval signature -> refused 403 approval_attestation_required.
    for verb in ["send", "download"] {
        let res = gateway
            .clone()
            .oneshot(
                Request::post(format!("/~/api/v1/diagnostic-bundles/{verb}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        header::COOKIE,
                        format!("{}={credential}", state.device_cookie_name()),
                    )
                    .header("sec-fetch-site", "same-origin")
                    .header(header::REFERER, "https://example.test/broken/")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{verb}");
        let body: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 2048).await.unwrap())
                .unwrap();
        assert_eq!(body["reason"], REASON_APPROVAL_ATTESTATION_REQUIRED);
        assert_eq!(body["changed"], false);
    }

    // 2. Signature bound to `payload` fails on `mutated` body.
    let res = gateway
        .clone()
        .oneshot(
            sign_export_headers(
                Request::post("/~/api/v1/diagnostic-bundles/download")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        header::COOKIE,
                        format!("{}={credential}", state.device_cookie_name()),
                    ),
                &key_id,
                &signing_key,
                DiagnosticExportAction::Download,
                "broken",
                payload.as_bytes(),
            )
            .body(Body::from(mutated))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 2048).await.unwrap())
            .unwrap();
    assert_eq!(body["reason"], REASON_APPROVAL_SIGNATURE_INVALID);
    assert_eq!(body["changed"], false);

    // 3. Signature for `send` fails on `download`.
    let res = gateway
        .clone()
        .oneshot(
            sign_export_headers(
                Request::post("/~/api/v1/diagnostic-bundles/download")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        header::COOKIE,
                        format!("{}={credential}", state.device_cookie_name()),
                    ),
                &key_id,
                &signing_key,
                DiagnosticExportAction::Send,
                "broken",
                payload.as_bytes(),
            )
            .body(Body::from(payload))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 2048).await.unwrap())
            .unwrap();
    assert_eq!(body["reason"], REASON_APPROVAL_SIGNATURE_INVALID);

    // 4. Valid signed download succeeds once, and replaying the exact nonce fails.
    let nonce = "diag_replay_nonce_1234567890";
    let ts = chrono::Utc::now().timestamp() as u64;
    let digest = body_sha256_hex(payload.as_bytes());
    let binding = OwnerApprovalBinding {
        card_kind: OwnerApprovalCardKind::DiagnosticDownload,
        thread_id: "broken",
        card_or_request_id: &digest,
        decision: "download",
        persist_scope: "",
        always_deny: false,
    };
    let sig: Signature = signing_key.sign(&binding.canonical_client_payload(nonce, ts));
    let sig_b64 = STANDARD.encode(sig.to_bytes());
    let make_req = || {
        Request::post("/~/api/v1/diagnostic-bundles/download")
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                header::COOKIE,
                format!("{}={credential}", state.device_cookie_name()),
            )
            .header(HEADER_APPROVAL_KEY_ID, &key_id)
            .header(HEADER_APPROVAL_NONCE, nonce)
            .header(HEADER_APPROVAL_TIMESTAMP, ts.to_string())
            .header(HEADER_APPROVAL_SIGNATURE, &sig_b64)
            .body(Body::from(payload))
            .unwrap()
    };
    let first = gateway.clone().oneshot(make_req()).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let replay = gateway.clone().oneshot(make_req()).await.unwrap();
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(replay.into_body(), 2048)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["reason"], REASON_APPROVAL_SIGNATURE_INVALID);
}

#[tokio::test]
async fn gateway_router_allows_options_and_requires_owner_approval_on_exports() {
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    state.register_for_test(Workspace::gateway_provisioned(
        "demo".into(),
        "Demo".into(),
        17179,
    ));
    let code = state
        .mint_pairing(crate::pairing::PairingIntent::default())
        .unwrap()
        .secret;
    let PairingOutcome::Paired(crate::server::PairedDevice { credential, .. }) = state
        .redeem_pairing(&code, crate::pairing::PairingChannel::Public, None, None)
        .unwrap()
    else {
        panic!("test owner did not pair");
    };
    let gateway = crate::server::gateway_router(state.clone());
    let browser = |method, path| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(
                header::COOKIE,
                format!("{}={credential}", state.device_cookie_name()),
            )
            .body(Body::empty())
            .unwrap()
    };

    let options = gateway
        .clone()
        .oneshot(browser(
            "GET",
            "/~/api/v1/diagnostic-bundles/options?source=demo",
        ))
        .await
        .unwrap();
    assert_eq!(options.status(), StatusCode::OK);

    for path in [
        "/~/api/v1/diagnostic-bundles/send",
        "/~/api/v1/diagnostic-bundles/download",
    ] {
        let response = gateway
            .clone()
            .oneshot(
                Request::post(path)
                    .header(
                        header::COOKIE,
                        format!("{}={credential}", state.device_cookie_name()),
                    )
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"source":"demo","destination":{"kind":"workspace","workspace":"demo"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["reason"], REASON_APPROVAL_ATTESTATION_REQUIRED);
        assert_eq!(body["changed"], false);
    }

    let agent = gateway
        .oneshot(
            Request::post(diagnostic_send::AGENT_SEND_PATH)
                .header(auth::HEADER_LOCAL_TOKEN, state.local_token())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(agent.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_owner_can_send_from_a_down_engine_and_transport_failure_records_nothing() {
    let _serial = ENABLED_REPORT_TESTS.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    let source = Workspace::gateway_provisioned("broken".into(), "Broken".into(), 17180);
    let workspace_path = source.resolve_dir(state.app_data());
    std::fs::create_dir_all(&workspace_path).unwrap();
    state.register_for_test(source);
    state.register_for_test(Workspace::gateway_provisioned(
        "target".into(),
        "Target".into(),
        17181,
    ));
    let gateway = router()
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth_api::enforce,
        ))
        .with_state(state.clone());
    let request = || {
        Request::post("/~/api/v1/diagnostic-bundles/send")
            .header(header::CONTENT_TYPE, "application/json")
    };
    let body = || {
        Body::from(r#"{"source":"broken","destination":{"kind":"workspace","workspace":"target"}}"#)
    };
    let response = gateway
        .clone()
        .oneshot(request().body(body()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = gateway
        .clone()
        .oneshot(
            request()
                .header(auth::HEADER_LOCAL_TOKEN, state.local_token())
                .body(body())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let code = state
        .mint_pairing(crate::pairing::PairingIntent::default())
        .unwrap()
        .secret;
    let PairingOutcome::Paired(crate::server::PairedDevice { credential, .. }) = state
        .redeem_pairing(&code, crate::pairing::PairingChannel::Public, None, None)
        .unwrap()
    else {
        panic!("test owner did not pair")
    };
    let device_id = state.paired_devices().devices[0].id.clone();
    let (key_id, signing_key) = register_test_approval_key(&state, &device_id);
    let payload_str =
        r#"{"source":"broken","destination":{"kind":"workspace","workspace":"target"}}"#;
    let owner_request = || {
        request().header(
            header::COOKIE,
            format!("{}={credential}", state.device_cookie_name()),
        )
    };
    let signed_owner_request = || {
        sign_export_headers(
            owner_request(),
            &key_id,
            &signing_key,
            DiagnosticExportAction::Send,
            "broken",
            payload_str.as_bytes(),
        )
    };
    for (name, value) in [
        (auth::HEADER_AGENT_ORIGIN_TOKEN, "agent"),
        (HEADER_DEVICE_SESSION, "session"),
        ("origin", "null"),
    ] {
        let response = gateway
            .clone()
            .oneshot(owner_request().header(name, value).body(body()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}");
    }
    let response = gateway
        .clone()
        .oneshot(
            owner_request()
                .header("sec-fetch-site", "same-origin")
                .header(header::REFERER, "https://example.test/broken/app/demo/")
                .body(body())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = gateway
        .clone()
        .oneshot(signed_owner_request().body(body()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let stopped: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stopped["changed"], false);
    let response = gateway
        .clone()
        .oneshot(
            signed_owner_request()
                .header(header::ACCEPT, "application/x-ndjson")
                .body(body())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-ndjson"
    );
    let stream = axum::body::to_bytes(response.into_body(), 2048)
        .await
        .unwrap();
    let frames: Vec<serde_json::Value> = std::str::from_utf8(&stream)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 3);
    assert_eq!(
        frames[0],
        serde_json::json!({"type":"stage","stage":"collecting"})
    );
    assert_eq!(
        frames[1],
        serde_json::json!({"type":"stage","stage":"uploading"})
    );
    assert_eq!(frames[2]["type"], "error");
    assert_eq!(frames[2]["status"], StatusCode::BAD_GATEWAY.as_u16());
    assert_eq!(frames[2]["error"], stopped["error"]);
    assert_eq!(frames[2]["changed"], false);

    let quarantine = |id| panic!("Unexpected quarantine: {id}");
    let receipts = SentReports::new(&workspace_path);
    assert!(receipts.pending(quarantine).unwrap().is_empty());

    let key = StampKey::generate().unwrap();
    state.set_stamp_key_for_test(
        "target",
        StampKey::read_handover(key.handover_line().as_bytes()).unwrap(),
    );
    let key = Arc::new(key);
    let allow_delivery = Arc::new(tokio::sync::Semaphore::new(1));
    let gated_delivery = allow_delivery.clone();
    let engine = test_engine::scratch();
    let app = Router::new().route(
        "/api/v1/diagnostic-bundles",
        post(move |headers: HeaderMap, bytes: Bytes| {
            let key = key.clone();
            let gated_delivery = gated_delivery.clone();
            async move {
                gated_delivery.acquire().await.unwrap().forget();
                let delivery = diagnostic_transport::delivery(
                    "workspace:broken",
                    headers[lucidos_gateway_stamp::HEADER_DIAGNOSTIC_DELIVERY]
                        .to_str()
                        .unwrap(),
                    &bytes,
                )
                .unwrap();
                assert!(key.verify_now(
                    headers[HEADER_GATEWAY_STAMP].to_str().unwrap(),
                    delivery.claim("target")
                ));
                let json = zstd::stream::decode_all(bytes.as_ref()).unwrap();
                let bundle: Bundle = serde_json::from_slice(&json).unwrap();
                assert_eq!(
                    bundle.manifest.sources[&Source::Events].missing,
                    Some(Missing::EngineUnavailable)
                );
                StatusCode::OK
            }
        }),
    );
    state.set_route_for_test("target", test_engine::serve(&engine, app));
    let response = gateway
        .clone()
        .oneshot(signed_owner_request().body(body()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    let result: SentResult = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(matches!(result.recording, Recording::Pending));
    assert_eq!(receipts.pending(quarantine).unwrap().len(), 1);

    let streaming_request = signed_owner_request()
        .header(header::ACCEPT, "application/x-ndjson")
        .body(body())
        .unwrap();
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        gateway.clone().oneshot(streaming_request),
    )
    .await
    .expect("stream returns before the target accepts the upload")
    .unwrap();
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-ndjson"
    );
    drop(response);
    allow_delivery.add_permits(1);
    drop(
        tokio::time::timeout(Duration::from_secs(5), OPERATIONS.acquire())
            .await
            .expect("delivery finishes after the HTTP body is dropped")
            .unwrap(),
    );
    assert_eq!(receipts.pending(quarantine).unwrap().len(), 2);

    allow_delivery.add_permits(1);
    use lucidos_gateway_stamp::diagnostic_send::{claim, digest, AGENT_SEND_PATH, HEADER_APPROVAL};
    let signing_key = StampKey::generate().unwrap();
    state.set_stamp_key_for_test(
        "broken",
        StampKey::read_handover(signing_key.handover_line().as_bytes()).unwrap(),
    );
    let approved = r#"{"source":"broken","destination":{"kind":"workspace","workspace":"target"}}"#;
    let permission = "e58fb1ee-2219-4b3d-bc08-dcf4031a1f93";
    let stamp = signing_key.sign_now(claim("broken", permission, &digest(approved.as_bytes())));
    for (presented, payload, expected) in [
        ("", approved, StatusCode::FORBIDDEN),
        (
            &stamp,
            r#"{"source":"broken","destination":{"kind":"workspace","workspace":"other"}}"#,
            StatusCode::FORBIDDEN,
        ),
        (&stamp, approved, StatusCode::OK),
        (&stamp, approved, StatusCode::CONFLICT),
    ] {
        let response = gateway
            .clone()
            .oneshot(
                Request::post(AGENT_SEND_PATH)
                    .header(auth::HEADER_LOCAL_TOKEN, state.local_token())
                    .header(HEADER_GATEWAY_STAMP, presented)
                    .header(HEADER_APPROVAL, permission)
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    assert_eq!(receipts.pending(quarantine).unwrap().len(), 3);
}

#[tokio::test]
async fn the_paired_option_sends_only_to_the_pairing_it_listed() {
    use crate::gateway_protocol::GatewayRedemption;
    use lucidos_local_token::test_support::serve_https;
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _serial = ENABLED_REPORT_TESTS.lock().await;
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let source = GatewayState::for_tests_with_static_dir(Some(dirs[0].path().into()));
    let receiver = GatewayState::for_tests_with_static_dir(Some(dirs[1].path().into()));
    let workspace = Workspace::gateway_provisioned("from".into(), "From".into(), 17180);
    std::fs::create_dir_all(workspace.resolve_dir(source.app_data())).unwrap();
    source.register_for_test(workspace);
    receiver.register_for_test(Workspace::gateway_provisioned(
        "target".into(),
        "Target".into(),
        17181,
    ));
    let signing_key = StampKey::generate().unwrap();
    receiver.set_stamp_key_for_test("target", signing_key);
    let engine = test_engine::scratch();
    let deliveries = Arc::new(AtomicUsize::new(0));
    let seen = deliveries.clone();
    receiver.set_route_for_test(
        "target",
        test_engine::serve(
            &engine,
            Router::new().route(
                "/api/v1/diagnostic-bundles",
                post(move || {
                    let seen = seen.clone();
                    async move {
                        seen.fetch_add(1, Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            ),
        ),
    );
    let peer = serve_https(crate::remote_gateways::tests::proxy_guard(
        crate::server::gateway_router(receiver.clone()),
    ));
    let code = receiver
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired {
        pairing_id,
        credential,
    } = receiver
        .paired_gateways()
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!("a fresh code redeems");
    };
    let remote = RemoteGateway {
        gateway_id: None,
        name: "office".into(),
        address: format!("https://localhost:{}", peer.port()),
        pairing_id: pairing_id.clone(),
        credential,
        headers: crate::remote_gateways::tests::proxy_headers(),
        gateway_protocol: 1,
        added_at: "2026-01-01T00:00:00Z".into(),
        rotation: Default::default(),
        return_access: None,
        trusted_pairing: false,
    };
    source.remote_gateways().add(remote.clone()).unwrap();
    let credential = "diagnostic-test-owner";
    source
        .seed_device_for_test(auth::PairedDevice {
            id: "device-1".into(),
            label: "Owner".into(),
            credential_digest: auth::digest(credential),
            paired_at: "2026-01-01T00:00:00Z".into(),
            last_seen_at: None,
        })
        .unwrap();
    let router = router()
        .layer(axum::middleware::from_fn_with_state(
            source.clone(),
            crate::auth_api::enforce,
        ))
        .with_state(source.clone());
    let browser = |method: &str, url: &str| {
        Request::builder().method(method).uri(url).header(
            header::COOKIE,
            format!("{}={credential}", source.device_cookie_name()),
        )
    };
    let options = router
        .clone()
        .oneshot(
            browser("GET", "/~/api/v1/diagnostic-bundles/options?source=from")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(options.status(), StatusCode::OK);
    let options: Value = serde_json::from_slice(
        &axum::body::to_bytes(options.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let option = options["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["destination"]["kind"] == "paired-workspace")
        .expect("paired option");
    assert_eq!(option["label"], "Target @office");
    assert_eq!(option["destination"]["workspace"], "target");
    assert_eq!(option["destination"]["pairing_id"], pairing_id);
    let payload =
        serde_json::json!({"source":"from", "destination":option["destination"]}).to_string();
    let (key_id, signing_key) = register_test_approval_key(&source, "device-1");
    let submit = |verb: &str| {
        let action = match verb {
            "send" => DiagnosticExportAction::Send,
            "download" => DiagnosticExportAction::Download,
            _ => unreachable!(),
        };
        sign_export_headers(
            browser("POST", &format!("/~/api/v1/diagnostic-bundles/{verb}"))
                .header(header::CONTENT_TYPE, "application/json"),
            &key_id,
            &signing_key,
            action,
            "from",
            payload.as_bytes(),
        )
        .body(Body::from(payload.clone()))
        .unwrap()
    };
    let sent = router.clone().oneshot(submit("send")).await.unwrap();
    let status = sent.status();
    let body = axum::body::to_bytes(sent.into_body(), 8192).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(deliveries.load(Ordering::SeqCst), 1);

    source.remote_gateways().remove("office").unwrap();
    source
        .remote_gateways()
        .add(RemoteGateway {
            pairing_id: "replacement".into(),
            ..remote
        })
        .unwrap();
    for verb in ["send", "download"] {
        let stale = router.clone().oneshot(submit(verb)).await.unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT, "{verb}");
    }
    assert_eq!(deliveries.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn options_orders_running_local_workspaces_before_stopped_and_failed_ones() {
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    state.register_for_test(Workspace::gateway_provisioned(
        "adopted".into(),
        "Adopted".into(),
        17183,
    ));
    state.register_for_test(Workspace::gateway_provisioned(
        "archived".into(),
        "Archived".into(),
        17180,
    ));
    state.register_for_test(Workspace::gateway_provisioned(
        "failed".into(),
        "Failed".into(),
        17182,
    ));
    state
        .install_notification_stack_named_for_test("recovering", dir.path())
        .await;
    state
        .install_notification_stack_named_for_test("active", dir.path())
        .await;
    // Adopted external engine has a route but no stamp key, so send_local cannot deliver to it.
    state.set_route_for_test(
        "adopted",
        lucidos_gateway_base::engine_hop::EngineAddress::for_workspace(dir.path(), 17183),
    );
    state.set_route_for_test(
        "failed",
        lucidos_gateway_base::engine_hop::EngineAddress::for_workspace(dir.path(), 17182),
    );
    state.set_stamp_key_for_test("failed", StampKey::generate().unwrap());
    state.set_boot_failure(
        "failed",
        lucidos_gateway_base::boot_failure::BootFailure::terminal("postgres failed to start"),
    );
    state.set_route_for_test(
        "recovering",
        lucidos_gateway_base::engine_hop::EngineAddress::for_workspace(dir.path(), 17184),
    );
    state.set_stamp_key_for_test("recovering", StampKey::generate().unwrap());
    state.set_route_for_test(
        "active",
        lucidos_gateway_base::engine_hop::EngineAddress::for_workspace(dir.path(), 17181),
    );
    state.set_stamp_key_for_test("active", StampKey::generate().unwrap());
    // Holding an unrelated workspace's stack mutex must not block recipient discovery,
    // while a brief lock on a healthy workspace must not demote it.
    let recovering_stack = state.stack_for_test("recovering").await;
    let _recovering_lock = recovering_stack.lock().await;
    let active_stack = state.stack_for_test("active").await;
    let active_lock = active_stack.lock_owned().await;
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        drop(active_lock);
    });
    let credential = "diagnostic-options-order";
    state
        .seed_device_for_test(auth::PairedDevice {
            id: "device-order".into(),
            label: "Owner".into(),
            credential_digest: auth::digest(credential),
            paired_at: "2026-01-01T00:00:00Z".into(),
            last_seen_at: None,
        })
        .unwrap();
    let gateway = router()
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth_api::enforce,
        ))
        .with_state(state.clone());
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        gateway.oneshot(
            Request::get("/~/api/v1/diagnostic-bundles/options?source=active")
                .header(
                    header::COOKIE,
                    format!("{}={credential}", state.device_cookie_name()),
                )
                .body(Body::empty())
                .unwrap(),
        ),
    )
    .await
    .expect("options request must not wait for an unrelated workspace lock")
    .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 8192).await.unwrap())
            .unwrap();
    let local: Vec<&str> = body["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["destination"]["kind"] == "workspace")
        .map(|d| d["destination"]["workspace"].as_str().unwrap())
        .collect();
    assert_eq!(
        local,
        vec!["active", "adopted", "archived", "failed", "recovering"]
    );
}

#[tokio::test]
async fn delivery_ready_workspaces_excludes_workspace_stopped_during_lock_wait() {
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    state
        .install_notification_stack_named_for_test("active", dir.path())
        .await;
    state
        .install_notification_stack_named_for_test("stopping", dir.path())
        .await;
    state.set_route_for_test(
        "active",
        lucidos_gateway_base::engine_hop::EngineAddress::for_workspace(dir.path(), 17191),
    );
    state.set_stamp_key_for_test("active", StampKey::generate().unwrap());
    state.set_route_for_test(
        "stopping",
        lucidos_gateway_base::engine_hop::EngineAddress::for_workspace(dir.path(), 17192),
    );
    state.set_stamp_key_for_test("stopping", StampKey::generate().unwrap());

    // Hold the stack lock while stop teardown detaches the stack and clears
    // runtime state, then release well inside the readiness lock timeout.
    let stopping_stack = state.stack_for_test("stopping").await;
    let stopping_lock = stopping_stack.lock_owned().await;
    let stop_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        stop_state.detach_stopped_stack_for_test("stopping").await;
        drop(stopping_lock);
    });

    let ready = state.delivery_ready_workspaces().await;
    assert!(ready.contains("active"));
    assert!(!ready.contains("stopping"));
}
