use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lucidos_engine::log_legacy;

const TICK_MS: u64 = 200;
const STALL_THRESHOLD_MS: u64 = 500;
const OS_GAP_THRESHOLD_MS: u64 = 400;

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

struct HeartbeatState {
    /// Elapsed ms since boot when the OS heartbeat thread last observed a sleep
    /// gap >= `OS_GAP_THRESHOLD_MS`. Published with `Release` before updating
    /// `last_tick_ms`. A Tokio reader that `Acquire`-loads `last_tick_ms` first
    /// sees any gap recorded by an earlier OS wake.
    last_os_gap_at_ms: AtomicU64,
    last_tick_ms: AtomicU64,
}

impl HeartbeatState {
    fn new() -> Self {
        Self {
            last_os_gap_at_ms: AtomicU64::new(0),
            last_tick_ms: AtomicU64::new(0),
        }
    }

    fn record_os_tick(&self, prev_ms: u64, now_ms: u64) {
        let delta = now_ms.saturating_sub(prev_ms);
        if delta >= OS_GAP_THRESHOLD_MS {
            self.last_os_gap_at_ms.store(now_ms, Ordering::Release);
        }
        self.last_tick_ms.store(now_ms, Ordering::Release);
    }

    fn snapshot_for_tokio(&self) -> (u64, u64) {
        let last_tick = self.last_tick_ms.load(Ordering::Acquire);
        let last_os_gap = self.last_os_gap_at_ms.load(Ordering::Acquire);
        (last_tick, last_os_gap)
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

/// Spawn a lightweight paired Tokio + OS-thread heartbeat stall detector.
/// Logs only when a 200ms Tokio timer fires more than 500ms late.
pub(crate) fn spawn() {
    let boot = Instant::now();
    let state = Arc::new(HeartbeatState::new());

    let os_state = Arc::clone(&state);
    let _ = std::thread::Builder::new()
        .name("os-heartbeat".into())
        .spawn(move || {
            let mut prev = boot.elapsed().as_millis() as u64;
            os_state.last_tick_ms.store(prev, Ordering::Release);
            loop {
                std::thread::sleep(Duration::from_millis(TICK_MS));
                let now = boot.elapsed().as_millis() as u64;
                os_state.record_os_tick(prev, now);
                prev = now;
            }
        });

    tokio::spawn(async move {
        let mut prev = boot.elapsed().as_millis() as u64;
        loop {
            tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
            let now = boot.elapsed().as_millis() as u64;
            let (last_tick, last_os_gap) = state.snapshot_for_tokio();
            if let Some((late_ms, cause)) = classify_stall(prev, now, last_tick, last_os_gap) {
                log_legacy!(
                    "[Runtime] reactor stall detected: late={}ms cause={}",
                    late_ms,
                    cause.as_str()
                );
            }
            prev = now;
        }
    });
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
        let state = HeartbeatState::new();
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
        let state = HeartbeatState::new();
        state.last_tick_ms.store(1_000, Ordering::Release);
        state.last_os_gap_at_ms.store(3_199, Ordering::Release);

        let (last_tick, last_os_gap) = state.snapshot_for_tokio();
        assert_eq!(
            classify_stall(1_000, 3_200, last_tick, last_os_gap),
            Some((2_000, StallCause::ProcessStall))
        );
    }
}
