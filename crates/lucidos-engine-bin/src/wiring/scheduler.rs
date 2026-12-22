//! Root registration wiring for `lucidos-scheduler` (Wave C).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use lucidos_engine::core::plugin_marketplaces::InstalledPluginSummary;
use lucidos_engine::core::snapshot::ArchiveJobSlot;
use lucidos_engine::engine::agent_question::AnswerResult;
use lucidos_engine::engine::event_bus::EventBus;
use lucidos_engine::engine::resume_anchor::ContinueChatOutcome;
use lucidos_engine::engine::thread_events::{
    AnswerKind, EventChannel, MessageOrigin, RetryOf, TriggerInvocation,
};
use lucidos_engine::engine::thread_queue::{ThreadQueue, ThreadQueueRequest};
use lucidos_engine::engine::thread_users::Audience;
use lucidos_engine::engine::types::SharedEngine;
use lucidos_engine::scheduler::notifications::Tap;
use lucidos_engine::triggers::continue_key::FireTarget;
use lucidos_engine::triggers::{TriggerConfig, TriggerGroupProjection};
use lucidos_scheduler::ports::scheduler::{
    QueueSubmitOutcome, SchedulerHost, SchedulerQueueBridge, TriggerPermissionBridge,
    TriggerProcessOutput, TriggerRunGrants, TriggerScriptRun,
};
use lucidos_scheduler::scheduler::SchedulerServiceImpl;
use lucidos_scheduler::SharedHost;
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;

pub struct EngineSchedulerQueueBridge {
    queue: ThreadQueue,
}

impl EngineSchedulerQueueBridge {
    pub fn from_handle(queue: ThreadQueue) -> Self {
        Self { queue }
    }
}

#[lucidos_scheduler::async_trait::async_trait]
impl SchedulerQueueBridge for EngineSchedulerQueueBridge {
    async fn submit(
        &self,
        request: ThreadQueueRequest,
        actor: Option<MessageOrigin>,
    ) -> QueueSubmitOutcome {
        let outcome = self.queue.submit(request, actor).await;
        QueueSubmitOutcome {
            entry_id: outcome.entry_id,
            admitted: outcome.admitted,
            position: outcome.position,
            coalesced: outcome.coalesced,
            completion: outcome.completion,
        }
    }

    async fn submit_boot_retry(
        &self,
        request: ThreadQueueRequest,
    ) -> Result<Option<Uuid>, Box<dyn std::error::Error + Send + Sync>> {
        self.queue.submit_boot_retry(request).await
    }

    async fn drop_entry(
        &self,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        self.queue.drop_entry(entry_id, reason, actor).await
    }

    async fn drain(&self) {
        self.queue.drain().await;
    }

    async fn max_event_trigger_depth(&self) -> u32 {
        self.queue.policy().await.max_event_trigger_depth
    }

    async fn record_entry_thread(&self, entry_id: Uuid, thread_id: Uuid) {
        self.queue.record_entry_thread(entry_id, thread_id).await;
    }
}

pub struct EngineSchedulerHost {
    engine: SharedEngine,
    queue_bridge: EngineSchedulerQueueBridge,
}

impl EngineSchedulerHost {
    pub fn new(engine: SharedEngine) -> Self {
        let queue_bridge = EngineSchedulerQueueBridge::from_handle(engine.thread_queue.clone());
        Self {
            engine,
            queue_bridge,
        }
    }
}

#[lucidos_scheduler::async_trait::async_trait]
impl SchedulerHost for EngineSchedulerHost {
    fn pool(&self) -> &PgPool {
        self.engine.pool()
    }

    fn event_bus(&self) -> &EventBus {
        &self.engine.event_bus
    }

    fn workspace_path(&self) -> &Path {
        self.engine.workspace_path()
    }

    fn trigger_configs(&self) -> &Arc<RwLock<HashMap<String, TriggerConfig>>> {
        &self.engine.trigger_configs
    }

    fn trigger_groups(&self) -> &Arc<RwLock<TriggerGroupProjection>> {
        &self.engine.trigger_groups
    }

    fn trigger_write_lock(&self) -> &tokio::sync::Mutex<()> {
        self.engine.trigger_write_lock()
    }

    fn trigger_group_write_lock(&self) -> &tokio::sync::Mutex<()> {
        self.engine.trigger_group_write_lock()
    }

    fn archive_job_slot(&self) -> &ArchiveJobSlot {
        &self.engine.archive_job_slot
    }

    fn is_shutting_down(&self) -> bool {
        self.engine.is_shutting_down()
    }

    fn mark_shutting_down(&self) {
        self.engine.mark_shutting_down();
    }

    fn sse_connection_count(&self) -> usize {
        self.engine.sse_connections.count()
    }

    fn permission_bridge(&self) -> &dyn TriggerPermissionBridge {
        self.engine.permission_bridge()
    }

    fn queue_bridge(&self) -> &dyn SchedulerQueueBridge {
        &self.queue_bridge
    }

    fn plain_text_body(&self, markdown: &str) -> String {
        lucidos_engine::engine::notification_plain_text::plain_text_body(markdown)
    }

    fn awaits_owner(&self, error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
        lucidos_engine::scheduler::user_tasks::run_awaits_owner(error)
    }

    fn running_release(&self) -> Result<semver::Version, String> {
        lucidos_engine::engine::release_notices::running_release()
    }

    fn gate_escalation_cron(&self) -> &'static str {
        lucidos_engine::engine::thread_users::GATE_ESCALATION_CRON
    }

    fn presence_expect(&self, notification_id: Uuid, expected_pongs: usize) -> Arc<Notify> {
        self.engine
            .presence_tracker
            .expect(notification_id, expected_pongs)
    }

    fn presence_decide(&self, notification_id: Uuid) -> bool {
        self.engine.presence_tracker.decide(notification_id)
    }

    async fn user_timezone(&self) -> String {
        self.engine.user_timezone().await
    }

    async fn escalate_overdue_gates(&self) {
        lucidos_engine::engine::thread_users::escalate_overdue_gates(&self.engine).await;
    }

    async fn recheck_parked_commands(&self) {
        if let Some(guard) = self.engine.guard_service() {
            guard.recheck_parked_commands().await;
        }
    }

    async fn recheck_after_judge_change(&self) {
        if let Some(guard) = self.engine.guard_service() {
            guard.recheck_after_judge_change().await;
        }
    }

    async fn audience_of_notification(
        &self,
        tap: &Tap,
        link_event_id: Option<Uuid>,
    ) -> Result<Audience, sqlx::Error> {
        lucidos_engine::engine::thread_users::audience_of_notification(
            self.engine.pool(),
            tap,
            link_event_id,
            &lucidos_engine::gateway_users::current(),
        )
        .await
    }

    async fn create_notification(
        &self,
        title: &str,
        message: &str,
        app_id: Option<&str>,
        link_thread_id: Option<Uuid>,
        link_event_id: Option<Uuid>,
        tap: Tap,
        actor: Option<MessageOrigin>,
    ) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {
        self.engine
            .create_notification(
                title,
                message,
                app_id,
                link_thread_id,
                link_event_id,
                tap,
                actor,
            )
            .await
    }

    async fn execute_script(
        &self,
        script_path: &str,
        args: &[String],
        extra_env: &[(String, String)],
        trigger_id: Option<&str>,
    ) -> Result<TriggerScriptRun, Box<dyn std::error::Error + Send + Sync>> {
        let run = self
            .engine
            .execute_script(script_path, args, extra_env, trigger_id)
            .await?;
        Ok(TriggerScriptRun {
            output: run.output,
            refused_folder: run.refused_folder,
        })
    }

    async fn installed_plugin_summaries(
        &self,
        pool: &PgPool,
    ) -> Result<Vec<InstalledPluginSummary>, Box<dyn std::error::Error + Send + Sync>> {
        self.engine
            .agent_host()
            .installed_plugin_summaries(&self.engine, pool)
            .await
    }

    async fn continue_chat_resumed(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
        grants: TriggerRunGrants,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let outcome = self
            .engine
            .agent_host()
            .continue_chat(&self.engine, thread_id, actor, grants)
            .await?;
        Ok(matches!(outcome, ContinueChatOutcome::Resumed))
    }

    async fn process_trigger(
        &self,
        trigger_id: &str,
        trigger_name: &str,
        slug: &str,
        prompt: &str,
        invocation: TriggerInvocation,
        go_to_review: bool,
        mcp_servers: Vec<String>,
        model: Option<&str>,
        reasoning_effort: Option<&str>,
        provider: Option<&str>,
        queue_entry_id: Uuid,
        retry_of: Option<RetryOf>,
        target: FireTarget,
        actor_email: Option<String>,
    ) -> Result<TriggerProcessOutput, Box<dyn std::error::Error + Send + Sync>> {
        let result = self
            .engine
            .agent_host()
            .process_trigger(
                &self.engine,
                trigger_id,
                trigger_name,
                slug,
                prompt,
                invocation,
                go_to_review,
                mcp_servers,
                model,
                reasoning_effort,
                provider,
                queue_entry_id,
                retry_of,
                target,
                actor_email,
            )
            .await?;
        Ok(TriggerProcessOutput {
            response: result.response,
            thread_id: result.thread_id,
        })
    }

    async fn lookup_active_question_tool_use_id(&self, thread_id: Uuid) -> Option<String> {
        lucidos_engine::engine::agent_question::lookup_active_question_tool_use_id(
            self.engine.pool(),
            thread_id,
        )
        .await
    }

    async fn answer_pending_question_resumed(
        &self,
        thread_id: Uuid,
        tool_use_id: String,
        answer: AnswerKind,
        origin: Option<MessageOrigin>,
    ) -> Result<(), String> {
        match lucidos_engine::engine::agent_question::answer_pending_question(
            &self.engine,
            thread_id,
            tool_use_id,
            answer,
            origin,
        )
        .await
        {
            AnswerResult::Resumed => Ok(()),
            AnswerResult::Conflict(message) => Err(message),
        }
    }

    async fn ensure_failure_terminator_emitted(
        &self,
        thread_id: Uuid,
        request_event_id: Uuid,
        channel: Option<EventChannel>,
        error: &str,
    ) {
        lucidos_engine::engine::failure_terminator::ensure_failure_terminator_emitted(
            &self.engine.event_bus,
            self.engine.pool(),
            thread_id,
            request_event_id,
            channel,
            error,
        )
        .await;
    }
}

pub fn shared_host(engine: &SharedEngine) -> SharedHost {
    Arc::new(EngineSchedulerHost::new(engine.clone()))
}

pub fn register_scheduler(engine: &SharedEngine) -> SharedHost {
    let host = shared_host(engine);
    engine.register_scheduler_service(SchedulerServiceImpl::new(host.clone()));
    host
}
