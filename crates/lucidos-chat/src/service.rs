//! Concrete implementation of `ChatPort` for `lucidos-chat` (Wave D).

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use crate::core::event_hooks::HookArgs;
use crate::core::ResolvedModelSelection;
use crate::engine::chat::agent_archive::AgentArchiveExt;
use crate::engine::chat::child_detach::ChildDetachExt;
use crate::engine::chat::child_follow_up::ChildFollowUpDispatchExt;
use crate::engine::chat::held_messages::{HeldMessageDeliveryExt, HeldMessagesExt};
use crate::engine::chat::process::footprint_sections::FootprintSectionsExt;
use crate::engine::chat::process::side_question::ProcessSideQuestionExt;
use crate::engine::chat::process::{ChatProcessExt, StartHookContextExt};
use crate::engine::chat::rerun::RerunExt;
use crate::engine::chat::rung::RungExt;
use crate::engine::chat::spawn::ChatSpawnExt;
use crate::engine::chat::title::TitleExt;
use crate::engine::ports::chat::{
    AgentArchiveAck, AgentArchiveError, AgentArchivePortAck, ArchiveAllPreflight, ChatPort,
    ChatRound, ChatSettingsOutcome, ChildDetachError, ChildFollowUpError, DetachAck, DetachCaller,
    DetachToolError, FollowUpAck, FollowUpCaller, FollowUpSummary, FollowUpToolError,
    HeldMessageSummary, KeptThread, OrphanLane, ProcessMessageRequest, ProcessTriggerRequest,
    QuestionCardRefusal, ReadCarry, TurnFinish, WakeDecision, WakeDuty,
};
use crate::engine::prompt_footprint::WorkspacePromptFootprint;
use crate::engine::read_request::ReadDecision;
use crate::engine::resume_anchor::{ChatResumeAnchor, ChatResumeFuture, ContinueChatOutcome};
use crate::engine::successor::SuccessorExt;
use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, MessageOrigin, WakeMode};
use crate::engine::thread_triage::tool::ToolExt as ThreadTriageToolExt;
use crate::engine::triage_facts::TriageRow;
use crate::engine::turn_end::expected_wake_decision::ExpectedWakeDecisionExt;
use crate::engine::turn_end::read_decision::{
    coding_agent_reply_is_the_users, parent_carries_read, TurnEndDecisionExt,
};
use crate::engine::turn_end::wake_decision::record_agent_wake_decision;
use crate::engine::types::{ChatImage, ProcessResult};
use crate::engine::{FollowUpUrgency, LucidosEngine, PreEmittedOrigin};
use crate::scheduler::user_tasks::TriggerRunGrants;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct ChatServiceImpl;

impl ChatServiceImpl {
    pub fn register(engine: &LucidosEngine) {
        engine.register_chat_port(Arc::new(Self));
    }
}

#[async_trait]
impl ChatPort for ChatServiceImpl {
    async fn follow_up_child_thread_for_tool(
        &self,
        engine: &Arc<LucidosEngine>,
        caller_thread_id: Uuid,
        child_thread_id: Uuid,
        message: &str,
        urgency: FollowUpUrgency,
    ) -> Result<FollowUpSummary, FollowUpToolError> {
        match engine
            .follow_up_child_thread(
                Some(caller_thread_id).into(),
                child_thread_id,
                message,
                None,
                None,
                None,
                urgency,
            )
            .await
        {
            Ok(ack) => Ok(FollowUpSummary {
                child_title: ack.child_title,
                delivery_description: ack.delivered_to.describe().to_string(),
                reach: ack.reach,
            }),
            Err(e @ ChildFollowUpError::NotYourChild(_)) => {
                Err(FollowUpToolError::NotYourChild(e.to_string()))
            }
            Err(e @ ChildFollowUpError::UnknownChild(_)) => {
                Err(FollowUpToolError::UnknownChild(e.to_string()))
            }
            Err(e @ ChildFollowUpError::ChildDiscarded(_)) => {
                Err(FollowUpToolError::ChildDiscarded(e.to_string()))
            }
            Err(e @ ChildFollowUpError::SelfTarget(_)) => {
                Err(FollowUpToolError::SelfTarget(e.to_string()))
            }
            Err(e) => Err(FollowUpToolError::Other(e.to_string())),
        }
    }

    async fn detach_child_thread_for_tool(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        child_thread_id: Uuid,
    ) -> Result<String, DetachToolError> {
        match engine
            .detach_child_thread(
                DetachCaller::Agent(Some(caller_thread_id)),
                child_thread_id,
                EventMeta::NONE,
            )
            .await
        {
            Ok(ack) => Ok(ack.child_title),
            Err(e @ (ChildDetachError::NotYourChild(_) | ChildDetachError::UnknownThread(_))) => {
                Err(DetachToolError::NotYourChildOrUnknown(e.to_string()))
            }
            Err(e) => Err(DetachToolError::Other(e.to_string())),
        }
    }

    async fn archive_as_agent_for_tool(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        target_thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentArchivePortAck, String> {
        match engine
            .archive_as_agent(Some(caller_thread_id), target_thread_id, actor)
            .await
        {
            Ok(AgentArchiveAck::Requested { thread_id }) => {
                Ok(AgentArchivePortAck::Requested { thread_id })
            }
            Ok(AgentArchiveAck::Archived(outcome)) => Ok(AgentArchivePortAck::Archived(outcome)),
            Err(e) => Err(e.to_string()),
        }
    }

    async fn execute_wake_parent_tool(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, String> {
        let decision = WakeDecision::from_tool_args(args)?;
        match WakeDuty::of_thread(&engine.pool, thread_id).await {
            WakeDuty::NoParent => {
                return Err("Error: this thread has no parent thread to wake.".to_string())
            }
            WakeDuty::Declared(mode) => return Ok(WakeDecision::declared_ack(mode)),
            WakeDuty::Decide => {}
        }
        record_agent_wake_decision(&engine.event_bus, thread_id, decision)
            .await
            .map_err(|e| format!("Error: recording the wake decision failed: {e}"))?;
        Ok(decision.ack().to_string())
    }

    async fn execute_triage_threads(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Result<String, String> {
        engine.execute_triage_threads(thread_id).await
    }

    async fn execute_apply_thread_triage(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, String> {
        engine.execute_apply_thread_triage(args, thread_id).await
    }

    async fn list_held_messages_json(
        &self,
        engine: &LucidosEngine,
        limit: i64,
    ) -> Result<String, String> {
        let held = engine
            .list_held_messages(limit)
            .await
            .map_err(|e| format!("Error: failed to list held messages: {e}"))?;
        serde_json::to_string(&held).map_err(|e| format!("Error: failed to serialise: {e}"))
    }

    async fn process_message_with_steps(
        &self,
        engine: &LucidosEngine,
        req: ProcessMessageRequest<'_>,
    ) -> Result<ProcessResult, BoxError> {
        engine
            .process_message_with_steps(
                req.user_message,
                req.model_override,
                req.app_context,
                req.file_context,
                req.reasoning_effort,
                req.provider_override,
                req.images,
                req.device_id,
                req.use_coding_agent,
                req.event_id,
                req.thread_id,
                req.conflict_change_id,
                req.repo_id,
                req.url_context,
                req.parent_thread_id,
                req.spawning_event_id,
                req.wake_mode,
                req.mode,
                req.cc_model,
                req.coding_agent,
                req.pre_emitted_origin,
                req.title,
                req.origin,
                req.voice_session_id,
                req.urgency,
                req.input_turn,
                req.hook_args,
            )
            .await
    }

    async fn process_trigger(
        &self,
        engine: &LucidosEngine,
        req: ProcessTriggerRequest<'_>,
    ) -> Result<ProcessResult, BoxError> {
        engine
            .process_trigger(
                req.trigger_id,
                req.trigger_name,
                req.slug,
                req.prompt,
                req.invocation,
                req.go_to_review,
                req.mcp_servers,
                req.model,
                req.reasoning_effort,
                req.provider,
                req.queue_entry_id,
                req.retry_of,
                req.target,
                req.actor_email,
            )
            .await
    }

    async fn process_orphan(
        &self,
        engine: &LucidosEngine,
        text: &str,
        images: Option<&[ChatImage]>,
        thread_id: Uuid,
        spawning_event_id: Option<Uuid>,
        mode: ActorMode,
        origin: Option<PreEmittedOrigin>,
        lane: OrphanLane,
    ) -> Result<ProcessResult, BoxError> {
        engine
            .process_orphan(
                text,
                images,
                thread_id,
                spawning_event_id,
                mode,
                origin,
                lane,
            )
            .await
    }

    fn clean_response(&self, engine: &LucidosEngine, content: &str) -> String {
        engine.clean_response(content)
    }

    fn describe_tool(
        &self,
        engine: &LucidosEngine,
        name: &str,
        args: &serde_json::Value,
    ) -> String {
        engine.describe_tool(name, args)
    }

    fn spawn_thread(
        &self,
        engine: &LucidosEngine,
        prompt: &str,
        parent_thread_id: Option<Uuid>,
        spawning_event_id: Option<Uuid>,
        wake_mode: Option<WakeMode>,
        child_thread_id: Uuid,
        pre_emitted_origin: Option<Uuid>,
        caller_title: Option<&str>,
        route: ResolvedModelSelection,
        origin: Option<MessageOrigin>,
        hook_args: HookArgs,
    ) -> Result<(Uuid, tokio::task::JoinHandle<()>), BoxError> {
        engine.spawn_thread(
            prompt,
            parent_thread_id,
            spawning_event_id,
            wake_mode,
            child_thread_id,
            pre_emitted_origin,
            caller_title,
            route,
            origin,
            hook_args,
        )
    }

    async fn continue_chat(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
        grants: TriggerRunGrants,
    ) -> Result<ContinueChatOutcome, BoxError> {
        engine.continue_chat(thread_id, actor, grants).await
    }

    fn spawn_chat_resume(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        engine_note: String,
        channel: EventChannel,
        actor: Option<MessageOrigin>,
        anchor: ChatResumeAnchor,
    ) -> ChatResumeFuture {
        engine.spawn_chat_resume(thread_id, engine_note, channel, actor, anchor)
    }

    fn spawn_held_message_release(&self, engine: &Arc<LucidosEngine>, thread_id: Uuid) {
        engine.spawn_held_message_release(thread_id);
    }

    async fn list_held_messages(
        &self,
        engine: &LucidosEngine,
        limit: i64,
    ) -> Result<Vec<HeldMessageSummary>, sqlx::Error> {
        engine.list_held_messages(limit).await
    }

    async fn detach_child_thread(
        &self,
        engine: &LucidosEngine,
        caller: DetachCaller,
        child_thread_id: Uuid,
        meta: EventMeta,
    ) -> Result<DetachAck, ChildDetachError> {
        engine
            .detach_child_thread(caller, child_thread_id, meta)
            .await
    }

    async fn follow_up_child_thread(
        &self,
        engine: &Arc<LucidosEngine>,
        caller: FollowUpCaller,
        child_thread_id: Uuid,
        message: &str,
        images: Option<Vec<ChatImage>>,
        event_id: Option<Uuid>,
        caller_workspace: Option<&str>,
        urgency: FollowUpUrgency,
    ) -> Result<FollowUpAck, ChildFollowUpError> {
        engine
            .follow_up_child_thread(
                caller,
                child_thread_id,
                message,
                images.as_deref(),
                event_id,
                caller_workspace,
                urgency,
            )
            .await
    }

    async fn archive_as_agent(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Option<Uuid>,
        target_thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentArchiveAck, AgentArchiveError> {
        engine
            .archive_as_agent(caller_thread_id, target_thread_id, actor)
            .await
    }

    async fn spawn_title_generation(&self, engine: &LucidosEngine, thread_id: &str) {
        engine.spawn_title_generation(thread_id).await
    }

    async fn generate_title_for_summary(
        &self,
        engine: &LucidosEngine,
        thread_id: Option<Uuid>,
        summary: &str,
    ) -> Result<String, BoxError> {
        let call = crate::engine::chat::title_call(engine).await;
        let capture = crate::engine::AuxCapture::for_thread_or_home(
            &engine.event_bus,
            thread_id,
            crate::engine::ContextPurpose::Title,
        );
        crate::engine::chat::generate_thread_title(&call, summary, None, &capture).await
    }

    async fn record_chat_settings(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        pick: ResolvedModelSelection,
        actor: Option<MessageOrigin>,
        require_ladder_pick: bool,
    ) -> Result<ChatSettingsOutcome, BoxError> {
        engine
            .record_chat_settings(thread_id, pick, actor, require_ladder_pick)
            .await
    }

    async fn mid_turn_override_differs(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        overrides: ResolvedModelSelection,
    ) -> Result<bool, sqlx::Error> {
        engine.mid_turn_override_differs(thread_id, overrides).await
    }

    async fn resolve_available_route_overrides(
        &self,
        pool: &PgPool,
        routes: &crate::runtime::intelligence_ladder::ModelRoutes,
        use_coding_agent: Option<bool>,
        thread_id: Option<Uuid>,
        exclude_event_id: Option<Uuid>,
        overrides: ResolvedModelSelection,
    ) -> ResolvedModelSelection {
        crate::engine::chat::process::resolve_available_route_overrides(
            pool,
            routes,
            use_coding_agent,
            thread_id,
            exclude_event_id,
            overrides,
        )
        .await
    }

    async fn workspace_prompt_footprint(
        &self,
        engine: &LucidosEngine,
    ) -> Result<WorkspacePromptFootprint, BoxError> {
        engine.workspace_prompt_footprint().await
    }

    async fn answer_lucidos_side_question(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<String, String> {
        engine
            .answer_lucidos_side_question(thread_id, question, images, deadline)
            .await
    }

    async fn start_hook_knowhow(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
    ) -> String {
        engine.start_hook_knowhow(thread_id, origin_id).await
    }

    async fn decide_chat_agent_read(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
        args: &serde_json::Value,
    ) -> Result<(bool, &'static str), String> {
        engine
            .decide_chat_agent_read(thread_id, origin_id, args)
            .await
    }

    async fn judge_prose_handoff(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        reply: &str,
    ) -> bool {
        crate::engine::turn_end::prose_handoff::judge_prose_handoff(engine, thread_id, reply).await
    }

    async fn gate_chat_turn_end(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
        read_decided: bool,
        reply: &str,
        finish: TurnFinish,
    ) {
        engine
            .gate_chat_turn_end(thread_id, origin_id, read_decided, reply, finish)
            .await
    }

    async fn gate_coding_agent_turn_end(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        has_changes: bool,
        session_start: Option<i64>,
    ) {
        engine
            .gate_coding_agent_turn_end(thread_id, has_changes, session_start)
            .await
    }

    async fn parent_carries_read_for_coding_agent(
        &self,
        pool: &PgPool,
        thread_id: Uuid,
        decision: ReadDecision,
    ) -> ReadCarry {
        parent_carries_read(
            pool,
            thread_id,
            decision,
            coding_agent_reply_is_the_users(pool, thread_id),
        )
        .await
    }

    async fn re_estimate_expected_wake(&self, engine: &LucidosEngine, thread_id: Uuid) {
        engine.re_estimate_expected_wake(thread_id).await
    }

    async fn refuse_card(
        &self,
        pool: &PgPool,
        thread_id: Uuid,
        tool_use_id: &str,
        card: crate::engine::permission::prepare::ResolvedCard<'_>,
        message: Option<&str>,
        round: Option<ChatRound<'_>>,
    ) -> Option<QuestionCardRefusal> {
        crate::engine::question_card_gate::refuse_card(
            pool,
            thread_id,
            tool_use_id,
            card,
            message,
            round,
        )
        .await
        .map(|refusal| {
            let debug = format!("{refusal:?}");
            QuestionCardRefusal {
                text: refusal.text(),
                debug,
            }
        })
    }

    fn archive_all_preflight(&self, rows: &[TriageRow]) -> ArchiveAllPreflight {
        crate::engine::thread_triage::archive_all::preflight(rows)
    }

    fn archive_all_completed_preflight(&self, rows: &[TriageRow]) -> ArchiveAllPreflight {
        crate::engine::thread_triage::archive_all::completed_preflight(rows)
    }

    fn archive_all_refusal_kept_slug(&self, body: &serde_json::Value) -> &'static str {
        crate::engine::thread_triage::archive_all::refusal_kept_slug(body)
    }

    fn archive_all_still_safe(
        &self,
        rows: &[TriageRow],
        confirmed: &[Uuid],
    ) -> (Vec<Uuid>, Vec<KeptThread>) {
        crate::engine::thread_triage::archive_all::still_safe(rows, confirmed)
    }

    fn start_successor_session(&self, engine: &Arc<LucidosEngine>, thread_id: Uuid) {
        engine.start_successor_session(thread_id);
    }

    async fn resume_failed_input(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        message: &str,
    ) -> String {
        crate::engine::successor::resume_failed_input(engine, thread_id, message).await
    }

    fn spawn_parked_hook_start_answer(&self, engine: Arc<LucidosEngine>, thread_id: Uuid) {
        crate::engine::chat::process::parked_hook_starts::spawn_answer(engine, thread_id);
    }
}
