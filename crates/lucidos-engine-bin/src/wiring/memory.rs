//! Root registration wiring for `lucidos-memory` (Wave C).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::log_legacy;
use lucidos_memory::core::EventStore;
use lucidos_memory::engine::event_bus::EventBus;
use lucidos_memory::engine::memory::embedder_retry::spawn_embedder_load;
use lucidos_memory::engine::memory::MemoryRuntime;
use lucidos_memory::engine::{memory_consumer, summary_tree};
use lucidos_memory::llm::model_registry::ProviderKind;
use lucidos_memory::llm::{LlmProvider, ModelRegistry};
use lucidos_memory::memory::PgVectorIndex;
use lucidos_memory::ports::memory::{
    BoxError, EmbedderLoadHost, EmbedderSlot, MemoryHost, MemoryIndexHandle, NotificationSink,
};
use lucidos_memory::ports::notifications::Tap;
use lucidos_memory::service::{MemoryServiceImpl, SummaryTreeServiceImpl};

struct EngineNotificationSink(Arc<LucidosEngine>);

#[lucidos_memory::async_trait]
impl NotificationSink for EngineNotificationSink {
    async fn create_notification(
        &self,
        title: &str,
        message: &str,
        tap: Tap,
    ) -> Result<(), BoxError> {
        self.0
            .create_notification(title, message, None, None, None, tap, None)
            .await
            .map(|_| ())
    }
}

struct EngineMemoryHost {
    engine: Arc<LucidosEngine>,
    notifications: Arc<dyn NotificationSink>,
}

#[lucidos_memory::async_trait]
impl MemoryHost for EngineMemoryHost {
    fn pool(&self) -> &sqlx::PgPool {
        self.engine.pool()
    }

    fn event_bus(&self) -> &EventBus {
        &self.engine.event_bus
    }

    fn event_store(&self) -> &EventStore {
        self.engine.event_store()
    }

    fn read_artifact_text_at_commit(
        &self,
        path: &str,
        commit: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
        self.engine
            .artifact_manager
            .read_artifact_text_at_commit(path, commit)
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    fn walk_artifact_history(
        &self,
    ) -> Result<
        Vec<lucidos_engine::core::artifacts::ArtifactChange>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        self.engine
            .artifact_manager
            .walk_artifact_history()
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    fn embedder(&self) -> &Arc<EmbedderSlot> {
        self.engine.embedder()
    }

    fn model_registry(&self) -> &ModelRegistry {
        self.engine.model_registry()
    }

    fn configured_provider_kinds(&self) -> Vec<ProviderKind> {
        self.engine.configured_provider_kinds()
    }

    fn current_provider(&self) -> Arc<dyn LlmProvider> {
        self.engine.current_provider()
    }

    async fn user_profile_snapshot(&self) -> String {
        self.engine.user_profile_cache().snapshot().await
    }

    async fn user_language(&self) -> String {
        self.engine.user_language().await
    }

    async fn user_timezone(&self) -> String {
        self.engine.user_timezone().await
    }

    fn rebuilding_memory(&self) -> &Arc<AtomicBool> {
        self.engine.rebuilding_memory_flag()
    }

    fn cancel_rebuild(&self) -> &Arc<AtomicBool> {
        self.engine.cancel_rebuild_flag()
    }

    fn notifications(&self) -> &Arc<dyn NotificationSink> {
        &self.notifications
    }

    async fn dashboard_tile_app_ids(&self) -> Result<Vec<String>, BoxError> {
        let dashboards =
            lucidos_engine::engine::dashboard::folded_dashboards(self.engine.pool()).await?;
        Ok(dashboards
            .phone
            .into_iter()
            .chain(dashboards.desktop)
            .map(|tile| tile.app_id)
            .collect())
    }
}

pub struct WiredMemory {
    host: Arc<dyn MemoryHost>,
    notifications: Arc<dyn NotificationSink>,
    memory_runtime: Arc<MemoryRuntime>,
    summary_tree_runtime: Arc<summary_tree::Runtime>,
    pg_index: Option<PgVectorIndex>,
}

/// Initialize `PgVectorIndex` and register the workspace-scoped `lucidos-memory`
/// services (`MemoryIndexHandle`, `MemoryService`, `ContextService`,
/// `SummaryTreeService`) onto `engine`.
pub async fn init_and_register(engine: &Arc<LucidosEngine>) -> WiredMemory {
    let pg_index = match PgVectorIndex::new(engine.pool().clone()).await {
        Ok(index) => {
            let count = index.len().await.unwrap_or(0);
            log_legacy!("[Memory] Index initialized (pgvector, {} entries)", count);
            let handle: Arc<dyn MemoryIndexHandle> = Arc::new(index.clone());
            engine.register_memory_index(handle);
            Some(index)
        }
        Err(e) => {
            log_legacy!(
                "[Memory] Could not initialize index: {}. Memory search disabled.",
                e
            );
            None
        }
    };

    let notifications: Arc<dyn NotificationSink> = Arc::new(EngineNotificationSink(engine.clone()));
    let host: Arc<dyn MemoryHost> = Arc::new(EngineMemoryHost {
        engine: engine.clone(),
        notifications: notifications.clone(),
    });

    let memory_runtime = Arc::new(MemoryRuntime::new(host.clone(), pg_index.clone()));
    let memory_service = Arc::new(MemoryServiceImpl::new(memory_runtime.clone()));
    engine.register_memory_service(memory_service.clone());
    engine.register_context_service(memory_service);

    let summary_tree_runtime = Arc::new(summary_tree::Runtime::default());
    let summary_tree_service = Arc::new(SummaryTreeServiceImpl::new(
        host.clone(),
        summary_tree_runtime.clone(),
    ));
    engine.register_summary_tree_service(summary_tree_service);

    WiredMemory {
        host,
        notifications,
        memory_runtime,
        summary_tree_runtime,
        pg_index,
    }
}

impl WiredMemory {
    pub fn spawn_embedder_load(&self, engine: &Arc<LucidosEngine>) {
        let load_host = EmbedderLoadHost {
            embedder: engine.embedder().clone(),
            memory_index: engine.memory_index().cloned(),
            event_bus: engine.event_bus.clone(),
            pool: engine.pool().clone(),
            workspace_path: engine.workspace_path().to_path_buf(),
            shutting_down: engine.shutting_down_flag().clone(),
            notifications: self.notifications.clone(),
        };
        spawn_embedder_load(load_host, self.pg_index.clone());
    }

    pub fn spawn_memory_consumer(&self) {
        memory_consumer::spawn(self.memory_runtime.clone());
    }

    pub fn spawn_summary_tree(&self) {
        summary_tree::spawn(self.host.clone(), self.summary_tree_runtime.clone());
    }
}
