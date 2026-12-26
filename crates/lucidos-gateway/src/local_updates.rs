use crate::{pairing, server::GatewayState};
use axum::{
    extract::{Path, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use lucidos_gateway_releases::release_check;
use tower::ServiceExt;

pub fn router() -> Router<GatewayState> {
    Router::new()
        .route("/latest.json", get(feed))
        .route("/:bundle", get(bundle))
}

fn authorize(req: &Request) -> Result<(), StatusCode> {
    let local = req
        .extensions()
        .get::<pairing::Peer>()
        .is_some_and(|p| !p.public_listener && p.remote.ip().to_canonical().is_loopback());
    if !local
        || pairing::is_forwarded(req.headers())
        || req
            .extensions()
            .get::<lucidos_gateway_base::auth::AuthenticatedLocalProcess>()
            .is_none()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

async fn feed(State(state): State<GatewayState>, req: Request) -> Response {
    if let Err(status) = authorize(&req) {
        return status.into_response();
    }
    let peer = req
        .extensions()
        .get::<pairing::Peer>()
        .expect("authorized peer");
    let scheme = match lucidos_gateway_tls::Connection::of(req.extensions()) {
        lucidos_gateway_tls::Connection::Tls => crate::net_config::SCHEME_HTTPS,
        lucidos_gateway_tls::Connection::Plain
        | lucidos_gateway_tls::Connection::PlainWithHttps { .. }
        | lucidos_gateway_tls::Connection::PlainLoopback => crate::net_config::SCHEME_HTTP,
    };
    let local = std::net::SocketAddr::new(peer.local.ip().to_canonical(), peer.local.port());
    let origin = format!("{scheme}://{local}");
    match state
        .release_check()
        .local_channel_dir()
        .and_then(|dir| release_check::read_feed(&dir, &origin))
    {
        Ok(feed) => Json(feed).into_response(),
        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    }
}

async fn bundle(
    State(state): State<GatewayState>,
    Path(requested): Path<String>,
    req: Request,
) -> Response {
    if let Err(status) = authorize(&req) {
        return status.into_response();
    }
    let path = state.release_check().local_channel_dir().and_then(|dir| {
        let feed = release_check::read_staged(&dir)?;
        let name = release_check::bundle_name(&feed)?;
        if requested != name {
            return Err("bundle is not named by the Local feed".into());
        }
        release_check::stored_bundle(&dir, name)
    });
    match path {
        Ok(path) => match tower_http::services::ServeFile::new(path)
            .oneshot(req)
            .await
        {
            Ok(mut response) => {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    "no-store".parse().expect("static header"),
                );
                response.into_response()
            }
            Err(e) => match e {},
        },
        Err(e) => (StatusCode::NOT_FOUND, e).into_response(),
    }
}

#[cfg(test)]
#[path = "local_updates_tests.rs"]
mod tests;
