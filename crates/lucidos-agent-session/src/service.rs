//! `AgentSessionPort` implementation for `lucidos-agent-session` (Wave D).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::engine::agent_session::apply_now::ApplyNowExt;
use crate::engine::agent_session::background_task::BackgroundTaskExt;
use crate::engine::agent_session::confinement_run::ConfinementRunExt;
use crate::engine::agent_session::external_edits;
use crate::engine::agent_session::external_watchdog;
use crate::engine::agent_session::run_session::run::RunAgentSessionExt;
use crate::engine::agent_session::runtime_helpers::RuntimeHelpersExt;
use crate::engine::agent_session::side_question::AgentSessionSideQuestionExt;
use crate::engine::agent_session::spawn_gate::metered_billing;
use crate::engine::agent_session::spawn_gate::remote_start::{self, RemoteStartGateExt};
use crate::engine::agent_session::spawn_gate::trigger_start;
use crate::engine::agent_session::withdraw::WithdrawExt;
use crate::engine::bash_background::CompletionDelivery;
use crate::engine::change_ops::apply_claim::ApplyClaim;
use crate::engine::change_ops::LiveSessionInfo;
use crate::engine::pending_handoff::Implementer;
use crate::engine::permission::PermissionChoice;
use crate::engine::ports::agent_session::{
    AgentSessionPort, AgentWaitAnswer, Asking, BackgroundTaskStart, ConfinementRun, IdleAnchor,
};
use crate::engine::session_claim::SpawnClaim;
use crate::engine::session_copy::{SessionCopy, SideQuestionFailure};
use crate::engine::thread_events::{EngineReason, MessageOrigin};
use crate::engine::types::{ChatImage, ProcessResult};
use crate::engine::{BuildRequest, LucidosEngine};
use crate::runtime::InputWithdrawal;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct AgentSessionServiceImpl;

impl AgentSessionServiceImpl {
    pub fn register(engine: &LucidosEngine) {
        engine.register_agent_session_port(Arc::new(Self));
    }
}

#[async_trait]
impl AgentSessionPort for AgentSessionServiceImpl {
    async fn apply_now(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<i64>, BoxError> {
        engine.apply_now(thread_id, actor).await
    }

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
        engine.spawn_in_place_conflict_recovery(
            thread_id,
            claim,
            session,
            branch_name,
            repo_root,
            requires_restart,
            client_update,
            actor,
        );
    }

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
    ) -> Result<(Vec<String>, BuildRequest), BoxError> {
        engine
            .apply_now_success(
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

    async fn reset_worktree_and_idle(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        worktree_path: &Path,
        session_branch: &str,
    ) {
        engine
            .reset_worktree_and_idle(thread_id, worktree_path, session_branch)
            .await;
    }

    async fn start_background_task_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        command: &str,
        description: Option<&str>,
        timeout_secs: Option<u64>,
        delivery: CompletionDelivery,
    ) -> Result<BackgroundTaskStart, String> {
        engine
            .start_background_task_for_agent(
                thread_id,
                command,
                description,
                timeout_secs,
                delivery,
            )
            .await
    }

    async fn background_task_output_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        task_id: &str,
    ) -> Result<String, String> {
        engine
            .background_task_output_for_agent(thread_id, task_id)
            .await
    }

    async fn background_task_wait_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        task_id: &str,
        max_secs: Option<u64>,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentWaitAnswer, String> {
        engine
            .background_task_wait_for_agent(thread_id, task_id, max_secs, actor)
            .await
    }

    async fn stop_background_task_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        task_id: &str,
    ) -> Result<String, String> {
        engine
            .stop_background_task_for_agent(thread_id, task_id)
            .await
    }

    async fn abandon_background_tasks(&self, engine: &LucidosEngine, thread_id: Uuid, why: &str) {
        engine.abandon_background_tasks(thread_id, why).await;
    }

    fn start_background_task_reaper(&self, engine: &Arc<LucidosEngine>) {
        engine.start_background_task_reaper();
    }

    async fn run_confinement_tests_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        asking: Asking<'_>,
    ) -> Result<ConfinementRun, String> {
        engine
            .run_confinement_tests_for_agent(thread_id, asking)
            .await
    }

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
    ) -> Result<ProcessResult, BoxError> {
        engine
            .run_direct_agent(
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

    async fn emit_automated_prompt(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        prompt: &str,
        reason: EngineReason,
    ) -> Result<Uuid, BoxError> {
        engine
            .emit_automated_prompt(thread_id, prompt, reason)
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
        engine.spawn_engine_coding_turn_or_else(thread_id, prompt, title, reason, on_failure);
    }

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
        engine.spawn_engine_coding_turn_as(
            thread_id,
            prompt,
            title,
            origin,
            implementer,
            on_failure,
        );
    }

    async fn ask_side_question(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        side_question_id: Uuid,
        question: &str,
        image_hashes: &[String],
        actor: MessageOrigin,
    ) -> Result<String, SideQuestionFailure> {
        engine
            .ask_side_question(thread_id, side_question_id, question, image_hashes, actor)
            .await
    }

    async fn dismiss_side_question(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        side_question_id: Uuid,
        actor: MessageOrigin,
    ) -> Result<(), SideQuestionFailure> {
        engine
            .dismiss_side_question(thread_id, side_question_id, actor)
            .await
    }

    async fn recover_unsettled_side_questions(&self, engine: &LucidosEngine) {
        engine.recover_unsettled_side_questions().await;
    }

    async fn session_copy(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Result<SessionCopy, SideQuestionFailure> {
        engine.session_copy(thread_id).await
    }

    fn spawn_remote_start_answer(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        choice: Option<PermissionChoice>,
        actor: Option<MessageOrigin>,
    ) {
        engine.spawn_remote_start_answer(thread_id, choice, actor);
    }

    async fn begin_allowed_starts_on_startup(&self, engine: &Arc<LucidosEngine>) {
        remote_start::begin_allowed_starts_on_startup(engine).await;
        trigger_start::recover_answers(engine).await;
        metered_billing::recover_answers(engine).await;
    }

    async fn settle_trigger_start_answer(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        card_id: &str,
    ) {
        trigger_start::settle_answer(engine, thread_id, card_id).await;
    }

    async fn settle_metered_billing_answer(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        card_id: &str,
    ) {
        metered_billing::settle_answer(engine, thread_id, card_id).await;
    }

    async fn gate_metered_billing_admission(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
        coding_agent: crate::runtime::CodingAgent,
        model: Option<&str>,
        explicit_effort: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        metered_billing::gate_holding_turn_start(
            engine,
            thread_id,
            origin_id,
            coding_agent,
            model,
            explicit_effort,
        )
        .await
        .map(|_| ())
    }

    async fn retire_open_metered_billing_card(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        new_model: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        metered_billing::retire_open_for_model_change(engine, thread_id, new_model, actor).await
    }

    async fn withdraw_coding_agent_input(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        input_event_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> InputWithdrawal {
        engine
            .withdraw_coding_agent_input(thread_id, input_event_id, actor)
            .await
    }

    fn spawn_external_watchdog(&self, engine: &LucidosEngine) -> tokio::task::JoinHandle<()> {
        external_watchdog::spawn_external_watchdog(engine)
    }

    async fn worktree_serves_branch(
        &self,
        repo_root: &Path,
        worktree_path: &Path,
        tracked_branch: &str,
        anchor: &IdleAnchor,
    ) -> bool {
        external_edits::worktree_serves_branch(repo_root, worktree_path, tracked_branch, anchor)
            .await
    }

    async fn external_edits_for_recovery_head_sha(&self, worktree_path: &Path) -> Option<String> {
        external_edits::git_head_sha(worktree_path).await
    }
}
