use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

pub fn browser_request_allowed(headers: &HeaderMap) -> bool {
    let sec_fetch_site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(str::to_ascii_lowercase);
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok());

    if let Some(site) = sec_fetch_site.as_deref() {
        return matches!(site, "same-origin" | "none");
    }

    let Some(origin) = origin else {
        return true;
    };
    let Some(host) = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    origin_authority_matches_host(origin, host)
}

pub fn origin_authority_matches_host(origin: &str, host: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    let Some(origin_host) = url.host_str() else {
        return false;
    };
    let origin_port = url.port_or_known_default();
    let origin_authority = match origin_port {
        Some(port) => format!("{origin_host}:{port}"),
        None => origin_host.to_string(),
    };
    let host = host.trim();
    if origin_authority.eq_ignore_ascii_case(host) {
        return true;
    }
    url.scheme() == "https" && url.port().is_none() && origin_host.eq_ignore_ascii_case(host)
}

pub fn is_public_app_asset(path: &str) -> bool {
    let path = path.strip_prefix("/api/v1").unwrap_or(path);
    matches!(
        path,
        "/sdk.js" | "/sdk-prefs.js" | "/sdk-iframe.css" | "/sdk-iframe-audio.js"
    ) || path.starts_with("/fonts/")
}

/// INVARIANT: Refuse a browser request that came from another origin.
///
/// Layered over the whole `/api/v1` surface, so it runs before routing, and
/// before any handler resolves a credential or touches the database.
pub async fn enforce(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if is_public_app_asset(req.uri().path()) || browser_request_allowed(req.headers()) {
        return next.run(req).await;
    }
    crate::log_legacy!(
        "[API] refused a cross-origin browser request to {} (sec-fetch-site: {:?}, origin: {:?})",
        req.uri().path(),
        req.headers().get("sec-fetch-site"),
        req.headers().get(axum::http::header::ORIGIN),
    );
    (
        StatusCode::FORBIDDEN,
        "cross-origin browser requests are not allowed",
    )
        .into_response()
}
