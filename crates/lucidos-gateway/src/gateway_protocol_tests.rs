use super::*;
use crate::pairing;
use axum::body::Body;
use axum::http::Request as HttpRequest;
use serde_json::{json, Value};
use tower::ServiceExt as _;

#[tokio::test]
async fn return_routes_and_receipts_require_the_current_pairing() {
    let (state, _dir) = gateway();
    let store = state.paired_gateways();
    let secret = store
        .mint_secret(None, Default::default(), pairing::Minter::PairedDevice)
        .unwrap();
    let GatewayRedemption::Paired {
        pairing_id,
        credential,
    } = store
        .redeem(&secret, None, OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!()
    };
    let path = format!("{GATEWAY_API_PREFIX}/return-route");
    let router = axum::Router::new().route(
        crate::peers::GATEWAY_HEALTH_PATH,
        get(|headers: axum::http::HeaderMap| async move {
            assert!(!headers.contains_key(HEADER_GATEWAY_CREDENTIAL));
            assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
            assert!(!headers.contains_key(axum::http::header::COOKIE));
            Json(json!({"role":"gateway", "instance_id":"registering-process"}))
        }),
    );
    let port = lucidos_local_token::test_support::serve_https(router).port();
    let route =
        |address: &str| json!({"grant_id":"grant-a", "gateway_id":"gateway-a", "address":address});
    let address = format!("https://localhost:{port}");
    assert_eq!(
        call(&state, "PUT", &path, &[], Some(route(&address)))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let credential_header = (HEADER_GATEWAY_CREDENTIAL, credential.as_str());
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unreachable = format!("https://{}", closed.local_addr().unwrap());
    drop(closed);
    for (candidate, instance, expected) in [
        (
            "http://gateway.example.com",
            "registering-process",
            StatusCode::BAD_REQUEST,
        ),
        (
            unreachable.as_str(),
            "registering-process",
            StatusCode::FAILED_DEPENDENCY,
        ),
        (
            address.as_str(),
            "wrong-process",
            StatusCode::FAILED_DEPENDENCY,
        ),
    ] {
        let headers = [credential_header, ("x-lucidos-return-instance", instance)];
        let (status, body) = call(&state, "PUT", &path, &headers, Some(route(candidate))).await;
        assert_eq!(status, expected);
        if expected == StatusCode::FAILED_DEPENDENCY {
            assert_eq!(
                body["error"],
                "The return address did not answer as the registering gateway."
            );
        }
        assert!(store.list()[0].return_route.is_none());
    }
    let headers = [
        credential_header,
        ("x-lucidos-return-instance", "registering-process"),
    ];
    assert_eq!(
        call(&state, "PUT", &path, &headers, Some(route(&address)))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        PairedGatewayStore::load(store.path.clone()).unwrap().list()[0]
            .return_route
            .as_ref()
            .unwrap()
            .gateway_id,
        "gateway-a"
    );
    let receipt = store
        .with_return_receipts(&pairing_id, "grant-a", |receipts| {
            receipts.issue(
                &pairing_id,
                "grant-a",
                r#"{"operation":"attested"}"#.into(),
                lucidos_gateway_stamp::now_unix(),
            )
        })
        .unwrap()
        .unwrap();
    let path = format!("{GATEWAY_API_PREFIX}/return-receipts/{receipt}");
    let (status, answer) = call(
        &state,
        "POST",
        &path,
        &[(HEADER_GATEWAY_CREDENTIAL, &credential)],
        Some(json!({"grant_id":"grant-a"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["operation"], "attested");
    assert_eq!(
        call(
            &state,
            "POST",
            &path,
            &[(HEADER_GATEWAY_CREDENTIAL, &credential)],
            Some(json!({"grant_id":"grant-a"}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    store.unpair(&pairing_id).unwrap();
    assert!(store
        .with_return_receipts(&pairing_id, "grant-a", |_| ())
        .is_err());
}

fn gateway() -> (GatewayState, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
    (state, dir)
}

async fn call(
    state: &GatewayState,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_from(state, None, method, path, headers, body).await
}

async fn call_from(
    state: &GatewayState,
    peer: Option<pairing::Peer>,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = HttpRequest::builder().method(method).uri(path);
    if let Some(peer) = peer {
        builder = builder.extension(peer);
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = crate::server::gateway_router(state.clone())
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

const LOCAL: (&str, &str) = (auth::HEADER_LOCAL_TOKEN, "test-local-token");

fn pair_path() -> String {
    format!("{GATEWAY_API_PREFIX}{PAIR_PATH}")
}

fn pairing_path() -> String {
    format!("{GATEWAY_API_PREFIX}{PAIRING_PATH}")
}

async fn pair_a_gateway(state: &GatewayState) -> PairAnswer {
    let code = state
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let (status, body) = call(
        state,
        "POST",
        &pair_path(),
        &[],
        Some(json!({ "code": code, "label": "Lucidos on a" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_value(body).unwrap()
}

#[test]
fn the_namespace_is_matched_on_whole_segments() {
    assert!(is_gateway_api_path("/~/api/gateway"));
    assert!(is_gateway_api_path("/~/api/gateway/v1/pair"));
    assert!(is_gateway_api_path("/~/api/gateway/v2/anything"));
    assert!(!is_gateway_api_path("/~/api/gatewayx/v1/pair"));
    assert!(!is_gateway_api_path("/~/api/v1/auth/pair"));
    assert!(!is_gateway_api_path("/dev/~/api/gateway/v1/pair"));
}

#[test]
fn a_listed_workspace_reads_with_or_without_an_unread_count() {
    let older: ListedWorkspace =
        serde_json::from_value(json!({"id": "w1", "name": "Work", "health": "healthy"})).unwrap();
    assert_eq!(older.unread_count, None);

    let newer: ListedWorkspace = serde_json::from_value(
        json!({"id": "w1", "name": "Work", "health": "healthy", "unread_count": 3}),
    )
    .unwrap();
    assert_eq!(newer.unread_count, Some(3));
    assert_eq!(serde_json::to_value(&newer).unwrap()["unread_count"], 3);
    assert!(serde_json::to_value(&older)
        .unwrap()
        .get("unread_count")
        .is_none());
}

#[tokio::test]
async fn health_names_the_gateway_protocol() {
    let (state, _dir) = gateway();
    let (status, body) = call(&state, "GET", crate::peers::GATEWAY_HEALTH_PATH, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["gateway_protocol"], json!(GATEWAY_PROTOCOL));
    assert!(body.get("gateway_id").is_none());
    assert!(!body.to_string().contains(state.gateway_id()));
}

#[tokio::test]
async fn a_gateway_code_pairs_a_gateway_that_can_then_name_its_pairing() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    assert_eq!(answer.gateway_protocol, GATEWAY_PROTOCOL);
    assert_eq!(answer.gateway_id.as_deref(), Some(state.gateway_id()));

    let (status, body) = call(
        &state,
        "GET",
        &pairing_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pairing_id"], json!(answer.pairing_id));
    assert_eq!(body["label"], json!("Lucidos on a"));
    assert_eq!(body["gateway_id"], json!(state.gateway_id()));
}

#[tokio::test]
async fn the_label_on_the_code_wins_over_the_one_the_gateway_offers() {
    let (state, _dir) = gateway();
    let code = state
        .paired_gateways()
        .mint_secret(
            Some("cloud box".to_string()),
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let (status, _) = call(
        &state,
        "POST",
        &pair_path(),
        &[],
        Some(json!({ "code": code, "label": "Lucidos on a" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state.paired_gateways().list()[0].label, "cloud box");
}

#[tokio::test]
async fn a_device_code_never_pairs_a_gateway() {
    let (state, _dir) = gateway();
    let device_code = state
        .mint_pairing(crate::pairing::PairingIntent::default())
        .unwrap()
        .secret;
    let (status, _) = call(
        &state,
        "POST",
        &pair_path(),
        &[],
        Some(json!({ "code": device_code })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(state.paired_gateways().list().is_empty());

    let (status, _) = call(
        &state,
        "POST",
        "/~/api/v1/auth/pair",
        &[],
        Some(json!({ "code": device_code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_gateway_code_never_pairs_a_device() {
    let (state, _dir) = gateway();
    let gateway_code = state
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let (status, _) = call(
        &state,
        "POST",
        "/~/api/v1/auth/pair",
        &[],
        Some(json!({ "code": gateway_code })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(state.paired_devices().devices.is_empty());

    let (status, _) = call(
        &state,
        "POST",
        &pair_path(),
        &[],
        Some(json!({ "code": gateway_code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the device path never spent it");
}

#[tokio::test]
async fn a_gateway_code_works_once() {
    let (state, _dir) = gateway();
    let code = state
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let path = pair_path();
    let pair = || call(&state, "POST", &path, &[], Some(json!({ "code": code })));
    assert_eq!(pair().await.0, StatusCode::OK);
    assert_eq!(pair().await.0, StatusCode::BAD_REQUEST);
    assert_eq!(state.paired_gateways().list().len(), 1);
}

#[tokio::test]
async fn gateway_calls_refuse_anything_but_a_current_gateway_credential() {
    let (state, _dir) = gateway();
    pair_a_gateway(&state).await;
    let device = match state.redeem_pairing(
        &state
            .mint_pairing(crate::pairing::PairingIntent::default())
            .unwrap()
            .secret,
        crate::pairing::PairingChannel::Public,
        None,
        None,
    ) {
        Ok(crate::server::PairingOutcome::Paired(crate::server::PairedDevice {
            credential,
            ..
        })) => credential,
        _ => panic!("the device did not pair"),
    };
    let device_cookie = format!("{}={device}", state.device_cookie_name());

    for headers in [
        vec![],
        vec![(HEADER_GATEWAY_CREDENTIAL, "not-a-credential")],
        vec![("cookie", device_cookie.as_str())],
        vec![(HEADER_GATEWAY_CREDENTIAL, device.as_str())],
        vec![LOCAL],
    ] {
        let (status, _) = call(&state, "GET", &pairing_path(), &headers, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{headers:?}");
    }
}

#[tokio::test]
async fn a_gateway_credential_never_authorizes_a_device_route() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let as_cookie = format!("{}={}", state.device_cookie_name(), answer.credential);
    for path in [
        "/~/api/v1/auth/devices",
        "/~/api/v1/auth/gateways",
        "/~/api/v1/remote-gateways",
        "/~/api/v1/control/workspaces",
    ] {
        for header in [
            (HEADER_GATEWAY_CREDENTIAL, answer.credential.as_str()),
            ("cookie", as_cookie.as_str()),
        ] {
            let (status, _) = call(&state, "GET", path, &[header], None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {}", header.0);
        }
    }
}

#[tokio::test]
async fn unpair_on_b_refuses_the_very_next_call() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let (status, _) = call(
        &state,
        "DELETE",
        &format!("/~/api/v1/auth/gateways/{}", answer.pairing_id),
        &[LOCAL],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = call(
        &state,
        "GET",
        &pairing_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_ended_pairing_takes_its_relayed_users() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let seen = lucidos_gateway_base::gateway_event_log::RelayedDevice {
        device_id: crate::relay::namespaced_device_id(&answer.pairing_id, "d1"),
        user_id: crate::relay::namespaced_device_id(&answer.pairing_id, "op"),
        name: "Sam".into(),
        via: "laptop".into(),
        emails: vec![],
        label: "Phone".into(),
    };
    state
        .record(|d| Ok(d.relayed_seen(seen).into_iter().collect()))
        .unwrap()
        .unwrap();
    let (status, _) = call(
        &state,
        "DELETE",
        &pairing_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(state.directory().relayed.is_empty());
}

#[tokio::test]
async fn a_retried_unpair_still_forgets_the_relayed_users() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let seen = lucidos_gateway_base::gateway_event_log::RelayedDevice {
        device_id: crate::relay::namespaced_device_id(&answer.pairing_id, "d1"),
        user_id: crate::relay::namespaced_device_id(&answer.pairing_id, "op"),
        name: "Sam".into(),
        via: "laptop".into(),
        emails: vec![],
        label: "Phone".into(),
    };
    state
        .record(|d| Ok(d.relayed_seen(seen).into_iter().collect()))
        .unwrap()
        .unwrap();
    assert!(state.paired_gateways().unpair(&answer.pairing_id).unwrap());
    let (status, _) = call(
        &state,
        "DELETE",
        &format!("/~/api/v1/auth/gateways/{}", answer.pairing_id),
        &[LOCAL],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(state.directory().relayed.is_empty());
}

#[tokio::test]
async fn a_gateway_may_end_its_own_pairing() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let (status, _) = call(
        &state,
        "DELETE",
        &pairing_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(state.paired_gateways().list().is_empty());
}

#[tokio::test]
async fn b_lists_its_paired_gateways_without_credentials() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let (status, body) = call(&state, "GET", "/~/api/v1/auth/gateways", &[LOCAL], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["id"], json!(answer.pairing_id));
    assert!(body[0].get("credential_digest").is_none());
    assert!(!body.to_string().contains(&answer.credential));
}

#[tokio::test]
async fn minting_a_gateway_code_needs_a_paired_caller() {
    let (state, _dir) = gateway();
    let (status, _) = call(
        &state,
        "POST",
        "/~/api/v1/auth/gateway-pairing-code",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(
        &state,
        "POST",
        "/~/api/v1/auth/gateway-pairing-code",
        &[LOCAL],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(crate::pairing::valid_pairing_secret(
        body["code"].as_str().unwrap(),
        crate::pairing::PairingKind::Gateway
    )
    .is_some());
}

#[tokio::test]
async fn the_store_keeps_a_digest_never_the_credential() {
    let (state, dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let file = std::fs::read_to_string(paired_gateways_path(&dir.path().join("state"))).unwrap();
    assert!(!file.contains(&answer.credential));
    assert!(file.contains(&auth::digest(&answer.credential)));
}

#[tokio::test]
async fn an_unrouted_gateway_call_is_a_404_not_the_picker() {
    let (state, _dir) = gateway();
    for path in [
        "/~/api/gateway/v1/nope",
        "/~/api/gateway/v2/pairing",
        "/~/api/gateway",
    ] {
        let (status, body) = call(&state, "GET", path, &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(body["error"].is_string(), "{path} answered {body}");
    }
}

#[test]
fn a_failed_save_records_no_pairing() {
    use crate::remote_gateways::tests::ReadOnlyDir;
    let dir = tempfile::tempdir().unwrap();
    let store = PairedGatewayStore::load(paired_gateways_path(dir.path())).unwrap();
    let code = store
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    {
        let _locked = ReadOnlyDir::new(dir.path());
        assert!(store
            .redeem(&code, Some("A"), crate::pairing::OwnerGate::NoDevicePaired)
            .is_err());
    }
    assert!(store.list().is_empty());
}

const DEVICE_PAIR: &str = "/~/api/v1/auth/pair";

fn peer_at(remote: &str, public_listener: bool) -> Option<pairing::Peer> {
    Some(pairing::Peer {
        remote: remote.parse().unwrap(),
        local: "127.0.0.1:5252".parse().unwrap(),
        public_listener,
    })
}

fn lan_peer(last: u8) -> Option<pairing::Peer> {
    Some(pairing::Peer {
        remote: format!("192.168.1.{last}:40000").parse().unwrap(),
        local: "192.168.1.5:5252".parse().unwrap(),
        public_listener: false,
    })
}

async fn mint_device(state: &GatewayState) -> (String, String) {
    let (status, body) = call(state, "POST", "/~/api/v1/auth/pairing-code", &[LOCAL], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (
        body["code"].as_str().unwrap().to_string(),
        body["secret"].as_str().unwrap().to_string(),
    )
}

fn wrong_short(code: &str) -> &'static str {
    if code == "00000000" {
        "00000001"
    } else {
        "00000000"
    }
}

#[tokio::test]
async fn a_typed_code_through_a_tunnel_is_refused_and_spends_nothing() {
    let (state, _dir) = gateway();
    let (code, secret) = mint_device(&state).await;
    let loopback = peer_at("127.0.0.1:50000", false);
    for header in ["cf-connecting-ip", "x-forwarded-for", "forwarded", "cf-ray"] {
        let (status, body) = call_from(
            &state,
            loopback,
            "POST",
            DEVICE_PAIR,
            &[("host", "127.0.0.1:5252"), (header, "203.0.113.9")],
            Some(json!({ "code": code })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{header}");
        assert_eq!(
            body["error"],
            json!(crate::auth_api::PUBLIC_SHORT_CODE_REFUSAL)
        );
    }
    let (status, _) = call_from(
        &state,
        peer_at("127.0.0.1:50000", true),
        "POST",
        DEVICE_PAIR,
        &[("host", "127.0.0.1:5282")],
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the public listener");
    assert!(state.paired_devices().devices.is_empty());

    let (status, _) = call_from(
        &state,
        loopback,
        "POST",
        DEVICE_PAIR,
        &[
            ("host", "lucidos.example.com"),
            ("cf-connecting-ip", "203.0.113.9"),
        ],
        Some(json!({ "code": secret })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the long secret pairs through a tunnel"
    );

    let (status, body) = call_from(
        &state,
        loopback,
        "POST",
        DEVICE_PAIR,
        &[("host", "lucidos.example.com"), ("cf-ray", "test")],
        Some(json!({ "code": secret })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], crate::auth_api::REJECTED_PAIRING_SECRET);
}

#[tokio::test]
async fn a_typed_code_pairs_on_the_lan_and_never_from_loopback() {
    let (state, _dir) = gateway();
    let (code, _) = mint_device(&state).await;
    let (status, body) = call_from(
        &state,
        lan_peer(20),
        "POST",
        DEVICE_PAIR,
        &[("host", "192.168.1.5:5252")],
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (state, _dir) = gateway();
    let (code, secret) = mint_device(&state).await;
    let loopback = peer_at("127.0.0.1:50000", false);
    let (status, body) = call_from(
        &state,
        loopback,
        "POST",
        DEVICE_PAIR,
        &[("host", "localhost:5252")],
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"],
        json!(crate::auth_api::PUBLIC_SHORT_CODE_REFUSAL)
    );
    let (status, body) = call_from(
        &state,
        loopback,
        "POST",
        DEVICE_PAIR,
        &[("host", "localhost:5252")],
        Some(json!({ "code": secret })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn one_lan_device_flooding_costs_another_nothing() {
    let (state, _dir) = gateway();
    let (code, _) = mint_device(&state).await;
    let mut throttled = false;
    for _ in 0..200 {
        let (status, _) = call_from(
            &state,
            lan_peer(66),
            "POST",
            DEVICE_PAIR,
            &[],
            Some(json!({ "code": wrong_short(&code) })),
        )
        .await;
        throttled |= status == StatusCode::TOO_MANY_REQUESTS;
    }
    assert!(throttled, "the flooding device met its own cap");
    let (status, body) = call_from(
        &state,
        lan_peer(7),
        "POST",
        DEVICE_PAIR,
        &[],
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_flood_through_the_routes_never_refuses_a_correct_secret() {
    let (state, _dir) = gateway();
    let (code, device_secret) = mint_device(&state).await;
    let gateway_secret = state
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    for n in 0..1_000u32 {
        let remote = format!("10.0.{}.{}:4000", n / 250, n % 250);
        let peer = Some(pairing::Peer {
            remote: remote.parse().unwrap(),
            local: "10.0.9.9:5252".parse().unwrap(),
            public_listener: n % 2 == 0,
        });
        let guess = if n % 2 == 0 {
            json!({ "code": wrong_short(&code) })
        } else {
            json!({ "code": format!("ldp_{:026}", n).replace('0', "a").replace('1', "b") })
        };
        let (status, _) = call_from(&state, peer, "POST", DEVICE_PAIR, &[], Some(guess)).await;
        assert_ne!(status, StatusCode::OK);
        let gateway_guess = json!({ "code": format!("lgp_{:026}", n).replace('0', "a") });
        let (status, _) =
            call_from(&state, peer, "POST", &pair_path(), &[], Some(gateway_guess)).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "never a 429 on the gateway route"
        );
    }
    let (status, _) = call(
        &state,
        "POST",
        DEVICE_PAIR,
        &[],
        Some(json!({ "code": device_secret })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the device secret paired");
    let (status, _) = call(
        &state,
        "POST",
        &pair_path(),
        &[],
        Some(json!({ "code": gateway_secret })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the gateway secret paired");
}

#[tokio::test]
async fn a_flood_before_any_code_is_minted_costs_the_first_code_nothing() {
    let (state, _dir) = gateway();
    for _ in 0..100 {
        let (status, _) = call_from(
            &state,
            lan_peer(9),
            "POST",
            DEVICE_PAIR,
            &[],
            Some(json!({ "code": "00000000" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (code, _) = mint_device(&state).await;
    let (status, body) = call_from(
        &state,
        lan_peer(9),
        "POST",
        DEVICE_PAIR,
        &[],
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_qr_carries_the_long_secret_never_the_short_code() {
    let (state, _dir) = gateway();
    let (status, body) = call(
        &state,
        "POST",
        "/~/api/v1/auth/pairing-code?origin=https://mac.example.ts.net",
        &[LOCAL],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let url = body["pair_url"].as_str().unwrap();
    assert!(url.contains("/~/#pair="), "{url}");
    assert!(!url.contains('?'), "{url}");
    assert!(url.ends_with(body["secret"].as_str().unwrap()), "{url}");
    assert!(!url.contains(body["code"].as_str().unwrap()), "{url}");
}

#[test]
fn rotation_survives_reload_and_first_new_use_revokes_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let path = paired_gateways_path(dir.path());
    let store = PairedGatewayStore::load(path.clone()).unwrap();
    let code = store
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired { credential, .. } = store
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!()
    };
    let headers = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_GATEWAY_CREDENTIAL, value.parse().unwrap());
        headers
    };
    let candidate = auth::mint_credential().unwrap();
    store.rotate(&headers(&credential), &candidate).unwrap();
    store.rotate(&headers(&credential), &candidate).unwrap();
    let store = PairedGatewayStore::load(path.clone()).unwrap();
    assert!(store.authorize(&headers(&credential)).unwrap().is_some());
    assert!(store.authorize(&headers(&candidate)).unwrap().is_some());
    let store = PairedGatewayStore::load(path).unwrap();
    assert!(store.authorize(&headers(&credential)).unwrap().is_none());
    assert!(store.authorize(&headers(&candidate)).unwrap().is_some());
    assert!(store.list()[0].last_used_at.is_some());
}

#[test]
fn rotation_expiry_revocation_and_persistence_failure_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = paired_gateways_path(dir.path());
    let store = PairedGatewayStore::load(path.clone()).unwrap();
    let code = store
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired {
        credential,
        pairing_id,
    } = store
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!()
    };
    let headers = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_GATEWAY_CREDENTIAL, value.parse().unwrap());
        headers
    };
    let candidate = auth::mint_credential().unwrap();
    assert!(!store.rotate(&headers("wrong"), &candidate).unwrap());
    assert!(store.rotate(&headers(&credential), "short").is_err());
    assert!(store.rotate(&headers(&credential), &candidate).unwrap());
    assert!(store
        .rotate(&headers(&credential), &auth::mint_credential().unwrap())
        .is_err());
    store
        .write(|data| {
            data.gateways[0]
                .previous_credential
                .as_mut()
                .unwrap()
                .expires_at = 0
        })
        .unwrap();
    assert!(store.authorize(&headers(&credential)).unwrap().is_none());
    assert!(store.authorize(&headers(&candidate)).unwrap().is_some());
    store
        .write(|data| data.gateways[0].last_used_at = None)
        .unwrap();
    let before = store.list();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(store
        .rotate(&headers(&candidate), &auth::mint_credential().unwrap())
        .is_err());
    assert!(store.authorize(&headers(&candidate)).is_err());
    assert_eq!(store.list(), before);
    std::fs::remove_dir(&path).unwrap();
    assert!(store.unpair(&pairing_id).unwrap());
    assert!(!store
        .rotate(&headers(&candidate), &auth::mint_credential().unwrap())
        .unwrap());
}

#[tokio::test]
async fn rotation_route_authenticates_without_consuming_the_overlap() {
    let (state, _dir) = gateway();
    let code = state
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired { credential, .. } = state
        .paired_gateways()
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!()
    };
    let candidate = auth::mint_credential().unwrap();
    let path = format!("{GATEWAY_API_PREFIX}{ROTATE_PATH}");
    for _ in 0..2 {
        let (status, _) = call(
            &state,
            "POST",
            &path,
            &[(HEADER_GATEWAY_CREDENTIAL, &credential)],
            Some(json!({"candidate":candidate})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (status, _) = call(
        &state,
        "POST",
        &path,
        &[],
        Some(json!({"candidate":candidate})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[test]
fn recent_gateway_use_does_not_rewrite_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = paired_gateways_path(dir.path());
    let store = PairedGatewayStore::load(path.clone()).unwrap();
    let code = store
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired { credential, .. } = store
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!()
    };
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_GATEWAY_CREDENTIAL, credential.parse().unwrap());
    assert!(store.authorize(&headers).unwrap().is_some());
    let before = store.list();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(store.authorize(&headers).unwrap().is_some());
    assert_eq!(store.list(), before);
}

#[test]
fn older_pair_answers_have_no_durable_identity() {
    let answer: PairAnswer = serde_json::from_value(json!({
        "pairing_id": "p", "credential": "c", "gateway_protocol": 1
    }))
    .unwrap();
    assert_eq!(answer.gateway_id, None);
}

#[tokio::test]
async fn durable_identity_requires_pairing_authentication() {
    let (state, _dir) = gateway();
    let (status, body) = call(&state, "GET", &pairing_path(), &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!body.to_string().contains(state.gateway_id()));
}

#[tokio::test]
async fn gateway_state_reloads_the_same_durable_identity() {
    let (state, dir) = gateway();
    let identity = state.gateway_id().to_string();
    drop(state);
    let reloaded = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
    assert_eq!(reloaded.gateway_id(), identity);
    assert_eq!(
        pair_a_gateway(&reloaded).await.gateway_id.as_deref(),
        Some(identity.as_str())
    );
    let (other, _other_dir) = gateway();
    assert_ne!(other.gateway_id(), identity);
}

fn revocations_path() -> String {
    format!("{GATEWAY_API_PREFIX}{REVOCATIONS_PATH}")
}

fn relayed_tombstones(state: &GatewayState) -> Vec<String> {
    state
        .directory()
        .tombstones
        .into_iter()
        .filter_map(|t| match t {
            lucidos_gateway_base::gateway_event_log::Tombstone::Relayed { id } => Some(id),
            _ => None,
        })
        .collect()
}

fn signal_counter(
    state: &GatewayState,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    tempfile::TempDir,
) {
    use lucidos_gateway_base::engine_hop::test_engine;
    let dir = test_engine::scratch();
    let signals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = signals.clone();
    let engine = axum::Router::new().fallback(move |req: axum::extract::Request| {
        if req.uri().path() == "/api/v1/operators/changed" {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        async { StatusCode::NO_CONTENT }
    });
    state.set_route_for_test("dev", test_engine::serve(&dir, engine));
    (signals, dir)
}

async fn signals_reach(signals: &std::sync::atomic::AtomicUsize, expected: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while signals.load(std::sync::atomic::Ordering::SeqCst) < expected {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the engine got the signal");
}

#[tokio::test]
async fn a_paired_gateway_revokes_its_own_relayed_device_and_engines_hear_of_it() {
    let (state, _dir) = gateway();
    let (signals, _engine) = signal_counter(&state);
    let answer = pair_a_gateway(&state).await;
    let relayed = crate::relay::namespaced_device_id(&answer.pairing_id, "phone");
    state
        .record(|d| {
            Ok(
                d.relayed_seen(lucidos_gateway_base::gateway_event_log::RelayedDevice {
                    device_id: relayed.clone(),
                    user_id: crate::relay::namespaced_device_id(&answer.pairing_id, "op"),
                    name: "Sam".into(),
                    via: "laptop".into(),
                    emails: vec![],
                    label: "Phone".into(),
                })
                .into_iter()
                .collect(),
            )
        })
        .unwrap()
        .unwrap();
    signals_reach(&signals, 1).await;

    let (status, _) = call(
        &state,
        "POST",
        &revocations_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        Some(json!({ "device_ids": ["phone"] })),
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(relayed_tombstones(&state), vec![relayed]);
    assert!(state.directory().relayed.is_empty());
    signals_reach(&signals, 2).await;
}

#[tokio::test]
async fn a_revocation_needs_a_current_gateway_credential() {
    let (state, _dir) = gateway();
    pair_a_gateway(&state).await;
    for headers in [
        vec![],
        vec![(HEADER_GATEWAY_CREDENTIAL, "not-the-credential")],
    ] {
        let (status, _) = call(
            &state,
            "POST",
            &revocations_path(),
            &headers,
            Some(json!({ "device_ids": ["phone"] })),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(relayed_tombstones(&state).is_empty());
}

#[tokio::test]
async fn a_replayed_revocation_records_and_signals_nothing_new() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let credential = [(HEADER_GATEWAY_CREDENTIAL, answer.credential.as_str())];
    let body = json!({ "device_ids": ["phone", "phone", "tablet"] });
    assert_eq!(
        call(
            &state,
            "POST",
            &revocations_path(),
            &credential,
            Some(body.clone())
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (signals, _engine) = signal_counter(&state);
    let sequence = state.directory().sequence;

    let (status, _) = call(&state, "POST", &revocations_path(), &credential, Some(body)).await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(state.directory().sequence, sequence);
    assert_eq!(
        relayed_tombstones(&state),
        ["phone", "tablet"]
            .map(|id| crate::relay::namespaced_device_id(&answer.pairing_id, id))
            .to_vec()
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(signals.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_unusable_id_is_skipped_and_the_batch_still_acknowledged() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let other = crate::relay::namespaced_device_id("other-pairing", "phone");

    let (status, _) = call(
        &state,
        "POST",
        &revocations_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        Some(json!({ "device_ids": [other, "", "phone"] })),
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        relayed_tombstones(&state),
        vec![crate::relay::namespaced_device_id(
            &answer.pairing_id,
            "phone"
        )]
    );
}

#[tokio::test]
async fn a_revocation_under_a_forgotten_pairing_adds_nothing() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    state
        .record(|d| {
            Ok(d.pairing_forgotten(&answer.pairing_id)
                .into_iter()
                .collect())
        })
        .unwrap()
        .unwrap();

    let (status, _) = call(
        &state,
        "POST",
        &revocations_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        Some(json!({ "device_ids": ["phone"] })),
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(relayed_tombstones(&state).is_empty());
}

#[tokio::test]
async fn an_oversized_batch_is_refused_whole() {
    let (state, _dir) = gateway();
    let answer = pair_a_gateway(&state).await;
    let ids: Vec<String> = (0..=MAX_REVOCATIONS_PER_CALL)
        .map(|n| format!("d{n}"))
        .collect();

    let (status, _) = call(
        &state,
        "POST",
        &revocations_path(),
        &[(HEADER_GATEWAY_CREDENTIAL, &answer.credential)],
        Some(json!({ "device_ids": ids })),
    )
    .await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(relayed_tombstones(&state).is_empty());
}
