//! Concrete implementation of `AgentLoopPort` for `lucidos-agent-loop` (Wave D).

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::api_shared::ApiError;
use crate::core::coding_agent::{AgentId, CodingAgent};
use crate::core::draft_submission::{DraftSubmissionReceipt, SubmitDraftRequest};
use crate::engine::agent_recovery::orphaned_branch_work::OrphanedBranchWorkExt;
use crate::engine::agent_recovery::recovery::AgentRecoveryExt;
use crate::engine::agent_sign_in::{claude_status, post_suggestion, SignInOffer, SuggestionSink};
use crate::engine::agentic_loop::run::AgenticLoopRunExt;
use crate::engine::change_ops::ProposalHold;
use crate::engine::coding_agent::control::ControlExt;
use crate::engine::coding_agent::spawn::CodingAgentSpawnExt;
use crate::engine::draft_submission::{refusal_report, DraftSubmissionExt, RefusalAudience};
use crate::engine::event_bus::EventBus;
use crate::engine::ports::agent_loop::{
    AgentLoopPort, AgenticLoopRunRequest, FolderError, RungPick, RungPickOutcome, TerminalFolder,
};
use crate::engine::ports::tools::ToolOutcome;
use crate::engine::question_flushes::QuestionFlushes;
use crate::engine::terminal_folder;
use crate::engine::thread_events::{AgentSignInTarget, EventChannel, EventMeta, MessageOrigin};
use crate::engine::types::{CcCommandsResult, ProcessResult};
use crate::engine::{InjectedPrompt, LucidosEngine};
use crate::llm::Message;
use crate::runtime::agent_sandbox::SandboxedCommand;
use crate::runtime::agent_sign_in::SignInReason;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct AgentLoopServiceImpl;

impl AgentLoopServiceImpl {
    pub fn register(engine: &LucidosEngine) {
        engine.register_agent_loop_port(Arc::new(Self));
    }
}

#[async_trait]
impl AgentLoopPort for AgentLoopServiceImpl {
    async fn submit_saved_draft_for_tool(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        request: SubmitDraftRequest,
    ) -> ToolOutcome {
        let thread_id = request.thread_id;
        match engine
            .submit_saved_draft_as_agent(caller_thread_id, request)
            .await
        {
            Ok(receipt) => {
                let json = serde_json::to_string(&receipt)
                    .map_err(|e| format!("Error: failed to serialise the receipt: {e}"))?;
                Ok(format!(
                    "Accepted the saved draft on thread {thread_id}. It runs next. \
                     Retry with the same retry_key to read this receipt again.\n{json}"
                ))
            }
            Err(error) => {
                let report = refusal_report(&*error, thread_id, RefusalAudience::ChatAgent);
                Err(format!("Error: {}", report.message))
            }
        }
    }

    async fn run_agentic_loop(
        &self,
        engine: &LucidosEngine,
        messages: &mut Vec<Message>,
        proposed_change: &mut bool,
        injection_rx: &mut mpsc::UnboundedReceiver<InjectedPrompt>,
        terminator_settled: &mut bool,
        req: AgenticLoopRunRequest<'_>,
    ) -> Result<ProcessResult, BoxError> {
        engine
            .run_agentic_loop(
                messages,
                req.system_prompt,
                req.tools,
                req.request_id,
                req.thread_id,
                req.response_channel,
                req.human_can_answer,
                req.message_budget,
                req.extraction_ctx,
                req.image_description_handle,
                req.origin_id,
                proposed_change,
                req.user_images,
                req.device_id,
                req.selection,
                req.cancel_token,
                injection_rx,
                req.injection_generation,
                terminator_settled,
                req.capture_seed,
                req.max_tool_calls,
                req.curated,
            )
            .await
    }

    async fn emit_image_descriptions(
        &self,
        event_store: &crate::core::EventStore,
        bus: &EventBus,
        thread_id: Uuid,
        origin_id: Uuid,
        channel: Option<EventChannel>,
        handle: Option<tokio::task::JoinHandle<Option<(String, String)>>>,
    ) {
        crate::engine::agentic_loop::emit_image_descriptions(
            event_store,
            bus,
            thread_id,
            origin_id,
            channel,
            handle,
        )
        .await
    }

    async fn auto_apply_proposed_change(
        &self,
        engine: &Arc<LucidosEngine>,
        request_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        engine.auto_apply_proposed_change(request_id, actor).await
    }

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
    ) -> bool {
        post_suggestion(
            SuggestionSink {
                bus: &engine.event_bus,
                posted: &engine.sign_in_contexts.posted(),
                registry: &engine.agent_registry,
            },
            thread_id,
            SignInOffer {
                agent,
                target,
                reason,
                gateway,
            },
            binary_override,
            meta,
        )
        .await
    }

    async fn claude_status(&self, command: SandboxedCommand) -> Option<serde_json::Value> {
        claude_status(command).await
    }

    async fn branch_work_hold(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Option<ProposalHold> {
        engine.branch_work_hold(thread_id).await
    }

    async fn end_stale_waiting_session(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        discard: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        engine
            .end_stale_waiting_session(thread_id, discard, actor)
            .await
    }

    async fn submit_saved_draft_for_http(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        request: SubmitDraftRequest,
    ) -> Result<DraftSubmissionReceipt, ApiError> {
        let thread_id = request.thread_id;
        match engine
            .submit_saved_draft_as_agent(caller_thread_id, request)
            .await
        {
            Ok(receipt) => Ok(receipt),
            Err(error) => {
                let coding: Result<Option<bool>, _> = sqlx::query_scalar(
                    "SELECT is_coding_agent FROM thread_summaries WHERE thread_id = $1",
                )
                .bind(caller_thread_id)
                .fetch_optional(engine.pool())
                .await;
                let audience = match coding {
                    Ok(Some(true)) => RefusalAudience::CodingAgent,
                    Ok(_) => RefusalAudience::ChatAgent,
                    Err(e) => {
                        crate::log_legacy!(
                            "[SubmitDraft] Could not read calling thread {caller_thread_id}: {e}"
                        );
                        RefusalAudience::ChatAgent
                    }
                };
                let report = refusal_report(&*error, thread_id, audience);
                Err(ApiError::with_code(report.status, report.message).with_reason(report.reason))
            }
        }
    }

    async fn work_awaits_hardening(&self, engine: &LucidosEngine, thread_id: Uuid) -> bool {
        engine.work_awaits_hardening(thread_id).await
    }

    async fn record_rung_pick(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        pick: RungPick,
        actor: Option<MessageOrigin>,
    ) -> Result<RungPickOutcome, BoxError> {
        engine.record_rung_pick(thread_id, pick, actor).await
    }

    async fn cc_categorized_commands(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        agent_id: &AgentId,
    ) -> CcCommandsResult {
        engine.cc_categorized_commands(thread_id, agent_id).await
    }

    async fn cc_commands_for_repo(
        &self,
        engine: &LucidosEngine,
        repo_path: &Path,
        agent_id: &AgentId,
    ) -> CcCommandsResult {
        engine.cc_commands_for_repo(repo_path, agent_id).await
    }

    async fn question_flushes(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Option<Arc<QuestionFlushes>> {
        engine.question_flushes(thread_id).await
    }

    async fn discard_cc_changes(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        engine.discard_cc_changes(thread_id, actor).await
    }

    async fn resolve_terminal_folder(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        user_env: &[(String, String)],
    ) -> Result<TerminalFolder, FolderError> {
        terminal_folder::resolve(engine, thread_id, user_env).await
    }
}
