use super::*;
use crate::gateway_protocol::{GatewayRedemption, HEADER_GATEWAY_CREDENTIAL};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::routing::get;
use axum::Router;
use lucidos_gateway_base::auth;
use lucidos_local_token::test_support::serve_https;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt as _;

const DEVICE_CREDENTIAL: &str = "cred-badge-test";

fn fast_config() -> PeerStreamConfig {
    PeerStreamConfig {
        keepalive_interval: Duration::from_secs(30),
        silence_limit: Duration::from_secs(2),
        backoff_min: Duration::from_millis(15),
        backoff_max: Duration::from_millis(60),
    }
}

fn client_request(a: &GatewayState) -> Request<Body> {
    Request::get(format!("/~/api/v1/control{BADGE_EVENTS_PATH}"))
        .header(
            header::COOKIE,
            format!("{}={DEVICE_CREDENTIAL}", a.device_cookie_name()),
        )
        .body(Body::empty())
        .unwrap()
}

fn seed_device(state: &GatewayState) {
    state
        .seed_device_for_test(auth::PairedDevice {
            id: "device-1".into(),
            label: "Test Device".into(),
            credential_digest: auth::digest(DEVICE_CREDENTIAL),
            paired_at: "2020-01-01T00:00:00Z".into(),
            last_seen_at: None,
        })
        .unwrap();
}

fn add_remote(a: &GatewayState, name: &str, address: &str, credential: &str) {
    a.remote_gateways()
        .add(RemoteGateway {
            gateway_id: None,
            name: name.to_string(),
            address: address.to_string(),
            pairing_id: "pairing-1".to_string(),
            credential: credential.to_string(),
            headers: crate::remote_gateways::tests::proxy_headers(),
            gateway_protocol: 7,
            added_at: "2020-01-01T00:00:00Z".to_string(),
            rotation: Default::default(),
            return_access: None,
            trusted_pairing: false,
        })
        .unwrap();
}

async fn next_sse_json(
    stream: &mut (impl Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
    buf: &mut Vec<u8>,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            if let Some(json) = line.strip_prefix(b"data:") {
                let text = std::str::from_utf8(json).unwrap().trim();
                if !text.is_empty() {
                    return serde_json::from_str(text).unwrap();
                }
            }
        }
        let chunk = tokio::time::timeout_at(deadline, stream.next())
            .await
            .expect("timed out waiting for SSE frame")
            .expect("SSE stream ended unexpectedly")
            .expect("SSE body chunk error");
        buf.extend_from_slice(&chunk);
    }
}

async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition never held: {what}");
}

#[test]
fn serialized_frames_carry_only_type_and_no_pii() {
    let client_frames = [
        ClientFrame::StreamHello,
        ClientFrame::LocalChanged,
        ClientFrame::RemoteChanged,
        ClientFrame::Lagged,
    ];
    for frame in client_frames {
        let v: Value = serde_json::to_value(frame).unwrap();
        let obj = v.as_object().expect("frame must serialize as JSON object");
        assert_eq!(obj.len(), 1, "frame must carry only type: {v}");
        assert!(obj.get("type").and_then(Value::as_str).is_some());
    }

    let peer_frames = [
        PeerFrame::StreamHello,
        PeerFrame::LocalChanged,
        PeerFrame::Lagged,
    ];
    for frame in peer_frames {
        let v: Value = serde_json::to_value(frame).unwrap();
        let obj = v.as_object().expect("frame must serialize as JSON object");
        assert_eq!(obj.len(), 1, "frame must carry only type: {v}");
        assert!(obj.get("type").and_then(Value::as_str).is_some());
    }
}

#[tokio::test]
async fn peer_stream_emits_only_local_and_never_remote_preventing_loops() {
    let dir = tempfile::tempdir().unwrap();
    let b = GatewayState::for_tests_with_static_dir(Some(dir.path().to_path_buf()));
    let code = b
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired { credential, .. } = b
        .paired_gateways()
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!("fresh code redeems");
    };

    // Unauthenticated peer request is refused.
    let unauth = crate::server::gateway_router(b.clone())
        .oneshot(
            Request::get(format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authenticated peer request receives StreamHello, ignores Remote, forwards Local.
    let resp = crate::server::gateway_router(b.clone())
        .oneshot(
            Request::get(format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}"))
                .header(HEADER_GATEWAY_CREDENTIAL, &credential)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();

    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "StreamHello" })
    );

    // Remote pokes must NOT be emitted on the peer stream (INV-3).
    b.badge_events().notify_remote();
    b.badge_events().notify_local();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "LocalChanged" })
    );
}

#[tokio::test]
async fn client_stream_forwards_local_and_remote_and_is_demand_driven() {
    let b_dir = tempfile::tempdir().unwrap();
    let b = GatewayState::for_tests_with_static_dir(Some(b_dir.path().to_path_buf()));
    let peer_hits = Arc::new(AtomicUsize::new(0));
    let b_router = crate::server::gateway_router(b.clone());
    let hits_clone = peer_hits.clone();
    let counted_b = Router::new().fallback(move |req: Request<Body>| {
        let b_router = b_router.clone();
        let hits = hits_clone.clone();
        async move {
            if req.uri().path() == format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}") {
                hits.fetch_add(1, Ordering::SeqCst);
            }
            b_router.oneshot(req).await.unwrap()
        }
    });
    let port = serve_https(crate::remote_gateways::tests::proxy_guard(counted_b)).port();
    let b_address = format!("https://localhost:{port}");

    let code = b
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired { credential, .. } = b
        .paired_gateways()
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!("fresh code redeems");
    };

    let a_dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().to_path_buf()));
    a.badge_events().set_config_for_test(fast_config());
    seed_device(&a);
    add_remote(&a, "cloud", &b_address, &credential);

    // With 0 clients connected, A opens 0 peer streams (INV-4).
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(a.badge_events().active_clients(), 0);
    assert_eq!(a.badge_events().active_peer_streams(), 0);
    assert_eq!(peer_hits.load(Ordering::SeqCst), 0);

    // Connect a client to A.
    let resp = crate::server::gateway_router(a.clone())
        .oneshot(client_request(&a))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "StreamHello" })
    );

    wait_until("peer stream connects", || {
        a.badge_events().active_peer_streams() == 1 && peer_hits.load(Ordering::SeqCst) == 1
    })
    .await;
    // Give B's peer_stream a moment to subscribe before notifying.
    tokio::time::sleep(Duration::from_millis(25)).await;

    // B local change -> A emits RemoteChanged to client.
    b.badge_events().notify_local();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "RemoteChanged" })
    );

    // A local change -> A emits LocalChanged to client.
    a.badge_events().notify_local();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "LocalChanged" })
    );

    // Disconnect client -> peer stream aborts (INV-4).
    drop(stream);
    wait_until("client and peer streams clean up", || {
        a.badge_events().active_clients() == 0 && a.badge_events().active_peer_streams() == 0
    })
    .await;
}

#[tokio::test]
async fn older_peer_returning_404_stops_without_retrying() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let older_b = Router::new().route(
        &format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}"),
        get(move || {
            let hits = hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                StatusCode::NOT_FOUND
            }
        }),
    );
    let port = serve_https(crate::remote_gateways::tests::proxy_guard(older_b)).port();

    let a_dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().to_path_buf()));
    a.badge_events().set_config_for_test(fast_config());
    seed_device(&a);
    add_remote(&a, "older", &format!("https://localhost:{port}"), "cred");

    let resp = crate::server::gateway_router(a.clone())
        .oneshot(client_request(&a))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "StreamHello" })
    );

    wait_until("older peer probed once", || {
        hits.load(Ordering::SeqCst) == 1
    })
    .await;
    // Wait several backoff intervals and verify zero retries (INV-4).
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(a.badge_events().active_peer_streams(), 0);
}

#[tokio::test]
async fn peer_stream_reconnects_after_drop_and_notifies_remote() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let flaky_b = Router::new().route(
        &format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}"),
        get(move || {
            let hits = hits_clone.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                let stream = stream::unfold((n, false), |(n, sent)| async move {
                    if !sent {
                        return Some((
                            Ok::<Event, Infallible>(sse_event(&PeerFrame::StreamHello)),
                            (n, true),
                        ));
                    }
                    if n == 0 {
                        // Drop the first connection immediately.
                        None
                    } else {
                        std::future::pending::<()>().await;
                        None
                    }
                });
                Sse::new(stream)
            }
        }),
    );
    let port = serve_https(crate::remote_gateways::tests::proxy_guard(flaky_b)).port();

    let a_dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().to_path_buf()));
    a.badge_events().set_config_for_test(fast_config());
    seed_device(&a);
    add_remote(&a, "flaky", &format!("https://localhost:{port}"), "cred");

    let resp = crate::server::gateway_router(a.clone())
        .oneshot(client_request(&a))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "StreamHello" })
    );
    // The disconnect invalidates the cached remote count immediately.
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "RemoteChanged" })
    );
    // The reconnect invalidates it again to repair changes missed during the gap.
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "RemoteChanged" })
    );
    assert!(hits.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn adding_and_removing_remote_gateway_emits_remote_and_reconciles() {
    let b_dir = tempfile::tempdir().unwrap();
    let b = GatewayState::for_tests_with_static_dir(Some(b_dir.path().to_path_buf()));
    let port = serve_https(crate::remote_gateways::tests::proxy_guard(
        crate::server::gateway_router(b.clone()),
    ))
    .port();
    let code = b
        .paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap();
    let GatewayRedemption::Paired { credential, .. } = b
        .paired_gateways()
        .redeem(&code, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!("fresh code redeems");
    };

    let a_dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().to_path_buf()));
    a.badge_events().set_config_for_test(fast_config());
    seed_device(&a);

    let resp = crate::server::gateway_router(a.clone())
        .oneshot(client_request(&a))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "StreamHello" })
    );
    assert_eq!(a.badge_events().active_peer_streams(), 0);

    add_remote(
        &a,
        "cloud",
        &format!("https://localhost:{port}"),
        &credential,
    );
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "RemoteChanged" })
    );
    wait_until("peer stream spawned for added remote", || {
        a.badge_events().active_peer_streams() == 1
    })
    .await;

    a.remote_gateways().remove("cloud").unwrap();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "RemoteChanged" })
    );
    wait_until("peer stream aborted for removed remote", || {
        a.badge_events().active_peer_streams() == 0
    })
    .await;
}

#[tokio::test]
async fn peer_stream_notifies_remote_after_initial_connect_failure() {
    use axum::response::IntoResponse as _;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let recovering_b = Router::new().route(
        &format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}"),
        get(move || {
            let hits = hits_clone.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let stream = stream::unfold(false, |sent| async move {
                    if !sent {
                        return Some((
                            Ok::<Event, Infallible>(sse_event(&PeerFrame::StreamHello)),
                            true,
                        ));
                    }
                    std::future::pending::<()>().await;
                    None
                });
                Sse::new(stream).into_response()
            }
        }),
    );
    let port = serve_https(crate::remote_gateways::tests::proxy_guard(recovering_b)).port();

    let a_dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().to_path_buf()));
    a.badge_events().set_config_for_test(fast_config());
    seed_device(&a);
    add_remote(
        &a,
        "recovering",
        &format!("https://localhost:{port}"),
        "cred",
    );

    let resp = crate::server::gateway_router(a.clone())
        .oneshot(client_request(&a))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "StreamHello" })
    );
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "RemoteChanged" })
    );
    assert!(hits.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn peer_stream_notifies_remote_when_peer_drops() {
    use axum::response::IntoResponse as _;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let dropping_b = Router::new().route(
        &format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}"),
        get(move || {
            let hits = hits_clone.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                if n > 0 {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let stream = stream::unfold(false, |sent| async move {
                    if !sent {
                        return Some((
                            Ok::<Event, Infallible>(sse_event(&PeerFrame::StreamHello)),
                            true,
                        ));
                    }
                    None
                });
                Sse::new(stream).into_response()
            }
        }),
    );
    let port = serve_https(crate::remote_gateways::tests::proxy_guard(dropping_b)).port();

    let a_dir = tempfile::tempdir().unwrap();
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().to_path_buf()));
    a.badge_events().set_config_for_test(fast_config());
    seed_device(&a);
    add_remote(&a, "dropping", &format!("https://localhost:{port}"), "cred");

    let resp = crate::server::gateway_router(a.clone())
        .oneshot(client_request(&a))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "StreamHello" })
    );
    assert_eq!(
        next_sse_json(&mut stream, &mut buf).await,
        serde_json::json!({ "type": "RemoteChanged" })
    );
}
