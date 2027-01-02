//! `ToolRegistryPort` implementation registered at boot by
//! `lucidos-engine-bin/src/wiring/tools.rs`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use crate::core::email::mailbox::MailboxRequest;
use crate::core::plugin_marketplaces::InstalledPluginSummary;
use crate::core::ArtifactManager;
use crate::engine::event_bus::{ArtifactWriter, EventBus};
use crate::engine::pending_answers::PendingCaptures;
use crate::engine::pending_plugins::{PendingInstallsMap, PendingUninstallsMap};
use crate::engine::ports::chat::ContextMode;
use crate::engine::ports::tools::{
    ConfirmedInstall, ConfirmedUninstall, EditFileArgs, FileEditResult, FindHit,
    MarketplaceRegistration, MarketplaceRemoval, MarketplaceWriteError, PluginOwner,
    ProposedUpstream, ToolExecutionOutcome, ToolRegistryPort, TurnCapabilities,
};
use crate::engine::summary_tree::recall::SearchHit;
use crate::engine::summary_tree::view::NodeId;
use crate::engine::thread_events::MessageOrigin;
use crate::engine::todo_state::TodoSnapshot;
use crate::engine::tools::bash::BashExt;
use crate::engine::tools::capabilities::CapabilitiesExt;
use crate::engine::tools::email::EmailExt;
use crate::engine::tools::files::DataFileEditExt;
use crate::engine::tools::import::ImportExt;
use crate::engine::tools::memory::MemoryExt;
use crate::engine::tools::plugins::marketplaces::MarketplacesExt;
use crate::engine::tools::recall::RecallExt;
use crate::engine::tools::todo::TodoExt;
use crate::engine::tools::widgets::WidgetFitExt;
use crate::engine::tools::ToolDispatchExt;
use crate::engine::LucidosEngine;
use crate::memory::CorrectionReply;
use crate::runtime::agent_sandbox::Sandbox;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct ToolsServiceImpl;

impl ToolsServiceImpl {
    pub fn register(engine: &LucidosEngine) {
        engine.register_tool_registry_port(Arc::new(Self));
    }
}

#[async_trait]
impl ToolRegistryPort for ToolsServiceImpl {
    async fn read_turn_capabilities(&self, engine: &LucidosEngine) -> TurnCapabilities {
        engine.read_turn_capabilities().await
    }

    async fn execute_tool(
        &self,
        engine: &LucidosEngine,
        name: &str,
        args: &serde_json::Value,
        extraction_ctx: &str,
        request_id: Uuid,
        device_id: Option<&str>,
        thread_id: Uuid,
    ) -> ToolExecutionOutcome {
        engine
            .execute_tool(name, args, extraction_ctx, request_id, device_id, thread_id)
            .await
    }

    async fn resolve_tool_sandbox(
        &self,
        engine: &LucidosEngine,
        name: &str,
        thread_id: Uuid,
    ) -> Result<Option<Sandbox>, String> {
        engine.resolve_tool_sandbox(name, thread_id).await
    }

    async fn execute_tool_in_sandbox(
        &self,
        engine: &LucidosEngine,
        name: &str,
        args: &serde_json::Value,
        extraction_ctx: &str,
        request_id: Uuid,
        device_id: Option<&str>,
        thread_id: Uuid,
        sandbox: Option<&Sandbox>,
        bash_launch: Option<&crate::core::shell::BashToolEnvironment>,
    ) -> ToolExecutionOutcome {
        engine
            .execute_tool_in_sandbox(
                name,
                args,
                extraction_ctx,
                request_id,
                device_id,
                thread_id,
                sandbox,
                bash_launch,
            )
            .await
    }

    async fn last_used_device(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        device_id: Option<&str>,
    ) -> Option<String> {
        engine.last_used_device(thread_id, device_id).await
    }

    async fn edit_file_at_path(
        &self,
        engine: &LucidosEngine,
        args: EditFileArgs<'_>,
    ) -> Result<FileEditResult, String> {
        engine.edit_file_at_path(args).await
    }

    async fn import_file_from_path(
        &self,
        engine: &LucidosEngine,
        source: &Path,
        dest_relative: &str,
        writer: ArtifactWriter,
    ) -> Result<(String, String, String), BoxError> {
        engine
            .import_file_from_path(source, dest_relative, writer)
            .await
    }

    async fn execute_mailbox(
        &self,
        engine: &LucidosEngine,
        request: MailboxRequest,
        actor: MessageOrigin,
    ) -> Result<serde_json::Value, BoxError> {
        engine.execute_mailbox(request, actor).await
    }

    async fn prepare_mail_draft(
        &self,
        engine: &LucidosEngine,
        draft: &crate::core::email::mail_command::MailSendDraft,
    ) -> Result<serde_json::Value, BoxError> {
        engine.prepare_mail_draft(draft).await
    }

    async fn execute_email_tool(
        &self,
        engine: &LucidosEngine,
        name: &str,
        args: &serde_json::Value,
        request_id: Uuid,
        thread_id: Uuid,
    ) -> Result<String, BoxError> {
        engine
            .execute_email_tool(name, args, request_id, thread_id)
            .await
    }

    async fn correct_memory_by_id(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        actor: Option<MessageOrigin>,
    ) -> Result<CorrectionReply, BoxError> {
        engine.correct_memory_by_id(args, actor).await
    }

    async fn recall_zoom(
        &self,
        engine: &LucidosEngine,
        id: NodeId,
        levels: u32,
    ) -> Result<serde_json::Value, BoxError> {
        engine.recall_zoom(id, levels).await
    }

    async fn recall_date(
        &self,
        engine: &LucidosEngine,
        id: NodeId,
    ) -> Result<serde_json::Value, BoxError> {
        engine.recall_date(id).await
    }

    async fn recall_search(
        &self,
        engine: &LucidosEngine,
        text: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, BoxError> {
        engine.recall_search(text, limit).await
    }

    async fn recall_find(
        &self,
        engine: &LucidosEngine,
        query: &str,
        limit: usize,
        cost_thread: Option<Uuid>,
    ) -> Result<Vec<FindHit>, BoxError> {
        engine.recall_find(query, limit, cost_thread).await
    }

    async fn check_widget_fit(
        &self,
        engine: &LucidosEngine,
        app_id: &str,
        thread_id: Uuid,
        preferred: Option<&str>,
    ) -> String {
        engine.check_widget_fit(app_id, thread_id, preferred).await
    }

    async fn check_widget_fit_with_renderer(
        &self,
        engine: &LucidosEngine,
        app_id: &str,
        thread_id: Uuid,
        handle: &str,
        device: &str,
        actor: MessageOrigin,
    ) -> String {
        engine
            .check_widget_fit_with_renderer(app_id, thread_id, handle, device, actor)
            .await
    }

    async fn execute_bash_output_tool(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, String> {
        engine.execute_bash_output_tool(args, thread_id).await
    }

    async fn drain_background_output(
        &self,
        engine: &LucidosEngine,
        task_id: &str,
        wait: Duration,
        thread_id: Uuid,
    ) -> Result<String, String> {
        engine
            .drain_background_output(task_id, wait, thread_id)
            .await
    }

    async fn start_background_task(
        &self,
        engine: &LucidosEngine,
        sandbox: &Sandbox,
        thread_id: Uuid,
        command: &str,
        cwd: &Path,
        env_vars: &[(String, String)],
        spec: crate::engine::bash_background::TaskSpec<'_>,
    ) -> Result<(String, chrono::DateTime<chrono::Utc>), String> {
        engine
            .start_background_task(
                sandbox,
                thread_id,
                crate::engine::bash_background::TaskCommand::live(command, cwd, env_vars),
                spec,
            )
            .await
    }

    async fn wake_check_facts(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> (Option<usize>, bool) {
        engine.wake_check_facts(thread_id).await
    }

    fn turn_start_todo_block(&self, mode: ContextMode, snapshot: Option<&TodoSnapshot>) -> String {
        crate::engine::tools::todo::turn_start_block(mode, snapshot)
    }

    async fn app_ui_tool_impl(
        &self,
        bus: &EventBus,
        pool: &PgPool,
        pending: &PendingCaptures,
        artifacts: &ArtifactManager,
        args: &serde_json::Value,
        thread_id: Uuid,
        refresh: bool,
        last_used: Option<&str>,
        timeout: Duration,
    ) -> Result<String, String> {
        crate::engine::tools::app_capture::app_ui_tool_impl(
            bus, pool, pending, artifacts, args, thread_id, refresh, last_used, timeout,
        )
        .await
    }

    async fn installed_plugin_summaries(
        &self,
        pool: &PgPool,
        workspace_path: &Path,
    ) -> Result<Vec<InstalledPluginSummary>, BoxError> {
        crate::engine::tools::plugins::installed_plugin_summaries(pool, workspace_path).await
    }

    async fn find_plugin_owning_app(
        &self,
        pool: &PgPool,
        app_id: &str,
    ) -> Result<Option<PluginOwner>, BoxError> {
        crate::engine::tools::plugins::find_plugin_owning_app(pool, app_id).await
    }

    async fn event_hook_plugin_ids(
        &self,
        pool: &PgPool,
    ) -> Result<BTreeMap<String, String>, BoxError> {
        crate::engine::tools::plugins::event_hook_plugin_ids(pool).await
    }

    fn sweep_expired_stagings(
        &self,
        installs: &Arc<PendingInstallsMap>,
        uninstalls: &Arc<PendingUninstallsMap>,
    ) -> Vec<String> {
        crate::engine::tools::plugins::sweep_expired_stagings(installs, uninstalls)
    }

    async fn stage_install_request(
        &self,
        engine: &LucidosEngine,
        source_str: &str,
    ) -> Result<String, String> {
        crate::engine::tools::plugins::stage_install_request(engine, source_str).await
    }

    async fn stage_uninstall_request(
        &self,
        engine: &LucidosEngine,
        id: &str,
    ) -> Result<String, String> {
        crate::engine::tools::plugins::stage_uninstall_request(engine, id).await
    }

    async fn confirm_pending_install(
        &self,
        engine: &LucidosEngine,
        install_id: &str,
        keep_local_changes: bool,
        owner_confirmed_hooks: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<ConfirmedInstall, String> {
        crate::engine::tools::plugins::confirm_pending_install(
            engine,
            install_id,
            keep_local_changes,
            owner_confirmed_hooks,
            actor,
        )
        .await
    }

    async fn confirm_pending_uninstall(
        &self,
        engine: &LucidosEngine,
        uninstall_id: &str,
        owner_confirmed_hooks: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<ConfirmedUninstall, String> {
        crate::engine::tools::plugins::confirm_pending_uninstall(
            engine,
            uninstall_id,
            owner_confirmed_hooks,
            actor,
        )
        .await
    }

    async fn cancel_pending_install(
        &self,
        engine: &LucidosEngine,
        install_id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        crate::engine::tools::plugins::cancel_pending_install(engine, install_id, actor).await
    }

    async fn cancel_pending_uninstall(
        &self,
        engine: &LucidosEngine,
        uninstall_id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        crate::engine::tools::plugins::cancel_pending_uninstall(engine, uninstall_id, actor).await
    }

    async fn propose_local_patch_upstream(
        &self,
        engine: &LucidosEngine,
        query: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<ProposedUpstream, String> {
        crate::engine::tools::plugins::propose_local_patch_upstream(engine, query, actor).await
    }

    async fn register_plugin_marketplace(
        &self,
        engine: &LucidosEngine,
        source: &str,
        name: Option<&str>,
        actor: Option<MessageOrigin>,
    ) -> Result<MarketplaceRegistration, MarketplaceWriteError> {
        engine
            .register_plugin_marketplace(source, name, actor)
            .await
    }

    async fn unregister_plugin_marketplace(
        &self,
        engine: &LucidosEngine,
        id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<MarketplaceRemoval>, String> {
        engine.unregister_plugin_marketplace(id, actor).await
    }
}
