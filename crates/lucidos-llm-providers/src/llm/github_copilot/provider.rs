use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgPool;

use crate::llm::anthropic::chat::ANTHROPIC_VERSION;
use crate::llm::anthropic_wire::{build_claude_request, parse_claude_stream, WireTarget};
use crate::llm::model_registry::ProviderKind;
use crate::llm::openai::OpenAiProvider;
use crate::llm::provider::{
    forward, LlmProvider, LlmResponse, Message, ModelSelection, SharedCallback, TokenCallback,
    ToolDefinition,
};
use crate::llm::provider_error::{ProviderError, ProviderErrorKind};

use super::{
    copilot_headers, copilot_request_headers, has_copilot_images, is_copilot_agent_turn,
    wire_api_for_model, CopilotWireApi,
};
use super::{CopilotSessionAccess, CopilotSessionToken, CopilotTokenError};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const PROVIDER_LABEL: &str = "GitHub Copilot";

pub struct GitHubCopilotProvider {
    pool: PgPool,
    token_cache: Arc<dyn CopilotSessionAccess>,
    model: String,
    /// INVARIANT: Streaming client with no per-request timeout; per-chunk
    /// timeouts are enforced inside the SSE stream parsers.
    streaming_client: reqwest::Client,
}

impl GitHubCopilotProvider {
    pub fn new(
        pool: PgPool,
        token_cache: Arc<dyn CopilotSessionAccess>,
        model: String,
    ) -> Result<Self, BoxError> {
        let streaming_client = reqwest::Client::builder()
            .use_rustls_tls()
            .pool_idle_timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            pool,
            token_cache,
            model,
            streaming_client,
        })
    }

    async fn session_token(&self) -> Result<CopilotSessionToken, BoxError> {
        self.token_cache
            .get_session_token(&self.pool)
            .await
            .map_err(token_error_to_provider_error)
    }

    async fn chat_anthropic(
        &self,
        messages: Vec<Message>,
        tools: Vec<ToolDefinition>,
        opts: CopilotChatOptions<'_>,
    ) -> Result<LlmResponse, BoxError> {
        let CopilotChatOptions {
            selection,
            system_prompt,
            on_token,
            is_agent_turn,
            has_images,
        } = opts;
        let wire_id = selection.model.unwrap_or(&self.model);
        let mut session = self.session_token().await?;
        let mut messages_url = anthropic_messages_url(&session.api_base_url);

        let (mut request, request_betas) = build_claude_request(
            messages,
            tools,
            wire_id,
            system_prompt,
            selection.reasoning_effort,
            WireTarget::Direct { url: &messages_url },
            PROVIDER_LABEL,
        );
        if let Some(tool) = selection.forced_tool {
            request.force_tool(tool, wire_id)?;
        }
        let stable_prefix_fingerprint = crate::llm::stable_prefix::fingerprint(&request, wire_id);
        let display = request.thinking_display();
        let dynamic_headers = copilot_request_headers(is_agent_turn, has_images);

        let mut renewed = false;
        let mut attempt = 0u32;
        loop {
            attempt += 1;

            let mut builder = self
                .streaming_client
                .post(&messages_url)
                .header("Authorization", format!("Bearer {}", session.token))
                .header("anthropic-version", ANTHROPIC_VERSION)
                .header("Content-Type", "application/json");
            if !request_betas.is_empty() {
                builder = builder.header("anthropic-beta", request_betas.join(","));
            }
            for (name, value) in copilot_headers() {
                builder = builder.header(name, value);
            }
            for (name, value) in &dynamic_headers {
                builder = builder.header(*name, *value);
            }
            let builder = builder.json(&request);

            let resp = match crate::llm::send_streaming_request(
                builder,
                wire_id,
                attempt,
                selection.attempt_timeout,
            )
            .await
            {
                crate::llm::StreamSend::Got(r) => r,
                crate::llm::StreamSend::Retry => continue,
                crate::llm::StreamSend::Failed(e) => return Err(e),
            };

            let status = resp.status();
            if !status.is_success() {
                let error_headers = resp.headers().clone();
                let error_body = resp.text().await.unwrap_or_default();
                if let Some(cap) = crate::llm::metered::http_spend_cap(
                    ProviderKind::GitHubCopilot,
                    status.as_u16(),
                    &error_headers,
                    &error_body,
                )
                .await
                {
                    return Err(cap.into());
                }

                if status.as_u16() == 401 && !renewed {
                    self.token_cache.invalidate().await;
                    session = self.session_token().await?;
                    messages_url = anthropic_messages_url(&session.api_base_url);
                    renewed = true;
                    continue;
                }

                if crate::llm::should_retry_http(status.as_u16(), &error_body, attempt) {
                    let delay = crate::llm::retry_delay(attempt, 1);
                    crate::llm::log_retry(wire_id, &format!("HTTP {status}"), attempt, delay);
                    tokio::time::sleep(delay).await;
                    continue;
                }

                // INVARIANT: Never wrap Copilot failures as `ModelNotServed` so
                // `RoutingProvider` never silently falls back to pay-per-token APIs.
                return Err(Box::new(
                    ProviderError::from_http(PROVIDER_LABEL, status.as_u16(), &error_body)
                        .with_attempts(attempt),
                ));
            }

            match parse_claude_stream(resp, &on_token, display, PROVIDER_LABEL).await {
                Ok(response) => {
                    return Ok(LlmResponse {
                        stable_prefix_fingerprint,
                        prefill: None,
                        provider: Some(ProviderKind::GitHubCopilot),
                        ..response
                    });
                }
                Err(e) => {
                    if crate::llm::retry_after_stream_error(wire_id, &*e, attempt).await {
                        continue;
                    }
                    return Err(crate::llm::retry_failure(e, attempt));
                }
            }
        }
    }

    async fn chat_openai(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        opts: CopilotChatOptions<'_>,
        use_responses: bool,
    ) -> Result<LlmResponse, BoxError> {
        let CopilotChatOptions {
            selection,
            system_prompt,
            on_token,
            is_agent_turn,
            has_images,
        } = opts;
        let wire_id = selection.model.unwrap_or(&self.model);
        let mut extra_headers: Vec<(String, String)> = copilot_headers()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        for (k, v) in copilot_request_headers(is_agent_turn, has_images) {
            extra_headers.push((k.to_string(), v.to_string()));
        }

        let streamed = Arc::new(AtomicBool::new(false));
        let shared: Option<SharedCallback> = on_token.map(|cb| {
            let streamed = streamed.clone();
            Arc::new(move |token: &str| {
                streamed.store(true, Ordering::SeqCst);
                cb(token);
            }) as SharedCallback
        });

        let mut renewed = false;
        loop {
            let session = self.session_token().await?;
            let openai = OpenAiProvider::new_with_base_url(
                ProviderKind::GitHubCopilot,
                session.token,
                wire_id.to_string(),
                &session.api_base_url,
                extra_headers.clone(),
                !use_responses,
            )?
            .with_streaming_client(self.streaming_client.clone());

            let outcome = if use_responses {
                openai
                    .chat_responses(messages, tools, selection, system_prompt, forward(&shared))
                    .await
            } else {
                openai
                    .chat_completions(messages, tools, selection, system_prompt, forward(&shared))
                    .await
            };

            match outcome {
                Ok(mut response) => {
                    response.prefill = None;
                    response.provider = Some(ProviderKind::GitHubCopilot);
                    return Ok(response);
                }
                Err(err) => {
                    let is_401 = err
                        .downcast_ref::<ProviderError>()
                        .is_some_and(|pe| pe.status == Some(401));
                    if is_401 && !renewed && !streamed.load(Ordering::SeqCst) {
                        self.token_cache.invalidate().await;
                        renewed = true;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }
}

struct CopilotChatOptions<'a> {
    selection: ModelSelection<'a>,
    system_prompt: Option<&'a str>,
    on_token: Option<TokenCallback>,
    is_agent_turn: bool,
    has_images: bool,
}

fn anthropic_messages_url(api_base_url: &str) -> String {
    format!("{}/v1/messages", api_base_url.trim_end_matches('/'))
}

fn token_error_to_provider_error(err: CopilotTokenError) -> BoxError {
    let (kind, status) = match &err {
        CopilotTokenError::NotSignedIn => (ProviderErrorKind::Authentication, None),
        CopilotTokenError::Unauthorized(_) => (ProviderErrorKind::Authentication, Some(401)),
        CopilotTokenError::NoCopilotSeat(_) => (ProviderErrorKind::Permission, Some(403)),
        CopilotTokenError::Transport(_) => (ProviderErrorKind::Internal, None),
    };
    Box::new(ProviderError {
        provider: PROVIDER_LABEL.to_string(),
        kind,
        code: None,
        message: err.to_string(),
        status,
        attempts: 1,
    })
}

#[async_trait]
impl LlmProvider for GitHubCopilotProvider {
    fn resolved_provider_kind(
        &self,
        _selection: &ModelSelection<'_>,
    ) -> Result<Option<ProviderKind>, BoxError> {
        Ok(Some(ProviderKind::GitHubCopilot))
    }

    fn default_model(&self) -> &str {
        &self.model
    }

    async fn chat(
        &self,
        messages: Vec<Message>,
        tools: Vec<ToolDefinition>,
        selection: ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<TokenCallback>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        crate::llm::metered::check_provider(ProviderKind::GitHubCopilot).await?;
        let wire_id = selection.model.unwrap_or(&self.model);
        let is_agent_turn = is_copilot_agent_turn(&messages);
        let has_images = has_copilot_images(&messages);

        let opts = CopilotChatOptions {
            selection,
            system_prompt,
            on_token,
            is_agent_turn,
            has_images,
        };

        match wire_api_for_model(wire_id) {
            CopilotWireApi::AnthropicMessages => self.chat_anthropic(messages, tools, opts).await,
            CopilotWireApi::OpenAiResponses => {
                self.chat_openai(&messages, &tools, opts, true).await
            }
            CopilotWireApi::OpenAiCompletions => {
                self.chat_openai(&messages, &tools, opts, false).await
            }
        }
    }

    async fn prefill(
        &self,
        _body: &crate::llm::prefill::PrefillBody,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        Err(crate::llm::prefill::cannot_prefill(Some(
            ProviderKind::GitHubCopilot,
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use chrono::{Duration as ChronoDuration, Utc};
    use serde_json::json;

    use super::*;
    use crate::llm::github_copilot::{GitHubCopilotAccountStore, GitHubCopilotTokenCache};
    use crate::llm::metered::CallToken;
    use crate::llm::model_registry::{ModelRegistry, ModelRouting, ProviderKind, RouteEntry};
    use crate::llm::not_served::ModelNotServed;
    use crate::llm::provider::{ContentBlock, MessageContent};
    use crate::llm::{RoutingBackends, RoutingProvider};
    use crate::test_support::{setup_test_db, teardown_test_db};

    const ANTHROPIC_SSE: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-opus-5.5\",\"usage\":{\"input_tokens\":12,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello from claude\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    const OPENAI_RESPONSES_SSE: &str = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello from responses\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"model\":\"gpt-6.2-sol\",\"usage\":{\"input_tokens\":15,\"output_tokens\":5}}}\n\n",
    );

    const OPENAI_COMPLETIONS_SSE: &str = concat!(
        "data: {\"id\":\"chatcmpl-1\",\"model\":\"gemini-4-neon\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello from gemini\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"model\":\"gemini-4-neon\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3}}\n\n",
        "data: [DONE]\n\n",
    );

    #[derive(Clone, Default)]
    struct Captured {
        headers: Arc<Mutex<Vec<(String, String)>>>,
        paths: Arc<Mutex<Vec<String>>>,
    }

    impl Captured {
        fn record(&self, path: &str, headers: &HeaderMap) {
            self.paths.lock().unwrap().push(path.to_string());
            let mut recorded = self.headers.lock().unwrap();
            recorded.clear();
            for (k, v) in headers {
                if let Ok(val) = v.to_str() {
                    recorded.push((k.as_str().to_ascii_lowercase(), val.to_string()));
                }
            }
        }

        fn header(&self, name: &str) -> Option<String> {
            let needle = name.to_ascii_lowercase();
            self.headers
                .lock()
                .unwrap()
                .iter()
                .find(|(k, _)| *k == needle)
                .map(|(_, v)| v.clone())
        }
    }

    async fn spawn_mock_copilot() -> (String, Captured) {
        let captured = Captured::default();
        let app = Router::new()
            .route(
                "/v1/messages",
                post(
                    |State(cap): State<Captured>, headers: HeaderMap| async move {
                        cap.record("/v1/messages", &headers);
                        (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            ANTHROPIC_SSE,
                        )
                    },
                ),
            )
            .route(
                "/responses",
                post(
                    |State(cap): State<Captured>, headers: HeaderMap| async move {
                        cap.record("/responses", &headers);
                        (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            OPENAI_RESPONSES_SSE,
                        )
                    },
                ),
            )
            .route(
                "/chat/completions",
                post(
                    |State(cap): State<Captured>, headers: HeaderMap| async move {
                        cap.record("/chat/completions", &headers);
                        (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            OPENAI_COMPLETIONS_SSE,
                        )
                    },
                ),
            )
            .with_state(captured.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), captured)
    }

    fn seeded_cache(base_url: &str, token: &str) -> Arc<GitHubCopilotTokenCache> {
        let cache = Arc::new(GitHubCopilotTokenCache::new());
        let session = CopilotSessionToken {
            token: token.to_string(),
            api_base_url: base_url.to_string(),
            expires_at: Utc::now() + ChronoDuration::minutes(20),
        };
        let cache_clone = cache.clone();
        // Seed synchronously via try_write since nobody else holds the lock yet.
        futures::executor::block_on(cache_clone.seed(session));
        cache
    }

    #[tokio::test]
    async fn dispatches_all_three_wire_apis_with_copilot_headers() {
        let (pool, db_name) = setup_test_db().await;
        let (base_url, captured) = spawn_mock_copilot().await;
        let cache = seeded_cache(&base_url, "copilot-session-tok");
        let provider =
            GitHubCopilotProvider::new(pool.clone(), cache, "claude-opus-5.5".to_string()).unwrap();

        let user_msg = vec![Message {
            role: "user".into(),
            content: MessageContent::Text("hi".into()),
        }];

        // 1. Anthropic Messages (Claude)
        let resp = provider
            .chat(
                user_msg.clone(),
                vec![],
                ModelSelection::model("claude-opus-5.5"),
                Some("be helpful"),
                None,
                CallToken::for_test(),
            )
            .await
            .unwrap();
        assert_eq!(resp.content.as_deref(), Some("hello from claude"));
        assert_eq!(resp.provider, Some(ProviderKind::GitHubCopilot));
        assert!(resp.prefill.is_none());
        assert_eq!(
            captured.header("authorization").as_deref(),
            Some("Bearer copilot-session-tok")
        );
        assert_eq!(
            captured.header("copilot-integration-id").as_deref(),
            Some("vscode-chat")
        );
        assert_eq!(captured.header("x-initiator").as_deref(), Some("user"));

        // 2. OpenAI Responses (GPT + Grok)
        let resp = provider
            .chat(
                user_msg.clone(),
                vec![],
                ModelSelection::model("gpt-6.2-sol"),
                None,
                None,
                CallToken::for_test(),
            )
            .await
            .unwrap();
        assert_eq!(resp.content.as_deref(), Some("hello from responses"));
        assert_eq!(resp.provider, Some(ProviderKind::GitHubCopilot));

        let resp = provider
            .chat(
                user_msg.clone(),
                vec![],
                ModelSelection::model("grok-4.6"),
                None,
                None,
                CallToken::for_test(),
            )
            .await
            .unwrap();
        assert_eq!(resp.content.as_deref(), Some("hello from responses"));

        // 3. OpenAI Completions (Gemini) with tool-result agent turn + image header
        let agent_vision_msgs = vec![
            Message {
                role: "user".into(),
                content: MessageContent::Blocks(vec![ContentBlock::Image {
                    source_type: "base64".into(),
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                }]),
            },
            Message {
                role: "user".into(),
                content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: "ok".into(),
                }]),
            },
        ];
        let resp = provider
            .chat(
                agent_vision_msgs,
                vec![],
                ModelSelection::model("gemini-4-neon"),
                None,
                None,
                CallToken::for_test(),
            )
            .await
            .unwrap();
        assert_eq!(resp.content.as_deref(), Some("hello from gemini"));
        assert_eq!(captured.header("x-initiator").as_deref(), Some("agent"));
        assert_eq!(
            captured.header("copilot-vision-request").as_deref(),
            Some("true")
        );

        assert_eq!(
            *captured.paths.lock().unwrap(),
            vec![
                "/v1/messages",
                "/responses",
                "/responses",
                "/chat/completions"
            ]
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn retries_once_after_401_by_invalidating_and_refreshing_token() {
        let (pool, db_name) = setup_test_db().await;
        GitHubCopilotAccountStore::seed(
            &pool,
            None,
            Some("octocat"),
            "gho_valid_oauth".to_string(),
        )
        .await
        .unwrap();

        let exchanges = Arc::new(AtomicUsize::new(0));
        let exchanges_clone = exchanges.clone();
        let app = Router::new()
            .route(
                "/copilot_internal/v2/token",
                get(move || {
                    let count = exchanges_clone.fetch_add(1, Ordering::SeqCst) + 1;
                    async move {
                        let exp = (Utc::now() + ChronoDuration::minutes(30)).timestamp();
                        Json(json!({
                            "token": format!("fresh-tok-{count};proxy-ep=proxy.individual.githubcopilot.com"),
                            "expires_at": exp,
                        }))
                    }
                }),
            )
            .route(
                "/v1/messages",
                post(|headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth.contains("fresh-tok-") {
                        (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            ANTHROPIC_SSE,
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": {"message": "expired session token"}})),
                        )
                            .into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base_url = format!("http://{addr}");
        let cache = Arc::new(GitHubCopilotTokenCache::with_test_endpoints(
            format!("{base_url}/copilot_internal/v2/token"),
            base_url.clone(),
        ));
        cache
            .seed(CopilotSessionToken {
                token: "stale-tok".to_string(),
                api_base_url: base_url,
                expires_at: Utc::now() + ChronoDuration::minutes(10),
            })
            .await;

        let provider =
            GitHubCopilotProvider::new(pool.clone(), cache, "claude-opus-5.5".to_string()).unwrap();
        let resp = provider
            .chat(
                vec![Message {
                    role: "user".into(),
                    content: MessageContent::Text("ping".into()),
                }],
                vec![],
                ModelSelection::model("claude-opus-5.5"),
                None,
                None,
                CallToken::for_test(),
            )
            .await
            .unwrap();
        assert_eq!(resp.content.as_deref(), Some("hello from claude"));
        assert_eq!(exchanges.load(Ordering::SeqCst), 1);

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn copilot_errors_return_typed_provider_error_with_no_silent_fallback() {
        let (pool, db_name) = setup_test_db().await;
        let fallback_hits = Arc::new(AtomicUsize::new(0));

        async fn deprecated() -> impl IntoResponse {
            (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({"error": {"code": "model_deprecated", "message": "Pick a replacement."}}),
                ),
            )
        }
        let copilot_app = Router::new()
            .route(
                "/v1/messages",
                post(|| async {
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error": {"type": "not_found_error", "message": "model not found"}})),
                    )
                }),
            )
            .route("/chat/completions", post(deprecated))
            .route("/responses", post(deprecated));
        let copilot_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let copilot_addr = copilot_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(copilot_listener, copilot_app).await;
        });

        let cache = seeded_cache(&format!("http://{copilot_addr}"), "tok");
        let copilot =
            GitHubCopilotProvider::new(pool.clone(), cache, "claude-opus-5.5".to_string()).unwrap();

        // Dummy fallback backend that should NEVER be called.
        struct CountingBackend(Arc<AtomicUsize>);
        #[async_trait]
        impl LlmProvider for CountingBackend {
            fn default_model(&self) -> &str {
                "claude-opus-5-5"
            }
            async fn chat(
                &self,
                _messages: Vec<Message>,
                _tools: Vec<ToolDefinition>,
                _selection: ModelSelection<'_>,
                _system_prompt: Option<&str>,
                _on_token: Option<TokenCallback>,
                _call: CallToken,
            ) -> Result<LlmResponse, BoxError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err("unexpected metered call".into())
            }
        }

        let copilot = Arc::new(copilot);
        for (wire_id, status, code) in [
            ("claude-opus-5.5", 404, "not_found_error"),
            ("gemini-4-neon", 400, "model_deprecated"),
            ("gpt-6.2-sol", 400, "model_deprecated"),
        ] {
            let route = |provider, wire_id: &str| RouteEntry {
                provider,
                wire_id: wire_id.to_string(),
                context_window: None,
            };
            let registry: ModelRegistry =
                Arc::new(std::sync::RwLock::new(std::collections::HashMap::from([
                    (
                        "metered".to_string(),
                        ModelRouting {
                            successor: Some("copilot".into()),
                            routes: vec![route(ProviderKind::Anthropic, "claude-opus-5-5")],
                            ..ModelRouting::default()
                        },
                    ),
                    (
                        "copilot".to_string(),
                        ModelRouting {
                            routes: vec![route(ProviderKind::GitHubCopilot, wire_id)],
                            ..ModelRouting::default()
                        },
                    ),
                ])));
            let selection = ModelSelection::model("metered");
            let router = RoutingProvider::new(
                RoutingBackends {
                    github_copilot: Some(copilot.clone()),
                    anthropic: Some(Arc::new(CountingBackend(fallback_hits.clone()))),
                    ..RoutingBackends::default()
                },
                registry,
                "metered".to_string(),
            );
            assert_eq!(
                router.resolved_provider_kind(&selection).unwrap(),
                Some(ProviderKind::GitHubCopilot)
            );

            let err = router
                .chat(
                    vec![Message {
                        role: "user".into(),
                        content: MessageContent::Text("hi".into()),
                    }],
                    vec![],
                    selection,
                    None,
                    None,
                    CallToken::for_test(),
                )
                .await
                .unwrap_err();

            assert!(
                !err.is::<ModelNotServed>(),
                "unexpected metered fallback signal: {err}"
            );
            let pe = err
                .downcast_ref::<ProviderError>()
                .expect("typed provider error");
            assert_eq!(pe.provider, "GitHub Copilot");
            assert_eq!(pe.status, Some(status));
            assert_eq!(pe.code.as_deref(), Some(code));
            assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);
            let ledger = router.not_served_ledger().unwrap();
            assert!(!ledger.refused(ProviderKind::GitHubCopilot, "copilot"));
            ledger.mark(ProviderKind::GitHubCopilot, "copilot");
            assert_eq!(
                router.resolved_provider_kind(&selection).unwrap(),
                Some(ProviderKind::Anthropic)
            );
        }

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn gemini_4_hydrogen_uses_openai_completions_with_reasoning_effort_and_preserves_adr_0836(
    ) {
        let (pool, db_name) = setup_test_db().await;
        let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let bodies_clone = bodies.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<serde_json::Value>| {
                let bodies = bodies_clone.clone();
                async move {
                    let is_deprecated = body["model"] == "gemini-3.8-flash";
                    bodies.lock().unwrap().push(body);
                    if is_deprecated {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": {
                                    "message": "The requested model gemini-3.8-flash is deprecated.",
                                    "code": "model_deprecated"
                                }
                            })),
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            OPENAI_COMPLETIONS_SSE,
                        )
                            .into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cache = seeded_cache(&format!("http://{addr}"), "copilot-session-tok");
        let provider =
            GitHubCopilotProvider::new(pool.clone(), cache, "gemini-4-hydrogen".to_string())
                .unwrap();

        let msg = vec![Message {
            role: "user".into(),
            content: MessageContent::Text("hi".into()),
        }];

        for effort in ["low", "xhigh"] {
            let resp = provider
                .chat(
                    msg.clone(),
                    vec![],
                    ModelSelection::model("gemini-4-hydrogen").with_effort(Some(effort)),
                    None,
                    None,
                    CallToken::for_test(),
                )
                .await
                .unwrap();
            assert_eq!(resp.provider, Some(ProviderKind::GitHubCopilot));
        }

        // ADR 0836: Copilot 400 model_deprecated stays a typed ProviderError, never ModelNotServed.
        let err = provider
            .chat(
                msg,
                vec![],
                ModelSelection::model("gemini-3.8-flash"),
                None,
                None,
                CallToken::for_test(),
            )
            .await
            .unwrap_err();
        assert!(
            !err.is::<ModelNotServed>(),
            "Copilot 400 model_deprecated must not become ModelNotServed: {err}"
        );
        let pe = err
            .downcast_ref::<ProviderError>()
            .expect("expected typed ProviderError");
        assert_eq!(pe.provider, "GitHub Copilot");
        assert_eq!(pe.status, Some(400));

        {
            let recorded = bodies.lock().unwrap();
            assert_eq!(recorded.len(), 3);
            assert_eq!(recorded[0]["model"], "gemini-4-hydrogen");
            assert_eq!(recorded[0]["reasoning_effort"], "low");
            assert_eq!(recorded[1]["model"], "gemini-4-hydrogen");
            assert_eq!(recorded[1]["reasoning_effort"], "xhigh");
        }

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn prefill_is_refused() {
        let (pool, db_name) = setup_test_db().await;
        let cache = Arc::new(GitHubCopilotTokenCache::new());
        let provider =
            GitHubCopilotProvider::new(pool.clone(), cache, "claude-opus-5.5".to_string()).unwrap();
        let body = crate::llm::prefill::PrefillBody {
            provider: Some(ProviderKind::GitHubCopilot),
            model: "claude-opus-5-5".to_string(),
            reasoning_effort: None,
            stable_prefix_fingerprint: None,
            output_cap: None,
            reply: crate::llm::prefill::ReplyShape::Json,
            wire_model: "claude-opus-5.5".to_string(),
            betas: vec![],
            body: std::sync::Arc::from(&b"{}"[..]),
        };
        assert!(provider
            .prefill(&body, CallToken::for_test())
            .await
            .is_err());
        teardown_test_db(&db_name).await;
    }
}
