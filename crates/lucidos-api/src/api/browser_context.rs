use axum::extract::Request;
use axum::http::header::HOST;
use axum::middleware::Next;
use axum::response::Response;

use super::{gateway_stamp, local_auth};
use crate::core::base_path::arrived_through_gateway_proxy;
use crate::core::oauth_callback::{note_browser, BrowserContext, GatewayProof};

/// Record how a device's browser reached this engine, and hand the handler the
/// same [`BrowserContext`] as a request extension.
pub(super) async fn note(mut request: Request, next: Next) -> Response {
    request.extensions_mut().remove::<BrowserContext>();
    if let Some(browser) = observe(&request) {
        request.extensions_mut().insert(browser);
    }
    next.run(request).await
}

fn observe(request: &Request) -> Option<BrowserContext> {
    let headers = request.headers();
    let device = headers
        .get(crate::core::subprocess_origin::HEADER_DEVICE_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|d| !d.is_empty());
    let browser = if arrived_through_gateway_proxy(headers) {
        let proof = device.map_or_else(GatewayProof::default, |device| GatewayProof {
            device: gateway_stamp::device_is_stamped(headers, device),
            origin: gateway_stamp::browser_origin(headers, device),
        });
        BrowserContext::of_request(request.method(), headers, proof)?
    } else {
        device?;
        on_this_engines_own_port(request).then(BrowserContext::on_this_machine)?
    };
    Some(match device {
        Some(device) => note_browser(device, browser),
        None => browser,
    })
}

/// A page this engine served itself. A CLI call sends no fetch metadata.
fn on_this_engines_own_port(request: &Request) -> bool {
    let read = |name| request.headers().get(name).and_then(|v| v.to_str().ok());
    read("sec-fetch-site") == Some("same-origin")
        && read(HOST.as_str()).is_some_and(local_auth::is_loopback_authority)
}

#[cfg(test)]
#[path = "browser_context_tests.rs"]
mod tests;
