use super::super::LucidosEngine;
use super::bulk_limits::{bulk_threshold_error, BulkContext, MAX_BULK_BYTES};
use super::REPLACED_NOTE;
use crate::core::oauth::{self, AccountLookupError, UrlAccount};
use crate::core::WriteAnnouncement;
use crate::core::{auth_header_value, credential_for_url, OAuthStore};
use crate::engine::http_model_usage::{
    model_host_provider, ModelRequest, RequestEvidence, Upstream,
};
use crate::engine::thread_events::http_tool_failure;
use crate::engine::{AuxCapture, ContextPurpose};
use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use sqlx::PgPool;
use std::time::Duration;

/// Per-request timeout for the `http_request` LLM tool. A server that accepts
/// the connection and never responds would otherwise pin the agent loop until
/// the surrounding turn is canceled; 15s matches `tools/web.rs`. The retry
/// loop multiplies this against `MAX_RETRIES` for the upper bound.
const HTTP_TOOL_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RETRIES: u32 = 3;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug)]
pub(crate) struct HttpDelivery {
    pub text: String,
    pub recovery: Option<String>,
}

#[derive(Debug)]
pub(super) struct HttpStatusFailure {
    pub status: u16,
    pub text: String,
}

impl std::fmt::Display for HttpStatusFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for HttpStatusFailure {}

fn bearer_header(token: &str) -> Result<HeaderValue, &'static str> {
    let mut header = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "OAuth token is not a valid header value. Reconnect the account.")?;
    header.set_sensitive(true);
    Ok(header)
}

/// The body a request tool sends: text as written, any other value as its JSON
/// text, and null or absent as no body.
pub(super) fn request_body(args: &serde_json::Value) -> Option<Bytes> {
    match args.get("body") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(text)) => Some(Bytes::copy_from_slice(text.as_bytes())),
        Some(value) => Some(value.to_string().into()),
    }
}

/// The headers a request tool sends. One it cannot send refuses the request.
pub(super) fn request_headers(args: &serde_json::Value) -> Result<HeaderMap, String> {
    let given = match args.get("headers") {
        None | Some(serde_json::Value::Null) => return Ok(HeaderMap::new()),
        Some(serde_json::Value::Object(given)) => given,
        Some(_) => {
            return Err("headers must be an object. The request was not sent.".to_string());
        }
    };
    let mut headers = HeaderMap::new();
    for (key, value) in given {
        let name = HeaderName::from_bytes(key.as_bytes())
            .map_err(|_| format!("Invalid header name '{key}'. The request was not sent."))?;
        let text = value.as_str().ok_or_else(|| {
            format!("The value of header '{key}' must be text. The request was not sent.")
        })?;
        let value = HeaderValue::from_str(text)
            .map_err(|_| format!("Invalid value for header '{key}'. The request was not sent."))?;
        headers.insert(name, value);
    }
    Ok(headers)
}

/// What one `http_request` attempt came back with, as far as retrying goes.
#[derive(Clone, Copy, Debug)]
enum AttemptOutcome {
    Status(u16),
    /// The request errored before a response arrived. `never_connected` means
    /// it never left this machine, so the server cannot have acted on it.
    SendFailed {
        never_connected: bool,
    },
}

fn retry_allowed(method: &str, outcome: AttemptOutcome) -> bool {
    let idempotent = matches!(method, "GET" | "PUT" | "DELETE");
    match outcome {
        AttemptOutcome::Status(401 | 429) => true,
        AttemptOutcome::Status(status) => status >= 500 && idempotent,
        AttemptOutcome::SendFailed { never_connected } => idempotent || never_connected,
    }
}

/// Build the reqwest client used by `execute_http_tool`. Extracted so the
/// timeout is set in one place and tests can verify the timeout fires against
/// a hung server without depending on the full tool surface.
pub(crate) fn build_http_tool_client(timeout: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

pub(super) fn render_http_body(bytes: &[u8]) -> String {
    let body = String::from_utf8_lossy(bytes);
    if body.len() > 50_000 {
        format!(
            "{}...\n[truncated, {} total bytes]",
            &body[..body.floor_char_boundary(45_000)],
            body.len()
        )
    } else {
        body.into_owned()
    }
}

pub(crate) async fn read_response_body(response: reqwest::Response) -> reqwest::Result<Bytes> {
    response.bytes().await
}

async fn read_metered_body(
    response: reqwest::Response,
    model_request: Option<ModelRequest<'_>>,
    capture: &AuxCapture,
) -> reqwest::Result<Bytes> {
    let Some(model_request) = model_request else {
        return read_response_body(response).await;
    };
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = read_response_body(response).await?;
    if let Some(call) = model_request.observe(status, &headers, &bytes) {
        call.record(capture).await;
    }
    Ok(bytes)
}

/// The OAuth access token `http_request` sends to `provider`, refreshed first.
///
/// INVARIANT: Only an unconnected account allows sending without its token.
/// A failed lookup or refresh stops the request before it goes out.
async fn oauth_token_for_request(pool: &PgPool, provider: &str) -> Result<Option<String>, String> {
    match oauth::get_account_with_fresh_token(pool, provider).await {
        Ok(account) => Ok(Some(account.access_token)),
        Err(AccountLookupError::NotConnected) => {
            log_legacy!(
                "[OAuth] No {} account found, skipping token injection",
                provider
            );
            Ok(None)
        }
        Err(AccountLookupError::DbError(e)) => {
            log_legacy!("[OAuth] Failed to look up {} account: {}", provider, e);
            Err("Could not look up the OAuth account. The request was not sent.".into())
        }
        Err(AccountLookupError::RefreshFailed(msg)) => Err(msg),
    }
}

async fn refresh_http_oauth(
    pool: &PgPool,
    provider: &str,
) -> Result<Option<(HeaderValue, String)>, BoxError> {
    let Some(mut account) = OAuthStore::get_by_provider(pool, provider).await? else {
        return Ok(None);
    };
    oauth::force_refresh_oauth(pool, &mut account).await?;
    let header = bearer_header(&account.access_token)?;
    Ok(Some((header, account.access_token)))
}

#[easy_ext::ext(ToolsHttpExt)]
pub(crate) impl LucidosEngine {
    async fn execute_http_tool(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> Result<HttpDelivery, BoxError> {
        let client = build_http_tool_client(HTTP_TOOL_REQUEST_TIMEOUT)?;
        self.execute_http_tool_with_client(args, thread_id, client)
            .await
    }

    async fn execute_http_tool_with_client(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
        client: reqwest::Client,
    ) -> Result<HttpDelivery, BoxError> {
        let method = args["method"].as_str().unwrap_or("GET");
        let url = args["url"]
            .as_str()
            .filter(|url| !url.is_empty())
            .ok_or("URL is required")?;
        let mut request = match method {
            "GET" => client.get(url),
            "POST" => client.post(url),
            "PUT" => client.put(url),
            "DELETE" => client.delete(url),
            _ => return Err(format!("Unsupported method: {method}").into()),
        };
        if let Some(body) = request_body(args) {
            request = request.body(body);
        }

        let mut headers = request_headers(args)?;

        // INVARIANT: Stored credentials replace supplied auth. A failed lookup is not a miss.
        let resolved = credential_for_url(&self.pool, url, args["oauth_provider"].as_str())
            .await
            .map_err(|e| {
                log_legacy!(@http_request, "Cannot look up stored credentials: {e}");
                "Could not look up stored credentials. The request was not sent."
            })?;
        let oauth_provider = match resolved.oauth {
            UrlAccount::Uncovered => None,
            UrlAccount::Account(provider) => Some(provider),
            UrlAccount::Refused(refusal) => {
                return Err(format!("{refusal}. The request was not sent.").into())
            }
        };
        // INVARIANT: Pin the credentials used by this operation, including any
        // retry replacing a bearer. Rotation cannot unmask a later response.
        let mut request_secrets = Vec::new();
        if let Some(cred) = resolved.stored {
            let secret = cred
                .secret(&self.pool)
                .await
                .map_err(|reason| format!("{reason}. The request was not sent."))?;
            let name = HeaderName::from_bytes(cred.auth_header.as_bytes()).map_err(|_| {
                "Stored credential has an invalid header name. The request was not sent."
            })?;
            request_secrets.extend(crate::core::echo_forms(&secret));
            let header = auth_header_value(cred.auth_type, secret);
            let mut value = HeaderValue::from_str(&header).map_err(|_| {
                "Stored credential has an invalid header value. The request was not sent."
            })?;
            value.set_sensitive(true);
            headers.insert(name, value);
            request_secrets.extend(crate::core::header_echo_forms(&header));
        }
        if let Some(provider) = oauth_provider.as_deref() {
            if let Some(token) = oauth_token_for_request(&self.pool, provider).await? {
                headers.insert(AUTHORIZATION, bearer_header(&token)?);
                request_secrets.push(token);
            }
        }

        let output_path = args["output_path"].as_str();
        let temp_path = args["temp_path"].as_str();
        if temp_path.is_some_and(crate::core::is_path_traversal) {
            return Err("temp_path must be relative with no '..' components".into());
        }
        if let Some(path) = temp_path.filter(|p| p.is_empty() || p.ends_with('/')) {
            return Err(
                format!("temp_path must name a file, not a directory, got: '{path}'").into(),
            );
        }
        // The exact string `read_file` resolves, so the path the result names
        // back to the LLM is one it can act on.
        let temp_data_path = temp_path.map(|path| format!("{}/{}", crate::core::TMP_DIR, path));
        if let Some(data_path) = &temp_data_path {
            self.resolve_data_path(data_path)?;
        }
        // `(data_path, artifact_path)`: the normalized data-relative path, and
        // the same path relative to `artifacts/`, which the store writes under.
        let resolved_output = if let Some(raw_path) = output_path {
            let (data_path, _) = self.resolve_data_path(raw_path)?;
            let artifact_path = data_path
                .strip_prefix("artifacts/")
                .ok_or_else(|| format!("output_path must be under artifacts/, got: {data_path}"))?
                .to_owned();
            Some((data_path, artifact_path))
        } else {
            None
        };

        let request = request.build().map_err(reqwest::Error::without_url)?;
        let upstream = model_host_provider(request.url()).map(Upstream::Direct);
        let request_body = request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .unwrap_or_default();
        let capture = AuxCapture::new(&self.event_bus, thread_id, ContextPurpose::Proxy)
            .for_trigger_fire(crate::scheduler::user_tasks::current_trigger_id());
        let mut attempts = 0;
        let mut failures = Vec::new();
        let (response, model_request) = loop {
            let mut next = request
                .try_clone()
                .ok_or("HTTP request cannot be retried")?;
            *next.headers_mut() = headers.clone();
            let wire_method = next.method().clone();
            let evidence = upstream.map(|_| RequestEvidence::on_wire(&next));
            let (outcome, reason, error_response, model_request) = match client.execute(next).await
            {
                Ok(response) => {
                    let model_request = upstream.zip(evidence).and_then(|(upstream, evidence)| {
                        evidence
                            .after_response(&wire_method, response.url())
                            .for_upstream(upstream, request.url().path(), request_body)
                    });
                    if response.status().is_success() {
                        break (response, model_request);
                    }
                    let status = response.status().as_u16();
                    (
                        AttemptOutcome::Status(status),
                        http_tool_failure(status),
                        Some((status, response)),
                        model_request,
                    )
                }
                Err(e) => (
                    AttemptOutcome::SendFailed {
                        never_connected: e.is_connect(),
                    },
                    if e.is_timeout() {
                        "Request timed out"
                    } else {
                        "Connection failed"
                    }
                    .to_owned(),
                    None,
                    None,
                ),
            };
            attempts += 1;
            if attempts > MAX_RETRIES || !retry_allowed(method, outcome) {
                if let Some((status, response)) = error_response {
                    let snippet = match read_metered_body(response, model_request, &capture).await {
                        Ok(bytes) => crate::core::redact_subprocess_output(
                            &String::from_utf8_lossy(&bytes),
                            &request_secrets,
                        )
                        .chars()
                        .take(500)
                        .collect::<String>(),
                        Err(_) => String::new(),
                    };
                    let text = if snippet.is_empty() {
                        format!("{reason}; request failed after {attempts} attempt(s)")
                    } else {
                        format!("HTTP Error {status}: {snippet}")
                    };
                    return Err(HttpStatusFailure { status, text }.into());
                }
                return Err(format!("{reason}; request failed after {attempts} attempt(s)").into());
            }
            if !failures.contains(&reason) {
                failures.push(reason);
            }
            if let (AttemptOutcome::Status(401), Some(provider)) =
                (outcome, oauth_provider.as_deref())
            {
                match refresh_http_oauth(&self.pool, provider).await {
                    Ok(Some((header, token))) => {
                        headers.insert(AUTHORIZATION, header);
                        request_secrets.push(token);
                    }
                    Ok(None) => {}
                    Err(e) => log_legacy!(@http_request, "OAuth refresh for retry failed: {e}"),
                }
            }
            tokio::time::sleep(Duration::from_secs(1u64 << (attempts - 1))).await;
        };

        if let (Some((data_path, _)), Some(len)) = (&resolved_output, response.content_length()) {
            if len > MAX_BULK_BYTES {
                return Err(bulk_threshold_error(
                    BulkContext::HttpResponse { dest: data_path },
                    None,
                    len,
                )
                .into());
            }
        }
        let body_bytes = read_metered_body(response, model_request, &capture)
            .await
            .map_err(|e| format!("Request failed reading response body: {}", e.without_url()))?;

        let masked = crate::core::redact_secret_bytes(&body_bytes, &request_secrets);
        if masked.is_some() && (temp_data_path.is_some() || resolved_output.is_some()) {
            return Err(
                "The HTTP response contained a credential used by the request. No file was saved."
                    .into(),
            );
        }

        if let Some(data_path) = &temp_data_path {
            // INVARIANT: Check the path again in case a link appeared during the request.
            let (_, full_path) = self.resolve_data_path(data_path)?;
            crate::core::data_access::check_data_write(self.workspace_path(), &full_path)?;
            full_path
                .write(&body_bytes)
                .map_err(|e| format!("Failed to write {data_path}: {e}"))?;
        }

        let mut replaced = false;
        let mut not_kept = crate::core::keep_before_change::NotKept::default();
        // Handle output_path - save to artifacts/ (git-tracked). Pre-checked
        // Content-Length above; this re-checks actual body size as a safety net
        // for servers that lie or omit the header.
        if let Some((data_path, artifact_path)) = &resolved_output {
            let downloaded = body_bytes.len() as u64;
            if downloaded > MAX_BULK_BYTES {
                return Err(bulk_threshold_error(
                    BulkContext::HttpResponse { dest: data_path },
                    None,
                    downloaded,
                )
                .into());
            }
            let held = self.lock_workspace_repo().await;
            replaced = self.artifact_manager.artifact_exists(artifact_path);
            let saved = self
                .artifact_manager
                .write_and_commit(
                    &held,
                    &self.event_bus,
                    artifact_path,
                    &body_bytes,
                    &format!("HTTP response: {}", artifact_path),
                    WriteAnnouncement::Entity {
                        writer: crate::core::artifact_writer::ArtifactWriterOrigin::Thread(
                            thread_id,
                        ),
                        source: Some("http_request".to_string()),
                        writer_thread_id: Some(thread_id),
                    },
                )
                .await?;
            not_kept = saved.not_kept;
            self.user_profile
                .artifact_written(artifact_path, &body_bytes)
                .await;
        }

        let saved = temp_data_path.or_else(|| resolved_output.map(|(path, _)| path));
        let text = if let Some(path) = saved {
            let note = if replaced {
                format!(". {REPLACED_NOTE}")
            } else {
                String::new()
            };
            not_kept.note_after(format!("[SAVED] {path} ({} bytes){note}", body_bytes.len()))
        } else {
            render_http_body(masked.as_deref().unwrap_or(&body_bytes))
        };
        let recovery = (attempts > 0).then(|| {
            format!(
                "Recovered on attempt {}: {}",
                attempts + 1,
                failures.join("; ")
            )
        });
        Ok(HttpDelivery { text, recovery })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A POST re-sent after the server may have acted on it can send an email,
    /// place an order or charge a card twice. Only a request the server never
    /// saw, or refused outright, may go again.
    #[test]
    fn a_post_is_never_resent_after_the_server_may_have_acted_on_it() {
        for outcome in [
            AttemptOutcome::Status(500),
            AttemptOutcome::Status(502),
            AttemptOutcome::Status(503),
            AttemptOutcome::SendFailed {
                never_connected: false,
            },
        ] {
            assert!(!retry_allowed("POST", outcome), "{outcome:?}");
        }
    }

    #[test]
    fn a_post_the_server_refused_or_never_saw_may_retry() {
        for outcome in [
            AttemptOutcome::Status(401),
            AttemptOutcome::Status(429),
            AttemptOutcome::SendFailed {
                never_connected: true,
            },
        ] {
            assert!(retry_allowed("POST", outcome), "{outcome:?}");
        }
    }

    #[test]
    fn idempotent_methods_keep_every_retry() {
        for method in ["GET", "PUT", "DELETE"] {
            for outcome in [
                AttemptOutcome::Status(401),
                AttemptOutcome::Status(429),
                AttemptOutcome::Status(500),
                AttemptOutcome::Status(503),
                AttemptOutcome::SendFailed {
                    never_connected: false,
                },
                AttemptOutcome::SendFailed {
                    never_connected: true,
                },
            ] {
                assert!(retry_allowed(method, outcome), "{method} {outcome:?}");
            }
        }
    }

    #[test]
    fn a_final_answer_is_never_retried() {
        for method in ["GET", "POST"] {
            for status in [200, 201, 204, 302, 400, 403, 404, 422] {
                assert!(
                    !retry_allowed(method, AttemptOutcome::Status(status)),
                    "{method} {status}"
                );
            }
        }
    }

    /// Regression guard for `harden-engine-tools-http-no-timeout`. Before the
    /// fix, `execute_http_tool` built its reqwest client with
    /// `Client::new()` (no timeout); a peer that accepted the TCP connection
    /// and never wrote a response would pin the agent loop until the turn
    /// was canceled.
    ///
    /// We exercise `build_http_tool_client` directly with a short timeout
    /// against a `TcpListener` that accepts the connection and never writes
    /// — the production code path uses the same builder, just with the
    /// 15s `HTTP_TOOL_REQUEST_TIMEOUT`. The assertion: the request errors
    /// out within twice the configured timeout and the error reports a
    /// timeout. The test itself must finish well under a second so it can
    /// run inline with the rest of the unit suite.
    #[tokio::test]
    async fn build_http_tool_client_times_out_against_hung_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept connections but never write a response — the client must
        // bail itself. We hold each accepted stream in a sleeping task so the
        // OS doesn't see a graceful close (which would surface as `Connection
        // reset` / `IncompleteMessage` instead of a timeout).
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let timeout = Duration::from_millis(200);
        let client = build_http_tool_client(timeout).expect("client builds");
        let start = std::time::Instant::now();
        let result = client.get(format!("http://{}/", addr)).send().await;
        let elapsed = start.elapsed();

        let err = result.expect_err("hung server must surface as Err");
        assert!(err.is_timeout(), "expected timeout error, got: {:?}", err);
        assert!(
            elapsed < Duration::from_secs(1),
            "timeout fired but took {:?} — should be near {:?}",
            elapsed,
            timeout
        );
    }

    /// A client built without a timeout would have no `Instant::now()` upper
    /// bound and `.timeout()` defaults to none. We assert the builder we ship
    /// returns Ok so the production path can rely on it.
    #[test]
    fn build_http_tool_client_returns_ok_for_real_timeout() {
        assert!(build_http_tool_client(HTTP_TOOL_REQUEST_TIMEOUT).is_ok());
    }

    /// `http_request` injects stored credentials before sending. Reqwest's
    /// default redirect policy only strips sensitive headers on host/port
    /// changes, so a same-host HTTPS→HTTP downgrade would replay Authorization
    /// over plaintext. The tool client must never auto-follow after injection;
    /// callers get the 30x response and can make an explicit second request.
    #[tokio::test]
    async fn build_http_tool_client_does_not_follow_redirects_with_authorization() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let seen_target_auth = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen_target_auth_task = seen_target_auth.clone();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = target.accept().await {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.to_ascii_lowercase().contains("authorization:") {
                    seen_target_auth_task.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await;
            }
        });

        let redirector = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirector_addr = redirector.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = redirector.accept().await {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{}/leak\r\nContent-Length: 0\r\n\r\n",
                    target_addr
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let client = build_http_tool_client(Duration::from_secs(1)).expect("client builds");
        let response = client
            .get(format!("http://{redirector_addr}/start"))
            .header(reqwest::header::AUTHORIZATION, "Bearer injected-secret")
            .send()
            .await
            .expect("redirect response should be returned");

        assert_eq!(response.status(), reqwest::StatusCode::FOUND);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !seen_target_auth.load(std::sync::atomic::Ordering::SeqCst),
            "client followed redirect and replayed Authorization"
        );
    }

    /// A WebP header followed by every byte value, i.e. a body that is not
    /// valid UTF-8 in the same way a real image isn't.
    fn binary_payload() -> Vec<u8> {
        let mut body = b"RIFF\x90\x5d\x03\x00WEBPVP8 ".to_vec();
        body.extend((0u16..=255).map(|b| b as u8));
        body
    }

    /// Serve `body` once over a loopback listener and return its address.
    async fn serve_once(body: Vec<u8>) -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/webp\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            }
        });
        addr
    }

    /// Regression guard: `http_request` persists the response body verbatim,
    /// so the body read must preserve every byte. Reading it as text instead
    /// replaced each non-UTF-8 byte with U+FFFD and wrote that to
    /// `artifacts/`, which is how a downloaded WebP reached the provider as an
    /// undecodable file (`400 Could not process image`).
    #[tokio::test]
    async fn read_response_body_preserves_non_utf8_bytes() {
        let body = binary_payload();
        let addr = serve_once(body.clone()).await;

        let client = build_http_tool_client(Duration::from_secs(5)).expect("client builds");
        let response = client
            .get(format!("http://{addr}/image.webp"))
            .send()
            .await
            .expect("response");
        let read = read_response_body(response).await.expect("body reads");

        assert_eq!(read, body, "body must round-trip byte for byte");
    }

    /// The trap the guard above exists for, pinned so the two stay comparable:
    /// the lossy decode both mangles the bytes AND inflates the length, which
    /// is why the corruption showed up as a file larger than the original.
    #[tokio::test]
    async fn reading_the_same_body_as_text_would_corrupt_and_inflate_it() {
        let body = binary_payload();
        let addr = serve_once(body.clone()).await;

        let client = build_http_tool_client(Duration::from_secs(5)).expect("client builds");
        let text = client
            .get(format!("http://{addr}/image.webp"))
            .send()
            .await
            .expect("response")
            .text()
            .await
            .expect("body reads");

        assert_ne!(text.as_bytes(), body.as_slice());
        assert!(
            text.len() > body.len(),
            "lossy decode should inflate {} bytes, got {}",
            body.len(),
            text.len()
        );
        assert!(text.contains('\u{FFFD}'));
    }

    /// An expired token with no refresh token cannot be renewed. The tool
    /// refuses, names the account and the fix, and sends nothing.
    #[tokio::test]
    async fn a_token_that_cannot_be_refreshed_refuses_the_request() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        crate::test_support::seed_oauth_account(
            &pool,
            "spotify",
            Some("user@example.com"),
            None,
            "stale-token",
            None,
            Some(chrono::Utc::now() - chrono::Duration::seconds(120)),
            "user-read-playback-state",
        )
        .await
        .unwrap();

        let refusal = oauth_token_for_request(&pool, "spotify")
            .await
            .expect_err("a token known to be dead is never sent");
        assert!(
            refusal.contains("spotify")
                && refusal.contains("user@example.com")
                && refusal.contains("reconnect"),
            "the refusal has to name the provider, the account and the fix: {refusal}"
        );
        assert!(
            !refusal.contains("stale-token"),
            "a refusal never carries token material: {refusal}"
        );

        crate::test_support::teardown_test_db(&db_name).await;
    }

    /// A provider with no connected account is not a refusal. The request goes
    /// out on whatever auth it already carries.
    #[tokio::test]
    async fn an_unconnected_provider_sends_without_a_token() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        assert_eq!(oauth_token_for_request(&pool, "spotify").await, Ok(None));
        crate::test_support::teardown_test_db(&db_name).await;
    }

    async fn serve_raw(
        answers: Vec<&'static [u8]>,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hit_task = hit.clone();
        tokio::spawn(async move {
            for answer in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                hit_task.store(true, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(answer).await;
            }
        });
        (addr, hit)
    }

    #[tokio::test]
    async fn http_model_usage_is_persisted_before_delivery() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };
        use serde_json::{json, Value};

        if !in_engine_child(
            "engine::tools::http::tests::http_model_usage_is_persisted_before_delivery",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let known = "data: {\"model\":\"served-model\",\"usage\":{\"prompt_tokens\":9}}\n\n";
        for (status, path, request_body, reply_body, save, expected) in [
            (
                reqwest::StatusCode::OK,
                "/v1/responses",
                json!({"model":"test-model"}),
                known.as_bytes(),
                true,
                Some(("test-model", Some(9))),
            ),
            (
                reqwest::StatusCode::OK,
                "/v1/responses",
                json!({"model":"test-model"}),
                b"finished",
                false,
                Some(("test-model", None)),
            ),
            (
                reqwest::StatusCode::FORBIDDEN,
                "/v1/responses",
                json!({"model":"test-model"}),
                known.as_bytes(),
                false,
                Some(("test-model", Some(9))),
            ),
            (
                reqwest::StatusCode::FORBIDDEN,
                "/v1/responses",
                json!({"model":"test-model"}),
                b"refused",
                false,
                None,
            ),
            (
                reqwest::StatusCode::OK,
                "/v1/threads/example/messages",
                json!({"model":"test-model"}),
                b"created",
                false,
                None,
            ),
            (
                reqwest::StatusCode::OK,
                "/v1/audio/speech",
                json!({"model":"tts-1-hd", "input":"Héllo"}),
                b"\xff\xf3audio",
                true,
                Some(("tts-1-hd", Some(5))),
            ),
        ] {
            let thread = uuid::Uuid::new_v4();
            let request_body = request_body.to_string();
            let expected_request = request_body.clone();
            let app = axum::Router::new().fallback(axum::routing::any(
                move |req: axum::extract::Request| {
                    let expected_request = expected_request.clone();
                    async move {
                        assert_eq!(req.uri().path(), path);
                        assert_eq!(
                            axum::body::to_bytes(req.into_body(), 1024).await.unwrap(),
                            expected_request.as_bytes()
                        );
                        (
                            status,
                            [("content-type", "application/octet-stream")],
                            reply_body,
                        )
                    }
                },
            ));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let host = "api.openai.com";
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .no_proxy()
                .resolve(host, addr)
                .build()
                .unwrap();
            let args = json!({
                "method": "POST",
                "url": format!("http://{host}:{}{path}", addr.port()),
                "body": request_body,
                "temp_path": save.then_some("metered-reply.bin"),
            });
            let result = engine
                .execute_http_tool_with_client(&args, thread, client)
                .await;
            let rows: Vec<Value> = sqlx::query_scalar("SELECT payload FROM events WHERE event_type = 'ContextCaptured' AND thread_id = $1")
                .bind(thread).fetch_all(&pool).await.unwrap();
            assert_eq!(rows.len(), usize::from(expected.is_some()));
            if let Some((model, input)) = expected {
                assert_eq!(rows[0]["provider"], "openai");
                assert_eq!(rows[0]["model"], model);
                assert_eq!(rows[0]["usage"]["input_tokens"].as_u64(), input);
                assert_eq!(
                    rows[0]["cost_unknown"].as_bool().unwrap_or(false),
                    input.is_none()
                );
            }
            if save {
                assert!(result.unwrap().text.starts_with("[SAVED]"));
                let path = format!("{}/metered-reply.bin", crate::core::TMP_DIR);
                let (_, full_path) = engine.resolve_data_path(&path).unwrap();
                assert_eq!(full_path.read().unwrap(), reply_body);
            } else if status.is_success() {
                assert_eq!(result.unwrap().text.as_bytes(), reply_body);
            } else {
                let failure = result.unwrap_err();
                assert_eq!(
                    failure.downcast_ref::<HttpStatusFailure>().unwrap().status,
                    status.as_u16()
                );
                assert!(failure
                    .to_string()
                    .contains(std::str::from_utf8(reply_body).unwrap().trim_end()));
            }
            server.abort();
        }
        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_http_request_sends_its_whole_body_and_refuses_a_bad_header() {
        use super::super::proxy_port_fixture::{refused_headers, sent_bodies};
        use crate::test_support::{boot_mock_engine, setup_test_db, teardown_test_db};
        use std::sync::{Arc, Mutex};

        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let received = Arc::new(Mutex::new(Vec::<Bytes>::new()));
        let app = axum::Router::new().fallback({
            let received = received.clone();
            move |body: Bytes| async move {
                received.lock().unwrap().push(body);
                "ok"
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        for (mut args, body) in sent_bodies() {
            args["method"] = "POST".into();
            args["url"] = url.clone().into();
            let result = engine
                .execute_http_tool_with_client(&args, uuid::Uuid::new_v4(), client.clone())
                .await;
            assert_eq!(result.unwrap().text, "ok", "{args}");
            let sent = received.lock().unwrap().pop().expect("one request");
            assert_eq!(sent, body.as_bytes(), "{args}");
        }

        for (headers, named) in refused_headers() {
            let args = serde_json::json!({"url": url, "headers": headers});
            let result = engine
                .execute_http_tool_with_client(&args, uuid::Uuid::new_v4(), client.clone())
                .await;
            let refusal = result.expect_err(named).to_string();
            assert!(refusal.contains(named), "{args}: {refusal}");
            assert!(received.lock().unwrap().is_empty(), "{args} was sent");
        }

        server.abort();
        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn http_delivery_uses_the_credential_pinned_until_the_response() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, seed_credential, setup_test_db, teardown_test_db,
        };

        if !in_engine_child("engine::tools::http::tests::http_delivery_uses_the_credential_pinned_until_the_response").await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        const TOKEN: &str = "fixture-opaque-http-credential";
        let reply_file = "fixture-reply.bin";
        for (status, save) in [
            (axum::http::StatusCode::OK, false),
            (axum::http::StatusCode::FORBIDDEN, false),
            (axum::http::StatusCode::OK, true),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            seed_credential(
                &pool,
                "fixture-http",
                &url,
                crate::core::AuthType::Bearer,
                TOKEN,
            )
            .await;
            let app = axum::Router::new().route(
                "/",
                axum::routing::get({
                    let pool = pool.clone();
                    move |headers: axum::http::HeaderMap| {
                        let pool = pool.clone();
                        async move {
                            assert_eq!(
                                headers
                                    .get(axum::http::header::AUTHORIZATION)
                                    .unwrap()
                                    .to_str()
                                    .unwrap(),
                                format!("Bearer {TOKEN}")
                            );
                            sqlx::query(
                                "DELETE FROM credentials WHERE service_name = 'fixture-http'",
                            )
                            .execute(&pool)
                            .await
                            .unwrap();
                            (status, format!("diagnostic: {TOKEN}"))
                        }
                    }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let result = engine
                .execute_http_tool_with_client(
                    &serde_json::json!({"url": url, "temp_path": save.then_some(reply_file)}),
                    uuid::Uuid::new_v4(),
                    reqwest::Client::builder()
                        .no_proxy()
                        .timeout(Duration::from_secs(5))
                        .build()
                        .unwrap(),
                )
                .await;
            server.abort();
            if save {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .ends_with("No file was saved."));
                let data_path = format!("{}/{reply_file}", crate::core::TMP_DIR);
                let (_, full_path) = engine.resolve_data_path(&data_path).unwrap();
                assert!(!full_path.real().exists());
            } else if status.is_success() {
                assert_eq!(result.unwrap().text, "diagnostic: [REDACTED]");
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "HTTP Error 403: diagnostic: [REDACTED]"
                );
            }
        }
        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_stored_credential_signs_in_and_no_form_of_it_is_shown() {
        use crate::core::AuthType;
        use crate::test_support::{
            boot_mock_engine, in_engine_child, seed_credential, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::http::tests::a_stored_credential_signs_in_and_no_form_of_it_is_shown",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        const ENCODED: &str = "QWxhZGRpbjpvcGVuIHNlc2FtZQ==";
        const BASIC_FORMS: [&str; 4] = [
            ENCODED,
            "Aladdin:open sesame",
            "open sesame",
            "open%20sesame",
        ];
        for (auth_type, stored, sent, forms) in [
            (
                AuthType::Basic,
                "Aladdin:open sesame",
                format!("Basic {ENCODED}"),
                BASIC_FORMS,
            ),
            (
                AuthType::Password,
                r#"{"username":"Aladdin","password":"open sesame"}"#,
                format!("Basic {ENCODED}"),
                BASIC_FORMS,
            ),
            (
                AuthType::Bearer,
                "two part, token",
                "Bearer two part, token".to_string(),
                [
                    "two part, token",
                    "two%20part%2C%20token",
                    "two+part%2C+token",
                    "two%20part%2c%20token",
                ],
            ),
        ] {
            let echoed = forms.join(" | ");
            let app = axum::Router::new().route(
                "/",
                axum::routing::get(move |headers: axum::http::HeaderMap| async move {
                    let got = headers[axum::http::header::AUTHORIZATION].to_str().unwrap();
                    format!("accepted={} | {got} | {echoed}", got == sent)
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            seed_credential(&pool, "fixture-basic", &url, auth_type, stored).await;
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let reply = engine
                .execute_http_tool_with_client(
                    &serde_json::json!({ "url": url }),
                    uuid::Uuid::new_v4(),
                    reqwest::Client::builder()
                        .no_proxy()
                        .timeout(Duration::from_secs(5))
                        .build()
                        .unwrap(),
                )
                .await
                .unwrap()
                .text;
            server.abort();
            assert_eq!(
                reply,
                "accepted=true | [REDACTED] | [REDACTED] | [REDACTED] | [REDACTED] | [REDACTED]",
                "{auth_type:?}"
            );
            sqlx::query("DELETE FROM credentials WHERE service_name = 'fixture-basic'")
                .execute(&pool)
                .await
                .unwrap();
        }
        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn non_success_http_status_keeps_body_for_model_but_not_summary() {
        use super::super::ToolDispatchExt;
        use crate::engine::thread_events::ToolResultOutcome;
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::http::tests::non_success_http_status_keeps_body_for_model_but_not_summary",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (addr, _) = serve_raw(vec![
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 13\r\n\r\nprivate body!",
        ])
        .await;

        let result = engine
            .execute_tool(
                crate::llm::tool_names::HTTP_REQUEST,
                &serde_json::json!({"url": format!("http://{addr}/private")}),
                "",
                uuid::Uuid::new_v4(),
                None,
                uuid::Uuid::new_v4(),
            )
            .await;
        let (outcome, text, summary) = result.into_parts();
        assert_eq!(outcome, ToolResultOutcome::Error);
        assert_eq!(summary.as_deref(), Some("Access refused (HTTP 403)"));
        assert!(!summary.unwrap().contains("private body!"));
        assert_eq!(text, "HTTP Error 403: private body!");
        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn http_retry_recovers_without_copying_the_failed_body() {
        use super::super::ToolDispatchExt;
        use crate::engine::thread_events::ToolResultOutcome;
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::http::tests::http_retry_recovers_without_copying_the_failed_body",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (addr, _) = serve_raw(vec![
            b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 13\r\n\r\nprivate body!",
            b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nError: file text",
        ])
        .await;
        let result = engine
            .execute_tool(
                crate::llm::tool_names::HTTP_REQUEST,
                &serde_json::json!({"url": format!("http://{addr}/lookup")}),
                "",
                uuid::Uuid::new_v4(),
                None,
                uuid::Uuid::new_v4(),
            )
            .await;
        assert_eq!(
            result.into_parts(),
            (
                ToolResultOutcome::Partial,
                "Error: file text".into(),
                Some("Recovered on attempt 2: Rate-limited (HTTP 429)".into()),
            )
        );
        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_body_that_dies_mid_read_is_a_failure_not_an_empty_saved_file() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::http::tests::a_body_that_dies_mid_read_is_a_failure_not_an_empty_saved_file",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (addr, _hit) = serve_raw(vec![
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial",
        ])
        .await;

        let reply = engine
            .execute_http_tool(
                &serde_json::json!({
                    "method": "GET",
                    "url": format!("http://{addr}/file.bin"),
                    "output_path": "artifacts/http-body-dies.bin",
                }),
                uuid::Uuid::new_v4(),
            )
            .await
            .expect_err("a truncated response is a failure")
            .to_string();

        assert!(reply.contains("Request failed"), "{reply}");
        assert!(!reply.contains("[SAVED]"), "{reply}");

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_download_over_an_edited_file_keeps_the_edit_and_says_so() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::http::tests::a_download_over_an_edited_file_keeps_the_edit_and_says_so",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (addr, _hit) = serve_raw(vec![
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nfirst",
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecond",
        ])
        .await;
        let thread_id = uuid::Uuid::new_v4();
        let args = serde_json::json!({
            "method": "GET",
            "url": format!("http://{addr}/report.csv"),
            "output_path": "artifacts/report.csv",
        });
        let file = engine.workspace_path().join("data/artifacts/report.csv");

        let first = engine.execute_http_tool(&args, thread_id).await.unwrap();
        assert!(!first.text.contains("Replaced"), "{}", first.text);
        std::fs::write(&file, "my edit").unwrap();
        let second = engine.execute_http_tool(&args, thread_id).await.unwrap();

        assert!(second.text.contains(REPLACED_NOTE), "{}", second.text);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");
        assert_eq!(
            super::super::previous_version(engine.workspace_path(), "artifacts/report.csv"),
            "my edit"
        );

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_refused_temp_path_stops_the_request_before_it_is_sent() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::http::tests::a_refused_temp_path_stops_the_request_before_it_is_sent",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (addr, hit) = serve_raw(vec![b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"]).await;

        let reply = engine
            .execute_http_tool(
                &serde_json::json!({
                    "method": "POST",
                    "url": format!("http://{addr}/act"),
                    "temp_path": "../escape.bin",
                }),
                uuid::Uuid::new_v4(),
            )
            .await
            .expect_err("unsafe paths are refused")
            .to_string();

        assert!(reply.contains("temp_path must be relative"), "{reply}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !hit.load(std::sync::atomic::Ordering::SeqCst),
            "the POST went out before its persistence target was validated"
        );

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    mod guard_tests {
        /// The two tests above only exercise the helper. This one pins the tool
        /// itself to it: `execute_http_tool` must not reach for `.text()` on the
        /// response, because that body is what `output_path` / `temp_path` write
        /// to disk. The error-formatting branches decode `body_bytes` at the end
        /// instead, so no `.text()` call belongs in this file's production code.
        #[test]
        fn the_http_tool_never_reads_its_response_body_as_text() {
            let source = crate::test_support::source_scan::read_production_source(
                &crate::test_support::source_scan::engine_source("engine/tools/http.rs"),
            );
            assert!(
                !source.contains(".text().await"),
                "engine/tools/http.rs reads the response body as text again. That is \
             a lossy UTF-8 decode and the body is persisted verbatim, so use \
             read_response_body instead."
            );
        }
    }
}
