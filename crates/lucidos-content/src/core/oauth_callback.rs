//! How an authorization's callback reaches the flow that started it.
//!
//! Two delivery paths end in one step, [`super::oauth::parse_callback_query`]:
//!
//! - **Under a gateway**, the gateway owns the loopback callback port. It routes
//!   each callback by the prefix in `state` and forwards it to
//!   `GET /api/v1/internal/oauth/callback`, which calls [`deliver_callback`].
//! - **With no gateway** (`LUCIDOS_NO_GATEWAY`), the engine binds the port itself
//!   for each flow (`oauth::CallbackListener`, ADR 0068).
//!
//! Plan: `docs/plans/2026-11-05-gateway-owned-oauth-callback.md`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use axum::http::{HeaderMap, HeaderName, Method};

use super::oauth::{
    callback_page, parse_callback_query, query_param, CallbackPageState, PageReply, ReceivedGrant,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub use lucidos_gateway_constants::OAUTH_STATE_PREFIX_SEPARATOR as STATE_PREFIX_SEPARATOR;
use lucidos_gateway_constants::{HEADER_LOCAL_BROWSER, OAUTH_WEB_CALLBACK_PATH};

/// Where the browser that will finish an authorization reached Lucidos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserContext {
    /// The outside prefix its requests arrive under: `/dev/` through its own
    /// gateway, `/dev@cloud/` through a remote one. The catching gateway routes
    /// the callback by it.
    pub prefix: String,
    /// Whether it runs on the machine of the gateway it reached, which the
    /// gateway stamps. Only such a browser can follow a loopback redirect.
    pub local: bool,
    pub origin: BrowserOrigin,
}

/// A browser's own origin, or why this engine does not know it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserOrigin {
    /// `scheme://host[:port]`, vouched for by the gateway the browser reached.
    Known(String),
    /// The device has sent nothing that would carry one yet.
    NotSeen,
    /// A request that should carry an origin arrived with none a gateway
    /// vouched for. A gateway on its path is too old to pass it on.
    NotConfirmed,
    /// This engine cannot verify its gateway's stamps.
    NoSharedKey,
}

impl BrowserOrigin {
    /// This request's origin, joined with what the device showed before.
    fn after(self, earlier: Option<&Self>) -> Self {
        match (earlier, self) {
            (_, known @ Self::Known(_)) => known,
            (Some(known @ Self::Known(_)), _) => known.clone(),
            (Some(Self::NotConfirmed), Self::NotSeen) => Self::NotConfirmed,
            (_, unknown) => unknown,
        }
    }
}

/// What the gateway's stamps prove about one request. The API layer verifies
/// them, because it holds the stamp key.
#[derive(Clone, Copy, Debug, Default)]
pub struct GatewayProof<'a> {
    pub device: bool,
    pub origin: Option<&'a str>,
}

impl BrowserContext {
    /// The context a request carries, or `None` when no gateway proxied it.
    pub fn of_request(
        method: &Method,
        headers: &HeaderMap,
        proof: GatewayProof<'_>,
    ) -> Option<Self> {
        if !crate::core::base_path::arrived_through_gateway_proxy(headers) {
            return None;
        }
        let origin = proof
            .origin
            .or_else(|| raw_same_origin(headers))
            .and_then(web_origin);
        let origin = match origin {
            Some(origin) => BrowserOrigin::Known(origin),
            None if !proof.device => BrowserOrigin::NoSharedKey,
            None if matches!(*method, Method::GET | Method::HEAD) => BrowserOrigin::NotSeen,
            None => BrowserOrigin::NotConfirmed,
        };
        Some(Self {
            prefix: crate::core::base_path::forwarded_prefix(headers),
            local: headers
                .get(HEADER_LOCAL_BROWSER)
                .is_some_and(|v| v.as_bytes() == b"1"),
            origin,
        })
    }

    /// A browser on this machine, at this engine's own workspace.
    pub fn on_this_machine() -> Self {
        Self::at_own_workspace(true)
    }

    fn at_own_workspace(local: bool) -> Self {
        Self {
            prefix: crate::core::base_path::workspace_id()
                .map_or_else(|| "/".to_string(), |slug| format!("/{slug}/")),
            local,
            origin: BrowserOrigin::NotSeen,
        }
    }
}

/// The *web redirect URI* on a browser's `origin`.
pub fn web_redirect_uri(origin: &str) -> String {
    format!("{origin}{OAUTH_WEB_CALLBACK_PATH}")
}

/// The raw `Origin` a gateway passed on from its own https page.
///
/// INVARIANT: only for a gateway older than the origin stamp, or an engine with
/// no stamp key (docs/temporary-measures.md, "Raw browser origin"). A gateway
/// drops `Origin` from every relayed request, so this never names a relayed one.
fn raw_same_origin(headers: &HeaderMap) -> Option<&str> {
    let only = |name: HeaderName| {
        let mut values = headers.get_all(name).iter();
        let value = values.next()?.to_str().ok()?;
        values.next().is_none().then_some(value)
    };
    (only(HeaderName::from_static("sec-fetch-site")) == Some("same-origin"))
        .then(|| only(axum::http::header::ORIGIN))?
}

/// An `Origin` value as `scheme://host[:port]`. `None` for `null` and anything
/// that is not http or https.
fn web_origin(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value.trim()).ok()?;
    matches!(url.scheme(), "http" | "https")
        .then(|| url.origin().ascii_serialization())
        .filter(|origin| origin != "null")
}

/// The last [`BrowserContext`] each device presented, by device id.
///
/// A cache: an agent-started flow has no request of its own, so it reads the
/// entry for the device the authorization page goes to. An engine restart
/// empties it, and the device's next request fills it again.
static BROWSERS: LazyLock<Mutex<HashMap<String, BrowserContext>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Remember how `device_id` reached this engine, and answer what is now known.
///
/// A request without an origin keeps the one the device last sent, since a
/// browser sends one only on some requests.
pub fn note_browser(device_id: &str, mut browser: BrowserContext) -> BrowserContext {
    let mut browsers = BROWSERS.lock().unwrap_or_else(|e| e.into_inner());
    let known = browsers.get(device_id);
    browser.origin = browser.origin.after(known.map(|b| &b.origin));
    if known != Some(&browser) {
        browsers.insert(device_id.to_string(), browser.clone());
    }
    browser
}

/// How `device_id` last reached this engine, if it has since the engine began.
pub fn browser_for_device(device_id: &str) -> Option<BrowserContext> {
    BROWSERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device_id)
        .cloned()
}

fn last_seen_browser(device_id: &str) -> BrowserContext {
    browser_for_device(device_id).unwrap_or_else(|| BrowserContext::at_own_workspace(false))
}

/// How a flow's callback will arrive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallbackRoute {
    /// No gateway: this engine binds the loopback port for the flow.
    OwnListener,
    /// A gateway owns the port and forwards the callback, routed by `state`.
    Gateway(BrowserContext),
}

impl CallbackRoute {
    /// The route for a flow whose page opens in `browser`.
    ///
    /// A gateway-spawned engine never binds the port. With no known browser it
    /// falls back to its own workspace prefix and a local browser, which is
    /// right for a browser on this machine.
    pub fn for_browser(browser: Option<BrowserContext>) -> Self {
        Self::select(crate::core::base_path::gateway_port().is_some(), browser)
    }

    /// The route for a flow whose page opens on `device_id`.
    ///
    /// INVARIANT: a named device this engine has not heard from is never taken
    /// for a local one. A phone would get a loopback redirect it cannot follow.
    pub fn for_device(device_id: Option<&str>) -> Self {
        Self::for_browser(device_id.map(last_seen_browser))
    }

    fn select(under_gateway: bool, browser: Option<BrowserContext>) -> Self {
        if !under_gateway {
            return Self::OwnListener;
        }
        Self::Gateway(browser.unwrap_or_else(BrowserContext::on_this_machine))
    }

    /// The `state` an authorization request carries for `nonce`.
    pub fn state_for(&self, nonce: &str) -> String {
        match self {
            Self::OwnListener => nonce.to_string(),
            Self::Gateway(browser) => format!("{}{STATE_PREFIX_SEPARATOR}{nonce}", browser.prefix),
        }
    }
}

/// A gateway-mode flow's open slot, keyed by its full `state`.
struct PendingEntry {
    provider: String,
    deliver: tokio::sync::oneshot::Sender<Result<ReceivedGrant, BoxError>>,
}

static PENDING: LazyLock<Mutex<HashMap<String, PendingEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn pending() -> std::sync::MutexGuard<'static, HashMap<String, PendingEntry>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A flow waiting for the gateway to deliver its callback.
///
/// Dropping it closes the slot, so a timed-out or aborted flow can never be
/// delivered to afterwards.
pub struct PendingCallback {
    state: String,
    received: tokio::sync::oneshot::Receiver<Result<ReceivedGrant, BoxError>>,
}

impl PendingCallback {
    /// Open the slot for `state` before the authorization URL leaves the engine.
    pub fn open(state: &str, provider: &str) -> Self {
        let (deliver, received) = tokio::sync::oneshot::channel();
        pending().insert(
            state.to_string(),
            PendingEntry {
                provider: provider.to_string(),
                deliver,
            },
        );
        Self {
            state: state.to_string(),
            received,
        }
    }

    /// The grant with the reply that settles its page, or the provider's
    /// reason for refusing.
    pub async fn received(mut self) -> Result<ReceivedGrant, BoxError> {
        (&mut self.received)
            .await
            .unwrap_or_else(|_| Err("the OAuth callback slot closed without a result".into()))
    }
}

impl Drop for PendingCallback {
    fn drop(&mut self) {
        pending().remove(&self.state);
    }
}

/// What the gateway's forwarded callback did here.
#[derive(Debug)]
pub enum CallbackDelivery {
    /// A flow of this engine's owned the `state`. `state` is how far the flow
    /// got when the page was written.
    Accepted {
        state: CallbackPageState,
        page: String,
    },
    /// No open flow here owns this `state`. The gateway may try a peer.
    Unclaimed { page: String },
}

/// Hand a forwarded callback query to the flow that owns its `state`.
///
/// The full `state` must match an open slot: a forged, replayed or re-routed
/// value finds none and is refused. Delivery closes the slot. A callback that
/// granted access then waits, bounded, for the flow to store the account, so
/// the page can say what happened. A refusal is answered at once.
pub async fn deliver_callback(query: &str) -> CallbackDelivery {
    let entry = query_param(query, "state", false).and_then(|state| pending().remove(&state));
    let Some(entry) = entry else {
        return CallbackDelivery::Unclaimed {
            page: callback_page("", CallbackPageState::Refused),
        };
    };
    let flow_ended = || {
        crate::log_legacy!(
            "[OAuth] A {} callback arrived as its flow ended",
            entry.provider
        );
    };
    // A failed send hands the grant back, its reply included. It is dropped
    // here, so the page never waits on a reply that no flow holds.
    let state = match parse_callback_query(query) {
        Ok(grant) => {
            let (reply, settled) = PageReply::pair();
            match entry.deliver.send(Ok(ReceivedGrant { grant, reply })) {
                Ok(()) => settled.state().await,
                Err(_) => {
                    flow_ended();
                    CallbackPageState::Failed
                }
            }
        }
        Err(refusal) => {
            if entry.deliver.send(Err(refusal)).is_err() {
                flow_ended();
            }
            CallbackPageState::Refused
        }
    };
    CallbackDelivery::Accepted {
        page: callback_page(&entry.provider, state),
        state,
    }
}

#[cfg(test)]
#[path = "oauth_callback_tests.rs"]
mod tests;
