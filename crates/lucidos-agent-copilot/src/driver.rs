use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::preference_catalog::PrefSpec;
use crate::engine::managed_binary::UpstreamSpec;
use crate::engine::types::{CcCommandsInfo, ChatImage};
use crate::llm::coding_agent_models::{AccountPin, CcMenuOption};
use crate::llm::intelligence_rungs::{LadderSurface, SurfacePair};
use crate::llm::model_registry::{self, ModelRegistry};
use crate::runtime::agent_driver::{
    canonicalize_standard_file_tool, CanonicalTool, FILE_TOOL_NO_BROAD,
};
use crate::runtime::intelligence_ladder::ModelRoutes;
use crate::runtime::{
    AgentBinaryStatus, AgentCapabilities, AgentId, AgentRuntime, CodingAgent, CodingAgentContext,
    CodingAgentDriver, McpSignInTrigger, PermissionModel, RunningAgent, SessionCopyReply,
    SignInKind, SpawnArgs,
};
use crate::runtime_driver::CopilotRuntime;
use crate::{managed, model_discovery, models};
use lucidos_core::runtime::SkillInvocation;

pub struct CopilotDriver {
    id: AgentId,
    context: OnceLock<CodingAgentContext>,
    model_registry: ModelRegistry,
}

impl Default for CopilotDriver {
    fn default() -> Self {
        Self {
            id: CodingAgent::Copilot.agent_id(),
            context: OnceLock::new(),
            model_registry: model_registry::empty(),
        }
    }
}

impl CopilotDriver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_model_registry(mut self, registry: ModelRegistry) -> Self {
        self.model_registry = registry;
        self
    }

    fn context(&self) -> Result<&CodingAgentContext, &'static str> {
        self.context
            .get()
            .ok_or("Copilot driver is not attached to a workspace")
    }
}

#[async_trait]
impl CodingAgentDriver for CopilotDriver {
    fn attach_workspace(&self, context: &CodingAgentContext) {
        assert!(
            self.context.set(context.clone()).is_ok(),
            "Copilot driver already attached"
        );
    }

    fn id(&self) -> &AgentId {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Copilot"
    }

    fn binary_name(&self) -> &str {
        managed::BINARY_NAME
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            sign_in_kind: SignInKind::None,
            mcp_sign_in_trigger: McpSignInTrigger::None,
            supports_side_questions: true,
            supports_session_copy: false,
            supports_cache_keep_alive: false,
            supports_plan_gate: true,
            supports_account_pin: false,
            supports_model_discovery: true,
            supports_managed_install: true,
            supports_mid_turn_queueing: true,
            permission_model: PermissionModel::SandboxApproval,
            skill_invocation: SkillInvocation::Slash,
        }
    }

    fn protected_path_markers(&self) -> &'static [&'static str] {
        &[".copilot/"]
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        crate::prefs::ALL_SPECS.to_vec()
    }

    fn binary_path_pref_key(&self) -> &'static str {
        crate::prefs::CODING_AGENT_COPILOT_PATH.key()
    }

    fn default_model_pref_key(&self) -> &'static str {
        crate::prefs::MODEL_COPILOT.key()
    }

    fn default_effort_pref_key(&self) -> &'static str {
        crate::prefs::REASONING_COPILOT.key()
    }

    fn ladder_pref_key(&self) -> &'static str {
        crate::prefs::INTELLIGENCE_LADDER_COPILOT.key()
    }

    fn upstream_install_spec(&self) -> Option<&'static UpstreamSpec> {
        Some(&managed::UPSTREAM)
    }

    fn protocol_revision(&self) -> Option<u32> {
        Some(managed::PROTOCOL_REVISION)
    }

    async fn managed_install_usable(&self, root: &Path, routes: &ModelRoutes) -> bool {
        managed::settings_provider_available(root, routes).await
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        let context = self.context()?;
        CopilotRuntime::new(context.event_bus.clone(), self.model_registry.clone())
            .spawn(args, cancel)
            .await
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        managed::UPSTREAM.detect_binary(
            override_path,
            self.display_name(),
            self.binary_path_pref_key(),
        )
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        models::copilot_model_options(&self.model_registry)
    }

    fn is_model_refused(&self, model: &str) -> bool {
        model_discovery::is_refused(model)
    }

    fn models_provenance(&self) -> Option<serde_json::Value> {
        serde_json::to_value(model_discovery::provenance()).ok()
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
        _reported_account: Option<&AccountPin>,
    ) {
        let reported_version = reported_version.map(str::to_string);
        tokio::spawn(async move {
            let auth_key = crate::auth::load_copilot_auth(&pool)
                .await
                .ok()
                .map(|auth| model_discovery::account_key(&auth));
            let Some(_slot) =
                model_discovery::claim_refresh(reported_version.as_deref(), auth_key.as_deref())
            else {
                return;
            };
            let binary_override = crate::prefs::CODING_AGENT_COPILOT_PATH.read(&pool).await;
            let user_env =
                lucidos_core::core::EnvironmentVariableStore::spawn_pairs(&pool, "CopilotModels")
                    .await;
            let sandbox = match lucidos_engine::runtime::agent_sandbox::Sandbox::resolve(
                &pool,
                &workspace_path,
            )
            .await
            {
                Ok(sandbox) => sandbox,
                Err(e) => {
                    crate::log_legacy!("[CopilotModels] Probe not started: {}", e);
                    model_discovery::record_error(e.to_string());
                    return;
                }
            };
            let args = SpawnArgs {
                restore_generation: None,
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
                permission_mode: None,
                additional_directories: &[],
                auto_compact: None,
                keep_alive: false,
                agent_run: lucidos_engine::runtime::agent_run_marker::AgentRun::unrecorded(),
                sandbox,
                read_only_review: false,
                approved_billing_provider: None,
            };
            match model_discovery::probe_copilot_models(&pool, args).await {
                Ok(found) => {
                    crate::log_legacy!(
                        "[CopilotModels] Copilot {} lists {} models and {} Fusion tiers",
                        found
                            .copilot_version
                            .as_deref()
                            .unwrap_or("(version unknown)"),
                        found.models.len(),
                        found.fusion_tiers.len(),
                    );
                    if let Err(e) = model_discovery::save_cache(&workspace_path, &found) {
                        crate::log_legacy!("[CopilotModels] Could not save the model list: {}", e);
                    }
                    model_discovery::install(&workspace_path, found);
                }
                Err(e) => {
                    crate::log_legacy!(
                        "[CopilotModels] Probe failed, keeping the last list: {}",
                        e
                    );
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
            crate::log_legacy!("[CopilotModels] Copilot refused {model}; automatic picks skip it");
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
            crate::log_legacy!("[CopilotModels] Copilot served {model} again; its refusal ends");
        }
    }

    fn observe_live_account(&self, workspace_path: &Path, live: Option<&AccountPin>) {
        model_discovery::observe_live_account(workspace_path, live);
    }

    fn effort_options(&self) -> Vec<CcMenuOption> {
        models::copilot_effort_options(&[])
    }

    fn reconcile_model_id(&self, _requested: Option<&str>, reported: &str) -> String {
        models::canonical_id(&self.model_registry, reported)
    }

    fn validate_model(&self, model: Option<&str>) -> Result<Option<String>, String> {
        let canonical = model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| models::canonical_id(&self.model_registry, m));
        crate::llm::coding_agent_models::validate_model_against(
            self.id().as_str(),
            canonical.as_deref(),
            &self.model_options(),
        )
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        models::copilot_effort(&self.model_registry, model, effort)
    }

    fn context_window(&self, model: &str) -> Option<usize> {
        models::context_window_for_copilot_model(&self.model_registry, model)
    }

    fn discover_repo_commands(&self, root: &Path) -> Option<CcCommandsInfo> {
        Some(CcCommandsInfo {
            builtin_commands: crate::runtime::agent_commands::scan_repo_commands(root),
            skill_commands: Vec::new(),
        })
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        models::copilot_effort_vocabulary()
    }

    fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
        LadderSurface::from(self.id.clone()).shipped_pairs()
    }

    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        match raw_tool {
            "bash" | "shell" | "run_shell_command" | "powershell" | "command_execution" => {
                CanonicalTool::Command {
                    persisted_name: "Bash",
                    auto_allow_safe_without_opt_in: true,
                }
            }
            "apply_patch" => CanonicalTool::MultiFilePatch,
            "edit" | "create" | "write" | "str_replace_editor" => CanonicalTool::FileWrite,
            "view" | "read" | "grep" | "glob" | "rg" | "list_dir" => CanonicalTool::FileRead,
            "skill" => CanonicalTool::Skill,
            _ => canonicalize_standard_file_tool(raw_tool),
        }
    }

    fn allows_broad_grant(&self, tool: &str) -> bool {
        !FILE_TOOL_NO_BROAD.contains(&tool)
            && !matches!(
                tool,
                "edit" | "create" | "write" | "apply_patch" | "str_replace_editor"
            )
    }

    async fn billing_attribution(
        &self,
        pool: &PgPool,
        routes: &ModelRoutes,
        model: Option<&str>,
    ) -> crate::engine::thread_events::billing_provider::BillingAttribution {
        crate::billing::attribution(pool, routes, model).await
    }

    fn extra_prompt_rules(&self) -> Option<crate::runtime::agent_driver::AgentPromptRules> {
        Some(crate::prompt::rules())
    }

    async fn ask_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        let context = self.context()?;
        crate::side_question::ask_side_question(
            context.event_bus.pool(),
            &self.model_registry,
            args,
            question,
            images,
            deadline,
        )
        .await
    }
}
