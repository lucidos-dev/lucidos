use axum::body::{Body, Bytes};
use axum::http::header::{ACCEPT_ENCODING, AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use uuid::Uuid;

use crate::api::proxy_builtin::BUILTIN_PROXIES;
use crate::engine::model_call::CallDetail;
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::ApiUsage;
use crate::engine::{AuxCapture, ContextPurpose, LucidosEngine};
use crate::llm::served_model::served_model_of;
use crate::llm::usage_wire;

const GEMINI_API_HOST: &str = "generativelanguage.googleapis.com";

pub(crate) enum Upstream<'a> {
    Builtin(BillingProvider),
    Configured { base_url: &'a str },
}

impl Upstream<'_> {
    fn model_provider(&self) -> Option<BillingProvider> {
        match self {
            Self::Builtin(provider) => Some(*provider),
            Self::Configured { base_url } => model_host_provider(base_url),
        }
    }

    fn billing_provider(&self, evidence: &Extensions) -> Option<BillingProvider> {
        let provider = self.model_provider()?;
        if matches!(self, Self::Configured { .. }) && provider == BillingProvider::Anthropic {
            return match evidence.get::<ForwardedAnthropicAuth>()? {
                ForwardedAnthropicAuth::ApiKey => Some(BillingProvider::Anthropic),
                ForwardedAnthropicAuth::Bearer => Some(BillingProvider::AnthropicSubscription),
            };
        }
        Some(provider)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ForwardedAnthropicAuth {
    ApiKey,
    Bearer,
}

impl ForwardedAnthropicAuth {
    pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let sole_key = headers.get_all("x-api-key");
        let authorization = headers.get_all(AUTHORIZATION);
        let mut keys = sole_key.iter();
        let mut auth = authorization.iter();
        match (keys.next(), auth.next()) {
            (Some(key), None) if keys.next().is_none() && single_credential(key.to_str().ok()?) => {
                Some(Self::ApiKey)
            }
            (None, Some(value)) if auth.next().is_none() => {
                let (scheme, credential) = value.to_str().ok()?.split_once(' ')?;
                (scheme.eq_ignore_ascii_case("bearer") && single_credential(credential))
                    .then_some(Self::Bearer)
            }
            _ => None,
        }
    }
}

fn single_credential(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte == b',')
}

pub(crate) fn prepare_request(upstream: &Upstream<'_>, headers: &mut HeaderMap) {
    if upstream.model_provider().is_some() {
        headers.remove(ACCEPT_ENCODING);
    }
    if matches!(upstream, Upstream::Builtin(BillingProvider::ClaudeGateway)) {
        headers.insert(
            axum::http::header::USER_AGENT,
            crate::llm::lucidos_user_agent()
                .parse()
                .expect("valid Lucidos User-Agent"),
        );
    }
}

fn model_host_provider(base_url: &str) -> Option<BillingProvider> {
    use crate::engine::tools::credentials::host_of;
    let host = host_of(base_url)?;
    if host == GEMINI_API_HOST {
        return Some(BillingProvider::GoogleAi);
    }
    if crate::llm::vertex_defaults::is_vertex_host(&host) {
        return Some(BillingProvider::Vertex);
    }
    BUILTIN_PROXIES.iter().find_map(|proxy| {
        let provider = proxy.billing_provider();
        (provider != BillingProvider::Local && host_of(proxy.default_base_url?)? == host)
            .then_some(provider)
    })
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct CostOwner {
    pub(crate) thread: Option<Uuid>,
    pub(crate) trigger: Option<String>,
}

pub(crate) fn cost_owner(headers: &HeaderMap) -> CostOwner {
    match crate::core::subprocess_origin::subprocess_origin(headers) {
        crate::core::subprocess_origin::SubprocessOrigin::Subprocess {
            source_thread_id,
            emitting_trigger_id,
            ..
        } => CostOwner {
            thread: source_thread_id,
            trigger: emitting_trigger_id,
        },
        crate::core::subprocess_origin::SubprocessOrigin::NotSubprocess => CostOwner::default(),
    }
}

pub(crate) async fn record_model_call(
    engine: &Arc<LucidosEngine>,
    owner: CostOwner,
    upstream: Upstream<'_>,
    path: &str,
    request_body: &Bytes,
    response: Response,
) -> Response {
    if upstream.model_provider().is_none() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(e) => {
            crate::log_legacy!("[Proxy] Could not read a model reply: {}", e);
            return (
                StatusCode::BAD_GATEWAY,
                format!("could not read the reply: {e}"),
            )
                .into_response();
        }
    };
    let streamed = is_event_stream(&parts.headers);
    if let Some(call) = reported(&bytes, streamed, request_body, path) {
        record(
            engine,
            owner,
            call.answered_by(&parts.headers)
                .with_upstream(&upstream, &parts.extensions),
            request_body,
        );
    }
    Response::from_parts(parts, Body::from(bytes))
}

pub(crate) fn record(
    engine: &Arc<LucidosEngine>,
    owner: CostOwner,
    call: ReportedCall,
    request_body: &[u8],
) {
    let capture =
        AuxCapture::for_thread_or_home(&engine.event_bus, owner.thread, ContextPurpose::Proxy)
            .for_trigger_fire(owner.trigger);
    let request_chars = String::from_utf8_lossy(request_body).chars().count();
    tokio::spawn(async move {
        capture
            .record_usage_detailed(
                &call.model,
                request_chars,
                Some(call.usage),
                CallDetail {
                    served_model: call.served_model,
                    request_id: call.request_id,
                    provider: call.provider.map(Into::into),
                    ..CallDetail::default()
                },
            )
            .await;
    });
}

pub(crate) fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"))
}

#[derive(Debug, PartialEq)]
pub(crate) struct ReportedCall {
    pub(crate) provider: Option<BillingProvider>,
    pub(crate) usage: ApiUsage,
    pub(crate) model: String,
    pub(crate) served_model: Option<String>,
    pub(crate) request_id: Option<String>,
}

impl ReportedCall {
    fn with_upstream(mut self, upstream: &Upstream<'_>, evidence: &Extensions) -> Self {
        self.provider = upstream.billing_provider(evidence);
        self
    }
    pub(crate) fn answered_by(self, headers: &HeaderMap) -> Self {
        Self {
            request_id: crate::llm::call_trace::request_id_of(headers),
            ..self
        }
    }
}

fn reported(reply: &[u8], streamed: bool, request_body: &[u8], path: &str) -> Option<ReportedCall> {
    let reply_json = (!streamed)
        .then(|| serde_json::from_slice::<serde_json::Value>(reply).ok())
        .flatten();
    let reply_text = String::from_utf8_lossy(reply);
    let usage = match &reply_json {
        Some(serde_json::Value::Array(chunks)) => usage_wire::from_chunks(chunks),
        Some(json) => usage_wire::from_json(json),
        None => usage_wire::from_event_stream(&reply_text),
    }?;
    let served_model = match &reply_json {
        Some(serde_json::Value::Array(chunks)) => chunks.last().and_then(served_model_of),
        Some(json) => served_model_of(json),
        None => streamed_model_of(&reply_text),
    };
    let model = requested_model_of(request_body, path)
        .or_else(|| served_model.clone())
        .unwrap_or_default();
    Some(ReportedCall {
        provider: None,
        usage,
        model,
        served_model,
        request_id: None,
    })
}

fn streamed_model_of(stream: &str) -> Option<String> {
    stream
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(data.trim()).ok())
        .find_map(|frame| {
            served_model_of(&frame).or_else(|| served_model_of(frame.get("message")?))
        })
}

fn requested_model_of(request_body: &[u8], path: &str) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(request_body)
        .ok()
        .and_then(|body| Some(body.get("model")?.as_str()?.to_string()))
        .filter(|model| !model.is_empty())
        .or_else(|| {
            let after = path.rsplit_once("models/")?.1;
            let model = after.split([':', '/']).next()?;
            (!model.is_empty()).then(|| model.to_string())
        })
}

#[cfg(test)]
#[path = "proxy_cost_tests.rs"]
mod tests;
