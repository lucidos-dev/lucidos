//! INVARIANT: The engine task that runs the landing lane.
//!
//! One task owns the [`Lane`] and takes one message at a time, so the queue,
//! the batch and every pass agree without a lock. Apply hands a change in and
//! waits on a oneshot for the answer. The lane thread's completion, Discard,
//! Set aside, Cancel and a closed thread reach it over the same channel.
//! Anything that waits on the lane itself, or on the lane thread, runs in a
//! spawned task, or the lane would wait on itself.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::integration::{
    closed_lanes_opened_here, create_lane_branch, ensure_lane_worktree, land_integration,
    lane_worktrees, main_before_last_move, retire_lane_worktree, verify_integration,
    IntegrationLanding, LaneLandingContext, LaneWorktree,
};
use super::lander_lock::{LanderLock, LanderLockAttempt, ANOTHER_LANDER};
use super::landing::{
    find_landing_merge, publish_clean_pass, CleanPass, LandingInput, LandingMerge, LandingStep,
};
use super::landing_check::LandingCheckScope;
use super::lane_thread::{
    lane_thread_closures, lane_thread_state, lane_thread_still_works, lane_thread_title,
    lane_turn_reason, LaneThreadEnd, LANE_THREAD_CLOSED, LANE_THREAD_CLOSING_EVENT_TYPES,
};
use super::recovery::{batch_recovery, BatchFailure, BatchRecovery, LaneRecord, LaneRestore};
use super::remote::{self, QueueNote};
use super::settle_restored_lane;
use super::snapshot::LaneSnapshot;
use super::state::{Lane, LaneRemoval, Place, ResolvingBatch};
use super::{handoff_started, LaneHoldRelease, LaneMember};
use crate::core::changes::{Change, ChangeStatus};
use crate::core::event_hooks::{PendingEvent, LANE_LANDING_REQUESTED_EVENT};
use crate::core::prefs::LANDING_SETTING;
use crate::engine::apply_all_driver::ApplyAllDriveMsg;
use crate::engine::change_ops::apply_claim::ApplyClaim;
use crate::engine::event_bus::{
    AskedLaneLanding, BusEvent, EmittedEvent, LagReplay, ReplayScope, SystemEvent,
};
use crate::engine::git_ops::{
    branch_changed_files_checked, branch_head_sha, commits_in_range, files_have_client_update,
    find_worktree_for_branch, lane_branch, push_main_in_background, HardenCertificate, HardenTier,
    LandingOrder, PlanMarkerKind, WorktreeLookup, MAIN_LOCKS,
};
use crate::engine::merge_prompts::{build_lane_catch_up_prompt, build_lane_thread_prompt};
use crate::engine::session_claim::SpawnClaim;
use crate::engine::thread_events::landing_lane::LandingSetting;
use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent, UnqueueReason};
use crate::engine::until_restored::UntilRestored;
use crate::engine::{ApplyResult, ApplyStatus, LandingServiceImpl};

pub(crate) struct Submission {
    pub(crate) change: Change,
    pub(crate) claim: ApplyClaim,
    pub(crate) actor: Option<MessageOrigin>,
    pub(crate) snapshot_sha: String,
}

pub(crate) type LaneAnswer = Result<ApplyResult, String>;

pub(crate) enum RetryQueuedOutcome {
    Answered(LaneAnswer),
    NotInLane(Box<Submission>),
}

pub(crate) enum LaneMsg {
    SettingChanged,
    Submit(Box<Submission>, oneshot::Sender<LaneAnswer>),
    RetryQueued(Box<Submission>, oneshot::Sender<RetryQueuedOutcome>),
    ThreadEnded {
        batch_id: Uuid,
        thread_id: Uuid,
        end: LaneThreadEnd,
    },
    /// INVARIANT: The lane thread is free after a clean finish. The hold keeps a new run
    /// off it while the batch lands.
    Land {
        batch_id: Uuid,
        hold: Box<SpawnClaim>,
    },
    Cancel {
        batch_id: Uuid,
        actor: Option<MessageOrigin>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    ThreadClosed {
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    },
    ThreadSettleChanged(Option<Uuid>),
    Withdrawn(Uuid, UnqueueReason),
    ClaimReleased(Uuid),
    OriginAnswered,
    MainFollowed(String),
    Remove {
        change_id: Uuid,
        actor: Option<MessageOrigin>,
        reply: oneshot::Sender<Result<(), LaneRemoval>>,
    },
    /// INVARIANT: Apply All was canceled: its members leave the lane. The reply names
    /// the members the lane held, so Apply All leaves their threads alone.
    CancelMembers {
        members: Vec<(Uuid, Uuid)>,
        actor: Option<MessageOrigin>,
        reply: oneshot::Sender<Vec<Uuid>>,
    },
    PressOpened(Uuid),
    PressSubmitted(Uuid),
    /// INVARIANT: Recovery rebuilt the lane from events. The driver handles nothing
    /// before it (`UntilRestored`).
    Restored(Box<LaneRestore>),
    HoldCapReached(Uuid),
}

impl LaneMsg {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::SettingChanged => "SettingChanged",
            Self::Submit(..) => "Submit",
            Self::RetryQueued(..) => "RetryQueued",
            Self::ThreadEnded { .. } => "ThreadEnded",
            Self::Land { .. } => "Land",
            Self::Cancel { .. } => "Cancel",
            Self::ThreadClosed { .. } => "ThreadClosed",
            Self::ThreadSettleChanged(_) => "ThreadSettleChanged",
            Self::Withdrawn(..) => "Withdrawn",
            Self::ClaimReleased(_) => "ClaimReleased",
            Self::OriginAnswered => "OriginAnswered",
            Self::MainFollowed(_) => "MainFollowed",
            Self::Remove { .. } => "Remove",
            Self::CancelMembers { .. } => "CancelMembers",
            Self::PressOpened(_) => "PressOpened",
            Self::PressSubmitted(_) => "PressSubmitted",
            Self::Restored(_) => "Restored",
            Self::HoldCapReached(_) => "HoldCapReached",
        }
    }
}

const ARRIVAL_HOLD_CAP: Duration = Duration::from_secs(15 * 60);

const QUEUED_BEHIND_BATCH: &str = "Queued in the landing lane. It would not land cleanly onto \
     main while a batch resolves, so it resolves in the next batch.";
const GATHERING_FOR_PRESS: &str = "Queued in the landing lane. It would not land cleanly onto \
     main, so it resolves in one batch with the rest of the Apply All.";
const RESOLVING_IN_BATCH: &str = "It would not land cleanly onto main, so it resolves in a \
     lane batch. It lands when the batch does.";
const HELD_FOR_BATCH: &str = "Queued in the landing lane. A lane batch is hardening again \
     after catching up with main, so it lands after that batch, in arrival order.";
const WAITING_FOR_ORIGIN: &str = "Queued in the landing lane. origin did not take the push, so \
     it lands on the lane's next try.";
const LANDING_FAILED: &str = "The landing lane could not land this change";
const CANCELED: &str = "Canceled from the landing lane.";
const REMOVED: &str = "Removed from the landing lane.";
const BATCH_FAILED_BEFORE_RESTART: &str = "Its lane batch failed before the engine restarted.";
const LANE_PLAN_REASON: &str = "Lane batch: integrates changes whose own plans were \
     cleared at Apply.";

struct PassMember {
    member: LaneMember,
    local: Option<LocalPassMember>,
    actor: Option<MessageOrigin>,
    /// Why the repository's landing check set this member aside, if it did.
    landing_check_failure: Option<String>,
}

struct LocalPassMember {
    change: Change,
    claim: ApplyClaim,
}

/// INVARIANT: Only one batch resolves at a time. Remember all its announced heads,
/// including heads it may return to after a reset.
#[derive(Default)]
struct AnnouncedUnhardened {
    batch: Option<Uuid>,
    heads: HashSet<String>,
}

impl AnnouncedUnhardened {
    fn contains(&self, batch: Uuid, head: &str) -> bool {
        self.batch == Some(batch) && self.heads.contains(head)
    }

    fn record(&mut self, batch: Uuid, head: String) {
        if self.batch != Some(batch) {
            self.batch = Some(batch);
            self.heads.clear();
        }
        self.heads.insert(head);
    }
}

struct Driver {
    setting: LandingSetting,
    engine: Arc<LandingServiceImpl>,
    repo_root: PathBuf,
    workspace: PathBuf,
    landing_check: LandingCheckScope,
    lane: Lane,
    actors: HashMap<Uuid, Option<MessageOrigin>>,
    // INVARIANT: Keep the submitting batch's identity while the lane owns the change.
    apply_all_owners: HashMap<Uuid, Uuid>,
    held: HashMap<Uuid, PassMember>,
    /// INVARIANT: The batch being landed: from its lane thread settling after a clean
    /// finish until it lands, fails, or goes back to its lane thread.
    landing: Option<Uuid>,
    /// INVARIANT: A resolving batch whose clean turn end deferred landing while the lane
    /// thread awaited a child or event wait. Re-checked if a wait cancels or a child
    /// settles without waking the lane thread.
    deferred_landing: Option<(Uuid, Uuid)>,
    announced_unhardened: AnnouncedUnhardened,
    hook_reentered: AnnouncedUnhardened,
    waiting_for_origin: Option<String>,
    /// INVARIANT: Taken on the first intake from origin and kept while the engine lives.
    lander_lock: Option<LanderLock>,
    another_lander: bool,
    lander_eligible: bool,
    multiple_landers: bool,
    batch_waiting_for_origin: Option<(Uuid, Uuid)>,
    remote_batch_failure: Option<BatchFailure>,
    /// INVARIANT: Waiting members a pass returned because `origin` refused it. They pass
    /// again when `origin` answers, even while a batch holds the queue.
    origin_waiters: HashSet<Uuid>,
    /// INVARIANT: Members the hold cap released while their apply claim was busy. They
    /// pass once the claim frees, even while a batch holds the queue.
    cap_owed: HashSet<Uuid>,
    /// INVARIANT: Restored uncertified members whose handoff or origin state
    /// could not be checked at boot. `publish_handoff` and `run_pass` verify
    /// them before pushing to origin or landing locally.
    unverified_restored_handoffs: HashSet<Uuid>,
    /// INVARIANT: Returned domain events from an enforcing `LaneLandingRequested`
    /// allow on a restored `ChangeQueued` snapshot. Keyed to the exact snapshot
    /// SHA and spent atomically with `ChangeApplied` or `ChangeHandoffStarted`.
    restored_asked: HashMap<Uuid, (String, AskedLaneLanding)>,
    /// INVARIANT: Handed-off members already confirmed on `origin/main` whose
    /// `ChangeApplied` event is still unrecorded. Keyed to the confirmed
    /// snapshot SHA so a newer snapshot never reuses the entry.
    origin_landed_handoffs: HashMap<Uuid, String>,
    until_restored: UntilRestored<LaneMsg>,
}

const UNCERTIFIED_RESTORED_SNAPSHOT: &str =
    "This queued snapshot is not covered by a full harden certificate. Apply it again to harden and land it.";

enum RemoteHandoffState {
    ActiveOnOrigin,
    LandedOnOriginMain,
    NotOnOrigin,
}

enum HandoffOutcome {
    WaitingForLander,
    AlreadyLandedOnOrigin,
    Failed(String),
}

impl LandingServiceImpl {
    pub(crate) fn notify_landing_lane(&self, msg: LaneMsg) {
        if self.state.landing_lane_tx.send(msg).is_err() {
            log_legacy!(
                "[LandingLane] driver gone, dropping a message; recovery rebuilds the lane"
            );
        }
    }

    pub(crate) async fn submit_to_landing_lane(&self, submission: Submission) -> LaneAnswer {
        let change_id = submission.change.id;
        let batch_id = submission.claim.apply_all_batch_id();
        let (reply, answer) = oneshot::channel();
        self.notify_landing_lane(LaneMsg::Submit(Box::new(submission), reply));
        let answer = answer.await.unwrap_or_else(|_| {
            Err("The landing lane stopped before it answered. Apply again.".into())
        });
        if matches!(&answer, Ok(r) if matches!(r.status, ApplyStatus::Queued)) {
            self.notify_apply_all_outcome(batch_id, ApplyAllDriveMsg::Laned(change_id));
        }
        answer
    }

    pub(crate) async fn retry_queued_in_landing_lane(
        &self,
        submission: Submission,
    ) -> RetryQueuedOutcome {
        let change_id = submission.change.id;
        let batch_id = submission.claim.apply_all_batch_id();
        let (reply, answer) = oneshot::channel();
        self.notify_landing_lane(LaneMsg::RetryQueued(Box::new(submission), reply));
        let outcome = answer.await.unwrap_or_else(|_| {
            RetryQueuedOutcome::Answered(Err(
                "The landing lane stopped before it answered. Apply again.".into(),
            ))
        });
        if matches!(
            &outcome,
            RetryQueuedOutcome::Answered(Ok(r)) if matches!(r.status, ApplyStatus::Queued)
        ) {
            self.notify_apply_all_outcome(batch_id, ApplyAllDriveMsg::Laned(change_id));
        }
        outcome
    }

    pub fn report_lane_thread_end(&self, batch_id: Uuid, thread_id: Uuid, end: LaneThreadEnd) {
        self.notify_landing_lane(LaneMsg::ThreadEnded {
            batch_id,
            thread_id,
            end,
        });
    }

    pub async fn cancel_lane_batch(
        &self,
        batch_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        let (reply, answer) = oneshot::channel();
        self.notify_landing_lane(LaneMsg::Cancel {
            batch_id,
            actor,
            reply,
        });
        answer
            .await
            .unwrap_or_else(|_| Err("The landing lane stopped before it answered.".into()))
    }

    pub async fn remove_from_landing_lane(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<Result<(), LaneRemoval>, String> {
        let (reply, answer) = oneshot::channel();
        self.notify_landing_lane(LaneMsg::Remove {
            change_id,
            actor,
            reply,
        });
        answer
            .await
            .map_err(|_| "The landing lane stopped before it answered.".to_string())
    }

    pub(crate) async fn cancel_lane_members(
        &self,
        members: Vec<(Uuid, Uuid)>,
        actor: Option<MessageOrigin>,
    ) -> Vec<Uuid> {
        let (reply, answer) = oneshot::channel();
        self.notify_landing_lane(LaneMsg::CancelMembers {
            members,
            actor,
            reply,
        });
        answer.await.unwrap_or_default()
    }

    pub(crate) fn open_lane_press(&self, press_id: Uuid) {
        self.notify_landing_lane(LaneMsg::PressOpened(press_id));
    }

    pub(crate) fn submit_lane_press(&self, press_id: Uuid) {
        self.notify_landing_lane(LaneMsg::PressSubmitted(press_id));
    }

    pub(crate) fn notify_origin_answered(&self) {
        if self.state.claim_origin_answer() {
            self.notify_landing_lane(LaneMsg::OriginAnswered);
        }
    }

    pub fn landing_lane_snapshot(&self) -> LaneSnapshot {
        match self.state.landing_lane_snapshot.read() {
            Ok(snapshot) => snapshot.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// The landing setting this engine acts on. Every reader goes through here.
    pub(crate) async fn landing_setting(&self) -> Result<LandingSetting, String> {
        let stored = LANDING_SETTING
            .try_read(self.pool())
            .await
            .map_err(|error| format!("Could not read the landing setting: {error}"));
        LandingSetting::effective(self.machine_made_workspace, stored)
    }

    pub fn start_landing_lane_driver(self: &Arc<Self>) {
        let Some(mut rx) = self.take_landing_lane_rx() else {
            log_legacy!("[LandingLane] driver receiver missing, lane not started");
            return;
        };
        let mut driver = Driver {
            setting: LandingSetting::effective::<_, ()>(
                self.machine_made_workspace,
                Ok(LANDING_SETTING.default_text()),
            )
            .unwrap_or_default(),
            engine: self.clone(),
            repo_root: self.repo_root().to_path_buf(),
            workspace: self.workspace_path().to_path_buf(),
            landing_check: LandingCheckScope::of_workspace(self.workspace_path()),
            lane: Lane::default(),
            actors: HashMap::new(),
            apply_all_owners: HashMap::new(),
            held: HashMap::new(),
            landing: None,
            deferred_landing: None,
            announced_unhardened: AnnouncedUnhardened::default(),
            hook_reentered: AnnouncedUnhardened::default(),
            waiting_for_origin: None,
            lander_lock: None,
            another_lander: false,
            lander_eligible: crate::paths::has_lucidos_source() && !self.machine_made_workspace,
            multiple_landers: false,
            batch_waiting_for_origin: None,
            remote_batch_failure: None,
            origin_waiters: HashSet::new(),
            cap_owed: HashSet::new(),
            unverified_restored_handoffs: HashSet::new(),
            restored_asked: HashMap::new(),
            origin_landed_handoffs: HashMap::new(),
            until_restored: UntilRestored::default(),
        };
        // INVARIANT: Weak: the claims live on the engine, so a strong handle would cycle.
        let engine = Arc::downgrade(self);
        self.apply_claims.on_lane_wait_release(move |change_id| {
            if let Some(engine) = engine.upgrade() {
                engine.notify_landing_lane(LaneMsg::ClaimReleased(change_id));
            }
        });
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let is_restore = matches!(msg, LaneMsg::Restored(_));
                for msg in driver.until_restored.admit(msg, is_restore) {
                    let kind = msg.kind();
                    crate::engine::stall_log::lane_step(kind, Box::pin(driver.handle(msg))).await;
                    driver
                        .apply_all_owners
                        .retain(|id, _| driver.lane.place(*id) != Place::Absent);
                }
            }
            log_legacy!("[LandingLane] driver exiting, channel closed");
        });
        self.start_lane_event_feed();
    }

    fn start_lane_event_feed(self: &Arc<Self>) {
        let (mut rx, mut replay) = LagReplay::subscribe(
            &self.event_bus,
            ReplayScope::Workspace,
            Some(lane_event_types()),
        );
        let engine = self.clone();
        tokio::spawn(async move {
            while forward_lane_events(rx.recv().await, &mut replay, engine.pool(), |msg| {
                engine.notify_landing_lane(msg)
            })
            .await
            {}
        });
    }

    /// INVARIANT: Rebuild the lane from events and git after a restart.
    ///
    /// Runs after agent recovery decided the lane thread's own fate (a switch
    /// resume queued, or a Continue offered) and before the queued resumes
    /// drain. It always sends `Restored`, since the driver handles nothing
    /// before it. When the events cannot be read, the lane starts empty and
    /// retires no lane worktree.
    pub async fn recover_landing_lane(self: &Arc<Self>) {
        let restore = match self.read_lane_restore().await {
            Ok(restore) => restore,
            Err(e) => {
                log_legacy!(
                    "[LandingLane] recovery could not read the lane: {}; it starts empty",
                    e
                );
                LaneRestore::default()
            }
        };
        log_legacy!(
            "[LandingLane] recovered {} waiting change(s), batch open: {}",
            restore.lane.waiting().len(),
            restore.lane.resolving().is_some()
        );
        self.notify_landing_lane(LaneMsg::Restored(Box::new(restore)));
    }

    async fn read_lane_restore(
        &self,
    ) -> Result<LaneRestore, Box<dyn std::error::Error + Send + Sync>> {
        settle_restored_lane(self.pool(), &self.event_bus).await?;
        let records = load_lane_records(self.pool()).await?;
        if records.is_empty() {
            return Ok(LaneRestore::default());
        }
        let pending: HashSet<Uuid> =
            sqlx::query_scalar("SELECT id FROM changes WHERE status = 'pending'")
                .fetch_all(self.pool())
                .await?
                .into_iter()
                .collect();
        Ok(LaneRestore::of(&records, |id| pending.contains(&id)))
    }
}

impl Driver {
    async fn handle(&mut self, msg: LaneMsg) {
        match msg {
            LaneMsg::Submit(submission, reply) => {
                let answer = Box::pin(self.submit(*submission)).await;
                // INVARIANT: A caller that stopped waiting still gets its change landed.
                let _ = reply.send(answer);
            }
            LaneMsg::RetryQueued(submission, reply) => {
                let outcome = Box::pin(self.submit_if_present(*submission)).await;
                let _ = reply.send(outcome);
            }
            LaneMsg::ThreadEnded {
                batch_id,
                thread_id,
                end,
            } => Box::pin(self.thread_ended(batch_id, thread_id, end)).await,
            LaneMsg::Land { batch_id, hold } => Box::pin(self.land_batch(batch_id, *hold)).await,
            LaneMsg::Cancel {
                batch_id,
                actor,
                reply,
            } => {
                let answer = Box::pin(self.cancel(batch_id, actor)).await;
                let _ = reply.send(answer);
            }
            LaneMsg::ThreadClosed { thread_id, actor } => {
                if let Some(batch_id) = self.lane.batch_of_lane_thread(thread_id) {
                    Box::pin(self.end_from_outside(batch_id, LANE_THREAD_CLOSED, actor)).await;
                } else {
                    Box::pin(self.recheck_deferred_landing(None)).await;
                }
            }
            LaneMsg::ThreadSettleChanged(thread_id) => {
                Box::pin(self.recheck_deferred_landing(thread_id)).await;
            }
            LaneMsg::Withdrawn(change_id, reason) => {
                Box::pin(self.withdraw(change_id, reason, None)).await;
            }
            LaneMsg::ClaimReleased(change_id) => {
                log_legacy!("[LandingLane] {} is free to claim again", change_id);
                if self.cap_owed.remove(&change_id) && self.lane.queue_held() {
                    let taken = self.lane.take_members(&HashSet::from([change_id]));
                    let members = self.claim_members(taken, None).await;
                    self.note_cap_owed(&members, [change_id]);
                    Box::pin(self.run_pass(members)).await;
                    self.announce().await;
                }
                Box::pin(self.run_waiting()).await;
            }
            LaneMsg::MainFollowed(repo) => {
                if self.setting == LandingSetting::Here
                    && self.repo_root == Path::new(&repo)
                    && self.lane.resolving().is_some()
                {
                    self.multiple_landers = true;
                    self.announce().await;
                }
            }
            LaneMsg::OriginAnswered => {
                self.engine.state.take_origin_answer();
                if self.setting == LandingSetting::AnotherHost {
                    Box::pin(self.heal_landed_waiting()).await;
                    Box::pin(self.run_waiting()).await;
                    self.announce().await;
                } else {
                    Box::pin(self.retry_remote_failure()).await;
                    Box::pin(self.intake_origin()).await;
                    Box::pin(self.retry_origin()).await;
                    Box::pin(self.heal_landed_waiting()).await;
                }
            }
            LaneMsg::Remove {
                change_id,
                actor,
                reply,
            } => {
                let answer = Box::pin(self.remove(change_id, actor, None)).await;
                let _ = reply.send(answer);
            }
            LaneMsg::CancelMembers {
                members,
                actor,
                reply,
            } => {
                let held = Box::pin(self.cancel_members(&members, actor)).await;
                let _ = reply.send(held);
            }
            LaneMsg::PressOpened(press_id) => {
                self.lane.open_press(press_id);
                if !self.lane.waiting().is_empty() {
                    self.announce().await;
                }
            }
            LaneMsg::PressSubmitted(press_id) => {
                if self.lane.submit_press(press_id) {
                    log_legacy!("[LandingLane] press {} is in, the queue passes", press_id);
                    Box::pin(self.run_waiting()).await;
                }
            }
            LaneMsg::Restored(restore) => {
                self.read_setting().await;
                Box::pin(self.restore(*restore)).await;
            }
            LaneMsg::SettingChanged => {
                self.read_setting().await;
                if self.setting == LandingSetting::AnotherHost {
                    self.lander_lock = None;
                    self.another_lander = false;
                    self.multiple_landers = false;
                    Box::pin(self.retry_remote_failure()).await;
                }
                self.engine.engine().nudge_follow_main();
                self.announce().await;
            }
            LaneMsg::HoldCapReached(batch_id) => {
                Box::pin(self.hold_cap_reached(batch_id)).await;
            }
        }
        self.publish();
    }

    async fn intake_origin(&mut self) {
        if self.setting == LandingSetting::AnotherHost
            || crate::runtime::is_packaged()
            || !matches!(
                crate::engine::git_ops::origin_remote(&self.repo_root).await,
                crate::engine::git_ops::GitAnswer::Yes
            )
        {
            return;
        }
        let entries = match remote::read_queue(&self.repo_root).await {
            Ok(entries) => entries,
            Err(error) => {
                self.wait_for_origin(error);
                return;
            }
        };
        let known = entries.iter().all(Result::is_ok);
        let advertised: HashMap<_, _> = entries
            .iter()
            .filter_map(|entry| {
                let member = entry.as_ref().ok()?;
                Some((member.change_id, member.remote.as_ref()?.oid.as_str()))
            })
            .collect();
        let advertisement_gone = |member: &LaneMember| {
            member.remote.as_ref().is_some_and(|source| {
                advertised.get(&member.change_id).copied() != Some(source.oid.as_str())
            })
        };
        if known {
            let consumed: Vec<_> = self
                .lane
                .waiting()
                .iter()
                .filter(|m| advertisement_gone(m))
                .cloned()
                .collect();
            if !consumed.is_empty() {
                self.multiple_landers = true;
            }
            for member in consumed {
                self.lane.unqueue(member.change_id);
                self.restore_promoted(member).await;
            }
            if let Some(batch) = self
                .lane
                .resolving()
                .cloned()
                .filter(|batch| batch.unlanded().any(advertisement_gone))
            {
                self.multiple_landers = true;
                let healed = self.heal_landed_members(&batch).await;
                if self
                    .lane
                    .resolving()
                    .is_some_and(ResolvingBatch::all_landed)
                {
                    let post = branch_head_sha(&self.repo_root, "main")
                        .await
                        .unwrap_or_default();
                    self.close_landed(&batch, batch.base_sha.clone(), post, None, healed, None)
                        .await;
                } else {
                    self.end_from_outside(batch.batch_id, "Another lander took a queue ref.", None)
                        .await;
                }
                // INVARIANT: Closing a batch may publish results for other entries from
                // this read. Intake again only after getting fresh refs.
                self.announce().await;
                if self.lane.resolving().is_none() {
                    self.engine.engine().nudge_follow_main();
                }
                return;
            }
        }
        if !self.hold_lander_lock().await {
            self.give_queue_to_lander().await;
            self.announce().await;
            return;
        }
        let mut arrivals = Vec::new();
        let mut promoted = HashSet::new();
        for entry in entries {
            let member = match entry {
                Ok(member) => member,
                Err(error) => {
                    self.wait_for_origin(error);
                    continue;
                }
            };
            if self.lane.attach_remote(&member) {
                if !self.lane.is_held(member.change_id) {
                    promoted.insert(member.change_id);
                }
                continue;
            }
            if self.lane.place(member.change_id) != Place::Absent {
                continue;
            }
            if self.lane.arrival_hold().is_some() {
                self.lane.hold(member);
            } else {
                arrivals.push(member);
            }
        }
        if (!arrivals.is_empty() || !promoted.is_empty()) && self.lane.arrival_hold().is_none() {
            let taken = self.lane.take_members(&promoted);
            let mut members = self.claim_members(taken, None).await;
            members.extend(self.claim_waiting(None).await);
            members.extend(self.claim_members(arrivals, None).await);
            Box::pin(self.run_pass(members)).await;
        }
        self.announce().await;
    }

    /// INVARIANT: Only the lock holder lands origin's queue. An engine refused the lock
    /// drops the remote members it restored, so the holder alone lands them.
    async fn give_queue_to_lander(&mut self) {
        let remote: Vec<Uuid> = self
            .lane
            .waiting()
            .iter()
            .filter(|member| member.remote.is_some())
            .map(|member| member.change_id)
            .collect();
        for change_id in remote {
            self.lane.unqueue(change_id);
        }
        if let Some(batch) = self
            .lane
            .resolving()
            .cloned()
            .filter(|batch| batch.unlanded().any(|member| member.remote.is_some()))
        {
            self.end_from_outside(batch.batch_id, ANOTHER_LANDER, None)
                .await;
        }
    }

    async fn hold_lander_lock(&mut self) -> bool {
        if self.lander_lock.is_some() {
            return true;
        }
        match LanderLock::try_take(&self.repo_root).await {
            Ok(LanderLockAttempt::Taken(lock)) => {
                log_legacy!("[LandingLane] this engine is the host's lander for its repository");
                self.lander_lock = Some(lock);
                self.another_lander = false;
                true
            }
            Ok(LanderLockAttempt::HeldElsewhere) => {
                self.another_lander = true;
                false
            }
            Err(error) => {
                self.wait_for_origin(error);
                false
            }
        }
    }

    async fn read_setting(&mut self) {
        if let Err(error) = self.read_setting_for_landing().await {
            log_legacy!("[LandingLane] {error}");
        }
    }

    async fn read_setting_for_landing(&mut self) -> Result<(), String> {
        self.setting = self.engine.landing_setting().await?;
        Ok(())
    }

    fn publish(&self) {
        let mut snapshot = super::snapshot::snapshot_of(&self.lane, self.landing);
        snapshot.setting = self.setting;
        snapshot.lander_eligible = self.lander_eligible;
        snapshot.multiple_landers = self.multiple_landers;
        snapshot.waiting_for_origin = self
            .waiting_for_origin
            .clone()
            .or_else(|| self.another_lander.then(|| ANOTHER_LANDER.to_string()));
        match self.engine.state.landing_lane_snapshot.write() {
            Ok(mut published) => *published = snapshot,
            Err(poisoned) => *poisoned.into_inner() = snapshot,
        }
    }

    async fn announce(&self) {
        self.publish();
        self.engine.broadcast_changes_updated().await;
    }

    async fn submit(&mut self, sub: Submission) -> LaneAnswer {
        match self.submit_if_present(sub).await {
            RetryQueuedOutcome::Answered(answer) => answer,
            RetryQueuedOutcome::NotInLane(sub) => self.arrive(*sub).await,
        }
    }

    async fn submit_if_present(&mut self, sub: Submission) -> RetryQueuedOutcome {
        let change_id = sub.change.id;
        let claim_batch = self
            .apply_all_owners
            .get(&change_id)
            .copied()
            .or(sub.claim.apply_all_batch_id());
        match self.lane.place(change_id) {
            Place::Resolving => {
                // INVARIANT: The lane holds every member's claim, so this Apply got one
                // only because the lane lost it. The lane takes it back.
                let thread = sub.change_thread();
                let member = self
                    .lane
                    .resolving()
                    .and_then(|b| b.members().find(|m| m.change_id == change_id).cloned());
                if let Some(member) = member.filter(|member| member.remote.is_none()) {
                    self.held.entry(change_id).or_insert(PassMember {
                        landing_check_failure: None,
                        member,
                        local: Some(LocalPassMember {
                            change: sub.change,
                            claim: sub.claim.with_apply_all_batch(claim_batch),
                        }),
                        actor: sub.actor,
                    });
                }
                RetryQueuedOutcome::Answered(Ok(queued(change_id, thread, RESOLVING_IN_BATCH)))
            }
            Place::Waiting if self.lane.is_held(change_id) => RetryQueuedOutcome::Answered(Ok(
                queued(change_id, sub.change_thread(), HELD_FOR_BATCH),
            )),
            Place::Waiting if self.lane.queue_held() => RetryQueuedOutcome::Answered(Ok(queued(
                change_id,
                sub.change_thread(),
                self.why_waiting(),
            ))),
            Place::Waiting => {
                if self
                    .lane
                    .waiting()
                    .iter()
                    .any(|m| m.change_id == change_id && m.remote.is_some())
                {
                    return RetryQueuedOutcome::Answered(Ok(queued(
                        change_id,
                        sub.change_thread(),
                        "Waiting for the lander",
                    )));
                }
                if self
                    .lane
                    .waiting()
                    .iter()
                    .any(|m| m.change_id == change_id && m.snapshot_sha != sub.snapshot_sha)
                {
                    return RetryQueuedOutcome::Answered(Ok(queued(
                        change_id,
                        sub.change_thread(),
                        "An earlier snapshot is already queued",
                    )));
                }
                let mut members = self.claim_waiting(Some(change_id)).await;
                let thread = sub.change_thread();
                members.push(PassMember {
                    landing_check_failure: None,
                    member: LaneMember {
                        change_id,
                        snapshot_sha: sub.snapshot_sha,
                        remote: None,
                    },
                    local: Some(LocalPassMember {
                        change: sub.change,
                        claim: sub.claim.with_apply_all_batch(claim_batch),
                    }),
                    actor: sub.actor,
                });
                RetryQueuedOutcome::Answered(self.pass_answer(members, change_id, thread).await)
            }
            Place::Absent => RetryQueuedOutcome::NotInLane(Box::new(sub)),
        }
    }

    async fn arrive(&mut self, sub: Submission) -> LaneAnswer {
        let change_id = sub.change.id;
        let batch_id = sub.claim.apply_all_batch_id();
        let thread = sub.change_thread();
        let event_thread = thread.unwrap_or(change_id);
        let member = LaneMember {
            change_id,
            snapshot_sha: sub.snapshot_sha.clone(),
            remote: None,
        };
        if let Err(error) = self
            .engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: event_thread,
                event: ThreadEvent::ChangeQueued {
                    change_id: change_id.to_string(),
                    snapshot_sha: member.snapshot_sha.clone(),
                },
                meta: EventMeta::with_actor(sub.actor.clone()),
            })
            .await
        {
            let reason = format!("Could not queue the change: {error}");
            self.engine
                .emit_apply_failed(event_thread, change_id, &reason, sub.actor, batch_id)
                .await;
            return Err(reason);
        }
        if let Some(batch_id) = batch_id {
            self.apply_all_owners.insert(change_id, batch_id);
        }
        if self.lane.arrival_hold().is_some() {
            self.lane.hold(member);
            self.actors.insert(change_id, sub.actor);
            self.announce().await;
            return Ok(queued(change_id, thread, HELD_FOR_BATCH));
        }
        let mut members = self.claim_waiting(None).await;
        members.push(PassMember {
            landing_check_failure: None,
            member,
            local: Some(LocalPassMember {
                change: sub.change,
                claim: sub.claim,
            }),
            actor: sub.actor,
        });
        self.pass_answer(members, change_id, thread).await
    }

    async fn pass_answer(
        &mut self,
        members: Vec<PassMember>,
        change_id: Uuid,
        thread: Option<Uuid>,
    ) -> LaneAnswer {
        let answer = Box::pin(self.run_pass(members)).await.remove(&change_id);
        answer.unwrap_or_else(|| Ok(queued(change_id, thread, self.why_waiting())))
    }

    fn why_waiting(&self) -> &'static str {
        if self.lane.gathering() {
            GATHERING_FOR_PRESS
        } else {
            QUEUED_BEHIND_BATCH
        }
    }

    /// INVARIANT: Take the waiting members for a pass, claiming each. One whose claim
    /// another holds stays queued, and that claim's release runs the pass
    /// again ([`LaneMsg::ClaimReleased`]). One whose row could not be read
    /// stays queued for the next lane message. One no longer pending leaves with
    /// `ChangeUnqueued`, so no restart queues it again.
    /// `skip` is a member the caller already holds.
    async fn claim_waiting(&mut self, skip: Option<Uuid>) -> Vec<PassMember> {
        let taken = self.lane.take_pass();
        self.claim_members(taken, skip).await
    }

    async fn claim_members(
        &mut self,
        taken: Vec<LaneMember>,
        skip: Option<Uuid>,
    ) -> Vec<PassMember> {
        let mut members = Vec::new();
        for member in taken {
            if Some(member.change_id) == skip {
                continue;
            }
            if member.remote.is_some() {
                members.push(PassMember {
                    landing_check_failure: None,
                    member,
                    local: None,
                    actor: None,
                });
                continue;
            }
            let Some(claim) = self
                .engine
                .apply_claims
                .try_claim_for_lane(member.change_id)
            else {
                self.lane.wait(member);
                continue;
            };
            let claim =
                claim.with_apply_all_batch(self.apply_all_owners.get(&member.change_id).copied());
            match self.engine.changes().get_by_id(member.change_id).await {
                Ok(Some(change)) if change.is_pending() => {
                    let actor = self.actors.remove(&member.change_id).flatten();
                    members.push(PassMember {
                        landing_check_failure: None,
                        member,
                        local: Some(LocalPassMember { change, claim }),
                        actor,
                    });
                }
                Ok(change) => {
                    self.actors.remove(&member.change_id);
                    self.unverified_restored_handoffs.remove(&member.change_id);
                    self.origin_landed_handoffs.remove(&member.change_id);
                    self.leave_resolved(member, change).await;
                }
                Err(e) => {
                    log_legacy!(
                        "[LandingLane] could not read {}: {}; the next lane message tries again",
                        member.change_id,
                        e
                    );
                    self.lane.wait(member);
                }
            }
        }
        members
    }

    async fn leave_resolved(&mut self, member: LaneMember, change: Option<Change>) {
        let Some(reason) = unqueue_reason_for(change.as_ref().map(Change::status)) else {
            return;
        };
        log_legacy!(
            "[LandingLane] {} is no longer pending, leaving the lane",
            member.change_id
        );
        let thread = change
            .as_ref()
            .and_then(|c| c.thread_id)
            .unwrap_or(member.change_id);
        self.emit_unqueued(thread, member.change_id, reason, None)
            .await;
    }

    fn push_after(&self, order: &LandingOrder) {
        if *order == LandingOrder::LocalFirst {
            push_main_in_background(&self.repo_root, &self.engine.event_bus);
        }
    }

    fn wait_for_origin(&mut self, why: String) {
        log_legacy!("[LandingLane] waiting for origin: {}", why);
        self.waiting_for_origin = Some(why);
    }

    async fn retry_origin(&mut self) {
        if self.waiting_for_origin.is_none() {
            return;
        }
        log_legacy!("[LandingLane] origin answered, trying the landing again");
        self.land_batch_waiting_for_origin().await;
        if self.lane.arrival_hold().is_some() {
            return;
        }
        let waiters = std::mem::take(&mut self.origin_waiters);
        let taken = if self.lane.queue_held() {
            self.lane.take_members(&waiters)
        } else {
            self.lane.take_pass()
        };
        let members = self.claim_members(taken, None).await;
        Box::pin(self.run_pass(members)).await;
    }

    async fn land_batch_waiting_for_origin(&mut self) {
        if let Some((batch_id, thread_id)) = self.batch_waiting_for_origin.take() {
            if self.lane.resolving_batch(batch_id).is_some() {
                self.land_settled_thread(batch_id, thread_id).await;
            }
        }
    }

    async fn handoff(&mut self, member: PassMember) -> LaneAnswer {
        let id = member.member.change_id;
        let thread = member.change_thread();
        let outcome = self.publish_handoff(&member).await;
        let message = match outcome {
            Ok(HandoffOutcome::AlreadyLandedOnOrigin) => {
                return self.settle_origin_landed_pass_member(member).await;
            }
            Ok(HandoffOutcome::Failed(reason)) => {
                let batch_id = member.apply_all_batch_id();
                self.engine
                    .emit_apply_failed(member.thread(), id, &reason, member.actor, batch_id)
                    .await;
                if let Some(local) = member.local {
                    self.spawn_settle_source(local.change, member.member.snapshot_sha, false);
                }
                return Err(reason);
            }
            Ok(HandoffOutcome::WaitingForLander) => "Waiting for the lander".to_string(),
            Err(error) => {
                let reason = format!("Waiting for origin: {error}");
                self.wait_for_origin(reason.clone());
                reason
            }
        };
        self.actors.insert(id, member.actor);
        self.lane.wait(member.member);
        Ok(queued(id, thread, &message))
    }

    async fn publish_handoff(&mut self, member: &PassMember) -> Result<HandoffOutcome, String> {
        let id = member.member.change_id;
        let snapshot = &member.member.snapshot_sha;
        let thread_id = member.thread();
        let started = handoff_started(self.engine.pool(), id)
            .await
            .map_err(|e| e.to_string())?;
        if let Some((oid, target, note)) = remote::read_result(&self.repo_root, id).await? {
            if started {
                if target != *snapshot {
                    return Err("The lander's result names a different snapshot.".into());
                }
                self.unverified_restored_handoffs.remove(&id);
                self.engine
                    .event_bus
                    .emit(BusEvent::Thread {
                        thread_id,
                        event: ThreadEvent::ChangeUnqueued {
                            change_id: id.to_string(),
                            reason: if note.removed {
                                UnqueueReason::Removed
                            } else {
                                UnqueueReason::LandingFailed
                            },
                        },
                        meta: EventMeta::default(),
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                if let Err(error) = remote::clear_result(&self.repo_root, id, &oid).await {
                    log_legacy!("[LandingLane] could not clear the consumed result: {error}");
                }
                return Ok(HandoffOutcome::Failed(note.reason));
            }
            remote::clear_result(&self.repo_root, id, &oid).await?;
        }
        let change = &member
            .local
            .as_ref()
            .ok_or("The source change is unavailable.")?
            .change;
        if self.unverified_restored_handoffs.contains(&id) {
            if remote::queue_oid(&self.repo_root, id).await?.is_some() {
                self.unverified_restored_handoffs.remove(&id);
            } else if started && self.snapshot_on_origin_main(snapshot).await? {
                self.unverified_restored_handoffs.remove(&id);
                return Ok(HandoffOutcome::AlreadyLandedOnOrigin);
            } else {
                self.unverified_restored_handoffs.remove(&id);
                match self
                    .verify_restored_snapshot(change, snapshot, thread_id)
                    .await
                {
                    Ok(Some(asked)) => {
                        self.restored_asked
                            .insert(id, (snapshot.to_string(), asked));
                    }
                    Ok(None) => {}
                    Err(reason) => {
                        self.restored_asked.remove(&id);
                        self.emit_unqueued(thread_id, id, UnqueueReason::LandingFailed, None)
                            .await;
                        return Ok(HandoffOutcome::Failed(reason));
                    }
                }
            }
        } else if started
            && remote::queue_oid(&self.repo_root, id).await?.is_none()
            && self.snapshot_on_origin_main(snapshot).await?
        {
            return Ok(HandoffOutcome::AlreadyLandedOnOrigin);
        }
        if !started {
            let handoff_event = ThreadEvent::ChangeHandoffStarted {
                change_id: id.to_string(),
            };
            let meta = EventMeta::with_actor(member.actor.clone());
            match self.take_restored_asked(id, snapshot) {
                Some(asked) => {
                    self.engine
                        .event_bus
                        .emit_asked_lane_thread_event(asked, thread_id, handoff_event, meta)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                None => {
                    self.engine
                        .event_bus
                        .emit(BusEvent::Thread {
                            thread_id,
                            event: handoff_event,
                            meta,
                        })
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        let note = QueueNote {
            title: member_title(change),
            summary: change
                .summary
                .clone()
                .unwrap_or_else(|| change.description.clone()),
            branch: change.branch_name.clone(),
            gateway: crate::landing_gateway::local_label(),
        };
        remote::push_queue(&self.repo_root, id, snapshot, note).await?;
        Ok(HandoffOutcome::WaitingForLander)
    }

    async fn settle_origin_landed_pass_member(&mut self, member: PassMember) -> LaneAnswer {
        let id = member.member.change_id;
        let snapshot = member.member.snapshot_sha.clone();
        let settle = member.settle(true);
        let lane_member = member.member.clone();
        let actor = member.actor.clone();
        let merge = match find_landing_merge(&self.repo_root, &snapshot).await {
            Ok(merge) => merge,
            Err(error) => {
                log_legacy!(
                    "[LandingLane] could not search origin/main for {}: {}",
                    id,
                    error
                );
                self.origin_landed_handoffs.insert(id, snapshot.clone());
                self.unverified_restored_handoffs.remove(&id);
                self.actors.insert(id, actor);
                self.lane.wait(lane_member);
                return Err(error);
            }
        };
        match self.announce_landing(member, merge.as_ref()).await {
            Ok(applied) => {
                self.actors.remove(&id);
                self.unverified_restored_handoffs.remove(&id);
                self.origin_landed_handoffs.remove(&id);
                if let Some(engine) = self.engine.try_engine() {
                    engine.nudge_follow_main();
                }
                if let Some(s) = settle {
                    self.spawn_settle_source(s.change, s.snapshot, true);
                }
                Ok(applied)
            }
            Err(error) => {
                log_legacy!(
                    "[LandingLane] Could not record recovered origin landing for {}: {}",
                    id,
                    error
                );
                self.origin_landed_handoffs.insert(id, snapshot);
                self.unverified_restored_handoffs.remove(&id);
                self.actors.insert(id, actor);
                self.lane.wait(lane_member);
                Err(error)
            }
        }
    }

    fn take_restored_asked(
        &mut self,
        change_id: Uuid,
        snapshot_sha: &str,
    ) -> Option<AskedLaneLanding> {
        self.restored_asked
            .remove(&change_id)
            .and_then(|(sha, asked)| (sha == snapshot_sha).then_some(asked))
    }

    /// INVARIANT: Runs outside `MAIN_LOCKS` for a single restored `ChangeQueued`
    /// snapshot, using the exact recorded `snapshot_sha` and its files (never
    /// the live branch tip). Preserves the Stage 2 legacy certificate floor and
    /// observes legacy refusals with `built_in_refused = true`.
    async fn verify_restored_snapshot(
        &self,
        change: &Change,
        snapshot_sha: &str,
        thread: Uuid,
    ) -> Result<Option<AskedLaneLanding>, String> {
        let kind_ctx = crate::engine::change_ops::load_apply_kind_context(
            self.engine.pool(),
            change.thread_id,
        )
        .await;
        let repo_root = Path::new(&change.repo_root);
        let files = branch_changed_files_checked(repo_root, snapshot_sha)
            .await
            .ok();
        let hardened = !kind_ctx.is_app()
            && HardenCertificate::load(self.engine.pool(), repo_root, &change.branch_name)
                .await
                .is_some_and(|c| c.covers(snapshot_sha, HardenTier::Full));
        let legacy_ok =
            !crate::engine::change_ops::apply_must_harden(&kind_ctx, hardened, files.as_deref());
        let hooks_armed = self
            .engine
            .event_bus
            .any_hooks_armed_on(LANE_LANDING_REQUESTED_EVENT)
            .await
            .unwrap_or(true);
        let build_pending = || {
            let mut payload = serde_json::json!({
                "repo_root": change.repo_root,
                "branch_name": change.branch_name,
                "commit_sha": snapshot_sha,
                "is_lane_batch": false,
                "member_snapshots": [snapshot_sha],
                "remote": false,
                "coding_agent_kind": kind_ctx.kind.as_str(),
                "change_id": change.id.to_string(),
                "thread_id": thread.to_string(),
            });
            if let (Some(files), Some(obj)) = (&files, payload.as_object_mut()) {
                obj.insert("files".to_string(), serde_json::json!(files));
            }
            PendingEvent {
                event_type: LANE_LANDING_REQUESTED_EVENT.to_string(),
                payload,
            }
        };
        if !legacy_ok {
            if hooks_armed {
                self.engine
                    .event_bus
                    .observe_lane_landing_hooks(&build_pending(), Some(thread), true)
                    .await;
            }
            return Err(UNCERTIFIED_RESTORED_SNAPSHOT.to_string());
        }
        if !hooks_armed {
            return Ok(None);
        }
        match self
            .engine
            .event_bus
            .ask_lane_landing_hooks(build_pending(), Some(thread), Some(false))
            .await
        {
            Ok(asked) => Ok(asked.has_returned_events().then_some(asked)),
            Err(refusal) => Err(refusal.reason),
        }
    }

    async fn verify_deferred_local_member(&mut self, member: &PassMember) -> Result<(), String> {
        let id = member.member.change_id;
        if !self.unverified_restored_handoffs.remove(&id) {
            return Ok(());
        }
        let Some(local) = member.local.as_ref() else {
            return Err(UNCERTIFIED_RESTORED_SNAPSHOT.to_string());
        };
        match self
            .verify_restored_snapshot(&local.change, &member.member.snapshot_sha, member.thread())
            .await
        {
            Ok(Some(asked)) => {
                self.restored_asked
                    .insert(id, (member.member.snapshot_sha.clone(), asked));
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(reason) => {
                self.restored_asked.remove(&id);
                Err(reason)
            }
        }
    }

    async fn run_pass(&mut self, members: Vec<PassMember>) -> HashMap<Uuid, LaneAnswer> {
        let mut answers = HashMap::new();
        if members.is_empty() {
            return answers;
        }
        let mut remaining = Vec::with_capacity(members.len());
        let mut settled_origin = false;
        for member in members {
            let id = member.member.change_id;
            let confirmed = member.member.remote.is_none()
                && self
                    .origin_landed_handoffs
                    .get(&id)
                    .is_some_and(|sha| sha == &member.member.snapshot_sha);
            if confirmed {
                answers.insert(id, self.settle_origin_landed_pass_member(member).await);
                settled_origin = true;
            } else {
                if member.member.remote.is_none() {
                    self.origin_landed_handoffs.remove(&id);
                }
                remaining.push(member);
            }
        }
        if settled_origin {
            self.announce().await;
            if remaining.is_empty() {
                return answers;
            }
        }
        let members = remaining;
        let engine = self.engine.clone();
        let gate = engine.state.landing_setting_gate.lock().await;
        if let Err(error) = self.read_setting_for_landing().await {
            self.wait_for_origin(error.clone());
            for member in members {
                let id = member.member.change_id;
                answers.insert(id, Ok(queued(id, member.change_thread(), &error)));
                self.actors.insert(id, member.actor);
                self.lane.wait(member.member);
            }
            self.announce().await;
            return answers;
        }
        if self.setting == LandingSetting::AnotherHost {
            drop(gate);
            self.waiting_for_origin = None;
            for member in members {
                let id = member.member.change_id;
                if member.member.remote.is_some() {
                    self.restore_promoted(member.member).await;
                } else {
                    answers.insert(id, self.handoff(member).await);
                }
            }
            self.announce().await;
            return answers;
        }
        let mut local = Vec::with_capacity(members.len());
        for member in members {
            let id = member.member.change_id;
            if member.member.remote.is_some() {
                local.push(member);
                continue;
            }
            match handoff_started(self.engine.pool(), id).await {
                Ok(false) => {
                    if let Err(reason) = self.verify_deferred_local_member(&member).await {
                        let settle = member.settle(false);
                        self.emit_unqueued(member.thread(), id, UnqueueReason::LandingFailed, None)
                            .await;
                        let batch_id = member.apply_all_batch_id();
                        self.engine
                            .emit_apply_failed(member.thread(), id, &reason, member.actor, batch_id)
                            .await;
                        if let Some(s) = settle {
                            self.spawn_settle_source(s.change, s.snapshot, false);
                        }
                        answers.insert(id, Err(reason));
                        continue;
                    }
                    local.push(member);
                }
                Ok(true) => {
                    answers.insert(id, self.handoff(member).await);
                }
                Err(error) => {
                    let why = format!("Could not read the change's landing hand-off: {error}");
                    answers.insert(id, Ok(queued(id, member.change_thread(), &why)));
                    self.actors.insert(id, member.actor);
                    self.lane.wait(member.member);
                }
            }
        }
        let members = local;
        if members.is_empty() {
            self.announce().await;
            return answers;
        }
        let inputs: Vec<LandingInput> = members.iter().map(landing_input).collect();
        let mut settle = Vec::new();
        let remote: Vec<_> = members
            .iter()
            .map(|m| &m.member)
            .filter(|m| m.remote.is_some())
            .collect();
        let order = if remote.is_empty() {
            crate::landing_gateway::landing_order().await
        } else {
            LandingOrder::OriginFirst
        };
        let published = publish_clean_pass(
            &remote,
            &MAIN_LOCKS,
            &self.repo_root,
            &self.landing_check,
            &order,
            &inputs,
        )
        .await;
        if published
            .as_ref()
            .is_ok_and(|pass| matches!(pass, CleanPass::Published(p) if p.moved_main()))
        {
            self.push_after(&order);
        }
        drop(gate);
        let publication = match published {
            Ok(CleanPass::Published(publication)) => publication,
            Ok(CleanPass::WaitingForOrigin(why)) => {
                self.wait_for_origin(why);
                for m in members {
                    let id = m.member.change_id;
                    answers.insert(id, Ok(queued(id, m.change_thread(), WAITING_FOR_ORIGIN)));
                    self.actors.insert(id, m.actor);
                    self.origin_waiters.insert(id);
                    self.lane.wait(m.member);
                }
                self.announce().await;
                return answers;
            }
            Err(e) => {
                for m in members {
                    let id = m.member.change_id;
                    settle.extend(m.settle(false));
                    answers.insert(id, Err(self.fail_member(m, &e).await));
                }
                self.settle_sources(settle);
                return answers;
            }
        };
        self.waiting_for_origin = None;
        if publication.moved_main()
            && publication.chain.steps.iter().any(|(id, step)| {
                matches!(step, LandingStep::Landed(_))
                    && members
                        .iter()
                        .any(|m| m.member.change_id == *id && m.member.remote.is_some())
            })
        {
            self.report_remote_landing(&publication.base, &publication.chain.tip)
                .await;
        }
        self.land_batch_waiting_for_origin().await;
        let mut members: HashMap<Uuid, PassMember> = members
            .into_iter()
            .map(|m| (m.member.change_id, m))
            .collect();
        let mut set_aside = Vec::new();
        for (change_id, step) in &publication.chain.steps {
            let Some(m) = members.remove(change_id) else {
                continue;
            };
            let outcome = PassOutcome::of(step, publication.failed.as_deref());
            let source_settle = outcome.settles_source().and_then(|landed| m.settle(landed));
            let m_remote = m.member.remote.as_ref().map(|_| m.member.clone());
            let answer = match outcome {
                PassOutcome::Lands(merge) => self.announce_landing(m, Some(merge)).await,
                PassOutcome::AlreadyOnMain => self.announce_landing(m, None).await,
                PassOutcome::Fails(e) => Err(self.fail_member(m, e).await),
                PassOutcome::SetAside(check_failure) => {
                    let mut m = m;
                    m.landing_check_failure = check_failure.map(str::to_string);
                    set_aside.push(m);
                    continue;
                }
            };
            if let Some(member) = m_remote.filter(|_| answer.is_ok()) {
                self.restore_promoted(member).await;
            }
            if let Some(mut source) = source_settle {
                source.landed &= answer.is_ok();
                settle.push(source);
            }
            answers.insert(*change_id, answer);
        }
        self.take_in_set_aside(set_aside, publication.main_now(), &mut answers)
            .await;
        self.announce().await;
        self.settle_sources(settle);
        answers
    }

    async fn take_in_set_aside(
        &mut self,
        set_aside: Vec<PassMember>,
        base: &str,
        answers: &mut HashMap<Uuid, LaneAnswer>,
    ) {
        let members: Vec<LaneMember> = set_aside.iter().map(|m| m.member.clone()).collect();
        for m in &members {
            self.restored_asked.remove(&m.change_id);
        }
        let opened = self
            .lane
            .set_aside(Uuid::new_v4(), base.to_string(), Uuid::new_v4(), members)
            .cloned();
        let Some(batch) = opened else {
            let why = self.why_waiting();
            for m in set_aside {
                let id = m.member.change_id;
                answers.insert(id, Ok(queued(id, m.change_thread(), why)));
                self.actors.insert(id, m.actor);
            }
            return;
        };
        log_legacy!(
            "[LandingLane] batch {} opened with {} member(s), lane thread {}",
            batch.batch_id,
            set_aside.len(),
            batch.lane_thread_id
        );
        self.engine
            .event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::LaneBatchStarted {
                    batch_id: batch.batch_id,
                    members: batch.members().cloned().collect(),
                    base_sha: batch.base_sha.clone(),
                    lane_thread_id: batch.lane_thread_id,
                }),
                "[LandingLane] LaneBatchStarted",
            )
            .await;
        let branch = lane_branch(batch.batch_id);
        if let Err(e) = create_lane_branch(&self.repo_root, &branch, &batch.base_sha).await {
            log_legacy!("[LandingLane] could not create {} yet: {}", branch, e);
        }
        for m in set_aside {
            let id = m.member.change_id;
            answers.insert(id, Ok(queued(id, m.change_thread(), RESOLVING_IN_BATCH)));
            self.held.insert(id, m);
        }
        self.open_lane_thread(&batch);
    }

    fn open_lane_thread(&self, batch: &ResolvingBatch) {
        let briefs: Vec<OwnedBrief> = batch
            .unlanded()
            .filter_map(|m| self.held.get(&m.change_id))
            .map(OwnedBrief::of)
            .collect();
        let titles: Vec<String> = briefs.iter().map(|b| b.title.clone()).collect();
        let title = lane_thread_title(&titles);
        let engine = self.engine.clone();
        let repo_root = self.repo_root.clone();
        let workspace = self.workspace.clone();
        let batch_id = batch.batch_id;
        let thread_id = batch.lane_thread_id;
        let base = batch.base_sha.clone();
        tokio::spawn(async move {
            let lane = LaneWorktree::of(&workspace, batch_id);
            if let Err(e) = ensure_lane_worktree(&repo_root, &workspace, &lane, &base).await {
                engine.report_lane_thread_end(
                    batch_id,
                    thread_id,
                    LaneThreadEnd::Failed(format!("The lane could not create its worktree: {e}")),
                );
                return;
            }
            if let Err(e) = engine
                .engine()
                .record_planned(
                    &repo_root,
                    &lane.branch,
                    PlanMarkerKind::AcknowledgedSimple,
                    None,
                    Some(LANE_PLAN_REASON),
                    &[],
                    &base,
                )
                .await
            {
                log_legacy!("[LandingLane] plan marker for {}: {}", lane.branch, e);
            }
            let briefs: Vec<_> = briefs.iter().map(OwnedBrief::as_brief).collect();
            let prompt = build_lane_thread_prompt(&briefs);
            spawn_lane_turn(&engine, batch_id, thread_id, prompt, Some(title));
        });
    }

    async fn thread_ended(&mut self, batch_id: Uuid, thread_id: Uuid, end: LaneThreadEnd) {
        if self.lane.resolving_batch(batch_id).is_none() {
            self.cleanup_lane_worktree(batch_id, thread_id, None);
            return;
        }
        if self
            .remote_batch_failure
            .as_ref()
            .is_some_and(|failure| failure.batch_id == batch_id)
        {
            return;
        }
        match end {
            LaneThreadEnd::Completed => self.land_settled_thread(batch_id, thread_id).await,
            LaneThreadEnd::Stopped => {
                log_legacy!(
                    "[LandingLane] lane thread {} stopped; batch {} waits for its next turn",
                    thread_id,
                    batch_id
                );
                if self
                    .batch_waiting_for_origin
                    .is_some_and(|(id, _)| id == batch_id)
                {
                    self.batch_waiting_for_origin = None;
                }
                if self.deferred_landing.is_some_and(|(id, _)| id == batch_id) {
                    self.deferred_landing = None;
                }
                if self.landing == Some(batch_id) {
                    self.landing = None;
                }
                self.announce().await;
            }
            LaneThreadEnd::Failed(reason) => self.fail_batch(batch_id, reason, None, None).await,
        }
    }

    async fn recheck_deferred_landing(&mut self, target_lane_thread: Option<Uuid>) {
        let Some((batch_id, thread_id)) = self.deferred_landing else {
            return;
        };
        if target_lane_thread.is_some_and(|t| t != thread_id) {
            return;
        }
        if self.lane.resolving_batch(batch_id).is_none() {
            self.deferred_landing = None;
            return;
        }
        if self.landing.is_some() {
            return;
        }
        self.land_settled_thread(batch_id, thread_id).await;
    }

    /// INVARIANT: A clean end only offers the batch for landing once the lane thread
    /// settles. If a wake is owed, the next turn's end decides instead.
    async fn land_settled_thread(&mut self, batch_id: Uuid, thread_id: Uuid) {
        match lane_thread_still_works(self.engine.pool(), thread_id).await {
            Ok(true) => {
                self.deferred_landing = Some((batch_id, thread_id));
                return;
            }
            Ok(false) => {}
            Err(e) => log_legacy!(
                "[LandingLane] could not check whether lane thread {} settled: {}; trying to land batch {}",
                thread_id,
                e,
                batch_id
            ),
        }
        self.deferred_landing = None;
        self.landing = Some(batch_id);
        self.announce().await;
        self.land_when_free(batch_id, thread_id);
    }

    /// INVARIANT: Wait out the lane thread's teardown, then land under its hold. A run
    /// that started meanwhile is a new turn on the batch: its own end decides.
    fn land_when_free(&self, batch_id: Uuid, thread_id: Uuid) {
        let engine = self.engine.clone();
        tokio::spawn(async move {
            match engine
                .engine()
                .hold_thread_for_worktree_reset(thread_id)
                .await
            {
                Ok(Some(hold)) => engine.notify_landing_lane(LaneMsg::Land {
                    batch_id,
                    hold: Box::new(hold),
                }),
                Ok(None) => log_legacy!(
                    "[LandingLane] a new run holds lane thread {}; its end lands batch {}",
                    thread_id,
                    batch_id
                ),
                Err(e) => log_legacy!(
                    "[LandingLane] could not hold lane thread {}: {}",
                    thread_id,
                    e
                ),
            }
        });
    }

    async fn land_batch(&mut self, batch_id: Uuid, hold: SpawnClaim) {
        if self.landing != Some(batch_id) {
            return;
        }
        let Some(batch) = self.lane.resolving_batch(batch_id).cloned() else {
            return;
        };
        let engine = self.engine.clone();
        let gate = engine.state.landing_setting_gate.lock().await;
        if let Err(error) = self.read_setting_for_landing().await {
            self.wait_for_origin(error);
            self.batch_waiting_for_origin = Some((batch_id, batch.lane_thread_id));
            self.landing = None;
            self.announce().await;
            return;
        }
        if self.setting == LandingSetting::AnotherHost {
            drop(gate);
            self.fail_batch(
                batch_id,
                "Landing moved to another host. Apply the changes again.".into(),
                None,
                Some(hold),
            )
            .await;
            return;
        }
        if let Err(reason) = self.hold_members(&batch).await {
            drop(gate);
            self.fail_batch(batch_id, reason, None, Some(hold)).await;
            return;
        }
        let lane = LaneWorktree::of(&self.workspace, batch_id);
        let unlanded: Vec<LaneMember> = batch.unlanded().cloned().collect();
        let merges = match verify_integration(&lane.path, &batch.base_sha, &unlanded).await {
            Ok(merges) => merges,
            Err(e) => {
                let reason = format!("The lane thread finished, but {e}.");
                drop(gate);
                self.fail_batch(batch_id, reason, None, Some(hold)).await;
                return;
            }
        };
        let order = crate::landing_gateway::landing_order().await;
        let certificate =
            HardenCertificate::load(self.engine.pool(), &self.repo_root, &lane.branch).await;
        let remote: Vec<_> = unlanded.iter().filter(|m| m.remote.is_some()).collect();
        let order = if remote.is_empty() {
            order
        } else {
            LandingOrder::OriginFirst
        };
        let may_catch_up = order != LandingOrder::LocalFirst
            || branch_head_sha(&self.repo_root, "main").await.as_deref()
                != Some(batch.base_sha.as_str());
        let covered = may_catch_up
            && certificate
                .as_ref()
                .is_some_and(|marker| marker.tier() == HardenTier::Full)
            && self.engine.main_check_covers_landing();
        let member_snapshots: Vec<String> =
            unlanded.iter().map(|m| m.snapshot_sha.clone()).collect();
        let outcome = land_integration(
            &remote,
            &MAIN_LOCKS,
            &self.repo_root,
            &order,
            &lane.path,
            certificate,
            Some(LaneLandingContext {
                bus: &self.engine.event_bus,
                batch_id,
                lane_thread_id: batch.lane_thread_id,
                branch: &lane.branch,
                member_snapshots: &member_snapshots,
                merges: &merges,
                covered,
                landing_check: &self.landing_check,
            }),
        )
        .await;
        if matches!(&outcome, Ok(IntegrationLanding::Landed { pre, post, .. }) if pre != post) {
            self.push_after(&order);
        }
        drop(gate);
        match outcome {
            Ok(IntegrationLanding::NeedsHardening { caught_up, head }) => {
                drop(hold);
                self.landing = None;
                self.batch_waiting_for_origin = None;
                self.announce().await;
                if caught_up {
                    self.hold_arrivals(batch_id).await;
                    spawn_lane_turn(
                        &self.engine, batch_id, batch.lane_thread_id,
                        "Main advanced and merged cleanly into this integration branch. Run /harden on the updated head before finishing this landing.".into(),
                        None,
                    );
                } else if !self.announced_unhardened.contains(batch_id, &head) {
                    match self.engine.engine().create_notification(
                        "Landing paused: hardening needed",
                        "The landing thread finished without running full hardening on its latest commit, so Lucidos held off merging to main. Open the landing thread and run /harden to finish landing this batch.",
                        None, Some(batch.lane_thread_id), None,
                        crate::scheduler::notifications::Tap::Modal, None,
                    ).await {
                        Ok(_) => self.announced_unhardened.record(batch_id, head),
                        Err(e) => log_legacy!("[LandingLane] could not announce missing hardening: {}", e),
                    }
                }
            }
            Ok(IntegrationLanding::HookRefused {
                caught_up,
                head,
                refusal,
            }) => {
                drop(hold);
                self.landing = None;
                self.batch_waiting_for_origin = None;
                self.announce().await;
                if caught_up {
                    self.hold_arrivals(batch_id).await;
                }
                let reenter_prompt = refusal
                    .reenter_prompt
                    .as_deref()
                    .map(str::trim)
                    .filter(|prompt| !prompt.is_empty());
                if let Some(prompt) = reenter_prompt {
                    if !self.hook_reentered.contains(batch_id, &head)
                        && crate::core::store::thread_hold::may_start_turn(
                            self.engine.pool(),
                            batch.lane_thread_id,
                        )
                        .await
                    {
                        self.hook_reentered.record(batch_id, head);
                        spawn_lane_turn(
                            &self.engine,
                            batch_id,
                            batch.lane_thread_id,
                            prompt.to_string(),
                            None,
                        );
                        return;
                    }
                }
                if !self.announced_unhardened.contains(batch_id, &head) {
                    match self
                        .engine
                        .engine()
                        .create_notification(
                            "Landing paused",
                            &refusal.to_string(),
                            None,
                            Some(batch.lane_thread_id),
                            None,
                            crate::scheduler::notifications::Tap::Modal,
                            None,
                        )
                        .await
                    {
                        Ok(_) => self.announced_unhardened.record(batch_id, head),
                        Err(e) => {
                            log_legacy!(
                                "[LandingLane] could not announce landing hook refusal: {}",
                                e
                            )
                        }
                    }
                }
            }
            Ok(IntegrationLanding::Landed { pre, post, asked }) => {
                if pre != post && !remote.is_empty() {
                    self.report_remote_landing(&pre, &post).await;
                }
                let mut landed = Vec::new();
                for (change_id, merge) in merges {
                    if let Some(m) = self.held.remove(&change_id) {
                        landed.extend(self.land_member(m, &merge).await);
                    }
                }
                self.waiting_for_origin = None;
                self.close_landed(&batch, pre, post, Some(hold), landed, asked)
                    .await;
            }
            Ok(IntegrationLanding::WaitingForOrigin(why)) => {
                drop(hold);
                self.landing = None;
                self.batch_waiting_for_origin = Some((batch_id, batch.lane_thread_id));
                self.wait_for_origin(why);
                self.announce().await;
            }
            Ok(IntegrationLanding::CatchUpConflict { main_sha, commits }) => {
                log_legacy!(
                    "[LandingLane] main moved under batch {} and conflicts with it; back to its lane thread",
                    batch_id
                );
                drop(hold);
                self.landing = None;
                self.announce().await;
                let prompt = build_lane_catch_up_prompt(&main_sha, &commits);
                spawn_lane_turn(&self.engine, batch_id, batch.lane_thread_id, prompt, None);
            }
            Err(e) => {
                let reason = format!("The lane could not land the batch: {e}");
                self.fail_batch(batch_id, reason, None, Some(hold)).await;
            }
        }
    }

    async fn hold_members(&mut self, batch: &ResolvingBatch) -> Result<(), String> {
        for member in batch.unlanded() {
            if self.held.contains_key(&member.change_id) {
                continue;
            }
            if member.remote.is_some() {
                self.held.insert(
                    member.change_id,
                    PassMember {
                        landing_check_failure: None,
                        member: member.clone(),
                        local: None,
                        actor: None,
                    },
                );
                continue;
            }
            let Some(claim) = self.engine.apply_claims.try_claim(member.change_id) else {
                return Err(format!(
                    "change {} is being applied elsewhere",
                    member.change_id
                ));
            };
            let claim =
                claim.with_apply_all_batch(self.apply_all_owners.get(&member.change_id).copied());
            let change = match self.engine.changes().get_by_id(member.change_id).await {
                Ok(Some(change)) if change.is_pending() => change,
                Ok(_) => return Err(format!("change {} is no longer pending", member.change_id)),
                Err(e) => return Err(format!("could not read change {}: {e}", member.change_id)),
            };
            self.held.insert(
                member.change_id,
                PassMember {
                    landing_check_failure: None,
                    member: member.clone(),
                    local: Some(LocalPassMember { change, claim }),
                    actor: None,
                },
            );
        }
        Ok(())
    }

    async fn land_member(
        &mut self,
        m: PassMember,
        merge: &LandingMerge,
    ) -> Option<(Change, String)> {
        let settle = m
            .local
            .as_ref()
            .map(|local| (local.change.clone(), m.member.snapshot_sha.clone()));
        let remote = m.member.remote.as_ref().map(|_| m.member.clone());
        let change_id = m.member.change_id;
        if let Err(error) = self.announce_landing(m, Some(merge)).await {
            log_legacy!(
                "[LandingLane] Could not record merged change {}: {}",
                change_id,
                error
            );
            return None;
        }
        self.lane.landed(change_id);
        if let Some(member) = remote {
            self.restore_promoted(member).await;
        }
        settle
    }

    async fn close_landed(
        &mut self,
        batch: &ResolvingBatch,
        pre_sha: String,
        post_sha: String,
        hold: Option<SpawnClaim>,
        landed: Vec<(Change, String)>,
        asked: Option<AskedLaneLanding>,
    ) {
        log_legacy!("[LandingLane] batch {} landed", batch.batch_id);
        self.landing = None;
        self.deferred_landing = None;
        self.release_arrivals(batch.batch_id, LaneHoldRelease::BatchLanded)
            .await;
        let batch_landed = SystemEvent::LaneBatchLanded {
            batch_id: batch.batch_id,
            pre_sha,
            post_sha,
        };
        match asked {
            Some(asked) => {
                if let Err(e) = self
                    .engine
                    .event_bus
                    .emit_asked_system(asked, batch_landed)
                    .await
                {
                    log_legacy!("[LandingLane] LaneBatchLanded: {}", e);
                }
            }
            None => {
                self.engine
                    .event_bus
                    .emit_or_log(
                        BusEvent::System(batch_landed),
                        "[LandingLane] LaneBatchLanded",
                    )
                    .await;
            }
        }
        self.lane.end_batch(batch.batch_id);
        self.cleanup_lane_worktree(batch.batch_id, batch.lane_thread_id, hold);
        self.announce().await;
        for (change, snapshot) in landed {
            self.spawn_settle_source(change, snapshot, true);
        }
        self.actors_retain();
        Box::pin(self.heal_landed_waiting()).await;
        Box::pin(self.run_waiting()).await;
    }

    async fn report_remote_landing(&self, from: &str, to: &str) {
        self.engine
            .event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::RemoteChangesLanded {
                    repo: self.repo_root.display().to_string(),
                    from_sha: from.into(),
                    to_sha: to.into(),
                }),
                "[LandingLane] RemoteChangesLanded",
            )
            .await;
        let engine = self.engine.engine();
        tokio::spawn(async move {
            if engine.automatic_source_builds_enabled().await {
                engine.automatic_background_rebuild().await;
            }
        });
    }

    async fn restore_promoted(&mut self, mut member: LaneMember) {
        if matches!(
            handoff_started(self.engine.pool(), member.change_id).await,
            Ok(true)
        ) {
            member.remote = None;
            self.lane.wait(member);
        }
    }

    async fn reject_remote(
        &self,
        members: &[&LaneMember],
        reason: &str,
        removed: bool,
    ) -> Result<(), String> {
        let _gate = self.engine.state.landing_setting_gate.lock().await;
        // INVARIANT: Only the lander lock holder publishes results on origin's queue.
        // Any other engine leaves each advertisement for the holder to land.
        if self.lander_lock.is_none()
            || self.engine.landing_setting().await? == LandingSetting::AnotherHost
        {
            if removed {
                return Err("Only the lander can remove this change.".into());
            }
            return Ok(());
        }
        remote::reject(&self.repo_root, members, reason, removed).await
    }

    async fn retry_remote_failure(&mut self) {
        if let Some(failure) = self.remote_batch_failure.clone() {
            self.fail_batch(failure.batch_id, failure.reason, failure.actor, None)
                .await;
        }
    }

    async fn fail_batch(
        &mut self,
        batch_id: Uuid,
        reason: String,
        actor: Option<MessageOrigin>,
        hold: Option<SpawnClaim>,
    ) {
        let Some(batch) = self.lane.resolving_batch(batch_id).cloned() else {
            return;
        };
        let remote: Vec<_> = batch.unlanded().filter(|m| m.remote.is_some()).collect();
        if !remote.is_empty() {
            if self.remote_batch_failure.is_none() {
                let event = BusEvent::System(SystemEvent::LaneBatchFailureRequested {
                    batch_id,
                    reason: reason.clone(),
                    actor: actor.clone(),
                });
                if let Err(error) = self.engine.event_bus.emit(event).await {
                    self.landing = None;
                    self.wait_for_origin(format!("Could not record the batch's failure: {error}"));
                    self.announce().await;
                    return;
                }
                self.remote_batch_failure = Some(BatchFailure {
                    batch_id,
                    reason: reason.clone(),
                    actor: actor.clone(),
                });
            }
            if let Err(error) = self.reject_remote(&remote, &reason, false).await {
                self.landing = None;
                self.batch_waiting_for_origin = None;
                self.wait_for_origin(error);
                self.announce().await;
                return;
            }
        }
        self.remote_batch_failure = None;
        self.release_arrivals(batch_id, LaneHoldRelease::BatchFailed)
            .await;
        let Some(batch) = self.lane.end_batch(batch_id) else {
            return;
        };
        self.landing = None;
        self.deferred_landing = None;
        log_legacy!("[LandingLane] batch {} failed: {}", batch_id, reason);
        self.engine
            .event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::LaneBatchFailed {
                    batch_id,
                    reason: reason.clone(),
                    actor,
                }),
                "[LandingLane] LaneBatchFailed",
            )
            .await;
        for member in batch.unlanded() {
            if member.remote.is_some() {
                self.held.remove(&member.change_id);
                self.restore_promoted(member.clone()).await;
            } else {
                self.unqueue_failed_member(member.change_id, &reason).await;
            }
        }
        self.cleanup_lane_worktree(batch_id, batch.lane_thread_id, hold);
        self.announce().await;
        self.actors_retain();
        Box::pin(self.run_waiting()).await;
    }

    async fn unqueue_failed_member(&mut self, change_id: Uuid, reason: &str) {
        // INVARIANT: Kept until the member has left the lane: its claim goes with it.
        let held = self.held.remove(&change_id);
        let change = match &held {
            Some(m) => m.local.as_ref().map(|local| local.change.clone()),
            None => match self.engine.changes().get_by_id(change_id).await {
                Ok(change) => change,
                Err(e) => {
                    log_legacy!("[LandingLane] could not read {}: {}", change_id, e);
                    None
                }
            },
        };
        let thread = match &change {
            Some(change) => Some(change.thread_id.unwrap_or(change_id)),
            None => match super::queued_thread(self.engine.pool(), change_id).await {
                Ok(thread) => thread,
                Err(e) => {
                    log_legacy!(
                        "[LandingLane] could not find where {} queued: {}",
                        change_id,
                        e
                    );
                    None
                }
            },
        };
        match thread {
            Some(thread) => {
                self.emit_unqueued(thread, change_id, UnqueueReason::BatchFailed, None)
                    .await;
            }
            None => log_legacy!(
                "[LandingLane] {} left the lane unannounced; the next start unqueues it",
                change_id
            ),
        }
        let Some(change) = change.filter(Change::is_pending) else {
            return;
        };
        self.engine.notify_apply_all_outcome(
            self.apply_all_owners.get(&change_id).copied(),
            ApplyAllDriveMsg::Failed(change_id, reason.to_string()),
        );
        let snapshot = branch_head_sha(Path::new(&change.repo_root), &change.branch_name)
            .await
            .unwrap_or_default();
        self.spawn_settle_source(change, snapshot, false);
        drop(held);
    }

    /// INVARIANT: Remove a closed batch's worktree and branch once its lane thread holds
    /// no run. With a live run, that run's end comes back here.
    fn cleanup_lane_worktree(&self, batch_id: Uuid, thread_id: Uuid, hold: Option<SpawnClaim>) {
        let engine = self.engine.clone();
        let repo_root = self.repo_root.clone();
        let lane = LaneWorktree::of(&self.workspace, batch_id);
        tokio::spawn(async move {
            let hold = match hold {
                Some(hold) => Some(hold),
                None => engine
                    .engine()
                    .hold_thread_for_worktree_reset(thread_id)
                    .await
                    .unwrap_or_else(|e| {
                        log_legacy!(
                            "[LandingLane] could not hold lane thread {}: {}",
                            thread_id,
                            e
                        );
                        None
                    }),
            };
            let Some(hold) = hold else {
                log_legacy!(
                    "[LandingLane] a run holds lane thread {}; its end removes {}",
                    thread_id,
                    lane.branch
                );
                return;
            };
            retire_lane_worktree(engine.pool(), &repo_root, &lane).await;
            drop(hold);
        });
    }

    async fn cancel(&mut self, batch_id: Uuid, actor: Option<MessageOrigin>) -> Result<(), String> {
        if self.lane.resolving_batch(batch_id).is_none() {
            return Err("No lane batch with that id is resolving.".into());
        }
        self.end_from_outside(batch_id, CANCELED, actor).await;
        Ok(())
    }

    async fn end_from_outside(
        &mut self,
        batch_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) {
        let Some(batch) = self.lane.resolving_batch(batch_id).cloned() else {
            return;
        };
        let core = self.engine.engine();
        let running = core.is_agent_running_for(batch.lane_thread_id).await;
        self.fail_batch(batch_id, reason.into(), actor.clone(), None)
            .await;
        if running {
            if let Err(e) = core
                .agent_host()
                .interrupt_agent(
                    &core,
                    Some(batch.lane_thread_id),
                    actor,
                    crate::engine::agent_host::SettleTerminal::StuckProjection,
                )
                .await
            {
                log_legacy!(
                    "[LandingLane] stopping lane thread {}: {}",
                    batch.lane_thread_id,
                    e
                );
            }
        }
    }

    async fn announce_landing(
        &mut self,
        m: PassMember,
        merge: Option<&LandingMerge>,
    ) -> Result<ApplyResult, String> {
        let asked = self.take_restored_asked(m.member.change_id, &m.member.snapshot_sha);
        let engine = &self.engine;
        let Some(local) = &m.local else {
            return Ok(ApplyResult::noop(
                m.member.change_id,
                None,
                0,
                "The change landed on origin.",
            ));
        };
        let change = &local.change;
        let thread = m.thread();
        let Some(merge) = merge else {
            engine
                .emit_change_applied_with_asked(
                    &local.claim,
                    thread,
                    false,
                    false,
                    Vec::new(),
                    change.thread_title.clone(),
                    m.actor,
                    None,
                    asked,
                )
                .await?;
            return Ok(ApplyResult::noop(
                change.id,
                change.thread_id,
                change.files.len(),
                "Change already present on main, marked applied.",
            ));
        };
        let commits =
            commits_in_range(&self.repo_root, &merge.first_parent, &merge.merge_sha).await;
        let build_request = engine
            .emit_change_applied_with_asked(
                &local.claim,
                thread,
                change.requires_restart,
                files_have_client_update(&change.files),
                commits.clone(),
                change.thread_title.clone(),
                m.actor.clone(),
                Some(crate::engine::change_ops::AppliedMerge::landing(
                    &merge.first_parent,
                    &merge.merge_sha,
                )),
                asked,
            )
            .await?;
        engine
            .emit_entity_events_for_change_apply(
                &change.files,
                Some(&merge.first_parent),
                Some(&merge.merge_sha),
                m.actor.clone(),
                change.thread_id,
            )
            .await;
        Ok(ApplyResult::applied_with_merge(
            change.id,
            change.thread_id,
            change.requires_restart,
            merge.first_parent.clone(),
            merge.merge_sha.clone(),
            &commits,
            change.files.len(),
        )
        .with_version_build(build_request))
    }

    async fn fail_member(&mut self, m: PassMember, error: &str) -> String {
        if m.member.remote.is_some() {
            match self.reject_remote(&[&m.member], error, false).await {
                Ok(()) => self.restore_promoted(m.member).await,
                Err(error) => {
                    self.wait_for_origin(error);
                    self.origin_waiters.insert(m.member.change_id);
                    self.lane.wait(m.member);
                }
            }
            return error.into();
        }
        let message = format!("{LANDING_FAILED}: {error}. It is still pending; apply it again.");
        log_legacy!("[LandingLane] {}: {}", m.member.change_id, message);
        self.emit_unqueued(
            m.thread(),
            m.member.change_id,
            UnqueueReason::LandingFailed,
            None,
        )
        .await;
        let batch_id = m.apply_all_batch_id();
        self.engine
            .emit_apply_failed(m.thread(), m.member.change_id, &message, m.actor, batch_id)
            .await;
        message
    }

    async fn emit_unqueued(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        reason: UnqueueReason,
        actor: Option<MessageOrigin>,
    ) {
        self.engine
            .event_bus
            .emit_or_log(
                BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::ChangeUnqueued {
                        change_id: change_id.to_string(),
                        reason,
                    },
                    meta: EventMeta::with_actor(actor),
                },
                "[LandingLane] ChangeUnqueued",
            )
            .await;
    }

    /// INVARIANT: Hold clean arrivals while batch `batch_id` hardens again after its
    /// catch-up, so no landing moves `main` under it before it lands. A hold
    /// already open keeps its arrivals and its cap.
    async fn hold_arrivals(&mut self, batch_id: Uuid) {
        if !self.lane.hold_arrivals(batch_id) {
            return;
        }
        log_legacy!(
            "[LandingLane] batch {} hardens again; clean arrivals wait for it",
            batch_id
        );
        self.engine
            .event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::LaneArrivalsHeld { batch_id }),
                "[LandingLane] LaneArrivalsHeld",
            )
            .await;
        self.arm_hold_cap(batch_id, ARRIVAL_HOLD_CAP);
        self.announce().await;
    }

    fn arm_hold_cap(&self, batch_id: Uuid, after: Duration) {
        let engine = self.engine.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            engine.notify_landing_lane(LaneMsg::HoldCapReached(batch_id));
        });
    }

    async fn release_arrivals(&mut self, batch_id: Uuid, cause: LaneHoldRelease) -> Vec<Uuid> {
        let Some(arrivals) = self.lane.release_arrivals(batch_id) else {
            return Vec::new();
        };
        log_legacy!(
            "[LandingLane] batch {} releases {} held arrival(s): {:?}",
            batch_id,
            arrivals.len(),
            cause
        );
        self.engine
            .event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::LaneArrivalsReleased {
                    batch_id,
                    cause,
                    arrivals: arrivals.clone(),
                }),
                "[LandingLane] LaneArrivalsReleased",
            )
            .await;
        arrivals
    }

    async fn hold_cap_reached(&mut self, batch_id: Uuid) {
        let mut passing: HashSet<Uuid> = self
            .release_arrivals(batch_id, LaneHoldRelease::CapReached)
            .await
            .into_iter()
            .collect();
        if passing.is_empty() {
            self.announce().await;
            return;
        }
        passing.extend(std::mem::take(&mut self.origin_waiters));
        let taken = self.lane.take_members(&passing);
        let members = self.claim_members(taken, None).await;
        self.note_cap_owed(&members, passing);
        Box::pin(self.run_pass(members)).await;
        self.announce().await;
    }

    /// INVARIANT: Remember each id `claim_members` sent back to waiting because its
    /// claim was busy, so [`LaneMsg::ClaimReleased`] passes it.
    fn note_cap_owed(&mut self, members: &[PassMember], ids: impl IntoIterator<Item = Uuid>) {
        let waiting: HashSet<Uuid> = self.lane.waiting().iter().map(|m| m.change_id).collect();
        let claimed: HashSet<Uuid> = members.iter().map(|m| m.member.change_id).collect();
        self.cap_owed.extend(
            ids.into_iter()
                .filter(|id| !claimed.contains(id) && waiting.contains(id)),
        );
    }

    async fn run_waiting(&mut self) {
        if self.lane.queue_held() || self.lane.waiting().is_empty() {
            return;
        }
        self.cap_owed.clear();
        let members = self.claim_waiting(None).await;
        Box::pin(self.run_pass(members)).await;
    }

    async fn withdraw(
        &mut self,
        change_id: Uuid,
        reason: UnqueueReason,
        actor: Option<MessageOrigin>,
    ) -> Option<Change> {
        self.unverified_restored_handoffs.remove(&change_id);
        self.origin_landed_handoffs.remove(&change_id);
        if !self.lane.unqueue(change_id) {
            return None;
        }
        self.actors.remove(&change_id);
        let change = self
            .engine
            .changes()
            .get_by_id(change_id)
            .await
            .ok()
            .flatten();
        let thread = change
            .as_ref()
            .and_then(|c| c.thread_id)
            .unwrap_or(change_id);
        self.emit_unqueued(thread, change_id, reason, actor).await;
        self.announce().await;
        change
    }

    async fn remove(
        &mut self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
        batch_id: Option<Uuid>,
    ) -> Result<(), LaneRemoval> {
        self.lane.removal(change_id)?;
        if let Some(member) = self
            .lane
            .waiting()
            .iter()
            .find(|m| m.change_id == change_id && m.remote.is_some())
            .cloned()
        {
            self.reject_remote(&[&member], REMOVED, true)
                .await
                .map_err(|_| LaneRemoval::Unavailable)?;
            self.lane.unqueue(change_id);
            self.restore_promoted(member).await;
            self.announce().await;
            return Ok(());
        }
        if handoff_started(self.engine.pool(), change_id)
            .await
            .map_err(|_| LaneRemoval::Unavailable)?
        {
            return Err(LaneRemoval::HeldByLander);
        }
        let change = self
            .withdraw(change_id, UnqueueReason::Removed, actor)
            .await;
        self.unverified_restored_handoffs.remove(&change_id);
        self.origin_landed_handoffs.remove(&change_id);
        self.engine.notify_apply_all_outcome(
            batch_id,
            ApplyAllDriveMsg::Failed(change_id, REMOVED.into()),
        );
        if let Some(change) = change.filter(Change::is_pending) {
            let snapshot = branch_head_sha(Path::new(&change.repo_root), &change.branch_name)
                .await
                .unwrap_or_default();
            self.spawn_settle_source(change, snapshot, false);
        }
        Ok(())
    }

    /// INVARIANT: Take the restored lane. The driver handled nothing before this, so no
    /// claim it holds is dropped and no submission met an empty lane. A member
    /// a crash left queued after its batch failed leaves now.
    async fn restore(&mut self, restore: LaneRestore) {
        self.lane = restore.lane;
        self.held.clear();
        {
            let batches = self.engine.state.apply_all_batches.lock().await;
            self.apply_all_owners = self
                .lane
                .waiting()
                .iter()
                .chain(
                    self.lane
                        .resolving()
                        .into_iter()
                        .flat_map(|batch| batch.members()),
                )
                .map(|member| member.change_id)
                .chain(restore.stranded.iter().copied())
                .filter_map(|id| batches.batch_for_change(id).map(|batch| (id, batch)))
                .collect();
        }
        self.unverified_restored_handoffs.clear();
        self.restored_asked.clear();
        self.origin_landed_handoffs.clear();
        self.remove_closed_lane_worktrees(&restore.opened_here)
            .await;
        self.landing_check.sweep(&self.repo_root).await;
        for change_id in restore.stranded {
            self.unqueue_failed_member(change_id, BATCH_FAILED_BEFORE_RESTART)
                .await;
        }
        Box::pin(self.heal_landed_waiting()).await;
        Box::pin(self.unqueue_uncertified_restored_waiting()).await;
        self.remote_batch_failure = restore.remote_failure;
        if self.remote_batch_failure.is_some() {
            Box::pin(self.retry_remote_failure()).await;
        } else if let Some(batch) = self.lane.resolving().cloned() {
            Box::pin(self.restore_batch(batch)).await;
        }
        if let Some(hold) = self.lane.arrival_hold() {
            let held_for = Duration::from_secs(restore.hold_age_secs.unwrap_or(0));
            self.arm_hold_cap(hold.batch_id, ARRIVAL_HOLD_CAP.saturating_sub(held_for));
        }
        Box::pin(self.run_waiting()).await;
    }

    async fn remove_closed_lane_worktrees(&self, opened_here: &HashSet<Uuid>) {
        let open = self.lane.resolving().map(|b| b.batch_id);
        match lane_worktrees(&self.repo_root, &self.workspace).await {
            Ok(lanes) => {
                for lane in closed_lanes_opened_here(&lanes, opened_here, open) {
                    retire_lane_worktree(self.engine.pool(), &self.repo_root, lane).await;
                }
            }
            Err(e) => log_legacy!("[LandingLane] could not list lane branches: {}", e),
        }
    }

    async fn cancel_members(
        &mut self,
        members: &[(Uuid, Uuid)],
        actor: Option<MessageOrigin>,
    ) -> Vec<Uuid> {
        let change_ids: Vec<_> = members.iter().map(|(id, _)| *id).collect();
        let held = self.lane.held_of(&change_ids);
        for &(change_id, batch_id) in members.iter().filter(|(id, _)| held.waiting.contains(id)) {
            if let Err(e) = self.remove(change_id, actor.clone(), Some(batch_id)).await {
                log_legacy!(
                    "[LandingLane] {} did not leave the lane: {:?}",
                    change_id,
                    e
                );
            }
        }
        if let Some(batch_id) = held.batch {
            if let Err(e) = self.cancel(batch_id, actor).await {
                log_legacy!("[LandingLane] batch {} not canceled: {}", batch_id, e);
            }
        }
        held.members()
    }

    async fn restore_batch(&mut self, batch: ResolvingBatch) {
        let batch_id = batch.batch_id;
        if let Err(reason) = self.hold_members(&batch).await {
            self.fail_batch(batch_id, reason, None, None).await;
            return;
        }
        let healed = self.heal_landed_members(&batch).await;
        let Some(batch) = self.lane.resolving_batch(batch_id).cloned() else {
            return;
        };
        if batch.all_landed() {
            let post = branch_head_sha(&self.repo_root, "main")
                .await
                .unwrap_or_default();
            let pre = main_before_last_move(&self.repo_root)
                .await
                .unwrap_or_else(|| batch.base_sha.clone());
            self.close_landed(&batch, pre, post, None, healed, None)
                .await;
            return;
        }
        let lane = LaneWorktree::of(&self.workspace, batch_id);
        match lane_thread_state(self.engine.pool(), batch.lane_thread_id, &lane.branch).await {
            Ok(state) => match batch_recovery(state) {
                BatchRecovery::OpenLaneThread => self.open_lane_thread(&batch),
                BatchRecovery::Land => {
                    self.land_settled_thread(batch_id, batch.lane_thread_id)
                        .await
                }
                BatchRecovery::AwaitLaneThread => log_legacy!(
                    "[LandingLane] batch {} waits for lane thread {}",
                    batch_id,
                    batch.lane_thread_id
                ),
                BatchRecovery::Fail => {
                    self.fail_batch(batch_id, LANE_THREAD_CLOSED.into(), None, None)
                        .await;
                }
            },
            Err(e) => log_legacy!(
                "[LandingLane] could not read lane thread {}: {}; batch {} stays open",
                batch.lane_thread_id,
                e,
                batch_id
            ),
        }
    }

    async fn heal_landed_members(&mut self, batch: &ResolvingBatch) -> Vec<(Change, String)> {
        let mut healed = Vec::new();
        let unlanded: Vec<LaneMember> = batch.unlanded().cloned().collect();
        for member in unlanded {
            if let Some(source) = &member.remote {
                match remote::queue_oid(&self.repo_root, member.change_id).await {
                    Ok(oid) if oid.as_deref() != Some(source.oid.as_str()) => {}
                    _ => continue,
                }
            }
            let merge = match find_landing_merge(&self.repo_root, &member.snapshot_sha).await {
                Ok(Some(merge)) => merge,
                Ok(None) => continue,
                Err(e) => {
                    log_legacy!(
                        "[LandingLane] could not search main for {}: {}",
                        member.change_id,
                        e
                    );
                    continue;
                }
            };
            let Some(m) = self.held.remove(&member.change_id) else {
                continue;
            };
            log_legacy!(
                "[LandingLane] {} landed as {} before a restart, announcing it",
                member.change_id,
                merge.merge_sha
            );
            healed.extend(self.land_member(m, &merge).await);
        }
        healed
    }

    /// INVARIANT: A local snapshot restored from `ChangeQueued` must still pass
    /// exact-SHA hardening before the lane publishes it. Pre-upgrade queues carry
    /// no exact-SHA proof, and a branch whose certificate moved needs a fresh
    /// Apply. Uncertified snapshots leave the lane cleanly so Apply can harden
    /// and re-queue them. A handoff recorded locally before `push_queue` succeeded
    /// is verified against origin rather than skipped blindly.
    async fn unqueue_uncertified_restored_waiting(&mut self) {
        self.unverified_restored_handoffs.clear();
        let hooks_armed = self
            .engine
            .event_bus
            .any_hooks_armed_on(LANE_LANDING_REQUESTED_EVENT)
            .await
            .unwrap_or(true);
        let waiting = self.lane.waiting().to_vec();
        let mut unqueued_any = false;
        for member in waiting {
            if member.remote.is_some()
                || self
                    .origin_landed_handoffs
                    .get(&member.change_id)
                    .is_some_and(|sha| sha == &member.snapshot_sha)
            {
                continue;
            }
            let Ok(Some(change)) = self.engine.changes().get_by_id(member.change_id).await else {
                continue;
            };
            if !change.is_pending() {
                self.lane.unqueue(member.change_id);
                self.restored_asked.remove(&member.change_id);
                continue;
            }
            if !hooks_armed
                && snapshot_hardening_satisfied(self.engine.pool(), &change, &member.snapshot_sha)
                    .await
            {
                continue;
            }
            match handoff_started(self.engine.pool(), member.change_id).await {
                Ok(false) => {}
                Ok(true) => {
                    match self
                        .remote_handoff_state(member.change_id, &member.snapshot_sha)
                        .await
                    {
                        Ok(RemoteHandoffState::ActiveOnOrigin) => continue,
                        Ok(RemoteHandoffState::LandedOnOriginMain) => {
                            if self.settle_landed_on_origin(member.clone(), change).await {
                                unqueued_any = true;
                            } else {
                                self.origin_landed_handoffs
                                    .insert(member.change_id, member.snapshot_sha.clone());
                            }
                            continue;
                        }
                        Ok(RemoteHandoffState::NotOnOrigin) => {}
                        Err(error) => {
                            log_legacy!(
                                "[LandingLane] deferring certificate check for handoff {} until origin answers: {}",
                                member.change_id,
                                error
                            );
                            self.unverified_restored_handoffs.insert(member.change_id);
                            continue;
                        }
                    }
                }
                Err(error) => {
                    log_legacy!(
                        "[LandingLane] could not read handoff state for {}: {}",
                        member.change_id,
                        error
                    );
                    self.unverified_restored_handoffs.insert(member.change_id);
                    continue;
                }
            }
            let thread = change.thread_id.unwrap_or(change.id);
            let reason = match self
                .verify_restored_snapshot(&change, &member.snapshot_sha, thread)
                .await
            {
                Ok(Some(asked)) => {
                    self.restored_asked
                        .insert(member.change_id, (member.snapshot_sha.clone(), asked));
                    continue;
                }
                Ok(None) => continue,
                Err(reason) => reason,
            };
            log_legacy!(
                "[LandingLane] unqueueing restored uncertified snapshot {} for {}: {}",
                member.snapshot_sha,
                member.change_id,
                reason
            );
            self.lane.unqueue(member.change_id);
            self.actors.remove(&member.change_id);
            self.restored_asked.remove(&member.change_id);
            self.emit_unqueued(thread, member.change_id, UnqueueReason::LandingFailed, None)
                .await;
            self.engine
                .emit_apply_failed(
                    thread,
                    member.change_id,
                    &reason,
                    None,
                    self.apply_all_owners.get(&member.change_id).copied(),
                )
                .await;
            self.spawn_settle_source(change, member.snapshot_sha, false);
            unqueued_any = true;
        }
        if unqueued_any {
            self.announce().await;
        }
    }

    async fn settle_landed_on_origin(&mut self, member: LaneMember, change: Change) -> bool {
        let snapshot = member.snapshot_sha.clone();
        let merge = match find_landing_merge(&self.repo_root, &snapshot).await {
            Ok(merge) => merge,
            Err(error) => {
                log_legacy!(
                    "[LandingLane] could not search origin/main for {}: {}",
                    change.id,
                    error
                );
                return false;
            }
        };
        let Some(claim) = self.engine.apply_claims.try_claim(member.change_id) else {
            return false;
        };
        let claim =
            claim.with_apply_all_batch(self.apply_all_owners.get(&member.change_id).copied());
        let m = PassMember {
            landing_check_failure: None,
            member,
            local: Some(LocalPassMember {
                change: change.clone(),
                claim,
            }),
            actor: None,
        };
        match self.announce_landing(m, merge.as_ref()).await {
            Ok(_) => {
                self.lane.unqueue(change.id);
                self.actors.remove(&change.id);
                self.unverified_restored_handoffs.remove(&change.id);
                self.origin_landed_handoffs.remove(&change.id);
                if let Some(engine) = self.engine.try_engine() {
                    engine.nudge_follow_main();
                }
                self.spawn_settle_source(change, snapshot, true);
                true
            }
            Err(error) => {
                log_legacy!(
                    "[LandingLane] Could not record recovered origin landing for {}: {}",
                    change.id,
                    error
                );
                false
            }
        }
    }

    async fn remote_handoff_state(
        &self,
        change_id: Uuid,
        snapshot: &str,
    ) -> Result<RemoteHandoffState, String> {
        if remote::queue_oid(&self.repo_root, change_id)
            .await?
            .is_some()
        {
            return Ok(RemoteHandoffState::ActiveOnOrigin);
        }
        if remote::read_result(&self.repo_root, change_id)
            .await?
            .is_some()
        {
            return Ok(RemoteHandoffState::ActiveOnOrigin);
        }
        if self.snapshot_on_origin_main(snapshot).await? {
            return Ok(RemoteHandoffState::LandedOnOriginMain);
        }
        Ok(RemoteHandoffState::NotOnOrigin)
    }

    async fn snapshot_on_origin_main(&self, snapshot: &str) -> Result<bool, String> {
        let Some(tip) = crate::engine::git_ops::fetch_origin_main(&self.repo_root).await? else {
            return Ok(false);
        };
        match crate::engine::git_ops::git_answer(
            &["merge-base", "--is-ancestor", snapshot, &tip],
            &self.repo_root,
        )
        .await
        {
            crate::engine::git_ops::GitAnswer::Yes => Ok(true),
            crate::engine::git_ops::GitAnswer::No => Ok(false),
            crate::engine::git_ops::GitAnswer::Unknown => {
                Err("could not check whether the snapshot landed on origin/main".into())
            }
        }
    }

    async fn heal_landed_waiting(&mut self) {
        let waiting = self.lane.waiting().to_vec();
        for member in waiting {
            if member.remote.is_some() {
                continue;
            }
            let merge = match find_landing_merge(&self.repo_root, &member.snapshot_sha).await {
                Ok(Some(merge)) => Some(merge),
                Ok(None) => {
                    if !matches!(
                        handoff_started(self.engine.pool(), member.change_id).await,
                        Ok(true)
                    ) || crate::engine::git_ops::git_answer(
                        &["merge-base", "--is-ancestor", &member.snapshot_sha, "main"],
                        &self.repo_root,
                    )
                    .await
                        != crate::engine::git_ops::GitAnswer::Yes
                    {
                        continue;
                    }
                    None
                }
                Err(e) => {
                    log_legacy!(
                        "[LandingLane] could not search main for {}: {}",
                        member.change_id,
                        e
                    );
                    continue;
                }
            };
            let Some(claim) = self.engine.apply_claims.try_claim(member.change_id) else {
                self.origin_landed_handoffs
                    .insert(member.change_id, member.snapshot_sha.clone());
                self.unverified_restored_handoffs.remove(&member.change_id);
                continue;
            };
            let Ok(Some(change)) = self.engine.changes().get_by_id(member.change_id).await else {
                continue;
            };
            if !change.is_pending() {
                self.lane.unqueue(member.change_id);
                self.unverified_restored_handoffs.remove(&member.change_id);
                self.origin_landed_handoffs.remove(&member.change_id);
                continue;
            }
            log_legacy!(
                "[LandingLane] {} landed as {} before a restart, announcing it",
                member.change_id,
                merge
                    .as_ref()
                    .map_or("main", |merge| merge.merge_sha.as_str())
            );
            let snapshot = member.snapshot_sha.clone();
            let claim =
                claim.with_apply_all_batch(self.apply_all_owners.get(&member.change_id).copied());
            let m = PassMember {
                landing_check_failure: None,
                member,
                local: Some(LocalPassMember {
                    change: change.clone(),
                    claim,
                }),
                actor: None,
            };
            match self.announce_landing(m, merge.as_ref()).await {
                Ok(_) => {
                    self.lane.unqueue(change.id);
                    self.actors.remove(&change.id);
                    self.unverified_restored_handoffs.remove(&change.id);
                    self.origin_landed_handoffs.remove(&change.id);
                    if let Some(engine) = self.engine.try_engine() {
                        engine.nudge_follow_main();
                    }
                    self.spawn_settle_source(change, snapshot, true);
                }
                Err(error) => {
                    log_legacy!(
                        "[LandingLane] Could not record recovered landing: {}",
                        error
                    );
                    self.origin_landed_handoffs.insert(change.id, snapshot);
                    self.unverified_restored_handoffs.remove(&change.id);
                }
            }
        }
    }

    fn spawn_settle_source(&self, change: Change, snapshot: String, landed: bool) {
        let engine = self.engine.clone();
        tokio::spawn(async move {
            Box::pin(engine.settle_source_after_lane(change, &snapshot, landed)).await;
        });
    }

    fn settle_sources(&self, settle: Vec<SourceSettle>) {
        for s in settle {
            self.spawn_settle_source(s.change, s.snapshot, s.landed);
        }
    }

    fn actors_retain(&mut self) {
        let lane = &self.lane;
        self.actors
            .retain(|id, _| lane.place(*id) == Place::Waiting);
        self.restored_asked
            .retain(|id, _| lane.place(*id) == Place::Waiting);
    }
}

impl LandingServiceImpl {
    /// INVARIANT: What a source thread's worktree and work become once the lane is done
    /// with its change. Runs outside the lane's task, since a sibling discard
    /// or a thread hold can wait.
    ///
    /// A landed change resets the worktree to `main` only while it is exactly
    /// what landed: its branch still at the snapshot, its tree clean, and no
    /// run holding the thread. A branch that moved keeps its commits as
    /// unproposed work, and that work is decided again once. So is a failed
    /// member's.
    pub(crate) async fn settle_source_after_lane(
        &self,
        change: Change,
        snapshot: &str,
        landed: bool,
    ) {
        let Some(thread_id) = change.thread_id else {
            return;
        };
        if landed {
            self.discard_orphaned_pending_siblings(thread_id, change.id, None)
                .await;
        }
        let repo_root = PathBuf::from(&change.repo_root);
        let branch = change.branch_name.as_str();
        let at_snapshot = branch_head_sha(&repo_root, branch).await.as_deref() == Some(snapshot);
        if landed && at_snapshot {
            self.reset_landed_worktree(thread_id, &repo_root, branch, snapshot)
                .await;
            return;
        }
        let in_flight = self
            .agent_sessions
            .lock()
            .await
            .get(&thread_id)
            .is_some_and(|s| s.is_in_flight());
        if in_flight {
            return;
        }
        let finished =
            crate::engine::coding_turn_end::last_turn_ended_cleanly(self.pool(), thread_id).await;
        let core = self.engine();
        if let Err(e) = core
            .agent_host()
            .redecide_branch_work(&core, thread_id, branch, &repo_root, None, finished)
            .await
        {
            log_legacy!(
                "[LandingLane] deciding the work on {} again failed: {}",
                branch,
                e
            );
        }
    }

    async fn reset_landed_worktree(
        &self,
        thread_id: Uuid,
        repo_root: &Path,
        branch: &str,
        snapshot: &str,
    ) {
        let WorktreeLookup::Found(worktree) = find_worktree_for_branch(repo_root, branch).await
        else {
            return;
        };
        let hold = match self
            .engine()
            .hold_thread_for_worktree_reset(thread_id)
            .await
        {
            Ok(Some(hold)) => hold,
            Ok(None) => {
                log_legacy!(
                    "[LandingLane] a run holds thread {}, leaving its worktree as it is",
                    thread_id
                );
                return;
            }
            Err(e) => {
                log_legacy!("[LandingLane] could not hold thread {}: {}", thread_id, e);
                return;
            }
        };
        // INVARIANT: Asked again under the hold: a commit may have landed meanwhile.
        if branch_head_sha(repo_root, branch).await.as_deref() != Some(snapshot) {
            return;
        }
        // INVARIANT: Resetting to local `main` before it contains `snapshot`
        // would drop the landed commits from the coding-agent worktree.
        if crate::engine::git_ops::git_answer(
            &["merge-base", "--is-ancestor", snapshot, "main"],
            repo_root,
        )
        .await
            != crate::engine::git_ops::GitAnswer::Yes
        {
            log_legacy!(
                "[LandingLane] keeping worktree {}: local main does not contain {} yet",
                worktree.display(),
                snapshot
            );
            return;
        }
        if let Err(e) =
            crate::engine::change_ops::reset_worktree_to_main_after_apply(&worktree).await
        {
            log_legacy!("[LandingLane] kept worktree {}: {}", worktree.display(), e);
        }
        drop(hold);
    }
}

impl Submission {
    fn change_thread(&self) -> Option<Uuid> {
        self.change.thread_id
    }
}

impl PassMember {
    fn apply_all_batch_id(&self) -> Option<Uuid> {
        self.local
            .as_ref()
            .and_then(|local| local.claim.apply_all_batch_id())
    }

    fn thread(&self) -> Uuid {
        self.change_thread().unwrap_or(self.member.change_id)
    }

    fn change_thread(&self) -> Option<Uuid> {
        self.local.as_ref().and_then(|local| local.change.thread_id)
    }

    fn settle(&self, landed: bool) -> Option<SourceSettle> {
        self.local.as_ref().map(|local| SourceSettle {
            change: local.change.clone(),
            snapshot: self.member.snapshot_sha.clone(),
            landed,
        })
    }
}

struct OwnedBrief {
    title: String,
    summary: String,
    branch: String,
    snapshot_sha: String,
    landing_check_failure: Option<String>,
}

impl OwnedBrief {
    fn of(m: &PassMember) -> Self {
        let (title, summary, branch) = if let Some(remote) = &m.member.remote {
            (
                remote.title.clone(),
                remote.summary.clone(),
                remote.branch.clone(),
            )
        } else {
            let change = &m
                .local
                .as_ref()
                .expect("local lane member has a change")
                .change;
            (
                member_title(change),
                change.description.clone(),
                change.branch_name.clone(),
            )
        };
        Self {
            title,
            summary,
            branch,
            snapshot_sha: m.member.snapshot_sha.clone(),
            landing_check_failure: m.landing_check_failure.clone(),
        }
    }

    fn as_brief(&self) -> crate::engine::merge_prompts::LaneMemberBrief<'_> {
        crate::engine::merge_prompts::LaneMemberBrief {
            title: &self.title,
            summary: &self.summary,
            branch: &self.branch,
            snapshot_sha: &self.snapshot_sha,
            landing_check_failure: self.landing_check_failure.as_deref(),
        }
    }
}

pub(super) fn lane_event_types() -> Vec<&'static str> {
    LANE_THREAD_CLOSING_EVENT_TYPES
        .iter()
        .copied()
        .chain([
            "PreferencesChanged",
            "MainFollowed",
            "EventWaitCanceled",
            "ChildReportFiled",
            "ThreadQueueDropped",
        ])
        .collect()
}

pub(super) async fn forward_lane_events(
    received: Result<EmittedEvent, RecvError>,
    replay: &mut LagReplay,
    pool: &sqlx::PgPool,
    notify: impl Fn(LaneMsg),
) -> bool {
    let Some(frames) = replay.read(received, pool).await else {
        return false;
    };
    for frame in frames {
        if matches!(&frame.typed, BusEvent::System(SystemEvent::PreferencesChanged { key, .. }) if key == LANDING_SETTING.key())
        {
            notify(LaneMsg::SettingChanged);
        }
        if let BusEvent::System(SystemEvent::MainFollowed { repo, .. }) = &frame.typed {
            notify(LaneMsg::MainFollowed(repo.clone()));
        }
        if let BusEvent::Thread {
            thread_id,
            event: ThreadEvent::EventWaitCanceled { .. } | ThreadEvent::ChildReportFiled { .. },
            ..
        } = &frame.typed
        {
            notify(LaneMsg::ThreadSettleChanged(Some(*thread_id)));
        }
        if matches!(
            &frame.typed,
            BusEvent::System(SystemEvent::ThreadQueueDropped { .. })
        ) {
            notify(LaneMsg::ThreadSettleChanged(None));
        }
        for (thread_id, actor) in lane_thread_closures(&frame.typed) {
            notify(LaneMsg::ThreadClosed { thread_id, actor });
        }
    }
    true
}

pub(super) async fn load_lane_records(pool: &sqlx::PgPool) -> Result<Vec<LaneRecord>, sqlx::Error> {
    let floor = crate::core::snapshot::boundary::read(pool)
        .await?
        .map_or(0, |b| b.event_sequence);
    let rows: Vec<(String, serde_json::Value, i64)> = sqlx::query_as(
        "SELECT event_type, payload, EXTRACT(EPOCH FROM now() - created)::bigint FROM events \
         WHERE sequence > $1 AND (event_type IN ('ChangeQueued', 'ChangeUnqueued', 'LaneBatchStarted', \
                              'LaneBatchLanded', 'LaneBatchFailed', 'LaneBatchFailureRequested', 'LaneArrivalsHeld', \
                              'LaneArrivalsReleased') \
            OR (event_type = 'ChangeApplied' \
                AND payload->>'change_id' IN \
                    (SELECT payload->>'change_id' FROM events WHERE event_type = 'ChangeQueued'))) \
         ORDER BY sequence",
    )
    .bind(floor)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .filter_map(|(event_type, payload, age_secs)| lane_record(event_type, payload, *age_secs))
        .collect())
}

fn lane_record(event_type: &str, payload: &serde_json::Value, age_secs: i64) -> Option<LaneRecord> {
    let field = |name: &str| payload.get(name).and_then(|v| v.as_str());
    let change_id = || field("change_id").and_then(|s| Uuid::parse_str(s).ok());
    let data = payload.get("data");
    let data_uuid = |name: &str| {
        data.and_then(|d| d.get(name))
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
    };
    Some(match event_type {
        "ChangeQueued" => LaneRecord::Queued(LaneMember {
            change_id: change_id()?,
            snapshot_sha: field("snapshot_sha")?.to_string(),
            remote: None,
        }),
        "ChangeUnqueued" => LaneRecord::Unqueued(change_id()?),
        "ChangeApplied" => LaneRecord::Applied(change_id()?),
        "LaneBatchStarted" => LaneRecord::BatchStarted {
            batch_id: data_uuid("batch_id")?,
            base_sha: data?.get("base_sha")?.as_str()?.to_string(),
            lane_thread_id: data_uuid("lane_thread_id")?,
            members: serde_json::from_value(data?.get("members")?.clone()).ok()?,
        },
        "LaneBatchFailureRequested" => LaneRecord::BatchFailureRequested(BatchFailure {
            batch_id: data_uuid("batch_id")?,
            reason: data?.get("reason")?.as_str()?.to_string(),
            actor: data?
                .get("actor")
                .and_then(|actor| serde_json::from_value(actor.clone()).ok()),
        }),
        "LaneBatchLanded" | "LaneBatchFailed" => LaneRecord::BatchEnded(data_uuid("batch_id")?),
        "LaneArrivalsHeld" => LaneRecord::ArrivalsHeld {
            batch_id: data_uuid("batch_id")?,
            age_secs: u64::try_from(age_secs).unwrap_or(0),
        },
        "LaneArrivalsReleased" => LaneRecord::ArrivalsReleased(data_uuid("batch_id")?),
        _ => return None,
    })
}

fn member_title(change: &Change) -> String {
    change
        .thread_title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            change
                .description
                .lines()
                .next()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| change.branch_name.clone())
}

/// INVARIANT: Send the lane thread a turn. A turn that fails before its run answers
/// fails the batch whole, as any failure to start does. A run that did start
/// answered already, and the closed batch makes a second answer a no-op.
fn spawn_lane_turn(
    landing: &Arc<LandingServiceImpl>,
    batch_id: Uuid,
    thread_id: Uuid,
    prompt: String,
    title: Option<String>,
) {
    let reporter = landing.clone();
    let engine = landing.engine();
    engine.agent_host().spawn_engine_coding_turn_or_else(
        &engine,
        thread_id,
        prompt,
        title,
        lane_turn_reason(),
        Box::new(move |e| {
            reporter.report_lane_thread_end(
                batch_id,
                thread_id,
                LaneThreadEnd::Failed(format!("The lane thread's turn could not start: {e}")),
            );
        }),
    );
}

pub(super) fn unqueue_reason_for(status: Option<ChangeStatus>) -> Option<UnqueueReason> {
    match status {
        Some(ChangeStatus::Pending | ChangeStatus::Applied | ChangeStatus::Reverted) => None,
        Some(ChangeStatus::SetAside) => Some(UnqueueReason::SetAside),
        Some(ChangeStatus::Discarded | ChangeStatus::Withdrawn) | None => {
            Some(UnqueueReason::Discarded)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PassOutcome<'a> {
    Lands(&'a LandingMerge),
    AlreadyOnMain,
    Fails(&'a str),
    /// INVARIANT: Carries the landing check's reason when the check, not a conflict,
    /// set it aside.
    SetAside(Option<&'a str>),
}

impl<'a> PassOutcome<'a> {
    pub(super) fn of(step: &'a LandingStep, failed: Option<&'a str>) -> Self {
        match (step, failed) {
            (LandingStep::Landed(merge), None) => Self::Lands(merge),
            (LandingStep::Landed(_), Some(e)) => Self::Fails(e),
            (LandingStep::AlreadyOnMain(Some(merge)), _) => Self::Lands(merge),
            (LandingStep::AlreadyOnMain(None), _) => Self::AlreadyOnMain,
            (LandingStep::SetAside, _) => Self::SetAside(None),
            (LandingStep::CheckFailed(reason), _) => Self::SetAside(Some(reason)),
        }
    }

    pub(super) fn settles_source(&self) -> Option<bool> {
        match self {
            Self::Lands(_) | Self::AlreadyOnMain => Some(true),
            Self::Fails(_) => Some(false),
            Self::SetAside(_) => None,
        }
    }
}

struct SourceSettle {
    change: Change,
    snapshot: String,
    landed: bool,
}

fn landing_input(m: &PassMember) -> LandingInput {
    let brief = OwnedBrief::of(m);
    LandingInput {
        change_id: m.member.change_id,
        snapshot_sha: m.member.snapshot_sha.clone(),
        subject: format!("Land: {}", brief.title),
        body: format!("Change: {}\nBranch: {}", m.member.change_id, brief.branch),
    }
}

fn queued(change_id: Uuid, thread_id: Option<Uuid>, message: &str) -> ApplyResult {
    ApplyResult::queued(change_id, thread_id, message)
}

async fn snapshot_hardening_satisfied(
    pool: &sqlx::PgPool,
    change: &Change,
    snapshot_sha: &str,
) -> bool {
    let kind_ctx = crate::engine::change_ops::load_apply_kind_context(pool, change.thread_id).await;
    let repo_root = Path::new(&change.repo_root);
    let files = branch_changed_files_checked(repo_root, snapshot_sha)
        .await
        .ok();
    let hardened = !kind_ctx.is_app()
        && HardenCertificate::load(pool, repo_root, &change.branch_name)
            .await
            .is_some_and(|c| c.covers(snapshot_sha, HardenTier::Full));
    !crate::engine::change_ops::apply_must_harden(&kind_ctx, hardened, files.as_deref())
}

#[cfg(test)]
#[test]
fn an_unhardened_landing_is_announced_once_per_batch_and_head() {
    let mut announced = AnnouncedUnhardened::default();
    let batch = Uuid::new_v4();
    assert!(!announced.contains(batch, "a"));
    announced.record(batch, "a".into());
    assert!(announced.contains(batch, "a"));
    assert!(!announced.contains(batch, "b"));
    announced.record(batch, "b".into());
    assert!(announced.contains(batch, "b"));
    assert!(announced.contains(batch, "a"));
    assert!(!announced.contains(Uuid::new_v4(), "b"));
}

#[cfg(test)]
#[tokio::test]
async fn deferred_uncertified_restored_member_does_not_land_locally_in_run_pass() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::change_ops::{HoldReentry, ProposeChangeInput, ProposeOutcome};
    use crate::engine::git_ops::{
        branch_head_sha, git_cmd, record_hardened, record_planned, HardenTier, PlanMarkerKind,
    };
    use crate::test_support::{
        boot_mock_engine_with_host, make_repo_and_worktree, setup_test_db, start_cc_session,
        teardown_test_db,
    };

    const BRANCH: &str = "claude-code/deferred-local-uncertified";
    let (pool, db) = setup_test_db().await;
    let host = Arc::new(NoAgentHost::default());
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    std::fs::write(wt.join("a.txt"), "certified work").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "work"], &wt).await.unwrap();
    let thread_id = Uuid::new_v4();
    start_cc_session(&engine.event_bus, thread_id, BRANCH, None).await;
    let certified_a = branch_head_sha(&repo, BRANCH).await.expect("branch head");
    let main_before = branch_head_sha(&repo, "main").await.expect("main head");
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::Planned,
        None,
        None,
        &[],
        &certified_a,
    )
    .await
    .unwrap();
    record_hardened(&pool, &repo, BRANCH, &certified_a, HardenTier::Full)
        .await
        .unwrap();

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let repo_str = repo.to_string_lossy().to_string();
    let files = vec!["a.txt".to_string()];
    let ProposeOutcome::Proposed(change_id) = service
        .propose_change(
            ProposeChangeInput {
                thread_id,
                repo_root: &repo_str,
                branch_name: BRANCH,
                description: "work",
                files: &files,
                requires_restart: false,
                channel: crate::engine::thread_events::EventChannel::CodingAgent,
                head_sha: None,
                origin: None,
            },
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("expected proposal");
    };
    std::fs::write(wt.join("b.txt"), "uncertified work").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "uncertified follow-up"], &wt)
        .await
        .unwrap();
    let uncertified_b = branch_head_sha(&repo, BRANCH).await.expect("branch head");
    assert_ne!(uncertified_b, certified_a);
    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .expect("change row");
    let claim = service.apply_claims.try_claim(change_id).expect("claim");

    let mut driver = Driver {
        setting: LandingSetting::Here,
        engine: service.clone(),
        repo_root: repo.clone(),
        workspace: service.workspace_path().to_path_buf(),
        landing_check: LandingCheckScope::of_workspace(service.workspace_path()),
        lane: Lane::default(),
        actors: HashMap::new(),
        apply_all_owners: HashMap::new(),
        held: HashMap::new(),
        landing: None,
        deferred_landing: None,
        announced_unhardened: AnnouncedUnhardened::default(),
        hook_reentered: AnnouncedUnhardened::default(),
        waiting_for_origin: None,
        lander_lock: None,
        another_lander: false,
        lander_eligible: false,
        multiple_landers: false,
        batch_waiting_for_origin: None,
        remote_batch_failure: None,
        origin_waiters: HashSet::new(),
        cap_owed: HashSet::new(),
        unverified_restored_handoffs: HashSet::from([change_id]),
        restored_asked: HashMap::new(),
        origin_landed_handoffs: HashMap::new(),
        until_restored: UntilRestored::default(),
    };

    let member = PassMember {
        landing_check_failure: None,
        member: LaneMember {
            change_id,
            snapshot_sha: uncertified_b,
            remote: None,
        },
        local: Some(LocalPassMember { change, claim }),
        actor: None,
    };

    let answers = driver.run_pass(vec![member]).await;
    let err = answers
        .get(&change_id)
        .expect("answer for deferred member")
        .as_ref()
        .expect_err("deferred uncertified member must not land locally");
    assert_eq!(err, UNCERTIFIED_RESTORED_SNAPSHOT);
    assert!(!driver.unverified_restored_handoffs.contains(&change_id));
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main_before.as_str())
    );
    let unqueued_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = 'ChangeUnqueued'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let failed_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = 'ChangeApplyFailed'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unqueued_count, 1);
    assert_eq!(failed_count, 1);
    teardown_test_db(&db).await;
}

#[cfg(test)]
#[tokio::test]
async fn failed_origin_landing_settlement_retries_applied_instead_of_local_refusal() {
    use crate::core::changes::ChangeStatus;
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::change_ops::{HoldReentry, ProposeChangeInput, ProposeOutcome};
    use crate::engine::git_ops::{
        git_cmd, record_hardened, record_planned, HardenTier, PlanMarkerKind,
    };
    use crate::engine::ApplyStatus;
    use crate::test_support::{
        boot_mock_engine_with_host, setup_test_db, start_cc_session, teardown_test_db,
    };

    const BRANCH: &str = "lucidos-claude-code-origin-retry";
    let (pool, db) = setup_test_db().await;
    let host = Arc::new(NoAgentHost::default());
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let wt = tmp.path().join("wt");
    let remote_wt = tmp.path().join("remote-wt");
    let origin = tmp.path().join("origin.git");
    std::fs::create_dir_all(&repo).unwrap();
    git_cmd(&["init", "-b", "main"], &repo).await.unwrap();
    git_cmd(&["config", "user.email", "t@t"], &repo)
        .await
        .unwrap();
    git_cmd(&["config", "user.name", "t"], &repo).await.unwrap();
    std::fs::write(repo.join("base.txt"), "base").unwrap();
    git_cmd(&["add", "."], &repo).await.unwrap();
    git_cmd(&["commit", "-m", "init"], &repo).await.unwrap();
    let main_before = branch_head_sha(&repo, "main").await.expect("main head");

    git_cmd(
        &["init", "--bare", "-b", "main", origin.to_str().unwrap()],
        tmp.path(),
    )
    .await
    .unwrap();
    git_cmd(
        &["remote", "add", "origin", origin.to_str().unwrap()],
        &repo,
    )
    .await
    .unwrap();
    git_cmd(&["push", "origin", "main"], &repo).await.unwrap();

    git_cmd(
        &["worktree", "add", "-b", BRANCH, wt.to_str().unwrap()],
        &repo,
    )
    .await
    .unwrap();
    std::fs::write(wt.join("a.txt"), "certified").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "certified work"], &wt)
        .await
        .unwrap();
    let certified_a = branch_head_sha(&repo, BRANCH).await.expect("branch head");

    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::AcknowledgedSimple,
        None,
        Some("test"),
        &[],
        &certified_a,
    )
    .await
    .unwrap();
    record_hardened(&pool, &repo, BRANCH, &certified_a, HardenTier::Full)
        .await
        .unwrap();

    let repo_str = repo.to_string_lossy().to_string();
    let files = vec!["a.txt".to_string()];
    let ProposeOutcome::Proposed(change_id) = service
        .propose_change(
            ProposeChangeInput {
                thread_id,
                repo_root: &repo_str,
                branch_name: BRANCH,
                description: "work",
                files: &files,
                requires_restart: false,
                channel: crate::engine::thread_events::EventChannel::CodingAgent,
                head_sha: None,
                origin: None,
            },
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("expected proposal");
    };

    std::fs::write(wt.join("b.txt"), "uncertified work").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "uncertified follow-up"], &wt)
        .await
        .unwrap();
    let uncertified_b = branch_head_sha(&repo, BRANCH).await.expect("branch head");

    // Simulate a peer lander creating a Land: merge commit on origin/main while
    // local main stays behind at main_before.
    git_cmd(
        &[
            "clone",
            origin.to_str().unwrap(),
            remote_wt.to_str().unwrap(),
        ],
        tmp.path(),
    )
    .await
    .unwrap();
    git_cmd(&["config", "user.email", "t@t"], &remote_wt)
        .await
        .unwrap();
    git_cmd(&["config", "user.name", "t"], &remote_wt)
        .await
        .unwrap();
    git_cmd(
        &["fetch", repo.to_str().unwrap(), &uncertified_b],
        &remote_wt,
    )
    .await
    .unwrap();
    git_cmd(
        &["merge", "--no-ff", "-m", "Land: work", "FETCH_HEAD"],
        &remote_wt,
    )
    .await
    .unwrap();
    let origin_merge_sha = branch_head_sha(&remote_wt, "main")
        .await
        .expect("origin merge head");
    git_cmd(&["push", "origin", "main"], &remote_wt)
        .await
        .unwrap();
    git_cmd(&["fetch", "origin", "main"], &repo).await.unwrap();
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main_before.as_str())
    );

    // Simulate a previous ChangeApplied failure whose handler emitted
    // ChangeUnqueued, flipping handoff_started back to false.
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ChangeHandoffStarted {
            change_id: change_id.to_string(),
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ChangeUnqueued {
            change_id: change_id.to_string(),
            reason: UnqueueReason::LandingFailed,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    assert!(!handoff_started(&pool, change_id).await.unwrap());

    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .expect("change row");
    let claim = service.apply_claims.try_claim(change_id).expect("claim");

    let mut driver = Driver {
        setting: LandingSetting::Here,
        engine: service.clone(),
        repo_root: repo.clone(),
        workspace: service.workspace_path().to_path_buf(),
        landing_check: LandingCheckScope::of_workspace(service.workspace_path()),
        lane: Lane::default(),
        actors: HashMap::new(),
        apply_all_owners: HashMap::new(),
        held: HashMap::new(),
        landing: None,
        deferred_landing: None,
        announced_unhardened: AnnouncedUnhardened::default(),
        hook_reentered: AnnouncedUnhardened::default(),
        waiting_for_origin: None,
        lander_lock: None,
        another_lander: false,
        lander_eligible: false,
        multiple_landers: false,
        batch_waiting_for_origin: None,
        remote_batch_failure: None,
        origin_waiters: HashSet::new(),
        cap_owed: HashSet::new(),
        unverified_restored_handoffs: HashSet::new(),
        restored_asked: HashMap::new(),
        origin_landed_handoffs: HashMap::from([(change_id, uncertified_b.clone())]),
        until_restored: UntilRestored::default(),
    };

    let member = PassMember {
        landing_check_failure: None,
        member: LaneMember {
            change_id,
            snapshot_sha: uncertified_b.clone(),
            remote: None,
        },
        local: Some(LocalPassMember { change, claim }),
        actor: None,
    };

    let answers = driver.run_pass(vec![member]).await;
    let applied = answers
        .get(&change_id)
        .expect("answer for origin-landed member")
        .as_ref()
        .expect("confirmed origin landing must retry ChangeApplied instead of local refusal");
    assert_eq!(applied.status, ApplyStatus::Applied);
    assert_eq!(
        applied.applied_commit.as_deref(),
        Some(origin_merge_sha.as_str())
    );
    assert_eq!(
        applied.previous_commit.as_deref(),
        Some(main_before.as_str())
    );
    let applied_payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ChangeApplied' ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        applied_payload
            .get("landing_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(origin_merge_sha.as_str())
    );
    assert!(!driver.origin_landed_handoffs.contains_key(&change_id));
    let status = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .expect("change row")
        .status();
    assert_eq!(status, ChangeStatus::Applied);
    let failed_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = 'ChangeApplyFailed'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_count, 0);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn withdrawn_or_newer_snapshot_does_not_reuse_origin_landed_retry() {
    use crate::core::changes::ChangeStatus;
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::change_ops::{HoldReentry, ProposeChangeInput, ProposeOutcome};
    use crate::engine::git_ops::{
        branch_head_sha, git_cmd, record_hardened, record_planned, HardenTier, PlanMarkerKind,
    };
    use crate::engine::landing_lane::state::Lane;
    use crate::test_support::{
        boot_mock_engine_with_host, setup_test_db, start_cc_session, teardown_test_db,
    };

    const BRANCH: &str = "work-origin-reuse";
    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let wt = tmp.path().join("wt");
    std::fs::create_dir_all(&repo).unwrap();
    git_cmd(&["init", "-b", "main"], &repo).await.unwrap();
    git_cmd(&["config", "user.email", "t@t"], &repo)
        .await
        .unwrap();
    git_cmd(&["config", "user.name", "t"], &repo).await.unwrap();
    std::fs::write(repo.join("seed.txt"), "seed").unwrap();
    git_cmd(&["add", "."], &repo).await.unwrap();
    git_cmd(&["commit", "-m", "seed"], &repo).await.unwrap();

    git_cmd(
        &["worktree", "add", "-b", BRANCH, wt.to_str().unwrap()],
        &repo,
    )
    .await
    .unwrap();
    std::fs::write(wt.join("a.txt"), "first").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "first snapshot"], &wt)
        .await
        .unwrap();
    let snapshot_a = branch_head_sha(&repo, BRANCH).await.expect("snapshot a");

    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::AcknowledgedSimple,
        None,
        Some("test"),
        &[],
        &snapshot_a,
    )
    .await
    .unwrap();
    record_hardened(&pool, &repo, BRANCH, &snapshot_a, HardenTier::Full)
        .await
        .unwrap();

    let repo_str = repo.to_string_lossy().to_string();
    let files = vec!["a.txt".to_string()];
    let ProposeOutcome::Proposed(change_id) = service
        .propose_change(
            ProposeChangeInput {
                thread_id,
                repo_root: &repo_str,
                branch_name: BRANCH,
                description: "work",
                files: &files,
                requires_restart: false,
                channel: crate::engine::thread_events::EventChannel::CodingAgent,
                head_sha: None,
                origin: None,
            },
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("expected proposal");
    };

    std::fs::write(wt.join("b.txt"), "second").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "second snapshot"], &wt)
        .await
        .unwrap();
    let snapshot_b = branch_head_sha(&repo, BRANCH).await.expect("snapshot b");
    assert_ne!(snapshot_b, snapshot_a);

    let mut driver = Driver {
        setting: LandingSetting::Here,
        engine: service.clone(),
        repo_root: repo.clone(),
        workspace: service.workspace_path().to_path_buf(),
        landing_check: LandingCheckScope::of_workspace(service.workspace_path()),
        lane: Lane::default(),
        actors: HashMap::new(),
        apply_all_owners: HashMap::new(),
        held: HashMap::new(),
        landing: None,
        deferred_landing: None,
        announced_unhardened: AnnouncedUnhardened::default(),
        hook_reentered: AnnouncedUnhardened::default(),
        waiting_for_origin: None,
        lander_lock: None,
        another_lander: false,
        lander_eligible: false,
        multiple_landers: false,
        batch_waiting_for_origin: None,
        remote_batch_failure: None,
        origin_waiters: HashSet::new(),
        cap_owed: HashSet::new(),
        unverified_restored_handoffs: HashSet::from([change_id]),
        restored_asked: HashMap::new(),
        origin_landed_handoffs: HashMap::from([(change_id, snapshot_a.clone())]),
        until_restored: UntilRestored::default(),
    };

    // Withdrawal clears both recovery maps for the withdrawn change.
    driver.lane.wait(LaneMember {
        change_id,
        snapshot_sha: snapshot_a.clone(),
        remote: None,
    });
    driver
        .withdraw(change_id, UnqueueReason::SetAside, None)
        .await;
    assert!(!driver.origin_landed_handoffs.contains_key(&change_id));
    assert!(!driver.unverified_restored_handoffs.contains(&change_id));

    // Even if an older snapshot entry remains, a newer unlanded snapshot must
    // not be settled as a no-op under the older landing record.
    driver
        .origin_landed_handoffs
        .insert(change_id, snapshot_a.clone());
    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .expect("change row");
    let claim = service.apply_claims.try_claim(change_id).expect("claim");
    let member = PassMember {
        landing_check_failure: None,
        member: LaneMember {
            change_id,
            snapshot_sha: snapshot_b.clone(),
            remote: None,
        },
        local: Some(LocalPassMember { change, claim }),
        actor: None,
    };

    let answers = driver.run_pass(vec![member]).await;
    assert!(!driver.origin_landed_handoffs.contains_key(&change_id));
    let answer = answers
        .get(&change_id)
        .expect("answer for newer snapshot")
        .as_ref()
        .expect("newer snapshot should land normally");
    assert_eq!(answer.status, ApplyStatus::Applied);
    assert!(
        answer.applied_commit.is_some(),
        "newer snapshot must produce a real landing commit instead of a no-op"
    );
    assert_eq!(
        crate::engine::git_ops::git_answer(
            &["merge-base", "--is-ancestor", &snapshot_b, "main"],
            &repo,
        )
        .await,
        crate::engine::git_ops::GitAnswer::Yes,
        "newer snapshot must actually land on main"
    );
    let status = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .expect("change row")
        .status();
    assert_eq!(status, ChangeStatus::Applied);
    teardown_test_db(&db).await;
}

#[cfg(test)]
mod lane_landing_restored_hook_tests {
    use super::*;
    use crate::core::event_hooks::{
        EventHookAsker, HookArmMode, HookAsk, HookVerdict, Refusal, RefusalCause, ReturnedEvent,
    };
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::change_ops::{HoldReentry, ProposeChangeInput, ProposeOutcome};
    use crate::engine::git_ops::{git_cmd, record_hardened, record_planned};
    use crate::test_support::{
        boot_mock_engine_with_host, setup_test_db, start_cc_session, teardown_test_db,
    };
    use std::sync::Mutex;

    struct RecordingAsker {
        asked: Mutex<Vec<PendingEvent>>,
        verdict: Mutex<HookVerdict>,
    }

    impl RecordingAsker {
        fn new(verdict: HookVerdict) -> Arc<Self> {
            Arc::new(Self {
                asked: Mutex::new(Vec::new()),
                verdict: Mutex::new(verdict),
            })
        }
    }

    #[async_trait::async_trait]
    impl EventHookAsker for RecordingAsker {
        async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
            self.asked.lock().unwrap().push(ask.pending.clone());
            self.verdict.lock().unwrap().clone()
        }
    }

    async fn arm_lane_hook(
        bus: &crate::engine::event_bus::EventBus,
        slug: &str,
        mode: HookArmMode,
    ) {
        bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: slug.into(),
            event_type: LANE_LANDING_REQUESTED_EVENT.into(),
            content_hash: "h1".into(),
            mode,
            actor: None,
        }))
        .await
        .unwrap();
    }

    fn test_driver(service: Arc<LandingServiceImpl>, repo: PathBuf) -> Driver {
        Driver {
            setting: LandingSetting::Here,
            engine: service.clone(),
            repo_root: repo,
            workspace: service.workspace_path().to_path_buf(),
            landing_check: LandingCheckScope::of_workspace(service.workspace_path()),
            lane: Lane::default(),
            actors: HashMap::new(),
            apply_all_owners: HashMap::new(),
            held: HashMap::new(),
            landing: None,
            deferred_landing: None,
            announced_unhardened: AnnouncedUnhardened::default(),
            hook_reentered: AnnouncedUnhardened::default(),
            waiting_for_origin: None,
            lander_lock: None,
            another_lander: false,
            lander_eligible: false,
            multiple_landers: false,
            batch_waiting_for_origin: None,
            remote_batch_failure: None,
            origin_waiters: HashSet::new(),
            cap_owed: HashSet::new(),
            unverified_restored_handoffs: HashSet::new(),
            restored_asked: HashMap::new(),
            origin_landed_handoffs: HashMap::new(),
            until_restored: UntilRestored::default(),
        }
    }

    async fn setup_branch_with_two_snapshots(
        pool: &sqlx::PgPool,
        engine: &Arc<crate::engine::LucidosEngine>,
        branch: &str,
        harden_first: bool,
        harden_second: bool,
    ) -> (
        tempfile::TempDir,
        PathBuf,
        Arc<LandingServiceImpl>,
        Uuid,
        Uuid,
        String,
        String,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&repo).unwrap();
        git_cmd(&["init", "-b", "main"], &repo).await.unwrap();
        git_cmd(&["config", "user.email", "t@t"], &repo)
            .await
            .unwrap();
        git_cmd(&["config", "user.name", "t"], &repo).await.unwrap();
        std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
        git_cmd(&["add", "."], &repo).await.unwrap();
        git_cmd(&["commit", "-m", "seed"], &repo).await.unwrap();

        git_cmd(
            &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
            &repo,
        )
        .await
        .unwrap();
        std::fs::write(wt.join("a.txt"), "first\n").unwrap();
        git_cmd(&["add", "."], &wt).await.unwrap();
        git_cmd(&["commit", "-m", "first snapshot"], &wt)
            .await
            .unwrap();
        let snapshot_a = branch_head_sha(&repo, branch).await.expect("snapshot a");

        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, branch, None).await;
        let service = LandingServiceImpl::for_repo(engine, repo.clone());
        record_planned(
            pool,
            &repo,
            branch,
            PlanMarkerKind::AcknowledgedSimple,
            None,
            Some("test"),
            &[],
            &snapshot_a,
        )
        .await
        .unwrap();
        record_hardened(pool, &repo, branch, &snapshot_a, HardenTier::Full)
            .await
            .unwrap();

        let repo_str = repo.to_string_lossy().to_string();
        let files = vec!["a.txt".to_string()];
        let ProposeOutcome::Proposed(change_id) = service
            .propose_change(
                ProposeChangeInput {
                    thread_id,
                    repo_root: &repo_str,
                    branch_name: branch,
                    description: "work",
                    files: &files,
                    requires_restart: false,
                    channel: crate::engine::thread_events::EventChannel::CodingAgent,
                    head_sha: None,
                    origin: None,
                },
                HoldReentry::default(),
            )
            .await
            .unwrap()
        else {
            panic!("expected proposal");
        };

        // Advance the live branch tip to a second snapshot with a different file.
        std::fs::write(wt.join("b.txt"), "second\n").unwrap();
        git_cmd(&["add", "."], &wt).await.unwrap();
        git_cmd(&["commit", "-m", "second snapshot"], &wt)
            .await
            .unwrap();
        let snapshot_b = branch_head_sha(&repo, branch).await.expect("snapshot b");
        assert_ne!(snapshot_b, snapshot_a);

        if !harden_first {
            sqlx::query("DELETE FROM hardened_branches WHERE branch_name = $1")
                .bind(branch)
                .execute(pool)
                .await
                .unwrap();
        }
        if harden_second {
            record_hardened(pool, &repo, branch, &snapshot_b, HardenTier::Full)
                .await
                .unwrap();
        }
        (
            tmp, repo, service, thread_id, change_id, snapshot_a, snapshot_b,
        )
    }

    #[tokio::test]
    async fn restored_snapshot_asks_lane_hook_with_recorded_sha_even_when_branch_tip_moved() {
        let (pool, db) = setup_test_db().await;
        let host = Arc::new(NoAgentHost::default());
        let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
        let (_tmp, repo, service, thread_id, change_id, snapshot_a, snapshot_b) =
            setup_branch_with_two_snapshots(&pool, &engine, "work-boot-refuse", true, false).await;

        let asker = RecordingAsker::new(HookVerdict::Refused(Refusal::new(
            RefusalCause::Refused,
            "policy refused restored snapshot".into(),
            None,
        )));
        engine
            .event_bus
            .install_event_hook_asker(asker.clone())
            .await
            .unwrap();
        arm_lane_hook(&engine.event_bus, "lane-boot-gate", HookArmMode::Enforcing).await;

        let mut driver = test_driver(service.clone(), repo.clone());
        let restore = LaneRestore::of(
            &[LaneRecord::Queued(LaneMember {
                change_id,
                snapshot_sha: snapshot_a.clone(),
                remote: None,
            })],
            |id| id == change_id,
        );
        driver.restore(restore).await;

        let calls = asker.asked.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].payload["commit_sha"], snapshot_a);
        assert_ne!(calls[0].payload["commit_sha"], snapshot_b);
        assert_eq!(
            calls[0].payload["member_snapshots"],
            serde_json::json!([snapshot_a])
        );
        assert_eq!(calls[0].payload["files"], serde_json::json!(["a.txt"]));
        assert_eq!(calls[0].payload["is_lane_batch"], false);
        assert_eq!(calls[0].payload["remote"], false);

        // Must be unqueued with landing_failed and NOT merged to main.
        assert_eq!(driver.lane.place(change_id), Place::Absent);
        assert_eq!(
            crate::engine::git_ops::git_answer(
                &["merge-base", "--is-ancestor", &snapshot_a, "main"],
                &repo,
            )
            .await,
            crate::engine::git_ops::GitAnswer::No
        );
        let unqueue_reason: String = sqlx::query_scalar(
            "SELECT payload->>'reason' FROM events WHERE thread_id = $1 AND event_type = 'ChangeUnqueued'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(unqueue_reason, "landing_failed");
        let apply_failed_error: String = sqlx::query_scalar(
            "SELECT payload->>'error' FROM events WHERE thread_id = $1 AND event_type = 'ChangeApplyFailed'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(apply_failed_error, "policy refused restored snapshot");

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn restored_uncertified_snapshot_observes_built_in_refused_using_recorded_sha() {
        let (pool, db) = setup_test_db().await;
        let host = Arc::new(NoAgentHost::default());
        let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
        // snapshot_a is NOT hardened, while the live branch tip snapshot_b IS hardened.
        let (_tmp, repo, service, thread_id, change_id, snapshot_a, _snapshot_b) =
            setup_branch_with_two_snapshots(&pool, &engine, "work-boot-obs", false, true).await;

        let asker = RecordingAsker::new(HookVerdict::Refused(Refusal::new(
            RefusalCause::Refused,
            "shadow refusal".into(),
            None,
        )));
        engine
            .event_bus
            .install_event_hook_asker(asker.clone())
            .await
            .unwrap();
        arm_lane_hook(&engine.event_bus, "lane-boot-obs", HookArmMode::Observing).await;

        let mut driver = test_driver(service.clone(), repo.clone());
        let restore = LaneRestore::of(
            &[LaneRecord::Queued(LaneMember {
                change_id,
                snapshot_sha: snapshot_a.clone(),
                remote: None,
            })],
            |id| id == change_id,
        );
        driver.restore(restore).await;

        for _ in 0..100 {
            let obs_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE event_type = 'EventHookObserved'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if obs_count >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let calls = asker.asked.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].payload["commit_sha"], snapshot_a);
        assert_eq!(calls[0].payload["files"], serde_json::json!(["a.txt"]));
        assert_eq!(calls[0].payload["built_in_refused"], true);
        let unqueue_reason: String = sqlx::query_scalar(
            "SELECT payload->>'reason' FROM events WHERE thread_id = $1 AND event_type = 'ChangeUnqueued'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(unqueue_reason, "landing_failed");

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn restored_snapshot_commits_enforcing_returned_events_and_preserves_already_landed() {
        let (pool, db) = setup_test_db().await;
        let host = Arc::new(NoAgentHost::default());
        let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
        let (_tmp, repo, service, _thread_id, change_id, snapshot_a, _snapshot_b) =
            setup_branch_with_two_snapshots(&pool, &engine, "work-boot-allow", true, false).await;

        let asker = RecordingAsker::new(HookVerdict::Allowed {
            events: vec![ReturnedEvent {
                event_type: "RestoredSnapshotVerified".into(),
                payload: serde_json::json!({ "commit_sha": snapshot_a })
                    .as_object()
                    .unwrap()
                    .clone(),
            }],
            knowhow: None,
        });
        engine
            .event_bus
            .install_event_hook_asker(asker.clone())
            .await
            .unwrap();
        arm_lane_hook(&engine.event_bus, "lane-boot-allow", HookArmMode::Enforcing).await;

        let mut driver = test_driver(service.clone(), repo.clone());
        let restore = LaneRestore::of(
            &[LaneRecord::Queued(LaneMember {
                change_id,
                snapshot_sha: snapshot_a.clone(),
                remote: None,
            })],
            |id| id == change_id,
        );
        driver.restore(restore).await;

        let verified_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'RestoredSnapshotVerified'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            verified_count, 1,
            "returned domain event must commit atomically with ChangeApplied"
        );
        assert_eq!(
            service
                .changes()
                .get_by_id(change_id)
                .await
                .unwrap()
                .expect("change")
                .status(),
            ChangeStatus::Applied
        );

        // Already-landed recovery exception: even if an enforcing hook refuses,
        // a restored snapshot already merged on main is healed, never refused.
        let (_tmp2, repo2, service2, _thread2, change2, snap2, _) =
            setup_branch_with_two_snapshots(&pool, &engine, "work-boot-landed", true, false).await;
        git_cmd(&["merge", "--no-ff", &snap2, "-m", "Land: already"], &repo2)
            .await
            .unwrap();
        *asker.verdict.lock().unwrap() = HookVerdict::Refused(Refusal::new(
            RefusalCause::Refused,
            "must not run on already-landed snapshot".into(),
            None,
        ));
        asker.asked.lock().unwrap().clear();

        let mut driver2 = test_driver(service2.clone(), repo2.clone());
        let restore2 = LaneRestore::of(
            &[LaneRecord::Queued(LaneMember {
                change_id: change2,
                snapshot_sha: snap2.clone(),
                remote: None,
            })],
            |id| id == change2,
        );
        driver2.restore(restore2).await;

        assert!(
            asker.asked.lock().unwrap().is_empty(),
            "already-landed snapshot must heal without invoking LaneLandingRequested"
        );
        assert_eq!(
            service2
                .changes()
                .get_by_id(change2)
                .await
                .unwrap()
                .expect("change2")
                .status(),
            ChangeStatus::Applied
        );

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn restored_active_on_origin_handoff_is_preserved_when_enforcing_hook_refuses() {
        let (pool, db) = setup_test_db().await;
        let host = Arc::new(NoAgentHost::default());
        let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
        let (tmp, repo, service, thread_id, change_id, snapshot_a, _snapshot_b) =
            setup_branch_with_two_snapshots(&pool, &engine, "work-boot-origin", true, false).await;

        // Wire a bare origin and push an active remote queue ref for change_id.
        let origin = tmp.path().join("origin.git");
        git_cmd(
            &["init", "--bare", "-b", "main", origin.to_str().unwrap()],
            tmp.path(),
        )
        .await
        .unwrap();
        git_cmd(
            &["remote", "add", "origin", origin.to_str().unwrap()],
            &repo,
        )
        .await
        .unwrap();
        git_cmd(&["push", "-u", "origin", "main"], &repo)
            .await
            .unwrap();
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ChangeHandoffStarted {
                    change_id: change_id.to_string(),
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();
        remote::push_queue(
            &repo,
            change_id,
            &snapshot_a,
            QueueNote {
                title: "active".into(),
                summary: "active".into(),
                branch: "work-boot-origin".into(),
                gateway: Some("test".into()),
            },
        )
        .await
        .unwrap();

        let asker = RecordingAsker::new(HookVerdict::Refused(Refusal::new(
            RefusalCause::Refused,
            "must not unqueue active-on-origin handoff".into(),
            None,
        )));
        engine
            .event_bus
            .install_event_hook_asker(asker.clone())
            .await
            .unwrap();
        arm_lane_hook(
            &engine.event_bus,
            "lane-boot-origin",
            HookArmMode::Enforcing,
        )
        .await;

        let mut driver = test_driver(service.clone(), repo.clone());
        driver.lane.wait(LaneMember {
            change_id,
            snapshot_sha: snapshot_a.clone(),
            remote: None,
        });
        driver.unqueue_uncertified_restored_waiting().await;

        assert!(
            asker.asked.lock().unwrap().is_empty(),
            "active-on-origin handoff must be preserved without invoking LaneLandingRequested"
        );
        assert_eq!(driver.lane.place(change_id), Place::Waiting);

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn lane_batch_hook_refusal_obeys_thread_hold_and_notifies_once_per_head() {
        let (pool, db) = setup_test_db().await;
        let host = Arc::new(NoAgentHost::default());
        let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
        let (_tmp, repo, service, _thread_id, change_id, snapshot_a, _snapshot_b) =
            setup_branch_with_two_snapshots(&pool, &engine, "work-batch-hold", true, false).await;

        let batch_id = Uuid::new_v4();
        let lane_thread_id = Uuid::new_v4();
        let base_sha = branch_head_sha(&repo, "main").await.expect("main sha");
        let lane_wt = LaneWorktree::of(service.workspace_path(), batch_id);
        ensure_lane_worktree(&repo, service.workspace_path(), &lane_wt, &base_sha)
            .await
            .unwrap();
        git_cmd(
            &["merge", "--no-ff", &snapshot_a, "-m", "Land: member"],
            &lane_wt.path,
        )
        .await
        .unwrap();
        let head = branch_head_sha(&repo, &lane_wt.branch)
            .await
            .expect("lane head");
        record_hardened(&pool, &repo, &lane_wt.branch, &head, HardenTier::Full)
            .await
            .unwrap();

        // Hold the lane thread: HookRefused with reenter_prompt MUST NOT spawn
        // (NoAgentHost panics if spawn_engine_coding_turn_or_else is called).
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: lane_thread_id,
                event: ThreadEvent::ThreadHoldPlaced {
                    hold_id: Uuid::new_v4(),
                    root_thread_id: lane_thread_id,
                    reason: "owner paused".into(),
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();

        let mut refusal = Refusal::new(
            RefusalCause::Refused,
            "Batch needs re-hardening.".into(),
            None,
        );
        refusal.reenter_prompt = Some("/harden".into());
        let asker = RecordingAsker::new(HookVerdict::Refused(refusal));
        engine
            .event_bus
            .install_event_hook_asker(asker.clone())
            .await
            .unwrap();
        arm_lane_hook(&engine.event_bus, "lane-batch-hold", HookArmMode::Enforcing).await;

        let mut driver = test_driver(service.clone(), repo.clone());
        let member = LaneMember {
            change_id,
            snapshot_sha: snapshot_a,
            remote: None,
        };
        driver.lane.open_batch(ResolvingBatch::new(
            batch_id,
            base_sha.clone(),
            lane_thread_id,
            vec![member],
        ));

        // First refusal on held lane thread: no spawn, notifies once.
        driver.landing = Some(batch_id);
        let hold1 = service
            .engine()
            .hold_thread_for_worktree_reset(lane_thread_id)
            .await
            .unwrap()
            .expect("claim 1");
        driver.land_batch(batch_id, hold1).await;
        assert!(driver.announced_unhardened.contains(batch_id, &head));
        assert!(!driver.hook_reentered.contains(batch_id, &head));

        // Second refusal on the same (batch_id, head): does not notify again.
        driver.landing = Some(batch_id);
        let hold2 = service
            .engine()
            .hold_thread_for_worktree_reset(lane_thread_id)
            .await
            .unwrap()
            .expect("claim 2");
        driver.land_batch(batch_id, hold2).await;

        let notif_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM notifications WHERE thread_id = $1")
                .bind(lane_thread_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            notif_count, 1,
            "notification must be bounded per (batch_id, head)"
        );
        assert_eq!(
            branch_head_sha(&repo, "main").await.as_deref(),
            Some(base_sha.as_str())
        );

        teardown_test_db(&db).await;
    }
}
