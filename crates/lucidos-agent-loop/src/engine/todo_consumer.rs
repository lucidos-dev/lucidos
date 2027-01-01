//! INVARIANT: Settle open chat todos at the terminator's sequence number.
//! All-completed lists persist. Open items become Waiting when the thread
//! is parked, or Abandoned otherwise.
//!
//! Read both the list and any waits as of that event. A delayed consumer
//! must not clobber a newer list or classify a just-delivered wait as abandoned.
//!
//! Also settle when a wait or child card resolves without a new turn.
//! A delivery, expiry or child completion starts a turn with its own terminator.
//! Coding-agent threads never write these lists, so their lookups find none.

use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

use super::event_bus::{BusEvent, EmittedEvent, EventBus, LagReplay, ReplayScope};
use super::thread_events::ThreadEvent;
use super::thread_lifecycle::ThreadStatus;
use super::todo_state::{settle_open_todos, CHILD_UNPARK_EVENT_TYPES};
use super::LucidosEngine;
use uuid::Uuid;

pub async fn handle_event(
    bus: &EventBus,
    pool: &sqlx::PgPool,
    emitted: &EmittedEvent,
    holds_background_work: bool,
) {
    let Some(seq) = emitted.seq else {
        return;
    };
    let BusEvent::Thread {
        thread_id, event, ..
    } = &emitted.typed
    else {
        return;
    };
    match event {
        // INVARIANT: Every chat terminator. Keep this list in sync with
        // `ThreadEvent::TERMINATOR_EVENT_TYPES`: `ResponseFailed` is in that
        // set (e.g. upstream LLM error, OOM-killed bash, empty assistant text
        // on a non-cancel turn) and must also settle open todos.
        ThreadEvent::ResponseGenerated { .. }
        | ThreadEvent::ResponseCanceled { .. }
        | ThreadEvent::ResponseAborted { .. }
        | ThreadEvent::ResponseFailed { .. } => {
            settle_open_todos(bus, pool, *thread_id, seq, holds_background_work).await;
        }
        // INVARIANT: Only canceled waits settle here. Delivery and expiry inject
        // prompts whose turns own their lists. An early settle could abandon those lists.
        //
        // Ignore the registry here. The cancel follows the arming, so the query can
        // see that wait even if it armed after the terminator. An unsubscribed task
        // cannot wake the thread, even if it is still running at Stop waiting.
        ThreadEvent::EventWaitCanceled { .. } => {
            settle_unless_a_turn_owns_the_list(bus, pool, *thread_id, seq, false).await;
        }
        // INVARIANT: The child-side mirror of the cancel: a card that resolves a child
        // and starts no turn. `ChildThreadCompleted` is deliberately absent. It
        // wakes the parent, and the woken turn's terminator settles the list.
        //
        // These keep the registry read. The child path resolved no
        // background-task wait. So a running task still means a wait the tail
        // is about to arm, possibly after this card landed.
        ThreadEvent::ChildReportFiled { .. }
        | ThreadEvent::ChildThreadStopped { .. }
        | ThreadEvent::ChildThreadDetached { .. } => {
            settle_unless_a_turn_owns_the_list(bus, pool, *thread_id, seq, holds_background_work)
                .await;
        }
        _ => {}
    }
}

async fn settle_unless_a_turn_owns_the_list(
    bus: &EventBus,
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    unpark_seq: i64,
    holds_background_work: bool,
) {
    match turn_in_flight(pool, thread_id).await {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            // INVARIANT: Same rule the settle already applies to its own queries: a probe
            // that could not run settles nothing, because `Abandoned` is
            // terminal and a wrong guess here cannot be walked back.
            crate::log_legacy!(
                @Todo,
                "Could not resolve the turn state for thread {} at an unpark: {} (leaving the list untouched)",
                thread_id,
                e
            );
            return;
        }
    }
    settle_open_todos(bus, pool, thread_id, unpark_seq, holds_background_work).await;
}

/// INVARIANT: Does a turn still own this thread's todo list?
///
/// A live or promised turn owns its list. `Abandoned` is terminal, so a
/// premature settle would leave nothing for the owning turn to finish.
/// `AgentStandDown` is the live case: the agent retires a wait within its turn.
///
/// Matched exhaustively rather than through a set-membership test, so a
/// seventh `ThreadStatus` is a compile error here instead of silently taking
/// the "no turn" side. A missing row is a definite no, not a failure.
async fn turn_in_flight(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(pool)
            .await?;
    let Some(status) = status else {
        return Ok(false);
    };
    Ok(match ThreadStatus::parse(&status) {
        ThreadStatus::Running | ThreadStatus::WaitingForUserAnswer | ThreadStatus::Paused => true,
        ThreadStatus::Idle | ThreadStatus::Waiting | ThreadStatus::Failed => false,
    })
}

pub fn settle_event_types() -> Vec<&'static str> {
    ThreadEvent::TERMINATOR_EVENT_TYPES
        .iter()
        .copied()
        .chain(["EventWaitCanceled"])
        .chain(CHILD_UNPARK_EVENT_TYPES)
        .collect()
}

pub fn spawn(engine: Arc<LucidosEngine>) -> tokio::task::JoinHandle<()> {
    let (mut rx, mut replay) = LagReplay::subscribe(
        &engine.event_bus,
        ReplayScope::Workspace,
        Some(settle_event_types()),
    );
    tokio::spawn(async move {
        let registry = &engine.bash_background;
        let holds_background_work = move |thread_id| registry.has_running_for_thread(thread_id);
        while settle_after(
            rx.recv().await,
            &mut replay,
            &engine.event_bus,
            engine.pool(),
            holds_background_work,
        )
        .await
        {}
        crate::log_legacy!(@Todo, "Todo consumer stream ended");
    })
}

/// INVARIANT: Settle on one read of the bus. Returns `false` once the bus closes.
///
/// `holds_background_work` reads the in-memory registry when the frame is
/// handled. So it cannot race the turn tail's arming, as an events query can.
pub async fn settle_after<F, Fut>(
    received: Result<EmittedEvent, RecvError>,
    replay: &mut LagReplay,
    bus: &EventBus,
    pool: &sqlx::PgPool,
    holds_background_work: F,
) -> bool
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let Some(frames) = replay.read(received, pool).await else {
        return false;
    };
    for emitted in frames {
        let holds = match &emitted.typed {
            BusEvent::Thread { thread_id, .. } if emitted.seq.is_some() => {
                holds_background_work(*thread_id).await
            }
            _ => false,
        };
        handle_event(bus, pool, &emitted, holds).await;
    }
    true
}

#[cfg(test)]
#[path = "todo_consumer_tests.rs"]
mod tests;
