use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::core::changes::Change;
use crate::core::changes_projection::ChangesProjection;
use crate::engine::apply_all_batches::ApplyAllRegistry;
use crate::engine::apply_all_driver::ApplyAllDriveDelivery;
use crate::engine::apply_estimate::ApplyEstimateCache;
use crate::engine::build_deferral::BuildRequest;
use crate::engine::change_ops::apply_claim::ApplyClaims;
use crate::engine::event_bus::EventBus;
use crate::engine::git_ops::{LandingOrder, PlanMarkerSnapshot, ReviewCoverage};
use crate::engine::landing_lane::{LaneMsg, LaneSnapshot};
use crate::engine::ports::landing::{
    AppliedMerge, ApplyAllBatchSnapshot, ApplyAllOutcome, ApplyKindContext, BoxError, DisarmScope,
    HoldReentry, LandingPort, LaneDuty, LaneRemoval, LaneThreadEnd, PlanFloor, ProposalHold,
    ProposeChangeInput, ProposeOutcome, StandingApply,
};
use crate::engine::source_trust::{confirm_source_main, settle_source_main};
use crate::engine::standing_apply::ArmedThreads;
use crate::engine::thread_events::{CodingAgentKind, MessageOrigin};
use crate::engine::types::AgentSession;
use crate::engine::{AgentUserInput, ApplyResult, InputAnswered, LucidosEngine};

pub struct LandingState {
    pub apply_all_batches: Arc<tokio::sync::Mutex<ApplyAllRegistry>>,
    pub(crate) apply_all_drive_tx: mpsc::UnboundedSender<ApplyAllDriveDelivery>,
    pub(crate) apply_all_drive_rx: Mutex<Option<mpsc::UnboundedReceiver<ApplyAllDriveDelivery>>>,
    pub(crate) landing_lane_tx: mpsc::UnboundedSender<LaneMsg>,
    pub(crate) landing_lane_rx: Mutex<Option<mpsc::UnboundedReceiver<LaneMsg>>>,
    origin_answer_queued: AtomicBool,
    pub(crate) landing_setting_gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) landing_lane_snapshot: RwLock<LaneSnapshot>,
    pub(crate) standing_applies: ArmedThreads,
}

impl Default for LandingState {
    fn default() -> Self {
        Self::new()
    }
}

impl LandingState {
    pub fn new() -> Self {
        let (apply_all_drive_tx, apply_all_drive_rx) = mpsc::unbounded_channel();
        let (landing_lane_tx, landing_lane_rx) = mpsc::unbounded_channel();
        Self {
            apply_all_batches: Arc::new(tokio::sync::Mutex::new(ApplyAllRegistry::default())),
            apply_all_drive_tx,
            apply_all_drive_rx: Mutex::new(Some(apply_all_drive_rx)),
            landing_lane_tx,
            landing_lane_rx: Mutex::new(Some(landing_lane_rx)),
            origin_answer_queued: AtomicBool::new(false),
            landing_setting_gate: Arc::new(tokio::sync::Mutex::new(())),
            landing_lane_snapshot: RwLock::new(LaneSnapshot::default()),
            standing_applies: ArmedThreads::default(),
        }
    }

    /// INVARIANT: The lane queue holds at most one unread origin answer. A slow pass
    /// would otherwise build a backlog ahead of an Apply.
    pub(crate) fn claim_origin_answer(&self) -> bool {
        !self.origin_answer_queued.swap(true, Ordering::SeqCst)
    }

    /// INVARIANT: Called before the pass reads origin, so a later answer buys one more.
    pub(crate) fn take_origin_answer(&self) {
        self.origin_answer_queued.store(false, Ordering::SeqCst);
    }
}

pub struct LandingServiceImpl {
    engine: Weak<LucidosEngine>,
    self_arc: OnceLock<Weak<Self>>,
    pub pool: sqlx::PgPool,
    pub event_bus: EventBus,
    changes: ChangesProjection,
    workspace_path: PathBuf,
    repo_root: PathBuf,
    pub apply_claims: Arc<ApplyClaims>,
    pub agent_sessions: Arc<tokio::sync::Mutex<HashMap<Uuid, AgentSession>>>,
    pub apply_estimates: Arc<ApplyEstimateCache>,
    pub(crate) machine_made_workspace: bool,
    pub(crate) origin_isolated: bool,
    pub state: LandingState,
}

impl LandingServiceImpl {
    pub fn new(engine: &Arc<LucidosEngine>) -> Arc<Self> {
        Self::for_repo(engine, engine.repo_root().to_path_buf())
    }

    pub(crate) fn for_repo(engine: &Arc<LucidosEngine>, repo_root: PathBuf) -> Arc<Self> {
        let service = Arc::new(Self {
            engine: Arc::downgrade(engine),
            self_arc: OnceLock::new(),
            pool: engine.pool().clone(),
            event_bus: engine.event_bus.clone(),
            changes: engine.changes().clone(),
            workspace_path: engine.workspace_path().to_path_buf(),
            repo_root,
            apply_claims: Arc::clone(engine.apply_claims()),
            agent_sessions: Arc::clone(&engine.agent_sessions),
            apply_estimates: Arc::default(),
            machine_made_workspace: engine.machine_made_workspace,
            origin_isolated: engine.origin_isolated,
            state: LandingState::new(),
        });
        let _ = service.self_arc.set(Arc::downgrade(&service));
        service
    }

    pub fn register(engine: &Arc<LucidosEngine>) -> Arc<Self> {
        let service = Self::new(engine);
        engine.register_landing_service(service.clone());
        service
    }

    pub fn engine(&self) -> Arc<LucidosEngine> {
        self.engine
            .upgrade()
            .expect("LucidosEngine dropped while LandingServiceImpl is alive")
    }

    pub fn try_engine(&self) -> Option<Arc<LucidosEngine>> {
        self.engine.upgrade()
    }

    pub fn self_arc(&self) -> Option<Arc<Self>> {
        self.self_arc.get().and_then(Weak::upgrade)
    }

    pub fn service_arc(&self) -> Arc<Self> {
        self.self_arc()
            .expect("LandingServiceImpl self_arc missing")
    }

    pub fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }

    pub fn changes(&self) -> &ChangesProjection {
        &self.changes
    }

    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    pub fn is_shutting_down(&self) -> bool {
        self.try_engine()
            .map(|engine| engine.is_shutting_down())
            .unwrap_or(true)
    }

    pub(crate) fn take_apply_all_drive_rx(
        &self,
    ) -> Option<mpsc::UnboundedReceiver<ApplyAllDriveDelivery>> {
        self.state.apply_all_drive_rx.lock().unwrap().take()
    }

    pub(crate) fn take_landing_lane_rx(&self) -> Option<mpsc::UnboundedReceiver<LaneMsg>> {
        self.state.landing_lane_rx.lock().unwrap().take()
    }

    /// INVARIANT: Only a machine-made workspace relies on the upstream main check
    /// for lane catch-up. Source landers re-harden (ADRs 0464 and 0868).
    pub(crate) fn main_check_covers_landing(&self) -> bool {
        self.machine_made_workspace
    }
}

#[async_trait]
impl LandingPort for LandingServiceImpl {
    async fn broadcast_changes_updated(&self) {
        self.broadcast_changes_updated().await;
    }

    async fn emit_merge_resolution_cleared(&self, thread_id: Uuid, change_id: Uuid, log_tag: &str) {
        self.emit_merge_resolution_cleared(thread_id, change_id, log_tag)
            .await;
    }

    async fn emit_apply_failed_unhardened(
        &self,
        thread_id: Uuid,
        change_id: &str,
        actor: Option<MessageOrigin>,
        log_tag: &str,
        batch_id: Option<Uuid>,
    ) {
        self.emit_apply_failed_unhardened(thread_id, change_id, actor, log_tag, batch_id)
            .await;
    }

    async fn emit_change_hardened(&self, thread_id: Uuid, change_id: Uuid, log_tag: &str) {
        self.emit_change_hardened(thread_id, change_id, log_tag)
            .await;
    }

    async fn emit_change_applied(
        &self,
        claim: &crate::engine::change_ops::apply_claim::ApplyClaim,
        thread_id: Uuid,
        requires_restart: bool,
        client_update: bool,
        commits: Vec<String>,
        thread_title: Option<String>,
        actor: Option<MessageOrigin>,
        merge: Option<AppliedMerge>,
    ) -> Result<BuildRequest, String> {
        self.emit_change_applied(
            claim,
            thread_id,
            requires_restart,
            client_update,
            commits,
            thread_title,
            actor,
            merge,
        )
        .await
    }

    async fn emit_entity_events_for_change_apply(
        &self,
        repo_root: &Path,
        files: &[String],
        pre_merge_sha: Option<&str>,
        post_merge_sha: Option<&str>,
        actor: Option<MessageOrigin>,
        writer_thread_id: Option<Uuid>,
    ) {
        self.emit_entity_events_for_change_apply(
            repo_root,
            files,
            pre_merge_sha,
            post_merge_sha,
            actor,
            writer_thread_id,
        )
        .await;
    }

    async fn emit_apply_failed(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        error: &str,
        actor: Option<MessageOrigin>,
        batch_id: Option<Uuid>,
    ) {
        self.emit_apply_failed(thread_id, change_id, error, actor, batch_id)
            .await;
    }

    async fn start_merge_and_get_prompt(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        files: Vec<String>,
        target_branch: &str,
        body_intro: Option<&str>,
        description: Option<&str>,
        batch_id: Option<Uuid>,
    ) -> String {
        self.start_merge_and_get_prompt(
            thread_id,
            change_id,
            files,
            target_branch,
            body_intro,
            description,
            batch_id,
        )
        .await
    }

    async fn apply_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<ApplyResult, BoxError> {
        let this = self.service_arc();
        this.apply_change(change_id, actor).await
    }

    async fn apply_change_for_batch(
        &self,
        batch_id: Uuid,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<ApplyResult, BoxError> {
        let this = self.service_arc();
        this.apply_batch_member(batch_id, change_id, actor)
            .await
            .map_err(Into::into)
    }

    async fn queue_in_landing_lane(
        &self,
        change: Change,
        claim: crate::engine::change_ops::apply_claim::ApplyClaim,
        actor: Option<MessageOrigin>,
        snapshot_sha: String,
    ) -> Result<ApplyResult, BoxError> {
        self.queue_in_landing_lane(change, claim, actor, snapshot_sha)
            .await
    }

    async fn retry_queued_in_landing_lane(
        &self,
        change: Change,
        claim: crate::engine::change_ops::apply_claim::ApplyClaim,
        actor: Option<MessageOrigin>,
        snapshot_sha: String,
    ) -> Result<ApplyResult, BoxError> {
        self.retry_queued_change_in_landing_lane(change, claim, actor, snapshot_sha)
            .await
    }

    async fn bounded_fix_refusal_for_resolution(
        &self,
        repo_root: &Path,
        worktree_path: &Path,
        branch_name: &str,
        log_label: &str,
    ) -> Option<String> {
        self.bounded_fix_refusal_for_resolution(repo_root, worktree_path, branch_name, log_label)
            .await
    }

    async fn bounded_plan_candidate(
        &self,
        repo_root: &Path,
        branch_name: &str,
        file_bound: Option<&[String]>,
        dirty: Result<Vec<String>, String>,
    ) -> (Option<Vec<String>>, Option<String>) {
        self.bounded_plan_candidate(repo_root, branch_name, file_bound, dirty)
            .await
    }

    async fn landing_files(&self, repo_root: &Path, branch_name: &str) -> Option<Vec<String>> {
        self.landing_files(repo_root, branch_name).await
    }

    async fn plan_floor(
        &self,
        kind: &ApplyKindContext,
        repo_root: &Path,
        branch_name: &str,
    ) -> (PlanFloor, PlanMarkerSnapshot) {
        self.plan_floor(kind, repo_root, branch_name).await
    }

    async fn observe_apply_plan(
        &self,
        thread_id: Uuid,
        kind: CodingAgentKind,
        marker: &PlanMarkerSnapshot,
        landing: Option<&[String]>,
        refused: bool,
    ) {
        self.observe_apply_plan(thread_id, kind, marker, landing, refused)
            .await;
    }

    async fn is_external_repo_thread(&self, thread_id: Uuid) -> Result<bool, sqlx::Error> {
        self.is_external_repo_thread(thread_id).await
    }

    async fn discard_open_changes_for_thread(&self, thread_id: Uuid, actor: Option<MessageOrigin>) {
        self.discard_open_changes_for_thread(thread_id, actor).await;
    }

    async fn discard_orphaned_pending_siblings(
        &self,
        thread_id: Uuid,
        applied_change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        self.discard_orphaned_pending_siblings(thread_id, applied_change_id, actor)
            .await;
    }

    async fn discard_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        self.discard_change(change_id, actor).await
    }

    async fn revert_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<String, BoxError> {
        self.revert_change(change_id, actor).await
    }

    async fn set_aside_change(
        &self,
        change_id: Uuid,
        hold_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        self.set_aside_change(change_id, hold_id, actor).await
    }

    async fn bring_back_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        self.bring_back_change(change_id, actor).await
    }

    async fn propose_turn_work(
        &self,
        input: ProposeChangeInput<'_>,
        finished: bool,
        reentry: HoldReentry,
    ) -> Result<ProposeOutcome, BoxError> {
        self.propose_turn_work(input, finished, reentry).await
    }

    async fn propose_change(
        &self,
        input: ProposeChangeInput<'_>,
        reentry: HoldReentry,
    ) -> Result<ProposeOutcome, BoxError> {
        self.propose_change(input, reentry).await
    }

    async fn branch_has_open_change(&self, branch_name: &str) -> bool {
        self.branch_has_open_change(branch_name).await
    }

    async fn reconcile_emptied_pending_change(
        &self,
        thread_id: Uuid,
        repo_root: &Path,
        branch_name: &str,
    ) {
        self.reconcile_emptied_pending_change(thread_id, repo_root, branch_name)
            .await;
    }

    async fn request_hardening_in_session(
        &self,
        thread_id: Uuid,
        msg_tx: &mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<oneshot::Receiver<InputAnswered>, BoxError> {
        self.request_hardening_in_session(thread_id, msg_tx).await
    }

    async fn harden_held_work(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        self.harden_held_work(thread_id, actor).await
    }

    async fn nudge_held_proposal_in_session(
        &self,
        thread_id: Uuid,
        hold: ProposalHold,
        msg_tx: &mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<(), BoxError> {
        self.nudge_held_proposal_in_session(thread_id, hold, msg_tx)
            .await
    }

    async fn apply_all_batch_snapshot(&self) -> Option<ApplyAllBatchSnapshot> {
        self.state.apply_all_batches.lock().await.snapshot()
    }

    async fn run_apply_all(
        &self,
        actor: Option<MessageOrigin>,
        keep_going: bool,
    ) -> Result<ApplyAllOutcome, sqlx::Error> {
        let this = self.service_arc();
        this.run_apply_all(actor, keep_going).await
    }

    async fn cancel_apply_all_batches(&self, actor: Option<MessageOrigin>) -> usize {
        self.cancel_apply_all_batches(actor).await
    }

    fn armed_standing_apply_threads(&self) -> Vec<Uuid> {
        self.armed_standing_apply_threads()
    }

    async fn arm_standing_apply(&self, arm: StandingApply) -> Result<(), BoxError> {
        let this = self.service_arc();
        this.arm_standing_apply(arm).await
    }

    async fn drop_standing_apply(
        &self,
        thread_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, sqlx::Error> {
        self.drop_standing_apply(thread_id, reason, actor).await
    }

    async fn drop_standing_applies(
        &self,
        scope: DisarmScope,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<usize, sqlx::Error> {
        self.drop_standing_applies(scope, reason, actor).await
    }

    fn landing_lane_snapshot(&self) -> LaneSnapshot {
        self.landing_lane_snapshot()
    }

    fn report_lane_run_started(&self, batch_id: Uuid, thread_id: Uuid) {
        self.report_lane_run_started(batch_id, thread_id);
    }

    fn report_lane_thread_end(&self, batch_id: Uuid, thread_id: Uuid, end: LaneThreadEnd) {
        self.report_lane_thread_end(batch_id, thread_id, end);
    }

    async fn cancel_lane_batch(
        &self,
        batch_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        self.cancel_lane_batch(batch_id, actor).await
    }

    async fn remove_from_landing_lane(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<Result<(), LaneRemoval>, String> {
        self.remove_from_landing_lane(change_id, actor).await
    }

    fn notify_origin_answered(&self) {
        self.notify_origin_answered();
    }

    async fn lane_duty_for_run(
        &self,
        repo_root: &Path,
        thread_id: Uuid,
        request_event_id: Uuid,
    ) -> Result<Option<LaneDuty>, BoxError> {
        crate::engine::landing_lane::lane_duty_for_run(
            self.pool(),
            self.workspace_path(),
            repo_root,
            thread_id,
            request_event_id,
        )
        .await
    }

    async fn ensure_lane_worktree(&self, duty: &LaneDuty, repo_root: &Path) -> Result<(), String> {
        crate::engine::landing_lane::ensure_lane_worktree(
            duty,
            repo_root,
            self.workspace_path(),
            self.pool(),
        )
        .await
    }

    async fn landing_setting(
        &self,
    ) -> Result<crate::engine::thread_events::landing_lane::LandingSetting, String> {
        self.landing_setting().await
    }

    async fn landing_order(&self) -> LandingOrder {
        crate::landing_gateway::landing_order().await
    }

    async fn settle_source_main(&self) {
        if self.origin_isolated {
            return;
        }
        if let Some(engine) = self.engine.upgrade() {
            let root = engine.repo_root();
            lucidos_core::ports::git::with_git_workspace(
                root,
                self.pool(),
                settle_source_main(root),
            )
            .await;
        }
    }

    fn origin_guide(
        &self,
        main: &str,
        address: &str,
    ) -> Option<lucidos_core::engine::boot_types::OriginGuide> {
        crate::engine::source_trust::origin_access::guide(
            self.engine.upgrade()?.repo_root(),
            self.pool(),
            main,
            address,
        )
    }

    async fn save_origin_access(
        &self,
        address: &str,
        value: &str,
        actor: MessageOrigin,
    ) -> Result<bool, String> {
        let engine = self.engine.upgrade().ok_or("Lucidos is shutting down")?;
        crate::engine::source_trust::origin_access::save(
            engine.repo_root(),
            self.pool(),
            &engine.event_bus,
            address,
            value,
            Some(actor),
        )
        .await
    }

    async fn confirm_source_main(&self, commit: &str) -> Result<(), String> {
        let engine = self.engine.upgrade().ok_or("Lucidos is shutting down")?;
        let root = engine.repo_root();
        lucidos_core::ports::git::with_git_workspace(
            root,
            self.pool(),
            confirm_source_main(root, commit),
        )
        .await
    }

    fn landing_setting_gate(&self) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.state.landing_setting_gate)
    }

    async fn apply_estimates(
        &self,
    ) -> sqlx::Result<crate::engine::thread_events::apply::ApplyEstimates> {
        self.apply_estimates.current(self.pool()).await
    }

    async fn reviewed_heads(
        &self,
        repo_root: &Path,
        branch_name: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        crate::engine::reviewed_heads::reviewed_heads(self.pool(), repo_root, branch_name).await
    }

    async fn review_coverage(
        &self,
        repo_root: &Path,
        branch_name: &str,
        head: &str,
        cycle: Option<&str>,
        fast_fork: Option<&str>,
    ) -> ReviewCoverage {
        let certified = match self.reviewed_heads(repo_root, branch_name).await {
            Ok(heads) => heads,
            Err(e) => {
                crate::log_legacy!("[ReviewCoverage] reviewed heads: {e}");
                return ReviewCoverage::unknown(head, "Could not read certified heads");
            }
        };
        crate::engine::review_coverage::review_coverage(
            self.pool(),
            repo_root,
            branch_name,
            head,
            cycle,
            &certified,
            fast_fork,
        )
        .await
    }

    async fn send_approved_plan_reentry(
        &self,
        thread_id: Uuid,
        msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<(), BoxError> {
        use crate::engine::approved_plan::APPROVED_PLAN_REENTRY_TEXT;
        use crate::engine::event_bus::BusEvent;
        use crate::engine::thread_events::{
            ActorMode, EngineReason, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
        };
        let origin = MessageOrigin::engine(EngineReason::ApprovedPlanUnstarted);
        let anchor = self
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::PromptInjected {
                    text: APPROVED_PLAN_REENTRY_TEXT.to_string(),
                    mode: ActorMode::Engine,
                    origin: Some(origin.clone()),
                    injected_message_id: None,
                    delivered_event_id: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    actor: Some(origin),
                    ..EventMeta::NONE
                },
            })
            .await?;
        msg_tx
            .send(crate::engine::AgentUserInput {
                text: APPROVED_PLAN_REENTRY_TEXT.to_string(),
                images: None,
                origin_event_id: anchor.map(|a| a.event_id),
                kind: crate::engine::AgentInputKind::ReentryFromEngine,
                completion: None,
            })
            .map_err(|_| "Session channel closed".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_machine_made_workspaces_have_main_check_coverage_for_catch_up() {
        crate::test_support::run_on_engine_runtime(
            "service::tests::only_machine_made_workspaces_have_main_check_coverage_for_catch_up",
            || async {
                let (pool, db) = crate::test_support::setup_test_db().await;
                let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
                let mut service = Arc::into_inner(LandingServiceImpl::new(&engine)).unwrap();
                pool.close().await;
                service.pool.close().await;
                service.machine_made_workspace = false;
                assert!(!service.main_check_covers_landing());
                service.machine_made_workspace = true;
                assert!(service.main_check_covers_landing());
                drop((service, engine));
                crate::test_support::teardown_test_db(&db).await;
            },
        );
    }

    #[test]
    fn a_registered_service_answers_the_landing_order() {
        crate::test_support::run_on_engine_runtime(
            "service::tests::a_registered_service_answers_the_landing_order",
            || async {
                let (_pool, db) = crate::test_support::setup_test_db().await;
                let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
                LandingServiceImpl::register(&engine);
                assert_eq!(engine.landing_order().await, LandingOrder::LocalFirst);
            },
        );
    }
}
