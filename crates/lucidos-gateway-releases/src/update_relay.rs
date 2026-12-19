use crate::release_check::ReleaseCheck;
use lucidos_update_channel::is_upgrade;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const ATTACHED_WITHIN: Duration = Duration::from_secs(15);

pub const REQUEST_EXPIRES_AFTER: Duration = Duration::from_secs(120);

pub const CLAIM_UNCONFIRMED_AFTER: Duration = Duration::from_secs(60);
const RUNNING_SILENCE_TIMEOUT: Duration = Duration::from_secs(120);
const COMMITTED_RUN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

pub const COMMITTED_PHASES: &[&str] = &["installing", "restarting-services", "relaunching"];
const TERMINAL_PHASES: &[&str] = &["failed", "bundle-swap-failed", "cancelled"];

#[derive(Debug, Deserialize)]
pub struct Heartbeat {
    pub version: String,
    #[serde(default)]
    pub blocker: Option<String>,
    #[serde(default)]
    pub progress: Option<RelayedProgress>,
    #[serde(default, deserialize_with = "ActiveRequest::deserialize_present")]
    pub active_request: ActiveRequest,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum ActiveRequest {
    #[default]
    Omitted,
    Idle,
    Running(String),
}

impl ActiveRequest {
    fn deserialize_present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(d)?.map_or(Self::Idle, Self::Running))
    }

    fn confirms(&self, id: &str) -> bool {
        matches!(self, Self::Running(request) if request == id)
    }
}

#[derive(Debug, Deserialize)]
pub struct RelayedProgress {
    pub request: String,
    pub frame: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ticket {
    pub id: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
}

#[derive(Serialize)]
struct RequestSnapshot<'a> {
    #[serde(flatten)]
    ticket: &'a Ticket,
    state: &'static str,
    progress: Option<&'a Value>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    NoClient,
    Blocked(String),
    NoNewerRelease,
    CheckFailed(String),
    InFlight,
}

impl Refusal {
    pub fn message(&self) -> String {
        match self {
            Refusal::NoClient => "the desktop app is not running on this machine".to_string(),
            Refusal::Blocked(reason) => reason.clone(),
            Refusal::NoNewerRelease => {
                "no release newer than the desktop app is published yet".to_string()
            }
            Refusal::CheckFailed(error) => {
                format!("could not check for a newer release: {error}")
            }
            Refusal::InFlight => "an update is already in progress".to_string(),
        }
    }
}

struct Client {
    version: String,
    blocker: Option<String>,
    seen: Instant,
}

enum Relay {
    Idle,
    Requested {
        ticket: Ticket,
        at: Instant,
    },
    Running {
        ticket: Ticket,
        claimed: Instant,
        last_activity: Option<Instant>,
        frame: Option<Value>,
    },
    Ended {
        ticket: Ticket,
        frame: Value,
    },
}

struct State {
    client: Option<Client>,
    relay: Relay,
}

pub struct UpdateRelay {
    state: Mutex<State>,
    boot: u128,
    next: AtomicU64,
}

impl Default for UpdateRelay {
    fn default() -> Self {
        let boot = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default();
        UpdateRelay {
            state: Mutex::new(State {
                client: None,
                relay: Relay::Idle,
            }),
            boot,
            next: AtomicU64::new(1),
        }
    }
}

impl State {
    fn attached(&self, now: Instant) -> Option<&Client> {
        self.client
            .as_ref()
            .filter(|c| now.saturating_duration_since(c.seen) < ATTACHED_WITHIN)
    }

    fn is_expired(&self, now: Instant) -> bool {
        match &self.relay {
            Relay::Requested { at, .. } => {
                now.saturating_duration_since(*at) >= REQUEST_EXPIRES_AFTER
            }
            Relay::Running {
                claimed,
                last_activity,
                frame,
                ..
            } => {
                let (since, timeout) = match last_activity {
                    None => (*claimed, CLAIM_UNCONFIRMED_AFTER),
                    Some(at)
                        if frame
                            .as_ref()
                            .is_some_and(|f| phase_in(f, COMMITTED_PHASES)) =>
                    {
                        (*at, COMMITTED_RUN_TIMEOUT)
                    }
                    Some(at) => (*at, RUNNING_SILENCE_TIMEOUT),
                };
                now.saturating_duration_since(since) >= timeout
            }
            Relay::Idle | Relay::Ended { .. } => false,
        }
    }

    fn settle(&mut self, now: Instant) {
        if self.is_expired(now) {
            self.relay = Relay::Idle;
        }
    }
}

fn phase_in(frame: &Value, phases: &[&str]) -> bool {
    frame["phase"]
        .as_str()
        .is_some_and(|phase| phases.contains(&phase))
}

impl UpdateRelay {
    pub fn heartbeat(&self, beat: Heartbeat, now: Instant) -> Option<Ticket> {
        let mut st = self.lock();
        st.client = Some(Client {
            version: beat.version,
            blocker: beat.blocker,
            seen: now,
        });
        if let Relay::Running {
            ticket,
            last_activity,
            frame,
            ..
        } = &mut st.relay
        {
            match beat.progress {
                Some(progress) if progress.request == ticket.id => {
                    if phase_in(&progress.frame, TERMINAL_PHASES) {
                        st.relay = Relay::Ended {
                            ticket: ticket.clone(),
                            frame: progress.frame,
                        };
                    } else {
                        *last_activity = Some(now);
                        *frame = Some(progress.frame);
                    }
                }
                None if beat.active_request == ActiveRequest::Idle => st.relay = Relay::Idle,
                _ if beat.active_request.confirms(&ticket.id) => *last_activity = Some(now),
                _ => {}
            }
        }
        st.settle(now);
        match &st.relay {
            Relay::Requested { ticket, .. } => {
                let ticket = ticket.clone();
                st.relay = Relay::Running {
                    ticket: ticket.clone(),
                    claimed: now,
                    last_activity: None,
                    frame: None,
                };
                Some(ticket)
            }
            _ => None,
        }
    }

    fn request(
        &self,
        latest: Option<&str>,
        now: Instant,
        client_request_id: Option<&str>,
    ) -> Result<Ticket, Refusal> {
        let mut st = self.lock();
        st.settle(now);
        let client = st.attached(now).ok_or(Refusal::NoClient)?;
        if let Some(reason) = &client.blocker {
            return Err(Refusal::Blocked(reason.clone()));
        }
        if matches!(st.relay, Relay::Requested { .. } | Relay::Running { .. }) {
            return Err(Refusal::InFlight);
        }
        let version = latest
            .filter(|latest| is_upgrade(&client.version, latest))
            .ok_or(Refusal::NoNewerRelease)?
            .to_string();
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let ticket = Ticket {
            id: format!("{}-{n}", self.boot),
            version,
            client_request_id: client_request_id.map(str::to_owned),
        };
        st.relay = Relay::Requested {
            ticket: ticket.clone(),
            at: now,
        };
        Ok(ticket)
    }

    pub async fn request_refreshing(
        &self,
        check: &ReleaseCheck,
        now: Instant,
        client_request_id: Option<&str>,
    ) -> Result<Ticket, Refusal> {
        let asked = self.request(check.latest_version().as_deref(), now, client_request_id);
        if !matches!(asked, Err(Refusal::NoNewerRelease)) {
            return asked;
        }
        let checked = check.refresh(true).await;
        let refused = self.request(
            check.latest_version().as_deref(),
            Instant::now(),
            client_request_id,
        );
        match (&refused, checked["last_error"].as_str()) {
            (Err(Refusal::NoNewerRelease), Some(error)) => {
                Err(Refusal::CheckFailed(error.to_string()))
            }
            _ => refused,
        }
    }

    pub fn snapshot(&self, now: Instant) -> Value {
        let st = self.lock();
        let client = st.attached(now).map(|c| {
            json!({
                "version": c.version,
                "blocker": c.blocker,
            })
        });
        let request = if st.is_expired(now) {
            None
        } else {
            match &st.relay {
                Relay::Idle => None,
                Relay::Requested { ticket, .. } => Some((ticket, "requested", None)),
                Relay::Running { ticket, frame, .. } => Some((ticket, "running", frame.as_ref())),
                Relay::Ended { ticket, frame } => Some((ticket, "ended", Some(frame))),
            }
        }
        .map(|(ticket, state, progress)| RequestSnapshot {
            ticket,
            state,
            progress,
        });
        json!({ "client": client, "request": request })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
#[path = "update_relay_tests.rs"]
mod tests;
