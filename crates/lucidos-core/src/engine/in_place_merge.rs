use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{ApplyNowOutcome, EventMeta, ThreadEvent};
use crate::ports::git::ChangeClaim;

/// INVARIANT: Excludes concurrent `apply_now` tasks on the same thread across
/// both live-session and no-live-session paths. Held from before path selection
/// until after `ApplyNowEnded`, or dropped on panic or early return. A
/// duplicate `POST /apply-now` answers 409 (`apply_in_progress`).
#[derive(Default)]
pub struct ApplyNowClaims {
    held: Mutex<HashSet<Uuid>>,
}

pub struct ApplyNowGuard {
    claims: Arc<ApplyNowClaims>,
    thread_id: Uuid,
}

impl ApplyNowClaims {
    pub fn try_claim(self: &Arc<Self>, thread_id: Uuid) -> Option<ApplyNowGuard> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if !held.insert(thread_id) {
            return None;
        }
        Some(ApplyNowGuard {
            claims: Arc::clone(self),
            thread_id,
        })
    }
}

impl Drop for ApplyNowGuard {
    fn drop(&mut self) {
        self.claims
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.thread_id);
    }
}

/// INVARIANT: Pure decision core of `begin_in_place_merge` and `apply_now`, split out so
/// the claim state machine is unit-testable without a full engine. A session is
/// claimable when it is live and has a worktree. No apply may already run on
/// it, and no stop may be ending it.
///
/// A pending stop still reads live until the loop breaks out, and a Discard
/// deletes the branch the merge would publish. `claude_code::stop_refusal`
/// refuses the other direction.
#[derive(Debug, PartialEq, Eq)]
pub enum InPlaceMergeClaim {
    NoLiveSession,
    Claimed(ChangeClaim),
    SessionStopping,
    Claim,
}

pub fn decide_in_place_merge_claim_state(
    is_live_with_worktree: bool,
    change_claim: Option<ChangeClaim>,
    session_stopping: bool,
) -> InPlaceMergeClaim {
    if !is_live_with_worktree {
        return InPlaceMergeClaim::NoLiveSession;
    }
    if let Some(holder) = change_claim {
        return InPlaceMergeClaim::Claimed(holder);
    }
    if session_stopping {
        return InPlaceMergeClaim::SessionStopping;
    }
    InPlaceMergeClaim::Claim
}

pub async fn emit_apply_now_ended(
    event_bus: &EventBus,
    thread_id: Uuid,
    outcome: ApplyNowOutcome,
) -> Option<i64> {
    match event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ApplyNowEnded { outcome },
            meta: EventMeta::NONE,
        })
        .await
    {
        Ok(emitted) => emitted.and_then(|r| r.summary_version),
        Err(e) => {
            log_legacy!(
                "[ApplyNow] ApplyNowEnded emit failed for {}: {}",
                thread_id,
                e
            );
            None
        }
    }
}

pub async fn end_interrupted_applies(pool: &sqlx::PgPool, event_bus: &EventBus) {
    let interrupted = sqlx::query_scalar::<_, Uuid>(
        "SELECT thread_id FROM thread_summaries WHERE apply_in_flight",
    )
    .fetch_all(pool)
    .await;
    match interrupted {
        Ok(threads) => {
            for thread_id in threads {
                emit_apply_now_ended(event_bus, thread_id, ApplyNowOutcome::Interrupted).await;
            }
        }
        Err(e) => log_legacy!("[Startup] Reading in-flight applies failed: {}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_now_claims_exclude_duplicates_until_dropped() {
        let claims = Arc::new(ApplyNowClaims::default());
        let thread_a = Uuid::new_v4();
        let thread_b = Uuid::new_v4();

        let guard_a = claims.try_claim(thread_a).expect("first claim succeeds");
        assert!(
            claims.try_claim(thread_a).is_none(),
            "duplicate claim on the same thread must be refused"
        );
        let _guard_b = claims
            .try_claim(thread_b)
            .expect("other threads stay claimable");

        drop(guard_a);
        assert!(
            claims.try_claim(thread_a).is_some(),
            "dropping the guard frees the thread for a subsequent apply"
        );
    }
}
