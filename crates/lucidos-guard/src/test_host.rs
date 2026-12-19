use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use sqlx::PgPool;
use uuid::Uuid;

use crate::core::agent_sandbox::Sandbox;
use crate::engine::event_bus::EventBus;
use crate::engine::permission::PickedBy;
use crate::engine::thread_events::permission::batch::{BatchItemOutcome, ClassifiedOrigin};
use crate::engine::thread_events::{AnswerKind, MessageOrigin};
use crate::llm::model_registry::{self, ModelRegistry};
use crate::llm::LlmProvider;
use crate::ports::guard::{
    GuardAnswerResult, GuardHost, GuardToolRegistry, PermissionState, WorkspaceClassifyStop,
};
use crate::ports::notifications::Tap;
use crate::ports::scheduler::triggers::TriggerConfig;
use crate::ports::scheduler::BlockedRunAllow;

pub(crate) struct TestGuardHost {
    pub(crate) pool: PgPool,
    pub(crate) event_bus: EventBus,
    pub(crate) model_registry: ModelRegistry,
    pub(crate) workspace_path: PathBuf,
    pub(crate) provider: Arc<dyn LlmProvider>,
    pub(crate) tool_registry: crate::engine::agent_permission::BuiltinToolRegistry,
    pub(crate) pending_agent_permission: Arc<Mutex<PermissionState>>,
    pub(crate) pending_command_permission: Arc<Mutex<PermissionState>>,
    pub(crate) pending_mcp_permission: Arc<Mutex<PermissionState>>,
    pub(crate) trigger_configs: Arc<RwLock<HashMap<String, TriggerConfig>>>,
    pub(crate) trigger_write_lock: tokio::sync::Mutex<()>,
    pub(crate) sandboxes: tokio::sync::Mutex<HashMap<Uuid, Sandbox>>,
}

impl TestGuardHost {
    pub(crate) fn new(pool: PgPool, workspace_path: PathBuf) -> Arc<Self> {
        let mock = Arc::new(crate::llm::mock::MockProvider::new(
            crate::llm::MOCK_MODEL.to_string(),
        ));
        Self::routing_to(pool, workspace_path, mock)
    }

    pub(crate) fn routing_to(
        pool: PgPool,
        workspace_path: PathBuf,
        provider: Arc<dyn LlmProvider>,
    ) -> Arc<Self> {
        let (event_bus, _rx) = EventBus::new(pool.clone());
        Arc::new(Self {
            pool,
            event_bus,
            model_registry: model_registry::empty(),
            workspace_path,
            provider,
            tool_registry: crate::engine::agent_permission::BuiltinToolRegistry,
            pending_agent_permission: Arc::new(Mutex::new(PermissionState::default())),
            pending_command_permission: Arc::new(Mutex::new(PermissionState::default())),
            pending_mcp_permission: Arc::new(Mutex::new(PermissionState::default())),
            trigger_configs: Arc::new(RwLock::new(HashMap::new())),
            trigger_write_lock: tokio::sync::Mutex::new(()),
            sandboxes: tokio::sync::Mutex::new(HashMap::new()),
        })
    }
}

#[async_trait::async_trait]
impl GuardHost for TestGuardHost {
    fn pool(&self) -> &PgPool {
        &self.pool
    }

    fn event_bus(&self) -> &EventBus {
        &self.event_bus
    }

    fn model_registry(&self) -> &ModelRegistry {
        &self.model_registry
    }

    fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    fn current_provider(&self) -> Arc<dyn LlmProvider> {
        self.provider.clone()
    }

    fn tool_registry(&self) -> &dyn GuardToolRegistry {
        &self.tool_registry
    }

    fn pending_agent_permission(&self) -> &Arc<Mutex<PermissionState>> {
        &self.pending_agent_permission
    }

    fn pending_command_permission(&self) -> &Arc<Mutex<PermissionState>> {
        &self.pending_command_permission
    }

    fn pending_mcp_permission(&self) -> &Arc<Mutex<PermissionState>> {
        &self.pending_mcp_permission
    }

    fn trigger_configs(&self) -> &Arc<RwLock<HashMap<String, TriggerConfig>>> {
        &self.trigger_configs
    }

    fn trigger_write_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.trigger_write_lock
    }

    async fn session_execution_sandbox(&self, thread_id: Uuid) -> Option<Sandbox> {
        self.sandboxes.lock().await.get(&thread_id).cloned()
    }

    fn spawn_held_message_release(&self, _thread_id: Uuid) {}

    async fn answer_pending_question_picked_by(
        &self,
        _thread_id: Uuid,
        _tool_use_id: String,
        _answer: AnswerKind,
        _actor: Option<MessageOrigin>,
        _compose: Option<String>,
        _picked_by: PickedBy,
    ) -> GuardAnswerResult {
        GuardAnswerResult::Conflict("test host has no question handler".into())
    }

    async fn create_notification(
        &self,
        _title: &str,
        _message: &str,
        _thread_id: Option<Uuid>,
        _tap: Option<Tap>,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn allow_blocked_run(
        &self,
        _allow: BlockedRunAllow<'_>,
        _actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        Err("test host has no scheduler".into())
    }

    async fn fail_parked_run(&self, _run_thread_id: Uuid, _reason: &str) {}

    async fn unclassified_workspace_drift(
        &self,
        _workspaces: &[String],
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    async fn classify_workspaces(
        &self,
        _workspaces: &[String],
        _origin: ClassifiedOrigin,
    ) -> Result<(), WorkspaceClassifyStop> {
        Ok(())
    }

    async fn delete_workspaces(&self, _workspaces: &[String], _raiser: Uuid) -> BatchItemOutcome {
        BatchItemOutcome::Applied
    }
}

/// A judge model that fails until `up` is set, then answers with `answer`.
pub(crate) struct SwitchableJudge {
    pub(crate) up: std::sync::atomic::AtomicBool,
    answer: crate::test_support::JudgmentChatStub,
    down: crate::test_support::JudgmentChatStub,
}

impl SwitchableJudge {
    pub(crate) fn answering(answer: serde_json::Value) -> Arc<Self> {
        Arc::new(Self {
            up: std::sync::atomic::AtomicBool::new(false),
            answer: crate::test_support::JudgmentChatStub::answering(answer),
            down: crate::test_support::JudgmentChatStub::failing("503 upstream unavailable"),
        })
    }

    fn current(&self) -> &crate::test_support::JudgmentChatStub {
        if self.up.load(std::sync::atomic::Ordering::SeqCst) {
            &self.answer
        } else {
            &self.down
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for SwitchableJudge {
    async fn chat(
        &self,
        messages: Vec<crate::llm::Message>,
        tools: Vec<crate::llm::provider::ToolDefinition>,
        selection: crate::llm::ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<crate::llm::TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<crate::llm::provider::LlmResponse, Box<dyn std::error::Error + Send + Sync>> {
        self.current()
            .chat(messages, tools, selection, system_prompt, on_token, call)
            .await
    }

    fn default_model(&self) -> &str {
        self.current().default_model()
    }
}
