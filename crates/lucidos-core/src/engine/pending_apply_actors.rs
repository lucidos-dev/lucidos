//! INVARIANT: Per-`change_id` stash for the user actor of an in-flight Apply.
//!
//! When the user clicks Apply on a pending change whose Claude Code session has exited
//! (Tier 3 slow path with conflict resolution), `apply_change` has the user's
//! actor in scope but spawns a *new* Claude Code subprocess for the merge. By the time
//! that subprocess finishes and `agent_session::run_session` cleanup emits
//! `ChangeApplied` / `ChangeApplyFailed`, the original HTTP call has long
//! returned and the actor is gone — the cleanup used to stamp `actor: None`,
//! which collapses to "Lucidos Engine" in the chat chip.
//!
//! This stash lets the apply call site park the actor by `change_id` before
//! spawning the merge session; the cleanup code then takes it back out and
//! stamps it on the resulting event. Take is one-shot (the `HashMap::remove`
//! contract): if no cleanup ever runs (e.g. Claude Code subprocess fails to start) the
//! entry leaks until the engine restarts — a single `MessageOrigin` per failed
//! apply, not worth refcounting around.

use crate::engine::thread_events::MessageOrigin;
use std::collections::HashMap;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
pub struct PendingApplyActors {
    inner: Mutex<HashMap<Uuid, MessageOrigin>>,
}

impl PendingApplyActors {
    pub fn stash(&self, change_id: Uuid, actor: MessageOrigin) {
        match self.inner.lock() {
            Ok(mut g) => {
                g.insert(change_id, actor);
            }
            Err(e) => log_legacy!(
                "[PendingApplyActors] mutex poisoned on stash for change {}: {} — actor dropped, ChangeApplied will fall back to engine attribution",
                change_id,
                e,
            ),
        }
    }

    pub fn take(&self, change_id: Uuid) -> Option<MessageOrigin> {
        match self.inner.lock() {
            Ok(mut g) => g.remove(&change_id),
            Err(e) => {
                log_legacy!(
                    "[PendingApplyActors] mutex poisoned on take for change {}: {} — falling back to engine attribution",
                    change_id,
                    e,
                );
                None
            }
        }
    }
}
