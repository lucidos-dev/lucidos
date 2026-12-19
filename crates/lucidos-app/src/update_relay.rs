use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Manager};

const HEARTBEAT_PATH: &str = "/~/api/v1/control/desktop-client/heartbeat";

const HEARTBEAT_VERSION: &str = crate::LUCIDOS_RELEASE;

const IDLE_INTERVAL: Duration = Duration::from_secs(5);

const RUN_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq)]
struct Pending {
    request: String,
    frame: Value,
}

#[derive(Default)]
struct Feed {
    pending: Option<Pending>,
    active_request: Option<String>,
}

impl Feed {
    fn publish(&mut self, pending: Pending) {
        self.pending = Some(pending);
    }

    fn take_heartbeat(
        &mut self,
        version: &str,
        blocker: Option<&str>,
    ) -> (String, Option<Pending>) {
        let progress = self.pending.take();
        // Keep naming the ticket on the beat that delivers its last queued frame.
        let active_request = self
            .active_request
            .as_deref()
            .or_else(|| progress.as_ref().map(|p| p.request.as_str()));
        let body = json!({
            "version": version,
            "blocker": blocker,
            "active_request": active_request,
            "progress": progress.as_ref().map(|p| json!({ "request": p.request, "frame": p.frame })),
        })
        .to_string();
        (body, progress)
    }

    fn restore(&mut self, pending: Pending) {
        self.pending.get_or_insert(pending);
    }

    fn finish(&mut self, request: &str) {
        if self.active_request.as_deref() == Some(request) {
            self.active_request = None;
        }
    }

    fn interval(&self) -> Duration {
        if self.active_request.is_some() || self.pending.is_some() {
            RUN_INTERVAL
        } else {
            IDLE_INTERVAL
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub struct RelayTag {
    request: String,
    feed: Arc<Mutex<Feed>>,
    nudge: Sender<()>,
}

impl RelayTag {
    pub fn publish(&self, frame: &impl Serialize) {
        if let Ok(frame) = serde_json::to_value(frame) {
            let should_nudge = frame.get("phase").and_then(Value::as_str) != Some("downloading");
            lock(&self.feed).publish(Pending {
                request: self.request.clone(),
                frame,
            });
            if should_nudge {
                let _ = self.nudge.send(());
            }
        }
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct Ticket {
    id: String,
    version: String,
}

#[derive(Deserialize)]
struct HeartbeatReply {
    #[serde(default)]
    request: Option<Ticket>,
}

fn requested(reply: &str) -> Option<Ticket> {
    serde_json::from_str::<HeartbeatReply>(reply).ok()?.request
}

pub fn start(app: AppHandle, port: u16) {
    let feed = Arc::new(Mutex::new(Feed::default()));
    let (nudge, nudged) = std::sync::mpsc::channel();
    std::thread::spawn(move || beat_forever(app, port, feed, nudge, nudged));
}

fn beat_forever(
    app: AppHandle,
    port: u16,
    feed: Arc<Mutex<Feed>>,
    nudge: Sender<()>,
    nudged: Receiver<()>,
) {
    loop {
        let blocker = crate::updater::remote_install_blocker();
        let (body, progress) = lock(&feed).take_heartbeat(HEARTBEAT_VERSION, blocker.as_deref());
        match crate::desktop::gateway_body(port, "POST", HEARTBEAT_PATH, Some(&body)) {
            Some(reply) => {
                if let Some(ticket) = requested(&reply) {
                    eprintln!(
                        "[update-relay] running request {} for {}",
                        ticket.id, ticket.version
                    );
                    run_relayed(&app, &feed, &nudge, ticket);
                }
            }
            None => {
                if let Some(progress) = progress {
                    lock(&feed).restore(progress);
                }
            }
        }
        let interval = lock(&feed).interval();
        match nudged.recv_timeout(interval) {
            Ok(()) => while nudged.try_recv().is_ok() {},
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(interval),
        }
    }
}

fn run_relayed(app: &AppHandle, feed: &Arc<Mutex<Feed>>, nudge: &Sender<()>, ticket: Ticket) {
    let request = ticket.id;
    lock(feed).active_request = Some(request.clone());
    let tag = RelayTag {
        request: request.clone(),
        feed: Arc::clone(feed),
        nudge: nudge.clone(),
    };
    let app = app.clone();
    let feed = Arc::clone(feed);
    let nudge = nudge.clone();
    tauri::async_runtime::spawn(async move {
        let run = app.state::<crate::updater::AppUpdateRun>();
        if let Err(e) = crate::updater::run_app_update(app.clone(), &run, Some(tag)).await {
            eprintln!("[update-relay] relayed update ended: {e}");
        }
        lock(&feed).finish(&request);
        let _ = nudge.send(());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(request: &str, phase: &str) -> Pending {
        Pending {
            request: request.to_string(),
            frame: json!({ "version": "1.1.0", "phase": phase }),
        }
    }

    #[test]
    fn a_heartbeat_carries_version_blocker_and_progress() {
        let progress = pending("r-1", "downloading");
        let mut feed = Feed {
            active_request: Some(progress.request.clone()),
            pending: Some(progress.clone()),
        };
        let (body, _) = feed.take_heartbeat("1.0.0", Some("blocked"));
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body,
            json!({
                "version": "1.0.0",
                "blocker": "blocked",
                "active_request": "r-1",
                "progress": { "request": "r-1", "frame": progress.frame },
            })
        );
    }

    #[test]
    fn a_heartbeat_reports_the_release_not_the_build_id() {
        let release = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../RELEASE"),
        )
        .unwrap();
        assert_eq!(HEARTBEAT_VERSION, release.trim());
        assert_ne!(HEARTBEAT_VERSION, env!("LUCIDOS_APP_VERSION"));
    }

    #[test]
    fn an_idle_heartbeat_carries_no_progress() {
        let (body, _) = Feed::default().take_heartbeat("1.0.0", None);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["blocker"], Value::Null);
        assert_eq!(body.get("active_request"), Some(&Value::Null));
        assert_eq!(body["progress"], Value::Null);
    }

    #[test]
    fn a_reply_naming_a_request_hands_it_over() {
        assert_eq!(
            requested(r#"{"request":{"id":"r-1","version":"1.1.0"}}"#),
            Some(Ticket {
                id: "r-1".to_string(),
                version: "1.1.0".to_string()
            })
        );
    }

    #[test]
    fn a_reply_with_no_request_or_no_sense_hands_nothing_over() {
        for reply in [r#"{"request":null}"#, "{}", "not json", ""] {
            assert_eq!(requested(reply), None, "{reply:?}");
        }
    }

    #[test]
    fn only_the_newest_frame_waits_for_the_next_beat() {
        let mut feed = Feed::default();
        feed.publish(pending("r-1", "checking"));
        feed.publish(pending("r-1", "downloading"));
        assert_eq!(
            feed.take_heartbeat("1.0.0", None).1,
            Some(pending("r-1", "downloading"))
        );
        assert_eq!(feed.take_heartbeat("1.0.0", None).1, None);
    }

    #[test]
    fn a_frame_that_failed_to_send_never_overwrites_a_newer_one() {
        let mut feed = Feed::default();
        feed.restore(pending("r-1", "checking"));
        assert_eq!(
            feed.take_heartbeat("1.0.0", None).1,
            Some(pending("r-1", "checking"))
        );

        feed.publish(pending("r-1", "failed"));
        feed.restore(pending("r-1", "downloading"));
        assert_eq!(
            feed.take_heartbeat("1.0.0", None).1,
            Some(pending("r-1", "failed"))
        );
    }

    #[test]
    fn the_heartbeat_speeds_up_while_a_relayed_run_has_news() {
        let mut feed = Feed::default();
        assert_eq!(feed.interval(), IDLE_INTERVAL);
        feed.active_request = Some("r-1".to_string());
        assert_eq!(feed.interval(), RUN_INTERVAL);
        feed.finish("r-1");
        feed.publish(pending("r-1", "failed"));
        assert_eq!(feed.interval(), RUN_INTERVAL, "a final frame is still owed");
    }

    #[test]
    fn a_running_heartbeat_names_the_current_request_even_without_progress() {
        let mut feed = Feed {
            active_request: Some("r-2".to_string()),
            ..Feed::default()
        };
        feed.finish("r-1");
        let (body, progress) = feed.take_heartbeat("1.0.0", None);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["active_request"], "r-2");
        assert_eq!(body["progress"], Value::Null);
        assert_eq!(progress, None);
    }

    #[test]
    fn a_finished_request_stays_active_in_the_heartbeat_carrying_its_final_frame() {
        let mut feed = Feed {
            active_request: Some("r-1".to_string()),
            ..Feed::default()
        };
        feed.publish(pending("r-1", "failed"));
        feed.finish("r-1");
        let (body, progress) = feed.take_heartbeat("1.0.0", None);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["active_request"], "r-1");
        assert_eq!(body["progress"]["request"], "r-1");
        assert_eq!(body["progress"]["frame"]["phase"], "failed");
        assert_eq!(progress, Some(pending("r-1", "failed")));
        assert_eq!(feed.interval(), IDLE_INTERVAL);
    }

    #[test]
    fn a_tag_publishes_progress_but_only_nudges_on_other_phases() {
        let feed = Arc::new(Mutex::new(Feed::default()));
        let (nudge, nudged) = std::sync::mpsc::channel();
        let tag = RelayTag {
            request: "r-1".to_string(),
            feed: Arc::clone(&feed),
            nudge,
        };
        let downloading = json!({ "phase": "downloading" });
        tag.publish(&downloading);
        assert_eq!(nudged.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
        assert_eq!(lock(&feed).pending.as_ref().unwrap().frame, downloading);
        tag.publish(&json!({ "phase": "installing" }));
        assert_eq!(nudged.try_recv(), Ok(()));
        assert_eq!(
            lock(&feed).take_heartbeat("1.0.0", None).1,
            Some(Pending {
                request: "r-1".to_string(),
                frame: json!({ "phase": "installing" }),
            })
        );
    }
}
