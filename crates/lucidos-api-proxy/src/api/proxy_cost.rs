use axum::body::Body;
use axum::http::header::ACCEPT_ENCODING;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::engine::event_bus::EventBus;
use crate::engine::http_model_usage::{RequestEvidence, Upstream};
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::{AuxCapture, ContextPurpose};

pub(crate) fn prepare_request(upstream: Option<Upstream>, headers: &mut HeaderMap) {
    if upstream.is_some() {
        headers.remove(ACCEPT_ENCODING);
    }
    if matches!(
        upstream,
        Some(Upstream::Builtin(BillingProvider::ClaudeGateway))
    ) {
        headers.insert(
            axum::http::header::USER_AGENT,
            crate::llm::lucidos_user_agent()
                .parse()
                .expect("valid Lucidos User-Agent"),
        );
    }
}

pub(crate) use crate::engine::ports::proxy::CostOwner;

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
    bus: &EventBus,
    owner: CostOwner,
    upstream: Option<Upstream>,
    path: &str,
    request_body: &[u8],
    mut response: Response,
) -> Response {
    let Some(request) = upstream.and_then(|upstream| {
        response
            .extensions_mut()
            .remove::<RequestEvidence>()?
            .for_upstream(upstream, path, request_body)
    }) else {
        return response;
    };
    // Forwarding already read and capped this body; observe the redacted bytes.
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
    if let Some(call) = request.observe(parts.status, &parts.headers, &bytes) {
        let capture = AuxCapture::for_thread_or_home(bus, owner.thread, ContextPurpose::Proxy)
            .for_trigger_fire(owner.trigger);
        tokio::spawn(async move { call.record(&capture).await });
    }
    Response::from_parts(parts, Body::from(bytes))
}

#[cfg(test)]
#[path = "proxy_cost_tests.rs"]
mod tests;
