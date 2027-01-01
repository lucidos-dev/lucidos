use super::*;
use crate::gateway_protocol::{HopGrant, PairedGateway};
use crate::relay::tests::{paired, Paired};
use lucidos_gateway_base::auth;
use serde_json::{json, Value};
use tower::ServiceExt as _;

async fn through_a(
    p: &Paired,
    hop: &Hop,
    method: &str,
    rest: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(format!("/~/api/v1/remote-gateways/cloud{}{rest}", hop.path))
        .header(
            header::COOKIE,
            format!("{}=cred-abc", p.a.device_cookie_name()),
        );
    let body = match body {
        Some(json) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = crate::server::gateway_router(p.a.clone())
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn grant(p: &Paired, grant: HopGrant, on: bool) {
    p.b.paired_gateways()
        .set_grant(&p.pairing_id, grant, on)
        .unwrap()
        .expect("the fixture's pairing exists");
}

/// Reads only, plus the mint: a refusal must come before any handler, and
/// no test may write this machine's network settings.
const ADMIN_ROUTES: &[(&str, &str)] = &[
    ("GET", "/control/gateway/status"),
    ("GET", "/control/installs"),
    ("GET", "/control/engine-builds"),
    ("GET", "/control/network-config"),
    ("GET", "/control/external-address"),
    ("GET", "/control/tls"),
    ("GET", "/control/tailnet-status"),
    ("GET", "/auth/devices"),
    ("GET", "/auth/users"),
    ("GET", "/auth/gateways"),
    ("POST", "/auth/gateway-pairing-code"),
];

#[test]
fn a_pairing_record_from_before_the_admin_grant_keeps_its_grants() {
    let record = json!({
        "id": "p1",
        "label": "Gateway A",
        "credential_digest": "d",
        "paired_at": "2020-01-01T00:00:00Z",
        "may_manage": true,
        "may_control": false,
    });
    let gateway: PairedGateway = serde_json::from_value(record).unwrap();
    assert!(!gateway.may_admin);
    assert!(gateway.may_manage);
    assert!(!gateway.may_control);
}

#[tokio::test]
async fn every_admin_route_is_refused_without_the_admin_grant() {
    let p = paired().await;
    for grants in [&[][..], &[HopGrant::Manage], &[HopGrant::Control]] {
        for g in [HopGrant::Manage, HopGrant::Control] {
            grant(&p, g, grants.contains(&g));
        }
        for (method, rest) in ADMIN_ROUTES {
            let (status, body) = through_a(&p, &ADMIN, method, rest, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{grants:?} {method} {rest}");
            assert_eq!(body["reason_kind"], ADMIN.not_granted_kind, "{rest}");
        }
    }
    assert_eq!(p.b.paired_gateways().list().len(), 1);
}

#[tokio::test]
async fn the_admin_grant_alone_reaches_the_manage_and_control_hops() {
    let p = paired().await;
    grant(&p, HopGrant::Admin, true);
    let (status, body) = through_a(&p, &MANAGE, "GET", "/users", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = through_a(&p, &CONTROL, "GET", "/workspaces", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    grant(&p, HopGrant::Admin, false);
    let (status, _) = through_a(&p, &MANAGE, "GET", "/users", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_admin_hop_serves_its_allow_list_and_no_grant_switch() {
    let p = paired().await;
    grant(&p, HopGrant::Admin, true);
    for rest in [
        "/control/gateway/status",
        "/control/engine-builds",
        "/control/tls",
        "/auth/devices",
        "/auth/users",
        "/auth/gateways",
    ] {
        let (status, body) = through_a(&p, &ADMIN, "GET", rest, None).await;
        assert_eq!(status, StatusCode::OK, "{rest}: {body}");
    }
    let id = p.pairing_id.clone();
    let refused = [
        ("PUT", format!("/auth/gateways/{id}/manage")),
        ("PUT", format!("/auth/gateways/{id}/control")),
        ("PUT", format!("/auth/gateways/{id}/admin")),
        ("PUT", format!("/auth/gateways/{id}/remote-starts")),
        ("POST", "/auth/pairing-code".into()),
        ("GET", "/auth/pairing-requests".into()),
        ("GET", "/auth/session".into()),
        ("GET", "/control/workspaces".into()),
        ("POST", "/control/workspaces/x/start".into()),
        ("GET", "/control/diagnostic-log".into()),
        ("GET", "/control/broker".into()),
        ("GET", "/remote-gateways".into()),
    ];
    for (method, rest) in &refused {
        let body = Some(json!({ "may_admin": true, "may_manage": true, "may_control": true }));
        let (status, answer) = through_a(&p, &ADMIN, method, rest, body).await;
        assert!(
            status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
            "{method} {rest}: {status} {answer}"
        );
    }
    let row = &p.b.paired_gateways().list()[0];
    assert!(row.may_admin && !row.may_manage && !row.may_control);
}

#[tokio::test]
async fn a_hop_mint_never_grants_anything() {
    let p = paired().await;
    grant(&p, HopGrant::Admin, true);
    for ticks in [
        "admin=true",
        "manage=true",
        "control=true",
        "remote_starts=allow",
        "remote_starts=ask",
        "remote_starts=deny",
    ] {
        let rest = format!("/auth/gateway-pairing-code?{ticks}");
        let (status, body) = through_a(&p, &ADMIN, "POST", &rest, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{ticks}: {body}");
    }

    let (status, body) = through_a(&p, &ADMIN, "POST", "/auth/gateway-pairing-code", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let code = body["code"].as_str().unwrap();
    let redeemed =
        p.b.paired_gateways()
            .redeem(
                code,
                Some("Gateway C"),
                crate::pairing::OwnerGate::DevicePaired { asking_as: "C" },
            )
            .unwrap();
    assert!(
        matches!(
            redeemed,
            crate::gateway_protocol::GatewayRedemption::Paired { .. }
        ),
        "a hop mint needs no Allow on B: {redeemed:?}"
    );
    let c =
        p.b.paired_gateways()
            .list()
            .into_iter()
            .find(|g| g.label == "Gateway C")
            .unwrap();
    assert!(!c.may_manage && !c.may_control && !c.may_admin);
    assert_eq!(c.remote_starts, Default::default());
}

#[tokio::test]
async fn a_local_mint_sets_the_redeemed_pairings_remote_start_policy() {
    let p = paired().await;
    for (query, expected) in [
        ("", "ask"),
        ("?remote_starts=allow", "allow"),
        ("?remote_starts=ask", "ask"),
        ("?remote_starts=deny", "deny"),
    ] {
        let response = crate::server::gateway_router(p.b.clone())
            .oneshot(
                axum::http::Request::post(format!("/~/api/v1/auth/gateway-pairing-code{query}"))
                    .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let redeemed = p.b.paired_gateways().redeem(
            body["code"].as_str().unwrap(),
            None,
            crate::pairing::OwnerGate::NoDevicePaired,
        );
        let crate::gateway_protocol::GatewayRedemption::Paired { pairing_id, .. } =
            redeemed.unwrap()
        else {
            panic!("the minted secret must redeem");
        };
        let row =
            p.b.paired_gateways()
                .list()
                .into_iter()
                .find(|g| g.id == pairing_id)
                .unwrap();
        assert_eq!(serde_json::to_value(row.remote_starts).unwrap(), expected);
    }
}

#[test]
fn a_hop_mint_names_the_gateway_it_came_through() {
    let line = attribution(
        &ADMIN,
        &Method::POST,
        "/~/api/gateway/v1/admin/auth/gateway-pairing-code",
        "My iPhone",
        "Gateway A",
    )
    .unwrap();
    assert!(line.contains("admin POST"), "{line}");
    assert!(line.contains("by 'My iPhone' via 'Gateway A'"), "{line}");
}

#[tokio::test]
async fn only_b_turns_the_admin_grant_on() {
    let p = paired().await;
    let response = crate::server::gateway_router(p.b.clone())
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(format!("/~/api/v1/auth/gateways/{}/admin", p.pairing_id))
                .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "may_admin": true }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(p.b.paired_gateways().list()[0].may_admin);

    let unauthenticated = crate::server::gateway_router(p.b.clone())
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(format!("/~/api/v1/auth/gateways/{}/admin", p.pairing_id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "may_admin": false }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    assert!(p.b.paired_gateways().list()[0].may_admin);
}

#[tokio::test]
async fn a_hop_caller_names_the_device_as_the_relay_does() {
    async fn echo(axum::Extension(caller): axum::Extension<HopCaller>) -> String {
        caller.device_id
    }
    let receiver = Router::new()
        .route("/probe", axum::routing::post(echo))
        .route_layer(middleware::from_fn_with_state(&ADMIN, require_grant));
    let raw = RelayClaim {
        issued_at: chrono::Utc::now().timestamp(),
        prefix: ADMIN.claim_prefix.to_string(),
        device: Some(AuthenticatedDevice {
            id: "device-1".into(),
            label: "My iPhone".into(),
        }),
    }
    .encode();
    let mut request = axum::http::Request::post("/probe")
        .header(crate::relay::HEADER_RELAY_CLAIM, &raw)
        .header(
            crate::relay::HEADER_RELAY_SIGNATURE,
            crate::relay::sign("key", &raw),
        )
        .header(HEADER_GATEWAY_CREDENTIAL, "key")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(crate::gateway_protocol::AuthenticatedGateway {
            pairing_id: "pairing-1".into(),
            label: "Gateway A".into(),
            may_manage: false,
            may_control: false,
            may_admin: true,
            remote_starts: Default::default(),
        });
    let response = receiver.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        bytes,
        crate::relay::namespaced_device_id("pairing-1", "device-1").as_bytes()
    );
}

#[tokio::test]
async fn diagnostic_admin_hop_enforces_grant_agent_send_and_owner_headers() {
    let p = paired().await;
    p.b.register_for_test(
        lucidos_gateway_base::registry::Workspace::gateway_provisioned(
            "broken".into(),
            "Broken".into(),
            17180,
        ),
    );

    // Without may_admin (even with manage + control), diagnostic routes are refused.
    grant(&p, HopGrant::Manage, true);
    grant(&p, HopGrant::Control, true);
    let (status, body) = through_a(
        &p,
        &ADMIN,
        "GET",
        "/diagnostic-bundles/options?source=broken",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["reason_kind"], "admin-not-granted");

    // With may_admin, read-only options succeed on the admin hop.
    grant(&p, HopGrant::Admin, true);
    let (status, body) = through_a(
        &p,
        &ADMIN,
        "GET",
        "/diagnostic-bundles/options?source=broken",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["destinations"].is_array());

    // agent-send is never mounted on the admin hop.
    let (status, _) = through_a(
        &p,
        &ADMIN,
        "POST",
        "/diagnostic-bundles/agent-send",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Agent-origin and device-session headers are refused on A before forwarding.
    for (name, value) in [
        (auth::HEADER_AGENT_ORIGIN_TOKEN, "agent"),
        (lucidos_gateway_stamp::HEADER_DEVICE_SESSION, "session"),
    ] {
        let request = axum::http::Request::builder()
            .method("GET")
            .uri("/~/api/v1/remote-gateways/cloud/admin/diagnostic-bundles/options?source=broken")
            .header(
                header::COOKIE,
                format!("{}=cred-abc", p.a.device_cookie_name()),
            )
            .header(name, value)
            .body(Body::empty())
            .unwrap();
        let response = crate::server::gateway_router(p.a.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}");
    }
}

#[tokio::test]
async fn protocol_7_remote_allows_admin_status_but_refuses_remote_diagnostics() {
    use crate::gateway_protocol::{ADMIN_PATH, ADMIN_PROTOCOL, GATEWAY_API_PREFIX};

    let b = Router::new()
        .route(
            "/~/api/v1/health",
            axum::routing::get(|| async {
                axum::Json(json!({ "role": "gateway", "gateway_protocol": ADMIN_PROTOCOL }))
            }),
        )
        .route(
            &format!("{GATEWAY_API_PREFIX}{ADMIN_PATH}/control/gateway/status"),
            axum::routing::get(|| async { axum::Json(json!({ "ok": true })) }),
        );
    let _server = lucidos_local_token::test_support::serve_https(b);
    let port = _server.port();

    let dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    a.remote_gateways()
        .add(RemoteGateway {
            name: "cloud".into(),
            address: format!("https://localhost:{port}"),
            pairing_id: "p1".into(),
            credential: "gw-cred".into(),
            added_at: "2020-01-01T00:00:00Z".into(),
            gateway_protocol: ADMIN_PROTOCOL,
            headers: Default::default(),
            gateway_id: None,
            rotation: Default::default(),
            return_access: None,
            trusted_pairing: false,
        })
        .unwrap();
    a.seed_device_for_test(auth::PairedDevice {
        id: "device-1".into(),
        label: "My Mac".into(),
        credential_digest: auth::digest("cred-abc"),
        paired_at: "2020-01-01T00:00:00Z".into(),
        last_seen_at: None,
    })
    .unwrap();

    let call = |rest: &str| {
        let a = a.clone();
        let uri = format!("/~/api/v1/remote-gateways/cloud/admin{rest}");
        async move {
            let req = axum::http::Request::get(uri)
                .header(
                    header::COOKIE,
                    format!("{}=cred-abc", a.device_cookie_name()),
                )
                .body(Body::empty())
                .unwrap();
            let res = crate::server::gateway_router(a).oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };

    let (status, body) = call("/control/gateway/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);

    let (status, body) = call("/diagnostic-bundles/options?source=broken").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["reason_kind"], REASON_TOO_OLD);
}

#[tokio::test]
async fn diagnostic_options_download_and_send_work_across_the_admin_hop() {
    use crate::gateway_protocol::{ADMIN_PATH, GATEWAY_API_PREFIX, GATEWAY_PROTOCOL};
    use futures::StreamExt;
    use lucidos_diagnostic_log::sent::SentReports;
    use lucidos_gateway_base::engine_hop::test_engine;
    use lucidos_gateway_stamp::StampKey;
    use std::sync::Arc;

    let _serial = crate::diagnostic_report::ENABLED_REPORT_TESTS.lock().await;

    let b_dir = tempfile::tempdir().unwrap();
    let b_state = GatewayState::for_tests_with_static_dir(Some(b_dir.path().into()));
    let source = lucidos_gateway_base::registry::Workspace::gateway_provisioned(
        "broken".into(),
        "Broken".into(),
        17180,
    );
    let workspace_path = source.resolve_dir(b_state.app_data());
    std::fs::create_dir_all(&workspace_path).unwrap();
    b_state.register_for_test(source);
    b_state.register_for_test(
        lucidos_gateway_base::registry::Workspace::gateway_provisioned(
            "inbox".into(),
            "Inbox".into(),
            17181,
        ),
    );

    let key = StampKey::generate().unwrap();
    b_state.set_stamp_key_for_test(
        "inbox",
        StampKey::read_handover(key.handover_line().as_bytes()).unwrap(),
    );
    let engine = test_engine::scratch();
    let allow_delivery = Arc::new(tokio::sync::Notify::new());
    let gated_delivery = allow_delivery.clone();
    let engine_app = Router::new().route(
        "/api/v1/diagnostic-bundles",
        axum::routing::post(move || async move {
            gated_delivery.notified().await;
            StatusCode::OK
        }),
    );
    b_state.set_route_for_test("inbox", test_engine::serve(&engine, engine_app));

    let b_pairing_id = "pairing-b".to_string();
    let b_router = Router::new()
        .nest(
            &format!("{GATEWAY_API_PREFIX}{ADMIN_PATH}/diagnostic-bundles"),
            crate::diagnostic_report::user_export_routes()
                .route_layer(middleware::from_fn_with_state(&ADMIN, require_grant)),
        )
        .layer(middleware::from_fn({
            let pairing_id = b_pairing_id.clone();
            move |mut req: Request, next: Next| {
                let pairing_id = pairing_id.clone();
                async move {
                    req.extensions_mut().insert(AuthenticatedGateway {
                        pairing_id,
                        label: "Gateway A".into(),
                        may_manage: false,
                        may_control: false,
                        may_admin: true,
                        remote_starts: Default::default(),
                    });
                    next.run(req).await
                }
            }
        }))
        .with_state(b_state);

    let _server = lucidos_local_token::test_support::serve_https(b_router);
    let port = _server.port();

    let a_dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().into()));
    a.remote_gateways()
        .add(RemoteGateway {
            name: "cloud".into(),
            address: format!("https://localhost:{port}"),
            pairing_id: b_pairing_id.clone(),
            credential: "gw-cred".into(),
            added_at: "2020-01-01T00:00:00Z".into(),
            gateway_protocol: GATEWAY_PROTOCOL,
            headers: Default::default(),
            gateway_id: None,
            rotation: Default::default(),
            return_access: None,
            trusted_pairing: false,
        })
        .unwrap();
    a.seed_device_for_test(auth::PairedDevice {
        id: "device-1".into(),
        label: "My Mac".into(),
        credential_digest: auth::digest("cred-abc"),
        paired_at: "2020-01-01T00:00:00Z".into(),
        last_seen_at: None,
    })
    .unwrap();

    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    use lucidos_gateway_stamp::owner_approval::{
        body_sha256_hex, OwnerApprovalBinding, OwnerApprovalCardKind, HEADER_APPROVAL_KEY_ID,
        HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE, HEADER_APPROVAL_TIMESTAMP,
        REASON_APPROVAL_ATTESTATION_REQUIRED, REASON_APPROVAL_SIGNATURE_INVALID,
    };
    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::{Signature, SigningKey};
    use p256::pkcs8::EncodePublicKey;

    let signing_key = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let spki = signing_key.verifying_key().to_public_key_der().unwrap();
    let key_id = "ak_admin_hop_diag".to_string();
    a.approval_keys()
        .register_local(
            "device-1",
            &key_id,
            &STANDARD.encode(spki.as_bytes()),
            chrono::Utc::now().timestamp(),
        )
        .unwrap();
    let nonce_seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1));

    let send_req = |method: &'static str,
                    rest: &str,
                    body: Option<Value>,
                    signed_scope: Option<&str>| {
        let a = a.clone();
        let key_id = key_id.clone();
        let signing_key = signing_key.clone();
        let nonce_seq = nonce_seq.clone();
        let uri = format!("/~/api/v1/remote-gateways/cloud/admin/diagnostic-bundles{rest}");
        let rest_owned = rest.to_string();
        let signed_scope = signed_scope.map(str::to_string);
        async move {
            let mut b = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header(
                    header::COOKIE,
                    format!("{}=cred-abc", a.device_cookie_name()),
                );
            let payload = match body {
                Some(json) => {
                    let raw = json.to_string();
                    b = b
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ACCEPT, "application/x-ndjson");
                    if let Some(scope) = signed_scope {
                        let (card_kind, decision) = match rest_owned.as_str() {
                            "/send" => (OwnerApprovalCardKind::DiagnosticSend, "send"),
                            "/download" => (OwnerApprovalCardKind::DiagnosticDownload, "download"),
                            other => panic!("unexpected signed diagnostic path: {other}"),
                        };
                        let nonce = format!(
                            "admin_diag_nonce_{:012x}",
                            nonce_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        );
                        let ts = chrono::Utc::now().timestamp() as u64;
                        let digest = body_sha256_hex(raw.as_bytes());
                        let binding = OwnerApprovalBinding {
                            card_kind,
                            thread_id: &scope,
                            card_or_request_id: &digest,
                            decision,
                            persist_scope: "",
                            always_deny: false,
                        };
                        let sig: Signature =
                            signing_key.sign(&binding.canonical_client_payload(&nonce, ts));
                        b = b
                            .header(HEADER_APPROVAL_KEY_ID, &key_id)
                            .header(HEADER_APPROVAL_NONCE, nonce)
                            .header(HEADER_APPROVAL_TIMESTAMP, ts.to_string())
                            .header(HEADER_APPROVAL_SIGNATURE, STANDARD.encode(sig.to_bytes()));
                    }
                    Body::from(raw)
                }
                None => Body::empty(),
            };
            crate::server::gateway_router(a)
                .oneshot(b.body(payload).unwrap())
                .await
                .unwrap()
        }
    };

    // 1. Options lists B's workspaces without requiring an approval signature
    //    and advertises the resolved remote pairing ID for client signature binding.
    let res = send_req("GET", "/options?source=broken", None, None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()[HEADER_REMOTE_PAIRING_ID],
        b_pairing_id.as_str()
    );
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(body["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["destination"]["workspace"] == "inbox"));

    // 1b. Unsigned POST /download and /send are refused on A before forwarding.
    let draft = json!({
        "source": "broken",
        "destination": { "kind": "workspace", "workspace": "inbox" }
    });
    for rest in ["/download", "/send"] {
        let res = send_req("POST", rest, Some(draft.clone()), None).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{rest}");
        let body: Value =
            serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 2048).await.unwrap())
                .unwrap();
        assert_eq!(body["reason"], REASON_APPROVAL_ATTESTATION_REQUIRED);
        assert_eq!(body["changed"], false);
    }

    // 1c. A signature bound to bare source or a stale pairing ID is refused on A.
    for wrong_scope in ["broken", "broken@replaced-pairing"] {
        for rest in ["/download", "/send"] {
            let res = send_req("POST", rest, Some(draft.clone()), Some(wrong_scope)).await;
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{wrong_scope} {rest}");
            let body: Value =
                serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 2048).await.unwrap())
                    .unwrap();
            assert_eq!(body["reason"], REASON_APPROVAL_SIGNATURE_INVALID);
            assert_eq!(body["changed"], false);
        }
    }

    let expected_scope = format!("broken@{b_pairing_id}");

    // 2. Signed download returns binary zstd attachment with nosniff and no-store.
    let res = send_req(
        "POST",
        "/download",
        Some(draft.clone()),
        Some(&expected_scope),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/zstd");
    assert_eq!(
        res.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=diagnostics.json.zst"
    );
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let decoded = zstd::stream::decode_all(bytes.as_ref()).unwrap();
    let bundle: lucidos_diagnostic_log::bundle::Bundle = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(bundle.manifest.format_version, 1);

    let deadline = Duration::from_secs(5);
    let res = tokio::time::timeout(
        deadline,
        send_req("POST", "/send", Some(draft), Some(&expected_scope)),
    )
    .await
    .expect("A must not buffer B's response until delivery completes");
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/x-ndjson");
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let mut bytes = Vec::new();
    let mut stream = res.into_body().into_data_stream();
    tokio::time::timeout(deadline, async {
        while !bytes.contains(&b'\n') {
            bytes.extend_from_slice(&stream.next().await.unwrap().unwrap());
        }
    })
    .await
    .expect("the first stage arrives before delivery completes");
    assert!(bytes.starts_with(br#"{"type":"stage","stage":"collecting"}"#));

    allow_delivery.notify_one();
    tokio::time::timeout(deadline, async {
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
    })
    .await
    .expect("the stream closes after delivery completes");
    let frames: Vec<Value> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[1], json!({"type":"stage","stage":"uploading"}));
    assert_eq!(frames[2], json!({"type":"stage","stage":"recording"}));
    assert_eq!(frames[3]["type"], "done");
    assert_eq!(frames[3]["result"]["recording"], "pending");
    let receipts = SentReports::new(&workspace_path);
    let pending = receipts.pending(|_| {}).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].device_id.as_deref(),
        Some(crate::relay::namespaced_device_id(&b_pairing_id, "device-1").as_str())
    );
}

#[tokio::test]
async fn diagnostic_admin_hop_refuses_claims_without_owner_attestation() {
    use crate::gateway_protocol::{ADMIN_PATH, GATEWAY_API_PREFIX, HEADER_GATEWAY_CREDENTIAL};

    let b_dir = tempfile::tempdir().unwrap();
    let b_state = GatewayState::for_tests_with_static_dir(Some(b_dir.path().into()));
    b_state.register_for_test(
        lucidos_gateway_base::registry::Workspace::gateway_provisioned(
            "broken".into(),
            "Broken".into(),
            17180,
        ),
    );

    let b_router = Router::new()
        .nest(
            &format!("{GATEWAY_API_PREFIX}{ADMIN_PATH}/diagnostic-bundles"),
            crate::diagnostic_report::user_export_routes()
                .route_layer(middleware::from_fn_with_state(&ADMIN, require_grant)),
        )
        .layer(middleware::from_fn(
            |mut req: Request, next: Next| async move {
                req.extensions_mut().insert(AuthenticatedGateway {
                    pairing_id: "pairing-b".into(),
                    label: "Gateway A".into(),
                    may_manage: false,
                    may_control: false,
                    may_admin: true,
                    remote_starts: Default::default(),
                });
                next.run(req).await
            },
        ))
        .with_state(b_state.clone());

    let credential = "gw-cred";
    let (claim, base_headers) = relay::signed_claim_headers(
        &b_state,
        credential,
        ADMIN.claim_prefix.to_string(),
        Some(AuthenticatedDevice {
            id: "device-1".into(),
            label: "My Mac".into(),
        }),
    )
    .unwrap();
    let claim_sig = base_headers[relay::HEADER_RELAY_SIGNATURE]
        .to_str()
        .unwrap()
        .to_string();

    let send_with_stamp = |stamp: Option<String>| {
        let router = b_router.clone();
        let headers = base_headers.clone();
        async move {
            let mut req = axum::http::Request::get(format!(
                "{GATEWAY_API_PREFIX}{ADMIN_PATH}/diagnostic-bundles/options?source=broken"
            ))
            .header(HEADER_GATEWAY_CREDENTIAL, credential);
            for (k, v) in &headers {
                req = req.header(k, v);
            }
            if let Some(stamp) = stamp {
                req = req.header(relay::HEADER_RELAY_DIAGNOSTIC_OWNER, stamp);
            }
            router
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
        }
    };

    // Missing attestation (e.g. a protocol-7 forwarding gateway): refused.
    assert_eq!(send_with_stamp(None).await, StatusCode::FORBIDDEN);
    // Replaying the base claim signature as owner attestation: refused.
    assert_eq!(
        send_with_stamp(Some(claim_sig)).await,
        StatusCode::FORBIDDEN
    );
    // Valid domain-separated owner attestation: accepted for read-only options.
    let valid_stamp = relay::sign_diagnostic_owner(credential, &claim);
    assert_eq!(
        send_with_stamp(Some(valid_stamp.clone())).await,
        StatusCode::OK
    );

    // Mixed-version safety: a legacy forwarder that stamps only HEADER_RELAY_DIAGNOSTIC_OWNER
    // without HEADER_RELAY_DIAGNOSTIC_APPROVAL is refused on POST /send and POST /download.
    use lucidos_gateway_stamp::owner_approval::{
        body_sha256_hex, REASON_APPROVAL_ATTESTATION_REQUIRED, REASON_APPROVAL_SIGNATURE_INVALID,
    };
    let export_body =
        r#"{"source":"broken","destination":{"kind":"workspace","workspace":"broken"}}"#;
    let export_digest = body_sha256_hex(export_body.as_bytes());
    let post_export = |verb: &str, approval_stamp: Option<(String, String)>| {
        let router = b_router.clone();
        let headers = base_headers.clone();
        let owner_stamp = valid_stamp.clone();
        let path = format!("{GATEWAY_API_PREFIX}{ADMIN_PATH}/diagnostic-bundles/{verb}");
        async move {
            let mut req = axum::http::Request::post(path)
                .header(HEADER_GATEWAY_CREDENTIAL, credential)
                .header(header::CONTENT_TYPE, "application/json")
                .header(relay::HEADER_RELAY_DIAGNOSTIC_OWNER, owner_stamp);
            for (k, v) in &headers {
                req = req.header(k, v);
            }
            if let Some((stamp, nonce)) = approval_stamp {
                req = req
                    .header(relay::HEADER_RELAY_DIAGNOSTIC_APPROVAL, stamp)
                    .header(relay::HEADER_RELAY_DIAGNOSTIC_APPROVAL_NONCE, nonce);
            }
            router
                .oneshot(req.body(Body::from(export_body)).unwrap())
                .await
                .unwrap()
        }
    };
    let test_nonce = "hop-nonce-0123456789abcdef";
    for verb in ["send", "download"] {
        let res = post_export(verb, None).await;
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "missing approval {verb}"
        );
        let body: Value =
            serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 2048).await.unwrap())
                .unwrap();
        assert_eq!(body["reason"], REASON_APPROVAL_ATTESTATION_REQUIRED);
        assert_eq!(body["changed"], false);

        // Replaying the owner stamp, wrong action, wrong body digest, or wrong nonce is refused.
        let wrong_action = if verb == "send" { "download" } else { "send" };
        for bad in [
            (valid_stamp.clone(), test_nonce.to_string()),
            (
                relay::sign_diagnostic_approval(
                    credential,
                    &claim,
                    wrong_action,
                    &export_digest,
                    test_nonce,
                ),
                test_nonce.to_string(),
            ),
            (
                relay::sign_diagnostic_approval(
                    credential,
                    &claim,
                    verb,
                    &body_sha256_hex(b"tampered"),
                    test_nonce,
                ),
                test_nonce.to_string(),
            ),
            (
                relay::sign_diagnostic_approval(
                    credential,
                    &claim,
                    verb,
                    &export_digest,
                    test_nonce,
                ),
                "different-nonce-0123456789".to_string(),
            ),
        ] {
            let res = post_export(verb, Some(bad)).await;
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "bad approval {verb}");
        }
    }

    // Valid body-, action-, and nonce-bound approval stamp succeeds once on download,
    // and replaying the same stamped request within the claim window is refused.
    let valid_download_approval =
        relay::sign_diagnostic_approval(credential, &claim, "download", &export_digest, test_nonce);
    let res = post_export(
        "download",
        Some((valid_download_approval.clone(), test_nonce.to_string())),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let replay = post_export(
        "download",
        Some((valid_download_approval, test_nonce.to_string())),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);
    let replay_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(replay.into_body(), 2048)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay_body["reason"], REASON_APPROVAL_SIGNATURE_INVALID);
    assert_eq!(replay_body["changed"], false);

    // Valid single-use send approval stamp is also refused on replay.
    let send_nonce = "hop-send-nonce-0123456789ab";
    let valid_send_approval =
        relay::sign_diagnostic_approval(credential, &claim, "send", &export_digest, send_nonce);
    let first_send = post_export(
        "send",
        Some((valid_send_approval.clone(), send_nonce.to_string())),
    )
    .await;
    assert_ne!(
        first_send.status(),
        StatusCode::FORBIDDEN,
        "first send passes approval gate"
    );
    let replay_send =
        post_export("send", Some((valid_send_approval, send_nonce.to_string()))).await;
    assert_eq!(replay_send.status(), StatusCode::FORBIDDEN);
    let replay_send_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(replay_send.into_body(), 2048)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        replay_send_body["reason"],
        REASON_APPROVAL_SIGNATURE_INVALID
    );
    assert_eq!(replay_send_body["changed"], false);
}

#[tokio::test]
async fn binary_attachment_passthrough_is_limited_to_diagnostic_download_and_refuses_html() {
    use crate::gateway_protocol::{ADMIN_PATH, GATEWAY_API_PREFIX, GATEWAY_PROTOCOL};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let status_case = Arc::new(AtomicUsize::new(0));
    let status_case_clone = status_case.clone();
    let download_case = Arc::new(AtomicUsize::new(0));
    let case_clone = download_case.clone();
    let b = Router::new()
        .route(
            &format!("{GATEWAY_API_PREFIX}{ADMIN_PATH}/control/gateway/status"),
            axum::routing::get(move || {
                let idx = status_case_clone.fetch_add(1, Ordering::SeqCst);
                async move {
                    match idx {
                        0 => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/octet-stream")
                            .header(
                                header::CONTENT_DISPOSITION,
                                "attachment; filename=unexpected.bin",
                            )
                            .body(Body::from(vec![1u8, 2, 3]))
                            .unwrap(),
                        1 => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(
                                header::CONTENT_DISPOSITION,
                                "attachment; filename=untyped.bin",
                            )
                            .body(Body::from(vec![1u8, 2, 3]))
                            .unwrap(),
                        2 => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/plain")
                            .header(
                                header::CONTENT_DISPOSITION,
                                "attachment; filename=unexpected.txt",
                            )
                            .body(Body::from("hello"))
                            .unwrap(),
                        _ => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                            .body(Body::from("{}\n"))
                            .unwrap(),
                    }
                }
            }),
        )
        .route(
            &format!("{GATEWAY_API_PREFIX}{ADMIN_PATH}/diagnostic-bundles/download"),
            axum::routing::post(move || {
                let idx = case_clone.fetch_add(1, Ordering::SeqCst);
                async move {
                    match idx {
                        0 => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/html")
                            .header(header::CONTENT_DISPOSITION, "attachment; filename=bad.html")
                            .body(Body::from(&b"<html></html>"[..]))
                            .unwrap(),
                        1 => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/javascript")
                            .header(header::CONTENT_DISPOSITION, "attachment; filename=bad.js")
                            .body(Body::from(&b"alert(1)"[..]))
                            .unwrap(),
                        2 => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/zstd")
                            .header(header::CONTENT_DISPOSITION, "inline")
                            .body(Body::from(vec![0u8, 1, 2]))
                            .unwrap(),
                        _ => axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(
                                header::CONTENT_DISPOSITION,
                                "attachment; filename=untyped.zst",
                            )
                            .body(Body::from(vec![0u8, 1, 2]))
                            .unwrap(),
                    }
                }
            }),
        );
    let _server = lucidos_local_token::test_support::serve_https(b);
    let port = _server.port();

    let dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    a.remote_gateways()
        .add(RemoteGateway {
            name: "cloud".into(),
            address: format!("https://localhost:{port}"),
            pairing_id: "p1".into(),
            credential: "gw-cred".into(),
            added_at: "2020-01-01T00:00:00Z".into(),
            gateway_protocol: GATEWAY_PROTOCOL,
            headers: Default::default(),
            gateway_id: None,
            rotation: Default::default(),
            return_access: None,
            trusted_pairing: false,
        })
        .unwrap();
    a.seed_device_for_test(auth::PairedDevice {
        id: "device-1".into(),
        label: "My Mac".into(),
        credential_digest: auth::digest("cred-abc"),
        paired_at: "2020-01-01T00:00:00Z".into(),
        last_seen_at: None,
    })
    .unwrap();

    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    use lucidos_gateway_stamp::owner_approval::{
        body_sha256_hex, OwnerApprovalBinding, OwnerApprovalCardKind, HEADER_APPROVAL_KEY_ID,
        HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE, HEADER_APPROVAL_TIMESTAMP,
    };
    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::{Signature, SigningKey};
    use p256::pkcs8::EncodePublicKey;

    let signing_key = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let spki = signing_key.verifying_key().to_public_key_der().unwrap();
    let key_id = "ak_admin_hop_binary".to_string();
    a.approval_keys()
        .register_local(
            "device-1",
            &key_id,
            &STANDARD.encode(spki.as_bytes()),
            chrono::Utc::now().timestamp(),
        )
        .unwrap();
    let nonce_seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1));

    let call = |method: &'static str, rest: &str| {
        let a = a.clone();
        let key_id = key_id.clone();
        let signing_key = signing_key.clone();
        let nonce_seq = nonce_seq.clone();
        let uri = format!("/~/api/v1/remote-gateways/cloud/admin{rest}");
        let is_download = rest == "/diagnostic-bundles/download";
        async move {
            let mut b = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header(
                    header::COOKIE,
                    format!("{}=cred-abc", a.device_cookie_name()),
                )
                .header(header::ACCEPT, "application/x-ndjson");
            let body = if is_download {
                let raw = r#"{"source":"broken","destination":{"kind":"workspace","workspace":"broken"}}"#;
                let nonce = format!(
                    "admin_bin_nonce_{:012x}",
                    nonce_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                );
                let ts = chrono::Utc::now().timestamp() as u64;
                let digest = body_sha256_hex(raw.as_bytes());
                let binding = OwnerApprovalBinding {
                    card_kind: OwnerApprovalCardKind::DiagnosticDownload,
                    thread_id: "broken@p1",
                    card_or_request_id: &digest,
                    decision: "download",
                    persist_scope: "",
                    always_deny: false,
                };
                let sig: Signature =
                    signing_key.sign(&binding.canonical_client_payload(&nonce, ts));
                b = b
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(HEADER_APPROVAL_KEY_ID, &key_id)
                    .header(HEADER_APPROVAL_NONCE, nonce)
                    .header(HEADER_APPROVAL_TIMESTAMP, ts.to_string())
                    .header(HEADER_APPROVAL_SIGNATURE, STANDARD.encode(sig.to_bytes()));
                Body::from(raw)
            } else {
                Body::empty()
            };
            let req = b.body(body).unwrap();
            let res = crate::server::gateway_router(a).oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };

    // Attachments and NDJSON on an unrelated admin route are refused.
    for _ in 0..4 {
        let (status, body) = call("GET", "/control/gateway/status").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["reason_kind"], REASON_UNEXPECTED_ANSWER);
    }

    // HTML, JS, inline zstd, and untyped attachments on diagnostic download are refused.
    for _ in 0..4 {
        let (status, body) = call("POST", "/diagnostic-bundles/download").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["reason_kind"], REASON_UNEXPECTED_ANSWER);
    }
}
