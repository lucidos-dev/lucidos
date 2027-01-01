//! `Attempt::Single`: at most one upstream request, and an outcome header
//! that never reads a possibly-sent request as `answered` or `not-sent`.
//! Every upstream here is a raw loopback listener that counts what reaches it.

use super::*;
use crate::proxy_auth_layer::{AuthLayer, AuthMutation, LayerInput, RetryHint, ScopeBinding};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SECRET: &str = "single-attempt-canary-7731";

enum Reply {
    Raw(Vec<u8>),
    /// Write these bytes, then hang up.
    Cut(Vec<u8>),
    Close,
    Hang,
}

struct Upstream {
    base: String,
    requests: Arc<AtomicUsize>,
    connections: Arc<AtomicUsize>,
}

impl Upstream {
    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

fn http(status: u16, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\n", body.len());
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(body);
    out.into_bytes()
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < head_end + length {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Some(head)
}

/// Serves every connection until the client closes it, so a reused
/// connection shows up as one connection carrying two requests.
async fn spawn_upstream(reply: impl Fn(usize, &str) -> Reply + Send + Sync + 'static) -> Upstream {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let reply = Arc::new(reply);
    let (counted, accepted) = (requests.clone(), connections.clone());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            accepted.fetch_add(1, Ordering::SeqCst);
            let (counted, reply) = (counted.clone(), reply.clone());
            tokio::spawn(async move {
                while let Some(head) = read_request(&mut socket).await {
                    let index = counted.fetch_add(1, Ordering::SeqCst);
                    match reply(index, &head) {
                        Reply::Raw(bytes) => {
                            if socket.write_all(&bytes).await.is_err() {
                                return;
                            }
                        }
                        Reply::Cut(bytes) => {
                            let _ = socket.write_all(&bytes).await;
                            return;
                        }
                        Reply::Close => return,
                        Reply::Hang => {
                            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                            return;
                        }
                    }
                }
            });
        }
    });
    Upstream {
        base,
        requests,
        connections,
    }
}

async fn bound(base: &str, layers: Vec<Arc<dyn AuthLayer>>, attempt: &Attempt) -> ScopedPipeline {
    let tmp = tempfile::tempdir().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy("postgres://nobody:nobody@127.0.0.1:1/nobody")
        .unwrap();
    let bus = crate::test_support::offline_event_bus();
    let ctx = ScopeContext {
        pool: &pool,
        workspace_path: tmp.path(),
        event_bus: &bus,
    };
    ScopedPipeline::bind(&ctx, "publish", base.to_string(), layers, false)
        .await
        .expect("a loopback upstream binds")
        .with_attempt(attempt.clone())
}

async fn post(scoped: &ScopedPipeline, path: &str, timeout: Duration) -> Response {
    let multipart = "--b\r\ncontent-disposition: form-data; name=\"f\"\r\n\r\nx\r\n--b--\r\n";
    scoped.attempt.stamp(
        dispatch_scoped(
            "publish",
            scoped,
            timeout,
            Method::POST,
            path.to_string(),
            None,
            hm(&[("content-type", "multipart/form-data; boundary=b")]),
            Bytes::from(multipart),
        )
        .await,
    )
}

async fn post_single(base: &str, layers: Vec<Arc<dyn AuthLayer>>) -> Response {
    let attempt = Attempt::single();
    let scoped = bound(base, layers, &attempt).await;
    post(&scoped, "v1/publish", Duration::from_secs(5)).await
}

fn hm(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        headers.append(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    headers
}

fn outcome(response: &Response) -> Option<&str> {
    response
        .headers()
        .get(SINGLE_ATTEMPT_HEADER)
        .and_then(|v| v.to_str().ok())
}

#[tokio::test]
async fn single_attempt_returns_every_redirect_as_it_arrived() {
    for status in [301u16, 302, 303, 307, 308] {
        let upstream = spawn_upstream(move |_, _| {
            Reply::Raw(http(status, &[("location", "/v1/elsewhere")], ""))
        })
        .await;
        let response = post_single(&upstream.base, Vec::new()).await;
        assert_eq!(upstream.requests(), 1, "{status} was followed");
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(
            response.headers().get("location").unwrap(),
            "/v1/elsewhere",
            "{status}"
        );
        assert_eq!(outcome(&response), Some("answered"), "{status}");
    }
}

#[tokio::test]
async fn single_attempt_default_mode_still_resends_a_307() {
    let upstream = spawn_upstream(|index, _| match index {
        0 => Reply::Raw(http(307, &[("location", "/v1/elsewhere")], "")),
        _ => Reply::Raw(http(200, &[], "ok")),
    })
    .await;
    let scoped = bound(&upstream.base, Vec::new(), &Attempt::Retrying).await;
    let response = post(&scoped, "v1/publish", Duration::from_secs(5)).await;
    assert_eq!(upstream.requests(), 2);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        outcome(&response),
        None,
        "the default mode carries no outcome"
    );
}

/// A lasting token cache shared across calls, like `ProxyTokenCache`.
#[derive(Default)]
struct MintingLayer {
    cached: Mutex<Option<String>>,
    minted: AtomicUsize,
}

#[async_trait::async_trait]
impl AuthLayer for MintingLayer {
    fn output_namespace(&self) -> &str {
        "minting"
    }
    fn scope_bindings(&self) -> Vec<ScopeBinding> {
        Vec::new()
    }
    fn retry_on_401(&self) -> RetryHint {
        RetryHint::InvalidateAndRetry
    }
    async fn invalidate_cache(&self) {
        *self.cached.lock().unwrap() = None;
    }
    async fn apply(&self, _input: &LayerInput<'_>) -> Result<AuthMutation, (StatusCode, String)> {
        let mut cached = self.cached.lock().unwrap();
        let cache_was_hit = cached.is_some();
        let token = cached
            .get_or_insert_with(|| {
                format!("token-{}", self.minted.fetch_add(1, Ordering::SeqCst) + 1)
            })
            .clone();
        Ok(AuthMutation {
            add_headers: vec![(
                HeaderName::from_static("authorization"),
                format!("Bearer {token}"),
            )],
            cache_was_hit,
            ..Default::default()
        })
    }
}

async fn rejected_token_is_dropped_without_a_replay(warm: bool) {
    let upstream = spawn_upstream(|_, head| match head.contains("bearer token-1") {
        true => Reply::Raw(http(401, &[], "rejected")),
        false => Reply::Raw(http(200, &[], "ok")),
    })
    .await;
    let layer = Arc::new(MintingLayer::default());
    if warm {
        *layer.cached.lock().unwrap() = Some("token-1".into());
        layer.minted.store(1, Ordering::SeqCst);
    }
    let first = post_single(&upstream.base, vec![layer.clone()]).await;
    assert_eq!(first.status(), StatusCode::UNAUTHORIZED, "warm = {warm}");
    assert_eq!(outcome(&first), Some("answered"));
    assert_eq!(
        upstream.requests(),
        1,
        "the 401 was replayed (warm = {warm})"
    );

    let second = post_single(&upstream.base, vec![layer.clone()]).await;
    assert_eq!(
        second.status(),
        StatusCode::OK,
        "the rejected token was reused (warm = {warm})"
    );
    assert_eq!(upstream.requests(), 2);
}

#[tokio::test]
async fn single_attempt_drops_a_rejected_token_from_a_warm_cache() {
    rejected_token_is_dropped_without_a_replay(true).await;
}

#[tokio::test]
async fn single_attempt_drops_a_token_minted_during_the_call() {
    rejected_token_is_dropped_without_a_replay(false).await;
}

#[tokio::test]
async fn single_attempt_drops_a_rejected_token_when_the_401_body_fails() {
    let upstream = spawn_upstream(|_, head| match head.contains("bearer token-1") {
        true => {
            Reply::Cut(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 100\r\n\r\nshort".to_vec())
        }
        false => Reply::Raw(http(200, &[], "ok")),
    })
    .await;
    let layer = Arc::new(MintingLayer::default());
    let first = post_single(&upstream.base, vec![layer.clone()]).await;
    assert_eq!(outcome(&first), Some("unknown"));
    assert_eq!(upstream.requests(), 1, "the 401 was replayed");

    let second = post_single(&upstream.base, vec![layer.clone()]).await;
    assert_eq!(
        second.status(),
        StatusCode::OK,
        "the rejected token was reused"
    );
    assert_eq!(upstream.requests(), 2);
}

#[tokio::test]
async fn single_attempt_reads_a_dropped_connection_as_unknown() {
    let upstream = spawn_upstream(|_, _| Reply::Close).await;
    let response = post_single(&upstream.base, Vec::new()).await;
    assert_eq!(upstream.requests(), 1);
    assert_eq!(outcome(&response), Some("unknown"));
}

#[tokio::test]
async fn single_attempt_reads_a_timeout_as_unknown() {
    let upstream = spawn_upstream(|_, _| Reply::Hang).await;
    let attempt = Attempt::single();
    let scoped = bound(&upstream.base, Vec::new(), &attempt).await;
    let response = post(&scoped, "v1/publish", Duration::from_millis(300)).await;
    assert_eq!(upstream.requests(), 1);
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(outcome(&response), Some("unknown"));
}

#[tokio::test]
async fn single_attempt_reads_a_truncated_reply_as_unknown() {
    let upstream = spawn_upstream(|_, _| {
        let mut bytes = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n".to_vec();
        bytes.extend_from_slice(b"only ten b");
        Reply::Cut(bytes)
    })
    .await;
    let response = post_single(&upstream.base, Vec::new()).await;
    assert_eq!(upstream.requests(), 1);
    assert_eq!(outcome(&response), Some("unknown"));
}

#[tokio::test]
async fn single_attempt_reads_an_over_cap_reply_as_unknown() {
    let declared = (MAX_PROXY_RESPONSE_BYTES + 1).to_string();
    let upstream = spawn_upstream(move |_, _| {
        Reply::Cut(format!("HTTP/1.1 200 OK\r\ncontent-length: {declared}\r\n\r\n").into_bytes())
    })
    .await;
    let response = post_single(&upstream.base, Vec::new()).await;
    assert_eq!(upstream.requests(), 1);
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(outcome(&response), Some("unknown"));
}

struct SecretLayer;

#[async_trait::async_trait]
impl AuthLayer for SecretLayer {
    fn output_namespace(&self) -> &str {
        "secret"
    }
    fn scope_bindings(&self) -> Vec<ScopeBinding> {
        Vec::new()
    }
    async fn apply(&self, _input: &LayerInput<'_>) -> Result<AuthMutation, (StatusCode, String)> {
        Ok(AuthMutation {
            add_headers: vec![(
                HeaderName::from_static("authorization"),
                format!("Bearer {SECRET}"),
            )],
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn single_attempt_reads_an_encoded_reply_redaction_refuses_as_unknown() {
    let upstream =
        spawn_upstream(|_, _| Reply::Raw(http(200, &[("content-encoding", "gzip")], "zzz"))).await;
    let response = post_single(&upstream.base, vec![Arc::new(SecretLayer)]).await;
    assert_eq!(upstream.requests(), 1);
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(outcome(&response), Some("unknown"));
}

#[tokio::test]
async fn single_attempt_redacts_a_returned_location() {
    let location: &'static str = Box::leak(format!("/v1/next?token={SECRET}").into_boxed_str());
    let upstream =
        spawn_upstream(move |_, _| Reply::Raw(http(307, &[("location", location)], ""))).await;
    let response = post_single(&upstream.base, vec![Arc::new(SecretLayer)]).await;
    assert_eq!(upstream.requests(), 1);
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    let returned = response
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(!returned.contains(SECRET), "{returned}");
    assert_eq!(outcome(&response), Some("answered"));
}

#[tokio::test]
async fn single_attempt_reads_a_failed_speech_decode_as_unknown() {
    let upstream = spawn_upstream(|_, _| {
        Reply::Raw(http(
            200,
            &[("content-type", "text/event-stream")],
            "data: {not json}\n\n",
        ))
    })
    .await;
    let (_, plan) = crate::api::proxy_speech::ask_for_usage(
        "https://api.openai.com",
        "/v1/audio/speech",
        Bytes::from(r#"{"model":"gpt-4o-mini-tts","input":"hi"}"#),
    )
    .unwrap();
    let attempt = Attempt::single();
    let scoped = bound(&upstream.base, Vec::new(), &attempt).await;
    let forwarded = dispatch_scoped(
        "publish",
        &scoped,
        Duration::from_secs(5),
        Method::POST,
        "v1/audio/speech".into(),
        None,
        HeaderMap::new(),
        Bytes::new(),
    )
    .await
    .expect("the upstream answered");
    let response = attempt.stamp(crate::api::proxy_speech::finish(plan, forwarded).await);
    assert_eq!(upstream.requests(), 1);
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(outcome(&response), Some("unknown"));
}

#[tokio::test]
async fn single_attempt_reads_a_refused_connection_as_not_sent() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let response = post_single(&base, Vec::new()).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(outcome(&response), Some("not-sent"));
}

#[tokio::test]
async fn single_attempt_reads_a_refusal_before_the_send_as_not_sent() {
    let upstream = spawn_upstream(|_, _| Reply::Raw(http(200, &[], "ok"))).await;
    let attempt = Attempt::single();
    let scoped = bound(&format!("{}/v1", upstream.base), Vec::new(), &attempt).await;
    let response = post(&scoped, "../admin", Duration::from_secs(5)).await;
    assert_eq!(upstream.requests(), 0);
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(outcome(&response), Some("not-sent"));
}

#[tokio::test]
async fn single_attempt_opens_a_fresh_connection_per_call() {
    let upstream =
        spawn_upstream(|_, _| Reply::Raw(http(200, &[("connection", "keep-alive")], "ok"))).await;
    for _ in 0..2 {
        let response = post_single(&upstream.base, Vec::new()).await;
        assert_eq!(outcome(&response), Some("answered"));
    }
    assert_eq!(upstream.requests(), 2);
    assert_eq!(
        upstream.connections.load(Ordering::SeqCst),
        2,
        "a single-attempt call reused a pooled connection"
    );
}

#[tokio::test]
async fn single_attempt_outcome_cannot_be_forged_by_the_upstream() {
    let upstream =
        spawn_upstream(|_, _| Reply::Raw(http(200, &[(SINGLE_ATTEMPT_HEADER, "not-sent")], "ok")))
            .await;
    let response = post_single(&upstream.base, Vec::new()).await;
    let values: Vec<_> = response
        .headers()
        .get_all(SINGLE_ATTEMPT_HEADER)
        .iter()
        .collect();
    assert_eq!(values, vec!["answered"]);
}
