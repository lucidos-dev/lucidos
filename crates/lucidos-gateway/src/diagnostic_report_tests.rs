use super::*;
use crate::{engine_hop::test_engine, server::PairingOutcome};
use axum::{body::Bytes, http::Request};
use lucidos_diagnostic_log::bundle::{Bundle, Missing, Source};
use lucidos_gateway_stamp::{StampKey, HEADER_GATEWAY_STAMP};
use std::sync::Arc;
use tower::ServiceExt;

static ENABLED_REPORT_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn browser_and_agent_exports_are_unavailable_during_the_rollout_hold() {
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    let code = state
        .mint_pairing(crate::pairing::PairingIntent::default())
        .unwrap()
        .secret;
    let PairingOutcome::Paired(credential) = state
        .redeem_pairing(&code, crate::pairing::PairingChannel::Public, None)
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
    for request in [
        browser("GET", "/~/api/v1/diagnostic-bundles/options?source=demo"),
        browser("POST", "/~/api/v1/diagnostic-bundles/send"),
        browser("POST", "/~/api/v1/diagnostic-bundles/download"),
        Request::post(diagnostic_send::AGENT_SEND_PATH)
            .header(auth::HEADER_LOCAL_TOKEN, state.local_token())
            .body(Body::empty())
            .unwrap(),
    ] {
        let response = gateway.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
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
    let gateway = export_routes()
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
    let PairingOutcome::Paired(credential) = state
        .redeem_pairing(&code, crate::pairing::PairingChannel::Public, None)
        .unwrap()
    else {
        panic!("test owner did not pair")
    };
    let owner_request = || {
        request().header(
            header::COOKIE,
            format!("{}={credential}", state.device_cookie_name()),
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
        .oneshot(owner_request().body(body()).unwrap())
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
    let quarantine = |id| panic!("Unexpected quarantine: {id}");
    let receipts = SentReports::new(&workspace_path);
    assert!(receipts.pending(quarantine).unwrap().is_empty());

    let key = StampKey::generate().unwrap();
    state.set_stamp_key_for_test(
        "target",
        StampKey::read_handover(key.handover_line().as_bytes()).unwrap(),
    );
    let key = Arc::new(key);
    let engine = test_engine::scratch();
    let app = Router::new().route(
        "/api/v1/diagnostic-bundles",
        post(move |headers: HeaderMap, bytes: Bytes| {
            let key = key.clone();
            async move {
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
        .oneshot(owner_request().body(body()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: SentResult = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(matches!(result.recording, Recording::Pending));
    assert_eq!(receipts.pending(quarantine).unwrap().len(), 1);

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
    assert_eq!(receipts.pending(quarantine).unwrap().len(), 2);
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
    let router = export_routes()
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
    let submit = |verb: &str| {
        browser("POST", &format!("/~/api/v1/diagnostic-bundles/{verb}"))
            .header(header::CONTENT_TYPE, "application/json")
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
