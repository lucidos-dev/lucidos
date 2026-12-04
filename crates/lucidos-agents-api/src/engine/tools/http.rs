use super::super::LucidosEngine;
use super::bulk_limits::{bulk_threshold_error, BulkContext, MAX_BULK_BYTES};
use crate::core::oauth::{self, provider_for_url, AccountLookupError};
use crate::core::WriteAnnouncement;
use crate::core::{AuthType, CredentialStore, OAuthStore};
use bytes::Bytes;
use sqlx::PgPool;
use std::time::Duration;

/// Per-request timeout for the `http_request` LLM tool. A server that accepts
/// the connection and never responds would otherwise pin the agent loop until
/// the surrounding turn is canceled; 15s matches `tools/web.rs`. The retry
/// loop multiplies this against `MAX_RETRIES` for the upper bound.
const HTTP_TOOL_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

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

pub(crate) async fn read_response_body(response: reqwest::Response) -> reqwest::Result<Bytes> {
    response.bytes().await
}

/// The OAuth access token `http_request` sends to `provider`, refreshed first.
///
/// `Ok(None)` sends the request without one: no account is connected, or the
/// lookup failed, which is logged. `Err` is the reconnect message for a token
/// the engine knows is dead, and the request must not go out.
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
            Ok(None)
        }
        Err(AccountLookupError::RefreshFailed(msg)) => Err(msg),
    }
}

#[easy_ext::ext(ToolsHttpExt)]
pub(crate) impl LucidosEngine {
    async fn execute_http_tool(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let method = args["method"].as_str().unwrap_or("GET");
        let url = args["url"].as_str().unwrap_or("");

        if url.is_empty() {
            return Ok("Error: URL is required".to_string());
        }

        // Parse headers if provided
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(h) = args.get("headers").and_then(|v| v.as_object()) {
            for (key, value) in h {
                if let Some(v) = value.as_str() {
                    if let (Ok(name), Ok(val)) = (
                        reqwest::header::HeaderName::from_bytes(key.as_bytes()),
                        reqwest::header::HeaderValue::from_str(v),
                    ) {
                        headers.insert(name, val);
                    }
                }
            }
        }

        // Always inject stored credentials when available (overrides LLM-provided
        // auth headers which may contain stale tokens or template placeholders).
        //
        // A lookup that FAILED is not "no credential is configured for this
        // URL". The request would then go out unauthenticated and the agent
        // would report the resulting 401 as a bad API key, so say why here.
        let stored_credential = match CredentialStore::find_by_url(&self.pool, url).await {
            Ok(found) => found,
            Err(e) => {
                log_legacy!(@http_request, "Cannot look up stored credentials for {}: {}. Sending unauthenticated", url, e);
                None
            }
        };
        if let Some(cred) = stored_credential {
            // An unreadable secret reference stops the call: sent without its
            // credential, it would fail as if the key were wrong.
            let secret = match cred.secret(&self.pool).await {
                Ok(secret) => secret,
                Err(reason) => return Ok(format!("Error: {reason}. The request was not sent.")),
            };
            let auth_value = match cred.auth_type {
                AuthType::Bearer => format!("Bearer {secret}"),
                AuthType::Basic => format!("Basic {secret}"),
                AuthType::Password => {
                    // Password credentials store {"username":"...","password":"..."} —
                    // inject as Basic auth (base64 of username:password).
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&secret) {
                        let user = parsed["username"].as_str().unwrap_or("");
                        let pass = parsed["password"].as_str().unwrap_or("");
                        use base64::Engine as _;
                        let encoded = base64::engine::general_purpose::STANDARD
                            .encode(format!("{}:{}", user, pass));
                        format!("Basic {}", encoded)
                    } else {
                        secret
                    }
                }
                _ => secret, // api_key: use raw value
            };
            if let Ok(header_name) =
                reqwest::header::HeaderName::from_bytes(cred.auth_header.as_bytes())
            {
                if let Ok(header_val) = reqwest::header::HeaderValue::from_str(&auth_value) {
                    headers.insert(header_name, header_val);
                    log_legacy!(@http_request, "Injected {} credentials for {}", cred.service_name, url);
                }
            }
        }

        // OAuth token injection (overrides static credentials for OAuth providers)
        let oauth_provider = provider_for_url(url);
        if let Some(oauth_provider) = oauth_provider {
            let access_token = match oauth_token_for_request(&self.pool, oauth_provider).await {
                Ok(token) => token,
                Err(refusal) => return Ok(format!("Error: {refusal}")),
            };
            if let Some(access_token) = access_token {
                // Same shape as the 401-retry arm below. An unrenderable
                // token never becomes an empty `Authorization`, which would
                // overwrite the stored credential injected above.
                match reqwest::header::HeaderValue::from_str(&format!("Bearer {access_token}")) {
                    Ok(val) => {
                        headers.insert(reqwest::header::AUTHORIZATION, val);
                        log_legacy!("[OAuth] Injected {} token for {}", oauth_provider, url);
                    }
                    Err(e) => log_legacy!(
                        "[OAuth] {} token is not a valid header value ({}); leaving the request's existing auth in place for {}",
                        oauth_provider,
                        e,
                        url
                    ),
                }
            }
        }

        let body = args
            .get("body")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let output_path = args["output_path"].as_str();
        let temp_path = args["temp_path"].as_str();
        if temp_path.is_some_and(crate::core::is_path_traversal) {
            return Ok("Error: temp_path must be relative with no '..' components".to_string());
        }
        if let Some(path) = temp_path.filter(|p| p.is_empty() || p.ends_with('/')) {
            return Ok(format!(
                "Error: temp_path must name a file, not a directory, got: '{path}'"
            ));
        }
        // The exact string `read_file` resolves, so the path the result names
        // back to the LLM is one it can act on.
        let temp_data_path = temp_path.map(|path| format!("{}/{}", crate::core::TMP_DIR, path));
        if let Some(data_path) = &temp_data_path {
            if let Err(e) = self.resolve_data_path(data_path) {
                return Ok(format!("Error: {e}"));
            }
        }
        // `(data_path, artifact_path)`: the normalized data-relative path, and
        // the same path relative to `artifacts/`, which the store writes under.
        let resolved_output = if let Some(raw_path) = output_path {
            let data_path = match self.resolve_data_path(raw_path) {
                Ok((data_path, _)) => data_path,
                Err(e) => return Ok(format!("Error: {}", e)),
            };
            let Some(artifact_path) = data_path.strip_prefix("artifacts/").map(str::to_string)
            else {
                return Ok(format!(
                    "Error: output_path must be under artifacts/, got: {}",
                    data_path
                ));
            };
            Some((data_path, artifact_path))
        } else {
            None
        };

        // Build and send request with retry for transient errors. A per-request
        // timeout bounds each attempt — without one, a server that accepts the
        // connection and never responds would pin the agent loop indefinitely.
        let client = match build_http_tool_client(HTTP_TOOL_REQUEST_TIMEOUT) {
            Ok(c) => c,
            Err(e) => {
                return Ok(format!(
                    "Error: failed to build HTTP client for http_request: {}",
                    e
                ));
            }
        };
        const MAX_RETRIES: u32 = 3;
        let mut status: u16 = 0;
        let mut body_bytes = Bytes::new();
        let mut request_error: Option<String> = None;
        let mut attempts_made = 0;

        for attempt in 0..=MAX_RETRIES {
            attempts_made = attempt + 1;
            let request_builder = match method {
                "GET" => client.get(url),
                "POST" => client.post(url),
                "PUT" => client.put(url),
                "DELETE" => client.delete(url),
                _ => return Ok(format!("Error: Unsupported method: {}", method)),
            };

            let request_builder = request_builder.headers(headers.clone());
            let request_builder = if let Some(ref b) = body {
                request_builder.body(b.clone())
            } else {
                request_builder
            };

            match request_builder.send().await {
                Ok(response) => {
                    status = response.status().as_u16();
                    // Pre-check Content-Length against the bulk threshold before
                    // reading the body — avoids allocating hundreds of MB when an
                    // honest server tells us the size and the LLM asked us to
                    // persist it under data/artifacts/.
                    if (200..300).contains(&status) {
                        if let (Some((data_path, _)), Some(len)) =
                            (resolved_output.as_ref(), response.content_length())
                        {
                            if len > MAX_BULK_BYTES {
                                return Ok(bulk_threshold_error(
                                    BulkContext::HttpResponse { dest: data_path },
                                    None,
                                    len,
                                ));
                            }
                        }
                    }
                    body_bytes = match read_response_body(response).await {
                        Ok(b) => b,
                        Err(e) => {
                            request_error = Some(format!("reading response body: {}", e));
                            break;
                        }
                    };
                    request_error = None;

                    let retryable = retry_allowed(method, AttemptOutcome::Status(status));
                    if retryable && attempt < MAX_RETRIES {
                        // On 401 with OAuth provider, force-refresh the token before retrying
                        if status == 401 {
                            if let Some(provider) = oauth_provider {
                                match OAuthStore::get_by_provider(&self.pool, provider).await {
                                    Ok(Some(mut account)) => {
                                        match oauth::force_refresh_oauth(&self.pool, &mut account).await {
                                            Ok(()) => {
                                                if let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", account.access_token)) {
                                                    headers.insert(reqwest::header::AUTHORIZATION, val);
                                                }
                                                log_legacy!("[OAuth] Re-refreshed {} token after 401 (attempt {}/{})",
                                                    provider, attempt + 1, MAX_RETRIES);
                                            }
                                            Err(e) => log_legacy!("[OAuth] Force-refresh failed for {} after 401 (attempt {}/{}): {}",
                                                provider, attempt + 1, MAX_RETRIES, e),
                                        }
                                    }
                                    Ok(None) => {
                                        log_legacy!(
                                            "[OAuth] No {} account found for 401 retry",
                                            provider
                                        )
                                    }
                                    Err(e) => log_legacy!(
                                        "[OAuth] Failed to look up {} account for 401 retry: {}",
                                        provider,
                                        e
                                    ),
                                }
                            }
                        }
                        let delay = 1u64 << attempt; // 1s, 2s, 4s
                        log_legacy!(@http_request, "HTTP {} from {} — retrying in {}s (attempt {}/{})",
                            status, url, delay, attempt + 1, MAX_RETRIES);
                        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                        continue;
                    }
                    break;
                }
                Err(e) => {
                    request_error = Some(format!("{}", e));
                    let outcome = AttemptOutcome::SendFailed {
                        never_connected: e.is_connect(),
                    };
                    if attempt < MAX_RETRIES && retry_allowed(method, outcome) {
                        let delay = 1u64 << attempt;
                        log_legacy!(@http_request, "Request failed for {} — retrying in {}s (attempt {}/{}): {}",
                            url, delay, attempt + 1, MAX_RETRIES, e);
                        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                        continue;
                    }
                    break;
                }
            }
        }

        if let Some(err) = request_error {
            return Ok(format!(
                "Error: Request failed after {} attempt(s): {}",
                attempts_made, err
            ));
        }

        // Handle temp_path - save to .lucidos/tmp/ (not git-tracked)
        let saved_temp = if let Some(data_path) = temp_data_path {
            if (200..300).contains(&status) {
                // Resolved again: a link can appear in the scratch tree while
                // the request is in flight, for example from a `git_clone`.
                let full_path = match self.resolve_data_path(&data_path) {
                    Ok((_, full_path)) => full_path,
                    Err(e) => return Ok(format!("Error: {e}")),
                };
                if let Some(parent) = full_path.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        return Ok(format!(
                            "Error: failed to create parent dir {}: {}",
                            crate::core::home_path::abbreviate(parent),
                            e
                        ));
                    }
                }
                if let Err(e) = std::fs::write(&full_path, &body_bytes) {
                    return Ok(format!(
                        "Error: failed to write {}: {}",
                        crate::core::home_path::abbreviate(&full_path),
                        e
                    ));
                }
                Some(data_path)
            } else {
                None
            }
        } else {
            None
        };

        // Handle output_path - save to artifacts/ (git-tracked). Pre-checked
        // Content-Length above; this re-checks actual body size as a safety net
        // for servers that lie or omit the header.
        if let Some((data_path, artifact_path)) = &resolved_output {
            if (200..300).contains(&status) {
                let downloaded = body_bytes.len() as u64;
                if downloaded > MAX_BULK_BYTES {
                    return Ok(bulk_threshold_error(
                        BulkContext::HttpResponse { dest: data_path },
                        None,
                        downloaded,
                    ));
                }
                // The store captures the pre-write existence and announces.
                // This call site used to do both by hand, which is why the
                // helper it called (`SystemEvent::artifact_change`) existed at
                // all, and why the image tool could forget the pair entirely.
                let held = self.lock_workspace_repo().await;
                self.artifact_manager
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
                self.user_profile
                    .artifact_written(artifact_path, &body_bytes)
                    .await;
                drop(held);
            }
        }

        // Only the branches that hand the body back to the model decode it.
        // The model reads prose, so a replacement character in a stray byte
        // costs nothing, while the persisted copy above had to stay
        // byte-exact.
        if (200..300).contains(&status) {
            if let Some(path) = saved_temp {
                Ok(format!("[SAVED] {} ({} bytes)", path, body_bytes.len()))
            } else if let Some((data_path, _)) = &resolved_output {
                Ok(format!(
                    "[SAVED] {} ({} bytes)",
                    data_path,
                    body_bytes.len()
                ))
            } else {
                let body_text = String::from_utf8_lossy(&body_bytes);
                if body_text.len() > 50000 {
                    Ok(format!(
                        "{}...\n[truncated, {} total bytes]",
                        &body_text[..body_text.floor_char_boundary(45000)],
                        body_text.len()
                    ))
                } else {
                    Ok(body_text.into_owned())
                }
            }
        } else {
            Ok(format!(
                "HTTP Error {}: {}",
                status,
                String::from_utf8_lossy(&body_bytes)
                    .chars()
                    .take(500)
                    .collect::<String>()
            ))
        }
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

    /// Serve `head` then drop the connection, noting whether anyone connected.
    async fn serve_raw_once(
        head: &'static [u8],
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
            if let Ok((mut stream, _)) = listener.accept().await {
                hit_task.store(true, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(head).await;
            }
        });
        (addr, hit)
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
        let (addr, _hit) =
            serve_raw_once(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial").await;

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
            .unwrap();

        assert!(reply.contains("Request failed"), "{reply}");
        assert!(!reply.contains("[SAVED]"), "{reply}");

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
        let (addr, hit) = serve_raw_once(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;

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
            .unwrap();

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
