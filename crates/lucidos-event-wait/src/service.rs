use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::engine::bash_background::BackgroundBashRegistry;
use crate::engine::cc_question_wait::QuestionWaitRegistry;
use crate::engine::event_bus::EventBus;
use crate::engine::event_wait::{
    KeepAliveBeats, LiveWaits, ReEstimates, RememberedRequests, WaitDurationsCache,
};
use crate::engine::ports::event_wait::{
    AnswerPayload, AnswerResult, AwaitEventOutcome, BoxError, CancelEventWaitOutcome,
    CancelWaitOutcome, CapacityPolicy, CardMessage, CompletionRecord, EventWaitPort, EventWaitView,
    ExecutableEntry, KeepAliveSwitch, LiveWait, OutputSnapshot, OwnerTurn, PendingCardPage,
    PendingWake, QuestionAsker, QuestionWalkError, QuestionWalkOutcome, RunningTaskHandle,
    StoppedTask, SubmitOutcome, TaskCommand, TaskProgress, TaskSpec, ThreadQueueRequest,
    ThreadQueueSnapshot, UnreadResult, UserQueueEntry, UserSlotGuard, WaitReentry,
    WaitReentryRequest,
};
use crate::engine::thread_events::{
    AnswerKind, CacheKeepAliveStatus, EventMeta, EventWaitCancelCause, MessageOrigin,
};
use crate::engine::thread_queue::ThreadQueue;
use crate::engine::{InputPosition, LucidosEngine};
use crate::llm::prefill::PrefillPair;
use crate::runtime::agent_sandbox::Sandbox;

pub struct EventWaitState {
    pub live_waits: Arc<LiveWaits>,
    pub(crate) wait_reentry_tx: mpsc::UnboundedSender<WaitReentryRequest>,
    pub(crate) wait_reentry_rx: Mutex<Option<mpsc::UnboundedReceiver<WaitReentryRequest>>>,
    pub(crate) keep_alive_beats: KeepAliveBeats,
    pub(crate) keep_alive_durations: Arc<WaitDurationsCache>,
    pub(crate) keep_alive_re_estimates: ReEstimates,
    pub remembered_requests: Arc<RememberedRequests>,
    pub(crate) keep_alive_status_writes: tokio::sync::Mutex<()>,
    pub thread_queue: Arc<ThreadQueue>,
    pub bash_background: BackgroundBashRegistry,
    pub question_wait_registry: QuestionWaitRegistry,
}

pub struct EventWaitServiceImpl {
    engine: Weak<LucidosEngine>,
    self_arc: OnceLock<Weak<Self>>,
    pub pool: sqlx::PgPool,
    pub event_bus: EventBus,
    pub state: EventWaitState,
}

impl EventWaitServiceImpl {
    pub async fn new(engine: &Arc<LucidosEngine>) -> Arc<Self> {
        let capacity_policy = ThreadQueue::load_policy(engine.pool()).await;
        Self::new_with_policy(engine, capacity_policy)
    }

    pub fn new_with_policy(
        engine: &Arc<LucidosEngine>,
        capacity_policy: CapacityPolicy,
    ) -> Arc<Self> {
        let (wait_reentry_tx, wait_reentry_rx) = mpsc::unbounded_channel();
        let thread_queue = Arc::new(ThreadQueue::new(
            engine.pool().clone(),
            engine.event_bus.clone(),
            engine.trigger_configs.clone(),
            engine.workspace_path().to_path_buf(),
            engine.trigger_write_lock_arc(),
            capacity_policy,
            engine.shutting_down_flag().clone(),
        ));
        let service = Arc::new(Self {
            engine: Arc::downgrade(engine),
            self_arc: OnceLock::new(),
            pool: engine.pool().clone(),
            event_bus: engine.event_bus.clone(),
            state: EventWaitState {
                live_waits: Arc::new(LiveWaits::new()),
                wait_reentry_tx,
                wait_reentry_rx: Mutex::new(Some(wait_reentry_rx)),
                keep_alive_beats: Default::default(),
                keep_alive_durations: Default::default(),
                keep_alive_re_estimates: Default::default(),
                remembered_requests: Default::default(),
                keep_alive_status_writes: Default::default(),
                thread_queue,
                bash_background: BackgroundBashRegistry::new(),
                question_wait_registry: QuestionWaitRegistry::new(),
            },
        });
        let _ = service.self_arc.set(Arc::downgrade(&service));
        service.state.thread_queue.attach_service(&service);
        service
    }

    pub async fn register(engine: &Arc<LucidosEngine>) -> Arc<Self> {
        let service = Self::new(engine).await;
        engine.register_event_wait_service(service.clone());
        service
    }

    pub fn register_with_policy(
        engine: &Arc<LucidosEngine>,
        capacity_policy: CapacityPolicy,
    ) -> Arc<Self> {
        let service = Self::new_with_policy(engine, capacity_policy);
        engine.register_event_wait_service(service.clone());
        service
    }

    pub fn engine(&self) -> Arc<LucidosEngine> {
        self.engine
            .upgrade()
            .expect("LucidosEngine dropped while EventWaitServiceImpl is alive")
    }

    pub fn try_engine(&self) -> Option<Arc<LucidosEngine>> {
        self.engine.upgrade()
    }

    pub fn self_arc(&self) -> Option<Arc<Self>> {
        self.self_arc.get().and_then(Weak::upgrade)
    }

    pub fn service_arc(&self) -> Arc<Self> {
        self.self_arc()
            .expect("EventWaitServiceImpl self_arc missing")
    }

    pub fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }

    pub fn workspace_path(&self) -> std::path::PathBuf {
        self.engine().workspace_path().to_path_buf()
    }

    pub fn is_shutting_down(&self) -> bool {
        self.try_engine()
            .map(|e| e.is_shutting_down())
            .unwrap_or(true)
    }

    pub(crate) fn take_wait_reentry_rx(
        &self,
    ) -> Option<mpsc::UnboundedReceiver<WaitReentryRequest>> {
        self.state
            .wait_reentry_rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn live_waits(&self) -> &Arc<LiveWaits> {
        &self.state.live_waits
    }

    pub fn thread_queue(&self) -> &Arc<ThreadQueue> {
        &self.state.thread_queue
    }

    pub fn bash_background(&self) -> &BackgroundBashRegistry {
        &self.state.bash_background
    }

    pub fn question_wait_registry(&self) -> &QuestionWaitRegistry {
        &self.state.question_wait_registry
    }

    pub fn remembered_requests(&self) -> &Arc<RememberedRequests> {
        &self.state.remembered_requests
    }

    pub fn with_workspace_path<R>(&self, f: impl FnOnce(&Path) -> R) -> R {
        let engine = self.engine();
        f(engine.workspace_path())
    }
}

#[async_trait]
impl EventWaitPort for EventWaitServiceImpl {
    // --- QuestionWaitRegistry ---
    async fn question_wait_register(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
    ) -> broadcast::Receiver<AnswerPayload> {
        self.state
            .question_wait_registry
            .register(thread_id, tool_use_id)
            .await
    }

    async fn question_wait_notify(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
        payload: AnswerPayload,
    ) -> bool {
        self.state
            .question_wait_registry
            .notify(thread_id, tool_use_id, payload)
            .await
    }

    async fn question_wait_has_waiter(&self, thread_id: Uuid, tool_use_id: &str) -> bool {
        self.state
            .question_wait_registry
            .has_waiter(thread_id, tool_use_id)
            .await
    }

    async fn question_wait_forget(&self, thread_id: Uuid, tool_use_id: &str) {
        self.state
            .question_wait_registry
            .forget(thread_id, tool_use_id)
            .await;
    }

    // --- BackgroundBashRegistry ---
    async fn bash_spawn_task_with_extra_secrets(
        &self,
        sandbox: &Sandbox,
        task_cmd: TaskCommand<'_>,
        thread_id: Option<Uuid>,
        spec: TaskSpec<'_>,
        extra_secrets: Vec<String>,
    ) -> Result<(String, oneshot::Receiver<()>), BoxError> {
        self.state
            .bash_background
            .spawn_task_with_extra_secrets(sandbox, task_cmd, thread_id, spec, extra_secrets)
            .await
    }

    async fn bash_read_output_in_memory_wait(
        &self,
        task_id: &str,
        wait: Duration,
    ) -> Option<OutputSnapshot> {
        self.state
            .bash_background
            .read_output_in_memory_wait(task_id, wait)
            .await
    }

    async fn bash_kill(&self, task_id: &str) -> bool {
        self.state.bash_background.kill(task_id).await
    }

    async fn bash_has_running_for_thread(&self, thread_id: Uuid) -> bool {
        self.state
            .bash_background
            .has_running_for_thread(thread_id)
            .await
    }

    async fn bash_running_for_thread(&self, thread_id: Uuid) -> Vec<RunningTaskHandle> {
        self.state
            .bash_background
            .running_for_thread(thread_id)
            .await
    }

    async fn bash_progress_for_thread(&self, thread_id: Uuid) -> Vec<TaskProgress> {
        self.state
            .bash_background
            .progress_for_thread(thread_id)
            .await
    }

    async fn bash_is_running(&self, task_id: &str) -> bool {
        self.state.bash_background.is_running(task_id).await
    }

    async fn bash_spawned_by(&self, task_id: &str, thread_id: Uuid) -> Option<bool> {
        self.state
            .bash_background
            .spawned_by(task_id, thread_id)
            .await
    }

    async fn bash_kill_for_thread(&self, thread_id: Uuid) -> usize {
        self.state.bash_background.kill_for_thread(thread_id).await
    }

    fn bash_unread_results_for_thread(&self, thread_id: Uuid) -> Vec<UnreadResult> {
        self.state
            .bash_background
            .unread_results_for_thread(thread_id)
    }

    fn bash_mark_result_read(&self, reader: Uuid, task_id: &str) {
        self.state.bash_background.mark_result_read(reader, task_id);
    }

    async fn bash_completion_record(&self, task_id: &str) -> Option<CompletionRecord> {
        self.state.bash_background.completion_record(task_id).await
    }

    async fn bash_release_completion_claim(&self, task_id: &str) {
        self.state
            .bash_background
            .release_completion_claim(task_id)
            .await;
    }

    async fn bash_wait_until_finished(&self, task_id: &str, wait: Duration) -> bool {
        self.state
            .bash_background
            .wait_until_finished(task_id, wait)
            .await
    }

    // --- ThreadQueue ---
    async fn queue_policy(&self) -> CapacityPolicy {
        self.state.thread_queue.policy().await
    }

    async fn queue_set_policy(
        &self,
        policy: CapacityPolicy,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        self.state.thread_queue.set_policy(policy, actor).await
    }

    fn queue_begin_boot_recovery(&self) {
        self.state.thread_queue.begin_boot_recovery();
    }

    async fn queue_submit(
        &self,
        request: ThreadQueueRequest,
        actor: Option<MessageOrigin>,
    ) -> SubmitOutcome {
        self.state.thread_queue.submit(request, actor).await
    }

    async fn queue_submit_boot_retry(
        &self,
        request: ThreadQueueRequest,
    ) -> Result<Option<Uuid>, BoxError> {
        self.state.thread_queue.submit_boot_retry(request).await
    }

    async fn queue_drain(&self) {
        self.state.thread_queue.drain().await;
    }

    async fn queue_run_now(
        &self,
        entry_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        self.state.thread_queue.run_now(entry_id, actor).await
    }

    fn queue_withhold(&self, entry_ids: &[Uuid]) -> crate::engine::thread_queue::WithheldEntries {
        self.state.thread_queue.withhold(entry_ids)
    }

    async fn queue_drop_entry(
        &self,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        self.state
            .thread_queue
            .drop_entry(entry_id, reason, actor)
            .await
    }

    async fn queue_complete(&self, entry_id: Uuid) {
        self.state.thread_queue.complete(entry_id).await;
    }

    async fn queue_record_entry_thread(&self, entry_id: Uuid, thread_id: Uuid) {
        self.state
            .thread_queue
            .record_entry_thread(entry_id, thread_id)
            .await;
    }

    async fn queue_acquire_user_slot(&self, thread_id: Uuid, summary: String) -> UserSlotGuard {
        self.state
            .thread_queue
            .acquire_user_slot(thread_id, summary)
            .await
    }

    async fn queue_user_entries(&self) -> Vec<UserQueueEntry> {
        self.state.thread_queue.user_entries().await
    }

    async fn queue_snapshot(&self) -> Result<ThreadQueueSnapshot, sqlx::Error> {
        self.state.thread_queue.snapshot().await
    }

    fn queue_spawn_drain_hint_subscriber(&self) {
        self.state.thread_queue.spawn_drain_hint_subscriber();
    }

    async fn queue_recover_persisted_entries(&self) {
        self.state.thread_queue.recover_persisted_entries().await;
    }

    fn queue_start_draining(&self) {
        self.state.thread_queue.start_draining();
    }

    async fn execute_thread_queue_entry(&self, entry: ExecutableEntry) -> Result<(), BoxError> {
        self.service_arc().execute_thread_queue_entry(entry).await
    }

    // --- LiveWaits & RememberedRequests ---
    async fn live_waits_insert(&self, wait: LiveWait) {
        self.state.live_waits.insert(wait).await;
    }

    async fn live_waits_take(&self, wait_id: Uuid) -> Option<LiveWait> {
        self.state.live_waits.take(wait_id).await
    }

    async fn live_waits_take_on_thread(&self, thread_id: Uuid, wait_id: Uuid) -> Option<LiveWait> {
        self.state
            .live_waits
            .take_on_thread(thread_id, wait_id)
            .await
    }

    async fn live_waits_for_thread(&self, thread_id: Uuid) -> Vec<LiveWait> {
        self.state.live_waits.for_thread(thread_id).await
    }

    async fn live_waits_snapshot(&self) -> Vec<LiveWait> {
        self.state.live_waits.snapshot().await
    }

    async fn live_waits_is_empty(&self) -> bool {
        self.state.live_waits.is_empty().await
    }

    fn remembered_requests_remember(
        &self,
        thread_id: Uuid,
        pair: Option<PrefillPair>,
        now: Instant,
    ) {
        self.state
            .remembered_requests
            .remember(thread_id, pair, now);
    }

    // --- EventWait service operations ---
    fn start_event_wait_dispatcher(&self) {
        self.service_arc().start_event_wait_dispatcher();
    }

    fn start_wait_reentry_consumer(&self) {
        self.service_arc().start_wait_reentry_consumer();
    }

    async fn run_wait_reentry(&self, thread_id: Uuid, reentry: WaitReentry, is_coding_agent: bool) {
        self.service_arc()
            .run_wait_reentry(thread_id, reentry, is_coding_agent)
            .await;
    }

    async fn rebuild_event_waits(&self) -> usize {
        self.rebuild_event_waits().await
    }

    async fn refire_unresolved_wait_reentries(&self) -> usize {
        self.refire_unresolved_wait_reentries().await
    }

    async fn cancel_event_wait(
        &self,
        thread_id: Uuid,
        wait_id: Uuid,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> CancelWaitOutcome {
        self.cancel_event_wait(thread_id, wait_id, cause, actor)
            .await
    }

    async fn cancel_event_waits_for_thread(
        &self,
        thread_id: Uuid,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> usize {
        self.cancel_event_waits_for_thread(thread_id, cause, actor)
            .await
    }

    async fn drop_waits_for_thread(&self, thread_id: Uuid) -> usize {
        self.drop_waits_for_thread(thread_id).await
    }

    async fn cancel_event_waits_watching(
        &self,
        thread_id: Uuid,
        event_type: &str,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> usize {
        self.cancel_event_waits_watching(thread_id, event_type, cause, actor)
            .await
    }

    async fn list_event_waits_for_thread(&self, thread_id: Uuid) -> Vec<EventWaitView> {
        self.list_event_waits_for_thread(thread_id).await
    }

    async fn list_event_waits_text(&self, thread_id: Uuid) -> String {
        self.list_event_waits_text(thread_id).await
    }

    async fn list_event_waits_tool(&self, thread_id: Uuid, args: &Value) -> Result<String, String> {
        self.list_event_waits_tool(thread_id, args).await
    }

    async fn cancel_event_waits_for_agent(
        &self,
        thread_id: Uuid,
        wait_id: Option<Uuid>,
        on: Option<&str>,
        all: bool,
    ) -> CancelEventWaitOutcome {
        self.cancel_event_waits_for_agent(thread_id, wait_id, on, all)
            .await
    }

    async fn register_event_wait(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
        args: &Value,
    ) -> AwaitEventOutcome {
        self.register_event_wait(thread_id, tool_use_id, args).await
    }

    async fn pending_event_wait_cards(
        &self,
        thread_id: Uuid,
        wait_id: Uuid,
        after: i64,
    ) -> Result<Option<PendingCardPage>, sqlx::Error> {
        self.pending_event_wait_cards(thread_id, wait_id, after)
            .await
    }

    async fn pending_wake(&self, thread_id: Uuid) -> Option<PendingWake> {
        self.pending_wake(thread_id).await
    }

    async fn arm_wait_for_running_background_tasks(
        &self,
        thread_id: Uuid,
        turn: OwnerTurn,
    ) -> Vec<String> {
        self.arm_wait_for_running_background_tasks(thread_id, turn)
            .await
    }

    async fn stop_background_task_as(&self, issuer: Uuid, task_id: &str) -> Option<StoppedTask> {
        self.stop_background_task_as(issuer, task_id).await
    }

    async fn stop_background_tasks_of(&self, thread_id: Uuid) -> Vec<StoppedTask> {
        self.stop_background_tasks_of(thread_id).await
    }

    async fn settle_abandoned_background_tasks(
        &self,
        boot_stages: &mut lucidos_engine::boot_report::BootStageTimer,
    ) -> usize {
        self.settle_abandoned_background_tasks(boot_stages).await
    }

    async fn settle_running_background_tasks_at_teardown(&self) -> usize {
        self.settle_running_background_tasks_at_teardown().await
    }

    async fn switch_cache_keep_alive(
        &self,
        thread_id: Uuid,
        switch: KeepAliveSwitch,
        meta: EventMeta,
    ) -> Result<(), BoxError> {
        self.switch_cache_keep_alive(thread_id, switch, meta).await
    }

    async fn warm_line_keep_alive(
        &self,
        thread_id: Uuid,
    ) -> Result<CacheKeepAliveStatus, sqlx::Error> {
        self.warm_line_keep_alive(thread_id).await
    }

    // --- Agent questions ---
    async fn walk_question_batch(
        &self,
        thread_id: Uuid,
        outer_tool_use_id: &str,
        questions: &Value,
        message: Option<CardMessage<'_>>,
        asker: QuestionAsker,
    ) -> Result<QuestionWalkOutcome, QuestionWalkError> {
        self.walk_question_batch(thread_id, outer_tool_use_id, questions, message, asker)
            .await
    }

    async fn resolve_pending_question_as_canceled(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> bool {
        crate::engine::agent_question::resolve_pending_question_as_canceled_svc(
            &self.service_arc(),
            thread_id,
            actor,
        )
        .await
    }

    async fn resolve_pending_question_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> bool {
        crate::engine::agent_question::resolve_pending_question_as_superseded_svc(
            &self.service_arc(),
            thread_id,
            actor,
        )
        .await
    }

    async fn emit_superseding_follow_up(
        &self,
        thread_id: Uuid,
        event: crate::engine::thread_events::ThreadEvent,
        meta: EventMeta,
    ) -> Result<Option<crate::engine::event_bus::EmitResult>, BoxError> {
        crate::engine::agent_question::emit_superseding_follow_up_svc(
            &self.service_arc(),
            thread_id,
            event,
            meta,
        )
        .await
    }

    async fn answer_pending_question_placed(
        &self,
        thread_id: Uuid,
        tool_use_id: String,
        answer: AnswerKind,
        actor: Option<MessageOrigin>,
        event_id: Option<Uuid>,
        placement: Option<(Option<InputPosition>, Option<i64>)>,
        picked_by: crate::engine::permission::PickedBy,
    ) -> AnswerResult {
        crate::engine::agent_question::answer_pending_question_placed_svc(
            &self.service_arc(),
            thread_id,
            tool_use_id,
            answer,
            actor,
            event_id,
            placement,
            picked_by,
        )
        .await
    }
}
