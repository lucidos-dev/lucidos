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

/// Make every later write of these event types fail, as a database fault would.
pub(crate) async fn refuse_event_writes(pool: &PgPool, event_types: &[&str]) {
    let refused = event_types.join(",");
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION refuse_event_for_test() RETURNS trigger AS $$ \
         BEGIN IF NEW.event_type = ANY('{{{refused}}}'::text[]) THEN \
             RAISE EXCEPTION 'simulated write failure'; \
         END IF; RETURN NEW; END; $$ LANGUAGE plpgsql; \
         CREATE TRIGGER refuse_event_for_test BEFORE INSERT ON events \
         FOR EACH ROW EXECUTE FUNCTION refuse_event_for_test();"
    ))
    .execute(pool)
    .await
    .unwrap();
}

/// Hold the thread's card slot until two identical calls share one unposted card,
/// then make its post fail. Returns what both calls hear.
pub(crate) async fn fail_the_post_two_calls_share<T: Send + 'static>(
    host: &TestGuardHost,
    pending: &Mutex<PermissionState>,
    thread_id: Uuid,
    request_event_type: &str,
    ask: impl Fn() -> tokio::task::JoinHandle<T>,
) -> [T; 2] {
    use crate::engine::event_bus::BusEvent;
    use crate::engine::thread_events::{EventMeta, ThreadEvent};
    let holder = "holds-the-slot".to_string();
    host.event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::McpPermissionRequested {
                request_id: holder.clone(),
                tool_use_id: holder.clone(),
                server_id: "slack".into(),
                server_name: "Slack".into(),
                tool_name: "channels_list".into(),
                arguments_summary: String::new(),
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
    let calls = [ask(), ask()];
    let both_wait = async {
        loop {
            let waiting: usize = (pending.lock().unwrap().by_dedup_key.values())
                .map(|entry| entry.tx.receiver_count())
                .sum();
            if waiting == 2 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), both_wait)
        .await
        .expect("both calls wait for one card");
    assert_eq!(pending.lock().unwrap().by_request_id.len(), 1, "one card");
    refuse_event_writes(&host.pool, &[request_event_type]).await;
    crate::ports::guard::emit_mcp_permission_resolved(
        &host.event_bus,
        thread_id,
        holder,
        true,
        None,
        crate::engine::thread_events::CardGrant::NotAsked,
        EventMeta::NONE,
        "test",
    )
    .await;
    let [first, second] = calls;
    let answer = |call: tokio::task::JoinHandle<T>| async move {
        tokio::time::timeout(std::time::Duration::from_secs(10), call)
            .await
            .expect("a call whose card failed to post gets an answer")
            .unwrap()
    };
    let answers = [answer(first).await, answer(second).await];
    assert!(pending.lock().unwrap().by_request_id.is_empty());
    answers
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
