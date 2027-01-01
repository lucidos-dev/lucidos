use std::time::{Duration, Instant};

use crate::crash_watchdog::MAX_RELOAD_BACKOFF_DOUBLINGS;

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const PARKED_PROBE_INTERVAL: Duration = Duration::from_secs(5 * 60);
const PROBE_RELOAD_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowState {
    Parked,
    Watched,
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Probe {
    pub(crate) id: u64,
    pub(crate) stage_started_at: Instant,
    pub(crate) window: WindowState,
}

impl Probe {
    fn deadline(self) -> Instant {
        self.stage_started_at + PROBE_TIMEOUT
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HangAction {
    DispatchStalled,
    Reload,
    CoolingDownUntil(Instant),
}

#[derive(Default)]
enum Phase {
    #[default]
    AwaitingBeat,
    Ready {
        parked_due_at: Instant,
    },
    Queued {
        probe: Probe,
        stall_reported: bool,
    },
    Pending(Probe),
}

#[derive(Default)]
pub(crate) struct ProbeWatchdog {
    phase: Phase,
    cooldown_until: Option<Instant>,
    backoff_doublings: u32,
}

impl ProbeWatchdog {
    pub(crate) fn invalidate(&mut self) {
        self.phase = Phase::AwaitingBeat;
    }

    pub(crate) fn beat(&mut self, now: Instant) {
        if matches!(self.phase, Phase::AwaitingBeat) {
            self.ready_after(now);
        }
    }

    pub(crate) fn enqueue(&mut self, now: Instant, window: WindowState, id: u64) -> Option<Probe> {
        let Phase::Ready { parked_due_at } = self.phase else {
            return None;
        };
        if window == WindowState::Parked && now < parked_due_at {
            return None;
        }
        let probe = Probe {
            id,
            stage_started_at: now,
            window,
        };
        self.phase = Phase::Queued {
            probe,
            stall_reported: false,
        };
        Some(probe)
    }

    pub(crate) fn begin(&mut self, id: u64, now: Instant) -> Option<Probe> {
        let Phase::Queued { probe, .. } = self.phase else {
            return None;
        };
        if id != probe.id {
            return None;
        }
        let sent = Probe {
            stage_started_at: now,
            ..probe
        };
        self.phase = Phase::Pending(sent);
        Some(sent)
    }

    pub(crate) fn answer(&mut self, id: u64, now: Instant) -> bool {
        let Phase::Pending(probe) = self.phase else {
            return false;
        };
        if now >= probe.deadline() || !self.cancel(id) {
            return false;
        }
        self.cooldown_until = None;
        self.backoff_doublings = 0;
        true
    }

    pub(crate) fn cancel(&mut self, id: u64) -> bool {
        let probe = match self.phase {
            Phase::Queued { probe, .. } | Phase::Pending(probe) => probe,
            _ => return false,
        };
        if probe.id != id {
            return false;
        }
        self.ready_after(probe.stage_started_at);
        true
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Queued {
                probe,
                stall_reported: false,
            }
            | Phase::Pending(probe) => Some(probe.deadline()),
            _ => None,
        }
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Option<(Probe, HangAction)> {
        let probe = match self.phase {
            Phase::Queued {
                probe,
                ref mut stall_reported,
            } if !*stall_reported && now >= probe.deadline() => {
                *stall_reported = true;
                return Some((probe, HangAction::DispatchStalled));
            }
            Phase::Pending(probe) if now >= probe.deadline() => probe,
            _ => return None,
        };
        self.ready_after(probe.stage_started_at);
        if let Some(until) = self.cooldown_until.filter(|until| now < *until) {
            return Some((probe, HangAction::CoolingDownUntil(until)));
        }
        self.cooldown_until = Some(now + PROBE_RELOAD_COOLDOWN * (1 << self.backoff_doublings));
        self.backoff_doublings = (self.backoff_doublings + 1).min(MAX_RELOAD_BACKOFF_DOUBLINGS);
        Some((probe, HangAction::Reload))
    }

    fn ready_after(&mut self, now: Instant) {
        self.phase = Phase::Ready {
            parked_due_at: now + PARKED_PROBE_INTERVAL,
        };
    }
}

pub(crate) fn deadline_wait(
    now: Instant,
    deadlines: impl IntoIterator<Item = Instant>,
) -> Option<Duration> {
    deadlines
        .into_iter()
        .min()
        .map(|deadline| deadline.saturating_duration_since(now))
}

#[cfg(test)]
mod tests {
    use super::*;

    impl ProbeWatchdog {
        fn request(&mut self, now: Instant, window: WindowState, id: u64) -> Option<Probe> {
            self.enqueue(now, window, id)?;
            self.begin(id, now)
        }
    }

    fn eligible(now: Instant) -> ProbeWatchdog {
        let mut watchdog = ProbeWatchdog::default();
        watchdog.beat(now);
        watchdog
    }

    #[test]
    fn an_answering_parked_page_never_times_out() {
        let now = Instant::now();
        let mut watchdog = eligible(now);
        for id in 1..=12 {
            let sent_at = now + PARKED_PROBE_INTERVAL * id;
            let probe = watchdog
                .request(sent_at, WindowState::Parked, id.into())
                .unwrap();
            assert!(watchdog.answer(probe.id, sent_at));
            assert_eq!(watchdog.expire(probe.deadline()), None);
        }
    }

    #[test]
    fn a_silent_page_times_out_in_each_window_state() {
        let now = Instant::now();
        for window in [WindowState::Parked, WindowState::Watched, WindowState::Key] {
            let mut watchdog = eligible(now);
            let probe = watchdog
                .request(now + PARKED_PROBE_INTERVAL, window, 1)
                .unwrap();
            let deadline = probe.deadline();
            assert_eq!(watchdog.expire(deadline - Duration::from_millis(1)), None);
            assert_eq!(watchdog.expire(deadline), Some((probe, HangAction::Reload)));
            assert_eq!(watchdog.expire(deadline), None);
        }
    }

    #[test]
    fn focus_probes_immediately_without_duplicating_a_pending_probe() {
        let now = Instant::now();
        let mut watchdog = eligible(now);
        assert!(watchdog.request(now, WindowState::Parked, 1).is_none());
        let probe = watchdog.request(now, WindowState::Key, 2).unwrap();
        assert!(watchdog.request(now, WindowState::Key, 3).is_none());
        assert_eq!(watchdog.deadline(), Some(now + PROBE_TIMEOUT));
        assert_eq!(
            watchdog.expire(probe.deadline()),
            Some((probe, HangAction::Reload))
        );
        watchdog.invalidate();
        assert!(watchdog
            .request(probe.deadline(), WindowState::Key, 4)
            .is_none());
    }

    #[test]
    fn probes_are_independent_between_windows() {
        let now = Instant::now();
        let mut healthy = eligible(now);
        let mut silent = eligible(now);
        let answer = healthy.request(now, WindowState::Watched, 1).unwrap();
        let no_answer = silent.request(now, WindowState::Watched, 2).unwrap();
        assert!(healthy.answer(answer.id, now));
        assert_eq!(healthy.expire(answer.deadline()), None);
        assert_eq!(
            silent.expire(no_answer.deadline()),
            Some((no_answer, HangAction::Reload))
        );
    }

    #[test]
    fn cooldown_doubles_to_the_cap_across_parking_and_refocus() {
        let mut now = Instant::now();
        let mut watchdog = eligible(now);
        let mut id = 0;
        for reloads in 0..MAX_RELOAD_BACKOFF_DOUBLINGS + 3 {
            id += 1;
            let probe = watchdog.request(now, WindowState::Key, id).unwrap();
            let deadline = probe.deadline();
            assert_eq!(watchdog.expire(deadline), Some((probe, HangAction::Reload)));
            let until =
                deadline + PROBE_RELOAD_COOLDOWN * (1 << reloads.min(MAX_RELOAD_BACKOFF_DOUBLINGS));
            watchdog.invalidate();
            watchdog.beat(deadline);
            assert!(watchdog
                .request(deadline, WindowState::Parked, id + 1)
                .is_none());
            id += 1;
            let early = watchdog
                .request(
                    until - PROBE_TIMEOUT - Duration::from_millis(1),
                    WindowState::Key,
                    id,
                )
                .unwrap();
            assert_eq!(
                watchdog.expire(early.deadline()),
                Some((early, HangAction::CoolingDownUntil(until)))
            );
            now = until - PROBE_TIMEOUT;
        }
    }

    #[test]
    fn only_an_answer_to_a_current_probe_resets_the_cooldown() {
        let now = Instant::now();
        let mut watchdog = eligible(now);
        let old = watchdog.request(now, WindowState::Key, 1).unwrap();
        let reloaded_at = old.deadline();
        watchdog.expire(reloaded_at);
        watchdog.invalidate();
        watchdog.beat(reloaded_at);
        let healthy = watchdog.request(reloaded_at, WindowState::Key, 2).unwrap();
        assert!(!watchdog.answer(old.id, reloaded_at));
        assert!(watchdog.answer(healthy.id, reloaded_at));
        let hung = watchdog.request(reloaded_at, WindowState::Key, 3).unwrap();
        assert_eq!(
            watchdog.expire(hung.deadline()),
            Some((hung, HangAction::Reload))
        );
        assert_eq!(
            watchdog.cooldown_until,
            Some(hung.deadline() + PROBE_RELOAD_COOLDOWN)
        );
    }

    #[test]
    fn navigation_cancels_the_pending_probe_and_requires_a_new_beat() {
        let now = Instant::now();
        let mut watchdog = ProbeWatchdog::default();
        assert!(watchdog.request(now, WindowState::Key, 1).is_none());
        watchdog.beat(now);
        let old = watchdog.request(now, WindowState::Key, 2).unwrap();
        watchdog.invalidate();
        assert!(!watchdog.answer(old.id, now));
        assert_eq!(watchdog.deadline(), None);
        assert!(watchdog
            .request(old.deadline(), WindowState::Key, 3)
            .is_none());
        watchdog.beat(old.deadline());
        assert!(watchdog
            .request(old.deadline(), WindowState::Key, 4)
            .is_some());
    }

    #[test]
    fn a_stalled_dispatch_reports_once_and_gets_a_full_response_interval() {
        let now = Instant::now();
        let mut watchdog = eligible(now);
        let queued = watchdog.enqueue(now, WindowState::Key, 1).unwrap();
        assert_eq!(watchdog.deadline(), Some(queued.deadline()));
        assert_eq!(
            watchdog.expire(queued.deadline()),
            Some((queued, HangAction::DispatchStalled))
        );
        assert_eq!(watchdog.deadline(), None);
        let dispatched_at = queued.deadline() + PROBE_TIMEOUT;
        assert_eq!(watchdog.expire(dispatched_at), None);
        let sent = watchdog.begin(queued.id, dispatched_at).unwrap();
        assert_eq!(watchdog.deadline(), Some(dispatched_at + PROBE_TIMEOUT));
        assert_eq!(watchdog.expire(dispatched_at), None);
        assert_eq!(
            watchdog.expire(sent.deadline()),
            Some((sent, HangAction::Reload))
        );
    }

    #[test]
    fn an_answer_after_the_deadline_does_not_hide_a_hang() {
        let now = Instant::now();
        let mut watchdog = eligible(now);
        let probe = watchdog.request(now, WindowState::Key, 1).unwrap();
        assert!(!watchdog.answer(probe.id, probe.deadline()));
        assert_eq!(
            watchdog.expire(probe.deadline()),
            Some((probe, HangAction::Reload))
        );
    }

    #[test]
    fn a_transport_error_leaves_no_pending_deadline() {
        let now = Instant::now();
        let mut watchdog = eligible(now);
        let probe = watchdog.request(now, WindowState::Key, 1).unwrap();
        assert!(watchdog.cancel(probe.id));
        assert_eq!(watchdog.expire(probe.deadline()), None);
        assert!(watchdog
            .request(probe.deadline(), WindowState::Key, 2)
            .is_some());
    }

    #[test]
    fn parked_ticks_do_not_keep_the_window_awake() {
        let now = Instant::now();
        let mut watchdog = eligible(now);
        let first = watchdog.request(now, WindowState::Watched, 1).unwrap();
        assert!(watchdog.answer(first.id, now));
        for secs in 1..PARKED_PROBE_INTERVAL.as_secs() {
            let tick = now + Duration::from_secs(secs);
            watchdog.beat(tick);
            assert!(watchdog.request(tick, WindowState::Parked, 2).is_none());
        }
        assert!(watchdog
            .request(now + PARKED_PROBE_INTERVAL, WindowState::Parked, 2)
            .is_some());
    }

    #[test]
    fn the_earliest_deadline_bounds_the_wait_independently_of_ticks() {
        let now = Instant::now();
        let early = now + PROBE_TIMEOUT / 2;
        let late = now + PROBE_TIMEOUT;
        assert_eq!(deadline_wait(now, [late, early]), Some(PROBE_TIMEOUT / 2));
        assert_eq!(deadline_wait(late, [early]), Some(Duration::ZERO));
        assert_eq!(deadline_wait(now, []), None);
    }
}
