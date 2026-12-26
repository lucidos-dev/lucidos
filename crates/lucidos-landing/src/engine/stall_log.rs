use std::future::Future;
use std::time::Duration;

use tokio::time::{sleep_until, Instant};
use uuid::Uuid;

use crate::engine::git_ops::{MainLocks, MAIN_LOCKS};

pub(crate) const STALL_LOG_INITIAL: Duration = Duration::from_secs(10);
pub(crate) const STALL_LOG_REPEAT: Duration = Duration::from_secs(60);

/// INVARIANT: Diagnostic wrapper only. Polls `fut` first via `biased;` so an
/// already-ready future finishes with no timer delay, and never cancels `fut`.
pub(crate) async fn run_with_stall_log<F, OnStall>(fut: F, mut on_stall: OnStall) -> F::Output
where
    F: Future,
    OnStall: FnMut(Duration),
{
    let started = Instant::now();
    let mut next_log = started + STALL_LOG_INITIAL;
    let mut fut = std::pin::pin!(fut);
    loop {
        tokio::select! {
            biased;
            output = &mut fut => return output,
            _ = sleep_until(next_log) => {
                let now = Instant::now();
                on_stall(now.saturating_duration_since(started));
                next_log = now + STALL_LOG_REPEAT;
            }
        }
    }
}

pub(crate) fn format_apply_stall(
    step: &str,
    change_id: Uuid,
    elapsed: Duration,
    locks: &MainLocks,
) -> String {
    format!(
        "[Changes] Apply {} waiting on {} for {}s ({})",
        change_id,
        step,
        elapsed.as_secs(),
        locks.describe_holders()
    )
}

pub(crate) fn format_lane_stall(msg_kind: &str, elapsed: Duration, locks: &MainLocks) -> String {
    format!(
        "[LandingLane] driver handling {} for {}s ({})",
        msg_kind,
        elapsed.as_secs(),
        locks.describe_holders()
    )
}

pub(crate) fn apply_step<'a, F>(
    change_id: Uuid,
    step: &'static str,
    fut: F,
) -> std::pin::Pin<Box<dyn Future<Output = F::Output> + Send + 'a>>
where
    F: Future + Send + 'a,
{
    Box::pin(run_with_stall_log(fut, move |elapsed| {
        log_legacy!(
            "{}",
            format_apply_stall(step, change_id, elapsed, &MAIN_LOCKS)
        );
    }))
}

pub(crate) fn lane_step<'a, F>(
    msg_kind: &'static str,
    fut: F,
) -> std::pin::Pin<Box<dyn Future<Output = F::Output> + Send + 'a>>
where
    F: Future + Send + 'a,
{
    Box::pin(run_with_stall_log(fut, move |elapsed| {
        log_legacy!("{}", format_lane_stall(msg_kind, elapsed, &MAIN_LOCKS));
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn completing_before_ten_seconds_logs_nothing() {
        let mut logged = Vec::new();
        let value = run_with_stall_log(
            async {
                tokio::time::sleep(Duration::from_secs(9)).await;
                42
            },
            |elapsed| logged.push(elapsed.as_secs()),
        )
        .await;
        assert_eq!(value, 42);
        assert!(logged.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn logs_at_ten_seconds_then_every_sixty_seconds() {
        let mut logged = Vec::new();
        let value = run_with_stall_log(
            async {
                tokio::time::sleep(Duration::from_secs(140)).await;
                "done"
            },
            |elapsed| logged.push(elapsed.as_secs()),
        )
        .await;
        assert_eq!(value, "done");
        assert_eq!(logged, vec![10, 70, 130]);
    }

    #[tokio::test(start_paused = true)]
    async fn ready_future_finishes_without_logging() {
        let mut logged = Vec::new();
        let value = run_with_stall_log(std::future::ready("now"), |elapsed| {
            logged.push(elapsed.as_secs());
        })
        .await;
        assert_eq!(value, "now");
        assert!(logged.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn stall_lines_name_step_change_elapsed_and_lock_holders() {
        let locks = MainLocks::private_for_test();
        let change_id = Uuid::new_v4();
        let merge = locks
            .lock_merge_named("landing_lane:publish_clean_pass")
            .await;
        let repo = locks.lock_repo_named("landing_lane:move_local_main").await;

        let mut apply_lines = Vec::new();
        let mut lane_lines = Vec::new();
        let mut held = Some((merge, repo));

        run_with_stall_log(
            async {
                tokio::time::sleep(Duration::from_secs(75)).await;
            },
            |elapsed| {
                apply_lines.push(format_apply_stall(
                    "queue_in_landing_lane",
                    change_id,
                    elapsed,
                    locks,
                ));
                lane_lines.push(format_lane_stall("Submit", elapsed, locks));
                if elapsed.as_secs() == 10 {
                    held.take();
                }
            },
        )
        .await;

        assert_eq!(apply_lines.len(), 2);
        assert_eq!(
            apply_lines[0],
            format!(
                "[Changes] Apply {change_id} waiting on queue_in_landing_lane for 10s \
                 (merge=landing_lane:publish_clean_pass, repo=landing_lane:move_local_main)"
            )
        );
        assert_eq!(
            apply_lines[1],
            format!(
                "[Changes] Apply {change_id} waiting on queue_in_landing_lane for 70s \
                 (merge=free, repo=free)"
            )
        );
        assert_eq!(
            lane_lines[0],
            "[LandingLane] driver handling Submit for 10s \
             (merge=landing_lane:publish_clean_pass, repo=landing_lane:move_local_main)"
        );
        assert_eq!(
            lane_lines[1],
            "[LandingLane] driver handling Submit for 70s (merge=free, repo=free)"
        );
    }
}
