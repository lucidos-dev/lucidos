use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::bash_background::BackgroundBashRegistry;
use crate::engine::event_bus::BusEvent;
pub use crate::engine::ports::event_wait::{
    abandoned_background_tasks, completion_event, task_start_time, with_note, AbandonedTask,
    ENGINE_CRASHED_NOTE, ENGINE_STOPPED_NOTE, REAP_WAIT,
};
use crate::engine::thread_events::{EventMeta, ThreadEvent};
use crate::service::EventWaitServiceImpl;

/// INVARIANT: Drop any candidate the CURRENT process is still running.
///
/// Always a no-op at boot, where the registry starts empty. It is the guard
/// that makes the sweep safe to call from anywhere else: settling a LIVE task
/// would resolve its wait mid-flight, and make the next drain report a
/// finished task that is still building.
///
/// A free function taking the registry, so the guard is testable. Inline in the
/// engine method it could be deleted with the whole suite still green, which is
/// the shape of an invariant nothing holds.
pub(super) async fn settleable(
    registry: &BackgroundBashRegistry,
    candidates: Vec<AbandonedTask>,
) -> Vec<AbandonedTask> {
    let mut keep = Vec::with_capacity(candidates.len());
    for task in candidates {
        if !registry.is_running(&task.task_id).await {
            keep.push(task);
        }
    }
    keep
}

/// INVARIANT: The completion event for a task nobody watched end.
///
/// `exit_code` and `signal` are both `None`, which `TaskOutcome::from_persisted`
/// reads back as `Unknown` and renders as "exit code unknown". No status was
/// reaped, and inventing one would make a killed task look like a clean exit.
///
/// `finished_at` is when the loss was RECORDED, never when the child died,
/// because nothing observed the death. On the boot path it therefore spans the
/// engine's downtime too. The `abandoned` flag is what tells a reader not to
/// take the span as runtime.
fn abandoned_completion(
    task_id: String,
    command: String,
    started_at: DateTime<Utc>,
    note: &str,
) -> ThreadEvent {
    ThreadEvent::BackgroundBashCompleted {
        task_id,
        command,
        exit_code: None,
        signal: None,
        stdout: String::new(),
        stderr: note.to_string(),
        started_at,
        finished_at: Utc::now(),
        timed_out: false,
        killed: false,
        abandoned: true,
    }
}

impl EventWaitServiceImpl {
    /// INVARIANT: Settle every task the previous process abandoned. Boot only.
    ///
    /// **Ordered between the lost-re-entry sweep and the wait rebuild**, and
    /// both sides matter. Its emit is an event on the thread, so running it
    /// first buries a stranded re-entry's anchor. The rebuild's catch-up scan
    /// is what turns the completion into a re-opened thread, so it has to come
    /// after. `main.rs` states the same at the call site.
    ///
    /// Returns how many it settled. A failure is logged and swallowed, since a
    /// boot must not die on it, and the log names the cost rather than noting a
    /// skip: an unsettled task is a thread that sits until its own deadline.
    pub async fn settle_abandoned_background_tasks(
        &self,
        boot_stages: &mut lucidos_engine::boot_report::BootStageTimer,
    ) -> usize {
        let rows = abandoned_background_tasks(&self.pool).await;
        boot_stages.sublap("abandoned background task scan");
        let abandoned = match rows {
            Ok(rows) => rows,
            Err(e) => {
                log_legacy!(
                    "[BashBg] Could not look for background tasks the last engine abandoned: {e}. \
                     Any thread watching one will sit until its subscription expires."
                );
                return 0;
            }
        };
        if abandoned.is_empty() {
            return 0;
        }

        let mut settled = 0usize;
        for task in settleable(&self.state.bash_background, abandoned).await {
            let event = abandoned_completion(
                task.task_id.clone(),
                task.command,
                task.started_at,
                ENGINE_CRASHED_NOTE,
            );
            if self
                .emit_task_completion(task.thread_id, &task.task_id, event)
                .await
            {
                settled += 1;
            }
        }
        boot_stages.sublap("abandoned background task settlement");
        if settled > 0 {
            log_legacy!(
                "[BashBg] Settled {settled} background task(s) the last engine did not outlive"
            );
        }
        settled
    }

    /// INVARIANT: Record every task whose completion nobody has written yet, killing the
    /// ones still running first. Graceful teardown only.
    ///
    /// **Kills first, and that ordering is the whole correctness of this
    /// method.** The teardown around it awaits seconds of session and browser
    /// cleanup, and a command finishing inside that window really does finish.
    /// Recording "did not finish" beforehand is a claim about the future.
    /// `bash_output` reads the last row, so a release that succeeded would come
    /// back reported as abandoned. The output is then the real one, because the
    /// read happens after the watchdog joined the drain readers.
    ///
    /// It runs AFTER the teardown's boundary aborts, because it blocks for the
    /// reap. A device-attributed `ResponseAborted` that misses the supervisor's
    /// force-kill costs every in-flight thread its auto-resume.
    ///
    /// It does not start a turn on a dying engine. `begin_teardown` sets
    /// `is_shutting_down` first, and mechanism 5 in `event_wait/dispatcher.rs`
    /// makes every resolution path return early while that holds.
    pub async fn settle_running_background_tasks_at_teardown(&self) -> usize {
        let handed_over = self.state.bash_background.hand_over_at_teardown().await;
        if handed_over.is_empty() {
            return 0;
        }
        // INVARIANT: ONE deadline for the whole loop, not one per task. The kills all went
        // out together, so the reaps overlap, and a task that had already
        // finished costs nothing at all. A per-task budget would multiply by N
        // inside a shutdown the supervisor SIGKILLs at 15 s, and the sweeps
        // below this would never
        // run: in-flight threads would get no abort and Chrome would be
        // orphaned.
        let deadline = std::time::Instant::now() + REAP_WAIT;
        let mut settled = 0usize;
        for task in handed_over {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if !self
                .state
                .bash_background
                .wait_until_finished(&task.task_id, left)
                .await
            {
                log_legacy!(
                    "[BashBg] Task {} did not reap in time; the next boot will record it",
                    task.task_id
                );
                continue;
            }
            let Some(record) = self
                .state
                .bash_background
                .completion_record(&task.task_id)
                .await
            else {
                settled += 1;
                continue;
            };
            let event = completion_event(task.task_id.clone(), record);
            if self
                .emit_task_completion(task.thread_id, &task.task_id, event)
                .await
            {
                settled += 1;
            }
        }
        if settled > 0 {
            log_legacy!("[BashBg] Recorded {settled} unfinished background task(s) at shutdown");
        }
        settled
    }

    async fn emit_task_completion(
        &self,
        thread_id: Uuid,
        task_id: &str,
        event: ThreadEvent,
    ) -> bool {
        match self
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event,
                meta: EventMeta::NONE,
            })
            .await
        {
            Ok(_) => true,
            Err(e) => {
                log_legacy!("[BashBg] Could not settle task {task_id} on thread {thread_id}: {e}");
                false
            }
        }
    }
}

#[cfg(test)]
#[path = "bash_background_recovery_tests.rs"]
mod tests;
