//! Tier-4 port for `lucidos-agent-loop` (Wave D).
//!
//! Registered once at boot by `lucidos-engine-bin/src/wiring/agent_loop.rs`.
//! Expanded by the `lucidos-agent-loop` builder unit in Round 3.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::api_shared::gateway_stamp::{sign_workspace_call, SignedWorkspaceCall};
use crate::api_shared::ApiError;
use crate::core::coding_agent::{AgentId, CodingAgent};
use crate::core::draft_submission::{DraftSubmissionReceipt, SubmitDraftRequest};
use crate::engine::agent_host::SettleTerminal;
use crate::engine::change_ops::ProposalHold;
use crate::engine::context_curation::context_mode::CuratedTurn;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::ports::tools::strip_image_content_marker;
use crate::engine::question_flushes::QuestionFlushes;
use crate::engine::session_claim_refusal::claim_refusal_message;
use crate::engine::switch_recovery_sql::after_latest_thread_start_sql;
use crate::engine::thread_events::{
    AbortCause, ActorMode, AgentSignInTarget, CancelCause, EventChannel, EventMeta, MessageOrigin,
    SpawnVerdict, ThreadEvent,
};
use crate::engine::thread_liveness::thread_is_running;
use crate::engine::types::{CcCommandsResult, ChatImage, ProcessResult};
use crate::engine::{
    AgentSession, ContextSection, InjectedPrompt, InjectedPromptKind, LucidosEngine, SessionPhase,
};
use crate::llm::provider::ToolDefinition;
use crate::llm::{Message, ModelSelection};
use crate::runtime::agent_runtime::McpServerStatus;
use crate::runtime::agent_sandbox::SandboxedCommand;
use crate::runtime::agent_sign_in::{self, SignInReason};
use crate::runtime::McpSignInTrigger;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub fn parse_app_capture_marker(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix("[APP_CAPTURE:")?;
    let end_bracket = rest.find("]\n")?;
    Some((&rest[..end_bracket], &rest[end_bracket + 2..]))
}

pub fn format_capture_result(screenshot_b64: &str, lead: &str, dom: &str) -> String {
    if screenshot_b64.is_empty() {
        dom.to_string()
    } else if lead.is_empty() {
        format!("[APP_CAPTURE:{}]\nDOM snapshot:\n{}", screenshot_b64, dom)
    } else {
        format!(
            "[APP_CAPTURE:{}]\n{}\nDOM snapshot:\n{}",
            screenshot_b64, lead, dom
        )
    }
}

pub fn strip_app_capture_marker(s: &str) -> Option<String> {
    let (screenshot_b64, dom) = parse_app_capture_marker(s)?;
    let approx_bytes = (screenshot_b64.len() * 3) / 4;
    Some(format!(
        "[screenshot {}, {} omitted, not embedded in event]\n{}",
        sniff_image_media_type(screenshot_b64),
        crate::core::format_byte_size(approx_bytes),
        dom,
    ))
}

pub fn sniff_image_media_type(b64: &str) -> &'static str {
    use base64::Engine;
    let prefix_len = 16.min(b64.len() & !3);
    base64::engine::general_purpose::STANDARD
        .decode(&b64.as_bytes()[..prefix_len])
        .ok()
        .as_deref()
        .and_then(crate::core::blobs::sniff_image_mime)
        .unwrap_or("image/png")
}

pub struct ToolResultSplit {
    pub llm_text: String,
    event_stub: Option<String>,
    pub images: Vec<String>,
}

impl ToolResultSplit {
    fn shared(text: String) -> Self {
        Self {
            llm_text: text,
            event_stub: None,
            images: Vec::new(),
        }
    }

    /// A result whose text is never parsed for markers, with its own stored text.
    pub fn literal(llm_text: String, event_text: String) -> Self {
        Self {
            llm_text,
            event_stub: Some(event_text),
            images: Vec::new(),
        }
    }

    pub fn event_text(&self) -> &str {
        self.event_stub.as_deref().unwrap_or(&self.llm_text)
    }

    pub fn mask_oauth_text(&mut self, masks: &[String]) {
        let mask =
            |text: &mut String| match crate::core::oauth_event_content::mask_text(text, masks) {
                Ok(Some(masked)) => *text = masked,
                Ok(None) => {}
                Err(_) => text.clear(),
            };
        mask(&mut self.llm_text);
        if let Some(stub) = &mut self.event_stub {
            mask(stub);
        }
    }

    pub fn redact(&mut self, redacted: String) {
        self.llm_text = redacted;
        self.event_stub = None;
    }
}

pub fn split_tool_result(result: &str) -> ToolResultSplit {
    if let Some(rest) = result.strip_prefix("[GENERATED_IMAGE:") {
        let Some(end_bracket) = rest.find("]\n") else {
            return ToolResultSplit::shared(result.to_string());
        };
        return ToolResultSplit {
            llm_text: rest[end_bracket + 2..].to_string(),
            event_stub: None,
            images: vec![rest[..end_bracket].to_string()],
        };
    }
    if let Some(stub) = strip_image_content_marker(result) {
        return ToolResultSplit {
            event_stub: Some(stub),
            ..ToolResultSplit::shared(result.to_string())
        };
    }
    if let Some(stub) = strip_app_capture_marker(result) {
        return ToolResultSplit {
            event_stub: Some(stub),
            ..ToolResultSplit::shared(result.to_string())
        };
    }
    ToolResultSplit::shared(result.to_string())
}

// --- Added by lucidos-chat ---

pub fn meta_with_cancel_actor(
    engine: &LucidosEngine,
    thread_id: Uuid,
    base: &EventMeta,
) -> EventMeta {
    let mut out = base.clone();
    if out.actor.is_none() {
        if let Some(actor) = engine.take_cancel_actor(thread_id) {
            out.actor = Some(actor);
        }
    }
    out
}

pub fn cancel_cause_for_turn(engine: &LucidosEngine, thread_id: Uuid) -> CancelCause {
    engine
        .take_cancel_cause(thread_id)
        .unwrap_or(CancelCause::UserStop)
}

pub async fn until_canceled<F>(cancel_token: &CancellationToken, fut: F) -> Option<F::Output>
where
    F: std::future::Future,
{
    tokio::select! {
        biased;
        _ = cancel_token.cancelled() => None,
        v = fut => Some(v),
    }
}

pub fn terminal_result(
    response: String,
    images: Vec<String>,
    request_id: Uuid,
    thread_id: Uuid,
    proposed_change: bool,
) -> ProcessResult {
    ProcessResult {
        response,
        steps: vec![],
        images,
        request_id,
        thread_id,
        proposed_change,
        auto_apply: false,
        orphaned_injections: vec![],
    }
}

pub async fn filter_removed_queued_prompts(
    pool: &PgPool,
    thread_id: Uuid,
    prompts: Vec<InjectedPrompt>,
) -> Vec<InjectedPrompt> {
    let ids: Vec<String> = prompts
        .iter()
        .filter(|prompt| matches!(prompt.kind, InjectedPromptKind::UserText))
        .filter_map(|prompt| prompt.event_id.map(|id| id.to_string()))
        .collect();
    if ids.is_empty() {
        return prompts;
    }

    let removed = match sqlx::query_scalar::<_, String>(
        "SELECT payload->>'removed_message_id'
           FROM events
          WHERE aggregate = 'thread'
            AND aggregate_id = $1
            AND event_type = 'QueuedMessageRemoved'
            AND payload->>'removed_message_id' = ANY($2::text[])",
    )
    .bind(thread_id.to_string())
    .bind(&ids)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows.into_iter().collect::<HashSet<_>>(),
        Err(e) => {
            crate::log_legacy!(
                "[Inject] queued-message removal lookup failed for thread {}: {}",
                thread_id,
                e
            );
            HashSet::new()
        }
    };
    if removed.is_empty() {
        return prompts;
    }

    let before = prompts.len();
    let filtered: Vec<_> = prompts
        .into_iter()
        .filter(|prompt| {
            if !matches!(prompt.kind, InjectedPromptKind::UserText) {
                return true;
            }
            prompt
                .event_id
                .map(|id| !removed.contains(&id.to_string()))
                .unwrap_or(true)
        })
        .collect();
    let skipped = before.saturating_sub(filtered.len());
    if skipped > 0 {
        crate::log_legacy!(
            "[Inject] Skipped {} removed queued prompt(s) for thread {}",
            skipped,
            thread_id
        );
    }
    filtered
}

pub async fn ensure_terminator_emitted(
    bus: &EventBus,
    pool: &PgPool,
    thread_id: Uuid,
    request_event_id: Uuid,
    channel: Option<EventChannel>,
) {
    if crate::engine::thread_events::has_terminator_for(pool, thread_id, request_event_id).await {
        return;
    }

    crate::log_legacy!(
        "[AgenticLoop] WARNING: loop exited without emitting a terminator for request {} on thread {} — emitting defensive ResponseAborted",
        request_event_id,
        thread_id
    );
    crate::engine::thread_events::emit_response_aborted(
        bus,
        thread_id,
        crate::engine::thread_events::AbortCause::ProcessKilled,
        String::new(),
        vec![],
        None,
        None,
        EventMeta {
            request_event_id: Some(request_event_id),
            channel,
            ..EventMeta::NONE
        },
        "[AgenticLoop] ResponseAborted (defensive — no terminator emitted)",
    )
    .await;
}

pub struct ContextCaptureSeed<'a> {
    pub sections: &'a [ContextSection],
    pub model: &'a str,
}

pub struct TurnTools {
    defs: Vec<ToolDefinition>,
    names: Vec<String>,
    defs_chars: usize,
    mcp_generation: u64,
    mcp_char_ceiling: usize,
    mcp_dropped_notice: Option<String>,
    mcp_servers: BTreeSet<String>,
}

impl TurnTools {
    pub fn new(
        engine_defs: Vec<ToolDefinition>,
        surface: crate::mcp::McpToolSurface,
        mcp_char_ceiling: usize,
    ) -> Self {
        let mut tools = Self {
            defs: engine_defs,
            names: Vec::new(),
            defs_chars: 0,
            mcp_generation: 0,
            mcp_char_ceiling,
            mcp_dropped_notice: None,
            mcp_servers: BTreeSet::new(),
        };
        tools.refresh_mcp(surface);
        tools.remeasure();
        tools
    }

    pub fn defs(&self) -> &[ToolDefinition] {
        &self.defs
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn defs_chars(&self) -> usize {
        self.defs_chars
    }

    pub fn mcp_generation(&self) -> u64 {
        self.mcp_generation
    }

    pub fn mcp_char_ceiling(&self) -> usize {
        self.mcp_char_ceiling
    }

    pub fn mcp_dropped_notice(&self) -> Option<&str> {
        self.mcp_dropped_notice.as_deref()
    }

    pub fn mcp_server_ids(&self) -> &BTreeSet<String> {
        &self.mcp_servers
    }

    pub fn refresh_mcp(&mut self, surface: crate::mcp::McpToolSurface) -> bool {
        self.mcp_generation = surface.generation;
        self.mcp_servers = surface.servers.clone();
        let is_mcp = |t: &ToolDefinition| crate::mcp::parse_mcp_tool_name(&t.name).is_some();
        let head_len = self.defs.iter().take_while(|t| !is_mcp(t)).count();
        let notice = surface.dropped_notice();
        if self.defs[head_len..] == surface.tools[..] && self.mcp_dropped_notice == notice {
            return false;
        }
        self.defs.truncate(head_len);
        self.defs.extend(surface.tools);
        self.mcp_dropped_notice = notice;
        self.remeasure();
        true
    }

    fn remeasure(&mut self) {
        self.names = self.defs.iter().map(|t| t.name.clone()).collect();
        self.defs_chars = crate::engine::context::tool_definitions_chars(&self.defs);
    }
}

pub struct AgenticLoopRunRequest<'a> {
    pub system_prompt: &'a str,
    pub tools: TurnTools,
    pub request_id: Uuid,
    pub thread_id: Uuid,
    pub response_channel: Option<EventChannel>,
    pub human_can_answer: bool,
    pub message_budget: usize,
    pub extraction_ctx: &'a str,
    pub image_description_handle: Option<tokio::task::JoinHandle<Option<(String, String)>>>,
    pub origin_id: Uuid,
    pub user_images: Option<&'a [ChatImage]>,
    pub device_id: Option<&'a str>,
    pub selection: ModelSelection<'a>,
    pub cancel_token: &'a CancellationToken,
    pub injection_generation: u64,
    pub capture_seed: ContextCaptureSeed<'a>,
    pub max_tool_calls: usize,
    pub curated: CuratedTurn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionDelivery {
    MidTurn,
    NewTurn,
}

pub fn framed_injected_prompt(prompt: &InjectedPrompt, delivery: InjectionDelivery) -> String {
    match (prompt.mode, delivery) {
        (ActorMode::Human, InjectionDelivery::MidTurn) => format!(
            "[USER INTERJECTION — the user sent this while you were working. \
             Answer it, then carry on with the work you had in progress, in this \
             same turn; answering is not a reason to end your turn. If it \
             redirects you, drop the old plan and follow the new direction \
             instead.]\n\n{}",
            prompt.text
        ),
        (ActorMode::Human, InjectionDelivery::NewTurn) => format!(
            "[USER MESSAGE — sent while the previous turn was still finishing, \
             so it is being handled now as its own turn.]\n\n{}",
            prompt.text
        ),
        (ActorMode::Agent | ActorMode::Engine, InjectionDelivery::MidTurn) => format!(
            "[SYSTEM UPDATE — new information arrived while you were working. \
             Incorporate this into your current response.]\n\n{}",
            prompt.text
        ),
        (ActorMode::Agent | ActorMode::Engine, InjectionDelivery::NewTurn) => format!(
            "[SYSTEM UPDATE — this arrived while the previous turn was still \
             finishing, so it is being handled now as its own turn.]\n\n{}",
            prompt.text
        ),
    }
}

pub fn coalesced_user_text_for_reprocess(prompts: &[InjectedPrompt]) -> String {
    prompts
        .iter()
        .map(|prompt| framed_injected_prompt(prompt, InjectionDelivery::NewTurn))
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

pub fn coalesced_images_for_reprocess(prompts: &[InjectedPrompt]) -> Option<Vec<ChatImage>> {
    let images: Vec<_> = prompts
        .iter()
        .filter_map(|prompt| prompt.images.as_ref())
        .flat_map(|imgs| imgs.iter().cloned())
        .collect();
    (!images.is_empty()).then_some(images)
}

async fn log_record_to_inject(pool: &PgPool, thread_id: Uuid, message: Uuid) {
    let waited: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM now() - created) * 1000)::bigint FROM events \
         WHERE id = $1 AND thread_id = $2 AND event_type = 'MessageReceived'",
    )
    .bind(message)
    .bind(thread_id)
    .fetch_optional(pool)
    .await;
    match waited {
        Ok(Some(ms)) => crate::log_legacy!("[Inject] Thread {thread_id}: message {message} reached the agent {ms} ms after it was recorded"),
        Ok(None) => {}
        Err(e) => crate::log_legacy!("[Inject] Thread {thread_id}: could not read when message {message} was recorded: {e}"),
    }
}

pub async fn emit_prompt_injected_event(
    bus: &EventBus,
    thread_id: Uuid,
    base_meta: &EventMeta,
    prompt: &InjectedPrompt,
) -> bool {
    let mut inject_meta = base_meta.clone();
    inject_meta.event_id = None;
    let emitted = bus
        .emit(crate::engine::event_bus::BusEvent::Thread {
            thread_id,
            event: crate::engine::thread_events::ThreadEvent::PromptInjected {
                text: prompt.text.clone(),
                mode: prompt.mode,
                origin: prompt.origin.clone(),
                injected_message_id: prompt.event_id,
                delivered_event_id: None,
            },
            meta: inject_meta,
        })
        .await;
    match emitted {
        Ok(_) => {
            if let Some(message) = prompt.event_id {
                log_record_to_inject(bus.pool(), thread_id, message).await;
            }
            true
        }
        Err(e) if crate::engine::consumption_claim::is_removed_refusal(&*e) => {
            crate::log_legacy!(
                "[Inject] Skipped a queued prompt the user took back on thread {thread_id}"
            );
            false
        }
        Err(e) => {
            crate::log_legacy!("[AgenticLoop] PromptInjected emit failed: {e}");
            true
        }
    }
}

#[async_trait]
pub trait AgentLoopPort: Send + Sync {
    async fn submit_saved_draft_for_tool(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        request: SubmitDraftRequest,
    ) -> Result<String, String>;

    // --- Added by lucidos-chat ---
    #[allow(clippy::too_many_arguments)]
    async fn run_agentic_loop(
        &self,
        engine: &LucidosEngine,
        messages: &mut Vec<Message>,
        proposed_change: &mut bool,
        injection_rx: &mut mpsc::UnboundedReceiver<InjectedPrompt>,
        terminator_settled: &mut bool,
        request: AgenticLoopRunRequest<'_>,
    ) -> Result<ProcessResult, BoxError>;

    async fn emit_image_descriptions(
        &self,
        event_store: &crate::core::EventStore,
        bus: &EventBus,
        thread_id: Uuid,
        origin_id: Uuid,
        channel: Option<EventChannel>,
        handle: Option<tokio::task::JoinHandle<Option<(String, String)>>>,
    );

    async fn auto_apply_proposed_change(
        &self,
        engine: &Arc<LucidosEngine>,
        request_id: Uuid,
        actor: Option<MessageOrigin>,
    );

    // --- Added by lucidos-agent-session ---

    #[allow(clippy::too_many_arguments)]
    async fn post_sign_in_suggestion(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        agent: CodingAgent,
        target: &AgentSignInTarget,
        reason: SignInReason,
        gateway: bool,
        binary_override: Option<&str>,
        meta: EventMeta,
    ) -> bool;

    async fn claude_status(&self, command: SandboxedCommand) -> Option<serde_json::Value>;

    async fn branch_work_hold(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Option<ProposalHold>;

    async fn end_stale_waiting_session(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        discard: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    async fn submit_saved_draft_for_http(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        request: SubmitDraftRequest,
    ) -> Result<DraftSubmissionReceipt, ApiError>;

    async fn work_awaits_hardening(&self, engine: &LucidosEngine, thread_id: Uuid) -> bool;

    async fn record_rung_pick(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        pick: RungPick,
        actor: Option<MessageOrigin>,
    ) -> Result<RungPickOutcome, BoxError>;

    async fn cc_categorized_commands(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        agent_id: &AgentId,
    ) -> CcCommandsResult;

    async fn cc_commands_for_repo(
        &self,
        engine: &LucidosEngine,
        repo_path: &Path,
        agent_id: &AgentId,
    ) -> CcCommandsResult;

    async fn question_flushes(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Option<Arc<QuestionFlushes>>;

    async fn discard_cc_changes(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError>;

    async fn resolve_terminal_folder(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        user_env: &[(String, String)],
    ) -> Result<TerminalFolder, FolderError>;
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum RungPick {
    SetModel {
        model: String,
        #[serde(default)]
        effort: Option<String>,
    },
    SetReasoningEffort {
        effort: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RungPickOutcome {
    Recorded,
}

#[derive(Debug)]
pub struct TerminalFolder {
    pub cwd: PathBuf,
    pub profile: Vec<(OsString, OsString)>,
}

#[derive(Debug)]
pub enum FolderError {
    NoSuchThread,
    NoWorkingFolder,
    WorkingFolderRemoved,
    Failed(String),
}

pub const CROSS_WORKSPACE_TIMEOUT: Duration =
    Duration::from_secs(crate::core::event_hooks::TIMEOUT_CEILING_SECS + 10);

#[derive(Debug, Clone)]
pub struct WorkspaceCallCtx {
    pub self_workspace: String,
    pub source_thread_id: Option<Uuid>,
    pub source_event_id: Option<Uuid>,
    pub mode: ActorMode,
}

pub fn merge_caller_fields(mut body: Value, ctx: &WorkspaceCallCtx) -> Value {
    let obj = body
        .as_object_mut()
        .expect("merge_caller_fields requires the body to serialize to a JSON object");
    obj.insert(
        "caller_workspace".into(),
        Value::String(ctx.self_workspace.clone()),
    );
    if let Some(t) = ctx.source_thread_id {
        obj.insert("caller_thread_id".into(), Value::String(t.to_string()));
    }
    if let Some(e) = ctx.source_event_id {
        obj.insert("caller_event_id".into(), Value::String(e.to_string()));
    }
    obj.insert("mode".into(), Value::String(ctx.mode.as_str().into()));
    body
}

#[derive(Debug)]
pub struct GatewayReply {
    pub status: reqwest::StatusCode,
    pub content_type: Option<reqwest::header::HeaderValue>,
    pub spawn_workspace: Option<reqwest::header::HeaderValue>,
    pub body: bytes::Bytes,
}

#[derive(Debug)]
pub enum ThroughGateway {
    Replied(GatewayReply),
    Unavailable { reason: &'static str },
}

pub async fn post_through_gateway(
    gateway_port: Option<&str>,
    target_workspace: &str,
    body: Value,
    ctx: &WorkspaceCallCtx,
    verdict: &SpawnVerdict,
) -> Result<ThroughGateway, String> {
    let unavailable = ThroughGateway::Unavailable {
        reason: lucidos_gateway_stamp::REASON_NO_GATEWAY,
    };
    let (Some(port), Some(path)) = (
        gateway_port,
        lucidos_gateway_stamp::workspace_call_path(target_workspace),
    ) else {
        return Ok(unavailable);
    };
    let Some(signed) = sign_workspace_call(target_workspace, ctx.source_thread_id, verdict) else {
        return Ok(unavailable);
    };
    let url = format!(
        "{}/~/api/v1{path}",
        lucidos_local_token::client::origin(port)
    );
    let client = crate::gateway_auth::client_builder()
        .timeout(CROSS_WORKSPACE_TIMEOUT)
        .build()
        .map_err(|e| format!("could not build the gateway client: {e}"))?;
    post_signed_call(&client, &url, target_workspace, body, ctx, signed).await
}

pub async fn post_signed_call(
    client: &Client,
    url: &str,
    target_workspace: &str,
    body: Value,
    ctx: &WorkspaceCallCtx,
    signed: SignedWorkspaceCall,
) -> Result<ThroughGateway, String> {
    let ctx = WorkspaceCallCtx {
        self_workspace: signed.caller_workspace,
        ..ctx.clone()
    };
    let body = merge_caller_fields(body, &ctx);
    let mut request = client
        .post(url)
        .header(
            crate::core::subprocess_origin::HEADER_TARGET_WORKSPACE,
            target_workspace,
        )
        .json(&body);
    for (name, value) in &signed.headers {
        request = request.header(*name, value);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("cross-workspace call through {url} failed: {e}"))?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .cloned();
    let spawn_workspace = response
        .headers()
        .get(lucidos_gateway_stamp::workspace_operation::HEADER_SPAWN_WORKSPACE)
        .cloned();
    let body = response
        .bytes()
        .await
        .map_err(|e| format!("reading the answer from {url} failed: {e}"))?;
    let elsewhere = status == reqwest::StatusCode::NOT_FOUND
        && serde_json::from_slice::<Value>(&body).is_ok_and(|answer| {
            answer["reason"] == lucidos_gateway_stamp::REASON_WORKSPACE_NOT_ON_THIS_GATEWAY
        });
    if elsewhere {
        return Ok(ThroughGateway::Unavailable {
            reason: lucidos_gateway_stamp::REASON_WORKSPACE_NOT_ON_THIS_GATEWAY,
        });
    }
    Ok(ThroughGateway::Replied(GatewayReply {
        status,
        content_type,
        spawn_workspace,
        body,
    }))
}

pub fn recovery_repo_roots(
    lucidos_repo_root: &Path,
    workspace_root: &Path,
    external_repos: &[crate::core::repositories::Repository],
) -> Vec<(PathBuf, Option<String>)> {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());

    let mut seen: HashSet<PathBuf> = HashSet::from([canon(lucidos_repo_root)]);
    let mut roots: Vec<(PathBuf, Option<String>)> = vec![(lucidos_repo_root.to_path_buf(), None)];

    if seen.insert(canon(workspace_root)) {
        roots.push((workspace_root.to_path_buf(), None));
    }

    for repo in external_repos {
        let path = PathBuf::from(&repo.path);
        if !path.exists() {
            crate::log_legacy!(
                "[Recovery] Skipping external repo '{}': path does not exist: {}",
                repo.name,
                repo.path
            );
            continue;
        }
        if !seen.insert(canon(&path)) {
            crate::log_legacy!(
                "[Recovery] Skipping external repo '{}': same path as an already-scanned repo",
                repo.name
            );
            continue;
        }
        roots.push((path, Some(repo.id.to_string())));
    }

    roots
}

// --- Added by lucidos-agent-session ---

pub fn should_flush(text: &str) -> bool {
    if text.ends_with("\n\n") {
        return true;
    }
    if text.ends_with("```\n") {
        return true;
    }
    if text.ends_with('\n') {
        if let Some(last_line) = text.lines().last() {
            if last_line.starts_with('#') {
                return true;
            }
        }
    }
    if text.ends_with("\n---\n") || text.ends_with("\n***\n") {
        return true;
    }
    false
}

pub const CONTINUE_RESUME_USER_MESSAGE: &str = "Continue from where you left off.";

pub const QUESTION_OPEN_MESSAGE: &str =
    "This thread is waiting for your answer to its question. Answer it first, then apply";

/// INVARIANT: Why Apply Now is refused when it could not check for a parked question. An
/// unanswered check is not a "no".
pub const QUESTION_UNKNOWN_MESSAGE: &str =
    "Could not check whether this thread is waiting for your answer. Try again";

pub const THREAD_APPLYING_MESSAGE: &str =
    "An apply is merging this thread's work. Try again when it finishes.";

pub fn stop_refusal(session: &AgentSession) -> Option<&'static str> {
    if matches!(session.phase, SessionPhase::Applying) {
        return Some(THREAD_APPLYING_MESSAGE);
    }
    session.change_claim.map(claim_refusal_message)
}

pub async fn boundary_abort_already_emitted(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>(&format!(
        "SELECT EXISTS ( \
            SELECT 1 FROM events WHERE aggregate_id = $1 \
              AND event_type = 'ResponseAborted' \
              AND {current_turn})",
        current_turn = after_latest_thread_start_sql("$1", "sequence"),
    ))
    .bind(thread_id.to_string())
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

pub async fn boundary_abort_covers_turn(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    request_event_id: Uuid,
) -> bool {
    sqlx::query_scalar::<_, bool>(&format!(
        "SELECT EXISTS ( \
            SELECT 1 FROM events WHERE aggregate_id = $1 \
              AND event_type = 'ResponseAborted' \
              AND payload->>'request_event_id' = $2 \
              AND {current_turn})",
        current_turn = after_latest_thread_start_sql("$1", "sequence"),
    ))
    .bind(thread_id.to_string())
    .bind(request_event_id.to_string())
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

pub async fn emit_background_task_failure(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    error: impl std::fmt::Display,
    label: &str,
) {
    // INVARIANT: A read that failed is not "the thread already settled". The conservative
    // side avoids a double terminal. It also drops the very failure this
    // function exists to report, so the reason has to reach the log.
    let still_running = match thread_is_running(engine.pool(), thread_id).await {
        Ok(running) => running,
        Err(e) => {
            crate::log_legacy!(
                "[CodingAgent] Cannot tell whether thread {} is still running ({}), so {} goes unreported: {}",
                thread_id,
                e,
                label,
                error
            );
            false
        }
    };
    if still_running {
        engine
            .event_bus
            .emit_or_log(
                BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::ResponseFailed {
                        error: error.to_string(),
                        spend_cap: None,
                        agent_exit: None,
                        provider_error: None,
                    },
                    meta: EventMeta::NONE,
                },
                label,
            )
            .await;
    }
}

/// INVARIANT: Emit a terminal event for a thread that still reads `running` after its
/// session or loop has gone away.
///
/// A Stop or Cancel button passes the clicking device as `actor`. Automatic
/// callers must pass `MessageOrigin::system()` to preserve sweep attribution.
/// The switch recovery gate requires both a device actor and `EngineShutdown`.
///
/// `StuckProjection` emits `ResponseAborted { StaleSettle }`.
/// `CanceledQuestion` and `UserStop` emit `ResponseCanceled { UserStop }`,
/// matching a live cancellation.
///
/// Returns `Ok(true)` after an emit and `Ok(false)` for a settled or missing
/// thread. Direct emission lets the HTTP caller observe errors.
pub async fn settle_stuck_running_thread(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
    terminal: SettleTerminal,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let Some((event, meta)) = stuck_settle_event(pool, thread_id, actor, terminal).await? else {
        return Ok(false);
    };
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta,
    })
    .await?;
    Ok(true)
}

/// The terminal event [`settle_stuck_running_thread`] emits, or `None` when the
/// thread no longer reads `running`.
pub async fn stuck_settle_event(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
    terminal: SettleTerminal,
) -> Result<Option<(ThreadEvent, EventMeta)>, Box<dyn std::error::Error + Send + Sync>> {
    if !thread_is_running(pool, thread_id).await? {
        return Ok(None);
    }

    let event = match terminal {
        SettleTerminal::StuckProjection => ThreadEvent::ResponseAborted {
            text: String::new(),
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: AbortCause::StaleSettle,
        },
        SettleTerminal::CanceledQuestion | SettleTerminal::UserStop => {
            ThreadEvent::ResponseCanceled {
                text: String::new(),
                images: vec![],
                model: None,
                reasoning_effort: None,
                cause: CancelCause::UserStop,
            }
        }
    };

    let mut meta = EventMeta::with_actor(actor);
    if terminal != SettleTerminal::StuckProjection
        && thread_is_coding_agent(pool, thread_id).await?
    {
        meta.channel = Some(EventChannel::CODING_AGENT);
    }
    Ok(Some((event, meta)))
}

async fn thread_is_coding_agent(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let is_coding_agent: Option<bool> =
        sqlx::query_scalar("SELECT is_coding_agent FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(pool)
            .await?;
    Ok(is_coding_agent == Some(true))
}

#[derive(Debug)]
pub struct McpSignInWatch {
    trigger: McpSignInTrigger,
    servers: Vec<McpServerStatus>,
    posted: HashSet<String>,
    calls_before_report: Option<Vec<String>>,
}

impl McpSignInWatch {
    pub fn new(trigger: McpSignInTrigger) -> Self {
        Self {
            trigger,
            servers: Vec::new(),
            posted: HashSet::new(),
            calls_before_report: Some(Vec::new()),
        }
    }

    pub fn report(&mut self, servers: &[McpServerStatus]) -> Vec<(String, SignInReason)> {
        if self.trigger == McpSignInTrigger::None {
            self.servers.clear();
            self.calls_before_report = None;
            return Vec::new();
        }
        self.servers = servers.to_vec();
        let earlier = self.calls_before_report.take().unwrap_or_default();
        let mut owed: Vec<_> = earlier
            .iter()
            .filter_map(|tool| self.take_tool_call(tool))
            .map(|server| (server, SignInReason::ToolCall))
            .collect();
        if self.trigger == McpSignInTrigger::OnStatusReport {
            for server in self.servers.iter().filter(|server| server.needs_sign_in) {
                if self.posted.insert(server.name.clone()) {
                    owed.push((server.name.clone(), SignInReason::Reported));
                }
            }
        }
        owed
    }

    pub fn take_tool_call(&mut self, tool: &str) -> Option<String> {
        if self.trigger == McpSignInTrigger::None {
            return None;
        }
        if let Some(earlier) = self.calls_before_report.as_mut() {
            if tool.starts_with("mcp__") {
                earlier.push(tool.to_string());
            }
            return None;
        }
        let server = self
            .servers
            .iter()
            .filter(|server| agent_sign_in::calls_mcp_server(tool, &server.name))
            .max_by_key(|server| server.name.len())
            .filter(|server| server.needs_sign_in)?;
        self.posted
            .insert(server.name.clone())
            .then(|| server.name.clone())
    }
}

pub async fn configured_binary_override(
    engine: &LucidosEngine,
    agent: CodingAgent,
) -> Option<String> {
    configured_binary_override_for_id(engine, &agent.agent_id()).await
}

pub async fn configured_binary_override_for_id(
    engine: &LucidosEngine,
    agent_id: &AgentId,
) -> Option<String> {
    let key = engine.agent_registry.binary_path_pref_key(agent_id)?;
    crate::core::preferences::read_pref_optional(engine.pool(), key).await
}

impl LucidosEngine {
    pub fn register_agent_loop_port(&self, port: Arc<dyn AgentLoopPort>) {
        let _ = self.agent_loop_port.set(port);
    }

    pub fn agent_loop_port(&self) -> Option<&Arc<dyn AgentLoopPort>> {
        self.agent_loop_port.get()
    }
}
