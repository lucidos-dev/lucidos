//! Root `AgentHost` implementation wiring together `lucidos-agent-loop`,
//! `lucidos-chat`, `lucidos-agent-session`, `lucidos-tools`, and `lucidos-api`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lucidos_engine::core::ResolvedModelSelection;
use lucidos_engine::engine::ports::agent_session::AgentSessionPort;
use lucidos_engine::engine::ports::chat::{ChatPort, ProcessMessageRequest, ProcessTriggerRequest};
use lucidos_engine::engine::ports::tools::ToolRegistryPort;
use lucidos_engine::engine::session_claim::SpawnClaim;
use lucidos_engine::engine::session_copy::{SessionCopy, SideQuestionFailure};
use lucidos_engine::engine::thread_events::EngineReason;
use lucidos_engine::engine::types::SpawnAgentThreadParams;
use lucidos_engine::engine::{
    agent_host::{AgentHost, SettleTerminal},
    resume_anchor::{ChatResumeAnchor, ChatResumeFuture, ContinueChatOutcome},
    thread_events::{ActorMode, EventChannel, MessageOrigin, RetryOf, TriggerInvocation, WakeMode},
    types::{AppContext, ChatImage, InputAnswered, ProcessResult, StopReason, UrlContext},
    ApplyClaim, FollowUpUrgency, Implementer, InjectedPrompt, InputTurn, LiveSessionInfo,
    LucidosEngine, PreEmittedOrigin,
};
use lucidos_engine::runtime::CodingAgent;
use lucidos_engine::tokio_util::sync::CancellationToken;
use lucidos_engine::triggers::continue_key::FireTarget;
use tokio::sync::oneshot;
use uuid::Uuid;

pub struct EngineAgentHost;

fn chat_port(engine: &LucidosEngine) -> &Arc<dyn ChatPort> {
    engine
        .chat_port()
        .expect("ChatPort is not registered on LucidosEngine; call chat_wiring::register(&engine)")
}

fn agent_session_port(engine: &LucidosEngine) -> &Arc<dyn AgentSessionPort> {
    engine.agent_session_port().expect(
        "AgentSessionPort is not registered on LucidosEngine; call agent_session_wiring::register(&engine)",
    )
}

fn tools_port(engine: &LucidosEngine) -> &Arc<dyn ToolRegistryPort> {
    engine.tool_registry_port().expect(
        "ToolRegistryPort is not registered on LucidosEngine; call tools_wiring::register(&engine)",
    )
}

#[lucidos_scheduler::async_trait::async_trait]
impl AgentHost for EngineAgentHost {
    async fn answer_coding_agent_command(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        request_id: Uuid,
        command: lucidos_engine::engine::thread_events::CodingAgentCommand,
        agent: CodingAgent,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        lucidos_agent_loop::engine::agent_sign_in::answer_command(
            engine, thread_id, request_id, command, agent,
        )
        .await
    }

    fn spawn_successor_start(&self, engine: &Arc<LucidosEngine>, thread_id: Uuid) {
        chat_port(engine).start_successor_session(engine, thread_id);
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_hardening(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        worktree_path: PathBuf,
        branch_name: String,
        auto_apply_change_id: Option<Uuid>,
        batch_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) {
        lucidos_agent_loop::engine::coding_agent::spawn_hardening_session(
            engine,
            thread_id,
            worktree_path,
            branch_name,
            auto_apply_change_id,
            batch_id,
            actor,
        );
    }

    fn spawn_merge_session(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        claim: ApplyClaim,
        description: &str,
    ) {
        lucidos_agent_loop::engine::coding_agent::spawn_merge_session(
            engine,
            thread_id,
            claim,
            description,
        );
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_merge_session_tier2(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        claim: &ApplyClaim,
        thread_hold: SpawnClaim,
        worktree_path: &Path,
        branch_name: &str,
        description: &str,
        resume_token: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        lucidos_agent_loop::engine::coding_agent::run_merge_session_tier2(
            engine,
            thread_id,
            claim,
            thread_hold,
            worktree_path,
            branch_name,
            description,
            resume_token,
        )
        .await
    }

    fn spawn_held_message_release(&self, engine: &Arc<LucidosEngine>, thread_id: Uuid) {
        chat_port(engine).spawn_held_message_release(engine, thread_id);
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
        chat_port(engine).spawn_chat_resume(engine, thread_id, engine_note, channel, actor, anchor)
    }

    fn spawn_hook_input_answer(&self, engine: &Arc<LucidosEngine>, thread_id: Uuid) {
        chat_port(engine).spawn_parked_hook_start_answer(engine.clone(), thread_id);
    }

    fn spawn_remote_start_answer(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        choice: Option<lucidos_engine::engine::permission::PermissionChoice>,
        actor: Option<MessageOrigin>,
    ) {
        agent_session_port(engine).spawn_remote_start_answer(engine, thread_id, choice, actor);
    }

    async fn continue_chat(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
        grants: lucidos_engine::scheduler::user_tasks::TriggerRunGrants,
    ) -> Result<ContinueChatOutcome, Box<dyn std::error::Error + Send + Sync>> {
        chat_port(engine)
            .continue_chat(engine, thread_id, actor, grants)
            .await
    }

    async fn stop_agent(
        &self,
        engine: &Arc<LucidosEngine>,
        reason: StopReason,
        thread_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        lucidos_agent_loop::engine::coding_agent::stop_agent(engine, reason, thread_id, actor).await
    }

    async fn interrupt_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
        terminal: SettleTerminal,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        lucidos_agent_loop::engine::coding_agent::interrupt_agent(
            engine, thread_id, actor, terminal,
        )
        .await
    }

    async fn stop_turn_for_hold(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> bool {
        lucidos_agent_loop::engine::coding_agent::stop_turn_for_hold(engine, thread_id, actor).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_message_with_steps(
        &self,
        engine: &LucidosEngine,
        user_message: &str,
        model_override: Option<&str>,
        app_context: Option<AppContext>,
        file_context: Option<String>,
        reasoning_effort: Option<&str>,
        provider_override: Option<&str>,
        images: Option<&[ChatImage]>,
        device_id: Option<&str>,
        use_coding_agent: Option<bool>,
        event_id: Option<&str>,
        thread_id: Option<Uuid>,
        conflict_change_id: Option<Uuid>,
        repo_id: Option<&str>,
        url_context: Option<UrlContext>,
        parent_thread_id: Option<Uuid>,
        spawning_event_id: Option<Uuid>,
        wake_mode: Option<WakeMode>,
        mode: ActorMode,
        cc_model: Option<&str>,
        coding_agent: Option<CodingAgent>,
        pre_emitted_origin: Option<PreEmittedOrigin>,
        title: Option<&str>,
        origin: Option<MessageOrigin>,
        voice_session_id: Option<Uuid>,
        urgency: FollowUpUrgency,
        input_turn: Option<InputTurn>,
        hook_args: Option<&lucidos_engine::core::event_hooks::HookArgs>,
    ) -> Result<ProcessResult, Box<dyn std::error::Error + Send + Sync>> {
        chat_port(engine)
            .process_message_with_steps(
                engine,
                ProcessMessageRequest {
                    user_message,
                    model_override,
                    app_context,
                    file_context,
                    reasoning_effort,
                    provider_override,
                    images,
                    device_id,
                    use_coding_agent,
                    event_id,
                    thread_id,
                    conflict_change_id,
                    repo_id,
                    url_context,
                    parent_thread_id,
                    spawning_event_id,
                    wake_mode,
                    mode,
                    cc_model,
                    coding_agent,
                    pre_emitted_origin,
                    title,
                    origin,
                    voice_session_id,
                    urgency,
                    input_turn,
                    hook_args,
                },
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_trigger(
        &self,
        engine: &LucidosEngine,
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
    ) -> Result<ProcessResult, Box<dyn std::error::Error + Send + Sync>> {
        chat_port(engine)
            .process_trigger(
                engine,
                ProcessTriggerRequest {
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
                },
            )
            .await
    }

    async fn process_orphan_chain(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        initial_orphans: Vec<InjectedPrompt>,
    ) {
        lucidos_api_threads::process_orphan_chain(engine.clone(), thread_id, initial_orphans).await
    }

    async fn abandon_background_tasks(&self, engine: &LucidosEngine, thread_id: Uuid, why: &str) {
        agent_session_port(engine)
            .abandon_background_tasks(engine, thread_id, why)
            .await
    }

    async fn re_estimate_expected_wake(&self, engine: &LucidosEngine, thread_id: Uuid) {
        chat_port(engine)
            .re_estimate_expected_wake(engine, thread_id)
            .await
    }

    async fn auto_apply_proposed_change(
        &self,
        engine: &Arc<LucidosEngine>,
        request_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        lucidos_agent_loop::engine::coding_agent::auto_apply_proposed_change(
            engine, request_id, actor,
        )
        .await
    }

    fn spawn_apply_after_session_harden(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        change_id: Uuid,
        batch_id: Option<Uuid>,
        answered: oneshot::Receiver<InputAnswered>,
        actor: Option<MessageOrigin>,
    ) {
        lucidos_agent_loop::engine::coding_agent::spawn_apply_after_session_harden(
            engine, thread_id, change_id, batch_id, answered, actor,
        )
    }

    async fn redecide_branch_work(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        branch_name: &str,
        repo_root: &Path,
        origin: Option<MessageOrigin>,
        finished: bool,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        lucidos_agent_loop::engine::agent_recovery::redecide_branch_work(
            engine,
            thread_id,
            branch_name,
            repo_root,
            origin,
            finished,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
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
        hook_args: lucidos_engine::core::event_hooks::HookArgs,
    ) -> Result<(Uuid, tokio::task::JoinHandle<()>), Box<dyn std::error::Error + Send + Sync>> {
        chat_port(engine).spawn_thread(
            engine,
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

    async fn run_agent_thread_spawn(
        &self,
        engine: &Arc<LucidosEngine>,
        params: SpawnAgentThreadParams,
        thread_id: Uuid,
    ) {
        lucidos_agent_loop::engine::coding_agent::run_agent_thread_spawn(engine, params, thread_id)
            .await
    }

    fn spawn_engine_coding_turn_or_else(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        prompt: String,
        title: Option<String>,
        reason: EngineReason,
        on_failure: Box<dyn FnOnce(&str) + Send + 'static>,
    ) {
        agent_session_port(engine)
            .spawn_engine_coding_turn_or_else(engine, thread_id, prompt, title, reason, on_failure)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_engine_coding_turn_as(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        prompt: String,
        title: Option<String>,
        origin: MessageOrigin,
        implementer: Implementer,
        on_failure: Box<dyn FnOnce(&str) + Send + 'static>,
    ) {
        agent_session_port(engine).spawn_engine_coding_turn_as(
            engine,
            thread_id,
            prompt,
            title,
            origin,
            implementer,
            on_failure,
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_now_success(
        &self,
        engine: &Arc<LucidosEngine>,
        claim: &ApplyClaim,
        thread_id: Uuid,
        requires_restart: bool,
        client_update: bool,
        pre_sha: &str,
        post_sha: &str,
        worktree_path: &Path,
        repo_root: &Path,
        branch_name: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<
        (Vec<String>, lucidos_engine::engine::BuildRequest),
        Box<dyn std::error::Error + Send + Sync>,
    > {
        agent_session_port(engine)
            .apply_now_success(
                engine,
                claim,
                thread_id,
                requires_restart,
                client_update,
                pre_sha,
                post_sha,
                worktree_path,
                repo_root,
                branch_name,
                actor,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_in_place_conflict_recovery(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        claim: ApplyClaim,
        session: LiveSessionInfo,
        branch_name: String,
        repo_root: PathBuf,
        requires_restart: bool,
        client_update: bool,
        actor: Option<MessageOrigin>,
    ) {
        agent_session_port(engine).spawn_in_place_conflict_recovery(
            engine,
            thread_id,
            claim,
            session,
            branch_name,
            repo_root,
            requires_restart,
            client_update,
            actor,
        )
    }

    async fn session_copy(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Result<SessionCopy, SideQuestionFailure> {
        agent_session_port(engine)
            .session_copy(engine, thread_id)
            .await
    }

    async fn settle_unclaimed_running_thread(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
        terminal: SettleTerminal,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        lucidos_engine::engine::ports::agent_session::settle_unclaimed_running_thread(
            engine, thread_id, actor, terminal,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_direct_agent(
        &self,
        engine: &LucidosEngine,
        claim: &mut SpawnClaim,
        request_id: Uuid,
        user_message: &str,
        user_images: Option<&[ChatImage]>,
        origin_id: Uuid,
        carried_event_ids: &[Uuid],
        spawning_event_id: Option<Uuid>,
        cancel_token: &CancellationToken,
        conflict: Option<&ApplyClaim>,
        recovery_worktree: Option<(PathBuf, String)>,
        repo_id: Option<String>,
        system_prompt_override: Option<String>,
        resume_session_id: Option<String>,
        cc_model: Option<String>,
        cc_reasoning_effort: Option<String>,
        resume_worktree_path: Option<PathBuf>,
    ) -> Result<ProcessResult, Box<dyn std::error::Error + Send + Sync>> {
        agent_session_port(engine)
            .run_direct_agent(
                engine,
                claim,
                request_id,
                user_message,
                user_images,
                origin_id,
                carried_event_ids,
                spawning_event_id,
                cancel_token,
                conflict,
                recovery_worktree,
                repo_id,
                system_prompt_override,
                resume_session_id,
                cc_model,
                cc_reasoning_effort,
                resume_worktree_path,
            )
            .await
    }

    async fn continue_input_for_reason(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        reason: Option<&str>,
    ) -> String {
        lucidos_agent_loop::engine::agent_recovery::continue_input_for_reason(
            engine.pool(),
            engine.workspace_path(),
            thread_id,
            reason,
        )
        .await
    }

    async fn continue_retry_input(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        reason: Option<&str>,
    ) -> String {
        lucidos_agent_loop::engine::agent_recovery::continue_retry_input(
            engine.pool(),
            engine.workspace_path(),
            thread_id,
            reason,
        )
        .await
    }

    async fn resume_failed_input(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        message: &str,
    ) -> String {
        chat_port(engine)
            .resume_failed_input(engine, thread_id, message)
            .await
    }

    async fn installed_plugin_summaries(
        &self,
        engine: &LucidosEngine,
        pool: &sqlx::PgPool,
    ) -> Result<
        Vec<lucidos_engine::core::plugin_marketplaces::InstalledPluginSummary>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        tools_port(engine)
            .installed_plugin_summaries(pool, engine.workspace_path())
            .await
    }
}
