//! [`CodingAgentDriver`] implementation for Codex.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use lucidos_core::core::preference_catalog::PrefSpec;
use lucidos_core::engine::thread_events::AgentSignInTarget;
use lucidos_core::runtime::{
    AgentCapabilities, AgentId, CodingAgent, McpSignInTrigger, PermissionModel, SignInKind,
    SkillInvocation,
};
use lucidos_engine::engine::types::ChatImage;
use lucidos_engine::engine::CcCommandsInfo;
use lucidos_engine::llm::coding_agent_models::{
    validate_effort_against, CcMenuOption, CODEX_PERSISTENT, CODEX_PERSISTENT_MODEL,
};
use lucidos_engine::llm::intelligence_rungs::{LadderSurface, SurfacePair};
use lucidos_engine::llm::model_registry::{self, ModelRegistry};
use lucidos_engine::runtime::agent_commands::scan_repo_commands_and_skills;
use lucidos_engine::runtime::agent_driver::{CanonicalTool, CodingAgentDriver, FILE_TOOL_NO_BROAD};
use lucidos_engine::runtime::agent_runtime::{
    AgentBinaryStatus, AgentRuntime, RunningAgent, SessionCopyReply, SpawnArgs,
};
use lucidos_engine::runtime::agent_sandbox::SandboxedCommand;
use lucidos_engine::runtime::agent_sign_in::{SignInReason, SignInSuggestion};

use crate::models;

// INVARIANT: Bump this when a release needs a new parser shape. Keep support for older shapes.
pub const PROTOCOL_REVISION: u32 = 1;

/// Concrete [`CodingAgentDriver`] for Codex.
#[derive(Debug, Clone)]
pub struct CodexDriver {
    id: AgentId,
    runtime: crate::codex::CodexRuntime,
    model_registry: ModelRegistry,
}

impl Default for CodexDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexDriver {
    pub fn new() -> Self {
        Self {
            id: CodingAgent::Codex.agent_id(),
            runtime: crate::codex::CodexRuntime,
            model_registry: model_registry::empty(),
        }
    }

    pub fn with_model_registry(mut self, registry: ModelRegistry) -> Self {
        self.model_registry = registry;
        self
    }
}

#[async_trait]
impl CodingAgentDriver for CodexDriver {
    fn id(&self) -> &AgentId {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Codex"
    }

    fn review_unavailable_reason(&self) -> Option<&'static str> {
        Some(lucidos_engine::runtime::review_roster::CODEX_REVIEW_UNAVAILABLE)
    }

    fn binary_name(&self) -> &str {
        "codex"
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            sign_in_kind: SignInKind::CliLogin,
            mcp_sign_in_trigger: McpSignInTrigger::OnStatusReport,
            supports_side_questions: true,
            supports_session_copy: false,
            supports_cache_keep_alive: false,
            supports_plan_gate: true,
            supports_account_pin: false,
            supports_model_discovery: false,
            supports_managed_install: true,
            supports_mid_turn_queueing: false,
            permission_model: PermissionModel::SandboxApproval,
            skill_invocation: SkillInvocation::Slash,
        }
    }

    fn legacy_branch_prefixes(&self) -> &'static [&'static str] {
        &[]
    }

    fn protected_path_markers(&self) -> &'static [&'static str] {
        &[]
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        crate::prefs::ALL_SPECS.to_vec()
    }

    fn binary_path_pref_key(&self) -> &'static str {
        crate::prefs::CODING_AGENT_CODEX_PATH.key()
    }

    fn default_model_pref_key(&self) -> &'static str {
        crate::prefs::MODEL_CODEX.key()
    }

    fn default_effort_pref_key(&self) -> &'static str {
        crate::prefs::REASONING_CODEX.key()
    }

    fn ladder_pref_key(&self) -> &'static str {
        crate::prefs::INTELLIGENCE_LADDER_CODEX.key()
    }

    fn permission_mode_pref_key(&self) -> Option<&'static str> {
        None
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        self.runtime.spawn(args, cancel).await
    }

    fn upstream_install_spec(
        &self,
    ) -> Option<&'static lucidos_engine::engine::managed_binary::UpstreamSpec> {
        Some(&crate::managed::SPEC)
    }

    fn protocol_revision(&self) -> Option<u32> {
        Some(PROTOCOL_REVISION)
    }

    async fn is_binary_installed(&self, override_path: Option<&str>) -> bool {
        models::detect_codex_binary(override_path, crate::prefs::CODING_AGENT_CODEX_PATH.key())
            .valid
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        models::detect_codex_binary(override_path, crate::prefs::CODING_AGENT_CODEX_PATH.key())
    }

    fn profile_env(&self, args: &SpawnArgs<'_>) -> std::io::Result<Vec<(OsString, OsString)>> {
        let cmd = codex_profile_command(args)?;
        Ok(vec![(
            "CODEX_HOME".into(),
            codex_home(&cmd).into_os_string(),
        )])
    }

    fn sign_in_suggestion(
        &self,
        target: &AgentSignInTarget,
        reason: SignInReason,
        _gateway: bool,
        binary_override: Option<&str>,
    ) -> Option<SignInSuggestion> {
        models::codex_sign_in_suggestion(target, reason, binary_override)
    }

    fn extra_prompt_rules(&self) -> Option<crate::runtime::agent_driver::AgentPromptRules> {
        Some(crate::prompt::rules())
    }

    fn default_model_family(&self) -> Option<&'static str> {
        Some("openai")
    }

    fn context_window(&self, model: &str) -> Option<usize> {
        let row = model_registry::routing_for(&self.model_registry, model)?;
        let mut routes = row.native().routes.iter().filter(|r| {
            matches!(
                r.provider,
                model_registry::ProviderKind::ChatGptPlan | model_registry::ProviderKind::OpenAi
            )
        });
        let native = routes.clone().next()?;
        Some(
            routes
                .find_map(|r| r.context_window)
                .unwrap_or_else(|| model_registry::context_window_from_prefix(&native.wire_id)),
        )
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        crate::models::codex_model_options(&self.model_registry).into()
    }

    fn effort_options(&self) -> Vec<CcMenuOption> {
        crate::models::codex_effort_options(&self.model_options())
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        if effort.map(str::trim) == Some(CODEX_PERSISTENT)
            && !models::codex_accepts_effort(model.map(str::trim), CODEX_PERSISTENT)
        {
            return Err(format!(
                "reasoning_effort '{CODEX_PERSISTENT}' requires model '{CODEX_PERSISTENT_MODEL}' on Codex."
            ));
        }
        let models = self.model_options();
        validate_effort_against(
            self.id().as_str(),
            model,
            effort,
            &models,
            &models::codex_effort_options(&models),
        )
    }

    fn reconcile_model_id(&self, _requested: Option<&str>, reported: &str) -> String {
        reported.to_string()
    }

    fn substituted_model_id(&self, _requested: Option<&str>, _reported: &str) -> Option<String> {
        None
    }

    fn discover_repo_commands(&self, repo_root: &Path) -> Option<CcCommandsInfo> {
        Some(scan_repo_commands_and_skills(repo_root))
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        crate::models::codex_effort_vocabulary()
    }

    fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
        LadderSurface::from(self.id.clone()).shipped_pairs()
    }

    fn effort_in_force(
        &self,
        _spawn_effort: Option<&str>,
        reported_effort: Option<String>,
    ) -> Option<String> {
        reported_effort
    }

    async fn ask_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        crate::codex_side_question::ask_side_question(args, question, images, deadline).await
    }

    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        match raw_tool {
            "command_execution" => CanonicalTool::Command {
                persisted_name: "Bash",
                auto_allow_safe_without_opt_in: true,
            },
            "file_change" => CanonicalTool::MultiFilePatch,
            _ => CanonicalTool::Other,
        }
    }

    fn allows_broad_grant(&self, tool: &str) -> bool {
        !FILE_TOOL_NO_BROAD.contains(&tool) && tool != "file_change"
    }

    fn render_allowed_tools(&self, _standing_grants: Vec<String>) -> Option<String> {
        None
    }
}

fn codex_profile_command(args: &SpawnArgs<'_>) -> std::io::Result<SandboxedCommand> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let binary =
        crate::codex::resolve_codex_binary(home.as_deref(), args.binary_override.map(Path::new))?;
    let (env, removed) = crate::codex::baked_lucidos_env(
        args,
        crate::runtime::lucidos_cli::lucidos_cli_dir(),
        &args.sandbox,
    );
    let mut cmd = args.sandbox.command(binary)?;
    cmd.envs(env).current_dir(args.worktree_path);
    for key in removed {
        cmd.env_remove(key);
    }
    Ok(cmd)
}

/// The final environment is the authority for Codex's profile, including
/// an explicit workspace CODEX_HOME.
pub(crate) fn codex_home(cmd: &SandboxedCommand) -> PathBuf {
    final_env(cmd, "CODEX_HOME")
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || PathBuf::from(final_env(cmd, "HOME").unwrap_or_default()).join(".codex"),
            PathBuf::from,
        )
}

fn final_env(cmd: &SandboxedCommand, name: &str) -> Option<OsString> {
    match cmd.as_std().get_envs().find(|(key, _)| *key == name) {
        Some((_, value)) => value.map(ToOwned::to_owned),
        None => std::env::var_os(name),
    }
}
