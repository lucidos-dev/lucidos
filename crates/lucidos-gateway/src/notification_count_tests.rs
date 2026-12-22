use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt as _;

use crate::server::GatewayState;
use lucidos_gateway_base::auth;
use lucidos_gateway_base::engine_hop::test_engine;

pub(crate) async fn install_inbox(state: &GatewayState, first_device: String) -> tempfile::TempDir {
    let dir = test_engine::scratch();
    let key = lucidos_gateway_stamp::StampKey::generate().unwrap();
    state.set_stamp_key_for_test("dev", key);
    let key = state.stamp_key("dev").unwrap();
    let app = Router::new().route(
        "/api/v1/notifications",
        get(move |headers: HeaderMap| {
            let key = key.clone();
            let first_device = first_device.clone();
            async move {
                let id = headers
                    .get(lucidos_gateway_base::auth::HEADER_DEVICE_ID)
                    .and_then(|v| v.to_str().ok());
                let count = match id {
                    None => 12,
                    Some(id) => {
                        let stamp = headers
                            .get(lucidos_gateway_stamp::HEADER_GATEWAY_STAMP)
                            .and_then(|v| v.to_str().ok())
                            .expect("an authenticated device probe is stamped");
                        assert!(key.verify_now(
                            stamp,
                            lucidos_gateway_stamp::Claim::Device {
                                workspace_id: "dev",
                                device_id: id,
                            }
                        ));
                        if id == first_device {
                            0
                        } else {
                            3
                        }
                    }
                };
                Json(json!({"notifications": [], "unread_count": count, "has_more": false}))
            }
        }),
    );
    state.set_route_for_test("dev", test_engine::serve(&dir, app));
    state.install_notification_stack_for_test(dir.path()).await;
    dir
}

pub(crate) async fn listing(state: &GatewayState, credential: &str) -> Value {
    let response = crate::server::gateway_router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/~/api/v1/control/workspaces")
                .header(
                    header::COOKIE,
                    format!("{}={credential}", state.device_cookie_name()),
                )
                .header(
                    lucidos_gateway_base::auth::HEADER_DEVICE_ID,
                    "spoofed-device",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap()
}

pub(crate) fn seed_device(state: &GatewayState, id: &str, credential: &str) {
    state
        .seed_device_for_test(auth::PairedDevice {
            id: id.into(),
            label: id.into(),
            credential_digest: auth::digest(credential),
            paired_at: "2020-01-01T00:00:00Z".into(),
            last_seen_at: None,
        })
        .unwrap();
}

#[tokio::test]
async fn device_unread_uses_each_authenticated_inbox_without_changing_the_shared_cache() {
    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
    seed_device(&state, "first", "first-secret");
    seed_device(&state, "second", "second-secret");
    let _engine = install_inbox(&state, "first".into()).await;
    let (first, second) = tokio::join!(
        listing(&state, "first-secret"),
        listing(&state, "second-secret")
    );
    assert_eq!(first["workspaces"][0]["unread_count"], 0);
    assert_eq!(second["workspaces"][0]["unread_count"], 3);
    assert_eq!(state.list_status().await[0].unread_count, Some(12));
}

#[tokio::test]
async fn device_unread_coalesces_only_held_reads_in_the_same_epoch() {
    use std::pin::pin;
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};

    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
    let credential = "first-secret";
    seed_device(&state, "first", credential);
    state.set_stamp_key_for_test("dev", lucidos_gateway_stamp::StampKey::generate().unwrap());
    let engine = test_engine::scratch();
    let (started, mut requests) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/api/v1/notifications",
        get(move |uri: axum::http::Uri, headers: HeaderMap| {
            let started = started.clone();
            async move {
                assert_eq!(uri.query(), Some("limit=0"));
                assert_eq!(headers[auth::HEADER_DEVICE_ID], "first");
                let (send, receive) = oneshot::channel::<u64>();
                started.send(send).unwrap();
                Json(json!({"unread_count": receive.await.unwrap()}))
            }
        }),
    );
    state.set_route_for_test("dev", test_engine::serve(&engine, app));
    state
        .install_notification_stack_for_test(engine.path())
        .await;

    let mut old = pin!(listing(&state, credential));
    let old_reply = tokio::select! {
        reply = requests.recv() => reply.unwrap(),
        _ = &mut old => panic!("the first read never reached the engine"),
    };
    let mut same = pin!(listing(&state, credential));
    assert!(futures::poll!(&mut same).is_pending());

    state.forget_device_unread_for_test("dev").await;
    let mut fresh = pin!(listing(&state, credential));
    let fresh_reply = tokio::select! {
        reply = requests.recv() => reply.unwrap(),
        _ = &mut fresh => panic!("the new epoch did not start a fresh read"),
    };
    let mut unheld = pin!(total(&state, "?recipient-device-id=first", None, true));
    let unheld_reply = tokio::select! {
        reply = requests.recv() => reply.unwrap(),
        _ = &mut unheld => panic!("the unheld read did not reach the engine"),
    };
    unheld_reply.send(30).unwrap();
    assert_eq!(unheld.await.1["total"], 30);
    fresh_reply.send(20).unwrap();
    assert_eq!(fresh.await["workspaces"][0]["unread_count"], 20);
    old_reply.send(10).unwrap();

    let (first, coalesced) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            result = async { tokio::join!(old, same) } => result,
            _ = requests.recv() => panic!("same-epoch reads sent a duplicate engine request"),
        }
    })
    .await
    .expect("both held reads should finish from the first response");
    assert_eq!(first["workspaces"][0]["unread_count"], 10);
    assert_eq!(coalesced["workspaces"][0]["unread_count"], 10);
    assert_eq!(
        listing(&state, credential).await["workspaces"][0]["unread_count"],
        20
    );
}

#[tokio::test]
async fn a_failed_personal_probe_omits_the_count_instead_of_using_the_shared_cache() {
    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
    seed_device(&state, "first", "first-secret");
    let _engine = install_inbox(&state, "first".into()).await;
    let dead = test_engine::scratch();
    state.set_route_for_test("dev", test_engine::unreachable(&dead));
    let rows = listing(&state, "first-secret").await;
    assert!(rows["workspaces"][0].get("unread_count").is_none());
    assert_eq!(rows["workspaces"][0]["health"], "healthy");
}

async fn total(
    state: &GatewayState,
    query: &str,
    credential: Option<&str>,
    local: bool,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .uri(format!("/~/api/v1/control/unread-total{query}"))
        .header(lucidos_gateway_base::auth::HEADER_DEVICE_ID, "second");
    if let Some(credential) = credential {
        request = request.header(
            header::COOKIE,
            format!("{}={credential}", state.device_cookie_name()),
        );
    }
    if local {
        request = request.header(auth::HEADER_LOCAL_TOKEN, "test-local-token");
    }
    let response = crate::server::gateway_router(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn background_totals_select_only_known_recipients_and_keep_desktop_aggregate() {
    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
    seed_device(&state, "first", "first-secret");
    seed_device(&state, "second", "second-secret");
    let _engine = install_inbox(&state, "first".into()).await;
    for (query, expected) in [
        ("?recipient-device-id=first", json!(0)),
        ("?recipient-device-id=second", json!(3)),
        ("?recipient-device-id=revoked", Value::Null),
        ("?recipient-device-id=", Value::Null),
        ("", json!(12)),
    ] {
        let (status, body) = total(&state, query, None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["total"], expected, "{query}");
    }
    let stack = state.stack_for_test("dev").await;
    {
        let mut s = stack.lock().await;
        let (_, epoch) = s.row_subscription.device_unread("second").unwrap();
        s.row_subscription.remember_device(epoch, "second", 99);
    }
    let second = "?recipient-device-id=second";
    assert_eq!(total(&state, second, None, true).await.1["total"], 3);
    stack.lock().await.stop_row_subscription();
    assert_eq!(total(&state, second, None, true).await.1["total"], 3);
    let dead = test_engine::scratch();
    state.set_route_for_test("dev", test_engine::unreachable(&dead));
    assert_eq!(
        total(&state, "?recipient-device-id=first", None, true)
            .await
            .1["total"],
        Value::Null
    );
}

#[tokio::test]
async fn browsers_cannot_select_background_recipients_or_use_the_shared_total() {
    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
    seed_device(&state, "first", "first-secret");
    let _engine = install_inbox(&state, "first".into()).await;
    assert_eq!(
        total(&state, "", Some("first-secret"), false).await.1["total"],
        0
    );
    assert_eq!(
        total(
            &state,
            "?recipient-device-id=second",
            Some("first-secret"),
            false
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        total(&state, "?recipient-device-id=first", None, false)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn keyless_engines_never_supply_a_personal_background_count() {
    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().to_path_buf()));
    seed_device(&state, "first", "first-secret");
    state.install_notification_stack_for_test(root.path()).await;
    assert_eq!(
        total(&state, "?recipient-device-id=first", None, true)
            .await
            .1["total"],
        Value::Null
    );
}
