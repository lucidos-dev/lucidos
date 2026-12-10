//! Registry of registered coding-agent drivers.
//!
//! Owned by `LucidosEngine` and assembled by the composition root
//! (`lucidos-engine-bin`). Engine crates look up drivers by opaque [`AgentId`],
//! iterate in registration order for settings/panels/codegen, and delegate
//! capability checks without naming concrete coding agents.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use crate::core::preference_catalog::PrefSpec;
use crate::engine::thread_events::auto_compact::AutoCompactSetting;
use crate::engine::thread_events::AgentSignInTarget;
use crate::engine::types::{CcCommandsInfo, ChatImage};
use crate::llm::coding_agent_models::CcMenuOption;
use lucidos_core::runtime::{AgentCapabilities, AgentCatalogEntry, AgentId, NotesVisibility};

use super::agent_driver::{
    first_canonical_tool, merge_protected_path_markers, CanonicalTool, CodingAgentDriver,
};
use super::agent_runtime::{AccountPin, CodingAgent, SessionCopyAsk, SessionCopyReply, SpawnArgs};
use super::agent_sandbox::SandboxedCommand;
use super::agent_sign_in::{SignInReason, SignInSuggestion};

/// Ordered registry of [`CodingAgentDriver`] implementations plus the legacy
/// default agent id used when an older persisted record omits `coding_agent`.
#[derive(Clone)]
pub struct AgentRegistry {
    drivers: Vec<Arc<dyn CodingAgentDriver>>,
    by_id: HashMap<AgentId, usize>,
    legacy_default: AgentId,
    merged_pref_specs: Vec<&'static PrefSpec>,
}

impl AgentRegistry {
    /// Construct a validated registry.
    ///
    /// Rejects empty driver lists, duplicate [`AgentId`] entries, and an
    /// unregistered `legacy_default`. Also rejects any driver preference key
    /// that collides with the core catalog or another driver.
    pub fn new(
        drivers: Vec<Arc<dyn CodingAgentDriver>>,
        legacy_default: AgentId,
    ) -> Result<Self, String> {
        if drivers.is_empty() {
            return Err("AgentRegistry requires at least one registered driver".to_string());
        }
        let mut by_id = HashMap::with_capacity(drivers.len());
        for (idx, driver) in drivers.iter().enumerate() {
            let id = driver.id().clone();
            if by_id.insert(id.clone(), idx).is_some() {
                return Err(format!(
                    "Duplicate coding agent id registered in AgentRegistry: {:?}",
                    id.as_str()
                ));
            }
        }
        if !by_id.contains_key(&legacy_default) {
            return Err(format!(
                "AgentRegistry legacy_default {:?} is not registered",
                legacy_default.as_str()
            ));
        }
        let extra_specs: Vec<&'static PrefSpec> = drivers
            .iter()
            .flat_map(|driver| driver.pref_specs())
            .collect();
        let merged_pref_specs = crate::core::preference_catalog::merge_catalog(&extra_specs)?;
        Ok(Self {
            drivers,
            by_id,
            legacy_default,
            merged_pref_specs,
        })
    }

    pub fn get(&self, id: &AgentId) -> Option<&Arc<dyn CodingAgentDriver>> {
        self.by_id.get(id).map(|&idx| &self.drivers[idx])
    }

    pub fn get_by_str(&self, id: &str) -> Option<&Arc<dyn CodingAgentDriver>> {
        self.by_id.get(id).map(|&idx| &self.drivers[idx])
    }

    pub fn get_agent(&self, agent: CodingAgent) -> Option<&Arc<dyn CodingAgentDriver>> {
        self.get_by_str(agent.as_str())
    }

    pub fn contains(&self, id: &AgentId) -> bool {
        self.by_id.contains_key(id)
    }

    pub fn contains_str(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    pub fn capabilities(&self, id: &AgentId) -> Option<AgentCapabilities> {
        self.get(id).map(|driver| driver.capabilities())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn CodingAgentDriver>> {
        self.drivers.iter()
    }

    pub fn drivers(&self) -> &[Arc<dyn CodingAgentDriver>] {
        &self.drivers
    }

    pub async fn installed_coding_agent_ids(
        &self,
        pool: &PgPool,
        routes: &super::intelligence_ladder::ModelRoutes,
    ) -> Vec<AgentId> {
        let mut installed = Vec::new();
        for driver in &self.drivers {
            if driver.installed_and_usable(pool, routes).await {
                installed.push(driver.id().clone());
            }
        }
        installed
    }

    pub async fn installed_coding_agents(
        &self,
        pool: &PgPool,
        routes: &super::intelligence_ladder::ModelRoutes,
    ) -> Vec<CodingAgent> {
        let mut installed = Vec::new();
        for agent in CodingAgent::ALL {
            if let Some(driver) = self.get_agent(agent) {
                if driver.installed_and_usable(pool, routes).await {
                    installed.push(agent);
                }
            }
        }
        installed
    }

    pub fn registered_coding_agents(&self) -> Vec<CodingAgent> {
        self.drivers
            .iter()
            .filter_map(|driver| CodingAgent::from_agent_id(driver.id()))
            .collect()
    }

    pub fn default_coding_agent(&self) -> CodingAgent {
        CodingAgent::from_agent_id(&self.legacy_default).unwrap_or(CodingAgent::ClaudeCode)
    }

    pub fn ids(&self) -> impl Iterator<Item = &AgentId> {
        self.drivers.iter().map(|driver| driver.id())
    }

    pub fn len(&self) -> usize {
        self.drivers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.drivers.is_empty()
    }

    pub fn legacy_default_id(&self) -> &AgentId {
        &self.legacy_default
    }

    /// Decode a persisted coding-agent identifier against this registry.
    ///
    /// Matches [`CodingAgent::parse_stored`]: only `None` falls back to
    /// [`Self::legacy_default_id`]; an unknown or malformed stored string is an
    /// error.
    pub fn parse_stored(&self, value: Option<&str>) -> Result<AgentId, String> {
        match value {
            None => Ok(self.legacy_default.clone()),
            Some(raw) => {
                if let Some(driver) = self.get_by_str(raw) {
                    Ok(driver.id().clone())
                } else {
                    Err(format!("Unknown coding agent: {raw:?}"))
                }
            }
        }
    }

    pub fn parse_stored_agent(&self, value: Option<&str>) -> Result<CodingAgent, String> {
        let id = self.parse_stored(value)?;
        CodingAgent::from_agent_id(&id)
            .ok_or_else(|| format!("Unknown coding agent: {:?}", id.as_str()))
    }

    pub fn parse_agent(&self, value: &str) -> Option<CodingAgent> {
        let driver = self.get_by_str(value)?;
        CodingAgent::from_agent_id(driver.id())
    }

    /// True if `branch` starts with any registered driver's legacy branch
    /// prefix (for example `"claude-code/"`).
    pub fn is_legacy_branch(&self, branch: &str) -> bool {
        self.drivers.iter().any(|driver| {
            driver
                .legacy_branch_prefixes()
                .iter()
                .any(|prefix| branch.starts_with(prefix))
        })
    }
}

impl lucidos_core::ports::git::LegacyBranchMatcher for AgentRegistry {
    fn is_legacy_branch(&self, branch: &str) -> bool {
        AgentRegistry::is_legacy_branch(self, branch)
    }
}

impl AgentRegistry {
    /// Collect all agent-contributed preference specs in registration order.
    pub fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        self.drivers
            .iter()
            .flat_map(|driver| driver.pref_specs())
            .collect()
    }

    /// The core preference catalog merged with every registered driver's
    /// preference specs. Validated once at registry construction.
    pub fn merged_pref_specs(&self) -> &[&'static PrefSpec] {
        &self.merged_pref_specs
    }

    /// Registered coding-agent wire ids in registration order.
    pub fn registered_id_strs(&self) -> Vec<&str> {
        self.drivers.iter().map(|d| d.id().as_str()).collect()
    }

    /// Agent-contributed preference keys that apps must never write (binary
    /// path overrides and permission modes).
    pub fn app_refused_pref_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        for driver in &self.drivers {
            let binary_key = driver.binary_path_pref_key();
            if !binary_key.is_empty() {
                keys.push(binary_key);
            }
            if let Some(perm_key) = driver.permission_mode_pref_key() {
                if !perm_key.is_empty() {
                    keys.push(perm_key);
                }
            }
        }
        keys
    }

    /// Collect static catalog descriptors for every registered agent in
    /// registration order, for `agent-catalog.ts` codegen and settings panels.
    pub fn catalog_entries(&self) -> Vec<AgentCatalogEntry> {
        self.drivers
            .iter()
            .map(|driver| driver.catalog_entry())
            .collect()
    }

    /// Collect exact loopback routes exempt from the mutating-request gate.
    pub fn mutating_gate_exempt_routes(&self) -> Vec<&'static str> {
        self.drivers
            .iter()
            .flat_map(|driver| driver.mutating_gate_exempt_routes().iter().copied())
            .collect()
    }

    /// Collect all protected path markers: universal markers (`.git/`) followed
    /// by each registered driver's markers in registration order, deduplicated.
    pub fn protected_path_markers(&self) -> Vec<&'static str> {
        merge_protected_path_markers(
            self.drivers
                .iter()
                .map(|driver| driver.protected_path_markers()),
        )
    }

    /// Classify a raw tool name across registered drivers, returning the first
    /// non-`Other` classification.
    pub fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        first_canonical_tool(
            self.drivers
                .iter()
                .map(|driver| driver.canonicalize_tool_name(raw_tool)),
        )
    }

    /// Whether every registered driver allows a broad standing grant for `tool`.
    pub fn allows_broad_grant(&self, tool: &str) -> bool {
        self.drivers
            .iter()
            .all(|driver| driver.allows_broad_grant(tool))
    }

    /// Render standing workspace grants into an agent-specific CLI allowlist
    /// flag via the registered driver for `id`.
    pub fn render_allowed_tools(
        &self,
        id: &AgentId,
        standing_grants: Vec<String>,
    ) -> Option<String> {
        self.get(id)?.render_allowed_tools(standing_grants)
    }

    pub fn profile_env(
        &self,
        id: &AgentId,
        args: &SpawnArgs<'_>,
    ) -> std::io::Result<Vec<(OsString, OsString)>> {
        match self.get(id) {
            Some(driver) => driver.profile_env(args),
            None => Ok(Vec::new()),
        }
    }

    pub fn sign_in_suggestion(
        &self,
        id: &AgentId,
        target: &AgentSignInTarget,
        reason: SignInReason,
        gateway: bool,
        binary_override: Option<&str>,
    ) -> Option<SignInSuggestion> {
        self.get(id)?
            .sign_in_suggestion(target, reason, gateway, binary_override)
    }

    pub fn binary_path_pref_key(&self, id: &AgentId) -> Option<&'static str> {
        self.get(id).map(|driver| driver.binary_path_pref_key())
    }

    pub fn default_model_pref_key(&self, id: &AgentId) -> Option<&'static str> {
        self.get(id).map(|driver| driver.default_model_pref_key())
    }

    pub fn default_effort_pref_key(&self, id: &AgentId) -> Option<&'static str> {
        self.get(id).map(|driver| driver.default_effort_pref_key())
    }

    pub fn ladder_pref_key(&self, id: &AgentId) -> Option<&'static str> {
        self.get(id).map(|driver| driver.ladder_pref_key())
    }

    pub fn model_options(&self, id: &AgentId) -> Arc<[CcMenuOption]> {
        self.get(id)
            .map(|driver| driver.model_options())
            .unwrap_or_else(|| Arc::from([]))
    }

    pub fn surface_display_name(
        &self,
        surface: &crate::llm::intelligence_rungs::LadderSurface,
    ) -> String {
        match surface.coding_agent_id() {
            None => "Lucidos Agent".to_string(),
            Some(id) => self
                .get(id)
                .map(|d| d.display_name().to_string())
                .unwrap_or_else(|| id.as_str().to_string()),
        }
    }

    pub fn effort_vocabulary(&self, id: &AgentId) -> &'static [&'static str] {
        self.get(id)
            .map_or(&[], |driver| driver.effort_vocabulary())
    }

    pub fn effort_options(&self, id: &AgentId) -> &'static [CcMenuOption] {
        self.get(id).map_or(&[], |driver| driver.effort_options())
    }

    pub fn command_definitions(&self, id: &AgentId) -> Option<serde_json::Value> {
        self.get(id).map(|driver| driver.command_definitions())
    }

    pub fn validate_model(
        &self,
        id: &AgentId,
        model: Option<&str>,
    ) -> Result<Option<String>, String> {
        let driver = self
            .get(id)
            .ok_or_else(|| format!("Unknown coding agent: {:?}", id.as_str()))?;
        driver.validate_model(model)
    }

    pub fn validate_model_id(&self, id: &AgentId, value: &str) -> Result<(), String> {
        let driver = self
            .get(id)
            .ok_or_else(|| format!("Unknown coding agent: {:?}", id.as_str()))?;
        driver.validate_model_id(value)
    }

    pub fn context_window(&self, id: &AgentId, model: &str) -> Option<usize> {
        self.get(id).and_then(|driver| driver.context_window(model))
    }

    pub fn resolve_session_defaults(
        &self,
        id: &AgentId,
        env: &[(String, String)],
        config_dir: Option<&Path>,
        project_dir: &Path,
    ) -> (Option<String>, Option<String>) {
        self.get(id)
            .map(|driver| driver.resolve_session_defaults(env, config_dir, project_dir))
            .unwrap_or((None, None))
    }

    pub fn validate_effort(
        &self,
        id: &AgentId,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        let driver = self
            .get(id)
            .ok_or_else(|| format!("Unknown coding agent: {:?}", id.as_str()))?;
        driver.validate_effort(model, effort)
    }

    pub fn reconcile_model_id(
        &self,
        id: &AgentId,
        requested: Option<&str>,
        reported: &str,
    ) -> String {
        self.get(id).map_or_else(
            || reported.to_string(),
            |driver| driver.reconcile_model_id(requested, reported),
        )
    }

    pub fn substituted_model_id(
        &self,
        id: &AgentId,
        requested: Option<&str>,
        reported: &str,
    ) -> Option<String> {
        self.get(id)?.substituted_model_id(requested, reported)
    }

    pub fn is_model_refused(&self, id: &AgentId, model: &str) -> bool {
        self.get(id)
            .is_some_and(|driver| driver.is_model_refused(model))
    }

    pub fn models_provenance(&self, id: &AgentId) -> Option<serde_json::Value> {
        self.get(id)?.models_provenance()
    }

    pub fn discover_repo_commands(&self, id: &AgentId, repo_root: &Path) -> Option<CcCommandsInfo> {
        self.get(id)?.discover_repo_commands(repo_root)
    }

    pub fn uses_workspace_provider_routes(&self, id: &AgentId) -> bool {
        self.get(id)
            .is_some_and(|driver| driver.uses_workspace_provider_routes())
    }

    pub fn effort_in_force(
        &self,
        id: &AgentId,
        spawn_effort: Option<&str>,
        reported_effort: Option<String>,
    ) -> Option<String> {
        self.get(id).map_or(reported_effort.clone(), |driver| {
            driver.effort_in_force(spawn_effort, reported_effort)
        })
    }

    pub fn supports_held_blocks(&self, id: &AgentId) -> bool {
        self.get(id)
            .is_some_and(|driver| driver.supports_held_blocks())
    }

    /// Temporary measure: `docs/temporary-measures.md` § "Auto-compact trial".
    pub fn supports_auto_compact(&self, id: &AgentId) -> bool {
        self.get(id)
            .is_some_and(|driver| driver.supports_auto_compact())
    }

    pub fn supports_notes_visibility(&self, id: &AgentId) -> bool {
        self.get(id)
            .is_some_and(|driver| driver.supports_notes_visibility())
    }

    pub fn notes_visibility(&self, id: &AgentId, spawn_model: Option<&str>) -> NotesVisibility {
        self.get(id)
            .map(|driver| driver.notes_visibility(spawn_model))
            .unwrap_or(NotesVisibility::Shown)
    }

    pub async fn stored_permission_mode(&self, id: &AgentId, pool: &PgPool) -> Option<String> {
        match self.get(id) {
            Some(driver) => driver.stored_permission_mode(pool).await,
            None => None,
        }
    }

    pub async fn resolve_auto_compact(
        &self,
        id: &AgentId,
        pool: &PgPool,
        thread_id: Uuid,
        user_env_vars: &[(String, String)],
    ) -> Option<AutoCompactSetting> {
        match self.get(id) {
            Some(driver) => {
                driver
                    .resolve_auto_compact(pool, thread_id, user_env_vars)
                    .await
            }
            None => None,
        }
    }

    pub async fn resolve_additional_directories(
        &self,
        id: &AgentId,
        worktree: &Path,
        workspace_root: &Path,
    ) -> Vec<PathBuf> {
        match self.get(id) {
            Some(driver) => {
                driver
                    .resolve_additional_directories(worktree, workspace_root)
                    .await
            }
            None => Vec::new(),
        }
    }

    pub async fn ask_side_question(
        &self,
        id: &AgentId,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        let Some(driver) = self.get(id) else {
            return Err(format!("Unknown coding agent: {}", id.as_str()).into());
        };
        driver
            .ask_side_question(args, question, images, deadline)
            .await
    }

    pub async fn ask_session_copy(
        &self,
        id: &AgentId,
        args: SpawnArgs<'_>,
        text: &str,
        images: &[ChatImage],
        copy: SessionCopyAsk,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        let Some(driver) = self.get(id) else {
            return Err(format!("Unknown coding agent: {}", id.as_str()).into());
        };
        driver.ask_session_copy(args, text, images, copy).await
    }

    pub fn auth_status_command(
        &self,
        id: &AgentId,
        args: &SpawnArgs<'_>,
    ) -> Option<std::io::Result<SandboxedCommand>> {
        self.get(id)
            .and_then(|driver| driver.auth_status_command(args))
    }

    pub fn start_model_discovery(&self, pool: PgPool, workspace_path: PathBuf) {
        for driver in &self.drivers {
            driver.start_model_discovery(pool.clone(), workspace_path.clone());
        }
    }

    pub fn refresh_models_if_stale(
        &self,
        id: &AgentId,
        pool: PgPool,
        workspace_path: PathBuf,
        reported_version: Option<&str>,
        reported_account: Option<&AccountPin>,
    ) {
        if let Some(driver) = self.get(id) {
            driver.refresh_models_if_stale(
                pool,
                workspace_path,
                reported_version,
                reported_account,
            );
        }
    }

    pub fn record_model_refusal(
        &self,
        id: &AgentId,
        workspace_path: &Path,
        model: &str,
        reported_version: Option<&str>,
        session: Option<&AccountPin>,
        live: Option<&AccountPin>,
    ) -> bool {
        self.get(id).is_some_and(|driver| {
            driver.record_model_refusal(workspace_path, model, reported_version, session, live)
        })
    }

    pub fn model_refusal_untold(&self, id: &AgentId, model: &str) -> bool {
        self.get(id)
            .is_some_and(|driver| driver.model_refusal_untold(model))
    }

    pub fn record_model_refusal_told(&self, id: &AgentId, workspace_path: &Path, model: &str) {
        if let Some(driver) = self.get(id) {
            driver.record_model_refusal_told(workspace_path, model);
        }
    }

    pub fn record_model_served(
        &self,
        id: &AgentId,
        workspace_path: &Path,
        model: &str,
        session: Option<&AccountPin>,
        live: Option<&AccountPin>,
    ) {
        if let Some(driver) = self.get(id) {
            driver.record_model_served(workspace_path, model, session, live);
        }
    }

    pub fn observe_live_account(
        &self,
        id: &AgentId,
        workspace_path: &Path,
        live: Option<&AccountPin>,
    ) {
        if let Some(driver) = self.get(id) {
            driver.observe_live_account(workspace_path, live);
        }
    }

    /// Lightweight registry of stub drivers matching the built-in drivers'
    /// capabilities for unit tests that do not wire the leaf driver crates.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_builtin() -> Self {
        use crate::runtime::agent_driver::{
            canonicalize_standard_file_tool, StubAgentDriver, FILE_TOOL_NO_BROAD,
        };
        use lucidos_core::runtime::{
            McpSignInTrigger, PermissionModel, SignInKind, SkillInvocation,
        };
        let drivers: Vec<Arc<dyn CodingAgentDriver>> = vec![
            Arc::new(
                StubAgentDriver::new(CodingAgent::ClaudeCode.as_str())
                    .with_capabilities(AgentCapabilities {
                        sign_in_kind: SignInKind::CliLogin,
                        mcp_sign_in_trigger: McpSignInTrigger::OnToolCall,
                        supports_side_questions: true,
                        supports_session_copy: true,
                        supports_cache_keep_alive: true,
                        supports_plan_gate: true,
                        supports_account_pin: true,
                        supports_model_discovery: true,
                        supports_managed_install: true,
                        supports_mid_turn_queueing: true,
                        permission_model: PermissionModel::HookAndFlags,
                        skill_invocation: SkillInvocation::Slash,
                    })
                    .with_legacy_branch_prefixes(&["claude-code/"])
                    .with_protected_path_markers(&[".claude/", ".claude-state/"])
                    .with_spawn_effort_in_force(true)
                    .with_tool_canonicalizer(|raw| match raw {
                        "Bash" => CanonicalTool::Command {
                            persisted_name: "Bash",
                            auto_allow_safe_without_opt_in: false,
                        },
                        _ => canonicalize_standard_file_tool(raw),
                    })
                    .with_broad_grant_policy(|tool| !FILE_TOOL_NO_BROAD.contains(&tool)),
            ),
            Arc::new(
                StubAgentDriver::new(CodingAgent::Codex.as_str())
                    .with_capabilities(AgentCapabilities {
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
                    })
                    .with_tool_canonicalizer(|raw| match raw {
                        "command_execution" => CanonicalTool::Command {
                            persisted_name: "Bash",
                            auto_allow_safe_without_opt_in: true,
                        },
                        "file_change" => CanonicalTool::MultiFilePatch,
                        _ => CanonicalTool::Other,
                    })
                    .with_broad_grant_policy(|tool| {
                        !FILE_TOOL_NO_BROAD.contains(&tool) && tool != "file_change"
                    })
                    .with_review_unavailable_reason(
                        crate::runtime::review_roster::CODEX_REVIEW_UNAVAILABLE,
                    ),
            ),
            Arc::new(
                StubAgentDriver::new(CodingAgent::Pi.as_str())
                    .with_capabilities(AgentCapabilities {
                        sign_in_kind: SignInKind::None,
                        mcp_sign_in_trigger: McpSignInTrigger::None,
                        supports_side_questions: true,
                        supports_session_copy: false,
                        supports_cache_keep_alive: false,
                        supports_plan_gate: true,
                        supports_account_pin: false,
                        supports_model_discovery: false,
                        supports_managed_install: true,
                        supports_mid_turn_queueing: true,
                        permission_model: PermissionModel::GateExtension,
                        skill_invocation: SkillInvocation::SkillPrefix,
                    })
                    .with_protected_path_markers(&[".pi/"])
                    .with_tool_canonicalizer(|raw| match raw {
                        "command_execution" => CanonicalTool::Command {
                            persisted_name: "Bash",
                            auto_allow_safe_without_opt_in: true,
                        },
                        _ => canonicalize_standard_file_tool(raw),
                    })
                    .with_broad_grant_policy(|tool| !FILE_TOOL_NO_BROAD.contains(&tool)),
            ),
            Arc::new(
                StubAgentDriver::new(CodingAgent::Copilot.as_str())
                    .with_capabilities(AgentCapabilities {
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
                    })
                    .with_protected_path_markers(&[".copilot/"])
                    .with_tool_canonicalizer(|raw| match raw {
                        "bash" | "shell" | "run_shell_command" | "powershell"
                        | "command_execution" => CanonicalTool::Command {
                            persisted_name: "Bash",
                            auto_allow_safe_without_opt_in: true,
                        },
                        "edit" | "create" | "write" | "apply_patch" | "str_replace_editor" => {
                            CanonicalTool::FileWrite
                        }
                        "view" | "read" | "grep" | "glob" | "rg" | "list_dir" => {
                            CanonicalTool::FileRead
                        }
                        "skill" => CanonicalTool::Skill,
                        _ => canonicalize_standard_file_tool(raw),
                    })
                    .with_broad_grant_policy(|tool| {
                        !FILE_TOOL_NO_BROAD.contains(&tool)
                            && !matches!(
                                tool,
                                "edit" | "create" | "write" | "apply_patch" | "str_replace_editor"
                            )
                    }),
            ),
        ];
        Self::new(drivers, CodingAgent::LEGACY_DEFAULT.agent_id())
            .expect("built-in test registry must be valid")
    }
}

impl crate::core::draft_submission::CodingSelectionValidator for AgentRegistry {
    fn validate_model(
        &self,
        agent: &AgentId,
        model: Option<&str>,
    ) -> Result<Option<String>, String> {
        AgentRegistry::validate_model(self, agent, model)
    }

    fn validate_effort(
        &self,
        agent: &AgentId,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        AgentRegistry::validate_effort(self, agent, model, effort)
    }

    fn parse_stored_backend(&self, value: Option<&str>) -> Result<CodingAgent, String> {
        self.parse_stored_agent(value)
    }

    fn parse_backend(&self, value: &str) -> Option<CodingAgent> {
        self.parse_agent(value)
    }
}

impl lucidos_core::ports::guard::GuardToolRegistry for AgentRegistry {
    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        AgentRegistry::canonicalize_tool_name(self, raw_tool)
    }

    fn allows_broad_grant(&self, tool_name: &str) -> bool {
        AgentRegistry::allows_broad_grant(self, tool_name)
    }

    fn protected_path_markers(&self) -> Vec<&'static str> {
        AgentRegistry::protected_path_markers(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::agent_driver::StubAgentDriver;
    use lucidos_core::runtime::{McpSignInTrigger, PermissionModel, SignInKind};

    fn stub_driver(id: &str) -> Arc<dyn CodingAgentDriver> {
        Arc::new(StubAgentDriver::new(id))
    }

    #[test]
    fn new_rejects_empty_duplicate_and_missing_legacy_default() {
        let default_id = AgentId::new("stub-agent").unwrap();
        assert!(AgentRegistry::new(Vec::new(), default_id.clone()).is_err());

        let dup = AgentRegistry::new(
            vec![stub_driver("stub-agent"), stub_driver("stub-agent")],
            default_id.clone(),
        );
        assert!(dup.is_err());

        let missing_default = AgentRegistry::new(
            vec![stub_driver("stub-agent")],
            AgentId::new("other-agent").unwrap(),
        );
        assert!(missing_default.is_err());
    }

    #[test]
    fn registry_preserves_order_and_resolves_by_id_and_str() {
        let alpha = AgentId::new("alpha-agent").unwrap();
        let beta = AgentId::new("beta-agent").unwrap();
        let registry = AgentRegistry::new(
            vec![
                Arc::new(
                    StubAgentDriver::new("alpha-agent")
                        .with_legacy_branch_prefixes(&["alpha-legacy/"])
                        .with_mutating_gate_exempt_routes(&["/alpha/call"]),
                ),
                Arc::new(
                    StubAgentDriver::new("beta-agent").with_capabilities(AgentCapabilities {
                        sign_in_kind: SignInKind::McpOnly,
                        mcp_sign_in_trigger: McpSignInTrigger::OnToolCall,
                        supports_managed_install: true,
                        permission_model: PermissionModel::GateExtension,
                        ..AgentCapabilities::default()
                    }),
                ),
            ],
            alpha.clone(),
        )
        .expect("valid registry");

        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());
        assert_eq!(registry.legacy_default_id(), &alpha);
        assert_eq!(
            registry.ids().map(AgentId::as_str).collect::<Vec<_>>(),
            vec!["alpha-agent", "beta-agent"]
        );
        assert!(registry.contains(&alpha));
        assert!(registry.contains_str("beta-agent"));
        assert!(!registry.contains_str("gamma-agent"));
        assert_eq!(
            registry
                .get(&beta)
                .map(|d| d.capabilities().supports_managed_install),
            Some(true)
        );
        assert_eq!(
            registry.capabilities(&beta).map(|c| c.sign_in_kind),
            Some(SignInKind::McpOnly)
        );

        assert_eq!(registry.parse_stored(None), Ok(alpha.clone()));
        assert_eq!(registry.parse_stored(Some("beta-agent")), Ok(beta));
        assert!(registry.parse_stored(Some("")).is_err());
        assert!(registry.parse_stored(Some("gamma-agent")).is_err());

        assert!(registry.is_legacy_branch("alpha-legacy/fix-1"));
        assert!(!registry.is_legacy_branch("beta-legacy/fix-1"));
        assert_eq!(registry.mutating_gate_exempt_routes(), vec!["/alpha/call"]);
    }

    #[test]
    fn registry_delegates_protected_paths_tool_canonicalization_broad_grants_and_allowed_tools() {
        use crate::runtime::agent_driver::CanonicalTool;

        let alpha = AgentId::new("alpha-agent").unwrap();
        let beta = AgentId::new("beta-agent").unwrap();
        let registry = AgentRegistry::new(
            vec![
                Arc::new(
                    StubAgentDriver::new("alpha-agent")
                        .with_protected_path_markers(&[".alpha/", ".shared/"])
                        .with_allowed_tools_renderer(|grants| {
                            Some(format!("alpha-base,{}", grants.join(",")))
                        }),
                ),
                Arc::new(
                    StubAgentDriver::new("beta-agent")
                        .with_protected_path_markers(&[".shared/", ".beta/"])
                        .with_tool_canonicalizer(|raw| match raw {
                            "exec_shell" => CanonicalTool::Command {
                                persisted_name: "Bash",
                                auto_allow_safe_without_opt_in: true,
                            },
                            "patch_files" => CanonicalTool::MultiFilePatch,
                            _ => CanonicalTool::Other,
                        })
                        .with_broad_grant_policy(|tool| tool != "custom_no_broad"),
                ),
            ],
            alpha.clone(),
        )
        .expect("valid registry");

        assert_eq!(
            registry.protected_path_markers(),
            vec![".git/", ".alpha/", ".shared/", ".beta/"]
        );
        assert_eq!(
            registry.canonicalize_tool_name("exec_shell"),
            CanonicalTool::Command {
                persisted_name: "Bash",
                auto_allow_safe_without_opt_in: true,
            }
        );
        assert_eq!(
            registry.canonicalize_tool_name("patch_files"),
            CanonicalTool::MultiFilePatch
        );
        assert!(!registry.allows_broad_grant("custom_no_broad"));
        assert!(registry.allows_broad_grant("WebFetch"));
        assert_eq!(
            registry.render_allowed_tools(&alpha, vec!["WebFetch".into()]),
            Some("alpha-base,WebFetch".to_string())
        );
        assert_eq!(
            registry.render_allowed_tools(&beta, vec!["WebFetch".into()]),
            None
        );
    }

    #[test]
    fn new_rejects_driver_with_colliding_preference_key() {
        use crate::core::preference_catalog::{
            PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefValue,
        };

        static COLLIDING: PrefSpec = PrefSpec {
            key: crate::core::prefs::CODING_AGENT_DEFAULT.key(),
            label: "Duplicate",
            access: PrefAccess::Agent,
            scope: PrefScope::Global,
            value: PrefValue::Text,
            default: PrefDefault::Unset("none"),
            description: "Collides with core catalog.",
            side_effect: PrefSideEffect::None,
        };

        let alpha = AgentId::new("alpha-agent").unwrap();
        let err = AgentRegistry::new(
            vec![Arc::new(
                StubAgentDriver::new("alpha-agent").with_pref_specs(vec![&COLLIDING]),
            )],
            alpha,
        )
        .err()
        .expect("colliding pref key must fail registry construction");
        assert!(
            err.contains(crate::core::prefs::CODING_AGENT_DEFAULT.key()),
            "{err}"
        );
    }

    #[test]
    fn builtin_capabilities_report_mid_turn_queueing() {
        let registry = AgentRegistry::test_builtin();
        assert!(
            registry
                .capabilities(&CodingAgent::ClaudeCode.agent_id())
                .unwrap()
                .supports_mid_turn_queueing
        );
        assert!(
            registry
                .capabilities(&CodingAgent::Pi.agent_id())
                .unwrap()
                .supports_mid_turn_queueing
        );
        assert!(
            !registry
                .capabilities(&CodingAgent::Codex.agent_id())
                .unwrap()
                .supports_mid_turn_queueing
        );
    }

    #[test]
    fn parse_agent_and_stored_helpers_round_trip_registered_agents() {
        let registry = AgentRegistry::test_builtin();
        assert_eq!(
            registry.parse_agent("claude-code"),
            Some(CodingAgent::ClaudeCode)
        );
        assert_eq!(registry.parse_agent("claude_code"), None);
        assert_eq!(registry.parse_agent("codex"), Some(CodingAgent::Codex));
        assert_eq!(registry.parse_agent("pi"), Some(CodingAgent::Pi));
        assert_eq!(registry.parse_agent("copilot"), Some(CodingAgent::Copilot));
        assert_eq!(registry.parse_agent("unknown"), None);

        assert_eq!(
            registry.parse_stored_agent(None),
            Ok(CodingAgent::ClaudeCode)
        );
        assert_eq!(
            registry.parse_stored_agent(Some("codex")),
            Ok(CodingAgent::Codex)
        );
        assert_eq!(
            registry.parse_stored_agent(Some("copilot")),
            Ok(CodingAgent::Copilot)
        );
        assert!(registry.parse_stored_agent(Some("unknown")).is_err());

        assert_eq!(registry.default_coding_agent(), CodingAgent::ClaudeCode);
        assert_eq!(
            registry.registered_coding_agents(),
            vec![
                CodingAgent::ClaudeCode,
                CodingAgent::Codex,
                CodingAgent::Pi,
                CodingAgent::Copilot,
            ]
        );
    }
}
