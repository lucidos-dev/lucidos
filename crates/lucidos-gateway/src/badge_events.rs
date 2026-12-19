use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::stream::{self, Stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::gateway_protocol::GATEWAY_API_PREFIX;
use crate::remote_gateways::RemoteGateway;
use crate::server::GatewayState;

pub const BADGE_EVENTS_PATH: &str = "/badge-events";

const CHANNEL_CAPACITY: usize = 64;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const SILENCE_LIMIT: Duration = Duration::from_secs(90);
const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const MAX_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgePoke {
    Local,
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientFrame {
    StreamHello,
    LocalChanged,
    RemoteChanged,
    Lagged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PeerFrame {
    StreamHello,
    LocalChanged,
    Lagged,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerStreamConfig {
    pub keepalive_interval: Duration,
    pub silence_limit: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
}

impl Default for PeerStreamConfig {
    fn default() -> Self {
        Self {
            keepalive_interval: KEEPALIVE_INTERVAL,
            silence_limit: SILENCE_LIMIT,
            backoff_min: BACKOFF_MIN,
            backoff_max: BACKOFF_MAX,
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Default)]
struct ManagerState {
    active_clients: usize,
    manager_task: Option<AbortOnDrop>,
    config: PeerStreamConfig,
}

struct Inner {
    tx: broadcast::Sender<BadgePoke>,
    manager: Mutex<ManagerState>,
    active_peer_streams: Arc<AtomicUsize>,
}

#[derive(Clone)]
pub struct BadgeEvents {
    inner: Arc<Inner>,
}

impl Default for BadgeEvents {
    fn default() -> Self {
        Self::new()
    }
}

impl BadgeEvents {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                tx,
                manager: Mutex::new(ManagerState::default()),
                active_peer_streams: Arc::new(AtomicUsize::new(0)),
            }),
        }
    }

    pub fn notify_local(&self) {
        let _ = self.inner.tx.send(BadgePoke::Local);
    }

    pub fn notify_remote(&self) {
        let _ = self.inner.tx.send(BadgePoke::Remote);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BadgePoke> {
        self.inner.tx.subscribe()
    }

    fn config(&self) -> PeerStreamConfig {
        self.inner.manager.lock().unwrap().config
    }

    fn acquire_client(&self, state: &GatewayState) -> ClientGuard {
        let mut mgr = self.inner.manager.lock().unwrap();
        mgr.active_clients += 1;
        if mgr.active_clients == 1 && mgr.manager_task.is_none() {
            let config = mgr.config;
            let state = state.clone();
            let active_peers = self.inner.active_peer_streams.clone();
            mgr.manager_task = Some(AbortOnDrop(tokio::spawn(manage_peers(
                state,
                config,
                active_peers,
            ))));
        }
        ClientGuard {
            events: self.clone(),
        }
    }

    fn release_client(&self) {
        let mut mgr = self.inner.manager.lock().unwrap();
        mgr.active_clients = mgr.active_clients.saturating_sub(1);
        if mgr.active_clients == 0 {
            mgr.manager_task = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_config_for_test(&self, config: PeerStreamConfig) {
        self.inner.manager.lock().unwrap().config = config;
    }

    #[cfg(test)]
    pub(crate) fn active_clients(&self) -> usize {
        self.inner.manager.lock().unwrap().active_clients
    }

    #[cfg(test)]
    pub(crate) fn active_peer_streams(&self) -> usize {
        self.inner.active_peer_streams.load(Ordering::SeqCst)
    }
}

struct ClientGuard {
    events: BadgeEvents,
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.events.release_client();
    }
}

struct ActivePeerGuard(Arc<AtomicUsize>);

impl ActivePeerGuard {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for ActivePeerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PeerKey {
    name: String,
    pairing_id: String,
    address: String,
    credential: String,
    headers: crate::remote_gateways::ExtraHeaders,
}

impl From<&RemoteGateway> for PeerKey {
    fn from(gateway: &RemoteGateway) -> Self {
        Self {
            name: gateway.name.clone(),
            pairing_id: gateway.pairing_id.clone(),
            address: gateway.address.clone(),
            credential: gateway.credential.clone(),
            headers: gateway.headers.clone(),
        }
    }
}

fn sse_event<T: Serialize>(frame: &T) -> Event {
    let json = serde_json::to_string(frame).expect("badge frame serialization is infallible");
    Event::default().data(json)
}

pub async fn client_stream(
    State(state): State<GatewayState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = state.badge_events().clone();
    let keepalive = events.config().keepalive_interval;
    let rx = events.subscribe();
    let guard = events.acquire_client(&state);

    let stream = stream::unfold(
        (false, rx, guard),
        |(hello_sent, mut rx, guard)| async move {
            if !hello_sent {
                return Some((Ok(sse_event(&ClientFrame::StreamHello)), (true, rx, guard)));
            }
            match rx.recv().await {
                Ok(BadgePoke::Local) => {
                    Some((Ok(sse_event(&ClientFrame::LocalChanged)), (true, rx, guard)))
                }
                Ok(BadgePoke::Remote) => Some((
                    Ok(sse_event(&ClientFrame::RemoteChanged)),
                    (true, rx, guard),
                )),
                Err(RecvError::Lagged(_)) => {
                    Some((Ok(sse_event(&ClientFrame::Lagged)), (true, rx, guard)))
                }
                Err(RecvError::Closed) => None,
            }
        },
    );

    Sse::new(stream).keep_alive(KeepAlive::new().interval(keepalive))
}

pub async fn peer_stream(
    State(state): State<GatewayState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = state.badge_events().clone();
    let keepalive = events.config().keepalive_interval;
    let rx = events.subscribe();

    let stream = stream::unfold((false, rx), |(hello_sent, mut rx)| async move {
        if !hello_sent {
            return Some((Ok(sse_event(&PeerFrame::StreamHello)), (true, rx)));
        }
        loop {
            match rx.recv().await {
                Ok(BadgePoke::Local) => {
                    return Some((Ok(sse_event(&PeerFrame::LocalChanged)), (true, rx)));
                }
                // Never forward remote pokes so mutually paired gateways cannot loop.
                Ok(BadgePoke::Remote) => continue,
                Err(RecvError::Lagged(_)) => {
                    return Some((Ok(sse_event(&PeerFrame::Lagged)), (true, rx)));
                }
                Err(RecvError::Closed) => return None,
            }
        }
    });

    Sse::new(stream).keep_alive(KeepAlive::new().interval(keepalive))
}

async fn manage_peers(
    state: GatewayState,
    config: PeerStreamConfig,
    active_peers: Arc<AtomicUsize>,
) {
    let mut changes = state.remote_gateways().subscribe_changes();
    let mut tasks: HashMap<PeerKey, AbortOnDrop> = HashMap::new();
    loop {
        let current = state.remote_gateways().list();
        let wanted: HashSet<PeerKey> = current.iter().map(PeerKey::from).collect();
        tasks.retain(|key, _| wanted.contains(key));
        for gateway in current {
            let key = PeerKey::from(&gateway);
            tasks.entry(key).or_insert_with(|| {
                AbortOnDrop(tokio::spawn(run_peer_stream(
                    state.clone(),
                    gateway,
                    config,
                    active_peers.clone(),
                )))
            });
        }
        if changes.changed().await.is_err() {
            break;
        }
    }
}

async fn run_peer_stream(
    state: GatewayState,
    gateway: RemoteGateway,
    config: PeerStreamConfig,
    active_peers: Arc<AtomicUsize>,
) {
    let _guard = ActivePeerGuard::new(active_peers);
    let path = format!("{GATEWAY_API_PREFIX}{BADGE_EVENTS_PATH}");
    let mut backoff = config.backoff_min;
    let mut had_gap = false;

    loop {
        let req = match state
            .peer_connection()
            .request(&gateway, reqwest::Method::GET, &path)
        {
            Ok(req) => req,
            Err(_) => return,
        };
        let resp = match tokio::time::timeout(config.silence_limit, req.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(_)) | Err(_) => {
                had_gap = true;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(config.backoff_max);
                continue;
            }
        };
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            lucidos_gateway_base::log!(
                "[Gateway] peer '{}' does not support badge-events (404); stopping stream",
                lucidos_diagnostic_log::private(gateway.name.clone())
            );
            return;
        }
        if !resp.status().is_success() {
            had_gap = true;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(config.backoff_max);
            continue;
        }

        backoff = config.backoff_min;
        if had_gap {
            state.badge_events().notify_remote();
        }
        had_gap = true;

        let mut stream = resp.bytes_stream();
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let chunk = match tokio::time::timeout(config.silence_limit, stream.next()).await {
                Ok(Some(Ok(chunk))) => chunk,
                Ok(_) | Err(_) => break,
            };
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                if let Some(frame) = parse_peer_frame(&line) {
                    match frame {
                        PeerFrame::LocalChanged | PeerFrame::Lagged => {
                            state.badge_events().notify_remote();
                        }
                        PeerFrame::StreamHello => {}
                    }
                }
            }
            if pending.len() > MAX_LINE_BYTES {
                break;
            }
        }

        state.badge_events().notify_remote();
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(config.backoff_max);
    }
}

fn parse_peer_frame(line: &[u8]) -> Option<PeerFrame> {
    let json = line.strip_prefix(b"data:")?;
    serde_json::from_slice::<PeerFrame>(json).ok()
}

#[cfg(test)]
#[path = "badge_events_tests.rs"]
mod tests;
