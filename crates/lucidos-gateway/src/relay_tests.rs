use super::*;
use crate::gateway_protocol::GatewayRedemption;
use crate::remote_gateways::RemoteGateway;
use lucidos_gateway_base::engine_hop::test_engine;
use lucidos_local_token::test_support::serve_https;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt as _;

#[path = "relay_isolation_tests.rs"]
mod isolation;

#[path = "relay_revocation_tests.rs"]
mod revocation;

#[path = "relay_trusted_tests.rs"]
mod trusted;

const CREDENTIAL: &str = "the-gateway-credential";
const NOW: i64 = 1_800_000_000;

fn device(id: &str) -> AuthenticatedDevice {
    AuthenticatedDevice {
        id: id.to_string(),
        label: "Café | iPhone".to_string(),
    }
}

fn claim(prefix: &str, issued_at: i64, device: Option<AuthenticatedDevice>) -> RelayClaim {
    RelayClaim {
        issued_at,
        prefix: prefix.to_string(),
        device,
    }
}

fn signed(claim: &RelayClaim, key: &str) -> HeaderMap {
    let raw = claim.encode();
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_RELAY_CLAIM, raw.parse().unwrap());
    headers.insert(HEADER_RELAY_SIGNATURE, sign(key, &raw).parse().unwrap());
    headers
}

#[test]
fn a_remote_route_needs_a_slug_and_a_name() {
    assert_eq!(remote_route("dev@cloud"), Some(("dev", "cloud")));
    for not_remote in [
        "dev",
        "dev@",
        "@cloud",
        "@",
        "Dev@cloud",
        "dev@cl@oud",
        "dev@../x",
    ] {
        assert_eq!(remote_route(not_remote), None, "{not_remote}");
    }
}

#[test]
fn a_claim_survives_its_header_encoding() {
    for device in [Some(device("device-1")), None] {
        let original = claim("/dev@cloud/", NOW, device);
        let raw = original.encode();
        assert!(HeaderValue::from_str(&raw).is_ok(), "{raw}");
        assert_eq!(RelayClaim::decode(&raw), Some(original));
    }
    assert_eq!(RelayClaim::decode("v2|1|%2F|a|b"), None);
    assert_eq!(RelayClaim::decode("v1|1|%2F|a|b|extra"), None);
}

#[test]
fn a_valid_claim_verifies() {
    let original = claim("/dev@cloud/", NOW, Some(device("device-1")));
    let headers = signed(&original, CREDENTIAL);
    assert_eq!(
        verify_claim(&headers, CREDENTIAL, "dev", NOW + 30),
        Ok(original)
    );
}

#[test]
fn a_claim_without_its_headers_is_refused() {
    assert_eq!(
        verify_claim(&HeaderMap::new(), CREDENTIAL, "dev", NOW),
        Err(ClaimRefusal::Missing)
    );
}

#[test]
fn a_claim_signed_with_another_credential_is_refused() {
    let headers = signed(&claim("/dev@cloud/", NOW, None), "another-credential");
    assert_eq!(
        verify_claim(&headers, CREDENTIAL, "dev", NOW),
        Err(ClaimRefusal::BadSignature)
    );
}

#[test]
fn a_claim_changed_after_signing_is_refused() {
    let mut headers = signed(
        &claim("/dev@cloud/", NOW, Some(device("device-1"))),
        CREDENTIAL,
    );
    let forged = claim("/dev@cloud/", NOW, Some(device("someone-else"))).encode();
    headers.insert(HEADER_RELAY_CLAIM, forged.parse().unwrap());
    assert_eq!(
        verify_claim(&headers, CREDENTIAL, "dev", NOW),
        Err(ClaimRefusal::BadSignature)
    );
}

#[test]
fn a_stale_or_future_claim_is_refused() {
    let headers = signed(&claim("/dev@cloud/", NOW, None), CREDENTIAL);
    let skew = CLAIM_MAX_SKEW_SECS as i64;
    for now in [NOW + skew + 1, NOW - skew - 1] {
        assert_eq!(
            verify_claim(&headers, CREDENTIAL, "dev", now),
            Err(ClaimRefusal::Stale)
        );
    }
}

#[test]
fn an_extreme_issue_time_is_stale_rather_than_a_panic() {
    for issued_at in [i64::MIN, i64::MAX] {
        let headers = signed(&claim("/dev@cloud/", issued_at, None), CREDENTIAL);
        assert_eq!(
            verify_claim(&headers, CREDENTIAL, "dev", NOW),
            Err(ClaimRefusal::Stale)
        );
    }
}

#[test]
fn a_claim_naming_another_workspace_is_refused() {
    for prefix in [
        "/other@cloud/",
        "/dev/",
        "/dev@cloud",
        "dev@cloud/",
        "/dev@/",
    ] {
        let headers = signed(&claim(prefix, NOW, None), CREDENTIAL);
        assert_eq!(
            verify_claim(&headers, CREDENTIAL, "dev", NOW),
            Err(ClaimRefusal::PrefixMismatch),
            "{prefix}"
        );
    }
}

#[test]
fn a_device_id_that_would_break_the_namespace_is_refused() {
    for id in ["pairing:device", "a b", &"x".repeat(129)] {
        let headers = signed(&claim("/dev@cloud/", NOW, Some(device(id))), CREDENTIAL);
        assert_eq!(
            verify_claim(&headers, CREDENTIAL, "dev", NOW),
            Err(ClaimRefusal::BadDeviceId),
            "{id}"
        );
    }
}

pub(crate) type Seen = Arc<Mutex<Vec<String>>>;

const PAGE: &str = "<!doctype html><html><head><base href=\"/dev/\"></head><body>B</body></html>";
const GZIP_BYTES: &[u8] = &[0x1f, 0x8b, 0x08, 0x00, 0xde, 0xad, 0xbe, 0xef];

const ORIGIN_STATE_HEADERS: &[(&str, &str)] = &[
    ("set-cookie", "lucidos_device_x=planted; Path=/"),
    ("clear-site-data", "\"cookies\""),
    ("service-worker-allowed", "/"),
    ("strict-transport-security", "max-age=63072000"),
    ("alt-svc", "h3=\":443\""),
    ("www-authenticate", "Basic realm=\"x\""),
    ("access-control-allow-origin", "*"),
];

fn engine(seen: Seen, held: tokio::sync::oneshot::Receiver<()>) -> axum::Router {
    let held = Arc::new(Mutex::new(Some(held)));
    let record = move |req: Request| {
        if matches!(
            req.uri().path(),
            "/api/v1/users/changed" | "/api/v1/operators/changed"
        ) {
            return req;
        }
        let mut line = format!("{} {}\n", req.method(), req.uri());
        for (name, value) in req.headers() {
            line.push_str(&format!("{}: {}\n", name, value.to_str().unwrap_or("?")));
        }
        seen.lock().unwrap().push(line.to_lowercase());
        req
    };
    axum::Router::new().fallback(move |req: Request| {
        let health = req.uri().path() == "/api/v1/health";
        let req = if health { req } else { record(req) };
        let held = held.clone();
        async move {
            if health {
                return axum::Json(serde_json::json!({"workspace_client": lucidos_gateway_stamp::workspace_client::ClientContract::engine(), "release": "different-engine-build"})).into_response();
            }
            match req.uri().path() {
                "/" => ([(header::CONTENT_TYPE, "text/html")], PAGE).into_response(),
                "/api/v1/voice/ticket" => {
                    let body = axum::body::to_bytes(req.into_body(), 1024).await.unwrap();
                    assert_eq!(body.as_ref(), br#"{"thread_id":"t"}"#);
                    use std::sync::atomic::{AtomicUsize, Ordering};
                    static NEXT: AtomicUsize = AtomicUsize::new(1);
                    axum::Json(serde_json::json!({"ticket":NEXT.fetch_add(1, Ordering::Relaxed).to_string()})).into_response()
                }
                "/api/v1/voice" | "/api/v1/threads/t/terminal/s/socket" => {
                    let mut req = req;
                    let upgrade = hyper::upgrade::on(&mut req);
                    tokio::spawn(async move {
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let mut stream = hyper_util::rt::TokioIo::new(upgrade.await.unwrap());
                        let mut bytes = [0; 1024];
                        while let Ok(n) = stream.read(&mut bytes).await {
                            if n == 0 || stream.write_all(&bytes[..n]).await.is_err() {
                                break;
                            }
                        }
                    });
                    Response::builder()
                        .status(StatusCode::SWITCHING_PROTOCOLS)
                        .header(header::CONNECTION, "upgrade")
                        .header(header::UPGRADE, "websocket")
                        .header("sec-websocket-accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
                        .body(Body::empty())
                        .unwrap()
                }
                "/api/v1/gz" => (
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (header::CONTENT_ENCODING, "gzip"),
                    ],
                    GZIP_BYTES,
                )
                    .into_response(),
                "/api/v1/events" => {
                    use futures::StreamExt as _;
                    let gate = held.lock().unwrap().take();
                    let first = futures::stream::once(async {
                        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data: one\n\n"))
                    });
                    let second = futures::stream::once(async move {
                        if let Some(gate) = gate {
                            let _ = gate.await;
                        }
                        Ok(axum::body::Bytes::from_static(b"data: two\n\n"))
                    });
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        Body::from_stream(first.chain(second)),
                    )
                        .into_response()
                }
                "/api/v1/origin-state" => {
                    let mut response = "ok".into_response();
                    for (name, value) in ORIGIN_STATE_HEADERS {
                        response.headers_mut().append(*name, value.parse().unwrap());
                    }
                    response
                }
                _ => "ok".into_response(),
            }
        }
    })
}

pub(crate) struct Paired {
    pub(crate) a: GatewayState,
    pub(crate) b: GatewayState,
    pub(crate) b_address: String,
    pub(crate) credential: String,
    pub(crate) pairing_id: String,
    pub(crate) seen: Seen,
    release: Option<tokio::sync::oneshot::Sender<()>>,
    _dirs: [tempfile::TempDir; 3],
}

pub(crate) async fn paired() -> Paired {
    paired_with_engine(engine).await
}

fn install_client_inventory(dir: &std::path::Path, assets: &[&str]) {
    use sha2::Digest;
    let files: serde_json::Map<String, serde_json::Value> = assets
        .iter()
        .map(|path| {
            let bytes = std::fs::read(dir.join(path)).unwrap();
            (
                (*path).to_string(),
                serde_json::json!(format!("{:x}", sha2::Sha256::digest(bytes))),
            )
        })
        .collect();
    std::fs::write(
        dir.join("workspace-client-assets.json"),
        serde_json::to_vec(&serde_json::json!({"version": 1, "client_version": lucidos_gateway_stamp::workspace_client::VERSION, "files": files})).unwrap(),
    )
    .unwrap();
}

async fn paired_with_engine(
    make_engine: impl FnOnce(Seen, tokio::sync::oneshot::Receiver<()>) -> axum::Router,
) -> Paired {
    paired_with_engine_token(make_engine, "test-local-token").await
}

async fn paired_with_engine_token(
    make_engine: impl FnOnce(Seen, tokio::sync::oneshot::Receiver<()>) -> axum::Router,
    token: &str,
) -> Paired {
    let seen: Seen = Arc::default();
    let (release, held) = tokio::sync::oneshot::channel();
    let engine_dir = test_engine::scratch();
    let b_dir = tempfile::tempdir().unwrap();
    let b = GatewayState::for_tests_with(Some(b_dir.path().to_path_buf()), token);
    b.set_route_for_test(
        "dev",
        test_engine::serve(&engine_dir, make_engine(seen.clone(), held)),
    );
    let port = serve_https(crate::remote_gateways::tests::proxy_guard(
        crate::server::gateway_router(b.clone()),
    ))
    .port();
    let b_address = format!("https://localhost:{port}");

    let code = b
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
    } = b
        .paired_gateways()
        .redeem(
            &code,
            Some("Gateway A"),
            crate::pairing::OwnerGate::NoDevicePaired,
        )
        .unwrap()
    else {
        panic!("a fresh code redeems");
    };

    let a_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        a_dir.path().join("index.html"),
        "<!doctype html><html><head></head><body data-trusted-client>A's installed client</body></html>",
    )
    .unwrap();
    install_client_inventory(a_dir.path(), &["index.html"]);
    let a = GatewayState::for_tests_with_static_dir(Some(a_dir.path().to_path_buf()));
    std::fs::write(a_dir.path().join("manifest.json"), "{}").unwrap();
    a.remote_gateways()
        .add(RemoteGateway {
            gateway_id: None,
            name: "cloud".to_string(),
            address: b_address.clone(),
            pairing_id: pairing_id.clone(),
            credential: credential.clone(),
            headers: crate::remote_gateways::tests::proxy_headers(),
            gateway_protocol: 1,
            added_at: "2020-01-01T00:00:00Z".to_string(),
            rotation: Default::default(),
            return_access: None,
            trusted_pairing: false,
        })
        .unwrap();
    a.seed_device_for_test(auth::PairedDevice {
        id: "device-1".into(),
        label: "My iPhone".into(),
        credential_digest: auth::digest("cred-abc"),
        paired_at: "2020-01-01T00:00:00Z".into(),
        last_seen_at: None,
    })
    .unwrap();
    Paired {
        a,
        b,
        b_address,
        credential,
        pairing_id,
        seen,
        release: Some(release),
        _dirs: [engine_dir, b_dir, a_dir],
    }
}

impl Paired {
    fn cookie(&self) -> String {
        format!("{}=cred-abc", self.a.device_cookie_name())
    }

    async fn device_get(&self, path: &str, extra: &[(&str, &str)]) -> Response {
        let mut builder = axum::http::Request::builder().uri(path).header(
            header::COOKIE,
            format!("{}; lucidos-remote-client=1", self.cookie()),
        );
        for (name, value) in extra {
            builder = builder.header(*name, *value);
        }
        self.to_a(builder.body(Body::empty()).unwrap()).await
    }

    async fn to_a(&self, req: axum::http::Request<Body>) -> Response {
        crate::server::gateway_router(self.a.clone())
            .oneshot(req)
            .await
            .unwrap()
    }

    fn last_seen(&self) -> Option<String> {
        self.seen.lock().unwrap().last().cloned()
    }
}

async fn body_bytes(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

#[tokio::test]
async fn terminal_and_voice_upgrades_cross_both_gateways_and_close_on_revoke() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let p = paired().await;
    p.b.set_stamp_key_for_test("dev", lucidos_gateway_stamp::StampKey::generate().unwrap());
    let a = serve_https(crate::server::gateway_router(p.a.clone()));
    let client = lucidos_local_token::client::client_builder()
        .http1_only()
        .build()
        .unwrap();
    let origin = format!("https://localhost:{}", a.port());
    let mut sockets = Vec::new();
    let mut previous = None;
    for attempt in 0..3 {
        let path = if attempt < 2 {
            let response = client
                .post(format!("{origin}/dev@cloud/api/v1/voice/ticket"))
                .header(header::COOKIE, p.cookie())
                .header(header::ORIGIN, &origin)
                .header(header::REFERER, format!("{origin}/dev@cloud/"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(r#"{"thread_id":"t"}"#)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let seen = p.last_seen().unwrap();
            let device = namespaced_device_id(&p.pairing_id, "device-1");
            assert!(
                seen.contains(&format!(
                    "{}: {device}",
                    lucidos_gateway_base::auth::HEADER_DEVICE_ID
                )),
                "{seen}"
            );
            assert!(
                seen.contains(&format!("referer: {origin}/dev@cloud/")),
                "{seen}"
            );
            let json: serde_json::Value =
                serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
            let ticket = json["ticket"].as_str().unwrap();
            assert_ne!(previous.as_deref(), Some(ticket));
            previous = Some(ticket.to_owned());
            format!("/api/v1/voice?thread_id=t&ticket={ticket}")
        } else {
            "/api/v1/threads/t/terminal/s/socket?ticket=fixture".to_string()
        };
        let response = client
            .get(format!("{origin}/dev@cloud{path}"))
            .header(header::COOKIE, p.cookie())
            .header(header::ORIGIN, &origin)
            .header(header::CONNECTION, "keep-alive, Upgrade")
            .header(header::UPGRADE, "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header(lucidos_gateway_base::auth::HEADER_DEVICE_ID, "spoofed")
            .header("x-forwarded-prefix", "/spoofed/")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        let seen = p.last_seen().unwrap();
        assert!(seen.contains("upgrade: websocket"), "{seen}");
        assert_eq!(seen_header(&seen, "origin"), None, "{seen}");
        assert_eq!(
            seen_header(&seen, "x-lucidos-browser-origin"),
            Some(origin.clone())
        );
        assert_eq!(
            response.headers()["sec-websocket-accept"],
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        let mut stream = response.upgrade().await.unwrap();
        stream.write_all(b"echo").await.unwrap();
        let mut echoed = [0; 4];
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            stream.read_exact(&mut echoed),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&echoed, b"echo");
        if path.starts_with("/api/v1/voice?") {
            let burst: Vec<u8> = (0..=255).cycle().take(48_000).collect();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                for chunk in burst.chunks(9600) {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    stream.write_all(chunk).await.unwrap();
                    let mut received = vec![0; chunk.len()];
                    stream.read_exact(&mut received).await.unwrap();
                    assert_eq!(received, chunk);
                }
            })
            .await
            .expect("paired voice relay stalled");
        }
        if attempt == 0 {
            stream.shutdown().await.unwrap();
        } else {
            sockets.push(stream);
        }

        let seen = p.last_seen().unwrap();
        let device = namespaced_device_id(&p.pairing_id, "device-1");
        assert!(
            seen.starts_with(&format!(
                "get {path}
"
            )),
            "{seen}"
        );
        assert!(
            seen.contains(&format!(
                "{}: {device}",
                lucidos_gateway_base::auth::HEADER_DEVICE_ID
            )),
            "{seen}"
        );
        assert!(seen.contains("x-forwarded-prefix: /dev@cloud/"), "{seen}");
        assert!(!seen.contains("spoofed"), "{seen}");
    }
    let leave =
        p.a.peer_connection()
            .request(
                &p.a.remote_gateways().list()[0],
                reqwest::Method::DELETE,
                &format!(
                    "{GATEWAY_API_PREFIX}{}",
                    crate::gateway_protocol::PAIRING_PATH
                ),
            )
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(leave.status(), StatusCode::NO_CONTENT);
    for mut socket in sockets {
        let mut byte = [0];
        let read = tokio::time::timeout(std::time::Duration::from_secs(2), socket.read(&mut byte))
            .await
            .expect("unpairing closes the relayed socket");
        assert!(
            matches!(read, Ok(0))
                || read
                    .as_ref()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected a closed socket, got {read:?}"
        );
    }
}

#[tokio::test]
async fn b_checks_pairing_and_claim_before_forwarding_a_websocket() {
    let p = paired().await;
    let path = format!("{GATEWAY_API_PREFIX}{RELAY_PATH}/dev/api/v1/voice");
    let stale = signed(
        &claim("/dev@cloud/", 0, Some(device("device-1"))),
        &p.credential,
    );
    let current = signed(
        &claim(
            "/dev@cloud/",
            chrono::Utc::now().timestamp(),
            Some(device("device-1")),
        ),
        &p.credential,
    );
    let client = lucidos_local_token::client::client_builder()
        .http1_only()
        .build()
        .unwrap();
    for (credential, headers) in [("unpaired", current), (p.credential.as_str(), stale)] {
        let request = client.get(format!("{}{path}", p.b_address));
        let response = crate::remote_gateways::tests::proxy_headers()
            .apply(request)
            .header(HEADER_GATEWAY_CREDENTIAL, credential)
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, "websocket")
            .headers(headers)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(p.last_seen().is_none());
    }
}

#[tokio::test]
async fn a_paired_device_reaches_bs_engine_under_a_namespaced_id_and_the_outside_prefix() {
    let p = paired().await;
    let response = p
        .device_get("/dev@cloud/api/v1/threads/list?limit=5", &[])
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_bytes(response).await, b"ok");
    let seen = p.last_seen().expect("B's engine was reached");
    assert!(
        seen.starts_with("get /api/v1/threads/list?limit=5\n"),
        "{seen}"
    );
    let device = format!("x-lucidos-device-id: {}:device-1\n", p.pairing_id).to_lowercase();
    assert!(seen.contains(&device), "{seen}");
    assert!(
        seen.contains("x-lucidos-device-label: my%20iphone\n"),
        "{seen}"
    );
    assert!(seen.contains("x-forwarded-prefix: /dev@cloud/\n"), "{seen}");
    for never in [
        HEADER_GATEWAY_CREDENTIAL,
        HEADER_RELAY_CLAIM,
        HEADER_RELAY_SIGNATURE,
    ] {
        assert!(!seen.contains(never), "{never} reached the engine: {seen}");
    }
    assert!(!seen.contains(&p.credential.to_lowercase()), "{seen}");
}

#[tokio::test]
async fn client_sent_device_prefix_and_relay_headers_are_stripped_on_both_hops() {
    let p = paired().await;
    let response = p
        .device_get(
            "/dev@cloud/api/v1/threads/list",
            &[
                ("x-proxy-token", "forged-proxy-token"),
                ("x-lucidos-device-id", "forged-device"),
                ("x-lucidos-device-label", "Forged"),
                ("x-forwarded-prefix", "/elsewhere/"),
                (HEADER_RELAY_CLAIM, "v1|0|%2F|forged|forged"),
                (HEADER_RELAY_SIGNATURE, "00"),
                (HEADER_GATEWAY_CREDENTIAL, "forged-credential"),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert!(!seen.contains("forged"), "{seen}");
    assert!(!seen.contains("/elsewhere/"), "{seen}");
    assert_eq!(seen.matches("x-lucidos-device-id:").count(), 1, "{seen}");
    assert_eq!(seen.matches("x-forwarded-prefix:").count(), 1, "{seen}");
}

#[tokio::test]
async fn as_cookie_never_reaches_b() {
    let p = paired().await;
    let response = p.device_get("/dev@cloud/api/v1/threads/list", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert!(!seen.contains("cred-abc"), "{seen}");
    assert!(!seen.contains("cookie:"), "{seen}");
}

#[tokio::test]
async fn bs_response_cannot_set_state_on_as_origin() {
    let p = paired().await;
    let response = p.device_get("/dev@cloud/api/v1/origin-state", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    for (name, value) in ORIGIN_STATE_HEADERS {
        let arrived = response
            .headers()
            .get_all(*name)
            .iter()
            .any(|v| v.as_bytes() == value.as_bytes());
        assert!(!arrived, "{name} reached A's origin");
    }
    assert!(response.headers().contains_key(header::CONTENT_TYPE));
}

#[test]
fn the_relay_drops_origin_state_headers_and_keeps_the_rest() {
    for (name, _) in ORIGIN_STATE_HEADERS {
        let name = axum::http::HeaderName::from_static(name);
        assert!(!super::relays_response_header(&name), "{name}");
    }
    for kept in ["content-type", "cache-control", "etag", "x-request-id"] {
        let name = axum::http::HeaderName::from_static(kept);
        assert!(super::relays_response_header(&name), "{kept}");
    }
}

#[tokio::test]
async fn a_compressed_body_crosses_untouched() {
    let p = paired().await;
    let response = p
        .device_get("/dev@cloud/api/v1/gz", &[("accept-encoding", "gzip")])
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    assert_eq!(body_bytes(response).await, GZIP_BYTES);
    assert!(p.last_seen().unwrap().contains("accept-encoding: gzip"));
}

#[tokio::test]
async fn an_event_stream_flows_live_chunk_by_chunk() {
    use futures::StreamExt as _;
    let mut p = paired().await;
    let response = p.device_get("/dev@cloud/api/v1/events", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let first = body.next().await.expect("a first chunk").unwrap();
    assert_eq!(&first[..], b"data: one\n\n");
    p.release.take().unwrap().send(()).unwrap();
    let second = body.next().await.expect("a second chunk").unwrap();
    assert_eq!(&second[..], b"data: two\n\n");
}

#[tokio::test]
async fn a_relayed_event_stream_counts_its_connection_until_it_closes() {
    use crate::relay_timing::TrafficSummary;
    use futures::StreamExt as _;
    let p = paired().await;
    let mut req = axum::http::Request::builder()
        .uri("/dev@cloud/api/v1/events")
        .header(
            header::COOKIE,
            format!("{}; lucidos-remote-client=1", p.cookie()),
        )
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(crate::pairing::Peer {
        remote: "127.0.0.1:51234".parse().unwrap(),
        local: "127.0.0.1:8443".parse().unwrap(),
        public_listener: false,
    });
    let response = p.to_a(req).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    body.next().await.expect("a first chunk").unwrap();
    assert_eq!(
        p.a.relay_traffic().summary("/dev@cloud"),
        TrafficSummary {
            connections: 1,
            streams: 1
        }
    );
    drop(body);
    assert_eq!(
        p.a.relay_traffic().summary("/dev@cloud"),
        TrafficSummary::default()
    );
}

#[tokio::test]
async fn a_posted_body_streams_through() {
    let p = paired().await;
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/dev@cloud/api/v1/threads")
        .header(header::COOKIE, p.cookie())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, "2")
        .body(Body::from("{}"))
        .unwrap();
    let response = p.to_a(req).await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert!(seen.starts_with("post /api/v1/threads\n"), "{seen}");
    assert!(seen.contains("content-length: 2\n"), "{seen}");
}

#[tokio::test]
async fn switch_reaches_bs_engine_as_the_tapping_device() {
    let p = paired().await;
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/dev@cloud/api/v1/restart")
        .header(header::COOKIE, p.cookie())
        .header("x-lucidos-device-id", "device-1")
        .body(Body::empty())
        .unwrap();
    let response = p.to_a(req).await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert!(seen.starts_with("post /api/v1/restart\n"), "{seen}");
    let device = format!("x-lucidos-device-id: {}:device-1\n", p.pairing_id).to_lowercase();
    assert!(seen.contains(&device), "{seen}");
    assert_eq!(seen.matches("x-lucidos-device-id:").count(), 1, "{seen}");
}

#[tokio::test]
async fn the_bare_route_redirects_to_its_trailing_slash() {
    let p = paired().await;
    let response = p.device_get("/dev@cloud", &[]).await;
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(response.headers()[header::LOCATION], "/dev@cloud/");
}

#[tokio::test]
async fn an_unknown_remote_gateway_is_a_404_and_reaches_nothing() {
    let p = paired().await;
    let response = p
        .device_get("/dev@elsewhere/api/v1/threads/list", &[])
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(p.last_seen().is_none());
}

#[tokio::test]
async fn an_unreachable_remote_gateway_sends_a_page_load_to_the_list() {
    let p = paired().await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("https://{}", closed.local_addr().unwrap());
    drop(closed);
    p.a.remote_gateways()
        .add(RemoteGateway {
            gateway_id: None,
            name: "down".to_string(),
            address,
            pairing_id: p.pairing_id.clone(),
            credential: p.credential.clone(),
            headers: Default::default(),
            gateway_protocol: 1,
            added_at: "2020-01-01T00:00:00Z".to_string(),
            rotation: Default::default(),
            return_access: None,
            trusted_pairing: false,
        })
        .unwrap();
    let page = p
        .device_get("/dev@down/", &[("sec-fetch-dest", "document")])
        .await;
    assert_eq!(page.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(page.headers()[header::LOCATION], "/~/?pick");
    let call = p.device_get("/dev@down/api/v1/threads/list", &[]).await;
    assert_eq!(call.status(), StatusCode::BAD_GATEWAY);
    let body = axum::body::to_bytes(call.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["remote_gateway"], "down");
    assert_eq!(body["reason_kind"], "refused");
}

#[tokio::test]
async fn a_dot_segment_never_reaches_another_gateway_call() {
    let p = paired().await;
    for path in [
        "/dev@cloud/../../~/api/gateway/v1/pairing",
        "/dev@cloud/%2e%2e/%2e%2e/~/api/gateway/v1/pairing",
    ] {
        let response = p.device_get(path, &[]).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }
    assert_eq!(p.b.paired_gateways().list().len(), 1, "the pairing stands");
}

#[tokio::test]
async fn an_unpaired_caller_on_a_never_reaches_b() {
    let p = paired().await;
    let req = axum::http::Request::builder()
        .uri("/dev@cloud/api/v1/threads/list")
        .body(Body::empty())
        .unwrap();
    assert_eq!(p.to_a(req).await.status(), StatusCode::UNAUTHORIZED);
    assert!(p.last_seen().is_none());
}

#[tokio::test]
async fn a_local_workspace_of_the_same_name_keeps_its_route() {
    let p = paired().await;
    let local_seen: Seen = Arc::default();
    let (_release, held) = tokio::sync::oneshot::channel();
    let local_dir = test_engine::scratch();
    p.a.set_route_for_test(
        "dev",
        test_engine::serve(&local_dir, engine(local_seen.clone(), held)),
    );

    let response = p.device_get("/dev/api/v1/threads/list", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let local = local_seen.lock().unwrap().last().cloned().unwrap();
    assert!(local.contains("x-forwarded-prefix: /dev/\n"), "{local}");
    assert!(p.last_seen().is_none(), "the local route stayed local");

    p.device_get("/dev@cloud/api/v1/threads/list", &[]).await;
    assert!(p.last_seen().is_some(), "the remote route went to B");
    assert_eq!(local_seen.lock().unwrap().len(), 1);
}

async fn to_b(p: &Paired, path: &str, headers: HeaderMap) -> reqwest::StatusCode {
    let client = lucidos_local_token::client::client_builder()
        .build()
        .unwrap();
    client
        .get(format!(
            "{}{GATEWAY_API_PREFIX}{RELAY_PATH}{path}",
            p.b_address
        ))
        .headers(headers)
        .header("x-proxy-token", "proxy-secret")
        .send()
        .await
        .unwrap()
        .status()
}

fn credential_and_claim(credential: &str, claim: &RelayClaim, key: &str) -> HeaderMap {
    let mut headers = signed(claim, key);
    headers.insert(HEADER_GATEWAY_CREDENTIAL, credential.parse().unwrap());
    headers
}

fn fresh(device: Option<AuthenticatedDevice>) -> RelayClaim {
    claim("/dev@cloud/", chrono::Utc::now().timestamp(), device)
}

#[tokio::test]
async fn a_minimum_supported_contract_gateway_can_probe_and_relay_to_an_updated_peer() {
    use crate::remote_browser::{advertised_contract, contract_binding, ClientContract};
    use lucidos_gateway_stamp::workspace_client::MIN_SUPPORTED_VERSION;

    let p = paired().await;
    let client = lucidos_local_token::client::client_builder()
        .build()
        .unwrap();
    let health = client
        .get(format!(
            "{}{}",
            p.b_address,
            crate::peers::GATEWAY_HEALTH_PATH
        ))
        .header("x-proxy-token", "proxy-secret")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let gateway = advertised_contract(&serde_json::from_slice(&health).unwrap()).unwrap();
    let (claim, mut headers) = signed_claim_headers(
        &p.a,
        &p.credential,
        "/dev@cloud/".into(),
        Some(device("device-1")),
    )
    .unwrap();
    headers.insert(HEADER_GATEWAY_CREDENTIAL, p.credential.parse().unwrap());
    let engine = client
        .get(format!(
            "{}{GATEWAY_API_PREFIX}{RELAY_PATH}/dev/~client",
            p.b_address
        ))
        .header("x-proxy-token", "proxy-secret")
        .headers(headers.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();

    let engine: ClientContract = serde_json::from_slice(&engine).unwrap();

    for contract in [&gateway, &engine] {
        assert!((contract.min..=contract.max).contains(&MIN_SUPPORTED_VERSION));
        assert!(!(contract.min..=contract.max).contains(&(MIN_SUPPORTED_VERSION - 1)));
    }
    let binding = contract_binding(&gateway, &engine);
    let signature = sign_contract(&p.credential, &claim, &binding);
    headers.insert(HEADER_RELAY_CONTRACT, signature.parse().unwrap());
    assert_eq!(
        to_b(&p, "/dev/api/v1/threads/list", headers).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn b_refuses_a_relay_without_a_current_pairings_credential() {
    let p = paired().await;
    let path = "/dev/api/v1/threads/list";
    let good = fresh(Some(device("device-1")));
    assert_eq!(to_b(&p, path, signed(&good, &p.credential)).await, 401);
    let wrong = credential_and_claim("wrong-credential", &good, "wrong-credential");
    assert_eq!(to_b(&p, path, wrong).await, 401);
    assert!(p.last_seen().is_none());
    let right = credential_and_claim(&p.credential, &good, &p.credential);
    assert_eq!(to_b(&p, path, right).await, 200);
}

#[tokio::test]
async fn b_serves_its_own_client_shell_and_assets_to_a_relayed_device() {
    let p = paired().await;
    assert!(crate::remote_browser::contract()
        .has(lucidos_gateway_stamp::workspace_client::PEER_SERVED_CLIENT));
    let client = lucidos_local_token::client::client_builder()
        .build()
        .unwrap();
    let get = |path: &str| {
        let claim = fresh(Some(device("device-1")));
        client
            .get(format!(
                "{}{GATEWAY_API_PREFIX}{RELAY_PATH}{path}",
                p.b_address
            ))
            .headers(credential_and_claim(&p.credential, &claim, &p.credential))
            .header("x-proxy-token", "proxy-secret")
            .header(header::ACCEPT, "text/html")
            .send()
    };
    let shell = get("/dev/").await.unwrap();
    assert_eq!(shell.status(), 200);
    assert_eq!(shell.text().await.unwrap(), PAGE);
    let seen = p.last_seen().expect("B's engine served the shell");
    assert!(seen.starts_with("get /\n"), "{seen}");
    assert!(seen.contains("x-forwarded-prefix: /dev@cloud/\n"), "{seen}");

    let asset = get("/dev/assets/index-abc.js").await.unwrap();
    assert_eq!(asset.status(), 200);
    let seen = p.last_seen().expect("B's engine served the asset");
    assert!(seen.starts_with("get /assets/index-abc.js\n"), "{seen}");
}

#[tokio::test]
async fn b_refuses_a_forged_or_stale_claim_under_a_good_credential() {
    let p = paired().await;
    let path = "/dev/api/v1/threads/list";
    let forged = credential_and_claim(&p.credential, &fresh(None), "not-the-credential");
    assert_eq!(to_b(&p, path, forged).await, 401);
    let old = claim("/dev@cloud/", chrono::Utc::now().timestamp() - 3600, None);
    let stale = credential_and_claim(&p.credential, &old, &p.credential);
    assert_eq!(to_b(&p, path, stale).await, 401);
    assert!(p.last_seen().is_none());
}

#[tokio::test]
async fn unpair_on_b_refuses_the_very_next_relayed_request() {
    let p = paired().await;
    let path = "/dev@cloud/api/v1/threads/list";
    assert_eq!(p.device_get(path, &[]).await.status(), StatusCode::OK);
    assert!(p.b.paired_gateways().unpair(&p.pairing_id).unwrap());
    p.seen.lock().unwrap().clear();
    assert_eq!(
        p.device_get(path, &[]).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(p.last_seen().is_none());
}

#[tokio::test]
async fn an_ended_pairing_records_no_relayed_user() {
    let p = paired().await;
    assert!(p.b.paired_gateways().unpair(&p.pairing_id).unwrap());
    let gateway = crate::gateway_protocol::AuthenticatedGateway {
        pairing_id: p.pairing_id.clone(),
        label: "laptop".into(),
        may_manage: false,
        may_control: false,
        may_admin: false,
        remote_starts: Default::default(),
    };
    let device = AuthenticatedDevice {
        id: namespaced_device_id(&p.pairing_id, "device-1"),
        label: "Phone".into(),
    };
    let user = RelayedUser {
        id: "op-1".into(),
        name: "Sam".into(),
        emails: vec![],
    };
    record_relayed_user(&p.b, &gateway, &device, user, Default::default());
    assert!(p.b.directory().relayed.is_empty());
}

#[tokio::test]
async fn a_claim_with_no_device_reaches_only_public_app_assets() {
    let p = paired().await;
    let anonymous = credential_and_claim(&p.credential, &fresh(None), &p.credential);
    assert_eq!(
        to_b(&p, "/dev/api/v1/threads/list", anonymous.clone()).await,
        401
    );
    assert!(p.last_seen().is_none());
    assert_eq!(
        to_b(&p, "/dev/api/v1/fonts/inter.woff2", anonymous).await,
        200
    );
    assert!(p
        .last_seen()
        .unwrap()
        .starts_with("get /api/v1/fonts/inter.woff2\n"));
}

#[tokio::test]
async fn a_claim_with_no_device_reaches_the_oauth_callback_and_no_sibling_route() {
    let p = paired().await;
    let anonymous = credential_and_claim(&p.credential, &fresh(None), &p.credential);
    for sibling in [
        "/dev/api/v1/internal/oauth/callback/x?state=%2Fdev%40cloud%2F~n",
        "/dev/api/v1/internal/oauth?state=%2Fdev%40cloud%2F~n",
        "/dev/oauth/callback?state=%2Fdev%40cloud%2F~n",
    ] {
        assert_eq!(to_b(&p, sibling, anonymous.clone()).await, 401, "{sibling}");
    }
    assert!(p.last_seen().is_none());

    let callback = "/dev/api/v1/internal/oauth/callback?code=c&state=%2Fdev%40cloud%2F~n&x=leak";
    assert_eq!(to_b(&p, callback, anonymous).await, 200);
    let seen = p.last_seen().unwrap();
    assert!(
        seen.starts_with("get /api/v1/internal/oauth/callback?code=c&state=%2fdev%40cloud%2f~n\n"),
        "{seen}"
    );
    assert!(!seen.contains("x-forwarded-prefix"), "{seen}");
}

#[tokio::test]
async fn a_relayed_callback_whose_state_names_another_workspace_reaches_nothing() {
    let p = paired().await;
    let anonymous = credential_and_claim(&p.credential, &fresh(None), &p.credential);
    for state in ["%2Fdev%2F~n", "%2Fother%40cloud%2F~n", "n"] {
        let path = format!("/dev/api/v1/internal/oauth/callback?code=c&state={state}");
        assert_eq!(to_b(&p, &path, anonymous.clone()).await, 404, "{state}");
    }
    assert!(p.last_seen().is_none());
}

#[tokio::test]
async fn the_relay_is_one_way_a_credential_opens_nothing_on_its_holder() {
    let p = paired().await;
    for path in [
        "/dev@cloud/api/v1/threads/list",
        "/~/api/gateway/v1/pairing",
        "/~/api/gateway/v1/relay/dev/api/v1/threads/list",
        "/~/api/v1/remote-gateways",
    ] {
        let mut req = axum::http::Request::builder()
            .uri(path)
            .body(Body::empty())
            .unwrap();
        *req.headers_mut() = credential_and_claim(&p.credential, &fresh(None), &p.credential);
        assert_eq!(
            p.to_a(req).await.status(),
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
    }
    assert!(p.last_seen().is_none());
}

#[test]
fn a_remote_frame_capability_is_passed_on_by_shape_alone() {
    let req = |method: &str, path: &str| {
        axum::http::Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap()
    };
    let token = "AAAA";
    let cap = format!("/dev@cloud/~cap/{token}/api/v1/apps/x/index.html");
    assert!(carries_a_remote_frame_capability(&req("GET", &cap)));
    assert!(!carries_a_remote_frame_capability(&req("POST", &cap)));
    let local = format!("/dev/~cap/{token}/api/v1/apps/x/index.html");
    assert!(!carries_a_remote_frame_capability(&req("GET", &local)));
    let dotted = format!("/dev@cloud/~cap/{token}/../../~/api/v1/remote-gateways");
    assert!(!carries_a_remote_frame_capability(&req("GET", &dotted)));
}

const LOCAL_STAMP: &str = "x-lucidos-local-browser: 1\n";

fn local_device_request(p: &Paired, path: &str) -> axum::http::Request<Body> {
    let mut req = axum::http::Request::builder()
        .uri(path)
        .header(header::COOKIE, p.cookie())
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(crate::pairing::Peer {
        remote: "127.0.0.1:50000".parse().unwrap(),
        local: "127.0.0.1:8080".parse().unwrap(),
        public_listener: false,
    });
    req
}

#[tokio::test]
async fn a_browser_on_as_machine_reaches_bs_engine_stamped_local() {
    let p = paired().await;
    let response = p
        .to_a(local_device_request(&p, "/dev@cloud/api/v1/threads/list"))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert_eq!(seen.matches(LOCAL_STAMP).count(), 1, "{seen}");
    assert!(!seen.contains(HEADER_RELAY_LOCAL_BROWSER), "{seen}");
}

#[tokio::test]
async fn a_forged_local_browser_stamp_is_stripped_on_both_hops() {
    let p = paired().await;
    let response = p
        .device_get(
            "/dev@cloud/api/v1/threads/list",
            &[
                (crate::oauth_callback::HEADER_LOCAL_BROWSER, "1"),
                (HEADER_RELAY_LOCAL_BROWSER, "00"),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert!(!seen.contains("local-browser"), "{seen}");
}

#[tokio::test]
async fn b_honours_a_local_browser_stamp_only_under_the_pairing_credential() {
    let p = paired().await;
    let path = "/dev/api/v1/threads/list";
    let claim = fresh(Some(device("device-1")));
    let stamped = |key: &str| {
        let mut headers = credential_and_claim(&p.credential, &claim, &p.credential);
        let stamp = sign_local_browser(key, &claim.encode());
        headers.insert(HEADER_RELAY_LOCAL_BROWSER, stamp.parse().unwrap());
        headers
    };

    assert_eq!(to_b(&p, path, stamped("not-the-credential")).await, 200);
    assert!(!p.last_seen().unwrap().contains("local-browser"));

    let mut replayed = credential_and_claim(&p.credential, &claim, &p.credential);
    let signature = sign(&p.credential, &claim.encode());
    replayed.insert(HEADER_RELAY_LOCAL_BROWSER, signature.parse().unwrap());
    assert_eq!(to_b(&p, path, replayed).await, 200);
    assert!(!p.last_seen().unwrap().contains("local-browser"));

    assert_eq!(to_b(&p, path, stamped(&p.credential)).await, 200);
    assert!(p.last_seen().unwrap().contains(LOCAL_STAMP));
}

const PHONE_ORIGIN: &str = "https://lucidos.corp.example:8443";

fn phone_post(p: &Paired, path: &str, extra: &[(&str, &str)]) -> axum::http::Request<Body> {
    let mut builder = axum::http::Request::post(path)
        .header(header::COOKIE, p.cookie())
        .header(header::HOST, "lucidos.corp.example:8443")
        .header("content-type", "application/json");
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    let mut req = builder.body(Body::from("{}")).unwrap();
    req.extensions_mut().insert(crate::pairing::Peer {
        remote: "100.64.0.9:50000".parse().unwrap(),
        local: "100.64.0.5:8443".parse().unwrap(),
        public_listener: false,
    });
    req
}

fn same_origin_phone() -> [(&'static str, &'static str); 2] {
    [("origin", PHONE_ORIGIN), ("sec-fetch-site", "same-origin")]
}

fn seen_header(seen: &str, name: &str) -> Option<String> {
    let mut values = seen
        .lines()
        .filter_map(|l| l.strip_prefix(&format!("{name}: ")));
    let value = values.next().map(str::to_string);
    assert_eq!(values.next(), None, "{name} arrived twice: {seen}");
    value
}

#[tokio::test]
async fn a_phones_https_origin_crosses_both_gateways_as_a_stamped_value() {
    let p = paired().await;
    let key = lucidos_gateway_stamp::StampKey::read_handover("cd".repeat(32).as_bytes()).unwrap();
    let verifier =
        lucidos_gateway_stamp::StampKey::read_handover("cd".repeat(32).as_bytes()).unwrap();
    p.b.set_stamp_key_for_test("dev", key);
    let path = "/dev@cloud/api/v1/oauth/reauthorize";
    let response = p.to_a(phone_post(&p, path, &same_origin_phone())).await;
    assert_eq!(response.status(), StatusCode::OK);

    let seen = p.last_seen().unwrap();
    assert_eq!(
        seen_header(&seen, "x-lucidos-browser-origin").as_deref(),
        Some(PHONE_ORIGIN)
    );
    assert_eq!(seen_header(&seen, "origin"), None, "{seen}");
    assert_eq!(seen_header(&seen, "sec-fetch-site"), None, "{seen}");
    assert!(!seen.contains("local-browser"), "{seen}");
    assert!(!seen.contains("x-lucidos-relay-"), "{seen}");

    let stamp = seen_header(&seen, "x-lucidos-browser-origin-stamp").unwrap();
    let device = namespaced_device_id(&p.pairing_id, "device-1");
    let claim = |workspace_id, device_id, origin| lucidos_gateway_stamp::Claim::BrowserOrigin {
        workspace_id,
        device_id,
        origin,
    };
    assert!(verifier.verify_now(&stamp, claim("dev", &device, PHONE_ORIGIN)));
    assert!(!verifier.verify_now(&stamp, claim("dev", "device-1", PHONE_ORIGIN)));
    assert!(!verifier.verify_now(&stamp, claim("other", &device, PHONE_ORIGIN)));
    assert!(!verifier.verify_now(&stamp, claim("dev", &device, "https://evil.example")));
}

#[tokio::test]
async fn a_phone_cannot_forge_its_origin_on_either_hop() {
    let p = paired().await;
    p.b.set_stamp_key_for_test("dev", lucidos_gateway_stamp::StampKey::generate().unwrap());
    let forged = [
        ("x-lucidos-browser-origin", "https://evil.example"),
        ("x-lucidos-browser-origin-stamp", "v1.1.00"),
        (HEADER_RELAY_BROWSER_ORIGIN, "https://evil.example"),
        (HEADER_RELAY_BROWSER_ORIGIN_SIGNATURE, "00"),
    ];
    let path = "/dev@cloud/api/v1/oauth/reauthorize";
    let response = p.to_a(phone_post(&p, path, &forged)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert!(!seen.contains("browser-origin"), "{seen}");
    assert!(!seen.contains("evil.example"), "{seen}");
}

#[tokio::test]
async fn b_honours_an_origin_only_under_the_pairing_credential_and_its_own_claim() {
    let p = paired().await;
    p.b.set_stamp_key_for_test("dev", lucidos_gateway_stamp::StampKey::generate().unwrap());
    let path = "/dev/api/v1/threads/list";
    let claim = fresh(Some(device("device-1")));
    let with = |origin: &str, signature: Option<String>| {
        let mut headers = credential_and_claim(&p.credential, &claim, &p.credential);
        headers.insert(HEADER_RELAY_BROWSER_ORIGIN, origin.parse().unwrap());
        if let Some(signature) = signature {
            headers.insert(
                HEADER_RELAY_BROWSER_ORIGIN_SIGNATURE,
                signature.parse().unwrap(),
            );
        }
        headers
    };
    let other_claim = fresh(Some(device("device-2"))).encode();
    for refused in [
        with(PHONE_ORIGIN, None),
        with(
            PHONE_ORIGIN,
            Some(sign_browser_origin("other", &claim.encode(), PHONE_ORIGIN)),
        ),
        with(
            PHONE_ORIGIN,
            Some(sign_browser_origin(
                &p.credential,
                &other_claim,
                PHONE_ORIGIN,
            )),
        ),
        with(
            "https://evil.example",
            Some(sign_browser_origin(
                &p.credential,
                &claim.encode(),
                PHONE_ORIGIN,
            )),
        ),
        with(
            "null",
            Some(sign_browser_origin(&p.credential, &claim.encode(), "null")),
        ),
    ] {
        assert_eq!(to_b(&p, path, refused).await, 200);
        let seen = p.last_seen().unwrap();
        assert!(!seen.contains("browser-origin"), "{seen}");
    }

    let signature = sign_browser_origin(&p.credential, &claim.encode(), PHONE_ORIGIN);
    assert_eq!(
        to_b(&p, path, with(PHONE_ORIGIN, Some(signature))).await,
        200
    );
    let seen = p.last_seen().unwrap();
    assert_eq!(
        seen_header(&seen, "x-lucidos-browser-origin").as_deref(),
        Some(PHONE_ORIGIN)
    );
}

#[tokio::test]
async fn an_origin_goes_to_no_engine_without_a_stamp_key() {
    let p = paired().await;
    let path = "/dev@cloud/api/v1/oauth/reauthorize";
    let response = p.to_a(phone_post(&p, path, &same_origin_phone())).await;
    assert_eq!(response.status(), StatusCode::OK);
    let seen = p.last_seen().unwrap();
    assert!(!seen.contains("browser-origin"), "{seen}");
}

#[tokio::test]
async fn a_relayed_device_arrives_with_as_user() {
    let p = paired().await;
    let response = p.device_get("/dev@cloud/api/v1/threads/list", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let relayed = p.b.directory().relayed;
    assert_eq!(relayed.len(), 1, "{relayed:?}");
    assert_eq!(
        relayed[0].name,
        lucidos_gateway_base::gateway_event_log::FIRST_USER_NAME
    );
    assert_eq!(
        relayed[0].device_id,
        namespaced_device_id(&p.pairing_id, "device-1")
    );
    let row =
        p.b.directory()
            .device_identities()
            .into_iter()
            .find(|d| d.id == relayed[0].device_id)
            .unwrap();
    assert_eq!(row.home_gateway_id.as_deref(), Some(p.a.gateway_id()));
    assert_eq!(row.approval, Some(Approval::None));
    assert!(
        matches!(row.access, Some(lucidos_gateway_base::gateway_event_log::Access::Relayed { native_id, paired_at: Some(_), .. }) if native_id == "device-1")
    );
    assert!(relayed[0]
        .user_id
        .starts_with(&format!("{}:", p.pairing_id)));
    let seen = p.last_seen().unwrap();
    assert!(!seen.contains(HEADER_RELAY_USER), "{seen}");
}

#[tokio::test]
async fn an_unsigned_or_forged_user_names_nobody() {
    let p = paired().await;
    let path = "/dev/api/v1/threads/list";
    let claim = fresh(Some(device("device-1")));
    let user = RelayedUser {
        id: "op-1".into(),
        name: "Sam".into(),
        emails: vec!["sam@example.com".into()],
    }
    .encode();

    let mut unsigned = credential_and_claim(&p.credential, &claim, &p.credential);
    unsigned.insert(HEADER_RELAY_USER, user.parse().unwrap());
    assert_eq!(to_b(&p, path, unsigned).await, 200);

    let mut forged = credential_and_claim(&p.credential, &claim, &p.credential);
    forged.insert(HEADER_RELAY_USER, user.parse().unwrap());
    let signature = sign_user("not-the-credential", &claim.encode(), &user);
    forged.insert(HEADER_RELAY_USER_SIGNATURE, signature.parse().unwrap());
    assert_eq!(to_b(&p, path, forged).await, 200);

    assert!(p.b.directory().relayed.is_empty());

    let mut signed = credential_and_claim(&p.credential, &claim, &p.credential);
    signed.insert(HEADER_RELAY_USER, user.parse().unwrap());
    let signature = sign_user(&p.credential, &claim.encode(), &user);
    signed.insert(HEADER_RELAY_USER_SIGNATURE, signature.parse().unwrap());
    assert_eq!(to_b(&p, path, signed).await, 200);
    assert_eq!(p.b.directory().relayed[0].name, "Sam");
    assert_eq!(p.b.directory().relayed[0].emails, vec!["sam@example.com"]);
}

#[tokio::test]
async fn an_older_a_with_the_operator_header_is_served_and_names_nobody() {
    let p = paired().await;
    let claim = fresh(Some(device("device-1")));
    let user = RelayedUser {
        id: "op-1".into(),
        name: "Sam".into(),
        emails: Vec::new(),
    }
    .encode();
    let mut headers = credential_and_claim(&p.credential, &claim, &p.credential);
    headers.insert("x-lucidos-relay-operator", user.parse().unwrap());
    let signature = sign(
        &p.credential,
        &format!("{}|operator|{user}", claim.encode()),
    );
    headers.insert(
        "x-lucidos-relay-operator-signature",
        signature.parse().unwrap(),
    );
    assert_eq!(to_b(&p, "/dev/api/v1/threads/list", headers).await, 200);
    assert!(p.b.directory().relayed.is_empty());
}

#[test]
fn a_user_header_signed_with_the_operator_binding_names_nobody() {
    let claim = fresh(Some(device("device-1"))).encode();
    let user = "op-1|Sam";
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_RELAY_CLAIM, claim.parse().unwrap());
    headers.insert(HEADER_RELAY_USER, user.parse().unwrap());
    let signature = sign("cred", &format!("{claim}|operator|{user}"));
    headers.insert(HEADER_RELAY_USER_SIGNATURE, signature.parse().unwrap());
    assert_eq!(signed_user(&headers, "cred"), None);
}

#[test]
fn a_user_round_trips_its_emails_and_an_older_shape_has_none() {
    let user = RelayedUser {
        id: "op-1".into(),
        name: "Sam | K".into(),
        emails: vec!["sam@example.com".into(), "s,k@example.org".into()],
    };
    assert_eq!(RelayedUser::decode(&user.encode()), Some(user));
    let older = RelayedUser::decode("op-1|Sam").unwrap();
    assert!(older.emails.is_empty(), "an older gateway signs no emails");
}

async fn counted() -> (Paired, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let (probes, changed) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    let (count, change) = (probes.clone(), changed.clone());
    let p = paired_with_engine(move |_, _| {
        axum::Router::new().fallback(move |req: Request| {
            let health = req.uri().path() == "/api/v1/health";
            count.fetch_add(health.into(), Ordering::SeqCst);
            let mut contract = lucidos_gateway_stamp::workspace_client::ClientContract::engine();
            if change.load(Ordering::SeqCst) {
                contract.capabilities.push("future-addition".into());
            }
            let body = serde_json::json!({ "workspace_client": contract });
            async move { axum::Json(body) }
        })
    })
    .await;
    (p, probes, changed)
}

#[tokio::test]
async fn a_burst_shares_one_probe_and_a_navigation_always_probes() {
    let (p, probes, _) = counted().await;
    let path = "/dev@cloud/api/v1/threads/list";
    let burst = (0..20).map(|_| p.device_get(path, &[]));
    for response in futures::future::join_all(burst).await {
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    for _ in 0..2 {
        let page = p.device_get("/dev@cloud/", &[("sec-fetch-dest", "document")]);
        assert_eq!(page.await.status(), StatusCode::OK);
    }
    assert_eq!(probes.load(Ordering::SeqCst), 3);
    p.a.remote_gateways().remove("cloud").unwrap();
    assert_eq!(
        p.device_get(path, &[]).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_cold_navigation_warms_the_probe_for_the_first_api_request() {
    let (p, probes, _) = counted().await;
    let page = p
        .device_get(
            "/dev@cloud/?notification=example",
            &[("sec-fetch-dest", "document")],
        )
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(!page.headers().contains_key("x-lucidos-boot-splash"));
    let api = p.device_get("/dev@cloud/api/v1/threads/list", &[]).await;
    assert_eq!(api.status(), StatusCode::OK);
    assert_eq!(probes.load(Ordering::SeqCst), 1);
}

const DOCUMENT: &[(&str, &str)] = &[("sec-fetch-dest", "document")];
const SPLASH_WAIT: &[(&str, &str)] = &[
    ("sec-fetch-dest", "empty"),
    ("accept", "text/html"),
    ("x-lucidos-splash-wait", "1"),
];

fn route_through(p: &Paired, wrap: impl FnOnce(axum::Router) -> axum::Router) {
    let listener = serve_https(crate::remote_gateways::tests::proxy_guard(wrap(
        crate::server::gateway_router(p.b.clone()),
    )));
    let mut remote = p.a.remote_gateways().remove("cloud").unwrap().unwrap();
    remote.address = format!("https://localhost:{}", listener.port());
    p.a.remote_gateways().add(remote).unwrap();
}

struct HeldDocument {
    release: Arc<tokio::sync::Semaphore>,
    probes: Arc<AtomicUsize>,
    opens: Arc<AtomicUsize>,
}

fn hold_document(p: &Paired, phase: &str) -> HeldDocument {
    hold_peer_response(
        p,
        format!("{GATEWAY_API_PREFIX}{RELAY_PATH}/dev{phase}"),
        |response| response,
    )
}

fn hold_peer_response(p: &Paired, held: String, finish: fn(Response) -> Response) -> HeldDocument {
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let probes = Arc::new(AtomicUsize::new(0));
    let opens = Arc::new(AtomicUsize::new(0));
    let (gate, probe_hits, open_hits) = (release.clone(), probes.clone(), opens.clone());
    let probe = format!("{GATEWAY_API_PREFIX}{RELAY_PATH}/dev/~client");
    let open = format!("{probe}/open");
    route_through(p, |router| {
        router.layer(axum::middleware::from_fn(
            move |req: Request, next: axum::middleware::Next| {
                assert!(!req.headers().contains_key("x-lucidos-splash-wait"));
                let delay = req.uri().path() == held;
                if req.uri().path() == probe {
                    probe_hits.fetch_add(1, Ordering::SeqCst);
                } else if req.uri().path() == open {
                    open_hits.fetch_add(1, Ordering::SeqCst);
                }
                let gate = gate.clone();
                async move {
                    let response = next.run(req).await;
                    if delay {
                        let _ = gate.acquire().await;
                        return finish(response);
                    }
                    response
                }
            },
        ))
    });
    HeldDocument {
        release,
        probes,
        opens,
    }
}

async fn opening_splash(p: &Paired, url: &str) -> String {
    let splash = tokio::time::timeout(
        crate::relay_navigation::SPLASH_DELAY * 10,
        p.device_get(url, DOCUMENT),
    )
    .await
    .expect("the splash must arrive before B is released");
    assert_eq!(splash.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(splash.headers()["x-lucidos-boot-splash"], "1");
    assert_eq!(splash.headers()[header::CACHE_CONTROL], "no-store");
    String::from_utf8(body_bytes(splash).await).unwrap()
}

#[tokio::test]
async fn slow_remote_notification_resumes_once_at_the_same_url() {
    let p = paired().await;
    let held = hold_document(&p, "/~client");
    let url = "/dev@cloud/?notification=example%3A42";
    let splash = opening_splash(&p, url).await;
    assert!(splash.contains("Opening notification"));
    assert!(splash.contains("notification-progress-status"));
    assert!(splash.contains("x-lucidos-splash-wait"));
    assert!(!splash.contains("lucidos-splash-mark-formed"));

    let wait = p.device_get(url, SPLASH_WAIT);
    tokio::pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());
    held.release.close();
    assert_eq!(wait.await.status(), StatusCode::NO_CONTENT);
    assert_eq!(p.device_get(url, DOCUMENT).await.status(), StatusCode::OK);
    assert_eq!(held.probes.load(Ordering::SeqCst), 1);
    assert_eq!(p.device_get(url, DOCUMENT).await.status(), StatusCode::OK);
    assert_eq!(held.probes.load(Ordering::SeqCst), 2);
    assert_eq!(held.opens.load(Ordering::SeqCst), 0);
    assert_eq!(
        p.device_get(url, SPLASH_WAIT).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn splash_wait_only_attaches_to_the_same_device_target_and_pairing_generation() {
    let p = paired().await;
    let held = hold_document(&p, "/~client");
    let url = "/dev@cloud/?notification=example";
    opening_splash(&p, url).await;
    p.a.seed_device_for_test(auth::PairedDevice {
        id: "device-2".into(),
        label: "Second browser".into(),
        credential_digest: auth::digest("cred-def"),
        paired_at: "2020-01-01T00:00:00Z".into(),
        last_seen_at: None,
    })
    .unwrap();
    for (cookie, status) in [
        ("".to_string(), StatusCode::UNAUTHORIZED),
        (
            format!("{}=cred-def", p.a.device_cookie_name()),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let mut req = Request::builder().uri(url).header(header::COOKIE, cookie);
        for (name, value) in SPLASH_WAIT {
            req = req.header(*name, *value);
        }
        assert_eq!(
            p.to_a(req.body(Body::empty()).unwrap()).await.status(),
            status
        );
    }
    let wrong = p
        .device_get("/dev@cloud/?notification=other", SPLASH_WAIT)
        .await;
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
    held.release.close();
    assert_eq!(
        p.device_get(url, SPLASH_WAIT).await.status(),
        StatusCode::NO_CONTENT
    );
    p.a.remote_gateways()
        .set_trusted_pairing("cloud", true)
        .unwrap();
    assert_eq!(
        p.device_get(url, SPLASH_WAIT).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(p.device_get(url, DOCUMENT).await.status(), StatusCode::OK);
    assert_eq!(held.probes.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn slow_remote_startup_continues_with_the_normal_boot_poller() {
    let p = paired_with_engine(|_, _| {
        axum::Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE })
    })
    .await;
    let held = hold_peer_response(
        &p,
        format!("{GATEWAY_API_PREFIX}{RELAY_PATH}/dev/~client/open"),
        |_| {
            (
                StatusCode::ACCEPTED,
                axum::Json(crate::remote_browser::RemoteStartup {
                    label: "Starting engine…".into(),
                }),
            )
                .into_response()
        },
    );
    let url = "/dev@cloud/index.html";
    let splash = opening_splash(&p, url).await;
    assert!(splash.contains("Opening dev…"));
    assert!(splash.contains("lucidos-splash-mark-formed"));
    held.release.close();
    assert_eq!(
        p.device_get(url, SPLASH_WAIT).await.status(),
        StatusCode::NO_CONTENT
    );
    let startup = p.device_get(url, DOCUMENT).await;
    assert_eq!(startup.status(), StatusCode::SERVICE_UNAVAILABLE);
    let html = String::from_utf8(body_bytes(startup).await).unwrap();
    assert!(html.contains("Starting engine…"));
    assert!(html.contains(r#"data-poll-secs="2""#));
    assert!(!html.contains("x-lucidos-splash-wait"));
    assert_eq!(held.probes.load(Ordering::SeqCst), 1);
    assert_eq!(held.opens.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn slow_remote_refusals_keep_the_original_picker_redirect() {
    fn incompatibility(_: Response) -> Response {
        crate::remote_browser::PeerContractMismatch::response(None, false)
    }
    fn unavailable(_: Response) -> Response {
        StatusCode::BAD_GATEWAY.into_response()
    }
    fn unsupported_gateway(_: Response) -> Response {
        axum::Json(serde_json::json!({})).into_response()
    }
    let refusals = [
        (
            format!("{GATEWAY_API_PREFIX}{RELAY_PATH}/dev/~client"),
            incompatibility as fn(Response) -> Response,
            StatusCode::SEE_OTHER,
            "/~/?pick&incompatible=",
        ),
        (
            crate::peers::GATEWAY_HEALTH_PATH.into(),
            unavailable,
            StatusCode::TEMPORARY_REDIRECT,
            "/~/?pick",
        ),
        (
            crate::peers::GATEWAY_HEALTH_PATH.into(),
            unsupported_gateway,
            StatusCode::SEE_OTHER,
            "/~/?pick&incompatible=",
        ),
    ];
    for (path, finish, status, location) in refusals {
        let p = paired().await;
        let held = hold_peer_response(&p, path, finish);
        let url = "/dev@cloud/?notification=refused";
        opening_splash(&p, url).await;
        held.release.close();
        assert_eq!(
            p.device_get(url, SPLASH_WAIT).await.status(),
            StatusCode::NO_CONTENT
        );
        let refusal = p.device_get(url, DOCUMENT).await;
        assert_eq!(refusal.status(), status);
        assert!(refusal.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .starts_with(location));
        assert_eq!(held.probes.load(Ordering::SeqCst), 1);
        assert_eq!(
            held.opens.load(Ordering::SeqCst),
            0,
            "a refused gateway must not start B"
        );
    }
}

#[tokio::test]
async fn stale_splash_handover_probes_fresh_without_losing_the_notification() {
    for trusted in [false, true] {
        let (p, _, changed) = counted().await;
        let held = hold_document(&p, "/~client");
        p.a.remote_gateways()
            .set_trusted_pairing("cloud", trusted)
            .unwrap();
        let url = "/dev@cloud/?notification=changed";
        opening_splash(&p, url).await;
        held.release.close();
        assert_eq!(
            p.device_get(url, SPLASH_WAIT).await.status(),
            StatusCode::NO_CONTENT
        );
        changed.store(true, Ordering::SeqCst);
        p.b.set_route_for_test("dev", p.b.engine_address("dev").unwrap());
        assert_eq!(p.device_get(url, DOCUMENT).await.status(), StatusCode::OK);
        assert_eq!(held.probes.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn a_preflight_navigation_reuses_the_binding_and_refuses_a_changed_peer() {
    let page = &[("sec-fetch-dest", "document")];
    for trusted in [false, true] {
        let (p, _, changed) = counted().await;
        p.a.remote_gateways()
            .set_trusted_pairing("cloud", trusted)
            .unwrap();
        let health = p.device_get("/dev@cloud/api/v1/health", &[]).await;
        assert_eq!(health.status(), StatusCode::OK);
        changed.store(true, Ordering::SeqCst);
        p.b.set_route_for_test("dev", p.b.engine_address("dev").unwrap());

        let refused = p.device_get("/dev@cloud/?preflight=1", page).await;
        assert_eq!(refused.status(), StatusCode::SEE_OTHER);
        let location = refused.headers()[header::LOCATION].to_str().unwrap();
        assert!(location.starts_with("/~/?pick&"));
        assert!(location.contains("binding-changed=1"));
        assert_eq!(
            p.device_get("/dev@cloud/?preflight=1", page).await.status(),
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn slow_preflight_resumes_without_probing_again_and_keeps_binding_refusals() {
    for change_at in [None, Some("open"), Some("reload")] {
        let (p, _, changed) = counted().await;
        let held = hold_document(&p, "/api/v1/health");
        let change_binding = || {
            changed.store(true, Ordering::SeqCst);
            p.b.set_route_for_test("dev", p.b.engine_address("dev").unwrap());
        };
        let data = p.device_get("/dev@cloud/api/v1/threads/list", &[]).await;
        assert_eq!(data.status(), StatusCode::OK);
        if change_at == Some("open") {
            change_binding();
        }
        let url = "/dev@cloud/?preflight=1";
        assert!(opening_splash(&p, url).await.contains("Opening dev…"));
        held.release.close();
        assert_eq!(
            p.device_get(url, SPLASH_WAIT).await.status(),
            StatusCode::NO_CONTENT
        );
        if change_at == Some("reload") {
            change_binding();
        }
        let result = p.device_get(url, DOCUMENT).await;
        if change_at.is_some() {
            assert_eq!(result.status(), StatusCode::SEE_OTHER);
            assert!(result.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .contains("binding-changed=1"));
        } else {
            assert_eq!(result.status(), StatusCode::OK);
            assert!(!result.headers().contains_key("x-lucidos-boot-splash"));
        }
        assert_eq!(held.probes.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn a_plain_preflight_read_does_not_start_a_stopped_workspace() {
    let p = paired().await;
    p.b.register_for_test(
        lucidos_gateway_base::registry::Workspace::gateway_provisioned(
            "dev".into(),
            "Dev".into(),
            51996,
        ),
    );
    p.b.stop_workspace("dev", None).await.unwrap();
    let response = p.device_get("/dev@cloud/api/v1/health", &[]).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.headers()[crate::server::WORKSPACE_STATE_HEADER],
        crate::server::WORKSPACE_STOPPED
    );
    assert!(p.b.engine_address("dev").is_none());
}

#[tokio::test]
async fn b_refuses_a_cached_verdict_once_its_engine_changes_or_stops() {
    let (p, _, changed) = counted().await;
    let path = "/dev@cloud/api/v1/threads/list";
    assert_eq!(p.device_get(path, &[]).await.status(), StatusCode::OK);
    changed.store(true, Ordering::SeqCst);
    p.b.set_route_for_test("dev", p.b.engine_address("dev").unwrap());
    let refused = p.device_get(path, &[]).await;
    assert_eq!(refused.status(), StatusCode::UPGRADE_REQUIRED);
    let body: serde_json::Value = serde_json::from_slice(&body_bytes(refused).await).unwrap();
    assert_eq!(body["error"], "workspace_client_mismatch");
    assert_eq!(body["binding_changed"], true);
    assert_eq!(p.device_get(path, &[]).await.status(), StatusCode::OK);
    p.b.register_for_test(
        lucidos_gateway_base::registry::Workspace::gateway_provisioned(
            "dev".into(),
            "Dev".into(),
            51996,
        ),
    );
    p.b.stop_workspace("dev", None).await.unwrap();
    let response = p.device_get(path, &[]).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let state = &response.headers()[crate::server::WORKSPACE_STATE_HEADER];
    assert_eq!(state, crate::server::WORKSPACE_STOPPED);
    assert!(p.b.engine_address("dev").is_none(), "no lazy start");
}
