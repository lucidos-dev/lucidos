use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::agent_sandbox::Sandbox;
use crate::engine::agent_permission::{self, PermissionPromptContext};
use crate::engine::command_guard::{self, SecretPaths};
use crate::engine::command_permission;
use crate::engine::mcp_permission;
use crate::engine::permission::batch;
use crate::engine::permission::standing_deny;
use crate::engine::permission::tool_grants::AnsweredBy;
use crate::engine::permission::{PermissionRequest, Resolution};
use crate::engine::thread_events::{AllowScope, EventMeta, MessageOrigin};
use crate::mcp::McpManager;
use crate::ports::guard::{
    BatchError, BatchItemRequest, BoxError, Catastrophe, CodingAgentPermissionInput,
    CommandCheckpointOrigin, CommandGuardCtx, CommandKind, CommandSite, GuardDecision, GuardHost,
    GuardService, McpAsk, McpManagerHandle, PendingCheckpoint, PermissionPromptOutcome,
    StaticVerdict, TrustedHeads,
};
use crate::triggers::TriggerConfig;

/// Live implementation of [`GuardService`] backed by `lucidos-guard`.
pub struct LiveGuardService {
    host: Arc<dyn GuardHost>,
    mcp: Arc<McpManager>,
}

impl LiveGuardService {
    pub fn new(host: Arc<dyn GuardHost>, mcp: Arc<McpManager>) -> Self {
        Self { host, mcp }
    }

    pub fn host(&self) -> &Arc<dyn GuardHost> {
        &self.host
    }

    pub fn mcp(&self) -> &Arc<McpManager> {
        &self.mcp
    }

    fn secret_paths(&self, sandbox: Option<&Sandbox>) -> SecretPaths {
        sandbox
            .map(|s| SecretPaths::for_sandbox(s, self.host.workspace_path()))
            .unwrap_or_else(SecretPaths::conservative)
    }
}

#[async_trait::async_trait]
impl GuardService for LiveGuardService {
    fn mcp_manager(&self) -> Arc<dyn McpManagerHandle> {
        self.mcp.clone()
    }

    async fn command_guard_decision(
        &self,
        ctx: &mut CommandGuardCtx<'_>,
        tool_name: &str,
        input: &Value,
        thread_id: Uuid,
        tool_use_id: &str,
        meta: &EventMeta,
        cancel_token: &CancellationToken,
        sandbox: Option<&Sandbox>,
    ) -> GuardDecision {
        let paths = self.secret_paths(sandbox);
        command_permission::command_guard_decision(
            self.host.as_ref(),
            ctx,
            tool_name,
            input,
            thread_id,
            tool_use_id,
            meta,
            cancel_token,
            &paths,
        )
        .await
    }

    async fn finalize_command_checkpoint(
        &self,
        pending: PendingCheckpoint,
        thread_id: Uuid,
        meta: &EventMeta,
    ) {
        command_permission::finalize_command_checkpoint(
            self.host.as_ref(),
            pending,
            thread_id,
            meta,
        )
        .await;
    }

    async fn undo_command_checkpoint(
        &self,
        checkpoint_id: &str,
        origin: CommandCheckpointOrigin,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        command_permission::undo_command_checkpoint(
            self.host.as_ref(),
            checkpoint_id,
            origin,
            actor,
        )
        .await
    }

    async fn command_checkpoint_origin(
        &self,
        checkpoint_id: &str,
    ) -> Result<Option<CommandCheckpointOrigin>, String> {
        command_permission::command_checkpoint_origin(self.host.pool(), checkpoint_id).await
    }

    async fn resolve_command_permission(
        &self,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        always_deny: bool,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> Result<bool, String> {
        command_permission::resolve_command_permission(
            self.host.as_ref(),
            request_id,
            allowed,
            persist_scope,
            always_deny,
            answered_by,
            log_context,
        )
        .await
    }

    async fn resolve_pending_command_permissions_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        command_permission::resolve_pending_command_permissions_as_superseded(
            self.host.pool(),
            self.host.event_bus(),
            self.host.pending_command_permission(),
            thread_id,
            actor,
        )
        .await;
    }

    async fn ask_mcp_permission(
        &self,
        server_id: &str,
        server_name: &str,
        tool: &str,
        namespaced_tool: &str,
        args: &Value,
        arguments_summary: &str,
        thread_id: Uuid,
        tool_use_id: &str,
        meta: &EventMeta,
        cancel_token: &CancellationToken,
    ) -> McpAsk {
        mcp_permission::ask_mcp_permission(
            self.host.as_ref(),
            server_id,
            server_name,
            tool,
            namespaced_tool,
            args,
            arguments_summary,
            thread_id,
            tool_use_id,
            meta,
            cancel_token,
        )
        .await
    }

    async fn resolve_mcp_permission(
        &self,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> bool {
        mcp_permission::resolve_mcp_permission(
            self.host.as_ref(),
            request_id,
            allowed,
            persist_scope,
            answered_by,
            log_context,
        )
        .await
    }

    async fn resolve_pending_mcp_permissions_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        mcp_permission::resolve_pending_mcp_permissions_as_superseded(
            self.host.pool(),
            self.host.event_bus(),
            self.host.pending_mcp_permission(),
            thread_id,
            actor,
        )
        .await;
    }

    async fn trigger_of_thread(&self, thread_id: Uuid) -> Option<TriggerConfig> {
        mcp_permission::trigger_of_thread(self.host.as_ref(), thread_id).await
    }

    async fn recheck_parked_commands(&self) {
        crate::engine::command_recheck::recheck_parked_commands(
            self.host.as_ref(),
            crate::engine::command_recheck::RecheckCause::Scheduled,
        )
        .await;
    }

    async fn recheck_after_judge_change(&self) {
        crate::engine::judge_recheck::recheck_after_judge_change(self.host.as_ref()).await;
    }

    async fn notify_unlisted_trigger_mcp_call(
        &self,
        thread_id: Uuid,
        trigger: Option<&TriggerConfig>,
        server_name: &str,
    ) {
        mcp_permission::notify_unlisted_trigger_mcp_call(
            self.host.as_ref(),
            thread_id,
            trigger,
            server_name,
        )
        .await;
    }

    async fn prompt_coding_agent_permission(
        &self,
        worktree_path: Option<&Path>,
        request: CodingAgentPermissionInput,
    ) -> PermissionPromptOutcome {
        agent_permission::prompt_coding_agent_permission(
            PermissionPromptContext {
                pool: self.host.pool(),
                event_bus: self.host.event_bus(),
                pending: self.host.pending_agent_permission(),
                workspace_path: self.host.workspace_path(),
                worktree_path,
                registry: self.host.tool_registry(),
                host: Some(self.host.as_ref()),
            },
            request,
        )
        .await
    }

    async fn resolve_coding_agent_permission(
        &self,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        always_deny: bool,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> Result<bool, String> {
        agent_permission::resolve_coding_agent_permission(
            self.host.as_ref(),
            request_id,
            allowed,
            persist_scope,
            always_deny,
            answered_by,
            log_context,
        )
        .await
    }

    async fn resolve_pending_permissions_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        agent_permission::resolve_pending_permissions_as_superseded(
            self.host.pool(),
            self.host.event_bus(),
            self.host.pending_agent_permission(),
            thread_id,
            actor,
        )
        .await;
    }

    async fn resolve_pending_permissions_as_session_ended(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        agent_permission::resolve_pending_permissions_as_session_ended(
            self.host.pool(),
            self.host.event_bus(),
            self.host.pending_agent_permission(),
            thread_id,
            actor,
        )
        .await;
    }

    async fn emit_coding_agent_permission_resolved(
        &self,
        thread_id: Uuid,
        request_id: String,
        allowed: bool,
        reason: Option<String>,
        persist_scope: Option<AllowScope>,
        standing_deny: Option<String>,
        meta: EventMeta,
        log_context: &str,
    ) {
        agent_permission::emit_coding_agent_permission_resolved(
            self.host.event_bus(),
            thread_id,
            request_id,
            allowed,
            reason,
            persist_scope,
            standing_deny,
            meta,
            log_context,
        )
        .await;
    }

    async fn open_question_refusal(&self, thread_id: Uuid) -> Option<&'static str> {
        agent_permission::open_question_refusal(self.host.pool(), thread_id).await
    }

    async fn has_pending_permission_card(&self, thread_id: Uuid) -> Result<bool, sqlx::Error> {
        agent_permission::has_pending_permission_card(self.host.pool(), thread_id).await
    }

    async fn raise_batch(
        &self,
        raiser: Uuid,
        requests: &[BatchItemRequest],
    ) -> Result<String, BatchError> {
        batch::raise_batch(
            self.host.event_bus(),
            self.host.trigger_configs(),
            raiser,
            requests,
        )
        .await
    }

    fn run_batch(
        &self,
        raiser: Uuid,
        request: PermissionRequest,
        resolution: Resolution,
        actor: Option<MessageOrigin>,
    ) -> futures::future::BoxFuture<'static, ()> {
        batch::run_batch(self.host.clone(), raiser, request, resolution, actor)
    }

    async fn standing_deny_refusal_for(&self, kind: CommandKind, command: &str) -> Option<String> {
        standing_deny::refusal_for(self.host.pool(), kind, command).await
    }

    async fn standing_deny_record(
        &self,
        thread_id: Uuid,
        pattern: String,
        by: AnsweredBy,
    ) -> Result<(), BoxError> {
        standing_deny::record(self.host.event_bus(), thread_id, pattern, by).await
    }

    fn review_side_effect_refusal(&self, command: &str) -> Option<&'static str> {
        command_guard::review_side_effect_refusal(command)
    }

    fn catastrophic_reason_for_command_at(
        &self,
        command: &str,
        cwd: Option<&Path>,
    ) -> Option<Catastrophe> {
        command_guard::catastrophic_reason_for_command_at(command, cwd)
    }

    fn command_reads_secret(&self, command: &str) -> bool {
        command_guard::command_reads_secret(command)
    }

    fn tool_reads_secret(
        &self,
        sandbox: Option<&Sandbox>,
        workspace: &Path,
        tool_name: &str,
        args: &Value,
    ) -> bool {
        let Some(text) = command_guard::command_text(tool_name, args) else {
            return false;
        };
        let paths = sandbox
            .map(|s| SecretPaths::for_sandbox(s, workspace))
            .unwrap_or_else(SecretPaths::conservative);
        paths.tool(tool_name, text)
    }

    fn static_classify(
        &self,
        tool_name: &str,
        args: &Value,
        site: CommandSite<'_>,
    ) -> StaticVerdict {
        command_guard::static_classify(tool_name, args, site)
    }

    fn grants_nothing_by_name(&self, head: &str) -> bool {
        command_guard::grants_nothing_by_name(head)
    }

    fn command_text<'a>(&self, tool_name: &str, args: &'a Value) -> Option<&'a str> {
        command_guard::command_text(tool_name, args)
    }

    fn extract_unsettled_trigger_program_pattern(
        &self,
        tool: &str,
        args: &Value,
        workspace_path: &Path,
    ) -> Option<String> {
        let command = command_guard::command_text(tool, args)?;
        let site = CommandSite::Workspace(workspace_path);
        let paths = SecretPaths::conservative();
        if matches!(
            command_guard::static_classify_with_paths(
                tool,
                args,
                site,
                &TrustedHeads::NONE,
                &paths,
            ),
            StaticVerdict::Settled(_)
        ) {
            return None;
        }
        command_permission::trigger_program_pattern(tool, command, site, &paths)
    }
}
