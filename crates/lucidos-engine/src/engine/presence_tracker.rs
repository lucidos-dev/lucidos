use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::scheduler::PresenceOutcome;

/// INVARIANT: Slots older than this are swept on the next `expect()` call. The
/// PresenceCheck deadline (`scheduler::push::DEADLINE_MS`) sits well
/// under this; 5 s leaves plenty of headroom for a slow tokio scheduler
/// tick while bounding leak size to "almost nothing" in steady state.
#[doc(hidden)]
pub const STALE_SLOT_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize)]
pub struct PresencePongRequest {
    pub notification_id: Uuid,
    pub device_id: String,
    pub outcome: PresenceOutcome,
}

#[derive(Debug, Clone)]
pub struct PresencePong {
    pub device_id: String,
    pub outcome: PresenceOutcome,
}

pub fn decide_push_allowed(pongs: &[PresencePong]) -> bool {
    !pongs.iter().any(|p| p.outcome.suppresses_push())
}

#[doc(hidden)]
pub struct PendingSlot {
    pongs: Vec<PresencePong>,
    notify: Arc<Notify>,
    expected: usize,
    /// INVARIANT: `Some(push_allowed)` once [`PresenceTracker::decide`] ran. The slot
    /// stays until the sweep, so a late pong can tell what it missed.
    decided: Option<bool>,
    pub inserted_at: Instant,
}

#[doc(hidden)]
#[derive(Default)]
pub struct TrackerInner {
    pub pending: HashMap<Uuid, PendingSlot>,
}

#[derive(Default, Clone)]
pub struct PresenceTracker {
    #[doc(hidden)]
    pub inner: Arc<Mutex<TrackerInner>>,
}

impl PresenceTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn expect(&self, notification_id: Uuid, expected_pongs: usize) -> Arc<Notify> {
        let notify = Arc::new(Notify::new());
        let mut g = self.inner.lock().unwrap();

        let cutoff = Instant::now() - STALE_SLOT_AFTER;
        g.pending.retain(|_, slot| slot.inserted_at > cutoff);

        let existed = g
            .pending
            .insert(
                notification_id,
                PendingSlot {
                    pongs: Vec::new(),
                    notify: notify.clone(),
                    expected: expected_pongs,
                    decided: None,
                    inserted_at: Instant::now(),
                },
            )
            .is_some();
        if existed {
            crate::log_legacy!(
                "[PresenceTracker] expect() overwrote an existing slot for {} \
                 — dropped any pongs collected so far",
                notification_id
            );
        }
        notify
    }

    pub fn record(&self, req: PresencePongRequest) {
        let notify = {
            let mut g = self.inner.lock().unwrap();
            let Some(slot) = g.pending.get_mut(&req.notification_id) else {
                return;
            };
            if let Some(push_allowed) = slot.decided {
                if push_allowed && req.outcome.suppresses_push() {
                    crate::log_legacy!(
                        "[PresenceTracker] {:?} pong for {} from {} arrived after the push \
                         decision: the page handled it in the app AND the push went out",
                        req.outcome,
                        req.notification_id,
                        req.device_id
                    );
                }
                return;
            }
            let settles = req.outcome.suppresses_push();
            slot.pongs.push(PresencePong {
                device_id: req.device_id,
                outcome: req.outcome,
            });
            if settles || slot.pongs.len() >= slot.expected {
                Some(slot.notify.clone())
            } else {
                None
            }
        };
        // INVARIANT: notify_one stores a permit, so a wakeup arriving before the
        // waiter calls .notified() is preserved — using notify_waiters()
        // here would lose the wakeup and burn the full deadline.
        if let Some(n) = notify {
            n.notify_one();
        }
    }

    pub fn decide(&self, notification_id: Uuid) -> bool {
        let mut g = self.inner.lock().unwrap();
        let Some(slot) = g.pending.get_mut(&notification_id) else {
            return true;
        };
        *slot
            .decided
            .get_or_insert_with(|| decide_push_allowed(&std::mem::take(&mut slot.pongs)))
    }
}
