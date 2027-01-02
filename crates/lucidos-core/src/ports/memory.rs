//! Service ports and shared value types for `lucidos-memory` (Wave C).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::prefs::{self, parse_model_caps, Number, Pref};
use crate::core::store::EventStore;
use crate::engine::event_bus::EventBus;
use crate::engine::thread_events::{ActorMode, ContextPurpose, MessageOrigin};
use crate::ports::notifications::Tap;
use lucidos_events::core::artifacts::ArtifactChange;
use lucidos_events::engine::cache_ttl::CacheTtl;
use lucidos_events::llm::model_registry::{ModelRegistry, ProviderKind};
use lucidos_events::llm::provider::{ContentBlock, LlmProvider};

pub use crate::engine::thread_events::tree_backfill::{
    BackfillProgress, Bounds, EffortCost, StartEstimate,
};
pub use crate::engine::thread_events::{
    CorrectedMemory, EmbeddingModelLoadState, EmbeddingModelStatus, MemoryEntry, MemorySource,
    RecalledMemory,
};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

// ---------------------------------------------------------------------------
// Embedding provider, constants, and slot
// ---------------------------------------------------------------------------

// INVARIANT: These string values are also referenced by SQL migrations
// (e.g. memory_entries_embedding_model.sql backfills 'bge-small-en-v1.5').
// Renaming the const is fine; changing the string value will desync the migration backfill.
pub const MODEL_BGE_SMALL_EN: &str = "bge-small-en-v1.5";
pub const MODEL_MULTILINGUAL_E5_SMALL: &str = "multilingual-e5-small";
pub const DEFAULT_EMBEDDING_MODEL: &str = MODEL_MULTILINGUAL_E5_SMALL;

pub const RETRIEVAL_MIN_IMPORTANCE: f32 = 0.3;
pub const RETRIEVAL_MIN_SIMILARITY: f64 = 0.4;
pub const MEMORY_CORRECTION_THRESHOLD: f32 = 0.65;
pub const MEMORY_CORRECTED: &str = "MemoryCorrected";

/// INVARIANT: Bump when extractor logic changes in a way that produces materially
/// different facts from the same input — new prompt, new filter, new context
/// injection. Stamped on each `memory_entries` row by `index_entry`. Lets
/// `rebuild_memory(re_extract_stale=true)` re-extract entries written by an
/// older version without paying for a full rebuild.
pub const EXTRACTOR_VERSION: i32 = 2;

pub fn model_id_from_env() -> String {
    std::env::var("LUCIDOS_EMBEDDING_MODEL").unwrap_or_else(|_| DEFAULT_EMBEDDING_MODEL.to_string())
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
}

#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, BoxError>;

    async fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, BoxError>;

    fn dimensions(&self) -> usize;

    fn model_id(&self) -> &str;
}

pub const EMBEDDER_UNAVAILABLE: &str = "the embedding model is not available yet — its first-run \
     download from huggingface.co has not succeeded (offline, or the host is blocked). Memory \
     search/extraction and semantic thread search are disabled until it lands; the engine keeps \
     retrying in the background and recovers without a restart";

fn unavailable_reason(state: &EmbeddingModelLoadState) -> String {
    match state {
        EmbeddingModelLoadState::Failed { message } => format!(
            "the embedding model is unavailable and the engine has stopped retrying: {message}"
        ),
        _ => EMBEDDER_UNAVAILABLE.to_string(),
    }
}

const EMPTY_SLOT_DIMENSIONS: usize = 384;

pub struct EmbedderSlot {
    inner: RwLock<Option<Arc<dyn EmbeddingProvider>>>,
    model_id: String,
    load_state: RwLock<EmbeddingModelLoadState>,
}

impl EmbedderSlot {
    pub fn empty() -> Arc<Self> {
        Arc::new(Self {
            model_id: model_id_from_env(),
            inner: RwLock::new(None),
            load_state: RwLock::new(EmbeddingModelLoadState::Loading),
        })
    }

    pub fn install<P: EmbeddingProvider + 'static>(&self, provider: P) {
        *self.inner.write().expect("EmbedderSlot lock poisoned") = Some(Arc::new(provider));
        self.set_load_state(EmbeddingModelLoadState::Ready);
    }

    pub fn is_ready(&self) -> bool {
        self.inner
            .read()
            .expect("EmbedderSlot lock poisoned")
            .is_some()
    }

    pub fn load_state(&self) -> EmbeddingModelLoadState {
        self.load_state
            .read()
            .expect("EmbedderSlot load-state lock poisoned")
            .clone()
    }

    pub fn set_load_state(&self, state: EmbeddingModelLoadState) {
        *self
            .load_state
            .write()
            .expect("EmbedderSlot load-state lock poisoned") = state;
    }

    pub fn status(&self) -> EmbeddingModelStatus {
        EmbeddingModelStatus {
            model_id: self.model_id.clone(),
            load_state: self.load_state(),
        }
    }

    fn get(&self) -> Option<Arc<dyn EmbeddingProvider>> {
        self.inner
            .read()
            .expect("EmbedderSlot lock poisoned")
            .clone()
    }
}

#[async_trait]
impl EmbeddingProvider for EmbedderSlot {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, BoxError> {
        let Some(provider) = self.get() else {
            return Err(unavailable_reason(&self.load_state()).into());
        };
        provider.embed(text).await
    }

    async fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, BoxError> {
        let Some(provider) = self.get() else {
            return Err(unavailable_reason(&self.load_state()).into());
        };
        provider.embed_batch(texts).await
    }

    fn dimensions(&self) -> usize {
        self.get()
            .map(|p| p.dimensions())
            .unwrap_or(EMPTY_SLOT_DIMENSIONS)
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

// ---------------------------------------------------------------------------
// Memory value types
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SearchResult {
    pub entries: Vec<MemoryEntry>,
}

#[derive(Debug, Clone)]
pub struct SimilarEntry {
    pub id: Uuid,
    pub topic: String,
    pub importance: f32,
    pub entities: Vec<String>,
    pub similarity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportanceDistribution {
    pub low: i64,
    pub medium: i64,
    pub high: i64,
    pub critical: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicCount {
    pub topic: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryStats {
    pub total: i64,
    pub event_count: i64,
    pub artifact_count: i64,
    pub importance_distribution: ImportanceDistribution,
    pub top_topics: Vec<TopicCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedFact {
    pub fact: String,
    pub importance: f32,
    pub topic: String,
    #[serde(default)]
    pub entities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryClassification {
    pub needs_memory: bool,
    pub needs_file_list: bool,
    pub needs_credentials: bool,
    pub sub_queries: Vec<String>,
}

impl Default for QueryClassification {
    fn default() -> Self {
        Self {
            needs_memory: true,
            needs_file_list: true,
            needs_credentials: true,
            sub_queries: vec![],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionRefusal {
    InvalidArgs,
    NoSuchEntry,
    NotRecorded,
}

#[derive(Debug)]
pub struct CorrectionReply {
    pub text: String,
    pub refusal: Option<CorrectionRefusal>,
}

impl CorrectionReply {
    pub fn done(text: String) -> Self {
        Self {
            text,
            refusal: None,
        }
    }

    pub fn refused(refusal: CorrectionRefusal, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            refusal: Some(refusal),
        }
    }
}

// ---------------------------------------------------------------------------
// Summary tree value types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SummaryScope {
    Workspace,
    Thread(Uuid),
}

impl SummaryScope {
    const WORKSPACE: &'static str = "workspace";

    pub fn as_db(&self) -> String {
        match self {
            Self::Workspace => Self::WORKSPACE.to_string(),
            Self::Thread(id) => id.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeAddr {
    pub start: u64,
    pub span: u64,
}

impl NodeAddr {
    pub fn leaf(index: u64) -> Self {
        Self {
            start: index,
            span: 1,
        }
    }

    pub fn end(&self) -> u64 {
        self.start + self.span
    }

    pub fn is_leaf(&self) -> bool {
        self.span == 1
    }

    pub fn children(&self) -> Option<(NodeAddr, NodeAddr)> {
        if self.is_leaf() {
            return None;
        }
        let half = self.span / 2;
        Some((
            NodeAddr {
                start: self.start,
                span: half,
            },
            NodeAddr {
                start: self.start + half,
                span: half,
            },
        ))
    }
}

impl std::fmt::Display for NodeAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}+{}", self.start, self.span)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeId {
    pub scope: SummaryScope,
    pub addr: NodeAddr,
}

impl NodeId {
    pub fn parse(text: &str, caller: Option<Uuid>) -> Result<Self, String> {
        let text = text.trim().trim_start_matches('[').trim_end_matches(']');
        let (scope, addr) = match text.rsplit_once('/') {
            Some(("w", addr)) => (SummaryScope::Workspace, addr),
            Some((thread, addr)) => {
                let id = Uuid::parse_str(thread)
                    .map_err(|_| format!("'{thread}' is neither 'w' nor a thread id"))?;
                (SummaryScope::Thread(id), addr)
            }
            None => {
                let caller = caller.ok_or_else(|| {
                    format!("'{text}' names no tree. Write w/{text} or <thread id>/{text}")
                })?;
                (SummaryScope::Thread(caller), text)
            }
        };
        let (start, span) = addr
            .split_once('+')
            .and_then(|(s, n)| Some((s.parse::<u64>().ok()?, n.parse::<u64>().ok()?)))
            .ok_or_else(|| format!("'{addr}' is not start+span"))?;
        if span == 0
            || !span.is_power_of_two()
            || start % span != 0
            || start.checked_add(span).is_none()
        {
            return Err(format!(
                "'{addr}' is no node: span is a power of 2 and divides start"
            ));
        }
        Ok(Self {
            scope,
            addr: NodeAddr { start, span },
        })
    }
}

impl std::fmt::Display for NodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.scope {
            SummaryScope::Workspace => write!(f, "w/{}", self.addr),
            SummaryScope::Thread(id) => write!(f, "{id}/{}", self.addr),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Prompt(ActorMode),
    Response,
    Call,
    Result,
    Report,
    Turn,
    Artifact,
}

impl EntryKind {
    pub const ALL: [EntryKind; 9] = [
        Self::Prompt(ActorMode::Human),
        Self::Prompt(ActorMode::Agent),
        Self::Prompt(ActorMode::Engine),
        Self::Response,
        Self::Call,
        Self::Result,
        Self::Report,
        Self::Turn,
        Self::Artifact,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prompt(ActorMode::Human) => "prompt (human)",
            Self::Prompt(ActorMode::Agent) => "prompt (agent)",
            Self::Prompt(ActorMode::Engine) => "prompt (engine)",
            Self::Response => "response",
            Self::Call => "call",
            Self::Result => "result",
            Self::Report => "report",
            Self::Turn => "turn",
            Self::Artifact => "artifact",
        }
    }
}

pub const TURN_END_EVENT_TYPES: &[&str] = &[
    "ResponseGenerated",
    "ResponseCanceled",
    "ResponseAborted",
    "ResponseFailed",
    "CodingAgentIdled",
];

pub const ENTRY_EVENT_TYPES: &[&str] = &[
    "MessageReceived",
    "SpokenMessageReceived",
    "PromptInjected",
    "TriggerStarted",
    "TextStreamed",
    "ToolCalled",
    "ToolResult",
    "ChildThreadCompleted",
    "ChildReportFiled",
    "ImageDescribed",
    "CodingAgentUserMessageSent",
    "CodingAgentTextStreamed",
    "UserQuestionAsked",
    "UserQuestionAnswered",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryModule {
    Classic,
    Tree,
}

impl MemoryModule {
    /// A stored `memory_module` value, `None` for one the catalog refuses.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "tree" => Some(Self::Tree),
            prefs::MEMORY_MODULE_WHILE_UNSET => Some(Self::Classic),
            _ => None,
        }
    }

    /// The module a stored value runs. An unset or unknown one runs
    /// [`prefs::MEMORY_MODULE_WHILE_UNSET`].
    pub fn from_pref(value: Option<&str>) -> Self {
        value.and_then(Self::parse).unwrap_or(Self::Classic)
    }

    /// The workspace's own choice, `None` while it has never chosen. The
    /// memory choice asks the user exactly then.
    pub async fn stored(pool: &PgPool) -> Result<Option<Self>, sqlx::Error> {
        Ok(prefs::MEMORY_MODULE
            .try_read(pool)
            .await?
            .as_deref()
            .and_then(Self::parse))
    }

    /// The module the workspace runs, whether or not its trees are ready. An
    /// unreadable preference is Classic: Tree spends money, and a workspace
    /// that stored Classic must not start a backfill on a blip.
    pub async fn chosen(pool: &PgPool) -> Self {
        match Self::stored(pool).await {
            Ok(stored) => stored.unwrap_or(Self::Classic),
            Err(e) => {
                crate::log_legacy!(
                    "[SummaryTree] Failed to read the memory module: {}. Staying on Classic",
                    e
                );
                Self::Classic
            }
        }
    }
}

/// Where a memory view is read. Each has its own workspace view size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Home,
    Chat,
    Trigger,
    CodingAgent,
}

impl Surface {
    /// The preference holding this surface's workspace-view size.
    pub fn workspace_view_bytes(self) -> &'static Pref<Number> {
        match self {
            Self::Home => &prefs::WORKSPACE_VIEW_BYTES_HOME,
            Self::Chat => &prefs::WORKSPACE_VIEW_BYTES_CHAT,
            Self::Trigger => &prefs::WORKSPACE_VIEW_BYTES_TRIGGER,
            Self::CodingAgent => &prefs::WORKSPACE_VIEW_BYTES_CODING_AGENT,
        }
    }
}

/// The byte budgets of one turn's two views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewBudgets {
    pub workspace: usize,
    pub thread: usize,
}

impl ViewBudgets {
    /// The budgets for `surface`, each capped for `model` when the workspace
    /// names one in `memory_view_model_caps`.
    pub async fn resolve(pool: &PgPool, surface: Surface, model: Option<&str>) -> Self {
        let workspace = surface.workspace_view_bytes().read(pool).await as usize;
        let thread = prefs::THREAD_VIEW_BYTES.read(pool).await as usize;
        let caps = prefs::MEMORY_VIEW_MODEL_CAPS.read(pool).await;
        Self::from_parts(workspace, thread, caps.as_deref(), model)
    }

    /// Cap both views so together they take at most `limit` bytes, half
    /// each. A small model window then shrinks the views, not the turn.
    pub fn within(self, limit: usize) -> Self {
        Self {
            workspace: self.workspace.min(limit / 2),
            thread: self.thread.min(limit / 2),
        }
    }

    pub fn from_parts(
        workspace: usize,
        thread: usize,
        caps: Option<&str>,
        model: Option<&str>,
    ) -> Self {
        let cap = match (caps, model) {
            (Some(caps), Some(model)) => model_cap(caps, model),
            _ => None,
        };
        let capped = |bytes: usize| cap.map_or(bytes, |cap| bytes.min(cap));
        Self {
            workspace: capped(workspace),
            thread: capped(thread),
        }
    }
}

/// The cap a `memory_view_model_caps` value sets for `model`. A model id
/// matches with or without its context suffix (`[1m]`).
pub fn model_cap(caps: &str, model: &str) -> Option<usize> {
    let base = model.split('[').next().unwrap_or(model);
    parse_model_caps(caps)
        .ok()?
        .into_iter()
        .find(|(id, _)| id == model || id == base)
        .map(|(_, bytes)| bytes)
}

pub const VIEW_BLOCK_LINES: usize = 4;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewBlocks {
    pub text: String,
    pub ends: Vec<usize>,
    pub marks: Vec<usize>,
}

impl ViewBlocks {
    pub fn render(
        open: &str,
        lines: impl IntoIterator<Item = String>,
        close: &str,
        cache_rungs: impl Fn(usize) -> Vec<usize>,
    ) -> Self {
        let mut view = Self {
            text: open.to_string(),
            ..Self::default()
        };
        for (i, line) in lines.into_iter().enumerate() {
            view.text.push_str(&line);
            if (i + 1) % VIEW_BLOCK_LINES == 0 {
                view.ends.push(view.text.len());
            }
        }
        if view.text.len() == open.len() {
            return Self::default();
        }
        view.text.push_str(close);
        view.marks = cache_rungs(view.ends.len())
            .into_iter()
            .map(|blocks| view.ends[blocks - 1])
            .collect();
        view
    }

    pub fn pieces(&self) -> Vec<(&str, bool)> {
        let mut pieces = Vec::with_capacity(self.ends.len() + 1);
        let mut from = 0;
        for &end in &self.ends {
            pieces.push((&self.text[from..end], self.marks.contains(&end)));
            from = end;
        }
        pieces.push((&self.text[from..], false));
        pieces
    }

    pub fn blocks(&self) -> impl Iterator<Item = ContentBlock> + '_ {
        self.pieces()
            .into_iter()
            .filter(|(text, _)| !text.is_empty())
            .map(|(text, marked)| {
                let text = text.to_string();
                if marked {
                    ContentBlock::MemoryView { text }
                } else {
                    ContentBlock::Text { text }
                }
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceView {
    pub snapshot: ViewBlocks,
    pub recent: String,
}

const CODING_AGENT_RECALL: &str = "Open a line of the view with \
`lucidos recall zoom --id <id>`, down to the exact message. `lucidos recall find --query <what>` \
walks the tree for a topic, `lucidos recall search --text <words>` finds exact words, and \
`lucidos recall date --id <id>` says when a line's entries happened.\n";

pub fn coding_agent_section(view: &WorkspaceView) -> String {
    if view.snapshot.text.is_empty() && view.recent.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\n");
    out.push_str(&view.snapshot.text);
    if !view.recent.is_empty() {
        out.push_str(&view.recent);
        out.push('\n');
    }
    out.push_str(CODING_AGENT_RECALL);
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecallLine {
    pub id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_device_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SearchHit {
    pub id: String,
    pub workspace_id: Option<String>,
    pub thread_id: Uuid,
    pub title: Option<String>,
    pub at: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TreeTop {
    pub entries: u64,
    pub lines: Vec<RecallLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct TreeThread {
    pub thread_id: Uuid,
    pub title: Option<String>,
    pub last_activity: DateTime<Utc>,
    pub summarised: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredNode {
    pub text: String,
    pub model: Option<String>,
    pub source_event_id: Option<Uuid>,
    pub source_thread_id: Option<Uuid>,
}

/// What `GET /api/v1/memory/tree-backfill` serves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TreeBackfill {
    /// The workspace is on Classic. `started` says a backfill has written
    /// nodes before, so going back to Tree resumes it with no new confirm.
    Off { started: bool },
    /// Tree is chosen and the ready flag is unset.
    Running { progress: BackfillProgress },
    /// Tree is chosen and turns take the Tree path. `filling` counts the
    /// older threads while they are still being built.
    Ready {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filling: Option<BackfillProgress>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelCost {
    pub model: String,
    pub by_effort: Vec<EffortCost>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeBackfillEstimate {
    pub calls: Bounds<u64>,
    pub usable_secs: Bounds<u64>,
    pub complete_secs: Bounds<u64>,
    pub daily_calls: Bounds<u64>,
    pub turn_calls: Bounds<f64>,
    pub costs: Vec<ModelCost>,
}

impl TreeBackfillEstimate {
    pub fn cost_for(&self, model: &str, effort: &str) -> Option<&EffortCost> {
        self.costs
            .iter()
            .find(|c| c.model == model)?
            .by_effort
            .iter()
            .find(|c| c.effort == effort)
    }
}

pub const BACKFILL_CAP_RAISE_SHARE: f64 = 0.5;

#[derive(Clone, Debug, PartialEq)]
pub struct BackfillSpend {
    pub central_usd: Option<f64>,
    pub cap_usd: Option<f64>,
    pub spent_usd: f64,
    pub cap_announced: bool,
    pub allowed_models: BTreeSet<String>,
    pub announced_models: BTreeSet<String>,
    pub unpriced_model: Option<String>,
}

impl BackfillSpend {
    pub fn priced_spend(&self) -> Option<f64> {
        self.central_usd.map(|_| self.spent_usd)
    }

    /// INVARIANT: A reached cap holds until a raise, even when a recount puts the
    /// spend below it.
    pub fn held(&self) -> bool {
        self.cap_usd
            .is_some_and(|cap| self.cap_announced || self.spent_usd >= cap)
    }

    pub fn next_cap(&self) -> Option<f64> {
        Some(self.cap_usd?.max(self.spent_usd) + self.central_usd? * BACKFILL_CAP_RAISE_SHARE)
    }
}

/// Format a UTC timestamp in an IANA timezone name (falling back to UTC if unknown).
/// Lives in `lucidos-core` so `lucidos-memory` does not need a direct `chrono-tz` edge.
pub fn format_utc_in_timezone(ts: DateTime<Utc>, tz_name: &str) -> String {
    let tz = tz_name.parse::<chrono_tz::Tz>().unwrap_or(chrono_tz::UTC);
    ts.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string()
}

pub fn extraction_context_with_conversation(base_context: &str, recent_messages: &str) -> String {
    if recent_messages.is_empty() {
        base_context.to_string()
    } else {
        format!(
            "{}\n- Current conversation: {}",
            base_context, recent_messages
        )
    }
}

// ---------------------------------------------------------------------------
// Transactional thread-delete helpers for summary_tree tables
// ---------------------------------------------------------------------------

const FIRST_FAMILY_LEAF_SQL: &str = "(SELECT min(start) FROM summary_tree_nodes \
       WHERE scope = 'workspace' AND span = 1 AND source_thread_id = ANY($1))";

/// INVARIANT: Purge a deleted family from every tree, inside the delete's transaction
/// (I9). Its own trees go. So do its workspace leaves and every workspace
/// merge from the first of them onward: positions after it shift, so each of
/// those merges is rebuilt. Resetting the workspace's progress makes the next
/// drain, even after a restart, realign and rebuild them.
pub async fn summary_tree_delete_family(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<(), sqlx::Error> {
    let scopes: Vec<String> = ids
        .iter()
        .map(|id| SummaryScope::Thread(*id).as_db())
        .collect();
    sqlx::query("DELETE FROM summary_tree_nodes WHERE scope = ANY($1)")
        .bind(&scopes)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM summary_tree_scopes WHERE scope = ANY($1)")
        .bind(&scopes)
        .execute(&mut **tx)
        .await?;
    let removed = sqlx::query(&format!(
        "DELETE FROM summary_tree_nodes WHERE scope = 'workspace' AND ( \
           (span = 1 AND source_thread_id = ANY($1)) \
           OR (span > 1 AND start + span > {FIRST_FAMILY_LEAF_SQL}))"
    ))
    .bind(ids)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if removed > 0 {
        sqlx::query(
            "UPDATE summary_tree_scopes SET reflected_through = 0 WHERE scope = 'workspace'",
        )
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub async fn summary_tree_family_rebuild_count(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM summary_tree_nodes \
         WHERE scope = 'workspace' AND span > 1 AND model IS NOT NULL \
           AND start + span > {FIRST_FAMILY_LEAF_SQL}"
    ))
    .bind(ids)
    .fetch_one(&mut **tx)
    .await
}

// ---------------------------------------------------------------------------
// Host interfaces and service port traits
// ---------------------------------------------------------------------------

#[async_trait]
pub trait NotificationSink: Send + Sync {
    async fn create_notification(
        &self,
        title: &str,
        message: &str,
        tap: Tap,
    ) -> Result<(), BoxError>;
}

#[derive(Clone)]
pub struct EmbedderLoadHost {
    pub embedder: Arc<EmbedderSlot>,
    pub memory_index: Option<Arc<dyn MemoryIndexHandle>>,
    pub event_bus: EventBus,
    pub pool: PgPool,
    pub workspace_path: PathBuf,
    pub shutting_down: Arc<AtomicBool>,
    pub notifications: Arc<dyn NotificationSink>,
}

#[async_trait]
pub trait MemoryHost: Send + Sync {
    fn pool(&self) -> &PgPool;
    fn event_bus(&self) -> &EventBus;
    fn event_store(&self) -> &EventStore;
    /// `Ok(None)` when the file at that commit is not UTF-8 text.
    fn read_artifact_text_at_commit(
        &self,
        path: &str,
        commit: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>>;
    fn walk_artifact_history(
        &self,
    ) -> Result<Vec<ArtifactChange>, Box<dyn std::error::Error + Send + Sync>>;
    fn embedder(&self) -> &Arc<EmbedderSlot>;
    fn model_registry(&self) -> &ModelRegistry;
    fn configured_provider_kinds(&self) -> Vec<ProviderKind>;
    fn current_provider(&self) -> Arc<dyn LlmProvider>;
    async fn user_profile_snapshot(&self) -> String;
    async fn user_language(&self) -> String;
    async fn user_timezone(&self) -> String;
    fn rebuilding_memory(&self) -> &Arc<AtomicBool>;
    fn cancel_rebuild(&self) -> &Arc<AtomicBool>;
    fn notifications(&self) -> &Arc<dyn NotificationSink>;
    async fn dashboard_tile_app_ids(&self) -> Result<Vec<String>, BoxError>;
}

#[async_trait]
pub trait MemoryIndexHandle: Send + Sync {
    async fn embedding_column_dimensions(&self) -> Result<Option<usize>, BoxError>;

    async fn search_with_scores(
        &self,
        query_embedding: &[f32],
        min_importance: f32,
        limit: usize,
        embedding_model: &str,
    ) -> Result<Vec<(MemoryEntry, f64)>, BoxError>;

    async fn search_by_keyword(
        &self,
        keyword: &str,
        min_importance: f32,
        limit: usize,
    ) -> Result<SearchResult, BoxError>;

    async fn len(&self) -> Result<usize, BoxError>;

    async fn is_empty(&self) -> Result<bool, BoxError> {
        Ok(self.len().await? == 0)
    }

    async fn get_by_id(&self, id: Uuid) -> Result<Option<MemoryEntry>, BoxError>;

    async fn delete(&self, id: Uuid) -> Result<bool, BoxError>;

    async fn paginated_entries(
        &self,
        limit: i64,
        offset: i64,
        source_type: Option<&str>,
        sort: Option<&str>,
        importance_levels: Option<&[&str]>,
    ) -> Result<(Vec<MemoryEntry>, i64), BoxError>;

    async fn entries_for_source(
        &self,
        source_json: &serde_json::Value,
    ) -> Result<Vec<MemoryEntry>, BoxError>;

    async fn stats(&self) -> Result<MemoryStats, BoxError>;
}

pub struct ClassifyQueryRequest<'a> {
    pub message: &'a str,
    pub conversation_context: Option<&'a str>,
    pub provider: Arc<dyn LlmProvider>,
    pub reasoning: Option<&'a str>,
    pub attempt_timeout: std::time::Duration,
    pub check_memory: bool,
    pub thread_id: Uuid,
}

#[async_trait]
pub trait MemoryService: Send + Sync {
    async fn search_memory_ranked(
        &self,
        q: &str,
        limit: Option<i64>,
    ) -> Result<serde_json::Value, BoxError>;

    async fn memory_source(&self, id: Uuid) -> Result<serde_json::Value, BoxError>;

    async fn rebuild_memory(
        &self,
        force: bool,
        re_extract_stale: bool,
        actor: Option<MessageOrigin>,
    );

    async fn summarize_artifact(
        &self,
        path: &str,
        content: &str,
        thread_id: Uuid,
    ) -> Option<String>;

    async fn extraction_context_base(&self) -> String;

    async fn index_memory(
        &self,
        source: MemorySource,
        content: &str,
        src_created_at: DateTime<Utc>,
        context: Option<&str>,
    );

    async fn correct_memory(
        &self,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, BoxError>;

    async fn correct_memory_by_id(
        &self,
        args: &serde_json::Value,
        actor: Option<MessageOrigin>,
    ) -> Result<CorrectionReply, BoxError>;

    async fn classify_query(
        &self,
        request: ClassifyQueryRequest<'_>,
    ) -> Result<QueryClassification, BoxError>;

    async fn summarize_conversation(
        &self,
        provider: &dyn LlmProvider,
        turns: &str,
        reasoning_effort: Option<&str>,
        thread_id: Uuid,
        purpose: ContextPurpose,
    ) -> Result<String, BoxError>;
}

// ---------------------------------------------------------------------------
// Text search and prompt footprint value types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextSearchMode {
    Preview,
    All,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextSearchHit {
    pub path: String,
    pub line: usize,
    pub before: String,
    pub matched: String,
    pub after: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum TextSearchResponse {
    QueryTooShort {
        min_query_chars: usize,
    },
    #[serde(rename = "ok")]
    Searched {
        hits: Vec<TextSearchHit>,
        truncated: bool,
        skipped_large_files: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SectionWhen {
    EveryTurn,
    Gated,
    OpenApp,
    ToolsDropped,
    McpEnabled,
}

impl SectionWhen {
    pub fn counts_in_total(self) -> bool {
        !matches!(self, Self::McpEnabled | Self::ToolsDropped)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemKind {
    App,
    ReusableWidget,
    Knowhow,
    Intent,
    ResponseStyle,
    UserProfile,
    EmailAccount,
    OauthAccount,
    Credential,
    McpServer,
    AppKnowhow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UseVerdict {
    Used,
    Unused,
    NotYetJudged,
    /// INVARIANT: A knowhow doc with no read the engine saw in the window. A shell read
    /// leaves no trace, so a doc is never proven unused, and nothing offers
    /// to delete one on this verdict.
    NotLoadedByName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemUsage {
    pub last_used_days_ago: Option<i64>,
    pub verdict: UseVerdict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FootprintItem {
    pub kind: ItemKind,
    pub id: String,
    pub name: String,
    pub chars: usize,
    pub clipped_chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<ItemUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_threads: Option<McpThreadUse>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct McpThreadUse {
    pub enabled: i64,
    pub called: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FootprintSection {
    pub id: &'static str,
    pub title: &'static str,
    pub when: SectionWhen,
    pub chars: usize,
    pub over_ceiling: bool,
    pub items: Vec<FootprintItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SystemPromptArea {
    pub label: &'static str,
    pub chars: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkspacePromptFootprint {
    pub sections: Vec<FootprintSection>,
    pub total_chars: usize,
    pub over_total_ceiling: bool,
    pub section_ceiling: usize,
    pub total_ceiling: usize,
    pub unused_days: u32,
    pub system_prompt_chars: usize,
    pub system_prompt_areas: Vec<SystemPromptArea>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FootprintLimits {
    pub section_ceiling: usize,
    pub total_ceiling: usize,
    pub unused_days: u32,
}

impl FootprintLimits {
    pub async fn read(pool: &PgPool) -> Self {
        Self {
            section_ceiling: prefs::WORKSPACE_PROMPT_FOOTPRINT_SECTION_CEILING
                .read(pool)
                .await
                .round() as usize,
            total_ceiling: prefs::WORKSPACE_PROMPT_FOOTPRINT_TOTAL_CEILING
                .read(pool)
                .await
                .round() as usize,
            unused_days: prefs::WORKSPACE_PROMPT_FOOTPRINT_UNUSED_DAYS
                .read(pool)
                .await
                .round() as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastUse {
    pub days_ago: i64,
    pub in_window: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UseEvidence {
    pub last_use: HashMap<String, LastUse>,
    pub covers_window: bool,
}

impl UseEvidence {
    pub fn usage_of(&self, id: &str, older_than_window: bool) -> ItemUsage {
        let last_use = self.last_use.get(id).copied();
        ItemUsage {
            last_used_days_ago: last_use.map(|u| u.days_ago),
            verdict: judge_use(
                last_use.is_some_and(|u| u.in_window),
                older_than_window,
                self.covers_window,
            ),
        }
    }
}

pub fn judge_use(
    used_in_window: bool,
    older_than_window: bool,
    evidence_covers_window: bool,
) -> UseVerdict {
    if used_in_window {
        UseVerdict::Used
    } else if older_than_window && evidence_covers_window {
        UseVerdict::Unused
    } else {
        UseVerdict::NotYetJudged
    }
}

pub fn file_older_than(path: &Path, days: u32) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(made) = meta.created().or_else(|_| meta.modified()) else {
        return false;
    };
    std::time::SystemTime::now()
        .duration_since(made)
        .is_ok_and(|age| age.as_secs() >= u64::from(days) * 86_400)
}

#[async_trait]
pub trait ContextService: Send + Sync {
    async fn retrieve_context(
        &self,
        query: &str,
        classification: &QueryClassification,
    ) -> (String, Vec<RecalledMemory>);

    fn search_workspace_text(
        &self,
        workspace_path: &Path,
        query: &str,
        mode: TextSearchMode,
        cancelled: &CancellationToken,
    ) -> Result<TextSearchResponse, BoxError>;

    async fn repo_cache_ttl(&self, repo_id: Option<&str>) -> CacheTtl;

    async fn app_open_evidence(&self, days: u32) -> Result<UseEvidence, BoxError>;

    async fn widget_use_evidence(&self, days: u32) -> Result<UseEvidence, BoxError>;

    async fn knowhow_load_evidence(&self, days: u32) -> Result<UseEvidence, BoxError>;

    async fn mcp_thread_use(&self, days: u32) -> Result<HashMap<String, McpThreadUse>, BoxError>;
}

#[async_trait]
pub trait SummaryTreeService: Send + Sync {
    async fn tree_ready(&self) -> bool;

    async fn tree_backfill(&self) -> Result<TreeBackfill, BoxError>;

    async fn tree_backfill_estimate(&self) -> Result<TreeBackfillEstimate, sqlx::Error>;

    async fn load_spend_episode(&self) -> Result<Option<BackfillSpend>, sqlx::Error>;

    fn backfill_progress(&self) -> Option<BackfillProgress>;

    async fn tree_top(&self, scope: SummaryScope) -> Result<TreeTop, BoxError>;

    async fn tree_threads(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<TreeThread>, i64), sqlx::Error>;

    async fn workspace_view(&self, budget: usize) -> Result<WorkspaceView, sqlx::Error>;

    async fn thread_view(
        &self,
        thread_id: Uuid,
        budget: usize,
        current_message: &str,
    ) -> Result<ViewBlocks, sqlx::Error>;

    async fn recall_zoom(&self, id: NodeId, levels: u32) -> Result<Vec<RecallLine>, BoxError>;

    async fn recall_date(&self, id: NodeId) -> Result<serde_json::Value, BoxError>;

    async fn recall_search(&self, text: &str, limit: usize) -> Result<Vec<SearchHit>, BoxError>;

    async fn find_roots(&self) -> Result<Vec<RecallLine>, BoxError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_slot_errors_descriptively() {
        let slot = EmbedderSlot::empty();
        assert!(!slot.is_ready());
        let err = slot
            .embed("hello")
            .await
            .expect_err("empty slot must error");
        assert!(
            err.to_string().contains("embedding model is not available"),
            "error must explain the degraded state: {err}"
        );
        let err = slot
            .embed_batch(&["a", "b"])
            .await
            .expect_err("empty slot must error");
        assert!(
            err.to_string().contains("retrying in the background"),
            "{err}"
        );
        assert!(!slot.model_id().is_empty());
        assert_eq!(slot.dimensions(), EMPTY_SLOT_DIMENSIONS);
    }

    #[test]
    fn a_fresh_slot_reports_loading_not_ready() {
        let slot = EmbedderSlot::empty();
        assert_eq!(slot.load_state(), EmbeddingModelLoadState::Loading);
        assert!(!slot.is_ready());
        assert!(!slot.load_state().is_terminal());
    }

    #[test]
    fn status_reflects_the_live_load_state() {
        let slot = EmbedderSlot::empty();
        let status = slot.status();
        assert_eq!(status.model_id, slot.model_id());
        assert_eq!(status.load_state, EmbeddingModelLoadState::Loading);

        slot.set_load_state(EmbeddingModelLoadState::Downloading {
            downloaded_bytes: 12,
            total_bytes: 40,
        });
        assert_eq!(
            slot.status().load_state,
            EmbeddingModelLoadState::Downloading {
                downloaded_bytes: 12,
                total_bytes: 40,
            }
        );
        assert!(!slot.is_ready());
    }

    #[tokio::test]
    async fn a_terminal_failure_reports_its_reason_instead_of_promising_a_retry() {
        let slot = EmbedderSlot::empty();
        slot.set_load_state(EmbeddingModelLoadState::Failed {
            message: "vector width 768 does not fit vector(384)".into(),
        });

        for err in [
            slot.embed("hello")
                .await
                .expect_err("empty slot must error"),
            slot.embed_batch(&["a"])
                .await
                .expect_err("empty slot must error"),
        ] {
            let msg = err.to_string();
            assert!(
                msg.contains("stopped retrying"),
                "a terminal failure must say so: {msg}"
            );
            assert!(
                msg.contains("vector width 768 does not fit vector(384)"),
                "the reason must survive to the caller: {msg}"
            );
            assert!(
                !msg.contains("recovers without a restart"),
                "must not promise a recovery the loader has given up on: {msg}"
            );
        }
    }

    #[test]
    fn non_terminal_states_keep_the_retry_promise() {
        for state in [
            EmbeddingModelLoadState::Loading,
            EmbeddingModelLoadState::Waiting { attempt: 2 },
            EmbeddingModelLoadState::Downloading {
                downloaded_bytes: 1,
                total_bytes: 4,
            },
        ] {
            assert_eq!(
                unavailable_reason(&state),
                EMBEDDER_UNAVAILABLE,
                "{state:?} is recoverable and must keep the default text"
            );
        }
    }

    #[test]
    fn only_a_failure_is_terminal() {
        assert!(EmbeddingModelLoadState::Failed {
            message: "bad".into()
        }
        .is_terminal());
        for state in [
            EmbeddingModelLoadState::Loading,
            EmbeddingModelLoadState::Ready,
            EmbeddingModelLoadState::Waiting { attempt: 9 },
            EmbeddingModelLoadState::Downloading {
                downloaded_bytes: 0,
                total_bytes: 1,
            },
        ] {
            assert!(!state.is_terminal(), "{state:?} must not be terminal");
        }
    }
}
