use super::*;
use crate::gateway_protocol::{ADMIN_PATH, GATEWAY_PROTOCOL, PAIRING_PATH};
use axum::body::{BodyDataStream, Bytes};
use futures::StreamExt as _;
use std::time::Duration;

const FIRST: &[u8] = b"data: one\n\n";
const DOWNLOAD_BYTES: usize = 8 * 1024 * 1024;
const EVENTS: &str = "/api/v1/events";
const DOWNLOAD: &str = "/api/v1/download";

fn stalled_after_one_chunk() -> Body {
    let first = futures::stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(FIRST)) });
    Body::from_stream(first.chain(futures::stream::pending()))
}

fn streaming_engine() -> axum::Router {
    axum::Router::new().fallback(|req: Request| async move {
        match req.uri().path() {
            "/api/v1/health" => axum::Json(serde_json::json!({
                "workspace_client": lucidos_gateway_stamp::workspace_client::ClientContract::engine(),
            }))
            .into_response(),
            EVENTS => (
                [(header::CONTENT_TYPE, "text/event-stream")],
                stalled_after_one_chunk(),
            )
                .into_response(),
            DOWNLOAD => (
                [
                    (header::CONTENT_TYPE, "application/zip".to_string()),
                    (header::CONTENT_LENGTH, DOWNLOAD_BYTES.to_string()),
                ],
                stalled_after_one_chunk(),
            )
                .into_response(),
            _ => "ok".into_response(),
        }
    })
}

struct Streaming {
    p: Paired,
    _home: tempfile::TempDir,
}

/// A has two devices and a local workspace `home`, and reaches B's `dev`.
async fn streaming() -> Streaming {
    let p = paired_with_engine(|_, _| streaming_engine()).await;
    let home = test_engine::scratch();
    p.a.set_route_for_test("home", test_engine::serve(&home, streaming_engine()));
    p.a.seed_device_for_test(auth::PairedDevice {
        id: "device-2".into(),
        label: "My MacBook".into(),
        credential_digest: auth::digest("cred-xyz"),
        paired_at: "2020-01-01T00:00:00Z".into(),
        last_seen_at: None,
    })
    .unwrap();
    Streaming { p, _home: home }
}

fn as_device(
    p: &Paired,
    credential: &str,
    method: &str,
    uri: &str,
) -> axum::http::request::Builder {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header(
            header::COOKIE,
            format!(
                "{}={credential}; lucidos-remote-client=1",
                p.a.device_cookie_name()
            ),
        )
}

async fn opened(response: Response) -> BodyDataStream {
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(5), body.next()).await;
    assert!(matches!(first, Ok(Some(Ok(_)))), "{first:?}");
    body
}

async fn open(p: &Paired, credential: &str, uri: &str) -> BodyDataStream {
    let req = as_device(p, credential, "GET", uri);
    opened(p.to_a(req.body(Body::empty()).unwrap()).await).await
}

async fn assert_cut(what: &str, body: &mut BodyDataStream) {
    match tokio::time::timeout(Duration::from_secs(5), body.next()).await {
        Err(_) => panic!("{what} stays open"),
        Ok(None) => panic!("{what} ended as if it were complete"),
        Ok(Some(Ok(more))) => panic!("{what} delivered {more:?}"),
        Ok(Some(Err(_))) => {}
    }
}

async fn assert_open(what: &str, body: &mut BodyDataStream) {
    let quiet = tokio::time::timeout(Duration::from_millis(200), body.next()).await;
    assert!(quiet.is_err(), "{what} should stay open, got {quiet:?}");
}

fn gateway_code(b: &GatewayState) -> String {
    b.paired_gateways()
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::PairedDevice,
        )
        .unwrap()
}

/// B keeps serving but refuses to be left, so only A's own cut can end a body.
fn b_refuses_to_be_left(p: &Paired) {
    route_through(p, |router| {
        router.layer(axum::middleware::from_fn(
            |req: Request, next: axum::middleware::Next| async move {
                if req.method() == axum::http::Method::DELETE {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let health = req.uri().path() == crate::peers::GATEWAY_HEALTH_PATH;
                let response = next.run(req).await;
                if !health {
                    return response;
                }
                let mut body: serde_json::Value =
                    serde_json::from_slice(&body_bytes(response).await).unwrap();
                body["instance_id"] = "peer-boot".into();
                axum::Json(body).into_response()
            },
        ))
    });
}

async fn forget(p: &Paired) {
    let req = as_device(p, "cred-abc", "DELETE", "/~/api/v1/remote-gateways/cloud")
        .body(Body::empty())
        .unwrap();
    let response = p.to_a(req).await;
    assert_eq!(response.status(), StatusCode::OK);
    let answer: serde_json::Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    assert_eq!(answer["remote_forgot"], false, "{answer}");
}

#[tokio::test]
async fn revoking_a_device_ends_its_open_responses_and_no_others() {
    let s = streaming().await;
    let p = &s.p;
    let mut cut = Vec::new();
    for uri in [
        format!("/home{EVENTS}"),
        format!("/home{DOWNLOAD}"),
        format!("/dev@cloud{EVENTS}"),
        format!("/dev@cloud{DOWNLOAD}"),
    ] {
        let body = open(p, "cred-abc", &uri).await;
        cut.push((uri, body));
    }
    let mut local = open(p, "cred-xyz", &format!("/home{EVENTS}")).await;
    let mut relayed = open(p, "cred-xyz", &format!("/dev@cloud{EVENTS}")).await;

    let revoke = as_device(p, "cred-abc", "DELETE", "/~/api/v1/auth/devices/device-1");
    let answer = p.to_a(revoke.body(Body::empty()).unwrap()).await;
    assert_eq!(answer.status(), StatusCode::NO_CONTENT);
    assert!(answer.headers().contains_key(header::SET_COOKIE));
    assert!(body_bytes(answer).await.is_empty());

    for (uri, body) in &mut cut {
        assert_cut(uri, body).await;
    }
    assert_open("another device's local stream", &mut local).await;
    assert_open("another device's relayed stream", &mut relayed).await;
}

#[tokio::test]
async fn unpairing_a_gateway_ends_its_streams_and_no_others() {
    let s = streaming().await;
    let p = &s.p;
    let GatewayRedemption::Paired { credential, .. } =
        p.b.paired_gateways()
            .redeem(
                &gateway_code(&p.b),
                Some("Gateway C"),
                crate::pairing::OwnerGate::NoDevicePaired,
            )
            .unwrap()
    else {
        panic!("a fresh code redeems");
    };
    let to_b = |method: &str, path: &str, credential: &str| {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(format!("{GATEWAY_API_PREFIX}{path}"))
            .header(HEADER_GATEWAY_CREDENTIAL, credential)
            .body(Body::empty())
            .unwrap();
        crate::server::gateway_router(p.b.clone()).oneshot(req)
    };
    let badges = crate::badge_events::BADGE_EVENTS_PATH;
    let mut ended = opened(to_b("GET", badges, &p.credential).await.unwrap()).await;
    let mut kept = opened(to_b("GET", badges, &credential).await.unwrap()).await;
    let mut relayed = open(p, "cred-abc", &format!("/dev@cloud{EVENTS}")).await;
    let mut own = open(p, "cred-abc", &format!("/home{EVENTS}")).await;

    let left = to_b("DELETE", PAIRING_PATH, &p.credential).await.unwrap();
    assert_eq!(left.status(), StatusCode::NO_CONTENT);

    assert_cut("the unpaired gateway's badge stream", &mut ended).await;
    assert_cut("a stream relayed through the ended pairing", &mut relayed).await;
    assert_open("another gateway's badge stream", &mut kept).await;
    assert_open("a stream of A's own workspace", &mut own).await;
}

#[tokio::test]
async fn forgetting_a_gateway_that_cannot_answer_ends_its_relayed_streams() {
    let s = streaming().await;
    let p = &s.p;
    b_refuses_to_be_left(p);
    let mut other = p.a.remote_gateways().list().remove(0);
    other.name = "other".into();
    p.a.remote_gateways().add(other).unwrap();
    let mut relayed = open(p, "cred-abc", &format!("/dev@cloud{EVENTS}")).await;
    let mut kept = open(p, "cred-abc", &format!("/dev@other{EVENTS}")).await;

    forget(p).await;

    assert_cut("the relayed stream", &mut relayed).await;
    assert_open("a stream through another remote gateway", &mut kept).await;
}

#[tokio::test]
async fn re_pairing_a_gateway_ends_the_streams_of_the_old_pairing() {
    let s = streaming().await;
    let p = &s.p;
    b_refuses_to_be_left(p);
    let mut relayed = open(p, "cred-abc", &format!("/dev@cloud{EVENTS}")).await;
    let repair = as_device(
        p,
        "cred-abc",
        "POST",
        "/~/api/v1/remote-gateways/cloud/repair",
    )
    .header(header::CONTENT_TYPE, "application/json")
    .body(Body::from(
        serde_json::json!({ "code": gateway_code(&p.b) }).to_string(),
    ))
    .unwrap();
    let answer = p.to_a(repair).await;
    let status = answer.status();
    let body = body_bytes(answer).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    assert_cut("the old pairing's stream", &mut relayed).await;
    open(p, "cred-abc", &format!("/dev@cloud{EVENTS}")).await;
}

#[tokio::test]
async fn forgetting_a_gateway_ends_its_preview_stream() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let s = streaming().await;
    let p = &s.p;
    b_refuses_to_be_left(p);
    let old = p.a.remote_gateways().list().remove(0);
    let mut known = old.clone();
    known.gateway_id = Some(p.b.gateway_id().into());
    known.trusted_pairing = true;
    p.a.remote_gateways().replace(&old, known).unwrap();
    let dir = test_engine::scratch();
    let socket = dir.path().join(".lucidos/frontend-preview/vite.sock");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let mut ws = lucidos_gateway_base::registry::Workspace::gateway_provisioned(
        "dev".into(),
        "Dev".into(),
        5173,
    );
    ws.dir = dir.path().to_str().unwrap().into();
    p.b.register_for_test(ws);
    let listener = tokio::net::UnixListener::bind(socket).unwrap();
    let vite = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\nb\r\ndata: one\n\n\r\n")
            .await
            .unwrap();
        let mut rest = Vec::new();
        let _ = stream.read_to_end(&mut rest).await;
    });
    let key = lucidos_gateway_stamp::frontend_preview::key(p.b.gateway_id());
    let mut preview = open(p, "cred-abc", &format!("/~preview/{key}/dev/events")).await;

    forget(p).await;

    assert_cut("the preview stream", &mut preview).await;
    drop(preview);
    tokio::time::timeout(Duration::from_secs(5), vite)
        .await
        .expect("the preview's own connection closes too")
        .unwrap();
}

#[tokio::test]
async fn forgetting_a_gateway_ends_its_diagnostic_progress_stream() {
    use crate::diagnostic_report::SEND_PROGRESS_MEDIA;
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use lucidos_gateway_stamp::owner_approval::{
        body_sha256_hex, OwnerApprovalBinding, OwnerApprovalCardKind, HEADER_APPROVAL_KEY_ID,
        HEADER_APPROVAL_NONCE, HEADER_APPROVAL_SIGNATURE, HEADER_APPROVAL_TIMESTAMP,
    };
    use p256::ecdsa::signature::Signer as _;
    use p256::ecdsa::{Signature, SigningKey};
    use p256::pkcs8::EncodePublicKey as _;

    let s = streaming().await;
    let p = &s.p;
    let b = serve_https(axum::Router::new().route(
        &format!("{GATEWAY_API_PREFIX}{ADMIN_PATH}/diagnostic-bundles/send"),
        axum::routing::post(|| async {
            (
                [(header::CONTENT_TYPE, SEND_PROGRESS_MEDIA)],
                stalled_after_one_chunk(),
            )
        }),
    ));
    let mut remote = p.a.remote_gateways().remove("cloud").unwrap().unwrap();
    remote.address = format!("https://localhost:{}", b.port());
    remote.gateway_protocol = GATEWAY_PROTOCOL;
    p.a.remote_gateways().add(remote).unwrap();

    let signing_key = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let spki = signing_key.verifying_key().to_public_key_der().unwrap();
    let key_id = "ak_revocation";
    let now = chrono::Utc::now().timestamp();
    p.a.approval_keys()
        .register_local("device-1", key_id, &STANDARD.encode(spki.as_bytes()), now)
        .unwrap();
    let raw = r#"{"source":"broken","destination":{"kind":"workspace","workspace":"inbox"}}"#;
    let nonce = "revocation_nonce_000000000001";
    let digest = body_sha256_hex(raw.as_bytes());
    let binding = OwnerApprovalBinding {
        card_kind: OwnerApprovalCardKind::DiagnosticSend,
        thread_id: &format!("broken@{}", p.pairing_id),
        card_or_request_id: &digest,
        decision: "send",
        persist_scope: "",
        always_deny: false,
    };
    let signature: Signature =
        signing_key.sign(&binding.canonical_client_payload(nonce, now as u64));
    let send = as_device(
        p,
        "cred-abc",
        "POST",
        "/~/api/v1/remote-gateways/cloud/admin/diagnostic-bundles/send",
    )
    .header(header::CONTENT_TYPE, "application/json")
    .header(header::ACCEPT, SEND_PROGRESS_MEDIA)
    .header(HEADER_APPROVAL_KEY_ID, key_id)
    .header(HEADER_APPROVAL_NONCE, nonce)
    .header(HEADER_APPROVAL_TIMESTAMP, now.to_string())
    .header(
        HEADER_APPROVAL_SIGNATURE,
        STANDARD.encode(signature.to_bytes()),
    )
    .body(Body::from(raw))
    .unwrap();
    let mut progress = opened(p.to_a(send).await).await;

    forget(p).await;

    assert_cut("the progress stream", &mut progress).await;
}
