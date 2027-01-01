use super::state::{Lane, Place, ResolvingBatch};
use super::LaneMember;
use crate::engine::thread_events::MessageOrigin;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BatchFailure {
    pub(super) batch_id: Uuid,
    pub(super) reason: String,
    pub(super) actor: Option<MessageOrigin>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LaneRecord {
    Queued(LaneMember),
    Unqueued(Uuid),
    Applied(Uuid),
    BatchStarted {
        batch_id: Uuid,
        base_sha: String,
        lane_thread_id: Uuid,
        members: Vec<LaneMember>,
    },
    BatchEnded(Uuid),
    BatchFailureRequested(BatchFailure),
    MissingMergesRetried {
        batch_id: Uuid,
    },
    IntegrationPaused {
        batch_id: Uuid,
        head_sha: String,
        notification_id: Uuid,
    },
    ArrivalsHeld {
        batch_id: Uuid,
        age_secs: u64,
    },
    ArrivalsReleased(Uuid),
}

pub(crate) fn fold(records: &[LaneRecord], is_pending: impl Fn(Uuid) -> bool) -> Lane {
    let mut lane = Lane::default();
    let mut queued = HashMap::new();
    for record in records {
        match record {
            LaneRecord::Queued(member) => {
                queued.insert(member.change_id, member);
                lane.hold(member.clone());
            }
            LaneRecord::ArrivalsHeld { batch_id, .. } => {
                lane.hold_arrivals(*batch_id);
            }
            LaneRecord::ArrivalsReleased(batch_id) => {
                lane.release_arrivals(*batch_id);
            }
            LaneRecord::Unqueued(id) => {
                queued.remove(id);
                lane.unqueue(*id);
            }
            LaneRecord::Applied(id) => {
                queued.remove(id);
                lane.landed(*id);
            }
            LaneRecord::BatchStarted {
                batch_id,
                base_sha,
                lane_thread_id,
                members,
            } => lane.open_batch(ResolvingBatch::new(
                *batch_id,
                base_sha.clone(),
                *lane_thread_id,
                members.clone(),
            )),
            LaneRecord::BatchFailureRequested(_)
            | LaneRecord::MissingMergesRetried { .. }
            | LaneRecord::IntegrationPaused { .. } => {}
            LaneRecord::BatchEnded(batch_id) => {
                if let Some(batch) = lane.end_batch(*batch_id) {
                    for member in batch.members().filter(|m| m.remote.is_some()) {
                        if let Some(source) = queued.get(&member.change_id) {
                            lane.wait((*source).clone());
                        }
                    }
                }
            }
        }
    }
    lane.retain_waiting(is_pending);
    lane
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct LaneRestore {
    pub(crate) lane: Lane,
    pub(super) remote_failure: Option<BatchFailure>,
    pub(crate) missing_merges_retried: HashSet<Uuid>,
    pub(crate) integration_pauses: HashMap<(Uuid, String), Uuid>,
    pub(crate) opened_here: HashSet<Uuid>,
    pub(crate) stranded: Vec<Uuid>,
    pub(crate) hold_age_secs: Option<u64>,
}

impl LaneRestore {
    pub(crate) fn of(records: &[LaneRecord], is_pending: impl Fn(Uuid) -> bool) -> Self {
        let lane = fold(records, &is_pending);
        let stranded = stranded(records, &lane, &is_pending);
        let hold_age_secs = lane.arrival_hold().and_then(|hold| {
            records.iter().rev().find_map(|record| match record {
                LaneRecord::ArrivalsHeld { batch_id, age_secs } if *batch_id == hold.batch_id => {
                    Some(*age_secs)
                }
                _ => None,
            })
        });
        let remote_failure = lane.resolving().and_then(|batch| {
            records.iter().rev().find_map(|record| match record {
                LaneRecord::BatchFailureRequested(failure)
                    if failure.batch_id == batch.batch_id =>
                {
                    Some(failure.clone())
                }
                _ => None,
            })
        });
        let mut missing_merges_retried = HashSet::new();
        let mut integration_pauses = HashMap::new();
        if let Some(batch) = lane.resolving() {
            for record in records {
                match record {
                    LaneRecord::MissingMergesRetried { batch_id }
                        if *batch_id == batch.batch_id =>
                    {
                        missing_merges_retried.insert(*batch_id);
                    }
                    LaneRecord::IntegrationPaused {
                        batch_id,
                        head_sha,
                        notification_id,
                    } if *batch_id == batch.batch_id => {
                        integration_pauses
                            .entry((*batch_id, head_sha.clone()))
                            .or_insert(*notification_id);
                    }
                    _ => {}
                }
            }
        }
        Self {
            remote_failure,
            missing_merges_retried,
            integration_pauses,
            hold_age_secs,
            lane,
            opened_here: records
                .iter()
                .filter_map(|record| match record {
                    LaneRecord::BatchStarted { batch_id, .. } => Some(*batch_id),
                    _ => None,
                })
                .collect(),
            stranded,
        }
    }
}

fn stranded(records: &[LaneRecord], lane: &Lane, is_pending: impl Fn(Uuid) -> bool) -> Vec<Uuid> {
    let mut order = Vec::new();
    let mut queued = HashMap::new();
    for record in records {
        let (change_id, is_queued) = match record {
            LaneRecord::Queued(member) => (member.change_id, true),
            LaneRecord::Unqueued(id) | LaneRecord::Applied(id) => (*id, false),
            LaneRecord::BatchStarted { .. }
            | LaneRecord::BatchEnded(_)
            | LaneRecord::BatchFailureRequested(_)
            | LaneRecord::MissingMergesRetried { .. }
            | LaneRecord::IntegrationPaused { .. }
            | LaneRecord::ArrivalsHeld { .. }
            | LaneRecord::ArrivalsReleased(_) => continue,
        };
        if queued.insert(change_id, is_queued).is_none() {
            order.push(change_id);
        }
    }
    order
        .into_iter()
        .filter(|id| queued[id] && is_pending(*id) && lane.place(*id) == Place::Absent)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LaneThreadState {
    NotOpened,
    Finished,
    /// INVARIANT: A turn was cut off, stopped or failed, or waits on a question. Agent
    /// recovery and the thread's own Continue own it from here.
    Unfinished,
    /// INVARIANT: Its latest run failed because the AI model was unreachable, and nothing
    /// started or asked to continue since. Carries that run's error.
    ModelUnreachable(String),
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BatchRecovery {
    OpenLaneThread,
    Land,
    /// INVARIANT: Wait for the lane thread: a user switch resumes it, and a crash leaves
    /// it a Continue. The lane opens no second batch meanwhile.
    AwaitLaneThread,
    WaitForModel(String),
    Fail,
}

/// INVARIANT: The open batch's next step after a restart. Never a second resolution:
/// a crashed lane thread is never resumed by the lane, only by its own
/// cause-gated recovery or a Continue. A run that ended because the model was
/// unreachable did not crash, so the lane retries it.
pub(crate) fn batch_recovery(thread: LaneThreadState) -> BatchRecovery {
    match thread {
        LaneThreadState::NotOpened => BatchRecovery::OpenLaneThread,
        LaneThreadState::Finished => BatchRecovery::Land,
        LaneThreadState::Unfinished => BatchRecovery::AwaitLaneThread,
        LaneThreadState::ModelUnreachable(reason) => BatchRecovery::WaitForModel(reason),
        LaneThreadState::Closed => BatchRecovery::Fail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(n: u8) -> LaneMember {
        LaneMember {
            change_id: Uuid::from_bytes([n; 16]),
            snapshot_sha: format!("snap{n}"),
            remote: None,
        }
    }

    fn id(n: u8) -> Uuid {
        member(n).change_id
    }

    const BATCH: Uuid = Uuid::from_bytes([9; 16]);
    const LANE_THREAD: Uuid = Uuid::from_bytes([8; 16]);

    fn started(members: Vec<LaneMember>) -> LaneRecord {
        LaneRecord::BatchStarted {
            batch_id: BATCH,
            base_sha: "base".into(),
            lane_thread_id: LANE_THREAD,
            members,
        }
    }

    fn all_pending(_: Uuid) -> bool {
        true
    }

    #[test]
    fn a_restart_at_every_lane_step_rebuilds_that_step() {
        let history = [
            LaneRecord::Queued(member(1)),
            LaneRecord::Applied(id(1)),
            LaneRecord::Queued(member(2)),
            LaneRecord::Queued(member(3)),
            started(vec![member(2), member(3)]),
            LaneRecord::Queued(member(4)),
            LaneRecord::Applied(id(2)),
            LaneRecord::Applied(id(3)),
            LaneRecord::BatchEnded(BATCH),
            LaneRecord::Applied(id(4)),
        ];
        let expected: Vec<(Vec<LaneMember>, Option<Vec<LaneMember>>)> = vec![
            (vec![member(1)], None),
            (vec![], None),
            (vec![member(2)], None),
            (vec![member(2), member(3)], None),
            (vec![], Some(vec![member(2), member(3)])),
            (vec![member(4)], Some(vec![member(2), member(3)])),
            (vec![member(4)], Some(vec![member(3)])),
            (vec![member(4)], Some(vec![])),
            (vec![member(4)], None),
            (vec![], None),
        ];
        for (cut, (waiting, unlanded)) in expected.into_iter().enumerate() {
            let lane = fold(&history[..=cut], all_pending);
            assert_eq!(
                lane.waiting(),
                waiting.as_slice(),
                "waiting after step {cut}"
            );
            assert_eq!(
                lane.resolving()
                    .map(|b| b.unlanded().cloned().collect::<Vec<_>>()),
                unlanded,
                "resolving after step {cut}"
            );
        }
    }

    #[test]
    fn an_open_batch_recovers_a_remote_member_without_a_local_row() {
        let mut remote = member(2);
        remote.remote = Some(
            crate::engine::thread_events::landing_lane::RemoteLaneSource {
                oid: "queue-object".into(),
                title: "Remote change".into(),
                summary: "From another host".into(),
                branch: "remote-change".into(),
                gateway: None,
            },
        );
        let restored = LaneRestore::of(&[started(vec![remote.clone()])], |_| false);
        let batch = restored.lane.resolving().unwrap();
        assert_eq!(batch.unlanded().collect::<Vec<_>>(), vec![&remote]);
    }

    #[test]
    fn a_restart_at_batch_open_opens_the_lane_thread() {
        let history = [LaneRecord::Queued(member(2)), started(vec![member(2)])];
        let lane = fold(&history, all_pending);
        let batch = lane.resolving().expect("the batch survives");
        assert_eq!(batch.lane_thread_id, LANE_THREAD);
        assert_eq!(
            batch_recovery(LaneThreadState::NotOpened),
            BatchRecovery::OpenLaneThread
        );
    }

    #[test]
    fn a_restart_mid_resolution_waits_for_the_lane_thread() {
        let history = [
            LaneRecord::Queued(member(2)),
            started(vec![member(2)]),
            LaneRecord::Queued(member(5)),
        ];
        let mut lane = fold(&history, all_pending);
        assert_eq!(
            batch_recovery(LaneThreadState::Unfinished),
            BatchRecovery::AwaitLaneThread
        );
        assert!(lane.take_pass().is_empty(), "no second batch meanwhile");
        assert_eq!(lane.place(id(5)), Place::Waiting);
    }

    #[test]
    fn a_restart_after_a_clean_finish_lands_the_batch() {
        assert_eq!(
            batch_recovery(LaneThreadState::Finished),
            BatchRecovery::Land
        );
    }

    #[test]
    fn a_restart_after_the_lane_thread_closed_fails_the_batch() {
        assert_eq!(batch_recovery(LaneThreadState::Closed), BatchRecovery::Fail);
    }

    #[test]
    fn a_restart_between_announcements_leaves_only_the_rest() {
        let history = [
            started(vec![member(2), member(3)]),
            LaneRecord::Applied(id(2)),
        ];
        let lane = fold(&history, all_pending);
        let batch = lane.resolving().expect("still open");
        assert_eq!(
            batch.unlanded().cloned().collect::<Vec<_>>(),
            vec![member(3)]
        );
    }

    #[test]
    fn a_change_no_longer_pending_leaves_the_queue() {
        let history = [LaneRecord::Queued(member(1)), LaneRecord::Queued(member(2))];
        let lane = fold(&history, |change| change != id(1));
        assert_eq!(lane.waiting(), &[member(2)]);
    }

    #[test]
    fn an_unqueued_change_is_not_rebuilt() {
        let history = [LaneRecord::Queued(member(1)), LaneRecord::Unqueued(id(1))];
        assert!(fold(&history, all_pending).waiting().is_empty());
    }

    #[test]
    fn a_requeue_after_a_failed_batch_takes_the_new_snapshot() {
        let again = LaneMember {
            snapshot_sha: "snap2-again".into(),
            ..member(2)
        };
        let history = [
            LaneRecord::Queued(member(2)),
            started(vec![member(2)]),
            LaneRecord::BatchEnded(BATCH),
            LaneRecord::Unqueued(id(2)),
            LaneRecord::Queued(again.clone()),
        ];
        let lane = fold(&history, all_pending);
        assert_eq!(lane.waiting(), &[again]);
        assert!(lane.resolving().is_none());
    }

    #[test]
    fn a_restore_knows_every_batch_this_workspace_opened() {
        let closed = Uuid::from_bytes([7; 16]);
        let history = [
            LaneRecord::BatchStarted {
                batch_id: closed,
                base_sha: "b".into(),
                lane_thread_id: Uuid::new_v4(),
                members: vec![member(1)],
            },
            LaneRecord::BatchEnded(closed),
            started(vec![member(2)]),
        ];
        let restore = LaneRestore::of(&history, all_pending);
        assert_eq!(restore.opened_here, HashSet::from([closed, BATCH]));
        assert_eq!(restore.lane.resolving().map(|b| b.batch_id), Some(BATCH));
        assert_eq!(LaneRestore::of(&[], all_pending), LaneRestore::default());
    }

    #[test]
    fn a_restart_names_the_members_a_failed_batch_left_queued() {
        let history = [
            LaneRecord::Queued(member(1)),
            LaneRecord::Queued(member(2)),
            LaneRecord::Queued(member(3)),
            started(vec![member(1), member(2), member(3)]),
            LaneRecord::Applied(id(3)),
            LaneRecord::Queued(member(4)),
            LaneRecord::BatchEnded(BATCH),
            LaneRecord::Unqueued(id(2)),
            LaneRecord::Queued(member(5)),
            LaneRecord::Queued(member(6)),
            started(vec![member(6)]),
        ];
        assert_eq!(LaneRestore::of(&history, all_pending).stranded, vec![id(1)]);
        let gone = LaneRestore::of(&history, |change| change != id(1));
        assert!(gone.stranded.is_empty(), "no longer pending, so not queued");
    }

    fn held(age_secs: u64) -> LaneRecord {
        LaneRecord::ArrivalsHeld {
            batch_id: BATCH,
            age_secs,
        }
    }

    #[test]
    fn a_restart_during_a_hold_rebuilds_its_arrivals_in_order() {
        let history = [
            started(vec![member(1)]),
            LaneRecord::Queued(member(2)),
            held(120),
            LaneRecord::Queued(member(3)),
            LaneRecord::Queued(member(4)),
        ];
        let restore = LaneRestore::of(&history, all_pending);
        let hold = restore.lane.arrival_hold().expect("the hold survives");
        assert_eq!(hold.batch_id, BATCH);
        assert_eq!(hold.arrivals(), &[id(3), id(4)]);
        assert_eq!(restore.lane.waiting(), &[member(2), member(3), member(4)]);
        assert_eq!(restore.hold_age_secs, Some(120));
        assert!(restore.stranded.is_empty());
    }

    #[test]
    fn a_released_or_ended_hold_is_not_rebuilt() {
        let base = [
            started(vec![member(1)]),
            held(5),
            LaneRecord::Queued(member(2)),
        ];
        for end in [
            LaneRecord::ArrivalsReleased(BATCH),
            LaneRecord::BatchEnded(BATCH),
        ] {
            let mut history = base.to_vec();
            history.push(end.clone());
            let restore = LaneRestore::of(&history, all_pending);
            assert!(restore.lane.arrival_hold().is_none(), "after {end:?}");
            assert_eq!(restore.hold_age_secs, None);
            assert_eq!(restore.lane.waiting(), &[member(2)]);
        }
    }

    #[test]
    fn a_held_arrival_no_longer_pending_leaves_the_hold() {
        let history = [
            started(vec![member(1)]),
            held(5),
            LaneRecord::Queued(member(2)),
            LaneRecord::Queued(member(3)),
        ];
        let lane = fold(&history, |change| change != id(2));
        assert_eq!(lane.arrival_hold().unwrap().arrivals(), &[id(3)]);
    }

    #[test]
    fn a_failed_batch_is_not_rebuilt() {
        let history = [
            LaneRecord::Queued(member(2)),
            started(vec![member(2)]),
            LaneRecord::BatchEnded(BATCH),
            LaneRecord::Unqueued(id(2)),
        ];
        let lane = fold(&history, all_pending);
        assert!(lane.resolving().is_none());
        assert_eq!(lane.place(id(2)), Place::Absent);
    }

    #[test]
    fn restore_folds_missing_merges_retry_and_integration_pauses_for_open_batch() {
        let notif_a = Uuid::from_bytes([1; 16]);
        let notif_b = Uuid::from_bytes([2; 16]);
        let open_history = [
            LaneRecord::Queued(member(1)),
            started(vec![member(1)]),
            LaneRecord::MissingMergesRetried { batch_id: BATCH },
            LaneRecord::IntegrationPaused {
                batch_id: BATCH,
                head_sha: "head-a".into(),
                notification_id: notif_a,
            },
            LaneRecord::IntegrationPaused {
                batch_id: BATCH,
                head_sha: "head-b".into(),
                notification_id: notif_b,
            },
        ];
        let restore = LaneRestore::of(&open_history, all_pending);
        assert!(restore.missing_merges_retried.contains(&BATCH));
        assert_eq!(
            restore.integration_pauses.get(&(BATCH, "head-a".into())),
            Some(&notif_a)
        );
        assert_eq!(
            restore.integration_pauses.get(&(BATCH, "head-b".into())),
            Some(&notif_b)
        );

        let mut ended_history = open_history.to_vec();
        ended_history.push(LaneRecord::BatchEnded(BATCH));
        let ended = LaneRestore::of(&ended_history, all_pending);
        assert!(ended.missing_merges_retried.is_empty());
        assert!(ended.integration_pauses.is_empty());
    }
}
