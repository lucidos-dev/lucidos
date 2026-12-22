use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lucidos_engine::log_legacy;
use tokio::runtime::Handle;

const TICK_MS: u64 = 200;
const STALL_THRESHOLD_MS: u64 = 500;
const OS_GAP_THRESHOLD_MS: u64 = 400;
/// The OS thread kicks the runtime once the Tokio heartbeat is this stale.
/// The rescued tick is then at least `STALL_THRESHOLD_MS` late, so it is
/// still logged.
const KICK_AFTER_MS: u64 = TICK_MS + STALL_THRESHOLD_MS;
const BUSY_THRESHOLD_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StallCause {
    TokioStarvation,
    ProcessStall,
}

impl StallCause {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            StallCause::TokioStarvation => "tokio_starvation",
            StallCause::ProcessStall => "process_stall",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeReport {
    /// The Tokio heartbeat fired late. `rescued` marks a starvation stall the
    /// watchdog's kick ended.
    Stall {
        late_ms: u64,
        cause: StallCause,
        rescued: bool,
    },
    /// A worker stayed unparked for about `busy_ms`, then parked. The figure
    /// has `TICK_MS` resolution and may span many short polls.
    WorkerBusy { busy_ms: u64 },
}

impl fmt::Display for ProbeReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeReport::Stall {
                late_ms,
                cause,
                rescued,
            } => {
                write!(
                    f,
                    "[Runtime] reactor stall detected: late={late_ms}ms cause={}",
                    cause.as_str()
                )?;
                if *rescued {
                    f.write_str(" rescued=true")?;
                }
                Ok(())
            }
            ProbeReport::WorkerBusy { busy_ms } => {
                write!(f, "[Runtime] worker busy without parking: ~{busy_ms}ms")
            }
        }
    }
}

struct HeartbeatState {
    /// Elapsed ms since boot when the OS heartbeat thread last observed a sleep
    /// gap >= `OS_GAP_THRESHOLD_MS`. Published with `Release` before updating
    /// `last_tick_ms`. A Tokio reader that `Acquire`-loads `last_tick_ms` first
    /// sees any gap recorded by an earlier OS wake.
    last_os_gap_at_ms: AtomicU64,
    last_tick_ms: AtomicU64,
    /// Elapsed ms since boot of the last Tokio heartbeat tick.
    last_tokio_tick_ms: AtomicU64,
    /// Set while a watchdog no-op is queued. The no-op clears it, so at most
    /// one kick is ever outstanding.
    kick_pending: AtomicBool,
    /// Set by a kick, consumed by the next Tokio tick to mark it rescued.
    kicked_since_tick: AtomicBool,
    /// Stops both heartbeats at their next wake.
    stopped: AtomicBool,
}

impl HeartbeatState {
    fn new(now_ms: u64) -> Self {
        Self {
            last_os_gap_at_ms: AtomicU64::new(0),
            last_tick_ms: AtomicU64::new(now_ms),
            last_tokio_tick_ms: AtomicU64::new(now_ms),
            kick_pending: AtomicBool::new(false),
            kicked_since_tick: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }

    /// Record an OS heartbeat wake. Returns whether the OS thread saw its own
    /// sleep gap, which marks a process pause.
    fn record_os_tick(&self, prev_ms: u64, now_ms: u64) -> bool {
        let os_gap = now_ms.saturating_sub(prev_ms) >= OS_GAP_THRESHOLD_MS;
        if os_gap {
            self.last_os_gap_at_ms.store(now_ms, Ordering::Release);
        }
        self.last_tick_ms.store(now_ms, Ordering::Release);
        os_gap
    }

    /// One OS heartbeat wake. Returns true when the caller must spawn the
    /// watchdog no-op, which then calls [`Self::kick_ran`].
    ///
    /// A wake that saw its own sleep gap never kicks: the whole process was
    /// paused, and Tokio is about to wake by itself.
    fn os_tick(&self, prev_ms: u64, now_ms: u64) -> bool {
        if self.record_os_tick(prev_ms, now_ms) {
            return false;
        }
        let tokio_stale =
            now_ms.saturating_sub(self.last_tokio_tick_ms.load(Ordering::Acquire)) >= KICK_AFTER_MS;
        if !tokio_stale
            || self
                .kick_pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return false;
        }
        self.kicked_since_tick.store(true, Ordering::Release);
        true
    }

    fn kick_ran(&self) {
        self.kick_pending.store(false, Ordering::Release);
    }

    fn snapshot_for_tokio(&self) -> (u64, u64) {
        let last_tick = self.last_tick_ms.load(Ordering::Acquire);
        let last_os_gap = self.last_os_gap_at_ms.load(Ordering::Acquire);
        (last_tick, last_os_gap)
    }

    /// One Tokio heartbeat wake. Returns the stall to report, if any.
    fn tokio_tick(&self, prev_ms: u64, now_ms: u64) -> Option<ProbeReport> {
        self.last_tokio_tick_ms.store(now_ms, Ordering::Release);
        let kicked = self.kicked_since_tick.swap(false, Ordering::AcqRel);
        let (last_tick, last_os_gap) = self.snapshot_for_tokio();
        classify_stall(prev_ms, now_ms, last_tick, last_os_gap).map(|(late_ms, cause)| {
            ProbeReport::Stall {
                late_ms,
                cause,
                rescued: kicked && cause == StallCause::TokioStarvation,
            }
        })
    }
}

/// Classify a Tokio timer wake over `[prev_tokio_ms, now_ms]`.
/// Returns `None` when the timer was not late by at least `STALL_THRESHOLD_MS`.
pub(crate) fn classify_stall(
    prev_tokio_ms: u64,
    now_ms: u64,
    last_tick_ms: u64,
    last_os_gap_at_ms: u64,
) -> Option<(u64, StallCause)> {
    let late_ms = now_ms.saturating_sub(prev_tokio_ms).saturating_sub(TICK_MS);
    if late_ms < STALL_THRESHOLD_MS {
        return None;
    }
    let os_stalled = now_ms.saturating_sub(last_tick_ms) >= OS_GAP_THRESHOLD_MS
        || (last_os_gap_at_ms > 0 && last_os_gap_at_ms >= prev_tokio_ms);
    let cause = if os_stalled {
        StallCause::ProcessStall
    } else {
        StallCause::TokioStarvation
    };
    Some((late_ms, cause))
}

/// A worker's park/unpark count and when the OS thread first saw it.
#[derive(Clone, Copy)]
struct WorkerSample {
    park_unpark_count: u64,
    seen_since_ms: u64,
}

/// Tracks how long each worker stays unparked, from Tokio's stable
/// `worker_park_unpark_count`. An even count means the worker is running.
#[derive(Default)]
struct BusyTracker {
    workers: Vec<Option<WorkerSample>>,
}

impl BusyTracker {
    /// Feed one OS tick's counts, indexed by worker. Returns the busy spans
    /// that ended since the last tick and lasted at least `BUSY_THRESHOLD_MS`.
    fn observe(&mut self, now_ms: u64, counts: impl IntoIterator<Item = u64>) -> Vec<u64> {
        let mut ended = Vec::new();
        for (index, count) in counts.into_iter().enumerate() {
            if self.workers.len() <= index {
                self.workers.resize(index + 1, None);
            }
            let slot = &mut self.workers[index];
            match slot {
                Some(sample) if sample.park_unpark_count == count => {}
                Some(sample) => {
                    let busy_ms = now_ms.saturating_sub(sample.seen_since_ms);
                    if sample.park_unpark_count % 2 == 0 && busy_ms >= BUSY_THRESHOLD_MS {
                        ended.push(busy_ms);
                    }
                    *sample = WorkerSample {
                        park_unpark_count: count,
                        seen_since_ms: now_ms,
                    };
                }
                None => {
                    *slot = Some(WorkerSample {
                        park_unpark_count: count,
                        seen_since_ms: now_ms,
                    });
                }
            }
        }
        ended
    }
}

type ReportSink = Arc<dyn Fn(ProbeReport) + Send + Sync>;

/// Spawn the paired Tokio + OS-thread heartbeat stall detector and watchdog.
///
/// It logs a 200ms Tokio timer that fires more than 500ms late, and a worker
/// that stays unparked for about a second. When the Tokio heartbeat is 700ms
/// stale, the OS thread spawns one no-op onto the runtime. That wakes an idle
/// worker, which then turns the I/O and timer driver a long poll had
/// orphaned (ADR 0923).
pub(crate) fn spawn() {
    let sink: ReportSink = Arc::new(|report| log_legacy!("{report}"));
    start(&Handle::current(), sink);
}

/// Start the probe on `handle`. Production runs it for the life of the
/// process; tests stop it through the returned state.
fn start(handle: &Handle, sink: ReportSink) -> Arc<HeartbeatState> {
    let boot = Instant::now();
    let elapsed_ms = move || boot.elapsed().as_millis() as u64;
    let state = Arc::new(HeartbeatState::new(elapsed_ms()));

    let os_state = Arc::clone(&state);
    let os_sink = Arc::clone(&sink);
    let os_handle = handle.clone();
    let _ = std::thread::Builder::new()
        .name("os-heartbeat".into())
        .spawn(move || {
            let metrics = os_handle.metrics();
            let mut busy = BusyTracker::default();
            let mut prev = elapsed_ms();
            while !os_state.stopped.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(TICK_MS));
                let now = elapsed_ms();
                if os_state.os_tick(prev, now) {
                    let kicked = Arc::clone(&os_state);
                    drop(os_handle.spawn(async move { kicked.kick_ran() }));
                }
                let counts =
                    (0..metrics.num_workers()).map(|w| metrics.worker_park_unpark_count(w));
                for busy_ms in busy.observe(now, counts) {
                    os_sink(ProbeReport::WorkerBusy { busy_ms });
                }
                prev = now;
            }
        });

    let tokio_state = Arc::clone(&state);
    handle.spawn(async move {
        let mut prev = elapsed_ms();
        while !tokio_state.stopped.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
            let now = elapsed_ms();
            if let Some(report) = tokio_state.tokio_tick(prev, now) {
                sink(report);
            }
            prev = now;
        }
    });

    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_tick_stays_silent() {
        assert_eq!(classify_stall(1_000, 1_210, 1_200, 0), None);
        assert_eq!(classify_stall(1_000, 1_699, 1_600, 0), None);
    }

    #[test]
    fn late_tokio_with_fresh_os_heartbeat_is_tokio_starvation() {
        assert_eq!(
            classify_stall(1_000, 3_200, 3_150, 0),
            Some((2_000, StallCause::TokioStarvation))
        );
        // An older OS gap from before prev_tokio_ms does not mask a new Tokio stall.
        assert_eq!(
            classify_stall(5_000, 7_200, 7_150, 3_200),
            Some((2_000, StallCause::TokioStarvation))
        );
    }

    #[test]
    fn first_tick_tokio_starvation_does_not_collide_with_zero_sentinel() {
        assert_eq!(
            classify_stall(0, 800, 800, 0),
            Some((600, StallCause::TokioStarvation))
        );
    }

    #[test]
    fn process_pause_when_tokio_wakes_first_is_process_stall() {
        // Process paused at t=1_000..3_200; Tokio wakes first while last_tick_ms is still 1_000.
        assert_eq!(
            classify_stall(1_000, 3_200, 1_000, 0),
            Some((2_000, StallCause::ProcessStall))
        );
    }

    #[test]
    fn process_pause_when_os_thread_wakes_first_is_process_stall() {
        // Process paused at t=1_000..3_200; OS thread wakes at 3_199 and publishes both atomics.
        let state = HeartbeatState::new(0);
        state.last_tick_ms.store(1_000, Ordering::Release);
        state.record_os_tick(1_000, 3_199);

        let (last_tick, last_os_gap) = state.snapshot_for_tokio();
        assert_eq!(
            classify_stall(1_000, 3_200, last_tick, last_os_gap),
            Some((2_000, StallCause::ProcessStall))
        );
    }

    #[test]
    fn process_pause_interleaved_after_gap_publish_before_tick_publish_is_process_stall() {
        // OS thread published last_os_gap_at_ms=3_199, then was preempted before updating last_tick_ms=1_000.
        let state = HeartbeatState::new(0);
        state.last_tick_ms.store(1_000, Ordering::Release);
        state.last_os_gap_at_ms.store(3_199, Ordering::Release);

        let (last_tick, last_os_gap) = state.snapshot_for_tokio();
        assert_eq!(
            classify_stall(1_000, 3_200, last_tick, last_os_gap),
            Some((2_000, StallCause::ProcessStall))
        );
    }

    #[test]
    fn stale_heartbeat_kicks_once_until_the_no_op_runs() {
        let state = HeartbeatState::new(1_000);
        assert!(
            !state.os_tick(1_000, 1_200),
            "a fresh heartbeat never kicks"
        );
        assert!(
            !state.os_tick(1_200, 1_699),
            "699ms stale is below the kick line"
        );
        assert!(
            state.os_tick(1_699, 1_700),
            "700ms stale with no kick pending kicks"
        );
        assert!(
            !state.os_tick(1_700, 1_900),
            "a pending kick blocks a second one"
        );
        state.kick_ran();
        assert!(
            state.os_tick(1_900, 2_100),
            "after the no-op ran, a stale tick kicks again"
        );
    }

    #[test]
    fn rescued_tick_is_logged_as_rescued_starvation() {
        let state = HeartbeatState::new(1_000);
        assert!(state.os_tick(1_600, 1_800));
        assert!(!state.os_tick(1_800, 2_000));
        state.kick_ran();
        assert_eq!(
            state.tokio_tick(1_000, 2_050),
            Some(ProbeReport::Stall {
                late_ms: 850,
                cause: StallCause::TokioStarvation,
                rescued: true,
            })
        );
        assert_eq!(
            state.tokio_tick(2_050, 2_250),
            None,
            "the next tick is on time"
        );
    }

    #[test]
    fn unkicked_starvation_is_not_marked_rescued() {
        let state = HeartbeatState::new(1_000);
        state.record_os_tick(3_000, 3_150);
        assert_eq!(
            state.tokio_tick(1_000, 3_200),
            Some(ProbeReport::Stall {
                late_ms: 2_000,
                cause: StallCause::TokioStarvation,
                rescued: false,
            })
        );
    }

    #[test]
    fn process_pause_with_os_thread_waking_first_never_kicks() {
        let state = HeartbeatState::new(1_000);
        assert!(!state.os_tick(1_000, 3_199), "an OS sleep gap never kicks");
        assert!(!state.kick_pending.load(Ordering::Acquire));
        assert_eq!(
            state.tokio_tick(1_000, 3_200),
            Some(ProbeReport::Stall {
                late_ms: 2_000,
                cause: StallCause::ProcessStall,
                rescued: false,
            })
        );
    }

    #[test]
    fn process_pause_with_tokio_waking_first_never_kicks() {
        let state = HeartbeatState::new(1_000);
        assert_eq!(
            state.tokio_tick(1_000, 3_200),
            Some(ProbeReport::Stall {
                late_ms: 2_000,
                cause: StallCause::ProcessStall,
                rescued: false,
            })
        );
        assert!(!state.os_tick(1_000, 3_201), "an OS sleep gap never kicks");
        assert!(!state.kick_pending.load(Ordering::Acquire));
    }

    #[test]
    fn a_kick_after_a_process_pause_keeps_the_stall_a_process_stall() {
        // The OS thread saw the pause, then Tokio stayed late into its next tick.
        let state = HeartbeatState::new(1_000);
        assert!(!state.os_tick(1_000, 3_199));
        assert!(state.os_tick(3_199, 3_399));
        assert_eq!(
            state.tokio_tick(1_000, 3_400),
            Some(ProbeReport::Stall {
                late_ms: 2_200,
                cause: StallCause::ProcessStall,
                rescued: false,
            })
        );
    }

    #[test]
    fn busy_tracker_reports_a_long_unparked_span_once_when_the_worker_parks() {
        let mut busy = BusyTracker::default();
        assert!(busy.observe(0, [1]).is_empty(), "first sample only records");
        assert!(busy.observe(200, [2]).is_empty(), "the worker unparked");
        assert!(
            busy.observe(1_000, [3]).is_empty(),
            "800ms unparked is below the threshold"
        );
        assert!(busy.observe(1_200, [4]).is_empty());
        assert!(
            busy.observe(2_400, [4]).is_empty(),
            "still running: no report yet"
        );
        assert_eq!(
            busy.observe(2_600, [5]),
            vec![1_400],
            "reported when it parks"
        );
        assert!(busy.observe(2_800, [5]).is_empty(), "reported only once");
    }

    #[test]
    fn busy_tracker_ignores_long_parked_spans_and_tracks_workers_apart() {
        let mut busy = BusyTracker::default();
        assert!(busy.observe(0, [1, 2]).is_empty());
        assert!(busy.observe(1_500, [1, 2]).is_empty());
        assert_eq!(
            busy.observe(1_700, [2, 3]),
            vec![1_700],
            "worker 0 was parked, so only worker 1's span counts"
        );
    }

    #[test]
    fn reports_render_the_diagnostic_log_lines() {
        let stall = |rescued| ProbeReport::Stall {
            late_ms: 640,
            cause: StallCause::TokioStarvation,
            rescued,
        };
        assert_eq!(
            stall(false).to_string(),
            "[Runtime] reactor stall detected: late=640ms cause=tokio_starvation"
        );
        assert_eq!(
            stall(true).to_string(),
            "[Runtime] reactor stall detected: late=640ms cause=tokio_starvation rescued=true"
        );
        assert_eq!(
            ProbeReport::WorkerBusy { busy_ms: 2_000 }.to_string(),
            "[Runtime] worker busy without parking: ~2000ms"
        );
    }

    mod orphaned_driver {
        use super::super::*;
        use std::sync::Mutex;

        const BLOCK: Duration = Duration::from_secs(2);

        fn two_worker_runtime() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("runtime builds")
        }

        /// One task wakes from a timer and blocks its worker for `BLOCK`. A
        /// 50ms-later timer, armed before the block, reports how late it was.
        ///
        /// The driver-owning worker wakes with one task, so in Tokio 1.49 it
        /// notifies nobody, and no worker turns the driver while it blocks.
        async fn second_timer_delay() -> Duration {
            let blocker = tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                std::thread::sleep(BLOCK);
            });
            let timer = tokio::spawn(async {
                let armed = Instant::now();
                tokio::time::sleep(Duration::from_millis(150)).await;
                armed.elapsed().saturating_sub(Duration::from_millis(150))
            });
            let delay = timer.await.expect("timer task joins");
            blocker.await.expect("blocker task joins");
            delay
        }

        #[test]
        fn without_the_watchdog_a_long_poll_freezes_every_timer() {
            let rt = two_worker_runtime();
            let delay = rt.block_on(second_timer_delay());
            assert!(
                delay > Duration::from_millis(1_500),
                "Tokio left the driver unturned during the poll: {delay:?}"
            );
        }

        #[test]
        fn the_watchdog_turns_the_driver_and_reports_the_poll() {
            let rt = two_worker_runtime();
            let reports = Arc::new(Mutex::new(Vec::new()));
            let collected = Arc::clone(&reports);
            let sink: ReportSink = Arc::new(move |report| collected.lock().unwrap().push(report));
            let state = start(rt.handle(), sink);

            let delay = rt.block_on(async {
                // Start right after a heartbeat tick, so the blocker's timer
                // never shares a driver turn with the heartbeat's.
                let seen = state.last_tokio_tick_ms.load(Ordering::Acquire);
                while state.last_tokio_tick_ms.load(Ordering::Acquire) == seen {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let delay = second_timer_delay().await;
                // Let the OS thread see the blocked worker park.
                tokio::time::sleep(Duration::from_millis(3 * TICK_MS)).await;
                delay
            });
            state.stopped.store(true, Ordering::Release);

            assert!(
                delay < Duration::from_millis(1_050),
                "the watchdog let the timer wait {delay:?}"
            );
            let reports = reports.lock().unwrap().clone();
            let stalls: Vec<_> = reports
                .iter()
                .filter(|r| matches!(r, ProbeReport::Stall { .. }))
                .collect();
            assert!(
                matches!(
                    stalls.as_slice(),
                    [ProbeReport::Stall {
                        late_ms: 500..,
                        cause: StallCause::TokioStarvation,
                        rescued: true,
                    }]
                ),
                "one rescued starvation stall: {reports:?}"
            );
            let busy: Vec<u64> = reports
                .iter()
                .filter_map(|r| match r {
                    ProbeReport::WorkerBusy { busy_ms } => Some(*busy_ms),
                    ProbeReport::Stall { .. } => None,
                })
                .collect();
            assert!(
                matches!(busy.as_slice(), [ms] if (1_600..=2_800).contains(ms)),
                "one busy span of about 2s: {reports:?}"
            );
        }
    }
}
