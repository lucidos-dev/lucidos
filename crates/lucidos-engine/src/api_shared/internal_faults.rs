use crate::internal_faults::FaultKind;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};

/// INVARIANT: In-process only: upstream headers cannot forge or remove this marker.
#[derive(Clone, Copy)]
pub struct ExternalFailure;

pub fn external(mut response: Response) -> Response {
    response.extensions_mut().insert(ExternalFailure);
    response
}

pub fn is_own_fault(response: &Response) -> bool {
    response.status() == axum::http::StatusCode::INTERNAL_SERVER_ERROR
        && response.extensions().get::<ExternalFailure>().is_none()
}

pub async fn observe(
    State(inbox): State<lucidos_diagnostic_log::fault::Inbox>,
    request: Request,
    next: Next,
) -> Response {
    let response = next.run(request).await;
    if is_own_fault(&response) {
        // INVARIANT: Durably queue first: a DB error may be what produced this response.
        if let Err(e) = inbox.record(FaultKind::Own5xx) {
            crate::log_legacy!("[InternalFault] could not queue own-5xx: {}", e);
        }
    }
    response
}
