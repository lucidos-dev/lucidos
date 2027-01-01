use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use tauri::Manager;

use crate::page_probe::{deadline_wait, HangAction, Probe, ProbeWatchdog, WindowState};

#[derive(Default)]
pub(crate) struct WindowWatchdogs {
    beats: Mutex<HashMap<String, Beat>>,
    deadlines_changed: Condvar,
    next_id: AtomicU64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Pulse {
    count: u64,
    page: Option<String>,
}

impl Pulse {
    fn is_unchanged_since(&self, earlier: &Pulse) -> bool {
        match (&self.page, &earlier.page) {
            (Some(now), Some(then)) => now == then,
            _ => self.count == earlier.count,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReloadAttempt {
    id: u64,
    probe_recovery: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ReloadStage {
    #[default]
    Idle,
    Queued(ReloadAttempt),
    AwaitingCommit(ReloadAttempt),
}

struct Beat {
    clock_at: Option<Instant>,
    reported_at: Instant,
    pulse: Pulse,
    visible: Option<bool>,
    old_page: Option<String>,
    origin: Option<String>,
    heartbeat_watchdog: ReloadWatchdog,
    probe: ProbeWatchdog,
    reload: ReloadStage,
}

impl Beat {
    fn new(now: Instant) -> Self {
        Self {
            clock_at: None,
            reported_at: now,
            pulse: Pulse::default(),
            visible: None,
            old_page: None,
            origin: None,
            heartbeat_watchdog: ReloadWatchdog::default(),
            probe: ProbeWatchdog::default(),
            reload: ReloadStage::Idle,
        }
    }

    fn queue_reload(&mut self, attempt: ReloadAttempt, now: Instant) {
        self.clock_at = Some(now);
        self.probe.invalidate();
        self.reload = ReloadStage::Queued(attempt);
    }
}

#[cfg(test)]
struct Reading {
    silent_for: Duration,
    pulse: Pulse,
    page_reported_hidden: bool,
}

struct HeartbeatReload {
    id: u64,
    decision: ReloadDecision,
    silent_for: Duration,
    futile_reloads: u32,
    probe_recovery: bool,
}

enum HangOutcome {
    DispatchStalled,
    Reload(u64),
    CoolingDownUntil(Instant),
}

struct Hang {
    label: String,
    origin: Option<String>,
    probe: Probe,
    judged_at: Instant,
    last_beat_at: Instant,
    visible: Option<bool>,
    outcome: HangOutcome,
}

impl Hang {
    fn log_line(&self) -> String {
        let visibility = match self.visible {
            Some(true) => "visible",
            Some(false) => "hidden",
            None => "unknown",
        };
        let (event, action) = match self.outcome {
            HangOutcome::DispatchStalled => (
                "dispatch stalled",
                "waiting for native event loop".to_owned(),
            ),
            HangOutcome::Reload(_) => ("timeout", "reloading".to_owned()),
            HangOutcome::CoolingDownUntil(until) => (
                "timeout",
                format!(
                    "reload cooling down for {:.1}s",
                    until
                        .saturating_duration_since(self.judged_at)
                        .as_secs_f64(),
                ),
            ),
        };
        format!(
            "[Tauri] WKWebView page probe {event} for {}: origin={} probe_wait={:.1}s \
             heartbeat_silence={:.1}s last_visibility={visibility} window={:?}; {action}",
            self.label,
            self.origin.as_deref().unwrap_or("unknown"),
            self.judged_at
                .saturating_duration_since(self.probe.stage_started_at)
                .as_secs_f64(),
            self.judged_at
                .saturating_duration_since(self.last_beat_at)
                .as_secs_f64(),
            self.probe.window,
        )
    }

    fn reload_id(&self) -> Option<u64> {
        match self.outcome {
            HangOutcome::Reload(id) => Some(id),
            HangOutcome::DispatchStalled | HangOutcome::CoolingDownUntil(_) => None,
        }
    }
}

impl WindowWatchdogs {
    fn record(&self, label: &str, page: Option<String>, visible: Option<bool>) {
        self.record_at(label, page, visible, Instant::now());
    }

    fn record_at(&self, label: &str, page: Option<String>, visible: Option<bool>, now: Instant) {
        let mut beats = self.beats.lock().unwrap();
        let beat = beats
            .entry(label.to_string())
            .or_insert_with(|| Beat::new(now));
        if beat.reload == ReloadStage::Idle && (page.is_none() || page != beat.old_page) {
            beat.probe.beat(now);
        }
        beat.clock_at = Some(now);
        beat.reported_at = now;
        beat.pulse.count += 1;
        beat.pulse.page = page;
        beat.visible = visible;
    }

    pub(crate) fn page_started(&self, label: &str, url: &tauri::Url) {
        let origin = url.origin().ascii_serialization();
        let mut beats = self.beats.lock().unwrap();
        let beat = beats
            .entry(label.to_string())
            .or_insert_with(|| Beat::new(Instant::now()));
        beat.old_page.clone_from(&beat.pulse.page);
        beat.origin = Some(origin);
        beat.reload = ReloadStage::Idle;
        beat.probe.invalidate();
        self.deadlines_changed.notify_one();
    }

    #[cfg(test)]
    fn read(&self, label: &str) -> Reading {
        let mut beats = self.beats.lock().unwrap();
        let beat = beats
            .entry(label.to_string())
            .or_insert_with(|| Beat::new(Instant::now()));
        Reading {
            silent_for: beat.clock_at.map_or(Duration::ZERO, |at| at.elapsed()),
            pulse: beat.pulse.clone(),
            page_reported_hidden: beat.visible == Some(false),
        }
    }

    fn reported_hidden(&self, label: &str) -> bool {
        self.beats
            .lock()
            .unwrap()
            .get(label)
            .is_some_and(|beat| beat.visible == Some(false))
    }

    fn labels(&self) -> Vec<String> {
        self.beats.lock().unwrap().keys().cloned().collect()
    }

    pub(crate) fn forget(&self, label: &str) {
        self.beats.lock().unwrap().remove(label);
        self.deadlines_changed.notify_one();
    }

    fn new_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn request_probe(&self, label: &str, window: WindowState, now: Instant) -> Option<Probe> {
        let mut beats = self.beats.lock().unwrap();
        let probe = beats
            .get_mut(label)?
            .probe
            .enqueue(now, window, self.new_id())?;
        self.deadlines_changed.notify_one();
        Some(probe)
    }

    fn begin_probe(&self, label: &str, id: u64, now: Instant) -> bool {
        let mut beats = self.beats.lock().unwrap();
        let started = beats
            .get_mut(label)
            .and_then(|beat| beat.probe.begin(id, now))
            .is_some();
        if started {
            self.deadlines_changed.notify_one();
        }
        started
    }

    fn finish_probe(&self, label: &str, id: u64, answer_at: Option<Instant>) {
        let mut beats = self.beats.lock().unwrap();
        let Some(beat) = beats.get_mut(label) else {
            return;
        };
        let changed = match answer_at {
            Some(now) => beat.probe.answer(id, now),
            None => beat.probe.cancel(id),
        };
        if changed {
            self.deadlines_changed.notify_one();
        }
    }

    fn heartbeat_tick(
        &self,
        label: &str,
        on_screen: bool,
        now: Instant,
    ) -> Option<HeartbeatReload> {
        let mut beats = self.beats.lock().unwrap();
        let beat = beats
            .entry(label.to_string())
            .or_insert_with(|| Beat::new(now));
        let probe_recovery = match beat.reload {
            ReloadStage::Queued(_) => return None,
            ReloadStage::AwaitingCommit(attempt) => attempt.probe_recovery,
            ReloadStage::Idle => false,
        };
        let silent_for = now.saturating_duration_since(*beat.clock_at.get_or_insert(now));
        match beat.heartbeat_watchdog.on_tick(
            on_screen || probe_recovery,
            silent_for,
            beat.pulse.clone(),
        ) {
            Verdict::Watching => None,
            Verdict::Parked => {
                beat.clock_at = Some(now);
                None
            }
            Verdict::Reload(decision) => {
                let id = self.new_id();
                beat.queue_reload(ReloadAttempt { id, probe_recovery }, now);
                self.deadlines_changed.notify_one();
                Some(HeartbeatReload {
                    id,
                    decision,
                    silent_for,
                    futile_reloads: beat.heartbeat_watchdog.futile_reloads,
                    probe_recovery,
                })
            }
        }
    }

    fn begin_reload(&self, label: &str, id: u64, now: Instant) -> bool {
        let mut beats = self.beats.lock().unwrap();
        let Some(beat) = beats.get_mut(label) else {
            return false;
        };
        let ReloadStage::Queued(attempt) = beat.reload else {
            return false;
        };
        if attempt.id != id {
            return false;
        }
        beat.reload = ReloadStage::AwaitingCommit(attempt);
        beat.clock_at = Some(now);
        true
    }

    fn fail_reload(&self, label: &str, id: u64) {
        let mut beats = self.beats.lock().unwrap();
        let Some(beat) = beats.get_mut(label) else {
            return;
        };
        match beat.reload {
            ReloadStage::Queued(attempt) | ReloadStage::AwaitingCommit(attempt)
                if attempt.id == id =>
            {
                beat.reload = if attempt.probe_recovery {
                    ReloadStage::AwaitingCommit(attempt)
                } else {
                    ReloadStage::Idle
                };
            }
            _ => {}
        }
    }

    fn wait_for_hangs(&self, clock: impl Fn() -> Instant) -> Vec<Hang> {
        let mut beats = self.beats.lock().unwrap();
        loop {
            let now = clock();
            match deadline_wait(now, beats.values().filter_map(|beat| beat.probe.deadline())) {
                Some(wait) if wait.is_zero() => {
                    return beats
                        .iter_mut()
                        .filter_map(|(label, beat)| {
                            let (probe, action) = beat.probe.expire(now)?;
                            let outcome = match action {
                                HangAction::DispatchStalled => HangOutcome::DispatchStalled,
                                HangAction::Reload => {
                                    let id = self.new_id();
                                    beat.queue_reload(
                                        ReloadAttempt {
                                            id,
                                            probe_recovery: true,
                                        },
                                        now,
                                    );
                                    HangOutcome::Reload(id)
                                }
                                HangAction::CoolingDownUntil(until) => {
                                    HangOutcome::CoolingDownUntil(until)
                                }
                            };
                            Some(Hang {
                                label: label.clone(),
                                origin: beat.origin.clone(),
                                probe,
                                judged_at: now,
                                last_beat_at: beat.reported_at,
                                visible: beat.visible,
                                outcome,
                            })
                        })
                        .collect();
                }
                Some(wait) => beats = self.deadlines_changed.wait_timeout(beats, wait).unwrap().0,
                None => beats = self.deadlines_changed.wait(beats).unwrap(),
            }
        }
    }
}

const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);

const WATCHDOG_TICK: Duration = Duration::from_secs(15);

const WARMUP: Duration = Duration::from_secs(30);

pub(crate) const MAX_RELOAD_BACKOFF_DOUBLINGS: u32 = 5;

fn reload_threshold(futile_reloads: u32) -> Duration {
    HEARTBEAT_TIMEOUT * 2u32.pow(futile_reloads.min(MAX_RELOAD_BACKOFF_DOUBLINGS))
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Parked,
    Watching,
    Reload(ReloadDecision),
}

#[derive(Debug, PartialEq, Eq)]
struct ReloadDecision {
    futile: bool,
    next_threshold: Duration,
}

#[derive(Debug, Default)]
struct ReloadWatchdog {
    pulse_at_last_reload: Option<Pulse>,
    futile_reloads: u32,
}

impl ReloadWatchdog {
    fn on_tick(&mut self, on_screen: bool, silent_for: Duration, pulse: Pulse) -> Verdict {
        if !on_screen {
            *self = Self::default();
            return Verdict::Parked;
        }
        if silent_for <= reload_threshold(self.futile_reloads) {
            return Verdict::Watching;
        }
        let futile = self
            .pulse_at_last_reload
            .as_ref()
            .is_some_and(|earlier| pulse.is_unchanged_since(earlier));
        self.futile_reloads = if futile {
            self.futile_reloads.saturating_add(1)
        } else {
            0
        };
        self.pulse_at_last_reload = Some(pulse);
        Verdict::Reload(ReloadDecision {
            futile,
            next_threshold: reload_threshold(self.futile_reloads),
        })
    }
}

#[tauri::command]
pub(crate) fn heartbeat(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    page: Option<String>,
    visible: Option<bool>,
) {
    if crate::app_window::is_app_window(webview.label()) {
        app.state::<WindowWatchdogs>()
            .record(webview.label(), page, visible);
    }
}

pub(crate) fn probe_focused_window(app: &tauri::AppHandle, label: &str) {
    if let Some(webview) = app.get_webview(label) {
        send_probe(&webview, WindowState::Key);
    }
}

pub(crate) fn spawn(app: tauri::AppHandle) {
    let tick_app = app.clone();
    std::thread::spawn(move || {
        let heartbeat_starts_at = Instant::now() + WARMUP + WATCHDOG_TICK;
        loop {
            std::thread::sleep(WATCHDOG_TICK);
            tick(&tick_app, Instant::now() >= heartbeat_starts_at);
        }
    });
    std::thread::spawn(move || {
        let state = app.state::<WindowWatchdogs>();
        loop {
            let hangs = state.wait_for_hangs(Instant::now);
            for hang in &hangs {
                eprintln!("{}", hang.log_line());
            }
            for hang in hangs {
                if let Some(id) = hang.reload_id() {
                    reload_window(&app, &hang.label, id);
                }
            }
        }
    });
}

fn tick(app: &tauri::AppHandle, heartbeat_ready: bool) {
    let state = app.state::<WindowWatchdogs>();
    for (label, webview) in app.webviews() {
        if !crate::app_window::is_app_window(&label) {
            continue;
        }
        let window = webview.window();
        let miniaturized = window.is_minimized().unwrap_or(false);
        let key_window = window.is_focused().unwrap_or(true);
        let on_screen = crate::window_screen::page_should_be_running(
            crate::window_screen::shown_by_client(&label),
            crate::window_screen::app_is_hidden(),
            miniaturized,
            state.reported_hidden(&label),
            key_window,
        );
        if heartbeat_ready {
            if let Some(reload) = state.heartbeat_tick(&label, on_screen, Instant::now()) {
                report(&label, &reload);
                reload_window(app, &label, reload.id);
                continue;
            }
        }
        let window_state = match (on_screen, key_window) {
            (true, true) => WindowState::Key,
            (true, false) => WindowState::Watched,
            (false, _) => WindowState::Parked,
        };
        send_probe(&webview, window_state);
    }
    for label in state.labels() {
        if app.get_webview(&label).is_none() {
            state.forget(&label);
        }
    }
}

fn send_probe(webview: &tauri::Webview, window: WindowState) {
    let state = webview.state::<WindowWatchdogs>();
    let label = webview.label();
    let Some(probe) = state.request_probe(label, window, Instant::now()) else {
        return;
    };
    let view = webview.clone();
    if webview
        .run_on_main_thread(move || {
            let label = view.label();
            let state = view.state::<WindowWatchdogs>();
            if !state.begin_probe(label, probe.id, Instant::now()) {
                return;
            }
            let reply_view = view.clone();
            if view
                .eval_with_callback("1", move |_| {
                    reply_view.state::<WindowWatchdogs>().finish_probe(
                        reply_view.label(),
                        probe.id,
                        Some(Instant::now()),
                    );
                })
                .is_err()
            {
                state.finish_probe(label, probe.id, None);
            }
        })
        .is_err()
    {
        state.finish_probe(label, probe.id, None);
    }
}

fn reload_window(app: &tauri::AppHandle, label: &str, id: u64) {
    let dispatch = app.clone();
    let window_label = label.to_owned();
    if app
        .run_on_main_thread(move || {
            let state = dispatch.state::<WindowWatchdogs>();
            if !state.begin_reload(&window_label, id, Instant::now()) {
                return;
            }
            let navigated = dispatch
                .get_webview(&window_label)
                .is_some_and(|webview| webview.url().and_then(|url| webview.navigate(url)).is_ok());
            if !navigated {
                state.fail_reload(&window_label, id);
                eprintln!("[Tauri] WKWebView could not navigate to reload {window_label}");
            }
        })
        .is_err()
    {
        app.state::<WindowWatchdogs>().fail_reload(label, id);
        eprintln!("[Tauri] WKWebView could not dispatch a reload for {label}");
    }
}

fn report(label: &str, reload: &HeartbeatReload) {
    let HeartbeatReload {
        decision,
        silent_for,
        futile_reloads,
        probe_recovery,
        ..
    } = reload;
    if *probe_recovery {
        eprintln!(
            "[Tauri] WKWebView probe reload for {label} has not committed after {:.0}s: \
             retrying. Next retry threshold: {:.0}s",
            silent_for.as_secs_f64(),
            decision.next_threshold.as_secs_f64(),
        );
    } else if decision.futile {
        eprintln!(
            "[Tauri] WKWebView heartbeat for {label} silent for {:.0}s and the page has not beaten \
             ONCE since the last reload ({futile_reloads} futile reloads). Reloading anyway, then \
             backing off to {:.0}s. A reload that never restores the heartbeat means the page is \
             running but cannot reach us: check the engine log for [Client/ipc] lines, and check \
             for \"not allowed by ACL\" rejections.",
            silent_for.as_secs_f64(),
            decision.next_threshold.as_secs_f64(),
        );
    } else {
        eprintln!(
            "[Tauri] WKWebView heartbeat timeout for {label} ({:.0}s) while the window is on \
             screen: reloading",
            silent_for.as_secs_f64()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::WindowWatchdogs as Heartbeats;
    use super::*;

    const LONG_SILENCE: Duration = Duration::from_secs(60 * 60);

    fn beats(count: u64) -> Pulse {
        Pulse { count, page: None }
    }

    fn doc(count: u64, page: &str) -> Pulse {
        Pulse {
            count,
            page: Some(page.to_string()),
        }
    }

    fn past_threshold(watchdog: &ReloadWatchdog) -> Duration {
        reload_threshold(watchdog.futile_reloads) + Duration::from_secs(1)
    }

    fn reload_of(verdict: Verdict) -> ReloadDecision {
        match verdict {
            Verdict::Reload(decision) => decision,
            other => panic!("expected a reload, got {other:?}"),
        }
    }

    #[test]
    fn the_watchdog_reloads_only_past_the_timeout() {
        let mut watchdog = ReloadWatchdog::default();
        assert_eq!(
            watchdog.on_tick(true, Duration::from_secs(59), beats(100)),
            Verdict::Watching
        );
        assert_eq!(
            watchdog.on_tick(true, HEARTBEAT_TIMEOUT, beats(100)),
            Verdict::Watching
        );
        assert_eq!(
            watchdog.on_tick(true, Duration::from_secs(61), beats(100)),
            Verdict::Reload(ReloadDecision {
                futile: false,
                next_threshold: HEARTBEAT_TIMEOUT,
            })
        );
    }

    #[test]
    fn a_parked_window_is_never_reloaded_however_long_it_is_silent() {
        let mut watchdog = ReloadWatchdog::default();
        for _ in 0..20 {
            assert_eq!(
                watchdog.on_tick(false, LONG_SILENCE, beats(0)),
                Verdict::Parked
            );
        }
    }

    #[test]
    fn a_park_clears_a_backoff_the_page_earned_before_it() {
        let mut watchdog = ReloadWatchdog::default();
        for _ in 0..4 {
            let silent = reload_threshold(watchdog.futile_reloads) + Duration::from_secs(1);
            watchdog.on_tick(true, silent, beats(0));
        }
        assert!(watchdog.futile_reloads > 0, "expected to be backed off");
        assert_eq!(
            watchdog.on_tick(false, LONG_SILENCE, beats(0)),
            Verdict::Parked
        );
        assert_eq!(watchdog.futile_reloads, 0);
        let decision = reload_of(watchdog.on_tick(true, Duration::from_secs(61), beats(0)));
        assert!(!decision.futile);
        assert_eq!(decision.next_threshold, HEARTBEAT_TIMEOUT);
    }

    #[test]
    fn two_windows_are_judged_independently() {
        let mut healthy = ReloadWatchdog::default();
        let mut broken = ReloadWatchdog::default();
        for _ in 0..3 {
            assert_eq!(
                healthy.on_tick(true, Duration::from_secs(5), beats(42)),
                Verdict::Watching
            );
            let silent = reload_threshold(broken.futile_reloads) + Duration::from_secs(1);
            assert!(matches!(
                broken.on_tick(true, silent, beats(0)),
                Verdict::Reload(_)
            ));
        }
        assert_eq!(healthy.futile_reloads, 0);
        assert!(broken.futile_reloads > 0);
    }

    #[test]
    fn a_reload_that_restores_the_heartbeat_keeps_the_base_interval() {
        let mut watchdog = ReloadWatchdog::default();
        for count in [10_u64, 25, 40] {
            let decision = reload_of(watchdog.on_tick(
                true,
                HEARTBEAT_TIMEOUT + Duration::from_secs(1),
                beats(count),
            ));
            assert!(!decision.futile);
            assert_eq!(decision.next_threshold, HEARTBEAT_TIMEOUT);
        }
    }

    #[test]
    fn reloads_that_never_restore_the_heartbeat_back_off_instead_of_thrashing() {
        let mut watchdog = ReloadWatchdog::default();
        let mut thresholds = Vec::new();
        for _ in 0..8 {
            let silent_for = reload_threshold(watchdog.futile_reloads) + Duration::from_secs(1);
            thresholds.push(reload_of(watchdog.on_tick(true, silent_for, beats(0))).next_threshold);
        }
        assert_eq!(
            thresholds,
            vec![
                HEARTBEAT_TIMEOUT,
                HEARTBEAT_TIMEOUT * 2,
                HEARTBEAT_TIMEOUT * 4,
                HEARTBEAT_TIMEOUT * 8,
                HEARTBEAT_TIMEOUT * 16,
                HEARTBEAT_TIMEOUT * 32,
                HEARTBEAT_TIMEOUT * 32,
                HEARTBEAT_TIMEOUT * 32,
            ]
        );
    }

    #[test]
    fn the_backoff_resets_as_soon_as_the_page_beats_again() {
        let mut watchdog = ReloadWatchdog::default();
        for _ in 0..4 {
            let silent_for = reload_threshold(watchdog.futile_reloads) + Duration::from_secs(1);
            watchdog.on_tick(true, silent_for, beats(0));
        }
        assert!(watchdog.futile_reloads > 0, "expected to be backed off");
        let silent_for = reload_threshold(watchdog.futile_reloads) + Duration::from_secs(1);
        let decision = reload_of(watchdog.on_tick(true, silent_for, beats(1)));
        assert!(!decision.futile);
        assert_eq!(decision.next_threshold, HEARTBEAT_TIMEOUT);
        assert_eq!(watchdog.futile_reloads, 0);
    }

    #[test]
    fn the_backoff_never_stops_retrying() {
        assert_eq!(
            reload_threshold(u32::MAX),
            reload_threshold(MAX_RELOAD_BACKOFF_DOUBLINGS)
        );
        assert!(reload_threshold(u32::MAX) <= Duration::from_secs(60 * 60));
    }

    #[test]
    fn one_windows_heartbeat_does_not_speak_for_another() {
        let beats = Heartbeats::default();
        beats.record("main", None, None);
        beats.record("main", None, None);
        let main = beats.read("main");
        let other = beats.read("window-0");
        assert_eq!(main.pulse.count, 2);
        assert_eq!(
            other.pulse.count, 0,
            "a window that never beat must read zero"
        );
        assert!(main.silent_for < Duration::from_secs(1));
        assert!(other.silent_for < Duration::from_secs(1));
    }

    #[test]
    fn a_window_that_is_gone_takes_its_heartbeat_with_it() {
        let beats = Heartbeats::default();
        beats.record("window-7", None, None);
        assert_eq!(beats.labels(), vec!["window-7".to_string()]);
        beats.forget("window-7");
        assert!(beats.labels().is_empty());
    }

    #[test]
    fn a_stale_beat_from_the_old_document_does_not_make_a_reload_succeed() {
        let mut watchdog = ReloadWatchdog::default();
        let first = reload_of(watchdog.on_tick(
            true,
            HEARTBEAT_TIMEOUT + Duration::from_secs(1),
            doc(10, "old"),
        ));
        assert!(!first.futile);
        let second = reload_of(watchdog.on_tick(true, past_threshold(&watchdog), doc(11, "old")));
        assert!(second.futile);
        assert_eq!(second.next_threshold, HEARTBEAT_TIMEOUT * 2);
    }

    #[test]
    fn a_beat_from_a_new_document_resets_the_backoff() {
        let mut watchdog = ReloadWatchdog::default();
        for _ in 0..4 {
            let silent = past_threshold(&watchdog);
            watchdog.on_tick(true, silent, doc(3, "old"));
        }
        assert!(watchdog.futile_reloads > 0, "expected to be backed off");
        let decision = reload_of(watchdog.on_tick(true, past_threshold(&watchdog), doc(4, "new")));
        assert!(!decision.futile);
        assert_eq!(decision.next_threshold, HEARTBEAT_TIMEOUT);
    }

    #[test]
    fn a_page_without_an_id_falls_back_to_the_beat_count() {
        let mut watchdog = ReloadWatchdog::default();
        reload_of(watchdog.on_tick(true, LONG_SILENCE, beats(5)));
        assert!(reload_of(watchdog.on_tick(true, LONG_SILENCE, beats(5))).futile);
        assert!(!reload_of(watchdog.on_tick(true, LONG_SILENCE, beats(6))).futile);
    }

    #[test]
    fn a_beat_records_the_document_and_what_the_page_reported() {
        let beats = Heartbeats::default();
        beats.record("main", Some("doc-1".into()), Some(false));
        let hidden = beats.read("main");
        assert_eq!(hidden.pulse.page.as_deref(), Some("doc-1"));
        assert!(hidden.page_reported_hidden);
        beats.record("main", Some("doc-1".into()), Some(true));
        assert!(!beats.read("main").page_reported_hidden);
    }

    #[test]
    fn a_page_that_reports_no_visibility_counts_as_visible() {
        let beats = Heartbeats::default();
        beats.record("main", None, None);
        let reading = beats.read("main");
        assert!(!reading.page_reported_hidden);
        assert_eq!(reading.pulse.page, None);
    }
}

#[cfg(test)]
mod probe_integration_tests {
    use super::*;
    use std::sync::{mpsc, Arc};

    const SECOND: Duration = Duration::from_secs(1);
    const WINDOW: &str = "window-7";
    const URL: &str = "https://user:password@example.test:8443/private/path?token=value#section";

    fn page_started(state: &WindowWatchdogs) {
        state.page_started(WINDOW, &tauri::Url::parse(URL).unwrap());
    }

    fn send_probe(state: &WindowWatchdogs, window: WindowState, now: Instant) {
        let queued = state.request_probe(WINDOW, window, now).unwrap();
        assert!(state.begin_probe(WINDOW, queued.id, now));
    }

    #[test]
    fn both_watchdogs_share_the_reload_barrier_and_retry_policy() {
        let state = WindowWatchdogs::default();
        let now = Instant::now();
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), Some(false), now);
        send_probe(&state, WindowState::Key, now);
        let timed_out_at = now + HEARTBEAT_TIMEOUT;
        let hang = state.wait_for_hangs(|| timed_out_at).pop().unwrap();
        let reload = hang.reload_id().unwrap();
        assert!(state.heartbeat_tick(WINDOW, true, timed_out_at).is_none());
        assert!(state.begin_reload(WINDOW, reload, timed_out_at));
        page_started(&state);
        assert!(state
            .request_probe(WINDOW, WindowState::Key, timed_out_at)
            .is_none());
        let too_soon = timed_out_at + HEARTBEAT_TIMEOUT - SECOND;
        assert!(state.heartbeat_tick(WINDOW, true, too_soon).is_none());
        let first_retry = timed_out_at + HEARTBEAT_TIMEOUT + SECOND;
        let retry = state.heartbeat_tick(WINDOW, true, first_retry).unwrap();
        assert!(!retry.decision.futile);
        assert!(state.begin_reload(WINDOW, retry.id, first_retry));
        page_started(&state);
        let second_retry = first_retry + HEARTBEAT_TIMEOUT + SECOND;
        let retry = state.heartbeat_tick(WINDOW, true, second_retry).unwrap();
        assert!(retry.decision.futile);
        assert!(state.begin_reload(WINDOW, retry.id, second_retry));
        page_started(&state);
        assert!(state
            .heartbeat_tick(WINDOW, true, second_retry + HEARTBEAT_TIMEOUT + SECOND)
            .is_none());
    }

    #[test]
    fn a_reload_without_a_commit_retries_while_the_window_is_parked() {
        let state = WindowWatchdogs::default();
        let now = Instant::now();
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), Some(false), now);
        send_probe(&state, WindowState::Key, now);
        let reload_at = now + HEARTBEAT_TIMEOUT;
        let hung = state.wait_for_hangs(|| reload_at).pop().unwrap();
        assert!(state.begin_reload(WINDOW, hung.reload_id().unwrap(), reload_at));
        assert!(state
            .heartbeat_tick(WINDOW, false, reload_at + HEARTBEAT_TIMEOUT - SECOND)
            .is_none());
        let retry_at = reload_at + HEARTBEAT_TIMEOUT + SECOND;
        let retry = state.heartbeat_tick(WINDOW, false, retry_at).unwrap();
        assert!(state.begin_reload(WINDOW, retry.id, retry_at));
        state.fail_reload(WINDOW, retry.id);
        let next_retry_at = retry_at + HEARTBEAT_TIMEOUT + SECOND;
        let retry = state.heartbeat_tick(WINDOW, false, next_retry_at).unwrap();
        assert!(retry.decision.futile);
        assert!(state.begin_reload(WINDOW, retry.id, next_retry_at));
        assert!(state
            .heartbeat_tick(WINDOW, false, next_retry_at + HEARTBEAT_TIMEOUT + SECOND)
            .is_none());
        page_started(&state);
        assert!(state
            .heartbeat_tick(
                WINDOW,
                false,
                next_retry_at + retry.decision.next_threshold + SECOND
            )
            .is_none());
    }

    #[test]
    fn a_probe_stuck_in_dispatch_does_not_reload_the_page() {
        let state = WindowWatchdogs::default();
        let now = Instant::now();
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), None, now);
        let probe = state.request_probe(WINDOW, WindowState::Key, now).unwrap();
        let stalled_at = now + WATCHDOG_TICK;
        let stalled = state.wait_for_hangs(|| stalled_at).pop().unwrap();
        assert_eq!(stalled.reload_id(), None);
        assert!(stalled.log_line().contains("dispatch stalled"));
        assert!(state.begin_probe(WINDOW, probe.id, stalled_at));
        state.finish_probe(WINDOW, probe.id, Some(stalled_at + SECOND));
        assert!(state
            .request_probe(WINDOW, WindowState::Key, stalled_at + SECOND)
            .is_some());
    }

    #[test]
    fn a_queued_reload_does_not_overtake_a_new_navigation() {
        let state = WindowWatchdogs::default();
        let now = Instant::now();
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), None, now);
        let late = now + HEARTBEAT_TIMEOUT + SECOND;
        let reload = state.heartbeat_tick(WINDOW, true, late).unwrap();
        page_started(&state);
        assert!(!state.begin_reload(WINDOW, reload.id, late));
    }

    #[test]
    fn a_stale_beat_cannot_make_a_loading_document_eligible() {
        let state = WindowWatchdogs::default();
        let now = Instant::now();
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), None, now);
        let late = now + HEARTBEAT_TIMEOUT + SECOND;
        let reload = state.heartbeat_tick(WINDOW, true, late).unwrap();
        state.record_at(WINDOW, Some("first".into()), None, late);
        assert!(state
            .request_probe(WINDOW, WindowState::Key, late)
            .is_none());
        assert!(state.begin_reload(WINDOW, reload.id, late));
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), None, late);
        assert!(state
            .request_probe(WINDOW, WindowState::Key, late)
            .is_none());
        state.record_at(WINDOW, Some("second".into()), None, late);
        assert!(state
            .request_probe(WINDOW, WindowState::Key, late)
            .is_some());
    }

    #[test]
    fn the_deadline_worker_wakes_and_reports_while_a_tick_is_blocked() {
        let state = Arc::new(WindowWatchdogs::default());
        let now = Instant::now();
        let later = now + HEARTBEAT_TIMEOUT;
        let (resume_tick, paused_tick) = mpsc::channel();
        let (waiting, worker_started) = mpsc::channel();
        let (report, report_received) = mpsc::channel();
        let tick_state = state.clone();
        let blocked_tick = std::thread::spawn(move || {
            let hidden = tick_state.reported_hidden(WINDOW);
            paused_tick.recv()?;
            tick_state.heartbeat_tick(WINDOW, !hidden, later);
            Ok::<_, mpsc::RecvError>(())
        });
        let worker_state = state.clone();
        let clock = Arc::new(Mutex::new(now));
        let worker_clock = clock.clone();
        let worker = std::thread::spawn(move || {
            let hangs = worker_state.wait_for_hangs(|| {
                waiting.send(()).unwrap();
                *worker_clock.lock().unwrap()
            });
            report.send(hangs[0].log_line()).unwrap();
        });
        worker_started.recv_timeout(SECOND).unwrap();
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), Some(false), now);
        send_probe(&state, WindowState::Key, now);
        {
            let _beats = state.beats.lock().unwrap();
            *clock.lock().unwrap() = later;
            state.deadlines_changed.notify_one();
        }
        let line = report_received.recv_timeout(SECOND);
        resume_tick.send(()).unwrap();
        blocked_tick.join().unwrap().unwrap();
        assert!(line.unwrap().contains("page probe timeout"));
        worker.join().unwrap();
    }

    #[test]
    fn the_hang_line_uses_only_the_origin_and_the_actual_last_beat() {
        let state = WindowWatchdogs::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(3600);
        page_started(&state);
        state.record_at(WINDOW, Some("first".into()), Some(false), now);
        assert!(state.heartbeat_tick(WINDOW, false, later).is_none());
        send_probe(&state, WindowState::Parked, later);
        let judged_at = later + WATCHDOG_TICK;
        let hang = state.wait_for_hangs(|| judged_at).pop().unwrap();
        assert_eq!(hang.log_line(), format!(
            "[Tauri] WKWebView page probe timeout for {WINDOW}: origin=https://example.test:8443 probe_wait={:.1}s heartbeat_silence={:.1}s last_visibility=hidden window=Parked; reloading",
            WATCHDOG_TICK.as_secs_f64(), (judged_at - now).as_secs_f64(),
        ));
    }
}
