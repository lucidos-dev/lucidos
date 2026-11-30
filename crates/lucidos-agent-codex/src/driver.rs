//! [`CodingAgentDriver`] implementation for Codex.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use lucidos_core::core::preference_catalog::PrefSpec;
use lucidos_core::engine::thread_events::AgentSignInTarget;
use lucidos_core::llm::coding_agent_models::{
    codex_model_options, codex_reasoning_effort_options, validate_coding_agent_effort,
    validate_coding_agent_model_id, CcMenuOption,
};
use lucidos_core::llm::intelligence_rungs::{LadderSurface, SurfacePair};
use lucidos_core::runtime::{AgentCapabilities, AgentId};
use lucidos_engine::engine::types::ChatImage;
use lucidos_engine::engine::CcCommandsInfo;
use lucidos_engine::runtime::agent_commands::{
    codex_command_definitions, scan_repo_commands_and_skills,
};
use lucidos_engine::runtime::agent_driver::{
    CanonicalTool, CodingAgentDriver, LegacyCodingAgentDriver,
};
use lucidos_engine::runtime::agent_runtime::{
    AgentBinaryStatus, AgentRuntime, CodingAgent, RunningAgent, SessionCopyReply, SpawnArgs,
};
use lucidos_engine::runtime::agent_sandbox::SandboxedCommand;
use lucidos_engine::runtime::agent_sign_in::{self, SignInReason, SignInSuggestion};
use lucidos_engine::runtime::detect_agent_binary_with_version;

/// Concrete [`CodingAgentDriver`] for Codex.
#[derive(Debug, Clone)]
pub struct CodexDriver {
    id: AgentId,
    runtime: crate::codex::CodexRuntime,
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
        }
    }
}

#[async_trait]
impl CodingAgentDriver for CodexDriver {
    fn id(&self) -> &AgentId {
        &self.id
    }

    fn display_name(&self) -> &str {
        CodingAgent::Codex.display_name()
    }

    fn binary_name(&self) -> &str {
        LegacyCodingAgentDriver::legacy_binary_name(CodingAgent::Codex)
    }

    fn capabilities(&self) -> AgentCapabilities {
        LegacyCodingAgentDriver::legacy_capabilities(CodingAgent::Codex)
    }

    fn legacy_branch_prefixes(&self) -> &'static [&'static str] {
        LegacyCodingAgentDriver::legacy_branch_prefixes_for(CodingAgent::Codex)
    }

    fn protected_path_markers(&self) -> &'static [&'static str] {
        LegacyCodingAgentDriver::legacy_protected_path_markers_for(CodingAgent::Codex)
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        LegacyCodingAgentDriver::legacy_pref_specs_for(CodingAgent::Codex)
    }

    fn binary_path_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_binary_path_pref_key(CodingAgent::Codex)
    }

    fn default_model_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_default_model_pref_key(CodingAgent::Codex)
    }

    fn default_effort_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_default_effort_pref_key(CodingAgent::Codex)
    }

    fn ladder_pref_key(&self) -> &'static str {
        LegacyCodingAgentDriver::legacy_ladder_pref_key(CodingAgent::Codex)
    }

    fn permission_mode_pref_key(&self) -> Option<&'static str> {
        LegacyCodingAgentDriver::legacy_permission_mode_pref_key(CodingAgent::Codex)
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        self.runtime.spawn(args, cancel).await
    }

    async fn is_binary_installed(&self, override_path: Option<&str>) -> bool {
        lucidos_engine::runtime::detect_agent_binary(CodingAgent::Codex, override_path).valid
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        detect_agent_binary_with_version(CodingAgent::Codex, override_path).await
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
        gateway: bool,
        binary_override: Option<&str>,
    ) -> Option<SignInSuggestion> {
        agent_sign_in::suggestion(CodingAgent::Codex, target, reason, gateway, binary_override)
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        codex_model_options().into()
    }

    fn effort_options(&self) -> &'static [CcMenuOption] {
        codex_reasoning_effort_options()
    }

    fn command_definitions(&self) -> serde_json::Value {
        codex_command_definitions()
    }

    fn validate_model_id(&self, value: &str) -> Result<(), String> {
        validate_coding_agent_model_id(CodingAgent::Codex, value)
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        validate_coding_agent_effort(CodingAgent::Codex, model, effort)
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
        LadderSurface::Codex.efforts()
    }

    fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
        LadderSurface::Codex.shipped_pairs()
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
        let (paths, _guards) = crate::codex::try_write_image_files(images)
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
        crate::codex_side_question::ask_side_question(args, question, &paths, deadline).await
    }

    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        LegacyCodingAgentDriver::legacy_canonicalize_tool_name_for(CodingAgent::Codex, raw_tool)
    }

    fn allows_broad_grant(&self, tool: &str) -> bool {
        LegacyCodingAgentDriver::legacy_allows_broad_grant_for(CodingAgent::Codex, tool)
    }

    fn render_allowed_tools(&self, _standing_grants: Vec<String>) -> Option<String> {
        None
    }
}

fn codex_profile_command(args: &SpawnArgs<'_>) -> std::io::Result<SandboxedCommand> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let binary =
        crate::codex::resolve_codex_binary(home.as_deref(), args.binary_override.map(Path::new));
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
