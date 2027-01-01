use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use uuid::Uuid;

type LaneWaitRelease = Box<dyn Fn(Uuid) + Send + Sync>;

#[derive(Default)]
pub struct ApplyClaims {
    held: Mutex<HashMap<Uuid, Holder>>,
    next_generation: AtomicU64,
    lane_wait_release: OnceLock<LaneWaitRelease>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ApplyClaimKind {
    Apply,
    Discard,
    SetAside,
}

/// INVARIANT: Who holds a change. The generation tells a holder from the one that took
/// the change over after it, so a late drop never releases the newer claim.
struct Holder {
    generation: u64,
    kind: ApplyClaimKind,
    handed_off: Option<Arc<AtomicBool>>,
    lane_waiting: bool,
    apply_all_batch_id: Option<Uuid>,
}

pub struct ApplyClaim {
    claims: Arc<ApplyClaims>,
    change_id: Uuid,
    generation: u64,
    apply_all_batch_id: Option<Uuid>,
}

impl ApplyClaims {
    pub fn try_claim(self: &Arc<Self>, change_id: Uuid) -> Option<ApplyClaim> {
        self.claim(change_id, ApplyClaimKind::Apply, false)
    }

    pub fn try_claim_as(
        self: &Arc<Self>,
        change_id: Uuid,
        kind: ApplyClaimKind,
    ) -> Option<ApplyClaim> {
        self.claim(change_id, kind, false)
    }

    /// INVARIANT: [`Self::try_claim`] for the landing lane. When another holder has the
    /// change, its release tells the lane, through the callback that
    /// [`Self::on_lane_wait_release`] set. That holder may never reach the
    /// lane: a refused Apply, Discard or Set aside lets go silently.
    pub fn try_claim_for_lane(self: &Arc<Self>, change_id: Uuid) -> Option<ApplyClaim> {
        self.claim(change_id, ApplyClaimKind::Apply, true)
    }

    pub fn is_held(&self, change_id: Uuid) -> bool {
        self.held_kind(change_id).is_some()
    }

    pub fn held_kind(&self, change_id: Uuid) -> Option<ApplyClaimKind> {
        self.held().get(&change_id).and_then(|holder| {
            let handed_off = holder
                .handed_off
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire));
            (!handed_off).then_some(holder.kind)
        })
    }

    /// INVARIANT: Every change whose claim would refuse a concurrent Apply with
    /// `APPLY_IN_PROGRESS_MESSAGE`. Clients read this on `/api/v1/changes` so
    /// thread Apply buttons and change rows match the engine's claim state.
    pub fn applying_change_ids(&self) -> Vec<Uuid> {
        self.held()
            .iter()
            .filter_map(|(&change_id, holder)| {
                let handed_off = holder
                    .handed_off
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Acquire));
                (!handed_off && holder.kind == ApplyClaimKind::Apply).then_some(change_id)
            })
            .collect()
    }

    pub fn on_lane_wait_release(&self, release: impl Fn(Uuid) + Send + Sync + 'static) {
        if self.lane_wait_release.set(Box::new(release)).is_err() {
            log_legacy!("[ApplyClaim] the lane's release callback was already set");
        }
    }

    fn claim(
        self: &Arc<Self>,
        change_id: Uuid,
        kind: ApplyClaimKind,
        for_lane: bool,
    ) -> Option<ApplyClaim> {
        let mut held = self.held();
        let mut lane_waiting = false;
        let mut apply_all_batch_id = None;
        if let Some(holder) = held.get_mut(&change_id) {
            let handed_off = holder
                .handed_off
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire));
            if !handed_off {
                holder.lane_waiting |= for_lane;
                return None;
            }
            lane_waiting = holder.lane_waiting && !for_lane;
            if kind == ApplyClaimKind::Apply && !for_lane {
                apply_all_batch_id = holder.apply_all_batch_id;
            }
        }
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        held.insert(
            change_id,
            Holder {
                generation,
                kind,
                handed_off: None,
                lane_waiting,
                apply_all_batch_id,
            },
        );
        Some(ApplyClaim {
            claims: self.clone(),
            change_id,
            generation,
            apply_all_batch_id,
        })
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Holder>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ApplyClaim {
    /// INVARIANT: A conflict continuation inherits the batch when it takes the claim.
    pub fn with_apply_all_batch(mut self, batch_id: Option<Uuid>) -> Self {
        self.apply_all_batch_id = batch_id;
        if let Some(holder) = self
            .claims
            .held()
            .get_mut(&self.change_id)
            .filter(|holder| holder.generation == self.generation)
        {
            holder.apply_all_batch_id = batch_id;
        }
        self
    }

    pub fn apply_all_batch_id(&self) -> Option<Uuid> {
        self.apply_all_batch_id
    }

    pub fn change_id(&self) -> Uuid {
        self.change_id
    }

    pub fn is_current(&self) -> bool {
        self.claims
            .held()
            .get(&self.change_id)
            .is_some_and(|h| h.generation == self.generation)
    }

    pub fn carried_by_session(&self, flag: Arc<AtomicBool>) {
        if let Some(holder) = self
            .claims
            .held()
            .get_mut(&self.change_id)
            .filter(|h| h.generation == self.generation)
        {
            holder.handed_off = Some(flag);
        }
    }
}

impl Drop for ApplyClaim {
    fn drop(&mut self) {
        let lane_waiting = {
            let mut held = self.claims.held();
            if held
                .get(&self.change_id)
                .is_some_and(|h| h.generation == self.generation)
            {
                held.remove(&self.change_id).is_some_and(|h| h.lane_waiting)
            } else {
                false
            }
        };
        // INVARIANT: Outside the lock: the callback may claim again.
        if lane_waiting {
            if let Some(release) = self.claims.lane_wait_release.get() {
                release(self.change_id);
            }
        }
    }
}

pub const APPLY_IN_PROGRESS_MESSAGE: &str =
    "This change is already being applied. Its outcome arrives when that apply finishes.";
