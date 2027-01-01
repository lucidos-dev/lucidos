//! Concrete service implementations registered by `lucidos-engine-bin`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use lucidos_core::ports::memory::{
    BackfillProgress, BackfillSpend, BoxError, ClassifyQueryRequest, ContextService,
    CorrectionReply, McpThreadUse, MemoryHost, MemoryService, MemorySource, NodeAddr, NodeId,
    QueryClassification, RecallLine, RecalledMemory, SearchHit, SummaryScope, SummaryTreeService,
    TextSearchMode, TextSearchResponse, TreeBackfill, TreeBackfillEstimate, TreeThread, TreeTop,
    UseEvidence, ViewBlocks, WorkspaceView,
};
use lucidos_events::engine::cache_ttl::CacheTtl;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::engine::memory::MemoryRuntime;
use crate::engine::summary_tree::fold::built_cover;
use crate::engine::summary_tree::view::ViewSnapshots;
use crate::engine::summary_tree::{self, recall, spend, store, Runtime};
use crate::engine::thread_events::{ContextPurpose, MessageOrigin};
use crate::engine::AuxCapture;
use crate::llm::provider::LlmProvider;

const FIND_BATCH: usize = 40;

pub struct MemoryServiceImpl {
    runtime: Arc<MemoryRuntime>,
}

impl MemoryServiceImpl {
    pub fn new(runtime: Arc<MemoryRuntime>) -> Self {
        Self { runtime }
    }

    pub fn runtime(&self) -> &Arc<MemoryRuntime> {
        &self.runtime
    }
}

#[async_trait]
impl MemoryService for MemoryServiceImpl {
    async fn search_memory_ranked(
        &self,
        q: &str,
        limit: Option<i64>,
    ) -> Result<serde_json::Value, BoxError> {
        self.runtime.search_memory_ranked(q, limit).await
    }

    async fn memory_source(&self, id: Uuid) -> Result<serde_json::Value, BoxError> {
        self.runtime.memory_source(id).await
    }

    async fn rebuild_memory(
        &self,
        force: bool,
        re_extract_stale: bool,
        actor: Option<MessageOrigin>,
    ) {
        self.runtime
            .rebuild_memory(force, re_extract_stale, actor)
            .await
    }

    async fn summarize_artifact(
        &self,
        path: &str,
        content: &str,
        thread_id: Uuid,
    ) -> Option<String> {
        self.runtime
            .summarize_artifact(path, content, thread_id)
            .await
    }

    async fn extraction_context_base(&self) -> String {
        self.runtime.extraction_context_base().await
    }

    async fn index_memory(
        &self,
        source: MemorySource,
        content: &str,
        src_created_at: DateTime<Utc>,
        context: Option<&str>,
    ) {
        self.runtime
            .index_memory(source, content, src_created_at, context)
            .await
    }

    async fn correct_memory(
        &self,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, BoxError> {
        self.runtime.correct_memory(args, thread_id).await
    }

    async fn correct_memory_by_id(
        &self,
        args: &serde_json::Value,
        actor: Option<MessageOrigin>,
    ) -> Result<CorrectionReply, BoxError> {
        self.runtime.correct_memory_by_id(args, actor).await
    }

    async fn classify_query(
        &self,
        request: ClassifyQueryRequest<'_>,
    ) -> Result<QueryClassification, BoxError> {
        let capture = AuxCapture::new(
            self.runtime.host.event_bus(),
            request.thread_id,
            ContextPurpose::QueryClassification,
        );
        crate::memory::classify_query_with_provider(
            self.runtime.host.pool(),
            request.message,
            request.conversation_context,
            request.provider,
            request.reasoning,
            request.attempt_timeout,
            request.check_memory,
            &capture,
        )
        .await
    }

    async fn summarize_conversation(
        &self,
        provider: &dyn LlmProvider,
        turns: &str,
        reasoning_effort: Option<&str>,
        thread_id: Uuid,
        purpose: ContextPurpose,
    ) -> Result<String, BoxError> {
        let capture = AuxCapture::new(self.runtime.host.event_bus(), thread_id, purpose);
        crate::memory::summarize_conversation(provider, turns, reasoning_effort, &capture).await
    }
}

#[async_trait]
impl ContextService for MemoryServiceImpl {
    async fn retrieve_context(
        &self,
        query: &str,
        classification: &QueryClassification,
    ) -> (String, Vec<RecalledMemory>) {
        self.runtime.retrieve_context(query, classification).await
    }

    fn search_workspace_text(
        &self,
        workspace_path: &Path,
        query: &str,
        mode: TextSearchMode,
        cancelled: &CancellationToken,
    ) -> Result<TextSearchResponse, BoxError> {
        crate::engine::text_search::search_workspace_text(workspace_path, query, mode, cancelled)
    }

    async fn repo_cache_ttl(&self, repo_id: Option<&str>) -> CacheTtl {
        crate::engine::cache_ttl::repo_cache_ttl(self.runtime.host.pool(), repo_id).await
    }

    async fn app_open_evidence(&self, days: u32) -> Result<UseEvidence, BoxError> {
        crate::engine::prompt_footprint::app_open_evidence(self.runtime.host.pool(), days).await
    }

    async fn widget_use_evidence(&self, days: u32) -> Result<UseEvidence, BoxError> {
        let tile_ids = self.runtime.host.dashboard_tile_app_ids().await?;
        crate::engine::prompt_footprint::widget_use_evidence(
            self.runtime.host.pool(),
            days,
            &tile_ids,
        )
        .await
    }

    async fn knowhow_load_evidence(&self, days: u32) -> Result<UseEvidence, BoxError> {
        crate::engine::prompt_footprint::knowhow_load_evidence(self.runtime.host.pool(), days).await
    }

    async fn mcp_thread_use(&self, days: u32) -> Result<HashMap<String, McpThreadUse>, BoxError> {
        crate::engine::prompt_footprint::mcp_thread_use(self.runtime.host.pool(), days).await
    }
}

pub struct SummaryTreeServiceImpl {
    host: Arc<dyn MemoryHost>,
    runtime: Arc<Runtime>,
    view_snapshots: ViewSnapshots,
}

impl SummaryTreeServiceImpl {
    pub fn new(host: Arc<dyn MemoryHost>, runtime: Arc<Runtime>) -> Self {
        Self {
            host,
            runtime,
            view_snapshots: ViewSnapshots::default(),
        }
    }

    pub fn runtime(&self) -> &Arc<Runtime> {
        &self.runtime
    }
}

#[async_trait]
impl SummaryTreeService for SummaryTreeServiceImpl {
    async fn tree_ready(&self) -> bool {
        summary_tree::tree_ready(self.host.pool()).await
    }

    async fn tree_backfill(&self) -> Result<TreeBackfill, BoxError> {
        summary_tree::tree_backfill(self.host.as_ref(), &self.runtime).await
    }

    async fn tree_backfill_estimate(&self) -> Result<TreeBackfillEstimate, sqlx::Error> {
        summary_tree::tree_backfill_estimate(self.host.as_ref()).await
    }

    async fn load_spend_episode(&self) -> Result<Option<BackfillSpend>, sqlx::Error> {
        spend::load(self.host.pool()).await
    }

    fn backfill_progress(&self) -> Option<BackfillProgress> {
        self.runtime.backfill_progress()
    }

    async fn tree_top(&self, scope: SummaryScope) -> Result<TreeTop, BoxError> {
        recall::top(self.host.pool(), scope).await
    }

    async fn tree_threads(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<TreeThread>, i64), sqlx::Error> {
        let pool = self.host.pool();
        let (threads, total) = tokio::try_join!(
            store::tree_threads(pool, limit, offset),
            store::in_scope_thread_count(pool),
        )?;
        Ok((threads, total as i64))
    }

    async fn workspace_view(&self, budget: usize) -> Result<WorkspaceView, sqlx::Error> {
        self.view_snapshots
            .workspace_view(self.host.pool(), budget)
            .await
    }

    async fn thread_view(
        &self,
        thread_id: Uuid,
        budget: usize,
        current_message: &str,
    ) -> Result<ViewBlocks, sqlx::Error> {
        summary_tree::view::thread_view(self.host.pool(), thread_id, budget, current_message).await
    }

    async fn recall_zoom(&self, id: NodeId, levels: u32) -> Result<Vec<RecallLine>, BoxError> {
        let host = &self.host;
        let read = |path: &str, commit: &str| {
            host.read_artifact_text_at_commit(path, commit)
                .ok()
                .flatten()
        };
        recall::zoom(self.host.pool(), id, levels, &read).await
    }

    async fn recall_date(&self, id: NodeId) -> Result<serde_json::Value, BoxError> {
        recall::date(self.host.pool(), id).await
    }

    async fn recall_search(&self, text: &str, limit: usize) -> Result<Vec<SearchHit>, BoxError> {
        recall::search(self.host.pool(), self.host.event_store(), text, limit).await
    }

    async fn find_roots(&self) -> Result<Vec<RecallLine>, BoxError> {
        let pool = self.host.pool();
        let shapes = store::node_shapes(pool, SummaryScope::Workspace).await?;
        let end = (0..)
            .find(|i| !shapes.contains_key(&NodeAddr::leaf(*i)))
            .unwrap_or(0);
        let built = |a: NodeAddr| shapes.get(&a).map(|s| s.bytes);
        let mut tiles = built_cover(end, built);
        while tiles.len() < FIND_BATCH {
            let Some(pos) = tiles.iter().rposition(|t| {
                t.children()
                    .is_some_and(|(a, b)| built(a).is_some() && built(b).is_some())
            }) else {
                break;
            };
            let (a, b) = tiles[pos].children().expect("checked above");
            tiles.splice(pos..=pos, [a, b]);
        }
        let nodes = store::nodes_at(pool, SummaryScope::Workspace, &tiles).await?;
        Ok(tiles
            .into_iter()
            .filter_map(|t| {
                nodes.get(&t).map(|n| RecallLine {
                    sender_device_id: None,
                    id: format!("w/{t}"),
                    text: n.text.clone(),
                })
            })
            .collect())
    }
}
