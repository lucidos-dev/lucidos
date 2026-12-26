//! INVARIANT: RAII backstop for a session's `agent_sessions` entry.
//!
//! `run_session` inserts an [`AgentSession`] into `agent_sessions` and removes
//! it again on every *completion* path. Cancellation is the gap: if the run
//! future is **dropped** rather than polled to completion, none of those
//! removals run and the entry survives as a **phantom session** — present,
//! `process_exited == false`, but with no loop behind it.
//!
//! That is not hypothetical. On 2026-07-28 `POST /api/v1/claude-code/apply-now`
//! awaited a whole merge session inline in the axum handler; iOS Safari dropped
//! the connection 72 s in, hyper dropped the handler future, and the leftover
//! entry made worktree cleanup skip the thread ("live agent session active")
//! and made every follow-up bounce off the resume guard with "A coding agent is
//! already running for this thread". The thread stayed wedged until the engine
//! restarted.
//!
//! [`AgentSession::is_live`] makes such an entry *harmless* the instant it
//! appears (it consults `msg_tx.is_closed()`, which needs no cleanup to have
//! run). This guard makes it *transient* as well: the entry is reaped, and the
//! thread — which would otherwise sit mid-turn forever with no terminal event —
//! is settled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::engine::event_bus::EventBus;
use crate::engine::thread_events::{AbortCause, EventChannel, EventMeta};
use crate::engine::types::{AgentSession, AgentUserInput};

/// INVARIANT: Drop-guard over `agent_sessions[thread_id]` for one `run_session` call.
///
/// Identity is the message channel, not the thread id. A claim replaces an
/// entry whose run has let go, before that run's guard reaps it (see
/// `spawn_claim`). So a blind `remove(&thread_id)` on drop would delete the
/// *replacement*. Comparing `msg_tx` with `same_channel` reaps only the entry
/// this run claimed.
pub struct SessionEntryGuard {
    sessions: Arc<Mutex<HashMap<Uuid, AgentSession>>>,
    thread_id: Uuid,
    msg_tx: UnboundedSender<AgentUserInput>,
    /// INVARIANT: Set by the engine shutdown sweep, which emits its own terminal for every
    /// running thread. Suppresses ours so a switch doesn't double-report.
    shutting_down: Arc<AtomicBool>,
    /// INVARIANT: Off while the claimed run is starting: an early error is settled by
    /// the caller, so the guard only reaps. The run arms it with its loop.
    settles_a_dropped_run: bool,
    event_bus: EventBus,
    pool: sqlx::PgPool,
}

impl SessionEntryGuard {
    #[doc(hidden)]
    pub fn new(
        sessions: Arc<Mutex<HashMap<Uuid, AgentSession>>>,
        thread_id: Uuid,
        msg_tx: UnboundedSender<AgentUserInput>,
        shutting_down: Arc<AtomicBool>,
        event_bus: EventBus,
        pool: sqlx::PgPool,
    ) -> Self {
        Self {
            sessions,
            thread_id,
            msg_tx,
            shutting_down,
            settles_a_dropped_run: false,
            event_bus,
            pool,
        }
    }

    pub fn settle_if_dropped(&mut self) {
        self.settles_a_dropped_run = true;
    }

    pub fn reap_only(&mut self) {
        self.settles_a_dropped_run = false;
    }
}

impl Drop for SessionEntryGuard {
    fn drop(&mut self) {
        let sessions = self.sessions.clone();
        let thread_id = self.thread_id;
        let msg_tx = self.msg_tx.clone();
        let shutting_down = self.shutting_down.clone();
        let settles_a_dropped_run = self.settles_a_dropped_run;
        let event_bus = self.event_bus.clone();
        let pool = self.pool.clone();

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        handle.spawn(async move {
            let Some(reaped) = reap_entry(&sessions, thread_id, &msg_tx).await else {
                return;
            };
            log_legacy!(
                "[AgentSession] Session future for thread {} was dropped before completing — \
                 reaped its agent_sessions entry (process_exited={})",
                thread_id,
                !reaped.was_live
            );
            if !settles_a_dropped_run || !reaped.was_live {
                // INVARIANT: `finalize_direct_agent` sets `process_exited` as its very
                // first act, so an entry already flagged means the loop DID
                // run and reach teardown — it just didn't get as far as the
                // `remove`. Whatever ended that turn owns its terminal (or
                // deliberately left none); claiming `SessionDropped` on top
                // would mislabel the cause. Reaping the leak is still right.
                return;
            }
            if shutting_down.load(Ordering::Acquire) {
                // INVARIANT: The shutdown sweep owns the terminal for this thread.
                return;
            }
            settle_dropped_session(&pool, &event_bus, thread_id).await;
        });
    }
}

#[doc(hidden)]
pub struct Reaped {
    pub was_live: bool,
}

#[doc(hidden)]
pub async fn reap_entry(
    sessions: &Arc<Mutex<HashMap<Uuid, AgentSession>>>,
    thread_id: Uuid,
    msg_tx: &UnboundedSender<AgentUserInput>,
) -> Option<Reaped> {
    let mut guard = sessions.lock().await;
    // INVARIANT: `is_live()` would be false either way here — this run's `msg_rx` is
    // already gone — so ask `process_exited` directly: it is the flag that
    // distinguishes "the loop reached teardown" from "the loop never ran it".
    let ours = guard
        .get(&thread_id)
        .filter(|s| s.msg_tx.same_channel(msg_tx))
        .map(|s| Reaped {
            was_live: !s.process_exited,
        })?;
    guard.remove(&thread_id);
    Some(ours)
}

#[doc(hidden)]
pub async fn settle_dropped_session(pool: &sqlx::PgPool, event_bus: &EventBus, thread_id: Uuid) {
    match crate::engine::thread_liveness::thread_is_running(pool, thread_id).await {
        Ok(false) => return,
        Ok(true) => {}
        Err(e) => {
            log_legacy!(
                "[AgentSession] dropped-session settle probe failed for {}: {} — \
                 skipping the terminal emit rather than risk a duplicate",
                thread_id,
                e
            );
            return;
        }
    }
    crate::engine::thread_events::emit_response_aborted(
        event_bus,
        thread_id,
        AbortCause::SessionDropped,
        String::new(),
        vec![],
        None,
        None,
        EventMeta {
            channel: Some(EventChannel::CODING_AGENT),
            ..EventMeta::NONE
        },
        "[AgentSession] ResponseAborted (session future dropped)",
    )
    .await;
}
