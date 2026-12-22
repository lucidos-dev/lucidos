//! Vertex wire-family Pi model route (`/coding-agents/pi/vertex/publishers/google/models/:call`).

use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
};

use super::dispatch::send_upstream;
use super::RouteState;
use super::{authorize, capture_on_route, refusal, streamed, Refusal, Report, UPSTREAM};
use crate::llm::model_registry::ModelRegistry;
use crate::llm::vertex_auth::{self, TokenCache};
use crate::llm::vertex_defaults as vertex;
use crate::llm::ProviderKind;
use crate::models::{allowed_row, matches_model};

/// The methods pi calls on a Vertex model: its stream, and one whole answer.
const METHODS: [&str; 2] = ["streamGenerateContent", vertex::GENERATE_CONTENT];

pub(super) struct VertexTarget<'a> {
    pub(super) approved: Option<ProviderKind>,
    pub(super) registry: &'a ModelRegistry,
    pub(super) project: &'a str,
    pub(super) location: &'a str,
    pub(super) pinned_model: Option<&'a str>,
}

/// The model `call` names, and the Vertex URL for it. `call` is
/// `<model>:<method>` as pi wrote it.
pub(super) fn upstream_url<'c>(
    target: &VertexTarget<'_>,
    call: &'c str,
    query: Option<&str>,
) -> Result<(&'c str, String), Refusal> {
    let Some((model, method)) = call.split_once(':') else {
        return Err(refusal(StatusCode::BAD_REQUEST, "The call names no method"));
    };
    if !METHODS.contains(&method) {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            format!("Pi may not call `{method}`"),
        ));
    }
    let Some(row) = allowed_row(target.registry, model, target.pinned_model) else {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            format!("Pi does not offer model '{model}'"),
        ));
    };
    let Some(route) = row.routes.iter().find(|r| {
        r.provider == ProviderKind::Vertex
            && target
                .approved
                .or(row.preferred)
                .is_none_or(|p| p == r.provider)
            && matches_model(&row, model, r.provider, &r.wire_id)
    }) else {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            format!("Vertex does not serve model '{model}'"),
        ));
    };
    if !route.wire_id.starts_with("gemini-") {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            format!("Vertex Google endpoint does not serve model '{model}'"),
        ));
    }
    if target.project.is_empty() {
        return Err(refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "Vertex is not set up in this workspace: no Google Cloud project",
        ));
    }
    let url = vertex::google_model_url(target.project, target.location, &route.wire_id, method);
    let url = match query.filter(|query| !query.is_empty()) {
        Some(query) => format!("{url}?{query}"),
        None => url,
    };
    Ok((model, url))
}

/// Send `body` to `url` under `token`, and stream the answer back as it comes.
pub(super) async fn forward(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    body: Bytes,
) -> Result<reqwest::Response, Refusal> {
    send_upstream(
        ProviderKind::Vertex,
        client
            .post(url)
            .bearer_auth(token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body),
    )
    .await
}

pub(super) async fn access_token(cache: &TokenCache) -> Result<String, Refusal> {
    vertex_auth::get_cached_access_token(cache)
        .await
        .map_err(|e| {
            crate::log_legacy!("[Pi] the model route has no Google credential: {}", e);
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "Vertex is not set up in this workspace: no usable Google credential",
            )
        })
}

pub(super) async fn call_vertex(
    State(state): State<RouteState>,
    Path(call): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let engine = &state.engine;
    let admitted = authorize(&state.keys, &headers)?;
    let location = vertex::read_location(engine.vertex_location());
    let target = VertexTarget {
        approved: admitted.approved_route_provider(),
        registry: engine.model_registry(),
        project: engine.vertex_project_id().trim(),
        location: &location,
        pinned_model: admitted.pinned_model(),
    };
    let (model, url) = upstream_url(&target, &call, query.as_deref())?;
    if let Err(message) = admitted
        .verify_approved_billing(model, crate::llm::billing_provider::BillingProvider::Vertex)
    {
        return Err(refusal(StatusCode::CONFLICT, message));
    }
    let report = Report::new(
        admitted,
        model.to_string(),
        ProviderKind::Vertex.into(),
        capture_on_route(engine.event_bus.clone()),
    );
    let cache = engine
        .vertex_token_cache()
        .unwrap_or_else(|| state.vertex_fallback_cache.clone());

    let mut refreshed = false;
    loop {
        let token = access_token(&cache).await?;
        let upstream = forward(&UPSTREAM, &url, &token, body.clone()).await?;
        // INVARIANT: Google can end a cached token early. One fresh token is tried, and
        // a second refusal goes back to pi as it came.
        if upstream.status() == StatusCode::UNAUTHORIZED && !refreshed {
            refreshed = true;
            if let Ok(mut cached) = cache.lock() {
                *cached = None;
            }
            continue;
        }
        return Ok(streamed(upstream, report));
    }
}
