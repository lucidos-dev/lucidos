use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};

use crate::server::GatewayState;
use lucidos_gateway_base::engine_hop::{self, Credential, EngineAddress};

const ENGINE_SIGNAL_TIMEOUT: Duration = Duration::from_secs(5);

/// The waits between attempts after a failed signal: about a minute in all,
/// which outlasts an engine restart. Push safety never rests on a signal
/// arriving, because push revalidates the directory before each send.
const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(32),
];

pub enum Delivery {
    Refresh,
    NotifyOnce,
}

pub fn signal_engines(
    state: &GatewayState,
    path: &'static str,
    body: Option<serde_json::Value>,
    what: &'static str,
    delivery: Delivery,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let engines = state.routed_engines();
    let token = state.local_token().to_string();
    let delays: &[Duration] = match delivery {
        Delivery::Refresh => &RETRY_DELAYS,
        Delivery::NotifyOnce => &[],
    };
    handle.spawn(async move {
        let body = body.map(|b| b.to_string());
        futures::future::join_all(
            engines
                .iter()
                .map(|engine| signal_engine(engine, &token, path, body.clone(), what, delays)),
        )
        .await;
    });
}

enum Attempt {
    Taken,
    Refused(String),
    Failed(String),
}

async fn signal_engine(
    engine: &EngineAddress,
    local_token: &str,
    path: &str,
    body: Option<String>,
    what: &str,
    retry_delays: &[Duration],
) {
    let mut delays = retry_delays.iter();
    loop {
        match attempt(engine, local_token, path, body.clone(), what).await {
            Attempt::Taken => return,
            Attempt::Refused(reason) => {
                lucidos_gateway_base::log_legacy!("[Gateway] {reason}");
                return;
            }
            Attempt::Failed(reason) => match delays.next() {
                Some(delay) => tokio::time::sleep(*delay).await,
                None => {
                    lucidos_gateway_base::log_legacy!(
                        "[Gateway] gave up on the {what} signal after {} tries: {reason}",
                        retry_delays.len() + 1
                    );
                    return;
                }
            },
        }
    }
}

async fn attempt(
    engine: &EngineAddress,
    local_token: &str,
    path: &str,
    body: Option<String>,
    what: &str,
) -> Attempt {
    let request = match body {
        Some(json) => Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json)),
        None => Request::post(path).body(Body::empty()),
    };
    let Ok(request) = request else {
        return Attempt::Refused(format!("could not build the {what} signal"));
    };
    let sent = engine_hop::send(engine, request, Credential::Local(local_token));
    match tokio::time::timeout(ENGINE_SIGNAL_TIMEOUT, sent).await {
        Ok(Ok(response)) if response.status().is_success() => Attempt::Taken,
        Ok(Ok(response)) if response.status() == StatusCode::NOT_FOUND => Attempt::Taken,
        Ok(Ok(response)) if response.status().is_client_error() => Attempt::Refused(format!(
            "engine at {engine} refused the {what} signal: HTTP {}",
            response.status().as_u16()
        )),
        Ok(Ok(response)) => Attempt::Failed(format!(
            "engine at {engine} answered HTTP {}",
            response.status().as_u16()
        )),
        Ok(Err(e)) => Attempt::Failed(format!("could not reach the engine at {engine}: {e}")),
        Err(_) => Attempt::Failed(format!("the engine at {engine} did not answer in time")),
    }
}

#[cfg(test)]
#[path = "engine_signal_tests.rs"]
mod tests;
