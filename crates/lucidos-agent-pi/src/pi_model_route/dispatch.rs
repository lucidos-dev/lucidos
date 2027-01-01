//! Native wire-family Pi model routes for Anthropic Messages, OpenAI Responses,
//! and OpenAI Chat Completions (`/coding-agents/pi/{anthropic,openai-responses,openai-completions}`).

use axum::{
    body::Bytes,
    extract::{RawQuery, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
};
use serde_json::Value;
use uuid::Uuid;

use super::RouteState;
use super::{authorize, capture_on_route, refusal, streamed, vertex, Refusal, Report, UPSTREAM};
use crate::core::{prefs, AuthType, CredentialStore};
use crate::engine::model_reachability::{PI_ROUTE_TIMED_OUT, PI_ROUTE_UNREACHABLE};
use crate::llm::anthropic_wire::ANTHROPIC_OAUTH_BETA;
use crate::llm::github_copilot::{copilot_headers, copilot_request_headers};
use crate::llm::model_registry::{self, ModelRegistry, ProviderKind, RouteEntry, Unconfigured};
use crate::llm::openai_wire::{
    apply_responses_affinity_body, apply_responses_affinity_headers, thread_affinity_key,
};
use crate::llm::provider_factory::{ChatGptPlanAccess, CopilotSessionAccess, GatewayOrigin};
use crate::llm::vertex_defaults as llm_vertex;
use crate::llm::{
    log_retry, lucidos_user_agent, resolve_anthropic_auth, resolve_bearer_key,
    resolve_openai_api_key, retry_delay, AnthropicAuth, ANTHROPIC_API_BASE_URL, MAX_RETRIES,
    OPENAI_API_KEY_ENV, OPENAI_DEFAULT_BASE_URL, OPENCODE_FREE_BASE_URL, OPENROUTER_API_KEY_ENV,
    OPENROUTER_BASE_URL, XAI_BASE_URL,
};
use crate::models::{allowed_row, matches_model};
use crate::pi_session_keys::PiWireFamily;

const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

pub(super) struct PreparedCall {
    pub(super) model: String,
    pub(super) route: RouteEntry,
    pub(super) body: Bytes,
    cache_affinity: Option<String>,
    pub(super) copilot_is_agent_turn: bool,
    pub(super) copilot_has_images: bool,
}

impl PreparedCall {
    fn openai_request(
        &self,
        client: &reqwest::Client,
        url: &str,
        key: &str,
    ) -> reqwest::RequestBuilder {
        let request = client
            .post(url)
            .bearer_auth(key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(self.body.clone());
        match self.cache_affinity.as_deref() {
            Some(affinity) => apply_responses_affinity_headers(request, affinity),
            None => request,
        }
    }
}

/// Validate the incoming JSON body against the Pi menu and resolve the route.
/// Verify its wire family matches `expected_family` and rewrite `"model"` to `route.wire_id`.
pub(super) fn prepare_call(
    registry: &ModelRegistry,
    configured: &[ProviderKind],
    expected_family: PiWireFamily,
    raw_body: Bytes,
    pinned_model: Option<&str>,
    approved: Option<ProviderKind>,
    thread_id: Uuid,
) -> Result<PreparedCall, Refusal> {
    let mut json: Value = serde_json::from_slice(&raw_body)
        .map_err(|_| refusal(StatusCode::BAD_REQUEST, "Request body must be valid JSON"))?;
    let model = json
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| refusal(StatusCode::BAD_REQUEST, "Request body must name a model"))?
        .to_string();

    let row = allowed_row(registry, &model, pinned_model).ok_or_else(|| {
        refusal(
            StatusCode::FORBIDDEN,
            format!("Pi does not offer model '{model}'"),
        )
    })?;

    let primary_route =
        model_registry::resolve_registered_route(&row, approved, |p| configured.contains(&p))
            .map_err(|error| {
                let message = match error {
                    Unconfigured::Provider(provider) => format!(
                        "No configured provider serves '{model}' (configure {})",
                        provider.label()
                    ),
                    Unconfigured::NoSupportedRoute => {
                        model_registry::no_supported_route_message(&model)
                    }
                };
                refusal(StatusCode::SERVICE_UNAVAILABLE, message)
            })?;

    let route = if PiWireFamily::for_provider_model(primary_route.provider, &primary_route.wire_id)
        == expected_family
    {
        primary_route
    } else if let Some(matching) = row.routes.iter().find(|candidate| {
        approved.is_none()
            && row.preferred.is_none()
            && configured.contains(&candidate.provider)
            && PiWireFamily::for_provider_model(candidate.provider, &candidate.wire_id)
                == expected_family
    }) {
        matching.clone()
    } else {
        let actual_family =
            PiWireFamily::for_provider_model(primary_route.provider, &primary_route.wire_id);
        return Err(refusal(
            StatusCode::FORBIDDEN,
            format!(
                "Model '{model}' routes via {} ({:?}), not {:?}",
                primary_route.provider.label(),
                actual_family,
                expected_family
            ),
        ));
    };

    if !matches_model(&row, &model, route.provider, &route.wire_id) {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            format!("The workspace route for '{model}' targets a different model"),
        ));
    }
    let (copilot_is_agent_turn, copilot_has_images) = copilot_body_signals(&json, expected_family);

    // Use the admitted thread, not the key or headers supplied by the Pi process.
    let cache_affinity = (expected_family == PiWireFamily::OpenAiResponses
        && matches!(
            route.provider,
            ProviderKind::ChatGptPlan | ProviderKind::OpenAi
        ))
    .then(|| thread_affinity_key(thread_id));
    if let Some(affinity) = cache_affinity.as_deref() {
        apply_responses_affinity_body(&mut json, affinity);
    }
    let rewrite_model = route.wire_id != model;
    if rewrite_model {
        json["model"] = Value::String(route.wire_id.clone());
    }
    let body = if rewrite_model || cache_affinity.is_some() {
        Bytes::from(
            serde_json::to_vec(&json)
                .map_err(|e| refusal(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        )
    } else {
        raw_body
    };

    Ok(PreparedCall {
        model,
        route,
        body,
        cache_affinity,
        copilot_is_agent_turn,
        copilot_has_images,
    })
}

/// Extract `(is_agent_turn, has_images)` from an incoming Pi wire payload for
/// GitHub Copilot's dynamic request headers (`X-Initiator`, `Copilot-Vision-Request`).
pub(super) fn copilot_body_signals(body: &Value, family: PiWireFamily) -> (bool, bool) {
    match family {
        PiWireFamily::Anthropic => {
            let messages = body
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let is_agent_turn = messages.last().is_some_and(|last| {
                let role = last.get("role").and_then(Value::as_str).unwrap_or("");
                if role != "user" {
                    return true;
                }
                last.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        !blocks.is_empty()
                            && blocks.iter().all(|b| {
                                b.get("type").and_then(Value::as_str) == Some("tool_result")
                            })
                    })
            });
            let has_images = messages.iter().any(|msg| {
                msg.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        blocks
                            .iter()
                            .any(|b| b.get("type").and_then(Value::as_str) == Some("image"))
                    })
            });
            (is_agent_turn, has_images)
        }
        PiWireFamily::OpenAiResponses => {
            let input = body
                .get("input")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let is_agent_turn = input.last().is_some_and(|last| {
                last.get("type").and_then(Value::as_str) == Some("function_call_output")
                    || last.get("role").and_then(Value::as_str) != Some("user")
            });
            let has_images = input.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("input_image")
                    || item
                        .get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|parts| {
                            parts.iter().any(|p| {
                                p.get("type").and_then(Value::as_str) == Some("input_image")
                            })
                        })
            });
            (is_agent_turn, has_images)
        }
        PiWireFamily::OpenAiCompletions => {
            let messages = body
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let is_agent_turn = messages
                .last()
                .is_some_and(|last| last.get("role").and_then(Value::as_str) != Some("user"));
            let has_images = messages.iter().any(|msg| {
                msg.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts
                            .iter()
                            .any(|p| p.get("type").and_then(Value::as_str) == Some("image_url"))
                    })
            });
            (is_agent_turn, has_images)
        }
        PiWireFamily::Vertex => (false, false),
    }
}

fn with_query(url: String, query: Option<&str>) -> String {
    match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("{url}?{q}"),
        None => url,
    }
}

/// Retry connection failures before any request bytes reach the provider.
pub(super) async fn send_upstream(
    provider: ProviderKind,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, Refusal> {
    for attempt in 1..=MAX_RETRIES {
        let Some(attempt_request) = request.try_clone() else {
            break;
        };
        match attempt_request.send().await {
            Err(error) if error.is_connect() => {}
            Err(error) => return Err(send_error(provider, error)),
            Ok(response) => return Ok(response),
        }
        let delay = retry_delay(attempt, 1);
        log_retry(
            provider.label(),
            "upstream connection failed",
            attempt,
            delay,
        );
        tokio::time::sleep(delay).await;
    }

    request
        .send()
        .await
        .map_err(|error| send_error(provider, error))
}

fn send_error(provider: ProviderKind, e: reqwest::Error) -> Refusal {
    let label = provider.label();
    crate::log_legacy!("[Pi] the model route could not reach {}: {}", label, e);
    if e.is_timeout() && !e.is_connect() {
        refusal(
            StatusCode::GATEWAY_TIMEOUT,
            format!("{PI_ROUTE_TIMED_OUT} ({label})"),
        )
    } else if (e.is_connect() || e.is_request()) && !names_a_certificate(&e) {
        refusal(
            StatusCode::BAD_GATEWAY,
            format!("{PI_ROUTE_UNREACHABLE} ({label})"),
        )
    } else {
        refusal(
            StatusCode::BAD_GATEWAY,
            format!("Lucidos could not send this call to {label}. The engine log names the cause."),
        )
    }
}

/// INVARIANT: A certificate the provider presents does not heal by waiting, so it is
/// never reported as an unreachable model. reqwest files it under a connect error.
/// The scan starts at the causes, since the top-level text holds the request URL.
pub(super) fn names_a_certificate(e: &reqwest::Error) -> bool {
    let mut source = std::error::Error::source(e);
    while let Some(error) = source {
        if error
            .to_string()
            .to_ascii_lowercase()
            .contains("certificate")
        {
            return true;
        }
        source = error.source();
    }
    false
}

fn apply_anthropic_passthrough_headers(
    mut builder: reqwest::RequestBuilder,
    incoming: &HeaderMap,
    extra_beta: Option<&str>,
) -> reqwest::RequestBuilder {
    let version = incoming
        .get("anthropic-version")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(DEFAULT_ANTHROPIC_VERSION);
    builder = builder.header("anthropic-version", version);
    let incoming_beta = incoming
        .get("anthropic-beta")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let merged_beta = match (incoming_beta, extra_beta) {
        (Some(existing), Some(extra)) if existing.split(',').any(|token| token.trim() == extra) => {
            Some(existing.to_string())
        }
        (Some(existing), Some(extra)) => Some(format!("{extra},{existing}")),
        (Some(existing), None) => Some(existing.to_string()),
        (None, Some(extra)) => Some(extra.to_string()),
        (None, None) => None,
    };
    if let Some(beta) = merged_beta {
        builder = builder.header("anthropic-beta", beta);
    }
    builder
}

fn copilot_endpoint_url(api_base_url: &str, family: PiWireFamily) -> String {
    let base = api_base_url.trim_end_matches('/');
    match family {
        PiWireFamily::Anthropic => format!("{base}/v1/messages"),
        PiWireFamily::OpenAiResponses => format!("{base}/responses"),
        PiWireFamily::OpenAiCompletions => format!("{base}/chat/completions"),
        PiWireFamily::Vertex => format!("{base}/chat/completions"),
    }
}

pub(super) async fn forward_copilot(
    client: &reqwest::Client,
    pool: &sqlx::PgPool,
    cache: Option<&dyn CopilotSessionAccess>,
    family: PiWireFamily,
    incoming_headers: &HeaderMap,
    prepared: &PreparedCall,
    query: Option<&str>,
) -> Result<reqwest::Response, Refusal> {
    let cache = cache.ok_or_else(|| {
        refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitHub Copilot token cache is unavailable in this workspace",
        )
    })?;
    let dynamic_headers =
        copilot_request_headers(prepared.copilot_is_agent_turn, prepared.copilot_has_images);
    let mut refreshed = false;
    loop {
        let session = cache.get_session_token(pool).await.map_err(|e| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("GitHub Copilot is not ready: {e}"),
            )
        })?;
        let url = with_query(copilot_endpoint_url(&session.api_base_url, family), query);
        let mut builder = client
            .post(&url)
            .bearer_auth(&session.token)
            .header(header::CONTENT_TYPE, "application/json");
        if family == PiWireFamily::Anthropic {
            builder = apply_anthropic_passthrough_headers(builder, incoming_headers, None);
        }
        for (name, value) in copilot_headers() {
            builder = builder.header(name, value);
        }
        for (name, value) in &dynamic_headers {
            builder = builder.header(*name, *value);
        }
        let upstream = send_upstream(
            ProviderKind::GitHubCopilot,
            builder.body(prepared.body.clone()),
        )
        .await?;
        if upstream.status() == StatusCode::UNAUTHORIZED && !refreshed {
            refreshed = true;
            cache.invalidate().await;
            continue;
        }
        return Ok(upstream);
    }
}

async fn credential_pair(
    pool: &sqlx::PgPool,
    name: &str,
) -> Result<Option<(AuthType, String)>, Refusal> {
    match CredentialStore::get(pool, name).await {
        Ok(Some(c)) => match c.secret(pool).await {
            Ok(secret) => Ok(Some((c.auth_type, secret))),
            Err(reason) => Err(refusal(StatusCode::BAD_GATEWAY, reason)),
        },
        Ok(None) => Ok(None),
        Err(e) => Err(refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to read '{name}' credential: {e}"),
        )),
    }
}

pub(crate) async fn anthropic_auth(pool: &sqlx::PgPool) -> Result<AnthropicAuth, Refusal> {
    let cred = credential_pair(pool, ProviderKind::Anthropic.as_str()).await?;
    resolve_anthropic_auth(cred, std::env::var("ANTHROPIC_API_KEY").ok())
        .map(|(auth, _)| auth)
        .ok_or_else(|| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "Anthropic is not configured in this workspace",
            )
        })
}

async fn forward_claude_gateway(
    state: &RouteState,
    incoming_headers: &HeaderMap,
    body: Bytes,
    query: Option<&str>,
) -> Result<reqwest::Response, Refusal> {
    let raw_url = prefs::CLAUDE_GATEWAY_URL
        .try_read(&state.pool)
        .await
        .map_err(|e| refusal(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "Claude gateway URL is not configured in this workspace",
            )
        })?;
    let origin = GatewayOrigin::parse(&raw_url).map_err(|e| refusal(StatusCode::BAD_GATEWAY, e))?;
    let factory = state
        .engine
        .provider_context
        .claude_gateway_access
        .as_ref()
        .ok_or_else(|| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "Claude gateway access is unavailable in this workspace",
            )
        })?;
    let access = factory(origin.clone());
    let url = with_query(
        format!("{}/messages", origin.api_base_url().trim_end_matches('/')),
        query,
    );
    let mut refreshed = false;
    loop {
        let token = access.bearer().await.map_err(|e| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Claude gateway sign-in is unavailable: {e}"),
            )
        })?;
        let builder = UPSTREAM
            .post(&url)
            .bearer_auth(&token)
            .header(header::USER_AGENT, lucidos_user_agent())
            .header(header::CONTENT_TYPE, "application/json");
        let builder = apply_anthropic_passthrough_headers(builder, incoming_headers, None);
        let upstream =
            send_upstream(ProviderKind::ClaudeGateway, builder.body(body.clone())).await?;
        if upstream.status() == StatusCode::UNAUTHORIZED && !refreshed {
            refreshed = true;
            if access.renew_rejected(&token).await.is_ok() {
                continue;
            }
        }
        return Ok(upstream);
    }
}

pub(super) async fn forward_openai(
    client: &reqwest::Client,
    base_url: &str,
    key: &str,
    family: PiWireFamily,
    prepared: &PreparedCall,
    query: Option<&str>,
) -> Result<reqwest::Response, Refusal> {
    let suffix = match family {
        PiWireFamily::OpenAiResponses => "responses",
        _ => "chat/completions",
    };
    let url = with_query(
        format!("{}/{suffix}", base_url.trim_end_matches('/')),
        query,
    );
    send_upstream(
        ProviderKind::OpenAi,
        prepared.openai_request(client, &url, key),
    )
    .await
}

pub(super) async fn forward_chatgpt_plan_to(
    client: &reqwest::Client,
    base_url: &str,
    access: &ChatGptPlanAccess,
    prepared: &PreparedCall,
    query: Option<&str>,
) -> Result<reqwest::Response, Refusal> {
    if let Some(limit_err) = access.pause.refusal() {
        return Err(refusal(
            StatusCode::TOO_MANY_REQUESTS,
            limit_err.to_string(),
        ));
    }
    let url = with_query(
        format!("{}/responses", base_url.trim_end_matches('/')),
        query,
    );
    let mut refreshed = false;
    loop {
        let token = access.tokens.access_token().await.map_err(|e| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("ChatGPT sign-in is unavailable: {e}"),
            )
        })?;
        let upstream = send_upstream(
            ProviderKind::ChatGptPlan,
            prepared.openai_request(client, &url, &token),
        )
        .await?;
        if upstream.status() == StatusCode::UNAUTHORIZED && !refreshed {
            refreshed = true;
            if access.tokens.after_rejection(&token).await.is_ok() {
                continue;
            }
        }
        return Ok(upstream);
    }
}

async fn dispatch_call(
    state: RouteState,
    family: PiWireFamily,
    query: Option<String>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, Refusal> {
    let engine = &state.engine;
    let admitted = authorize(&state.keys, &headers)?;
    let thread_id = admitted.thread_id();
    let configured = engine.configured_provider_kinds();
    let prepared = prepare_call(
        engine.model_registry(),
        &configured,
        family,
        raw_body,
        admitted.pinned_model(),
        admitted.approved_route_provider(),
        thread_id,
    )?;
    let anthropic_auth_resolved = if prepared.route.provider == ProviderKind::Anthropic {
        Some(anthropic_auth(&state.pool).await?)
    } else {
        None
    };
    let actual_billing = anthropic_auth_resolved
        .as_ref()
        .map(AnthropicAuth::billing_provider)
        .unwrap_or_else(|| prepared.route.provider.into());
    if let Err(message) = admitted.verify_approved_billing(&prepared.model, actual_billing) {
        return Err(refusal(StatusCode::CONFLICT, message));
    }
    let report = Report::new(
        admitted,
        prepared.model.clone(),
        actual_billing,
        capture_on_route(engine.event_bus.clone()),
    );

    let upstream = match prepared.route.provider {
        ProviderKind::GitHubCopilot => {
            forward_copilot(
                &UPSTREAM,
                &state.pool,
                engine
                    .provider_context
                    .github_copilot_token_cache
                    .as_deref(),
                family,
                &headers,
                &prepared,
                query.as_deref(),
            )
            .await?
        }
        ProviderKind::Anthropic => {
            let auth = anthropic_auth_resolved.expect("resolved for Anthropic");
            let url = with_query(
                format!("{}/messages", ANTHROPIC_API_BASE_URL.trim_end_matches('/')),
                query.as_deref(),
            );
            let (builder, extra_beta) = match auth {
                AnthropicAuth::ApiKey(key) => (UPSTREAM.post(&url).header("x-api-key", key), None),
                AnthropicAuth::OAuthBearer(token) => (
                    UPSTREAM.post(&url).bearer_auth(token),
                    Some(ANTHROPIC_OAUTH_BETA),
                ),
            };
            let builder = apply_anthropic_passthrough_headers(
                builder.header(header::CONTENT_TYPE, "application/json"),
                &headers,
                extra_beta,
            );
            send_upstream(ProviderKind::Anthropic, builder.body(prepared.body)).await?
        }
        ProviderKind::ClaudeGateway => {
            forward_claude_gateway(&state, &headers, prepared.body, query.as_deref()).await?
        }
        ProviderKind::OpenAi => {
            let cred = credential_pair(&state.pool, "openai").await?;
            let (key, _) = resolve_openai_api_key(
                cred,
                std::env::var(OPENAI_API_KEY_ENV).ok(),
                crate::llm::provider_credentials::openai_cli_auth::load(),
            )
            .ok_or_else(|| {
                refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "OpenAI is not configured in this workspace",
                )
            })?;
            forward_openai(
                &UPSTREAM,
                OPENAI_DEFAULT_BASE_URL,
                &key,
                family,
                &prepared,
                query.as_deref(),
            )
            .await?
        }
        ProviderKind::ChatGptPlan => {
            let access = engine
                .provider_context
                .chatgpt_plan_access
                .as_ref()
                .ok_or_else(|| {
                    refusal(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "ChatGPT plan access is unavailable in this workspace",
                    )
                })?;
            forward_chatgpt_plan_to(
                &UPSTREAM,
                OPENAI_DEFAULT_BASE_URL,
                access,
                &prepared,
                query.as_deref(),
            )
            .await?
        }
        ProviderKind::OpenRouter => {
            let cred = credential_pair(&state.pool, "openrouter").await?;
            let key = resolve_bearer_key(cred, std::env::var(OPENROUTER_API_KEY_ENV).ok())
                .ok_or_else(|| {
                    refusal(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "OpenRouter is not configured in this workspace",
                    )
                })?;
            let url = with_query(
                format!(
                    "{}/chat/completions",
                    OPENROUTER_BASE_URL.trim_end_matches('/')
                ),
                query.as_deref(),
            );
            send_upstream(
                ProviderKind::OpenRouter,
                UPSTREAM
                    .post(&url)
                    .bearer_auth(key)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(prepared.body),
            )
            .await?
        }
        ProviderKind::XAi => {
            let cred = credential_pair(&state.pool, "xai").await?;
            let key = resolve_bearer_key(cred, std::env::var("LUCIDOS_XAI_API_KEY").ok())
                .ok_or_else(|| {
                    refusal(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "xAI is not configured in this workspace",
                    )
                })?;
            let url = with_query(
                format!("{}/chat/completions", XAI_BASE_URL.trim_end_matches('/')),
                query.as_deref(),
            );
            send_upstream(
                ProviderKind::XAi,
                UPSTREAM
                    .post(&url)
                    .bearer_auth(key)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(prepared.body),
            )
            .await?
        }
        ProviderKind::Local => {
            let base = prefs::LOCAL_BASE_URL.read(&state.pool).await;
            let url = with_query(
                format!("{}/chat/completions", base.trim_end_matches('/')),
                query.as_deref(),
            );
            let mut builder = UPSTREAM
                .post(&url)
                .header(header::CONTENT_TYPE, "application/json");
            if let Some((_, secret)) = credential_pair(&state.pool, "local").await? {
                if !secret.is_empty() {
                    builder = builder.bearer_auth(secret);
                }
            }
            send_upstream(ProviderKind::Local, builder.body(prepared.body)).await?
        }
        ProviderKind::OpenCodeFree => {
            let url = with_query(
                format!(
                    "{}/chat/completions",
                    OPENCODE_FREE_BASE_URL.trim_end_matches('/')
                ),
                query.as_deref(),
            );
            send_upstream(
                ProviderKind::OpenCodeFree,
                UPSTREAM
                    .post(&url)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(prepared.body),
            )
            .await?
        }
        ProviderKind::Vertex => {
            if family != PiWireFamily::Anthropic {
                return Err(refusal(
                    StatusCode::FORBIDDEN,
                    "Vertex Gemini models must call the /coding-agents/pi/vertex route",
                ));
            }
            forward_vertex_anthropic(&state, &prepared, query.as_deref()).await?
        }
    };

    Ok(streamed(upstream, report))
}

async fn forward_vertex_anthropic(
    state: &RouteState,
    prepared: &PreparedCall,
    query: Option<&str>,
) -> Result<reqwest::Response, Refusal> {
    let engine = &state.engine;
    let project = engine.vertex_project_id().trim();
    if project.is_empty() {
        return Err(refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "Vertex is not set up in this workspace: no Google Cloud project",
        ));
    }
    let location = llm_vertex::read_location(engine.vertex_location());
    let mut payload: Value = serde_json::from_slice(&prepared.body)
        .map_err(|e| refusal(StatusCode::BAD_REQUEST, e.to_string()))?;
    let is_stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("model");
        obj.insert(
            "anthropic_version".to_string(),
            Value::String("vertex-2023-10-16".to_string()),
        );
    }
    let vertex_body = Bytes::from(
        serde_json::to_vec(&payload)
            .map_err(|e| refusal(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );
    let method = if is_stream {
        "streamRawPredict"
    } else {
        "rawPredict"
    };
    let url = with_query(
        llm_vertex::anthropic_model_url(project, &location, &prepared.route.wire_id, method),
        query,
    );
    let cache = engine
        .vertex_token_cache()
        .unwrap_or_else(|| state.vertex_fallback_cache.clone());
    let mut refreshed = false;
    loop {
        let token = vertex::access_token(&cache).await?;
        let upstream = vertex::forward(&UPSTREAM, &url, &token, vertex_body.clone()).await?;
        if upstream.status() == StatusCode::UNAUTHORIZED && !refreshed {
            refreshed = true;
            if let Ok(mut cached) = cache.lock() {
                *cached = None;
            }
            continue;
        }
        return Ok(upstream);
    }
}

pub(super) async fn call_anthropic(
    State(state): State<RouteState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    dispatch_call(state, PiWireFamily::Anthropic, query, headers, body).await
}

pub(super) async fn call_openai_responses(
    State(state): State<RouteState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    dispatch_call(state, PiWireFamily::OpenAiResponses, query, headers, body).await
}

pub(super) async fn call_openai_completions(
    State(state): State<RouteState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    dispatch_call(state, PiWireFamily::OpenAiCompletions, query, headers, body).await
}
