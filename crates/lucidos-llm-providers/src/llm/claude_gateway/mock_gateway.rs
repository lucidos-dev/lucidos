#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Form, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Json;
use tokio::sync::{watch, Notify};
use tokio::time::Instant;

use super::discovery::{document, NameLookupFailed, DISCOVERY_PATH};
use super::token_endpoint::gateway_client_builder;
use super::GatewayOrigin;
use crate::llm::mock_hold::{aborted_reply, held, Hold, HoldSlot};

#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub path: String,
    pub form: HashMap<String, String>,
    pub user_agent: Option<String>,
    pub authorization: Option<String>,
    pub if_none_match: Option<String>,
}

#[derive(Clone)]
struct ManagedSettingsReply {
    status: StatusCode,
    body: serde_json::Value,
    etag: Option<String>,
}

type Reply = (StatusCode, serde_json::Value);
const TOKEN_PATH: &str = "/oauth/token";
const MESSAGES_PATH: &str = "/v1/messages";

fn unscripted() -> Reply {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        serde_json::json!({"error": "unscripted"}),
    )
}

enum TokenReply {
    Respond(Reply),
    /// Starts a body, then cuts the connection, like a reply lost in transit.
    Disconnect,
}

pub struct ScriptedResolver {
    failures: usize,
    lookups: AtomicUsize,
}

impl ScriptedResolver {
    pub fn new(failures: usize) -> Arc<Self> {
        Arc::new(Self {
            failures,
            lookups: AtomicUsize::new(0),
        })
    }

    pub fn lookups(&self) -> usize {
        self.lookups.load(Ordering::SeqCst)
    }

    pub(crate) fn client(self: &Arc<Self>) -> reqwest::Client {
        gateway_client_builder()
            .no_proxy()
            .dns_resolver(self.clone())
            .build()
            .unwrap()
    }
}

impl reqwest::dns::Resolve for ScriptedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        assert_eq!(name.as_str(), "localhost");
        let fail = self.lookups.fetch_add(1, Ordering::SeqCst) < self.failures;
        Box::pin(async move {
            if fail {
                Err(NameLookupFailed(std::io::Error::other("scripted lookup failure")).into())
            } else {
                let addresses: reqwest::dns::Addrs =
                    Box::new([SocketAddr::from((Ipv4Addr::LOCALHOST, 0))].into_iter());
                Ok(addresses)
            }
        })
    }
}

pub struct ManualClock {
    time: watch::Sender<Instant>,
    pauses: Mutex<Vec<Duration>>,
    paused: Notify,
    advance_on_pause: bool,
}

impl ManualClock {
    pub fn new(advance_on_pause: bool) -> Arc<Self> {
        Arc::new(Self {
            time: watch::Sender::new(Instant::now()),
            pauses: Mutex::default(),
            paused: Notify::new(),
            advance_on_pause,
        })
    }

    pub fn now(&self) -> Instant {
        *self.time.borrow()
    }

    pub fn advance(&self, elapsed: Duration) {
        self.time.send_modify(|now| *now += elapsed);
    }

    pub async fn until(&self, deadline: Instant) {
        self.time
            .subscribe()
            .wait_for(|now| *now >= deadline)
            .await
            .unwrap();
    }

    pub async fn pause(&self, delay: Duration) {
        let resume_at = self.now() + delay;
        self.pauses.lock().unwrap().push(delay);
        self.paused.notify_one();
        if self.advance_on_pause {
            self.advance(delay);
        }
        self.until(resume_at).await;
    }

    pub async fn next_pause(&self) {
        self.paused.notified().await;
    }

    pub fn pauses(&self) -> Vec<Duration> {
        self.pauses.lock().unwrap().clone()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LogsRequest {
    pub body: Vec<u8>,
    pub headers: HeaderMap,
}

impl LogsRequest {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

struct Listing {
    ids: Vec<String>,
    page_size: usize,
    rejected_bearer: Option<String>,
}

pub struct MockGateway {
    pub origin: GatewayOrigin,
    seen: Arc<Mutex<Vec<Seen>>>,
    discovery_reply: Arc<Mutex<Option<(StatusCode, String)>>>,
    token_replies: Arc<Mutex<VecDeque<TokenReply>>>,
    token_hold: HoldSlot,
    discovery_hold: HoldSlot,
    message_replies: Arc<Mutex<VecDeque<Reply>>>,
    server: tokio::task::JoinHandle<()>,
    device_reply: Arc<Mutex<serde_json::Value>>,
    listing: Arc<Mutex<Listing>>,
    managed_settings: Arc<Mutex<ManagedSettingsReply>>,
    logs: Arc<Mutex<Vec<LogsRequest>>>,
    logs_replies: Arc<Mutex<VecDeque<StatusCode>>>,
}

impl MockGateway {
    pub async fn start() -> Self {
        Self::start_at("127.0.0.1").await
    }

    pub async fn start_with_dns() -> Self {
        Self::start_at("localhost").await
    }

    async fn start_at(host: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{host}:{}", listener.local_addr().unwrap().port());
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let discovery_reply: Arc<Mutex<Option<(StatusCode, String)>>> = Arc::default();
        let token_replies: Arc<Mutex<VecDeque<TokenReply>>> = Arc::default();
        let token_hold: HoldSlot = Arc::default();
        let discovery_hold: HoldSlot = Arc::default();
        let message_replies: Arc<Mutex<VecDeque<Reply>>> = Arc::default();
        let device_reply = Arc::new(Mutex::new(serde_json::json!({
            "device_code": "device-code",
            "user_code": "ABCD-EFGH",
            "verification_uri": format!("{origin}/device"),
            "verification_uri_complete": format!("{origin}/device?user_code=ABCD-EFGH"),
            "expires_in": 600,
            "interval": 0,
        })));

        let listing = Arc::new(Mutex::new(Listing {
            ids: Vec::new(),
            page_size: 1000,
            rejected_bearer: None,
        }));

        let record = |seen: &Arc<Mutex<Vec<Seen>>>, path: &str, headers: &HeaderMap, form| {
            let header = |name: &str| {
                headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            };
            seen.lock().unwrap().push(Seen {
                path: path.to_string(),
                form,
                user_agent: header("user-agent"),
                authorization: header("authorization"),
                if_none_match: header("if-none-match"),
            });
        };
        let discovery = {
            let (seen, doc, reply, hold) = (
                seen.clone(),
                document(&origin),
                discovery_reply.clone(),
                discovery_hold.clone(),
            );
            move |headers: HeaderMap| async move {
                record(&seen, DISCOVERY_PATH, &headers, HashMap::new());
                if let Some(hold) = held(&hold) {
                    hold.hold().await;
                }
                match reply.lock().unwrap().clone() {
                    Some((status, body)) => (status, body).into_response(),
                    None => Json(doc).into_response(),
                }
            }
        };
        let device = {
            let (seen, reply) = (seen.clone(), device_reply.clone());
            move |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| async move {
                record(&seen, "/oauth/device_authorization", &headers, form);
                let body = reply.lock().unwrap().clone();
                Json(body)
            }
        };
        // INVARIANT: Like a rotating gateway: a refresh token it rotated out is spent,
        // and presenting it again is `invalid_grant`. A grant that keeps the
        // refresh token leaves it live.
        let spent: Arc<Mutex<HashSet<String>>> = Arc::default();
        let token = {
            let (seen, replies, hold) = (seen.clone(), token_replies.clone(), token_hold.clone());
            move |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| async move {
                record(&seen, TOKEN_PATH, &headers, form.clone());
                let presented = (form.get("grant_type").map(String::as_str)
                    == Some("refresh_token"))
                .then(|| form.get("refresh_token").cloned().unwrap_or_default());
                let reply = if presented
                    .as_ref()
                    .is_some_and(|token| spent.lock().unwrap().contains(token))
                {
                    TokenReply::Respond((
                        StatusCode::BAD_REQUEST,
                        serde_json::json!({"error": "invalid_grant"}),
                    ))
                } else {
                    let reply = replies
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or_else(|| TokenReply::Respond(unscripted()));
                    if let (Some(presented), TokenReply::Respond((status, body))) =
                        (&presented, &reply)
                    {
                        let rotated = body["refresh_token"]
                            .as_str()
                            .is_some_and(|issued| !issued.is_empty() && issued != presented);
                        if status.is_success() && rotated {
                            spent.lock().unwrap().insert(presented.clone());
                        }
                    }
                    reply
                };
                if let Some(hold) = held(&hold) {
                    hold.hold().await;
                }
                match reply {
                    TokenReply::Respond((status, body)) => (status, Json(body)).into_response(),
                    TokenReply::Disconnect => aborted_reply(),
                }
            }
        };
        let messages = {
            let (seen, replies) = (seen.clone(), message_replies.clone());
            move |headers: HeaderMap, _body: axum::body::Bytes| async move {
                record(&seen, MESSAGES_PATH, &headers, HashMap::new());
                let (status, body) = replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(unscripted);
                (status, Json(body))
            }
        };
        let revoke = {
            let seen = seen.clone();
            move |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| async move {
                record(&seen, "/oauth/revoke", &headers, form);
                StatusCode::OK
            }
        };
        let managed_settings = Arc::new(Mutex::new(ManagedSettingsReply {
            status: StatusCode::NOT_FOUND,
            body: serde_json::json!({}),
            etag: None,
        }));
        let managed = {
            let (seen, reply) = (seen.clone(), managed_settings.clone());
            move |headers: HeaderMap| async move {
                record(&seen, "/managed/settings", &headers, HashMap::new());
                let reply = reply.lock().unwrap().clone();
                let if_none_match = headers.get("if-none-match").and_then(|v| v.to_str().ok());
                if reply.etag.is_some() && reply.etag.as_deref() == if_none_match {
                    return StatusCode::NOT_MODIFIED.into_response();
                }
                let mut response = (reply.status, Json(reply.body)).into_response();
                if let Some(etag) = reply.etag {
                    response.headers_mut().insert("etag", etag.parse().unwrap());
                }
                response
            }
        };
        let logs: Arc<Mutex<Vec<LogsRequest>>> = Arc::default();
        let logs_replies: Arc<Mutex<VecDeque<StatusCode>>> = Arc::default();
        let export = {
            let (received, replies) = (logs.clone(), logs_replies.clone());
            move |headers: HeaderMap, body: axum::body::Bytes| async move {
                received.lock().unwrap().push(LogsRequest {
                    body: body.to_vec(),
                    headers,
                });
                replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or(StatusCode::OK)
            }
        };
        let models = {
            let (seen, listing) = (seen.clone(), listing.clone());
            move |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                record(&seen, "/v1/models", &headers, query.clone());
                let listing = listing.lock().unwrap();
                let bearer = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "));
                if bearer.is_some() && bearer == listing.rejected_bearer.as_deref() {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                let start = query
                    .get("after_id")
                    .and_then(|after| listing.ids.iter().position(|id| id == after))
                    .map_or(0, |at| at + 1);
                let page: Vec<&String> = listing
                    .ids
                    .iter()
                    .skip(start)
                    .take(listing.page_size)
                    .collect();
                Json(serde_json::json!({
                    "data": page.iter().map(|id| serde_json::json!({"type": "model", "id": id})).collect::<Vec<_>>(),
                    "has_more": start + page.len() < listing.ids.len(),
                    "first_id": page.first(),
                    "last_id": page.last(),
                }))
                .into_response()
            }
        };
        let app = axum::Router::new()
            .route(DISCOVERY_PATH, get(discovery))
            .route(MESSAGES_PATH, post(messages))
            .route("/oauth/device_authorization", post(device))
            .route(TOKEN_PATH, post(token))
            .route("/oauth/revoke", post(revoke))
            .route("/managed/settings", get(managed))
            .route("/v1/logs", post(export))
            .route("/v1/models", get(models));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Self {
            origin: GatewayOrigin::parse(&origin).unwrap(),
            seen,
            discovery_reply,
            token_replies,
            token_hold,
            discovery_hold,
            message_replies,
            server,
            device_reply,
            listing,
            managed_settings,
            logs,
            logs_replies,
        }
    }

    pub(crate) fn logs_requests(&self) -> Vec<LogsRequest> {
        self.logs.lock().unwrap().clone()
    }

    pub(crate) fn reply_to_logs(&self, status: StatusCode) {
        self.logs_replies.lock().unwrap().push_back(status);
    }

    pub(crate) fn serve_managed_settings(
        &self,
        status: StatusCode,
        body: serde_json::Value,
        etag: Option<&str>,
    ) {
        *self.managed_settings.lock().unwrap() = ManagedSettingsReply {
            status,
            body,
            etag: etag.map(str::to_string),
        };
    }

    pub(crate) fn list_models(&self, ids: &[&str], page_size: usize) {
        let mut listing = self.listing.lock().unwrap();
        listing.ids = ids.iter().map(|id| id.to_string()).collect();
        listing.page_size = page_size;
    }

    pub(crate) fn reject_listing_for(&self, bearer: &str) {
        self.listing.lock().unwrap().rejected_bearer = Some(bearer.to_string());
    }

    pub(super) fn reply_to_discovery(&self, status: StatusCode, body: String) {
        *self.discovery_reply.lock().unwrap() = Some((status, body));
    }

    pub fn discovery_gets(&self) -> usize {
        self.request_count(DISCOVERY_PATH)
    }

    pub fn reply_to_messages(&self, status: StatusCode, body: serde_json::Value) {
        self.message_replies
            .lock()
            .unwrap()
            .push_back((status, body));
    }

    pub fn model_posts(&self) -> usize {
        self.request_count(MESSAGES_PATH)
    }

    fn request_count(&self, path: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.path == path)
            .count()
    }

    pub fn reply_to_token(&self, status: StatusCode, body: serde_json::Value) {
        self.token_replies
            .lock()
            .unwrap()
            .push_back(TokenReply::Respond((status, body)));
    }

    /// The next token request is acted on, then its reply is cut mid-body.
    pub fn disconnect_after_token_post(&self) {
        self.token_replies
            .lock()
            .unwrap()
            .push_back(TokenReply::Disconnect);
    }

    /// Holds every token request after acting on it, until released.
    pub(crate) fn hold_token_replies(&self) -> Hold {
        let hold = Hold::new();
        *self.token_hold.lock().unwrap() = Some(hold.clone());
        hold
    }

    /// Holds every discovery request until released.
    pub(crate) fn hold_discovery(&self) -> Hold {
        let hold = Hold::new();
        *self.discovery_hold.lock().unwrap() = Some(hold.clone());
        hold
    }

    pub fn refuse_token(&self, error: &str) {
        self.reply_to_token(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": error }),
        );
    }

    pub fn set_device_field(&self, field: &str, value: serde_json::Value) {
        self.device_reply.lock().unwrap()[field] = value;
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub(crate) fn paths(&self) -> Vec<String> {
        self.seen().into_iter().map(|s| s.path).collect()
    }

    pub fn token_forms(&self) -> Vec<HashMap<String, String>> {
        self.seen()
            .into_iter()
            .filter(|s| s.path == TOKEN_PATH)
            .map(|s| s.form)
            .collect()
    }
}

impl Drop for MockGateway {
    fn drop(&mut self) {
        self.server.abort();
    }
}
