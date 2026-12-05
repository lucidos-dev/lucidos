//! The model routes of the Pi coding agent. pi calls one of four native
//! wire-family loopback routes with its per-session key. The engine dispatches
//! through `model_registry::resolve_route` to the configured provider (ADR 0831, ADR 0836).
//!
//! INVARIANT: Every call's usage is read here, from the upstream provider's
//! own answer. The key decides whether its holder or the route records the usage.

mod dispatch;
mod vertex;

pub(super) use dispatch::anthropic_auth;

use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::Stream;
use serde_json::{json, Value};

use crate::engine::model_call::CallDetail;
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::AuxCapture;
use crate::runtime::agent_driver::AgentRouteContext;

#[derive(Clone)]
struct RouteState {
    context: AgentRouteContext,
    keys: PiSessionKeys,
}

impl std::ops::Deref for RouteState {
    type Target = AgentRouteContext;

    fn deref(&self) -> &Self::Target {
        &self.context
    }
}
use crate::llm::api_usage::ApiUsage;
use crate::llm::usage_wire;
use crate::llm::vertex_defaults as llm_vertex;
use crate::pi_session_keys::{
    AdmittedCall, PiSessionKeys, RouteCall, RouteCaptureTask, KEY_HEADER,
};

/// How long an upstream provider may send nothing before a call counts as lost.
/// It bounds the wait for the answer's headers and each gap between chunks,
/// never the whole call.
pub(super) const UPSTREAM_IDLE_TIMEOUT: Duration = llm_vertex::WHOLE_CALL_TIMEOUT;

/// A client for upstream model calls that gives up after `idle` without a byte.
///
/// INVARIANT: No total timeout, since a model stream runs for minutes. It honours
/// the machine's proxy settings, as the Lucidos Agent's own calls do.
pub(super) fn upstream_client(idle: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .use_rustls_tls()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(idle)
        .pool_idle_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
}

pub(super) static UPSTREAM: LazyLock<reqwest::Client> = LazyLock::new(|| {
    upstream_client(UPSTREAM_IDLE_TIMEOUT)
        .build()
        .expect("failed to build the Pi model route client")
});

/// A refused call. Returns JSON with `{ "error": { "code", "message" } }`,
/// which pi reads its error message from across all wire families.
#[derive(Debug)]
pub(super) struct Refusal {
    pub(super) status: StatusCode,
    pub(super) message: String,
}

pub(super) fn refusal(status: StatusCode, message: impl Into<String>) -> Refusal {
    Refusal {
        status,
        message: message.into(),
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let body = json!({ "error": { "code": self.status.as_u16(), "message": self.message } });
        (self.status, Json(body)).into_response()
    }
}

/// Extract the session key from whichever auth header the wire family sends:
/// `x-goog-api-key` (Vertex), `x-api-key` (Anthropic), or `Authorization: Bearer` (OpenAI).
fn session_key_from_headers(headers: &HeaderMap) -> Option<&str> {
    if let Some(key) = headers.get(KEY_HEADER).and_then(|v| v.to_str().ok()) {
        return Some(key);
    }
    if let Some(key) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        return Some(key);
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
}

/// INVARIANT: The key is the caller's only credential, so a missing or dead key is
/// refused before anything else is read.
pub(super) fn authorize(
    keys: &PiSessionKeys,
    headers: &HeaderMap,
) -> Result<AdmittedCall, Refusal> {
    session_key_from_headers(headers)
        .and_then(|key| keys.admit(key))
        .ok_or_else(|| {
            refusal(
                StatusCode::UNAUTHORIZED,
                "This key belongs to no running Pi session",
            )
        })
}

/// An answer no larger than this is read for its usage when it is not a stream.
const WHOLE_ANSWER_LIMIT: usize = 32 * 1024 * 1024;

/// Reads what a call used out of the upstream provider's answer, as the answer passes.
pub(super) struct UsageReader {
    event_stream: bool,
    /// The unfinished line of an event stream, or the whole of any other answer.
    pending: Vec<u8>,
    usage: Option<ApiUsage>,
}

impl UsageReader {
    pub(super) fn new(event_stream: bool) -> Self {
        Self {
            event_stream,
            pending: Vec::new(),
            usage: None,
        }
    }

    pub(super) fn read(&mut self, chunk: &[u8]) {
        if !self.event_stream {
            if self.pending.len() + chunk.len() <= WHOLE_ANSWER_LIMIT {
                self.pending.extend_from_slice(chunk);
            }
            return;
        }
        self.pending.extend_from_slice(chunk);
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            self.read_event_line(&line);
        }
    }

    /// INVARIANT: Merging each SSE frame with `usage_wire::merge` yields total
    /// usage across Vertex, Anthropic, OpenAI Responses, and OpenAI Completions.
    /// This holds even when the caller cuts the stream short.
    fn read_event_line(&mut self, line: &[u8]) {
        let Some(data) = line.strip_prefix(b"data:") else {
            return;
        };
        if let Some(frame_usage) = serde_json::from_slice::<Value>(data)
            .ok()
            .as_ref()
            .and_then(usage_wire::from_sse_frame)
        {
            self.usage = Some(match self.usage {
                Some(existing) => usage_wire::merge(existing, frame_usage),
                None => frame_usage,
            });
        }
    }

    pub(super) fn finish(mut self) -> Option<ApiUsage> {
        let rest = std::mem::take(&mut self.pending);
        if self.event_stream {
            self.read_event_line(&rest);
            return self.usage.filter(|u| u.input_tokens > 0);
        }
        match serde_json::from_slice::<Value>(&rest).ok()? {
            Value::Array(frames) => frames.iter().rev().find_map(usage_wire::from_json),
            answer => usage_wire::from_json(&answer),
        }
    }
}

type RouteCapture = Box<dyn FnOnce(uuid::Uuid, RouteCaptureTask) + Send>;

/// What reports one call once its answer ended.
pub(super) struct Report {
    pub(super) admitted: AdmittedCall,
    pub(super) model: String,
    pub(super) provider: BillingProvider,
    pub(super) started: Instant,
    pub(super) reader: UsageReader,
    pub(super) capture: RouteCapture,
}

impl Report {
    fn send(self) {
        let Some(usage) = self.reader.finish() else {
            return;
        };
        let thread_id = self.admitted.thread_id();
        let call = RouteCall {
            model: self.model,
            provider: self.provider,
            usage,
            duration_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        if let Some(task) = self.admitted.report(call) {
            (self.capture)(thread_id, task);
        }
    }
}

/// The upstream provider's answer on its way to the caller, read for its usage as it passes.
///
/// INVARIANT: The call is reported when the answer ends, and also when the caller
/// hangs up first. Upstream bills what it produced either way.
///
/// INVARIANT: An upstream error passes on as an error, so the caller's answer breaks
/// off. A silent or lost upstream must never read as an answer that ended.
struct Metered<S> {
    upstream: S,
    report: Option<Report>,
}

impl<S, E> Stream for Metered<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    type Item = Result<Bytes, E>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = Pin::new(&mut self.upstream).poll_next(cx);
        match &next {
            Poll::Ready(Some(Ok(chunk))) => {
                if let Some(report) = &mut self.report {
                    report.reader.read(chunk);
                }
            }
            Poll::Ready(Some(Err(_)) | None) => {
                if let Some(report) = self.report.take() {
                    report.send();
                }
            }
            Poll::Pending => {}
        }
        next
    }
}

impl<S> Drop for Metered<S> {
    fn drop(&mut self) {
        if let Some(report) = self.report.take() {
            report.send();
        }
    }
}

pub(super) fn streamed(upstream: reqwest::Response, mut report: Report) -> Response {
    let status = upstream.status();
    let content_type = upstream.headers().get(header::CONTENT_TYPE).cloned();
    report.reader = UsageReader::new(content_type.as_ref().is_some_and(|value| {
        value
            .to_str()
            .is_ok_and(|value| value.starts_with("text/event-stream"))
    }));
    let mut response = Response::new(Body::from_stream(Metered {
        upstream: upstream.bytes_stream(),
        report: Some(report),
    }));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        content_type.unwrap_or(HeaderValue::from_static("application/json")),
    );
    response
}

pub(super) fn capture_on_route(bus: crate::engine::event_bus::EventBus) -> RouteCapture {
    Box::new(move |thread_id, task| {
        tokio::spawn(async move {
            let _in_flight = task.in_flight;
            AuxCapture::new(&bus, thread_id, task.purpose)
                .record_usage_detailed(
                    &task.call.model,
                    0,
                    Some(task.call.usage),
                    CallDetail {
                        provider: Some(task.call.provider.into()),
                        duration_ms: Some(task.call.duration_ms),
                        ..CallDetail::default()
                    },
                )
                .await;
        });
    })
}

pub(super) fn router(context: AgentRouteContext, keys: PiSessionKeys) -> Router {
    Router::new()
        .route(
            "/coding-agents/pi/vertex/publishers/google/models/:call",
            post(vertex::call_vertex),
        )
        .route(
            "/coding-agents/pi/anthropic/v1/messages",
            post(dispatch::call_anthropic),
        )
        .route(
            "/coding-agents/pi/openai-responses/responses",
            post(dispatch::call_openai_responses),
        )
        .route(
            "/coding-agents/pi/openai-completions/chat/completions",
            post(dispatch::call_openai_completions),
        )
        .with_state(RouteState { context, keys })
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
