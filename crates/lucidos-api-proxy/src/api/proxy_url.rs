use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::Deserialize;

use crate::api::proxy::{
    browser_proxy_request_allowed, build_target_url, dispatch_scoped,
    forbidden_cross_origin_proxy_response, plaintext_to_a_public_host, redirect_path_within_base,
    Attempt, ScopeContext, ScopedPipeline, MAX_PROXY_REQUEST_BYTES,
};
use crate::api::proxy_cost::{cost_owner, prepare_request, record_model_call};
use crate::api::proxy_oauth_layer::{DbOAuthTokenSource, OAuthLayer};
use crate::api::proxy_static_layers::StaticHeaderLayer;
use crate::api::AppState;
use crate::core::oauth::UrlAccount;
use crate::core::{auth_header_value, credential_for_url, Credential};
use crate::engine::http_model_usage::{model_host_provider, Upstream};
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::proxy_auth_layer::{AuthLayer, ScopeBinding};

#[derive(Deserialize)]
pub(super) struct ProxyUrlQuery {
    url: String,
    oauth_provider: Option<String>,
}

#[derive(Debug)]
pub(crate) struct UrlTarget {
    pub base_url: String,
    pub path: String,
    pub query: Option<String>,
    pub credential: Option<Credential>,
    pub oauth_provider: Option<String>,
    pub label: String,
    model_provider: Option<BillingProvider>,
}

fn bad_request(message: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, message)
}

pub(crate) async fn resolve_url_target(
    pool: &sqlx::PgPool,
    url: &str,
    oauth_provider: Option<&str>,
) -> Result<UrlTarget, (StatusCode, String)> {
    let parsed = reqwest::Url::parse(url.trim())
        .map_err(|_| bad_request(format!("url must be an absolute http(s) URL, got '{url}'")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(bad_request(format!(
            "url must be an absolute http(s) URL, got '{url}'"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad_request(
            "url may not carry a user name or password. The proxy adds the credential".into(),
        ));
    }
    if plaintext_to_a_public_host(parsed.as_str()) {
        return Err(bad_request(format!(
            "the proxy will not send a credential over plain http to {}. Use https",
            parsed.origin().ascii_serialization()
        )));
    }
    let label = parsed.host_str().unwrap_or_default().to_string();
    let found = credential_for_url(pool, parsed.as_str(), oauth_provider)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot look up the credentials for {label}: {e}"),
            )
        })?;
    let oauth_provider = match found.oauth {
        UrlAccount::Uncovered => None,
        UrlAccount::Account(provider) => Some(provider),
        UrlAccount::Refused(refusal) => return Err(bad_request(refusal)),
    };
    let credential = found.stored.filter(|cred| {
        oauth_provider.is_none() || !cred.auth_header.eq_ignore_ascii_case("authorization")
    });
    let base_url = match (&credential, &oauth_provider) {
        (Some(cred), _) => {
            crate::core::credentials::covering_scope_member(&cred.base_urls, parsed.as_str())
                .ok_or_else(|| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!(
                            "credential '{}' matched {label} with no covering scope",
                            cred.service_name
                        ),
                    )
                })?
                .to_string()
        }
        (None, Some(_)) => parsed.origin().ascii_serialization(),
        (None, None) => {
            return Err((
                StatusCode::NOT_FOUND,
                format!(
                    "no stored credential or connected account covers {}. \
                     Ask the owner to add one, or call a public URL directly",
                    parsed.origin().ascii_serialization()
                ),
            ));
        }
    };
    let path = redirect_path_within_base(&base_url, parsed.path()).ok_or_else(|| {
        bad_request(format!(
            "url path '{}' leaves the credential's base URL {base_url}",
            parsed.path()
        ))
    })?;
    Ok(UrlTarget {
        base_url,
        path,
        query: parsed.query().map(str::to_string),
        model_provider: model_host_provider(&parsed),
        credential,
        oauth_provider,
        label,
    })
}

async fn layers_for(
    pool: &sqlx::PgPool,
    target: &UrlTarget,
) -> Result<Vec<Arc<dyn AuthLayer>>, (StatusCode, String)> {
    let mut layers: Vec<Arc<dyn AuthLayer>> = Vec::new();
    if let Some(cred) = &target.credential {
        let secret = cred
            .secret(pool)
            .await
            .map_err(|reason| (StatusCode::BAD_GATEWAY, reason))?;
        let layer = StaticHeaderLayer::api_key(
            "credential".into(),
            &cred.auth_header,
            auth_header_value(cred.auth_type, secret),
            ScopeBinding::StoredCredential(cred.service_name.clone()),
        )
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
        layers.push(Arc::new(layer));
    }
    if let Some(provider) = &target.oauth_provider {
        layers.push(Arc::new(OAuthLayer::new(
            "oauth".into(),
            provider.clone(),
            Box::new(DbOAuthTokenSource::new(pool.clone())),
        )));
    }
    Ok(layers)
}

pub(crate) async fn dispatch_url(
    ctx: &ScopeContext<'_>,
    url: &str,
    oauth_provider: Option<&str>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
    attempt: &Attempt,
) -> Result<Response, (StatusCode, String)> {
    let target = resolve_url_target(ctx.pool, url, oauth_provider).await?;
    dispatch_url_target(ctx, target, method, headers, body, attempt).await
}

async fn dispatch_url_target(
    ctx: &ScopeContext<'_>,
    target: UrlTarget,
    method: Method,
    mut headers: HeaderMap,
    body: Bytes,
    attempt: &Attempt,
) -> Result<Response, (StatusCode, String)> {
    let layers = layers_for(ctx.pool, &target).await?;
    let scoped = ScopedPipeline::bind(ctx, &target.label, target.base_url.clone(), layers, false)
        .await?
        .with_attempt(attempt.clone());
    let timeout = crate::api::proxy_timeout::resolve(ctx.pool, None).await?;
    let owner = cost_owner(&headers);
    let upstream = target.model_provider.map(Upstream::Direct);
    prepare_request(upstream, &mut headers);
    let model_url = target.model_provider.and_then(|_| {
        reqwest::Url::parse(&build_target_url(&target.base_url, &target.path, None)).ok()
    });
    let response = dispatch_scoped(
        &target.label,
        &scoped,
        timeout,
        method,
        target.path,
        target.query,
        headers,
        body.clone(),
    )
    .await?;
    Ok(record_model_call(
        ctx.event_bus,
        owner,
        upstream,
        model_url.as_ref().map_or("", reqwest::Url::path),
        &body,
        response,
    )
    .await)
}

pub(super) async fn proxy_url_handler(
    State(state): State<AppState>,
    Query(query): Query<ProxyUrlQuery>,
    req: axum::extract::Request,
) -> Response {
    proxy_url_inner(state, query, req, &Attempt::Retrying).await
}

/// INVARIANT: Takes the query as a `Result`, so a malformed one still gets
/// the outcome header: nothing was sent.
pub(super) async fn proxy_url_single_attempt_handler(
    State(state): State<AppState>,
    query: Result<Query<ProxyUrlQuery>, axum::extract::rejection::QueryRejection>,
    req: axum::extract::Request,
) -> Response {
    let attempt = Attempt::single();
    let response = match query {
        Ok(Query(query)) => proxy_url_inner(state, query, req, &attempt).await,
        Err(rejection) => rejection.into_response(),
    };
    attempt.stamp(response)
}

async fn proxy_url_inner(
    state: AppState,
    query: ProxyUrlQuery,
    req: axum::extract::Request,
    attempt: &Attempt,
) -> Response {
    if !browser_proxy_request_allowed(req.headers()) {
        return forbidden_cross_origin_proxy_response();
    }
    let method = req.method().clone();
    let headers = req.headers().clone();
    let body = match axum::body::to_bytes(req.into_body(), MAX_PROXY_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::BAD_REQUEST, "failed to read request body").into_response(),
    };
    let ctx = ScopeContext::from_engine(&state.engine);
    match dispatch_url(
        &ctx,
        &query.url,
        query.oauth_provider.as_deref(),
        method,
        headers,
        body,
        attempt,
    )
    .await
    {
        Ok(resp) => resp,
        Err((status, msg)) => (status, msg).into_response(),
    }
}

#[cfg(test)]
#[path = "proxy_url_tests.rs"]
mod tests;
