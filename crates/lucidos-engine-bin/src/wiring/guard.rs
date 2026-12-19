//! Root registration wiring for `lucidos-guard` (Wave C).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use lucidos_engine::core::agent_sandbox::Sandbox;
use lucidos_engine::engine::agent_question::{answer_pending_question_picked_by, AnswerResult};
use lucidos_engine::engine::event_bus::EventBus;
use lucidos_engine::engine::permission::batch::{BatchItemOutcome, ClassifiedOrigin};
use lucidos_engine::engine::permission::PickedBy;
use lucidos_engine::engine::thread_events::{AnswerKind, MessageOrigin};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::llm::provider::LlmProvider;
use lucidos_engine::llm::ModelRegistry;
use lucidos_engine::scheduler::notifications::Tap;
use lucidos_engine::scheduler::user_tasks::{self, BlockedRunAllow};
use lucidos_engine::triggers::TriggerConfig;
use lucidos_guard::async_trait;
use lucidos_guard::mcp::McpManager;
use lucidos_guard::ports::guard::{
    GuardAnswerResult, GuardHost, GuardToolRegistry, PermissionState, WorkspaceClassifyStop,
};
use lucidos_guard::service::LiveGuardService;
use sqlx::PgPool;
use uuid::Uuid;

pub struct EngineGuardHost {
    engine: Arc<LucidosEngine>,
}

impl EngineGuardHost {
    pub fn new(engine: Arc<LucidosEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl GuardHost for EngineGuardHost {
    fn pool(&self) -> &PgPool {
        self.engine.pool()
    }

    fn event_bus(&self) -> &EventBus {
        &self.engine.event_bus
    }

    fn model_registry(&self) -> &ModelRegistry {
        self.engine.model_registry()
    }

    fn workspace_path(&self) -> &Path {
        self.engine.workspace_path()
    }

    fn current_provider(&self) -> Arc<dyn LlmProvider> {
        self.engine.current_provider()
    }

    fn tool_registry(&self) -> &dyn GuardToolRegistry {
        self.engine.agent_registry()
    }

    fn pending_agent_permission(&self) -> &Arc<Mutex<PermissionState>> {
        &self.engine.pending_agent_permission
    }

    fn pending_command_permission(&self) -> &Arc<Mutex<PermissionState>> {
        &self.engine.pending_command_permission
    }

    fn pending_mcp_permission(&self) -> &Arc<Mutex<PermissionState>> {
        &self.engine.pending_mcp_permission
    }

    fn trigger_configs(&self) -> &Arc<RwLock<HashMap<String, TriggerConfig>>> {
        &self.engine.trigger_configs
    }

    fn trigger_write_lock(&self) -> &tokio::sync::Mutex<()> {
        self.engine.trigger_write_lock()
    }

    async fn session_execution_sandbox(&self, thread_id: Uuid) -> Option<Sandbox> {
        self.engine
            .agent_sessions
            .lock()
            .await
            .get(&thread_id)
            .and_then(|session| session.execution_sandbox.clone())
    }

    fn spawn_held_message_release(&self, thread_id: Uuid) {
        self.engine
            .agent_host()
            .spawn_held_message_release(&self.engine, thread_id);
    }

    async fn answer_pending_question_picked_by(
        &self,
        thread_id: Uuid,
        tool_use_id: String,
        answer: AnswerKind,
        actor: Option<MessageOrigin>,
        _compose: Option<String>,
        picked_by: PickedBy,
    ) -> GuardAnswerResult {
        match answer_pending_question_picked_by(
            &self.engine,
            thread_id,
            tool_use_id,
            answer,
            actor,
            None,
            picked_by,
        )
        .await
        {
            AnswerResult::Resumed => GuardAnswerResult::Resumed,
            AnswerResult::Conflict(reason) => GuardAnswerResult::Conflict(reason),
        }
    }

    async fn create_notification(
        &self,
        title: &str,
        message: &str,
        thread_id: Option<Uuid>,
        tap: Option<Tap>,
    ) -> Result<(), String> {
        self.engine
            .create_notification(
                title,
                message,
                None,
                thread_id,
                None,
                tap.unwrap_or_default(),
                None,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn allow_blocked_run(
        &self,
        allow: BlockedRunAllow<'_>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        user_tasks::allow_blocked_run(&self.engine, allow, actor).await
    }

    async fn fail_parked_run(&self, run_thread_id: Uuid, reason: &str) {
        user_tasks::fail_parked_run(&self.engine.event_bus, run_thread_id, reason).await;
    }

    async fn unclassified_workspace_drift(
        &self,
        workspaces: &[String],
    ) -> Result<Option<String>, String> {
        lucidos_engine::engine::workspace_classification::unclassified_drift(workspaces).await
    }

    async fn classify_workspaces(
        &self,
        workspaces: &[String],
        origin: ClassifiedOrigin,
    ) -> Result<(), WorkspaceClassifyStop> {
        lucidos_engine::engine::workspace_classification::classify(workspaces, origin).await
    }

    async fn delete_workspaces(&self, workspaces: &[String], raiser: Uuid) -> BatchItemOutcome {
        lucidos_engine::engine::workspace_deletion::delete(workspaces, raiser).await
    }
}

pub fn register(engine: &Arc<LucidosEngine>) -> Arc<LiveGuardService> {
    let host: Arc<dyn GuardHost> = Arc::new(EngineGuardHost::new(engine.clone()));
    let mcp = Arc::new(McpManager::new(
        engine.pool().clone(),
        engine.event_bus.clone(),
        engine.workspace_path().to_path_buf(),
    ));
    let service = Arc::new(LiveGuardService::new(host, mcp));
    engine.register_guard_service(service.clone());
    service
}

pub fn spawn_words(service: &Arc<LiveGuardService>) -> tokio::task::JoinHandle<()> {
    lucidos_guard::engine::permission::words::spawn(service.host().clone())
}
