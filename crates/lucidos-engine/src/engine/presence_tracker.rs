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
const STALE_SLOT_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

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

struct PendingSlot {
    pongs: Vec<PresencePong>,
    notify: Arc<Notify>,
    expected: usize,
    /// INVARIANT: `Some(push_allowed)` once [`PresenceTracker::decide`] ran. The slot
    /// stays until the sweep, so a late pong can tell what it missed.
    decided: Option<bool>,
    inserted_at: Instant,
}

#[derive(Default)]
struct TrackerInner {
    pending: HashMap<Uuid, PendingSlot>,
}

#[derive(Default, Clone)]
pub struct PresenceTracker {
    inner: Arc<Mutex<TrackerInner>>,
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

#[cfg(test)]
mod tests {
    use super::*;

    use PresenceOutcome::{NotShown, Shown};

    fn req(
        notification_id: Uuid,
        device_id: &str,
        outcome: PresenceOutcome,
    ) -> PresencePongRequest {
        PresencePongRequest {
            notification_id,
            device_id: device_id.to_string(),
            outcome,
        }
    }

    #[test]
    fn s3_decide_reads_every_pong_recorded() {
        let tracker = PresenceTracker::new();
        let nid = Uuid::new_v4();
        let _notify = tracker.expect(nid, 2);

        tracker.record(req(nid, "dev-1", NotShown));
        tracker.record(req(nid, "dev-2", Shown));

        assert!(!tracker.decide(nid), "the second page showed the toast");
    }

    #[test]
    fn s3_decide_on_an_unknown_id_pushes() {
        let tracker = PresenceTracker::new();
        assert!(tracker.decide(Uuid::new_v4()));
    }

    #[test]
    fn s3_late_pong_after_decide_never_reopens_it() {
        let tracker = PresenceTracker::new();
        let pushed = Uuid::new_v4();
        tracker.expect(pushed, 1);
        tracker.record(req(pushed, "dev-1", NotShown));
        assert!(tracker.decide(pushed));
        tracker.record(req(pushed, "dev-2", Shown));
        assert!(tracker.decide(pushed));

        let suppressed = Uuid::new_v4();
        tracker.expect(suppressed, 2);
        tracker.record(req(suppressed, "dev-1", Shown));
        assert!(!tracker.decide(suppressed));
        tracker.record(req(suppressed, "dev-2", NotShown));
        assert!(!tracker.decide(suppressed));
    }

    #[tokio::test]
    async fn s3_all_candidates_pong_short_circuits_deadline() {
        let tracker = PresenceTracker::new();
        let nid = Uuid::new_v4();
        let notify = tracker.expect(nid, 2);

        let waiter = tokio::spawn({
            let notify = notify.clone();
            async move {
                tokio::time::timeout(std::time::Duration::from_secs(5), notify.notified())
                    .await
                    .expect("notify must fire before 5s")
            }
        });

        tokio::task::yield_now().await;
        tracker.record(req(nid, "dev-1", NotShown));
        tracker.record(req(nid, "dev-2", NotShown));

        waiter.await.unwrap();
        assert!(tracker.decide(nid));
    }

    #[tokio::test]
    async fn s3_pong_arriving_before_waiter_does_not_lose_wakeup() {
        let tracker = PresenceTracker::new();
        let nid = Uuid::new_v4();
        let notify = tracker.expect(nid, 1);

        tracker.record(req(nid, "dev-1", NotShown));

        tokio::time::timeout(std::time::Duration::from_millis(100), notify.notified())
            .await
            .expect("wakeup must survive the pre-await pong");
    }

    #[tokio::test]
    async fn s3_first_suppressing_pong_settles_without_waiting_for_the_rest() {
        let tracker = PresenceTracker::new();
        let nid = Uuid::new_v4();
        let notify = tracker.expect(nid, 3);

        tracker.record(req(nid, "dev-1", Shown));

        tokio::time::timeout(std::time::Duration::from_millis(100), notify.notified())
            .await
            .expect("a shown pong settles the decision on its own");
    }

    #[tokio::test]
    async fn s3_a_not_shown_pong_alone_does_not_settle() {
        let tracker = PresenceTracker::new();
        let nid = Uuid::new_v4();
        let notify = tracker.expect(nid, 2);

        tracker.record(req(nid, "dev-1", NotShown));

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), notify.notified())
                .await
                .is_err(),
            "one not_shown pong of two expected must leave the engine waiting"
        );
    }

    #[test]
    fn s3_pong_body_is_the_outcome_the_page_reports() {
        let nid = Uuid::new_v4();
        let parsed: PresencePongRequest = serde_json::from_value(serde_json::json!({
            "notification_id": nid,
            "device_id": "dev-1",
            "outcome": "auto_read",
        }))
        .unwrap();
        assert_eq!(parsed.outcome, PresenceOutcome::AutoRead);
        assert!(parsed.outcome.suppresses_push());
    }

    #[test]
    fn s3_only_not_shown_leaves_the_push_to_the_os() {
        use PresenceOutcome::*;
        for outcome in [Shown, AutoRead, Silenced] {
            assert!(outcome.suppresses_push(), "{outcome:?}");
        }
        assert!(!NotShown.suppresses_push());
    }

    #[test]
    fn s3_expect_sweeps_stale_slots() {
        let tracker = PresenceTracker::new();
        let stale_nid = Uuid::new_v4();
        let decided_nid = Uuid::new_v4();
        tracker.expect(stale_nid, 1);
        tracker.expect(decided_nid, 1);
        tracker.decide(decided_nid);

        {
            let mut g = tracker.inner.lock().unwrap();
            for nid in [stale_nid, decided_nid] {
                g.pending.get_mut(&nid).unwrap().inserted_at =
                    Instant::now() - STALE_SLOT_AFTER - std::time::Duration::from_secs(1);
            }
        }

        let fresh_nid = Uuid::new_v4();
        tracker.expect(fresh_nid, 1);

        let g = tracker.inner.lock().unwrap();
        assert!(
            !g.pending.contains_key(&stale_nid) && !g.pending.contains_key(&decided_nid),
            "stale slots must be swept on next expect()"
        );
        assert!(g.pending.contains_key(&fresh_nid));
    }

    #[test]
    fn s2_step_a_no_candidates_means_push_allowed() {
        assert!(decide_push_allowed(&[]));
    }

    #[test]
    fn s2_step_a_a_handled_pong_means_push_not_allowed() {
        use PresenceOutcome::{AutoRead, Shown, Silenced};
        for outcome in [Shown, AutoRead, Silenced] {
            assert!(
                !decide_push_allowed(&[PresencePong {
                    device_id: "dev-1".into(),
                    outcome,
                }]),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn s2_step_a_only_not_shown_pongs_means_push_allowed() {
        use PresenceOutcome::NotShown;
        let pongs = [
            PresencePong {
                device_id: "dev-1".into(),
                outcome: NotShown,
            },
            PresencePong {
                device_id: "dev-2".into(),
                outcome: NotShown,
            },
        ];
        assert!(decide_push_allowed(&pongs));
    }

    #[test]
    fn s2_multi_tab_one_shown_one_hidden_suppresses_push() {
        use PresenceOutcome::{NotShown, Shown};
        let pongs = [
            PresencePong {
                device_id: "dev-1".into(),
                outcome: NotShown,
            },
            PresencePong {
                device_id: "dev-1".into(),
                outcome: Shown,
            },
        ];
        assert!(!decide_push_allowed(&pongs));
    }

    #[tokio::test(start_paused = true)]
    async fn s3_deadline_long_enough_for_realistic_ios_cellular_pong() {
        use lucidos_core::ports::notifications::DEADLINE_MS;
        use std::time::Duration;

        const SIMULATED_RTT_MS: u64 = 1500;

        let tracker = PresenceTracker::new();
        let nid = Uuid::new_v4();
        let notify = tracker.expect(nid, 1);

        let tracker_clone = tracker.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(SIMULATED_RTT_MS)).await;
            tracker_clone.record(PresencePongRequest {
                notification_id: nid,
                device_id: "ios-cellular".into(),
                outcome: PresenceOutcome::Shown,
            });
        });

        let _ = tokio::time::timeout(Duration::from_millis(DEADLINE_MS as u64), notify.notified())
            .await;

        assert!(
            !tracker.decide(nid),
            "DEADLINE_MS={} is too short for a {} ms iOS-cellular pong — \
             engine times out before the page can answer, so push fires \
             on top of the in-app toast",
            DEADLINE_MS,
            SIMULATED_RTT_MS,
        );
    }
}
