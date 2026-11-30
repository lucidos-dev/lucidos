//! [`CodingAgentDriver`] implementation for Claude Code.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

use async_trait::async_trait;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use lucidos_core::core::preference_catalog::PrefSpec;
use lucidos_core::core::prefs;
use lucidos_core::engine::thread_events::auto_compact::AutoCompactSetting;
use lucidos_core::engine::thread_events::AgentSignInTarget;
use lucidos_core::llm::coding_agent_models::{
    cc_model_options, cc_reasoning_effort_options, register_discovered_cc_options_provider,
    validate_coding_agent_effort, validate_coding_agent_model_id, CcMenuOption,
};
use lucidos_core::llm::intelligence_rungs::{LadderSurface, SurfacePair};
use lucidos_core::runtime::{AgentCapabilities, AgentId, NotesVisibility};
use lucidos_engine::engine::types::ChatImage;
use lucidos_engine::runtime::agent_commands::{
    cc_command_definitions, reconcile_cc_model, substituted_cc_model,
};
use lucidos_engine::runtime::agent_driver::{
    CanonicalTool, CodingAgentDriver, LegacyCodingAgentDriver,
};
use lucidos_engine::runtime::agent_runtime::{
    AccountPin, AgentBinaryStatus, AgentRuntime, CodingAgent, RunningAgent, SessionCopyAsk,
    SessionCopyReply, SpawnArgs,
};
use lucidos_engine::runtime::agent_sandbox::SandboxedCommand;
use lucidos_engine::runtime::agent_sign_in::{self, SignInReason, SignInSuggestion};
use lucidos_engine::runtime::detect_agent_binary_with_version;

use crate::{auto_compact_trial, cc_settings, model_discovery, notes, repo_directory_grants};

static REGISTER_DISCOVERY_PROVIDER: Once = Once::new();

/// Concrete [`CodingAgentDriver`] for Claude Code.
#[derive(Debug, Clone)]
pub struct ClaudeCodeDriver {
    id: AgentId,
    runtime: crate::claude_code::ClaudeCodeRuntime,
}

impl Default for ClaudeCodeDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeDriver {
    pub fn new() -> Self {
        REGISTER_DISCOVERY_PROVIDER.call_once(|| {
            register_discovered_cc_options_provider(model_discovery::offered_options);
            lucidos_core::llm::coding_agent_models::register_cc_model_refused_checker(
                model_discovery::is_refused,
            );
        });
        Self {
            id: CodingAgent::ClaudeCode.agent_id(),
            runtime: crate::claude_code::ClaudeCodeRuntime,
        }
    }
}

#[async_trait]
impl CodingAgentDriver for ClaudeCodeDriver {
    fn id(&self) -> &AgentId {
        &self.id
    }

    fn display_name(&self) -> &str {
        CodingAgent::ClaudeCode.display_name()
    }

    fn binary_name(&self) -> &str {
        LegacyCodingAgentDriver::legacy_binary_name(CodingAgent::ClaudeCode)
    }

    fn capabilities(&self) -> AgentCapabilities {
        LegacyCodingAgentDriver::legacy_capabilities(CodingAgent::ClaudeCode)
    }

    fn legacy_branch_prefixes(&self) -> &'static [&'static str] {
        LegacyCodingAgentDriver::legacy_branch_prefixes_for(CodingAgent::ClaudeCode)
    }

    fn protected_path_markers(&self) -> &'static [&'static str] {
        LegacyCodingAgentDriver::legacy_protected_path_markers_for(CodingAgent::ClaudeCode)
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        LegacyCodingAgentDriver::legacy_pref_specs_for(CodingAgent::ClaudeCode)
    }

    fn binary_path_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_binary_path_pref_key(CodingAgent::ClaudeCode)
    }

    fn default_model_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_default_model_pref_key(CodingAgent::ClaudeCode)
    }

    fn default_effort_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_default_effort_pref_key(CodingAgent::ClaudeCode)
    }

    fn ladder_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_ladder_pref_key(CodingAgent::ClaudeCode)
    }

    fn permission_mode_pref_key(&self) -> Option<&'static str> {
        LegacyCodingAgentDriver::legacy_permission_mode_pref_key(CodingAgent::ClaudeCode)
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        self.runtime.spawn(args, cancel).await
    }

    async fn is_binary_installed(&self, override_path: Option<&str>) -> bool {
        lucidos_engine::runtime::detect_agent_binary(CodingAgent::ClaudeCode, override_path).valid
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        detect_agent_binary_with_version(CodingAgent::ClaudeCode, override_path).await
    }

    fn profile_env(&self, args: &SpawnArgs<'_>) -> std::io::Result<Vec<(OsString, OsString)>> {
        let cmd = crate::claude_code::auth_command(args)?;
        Ok(final_env(&cmd, "CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(|dir| vec![("CLAUDE_CONFIG_DIR".into(), dir)])
            .unwrap_or_default())
    }

    fn sweep_stale_session_files(&self, workspace_path: &Path) {
        crate::claude_code::sweep_stale_session_files(workspace_path);
    }

    fn sign_in_suggestion(
        &self,
        target: &AgentSignInTarget,
        reason: SignInReason,
        gateway: bool,
        binary_override: Option<&str>,
    ) -> Option<SignInSuggestion> {
        agent_sign_in::suggestion(
            CodingAgent::ClaudeCode,
            target,
            reason,
            gateway,
            binary_override,
        )
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        cc_model_options()
    }

    fn effort_options(&self) -> &'static [CcMenuOption] {
        cc_reasoning_effort_options()
    }

    fn command_definitions(&self) -> serde_json::Value {
        cc_command_definitions()
    }

    fn validate_model_id(&self, value: &str) -> Result<(), String> {
        validate_coding_agent_model_id(CodingAgent::ClaudeCode, value)
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        validate_coding_agent_effort(CodingAgent::ClaudeCode, model, effort)
    }

    fn reconcile_model_id(&self, requested: Option<&str>, reported: &str) -> String {
        reconcile_cc_model(requested, reported)
    }

    fn substituted_model_id(&self, requested: Option<&str>, reported: &str) -> Option<String> {
        substituted_cc_model(requested, reported)
    }

    fn is_model_refused(&self, model: &str) -> bool {
        model_discovery::is_refused(model)
    }

    fn models_provenance(&self) -> Option<serde_json::Value> {
        serde_json::to_value(model_discovery::provenance()).ok()
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        LadderSurface::ClaudeCode.efforts()
    }

    fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
        LadderSurface::ClaudeCode.shipped_pairs()
    }

    fn effort_in_force(
        &self,
        spawn_effort: Option<&str>,
        _reported_effort: Option<String>,
    ) -> Option<String> {
        spawn_effort.map(String::from)
    }

    fn supports_held_blocks(&self) -> bool {
        true
    }

    fn supports_auto_compact(&self) -> bool {
        true
    }

    fn supports_notes_visibility(&self) -> bool {
        true
    }

    fn notes_visibility(&self, spawn_model: Option<&str>) -> NotesVisibility {
        notes::notes_visibility(spawn_model)
    }

    async fn stored_permission_mode(&self, pool: &PgPool) -> Option<String> {
        prefs::CODING_AGENT_CLAUDE_PERMISSION_MODE
            .stored(pool)
            .await
    }

    async fn resolve_auto_compact(
        &self,
        pool: &PgPool,
        thread_id: Uuid,
        user_env_vars: &[(String, String)],
    ) -> Option<AutoCompactSetting> {
        auto_compact_trial::resolve(pool, thread_id, user_env_vars).await
    }

    async fn resolve_additional_directories(
        &self,
        worktree: &Path,
        workspace_root: &Path,
    ) -> Vec<PathBuf> {
        repo_directory_grants::resolve(worktree, workspace_root).await
    }

    async fn ask_session_copy(
        &self,
        args: SpawnArgs<'_>,
        text: &str,
        images: &[ChatImage],
        copy: SessionCopyAsk,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        crate::claude_code::ask_session_copy(args, text, images, copy).await
    }

    async fn ask_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        crate::claude_code::ask_side_question(args, question, images, deadline).await
    }

    fn auth_status_command(
        &self,
        args: &SpawnArgs<'_>,
    ) -> Option<std::io::Result<SandboxedCommand>> {
        Some(crate::claude_code::auth_status_command(args))
    }

    fn start_model_discovery(&self, pool: PgPool, workspace_path: PathBuf) {
        model_discovery::load(&workspace_path);
        self.refresh_models_if_stale(pool, workspace_path, None, None);
    }

    fn refresh_models_if_stale(
        &self,
        pool: PgPool,
        workspace_path: PathBuf,
        reported_version: Option<&str>,
        reported_account: Option<&AccountPin>,
    ) {
        let Some(slot) = model_discovery::claim_refresh(reported_version, reported_account) else {
            return;
        };
        tokio::spawn(async move {
            let _slot = slot;
            let binary_override = prefs::CODING_AGENT_CLAUDE_PATH.read(&pool).await;
            let permission_mode = prefs::CODING_AGENT_CLAUDE_PERMISSION_MODE
                .stored(&pool)
                .await;
            let user_env =
                lucidos_core::core::EnvironmentVariableStore::spawn_pairs(&pool, "CcModels").await;
            let sandbox = match lucidos_engine::runtime::agent_sandbox::Sandbox::resolve(
                &pool,
                &workspace_path,
            )
            .await
            {
                Ok(sandbox) => sandbox,
                Err(e) => {
                    crate::log_legacy!("[CcModels] Probe not started: {}", e);
                    model_discovery::record_error(e.to_string());
                    return;
                }
            };
            let args = SpawnArgs {
                worktree_path: &workspace_path,
                coding_agent_kind: Default::default(),
                workspace_path: &workspace_path,
                allowed_tools: None,
                system_prompt: None,
                session_context: None,
                resume_session_id: None,
                model: None,
                reasoning_effort: None,
                thread_id: Uuid::nil(),
                spawning_event_id: None,
                repo_name: None,
                interactive: false,
                build_slot_class: lucidos_build_slot::SlotClass::Ordinary,
                user_env_vars: &user_env,
                account_pin: None,
                binary_override: binary_override.as_deref(),
                permission_mode: permission_mode.as_deref(),
                additional_directories: &[],
                auto_compact: None,
                keep_alive: false,
                agent_run: lucidos_engine::runtime::agent_run_marker::AgentRun::unrecorded(),
                sandbox,
            };
            match crate::claude_code::probe_cc_models(args).await {
                Ok(found) => {
                    crate::log_legacy!(
                        "[CcModels] Claude Code {} lists {} models",
                        found.cc_version.as_deref().unwrap_or("(version unknown)"),
                        found.models.len()
                    );
                    if let Err(e) = model_discovery::save_cache(&workspace_path, &found) {
                        crate::log_legacy!("[CcModels] Could not save the model list: {}", e);
                    }
                    model_discovery::install(&workspace_path, found);
                }
                Err(e) => {
                    crate::log_legacy!("[CcModels] Probe failed, keeping the last list: {}", e);
                    model_discovery::record_error(e.to_string());
                }
            }
        });
    }

    fn record_model_refusal(
        &self,
        workspace_path: &Path,
        model: &str,
        reported_version: Option<&str>,
        session: Option<&AccountPin>,
        live: Option<&AccountPin>,
    ) -> bool {
        if model_discovery::record_refusal(workspace_path, model, reported_version, session, live) {
            crate::log_legacy!("[CcModels] Claude Code refused {model}; automatic picks skip it");
        }
        model_discovery::refusal_untold(model)
    }

    fn model_refusal_untold(&self, model: &str) -> bool {
        model_discovery::refusal_untold(model)
    }

    fn record_model_refusal_told(&self, workspace_path: &Path, model: &str) {
        model_discovery::record_refusal_told(workspace_path, model);
    }

    fn record_model_served(
        &self,
        workspace_path: &Path,
        model: &str,
        session: Option<&AccountPin>,
        live: Option<&AccountPin>,
    ) {
        if model_discovery::record_served(workspace_path, model, session, live) {
            crate::log_legacy!("[CcModels] Claude Code served {model} again; its refusal ends");
        }
    }

    fn observe_live_account(&self, workspace_path: &Path, live: Option<&AccountPin>) {
        model_discovery::observe_live_account(workspace_path, live);
    }

    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        LegacyCodingAgentDriver::legacy_canonicalize_tool_name_for(
            CodingAgent::ClaudeCode,
            raw_tool,
        )
    }

    fn allows_broad_grant(&self, tool: &str) -> bool {
        LegacyCodingAgentDriver::legacy_allows_broad_grant_for(CodingAgent::ClaudeCode, tool)
    }

    fn render_allowed_tools(&self, standing_grants: Vec<String>) -> Option<String> {
        Some(cc_settings::render_allowed_tools_flag(standing_grants))
    }
}

fn final_env(cmd: &SandboxedCommand, name: &str) -> Option<OsString> {
    match cmd.as_std().get_envs().find(|(key, _)| *key == name) {
        Some((_, value)) => value.map(ToOwned::to_owned),
        None => std::env::var_os(name),
    }
}
