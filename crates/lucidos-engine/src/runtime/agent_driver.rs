//! Generic coding-agent driver trait.
//!
//! Engine layers interact with coding agents exclusively through
//! [`CodingAgentDriver`] and [`super::agent_registry::AgentRegistry`],
//! dispatching on [`AgentCapabilities`] instead of concrete agent names.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::preference_catalog::PrefSpec;
use crate::core::preferences::read_pref_optional;
use crate::engine::thread_events::auto_compact::AutoCompactSetting;
use crate::engine::thread_events::AgentSignInTarget;
use crate::engine::types::{CcCommandsInfo, ChatImage};
use crate::llm::coding_agent_models::CcMenuOption;
use crate::llm::intelligence_rungs::SurfacePair;

use super::agent_backend::CodingAgentContext;
use super::agent_runtime::{
    AccountPin, AgentBinaryStatus, AgentRuntime, CodingAgent, RunningAgent, SessionCopyAsk,
    SessionCopyReply, SpawnArgs,
};
use super::agent_sandbox::SandboxedCommand;
use super::agent_sign_in::{SignInReason, SignInSuggestion};
use lucidos_core::runtime::{AgentCapabilities, AgentCatalogEntry, AgentId, NotesVisibility};

/// Canonical classification of a coding-agent tool name for generic permission
/// checks, command-guard routing, and grant derivation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalTool {
    /// Shell command execution (for example `"Bash"` or `"command_execution"`).
    Command {
        /// Canonical tool name used for persisted workspace-wide grants (for
        /// example `"Bash"`).
        persisted_name: &'static str,
        /// Whether Safe-lane commands may auto-allow even when
        /// `coding_agent_auto_answer` is off (true for sandbox-escape approvals).
        auto_allow_safe_without_opt_in: bool,
    },
    /// Single-path file write tool (for example `"Edit"`, `"Write"`,
    /// `"MultiEdit"`, `"NotebookEdit"`).
    FileWrite,
    /// Multi-file patch tool whose `changes` array lists absolute target paths
    /// (for example `"file_change"`).
    MultiFilePatch,
    /// File read/search tool (for example `"Read"`, `"Grep"`, `"Glob"`).
    FileRead,
    /// Skill invocation tool (for example `"Skill"`).
    Skill,
    /// Any other tool name.
    Other,
}

impl CanonicalTool {
    pub const fn is_command(self) -> bool {
        matches!(self, Self::Command { .. })
    }
}

type OwnerAttestation =
    fn(&axum::http::HeaderMap, &'static str) -> Result<(), Box<axum::response::Response>>;

type OwnerActor = dyn Fn(
        axum::http::HeaderMap,
        &'static str,
    ) -> futures::future::BoxFuture<
        'static,
        Result<crate::engine::thread_events::MessageOrigin, axum::response::Response>,
    > + Send
    + Sync;

#[derive(Clone)]
pub struct AgentRouteContext {
    pub engine: crate::engine::types::SharedEngine,
    pub pool: PgPool,
    pub attest_owner: OwnerAttestation,
    pub owner_actor: Arc<OwnerActor>,
    pub vertex_fallback_cache: crate::llm::vertex_auth::TokenCache,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentPromptRules {
    /// When set, replaces the default question-tool rule with the generic template
    /// naming this tool (e.g. `` "`ask_user_question` tool" ``).
    pub question_tool: Option<&'static str>,
    /// Agent-specific rules appended to the system prompt.
    pub extra: std::borrow::Cow<'static, str>,
    /// Whether the agent lacks a native slash-command runtime and needs the
    /// repo-owned playbook rule.
    pub needs_slash_commands_rule: bool,
}

/// Contract implemented by every registered coding-agent driver crate.
#[async_trait]
pub trait CodingAgentDriver: Send + Sync {
    fn attach_workspace(&self, _context: &CodingAgentContext) {}

    fn extra_routes(&self, _context: AgentRouteContext) -> axum::Router {
        axum::Router::new()
    }

    fn managed_install_spec(&self) -> Option<&'static crate::engine::managed_binary::InstallSpec> {
        None
    }

    fn upstream_install_spec(
        &self,
    ) -> Option<&'static crate::engine::managed_binary::UpstreamSpec> {
        None
    }

    fn pinned_install_event(
        &self,
        _event: &crate::engine::managed_binary::InstallEvent,
        _actor: Option<crate::engine::thread_events::MessageOrigin>,
    ) -> Option<crate::engine::event_bus::SystemEvent> {
        None
    }

    async fn managed_install_usable(
        &self,
        _root: &Path,
        _routes: &super::intelligence_ladder::ModelRoutes,
    ) -> bool {
        true
    }

    async fn installed_and_usable(
        &self,
        pool: &PgPool,
        routes: &super::intelligence_ladder::ModelRoutes,
    ) -> bool {
        if let Some(spec) = self.managed_install_spec() {
            let Ok(path) =
                crate::core::preferences::try_read_pref_optional(pool, self.binary_path_pref_key())
                    .await
            else {
                return false;
            };
            let Ok(root) = spec.root() else { return false };
            return spec
                .resolve_installed(&root, path.as_deref())
                .is_ok_and(|binary| binary.is_some())
                && self.managed_install_usable(&root, routes).await;
        }
        let path = read_pref_optional(pool, self.binary_path_pref_key()).await;
        self.is_binary_installed(path.as_deref()).await
    }

    async fn is_binary_installed(&self, override_path: Option<&str>) -> bool {
        self.detect_binary(override_path).await.valid
    }

    fn extra_prompt_rules(&self) -> Option<AgentPromptRules> {
        None
    }

    async fn billing_attribution(
        &self,
        _pool: &PgPool,
        _routes: &super::intelligence_ladder::ModelRoutes,
        _model: Option<&str>,
    ) -> crate::engine::thread_events::billing_provider::BillingAttribution {
        Default::default()
    }

    // -- Identity & metadata --

    fn id(&self) -> &AgentId;

    fn display_name(&self) -> &str;

    /// Title used for review sub-threads spawned for this agent family.
    fn review_thread_title(&self) -> String {
        format!("Review ({})", self.display_name())
    }

    /// Static reason why review sub-threads are unavailable for this agent,
    /// checked before installation probes.
    fn review_unavailable_reason(&self) -> Option<&'static str> {
        None
    }

    /// Model family for single-vendor drivers when the author's exact model is
    /// unknown. Multi-provider drivers return `None`.
    fn default_model_family(&self) -> Option<&'static str> {
        None
    }

    fn binary_name(&self) -> &str;

    fn capabilities(&self) -> AgentCapabilities;

    /// Historical git branch prefixes once created by this agent (for example
    /// `"claude-code/"`), checked when recognising legacy coding-agent branches.
    fn legacy_branch_prefixes(&self) -> &'static [&'static str] {
        &[]
    }

    /// Agent-specific path markers treated as protected by permission checks.
    fn protected_path_markers(&self) -> &'static [&'static str] {
        &[]
    }

    /// Exact, mount-relative loopback routes that authenticate their own caller.
    fn mutating_gate_exempt_routes(&self) -> &'static [&'static str] {
        &[]
    }

    // -- Settings --

    /// Agent-contributed preference specifications merged into the central
    /// preference catalog.
    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        Vec::new()
    }

    fn binary_path_pref_key(&self) -> &'static str;

    fn default_model_pref_key(&self) -> &'static str;

    fn default_effort_pref_key(&self) -> &'static str;

    fn ladder_pref_key(&self) -> &'static str;

    /// Optional agent-specific permission mode preference key, or `None` when
    /// the agent has no permission-mode toggle.
    fn permission_mode_pref_key(&self) -> Option<&'static str> {
        None
    }

    /// Static catalog descriptor exported into generated `agent-catalog.ts`.
    fn catalog_entry(&self) -> AgentCatalogEntry {
        AgentCatalogEntry::from_driver_parts(
            self.id().as_str(),
            self.display_name(),
            self.binary_name(),
            self.capabilities(),
            self.binary_path_pref_key(),
            self.default_model_pref_key(),
            self.default_effort_pref_key(),
            self.ladder_pref_key(),
            self.permission_mode_pref_key(),
        )
    }

    // -- Spawning, detection, profiles, session copy --

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>>;

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus;

    fn profile_env(&self, args: &SpawnArgs<'_>) -> std::io::Result<Vec<(OsString, OsString)>> {
        let _ = args;
        Ok(Vec::new())
    }

    /// Clean up stale per-session runtime files owned by this driver on startup.
    fn sweep_stale_session_files(&self, workspace_path: &std::path::Path) {
        let _ = workspace_path;
    }

    /// Build a terminal sign-in suggestion for `target`, or `None` when this
    /// agent does not offer CLI sign-in for it.
    fn sign_in_suggestion(
        &self,
        target: &AgentSignInTarget,
        reason: SignInReason,
        gateway: bool,
        binary_override: Option<&str>,
    ) -> Option<SignInSuggestion> {
        let _ = (target, reason, gateway, binary_override);
        None
    }

    // -- Models, menus & intelligence ladders --

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        Arc::from([])
    }

    fn effort_options(&self) -> &'static [CcMenuOption] {
        &[]
    }

    fn command_definitions(&self) -> serde_json::Value {
        super::agent_commands::model_and_effort_commands(
            &self.model_options(),
            self.effort_options(),
        )
    }

    fn validate_model(&self, model: Option<&str>) -> Result<Option<String>, String> {
        crate::llm::coding_agent_models::validate_model_against(
            self.id().as_str(),
            model,
            &self.model_options(),
        )
    }

    fn validate_model_id(&self, value: &str) -> Result<(), String> {
        let options = self.model_options();
        if options.iter().any(|m| m.value == value) {
            Ok(())
        } else {
            Err(format!("Unknown {} model: {value:?}", self.display_name()))
        }
    }

    /// Context window override for `model` when this agent runs a different
    /// window than the model registry infers.
    fn context_window(&self, _model: &str) -> Option<usize> {
        None
    }

    /// Resolve `(default_model, default_effort)` from the agent's local
    /// settings/env scope when no caller pinned them.
    fn resolve_session_defaults(
        &self,
        _env: &[(String, String)],
        _config_dir: Option<&Path>,
        _project_dir: &Path,
    ) -> (Option<String>, Option<String>) {
        (None, None)
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        let _ = model;
        let Some(effort) = effort else {
            return Ok(None);
        };
        if self.effort_options().iter().any(|e| e.value == effort) {
            Ok(Some(effort.to_string()))
        } else {
            Err(format!(
                "Unknown {} reasoning effort: {effort:?}",
                self.display_name()
            ))
        }
    }

    /// Reconcile a model id echoed by the agent back to the canonical model id
    /// Lucidos tracks for the session.
    fn reconcile_model_id(&self, _requested: Option<&str>, reported: &str) -> String {
        reported.to_string()
    }

    /// When the agent silently substituted another model for the pinned one
    /// Lucidos requested, return the served model id.
    fn substituted_model_id(&self, _requested: Option<&str>, _reported: &str) -> Option<String> {
        None
    }

    /// Whether the agent's model discovery marked `model` refused for this
    /// account.
    fn is_model_refused(&self, _model: &str) -> bool {
        false
    }

    /// Optional provenance payload describing discovered model metadata.
    fn models_provenance(&self) -> Option<serde_json::Value> {
        None
    }

    /// Discover repo-local commands and skills on disk for drivers that scan
    /// the repo instead of waiting solely for a runtime `Init` event.
    fn discover_repo_commands(&self, _repo_root: &Path) -> Option<CcCommandsInfo> {
        None
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        &[]
    }

    fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
        &[]
    }

    /// True when this agent runs models through the workspace's configured
    /// provider routes rather than its own CLI account.
    fn uses_workspace_provider_routes(&self) -> bool {
        false
    }

    /// Resolve the reasoning effort in force for a turn: some CLIs honour the
    /// spawn-time flag even when init telemetry omits it, while others report
    /// the active effort directly.
    fn effort_in_force(
        &self,
        spawn_effort: Option<&str>,
        reported_effort: Option<String>,
    ) -> Option<String> {
        let _ = spawn_effort;
        reported_effort
    }

    /// True when the engine holds conversation blocks across turns for this
    /// agent rather than injecting them on every prompt.
    fn supports_held_blocks(&self) -> bool {
        false
    }

    /// True when the temporary auto-compact trial applies to this agent.
    /// Temporary measure: `docs/temporary-measures.md` § "Auto-compact trial".
    fn supports_auto_compact(&self) -> bool {
        false
    }

    /// True when model-specific notes-visibility overrides apply to this agent.
    fn supports_notes_visibility(&self) -> bool {
        false
    }

    /// Whether a spawn on `spawn_model` shows progress notes before tool calls.
    fn notes_visibility(&self, _spawn_model: Option<&str>) -> NotesVisibility {
        NotesVisibility::Shown
    }

    /// Read the stored permission-mode preference value for this driver, if it
    /// defines a permission-mode preference key.
    async fn stored_permission_mode(&self, pool: &PgPool) -> Option<String> {
        let key = self.permission_mode_pref_key()?;
        read_pref_optional(pool, key).await
    }

    /// Resolve the auto-compact trial setting for a spawn, if applicable.
    async fn resolve_auto_compact(
        &self,
        _pool: &PgPool,
        _thread_id: Uuid,
        _user_env_vars: &[(String, String)],
    ) -> Option<AutoCompactSetting> {
        None
    }

    /// Resolve extra directories granted outside the repo for this spawn.
    async fn resolve_additional_directories(
        &self,
        _worktree: &Path,
        _workspace_root: &Path,
    ) -> Vec<PathBuf> {
        Vec::new()
    }

    async fn ask_session_copy(
        &self,
        args: SpawnArgs<'_>,
        text: &str,
        images: &[ChatImage],
        copy: SessionCopyAsk,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        let _ = (args, text, images, copy);
        Err(format!("{} does not support session copy", self.display_name()).into())
    }

    async fn ask_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        let _ = (args, question, images, deadline);
        Err(format!("{} does not support side questions", self.display_name()).into())
    }

    /// Build a sandboxed CLI command that probes this agent's authentication
    /// status, when the agent supports one.
    fn auth_status_command(
        &self,
        _args: &SpawnArgs<'_>,
    ) -> Option<std::io::Result<SandboxedCommand>> {
        None
    }

    // -- Model discovery lifecycle --

    fn start_model_discovery(&self, _pool: PgPool, _workspace_path: PathBuf) {}

    fn refresh_models_if_stale(
        &self,
        _pool: PgPool,
        _workspace_path: PathBuf,
        _reported_version: Option<&str>,
        _reported_account: Option<&AccountPin>,
    ) {
    }

    fn record_model_refusal(
        &self,
        _workspace_path: &Path,
        _model: &str,
        _reported_version: Option<&str>,
        _session: Option<&AccountPin>,
        _live: Option<&AccountPin>,
    ) -> bool {
        false
    }

    fn model_refusal_untold(&self, _model: &str) -> bool {
        false
    }

    fn record_model_refusal_told(&self, _workspace_path: &Path, _model: &str) {}

    fn record_model_served(
        &self,
        _workspace_path: &Path,
        _model: &str,
        _session: Option<&AccountPin>,
        _live: Option<&AccountPin>,
    ) {
    }

    fn observe_live_account(&self, _workspace_path: &Path, _live: Option<&AccountPin>) {}

    // -- Permissions --

    /// Classify a raw tool name raised by this agent into its canonical
    /// permission category.
    fn canonicalize_tool_name(&self, _raw_tool: &str) -> CanonicalTool {
        CanonicalTool::Other
    }

    /// Whether a broad standing grant (bare tool name) is effective for `tool`.
    fn allows_broad_grant(&self, _tool: &str) -> bool {
        true
    }

    /// Render standing workspace grants into an agent CLI allowlist flag
    /// (such as `--allowedTools`). Returns `None` when the agent enforces
    /// grants solely through the engine permission gate.
    fn render_allowed_tools(&self, standing_grants: Vec<String>) -> Option<String> {
        let _ = standing_grants;
        None
    }
}

/// Bridges an extracted [`CodingAgentDriver`] back to the legacy
/// [`AgentRuntime`] trait until all callers spawn through `AgentRegistry`.
pub(crate) struct DriverRuntimeAdapter {
    kind: CodingAgent,
    driver: Arc<dyn CodingAgentDriver>,
}

impl DriverRuntimeAdapter {
    pub(crate) fn wrap(
        kind: CodingAgent,
        driver: Arc<dyn CodingAgentDriver>,
    ) -> Arc<dyn AgentRuntime> {
        Arc::new(Self { kind, driver })
    }
}

#[async_trait]
impl AgentRuntime for DriverRuntimeAdapter {
    fn kind(&self) -> CodingAgent {
        self.kind
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        self.driver.spawn(args, cancel).await
    }
}

pub const FILE_TOOL_NO_BROAD: &[&str] = &["Edit", "ExitPlanMode", "NotebookEdit", "Write"];

pub fn canonicalize_standard_file_tool(raw_tool: &str) -> CanonicalTool {
    match raw_tool {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => CanonicalTool::FileWrite,
        "Read" | "Grep" | "Glob" => CanonicalTool::FileRead,
        "Skill" => CanonicalTool::Skill,
        _ => CanonicalTool::Other,
    }
}

pub(crate) fn merge_protected_path_markers<'a>(
    driver_marker_sets: impl IntoIterator<Item = &'a [&'static str]>,
) -> Vec<&'static str> {
    let mut markers =
        crate::engine::coding_command_grants::UNIVERSAL_PROTECTED_PATH_MARKERS.to_vec();
    for set in driver_marker_sets {
        for &marker in set {
            if !markers.contains(&marker) {
                markers.push(marker);
            }
        }
    }
    markers
}

pub(crate) fn first_canonical_tool(
    classifications: impl IntoIterator<Item = CanonicalTool>,
) -> CanonicalTool {
    classifications
        .into_iter()
        .find(|canonical| *canonical != CanonicalTool::Other)
        .unwrap_or(CanonicalTool::Other)
}

/// Generic test-only driver with no reference to any concrete coding agent.
#[cfg(any(test, feature = "test-support"))]
pub struct StubAgentDriver {
    id: AgentId,
    display_name: String,
    binary_name: String,
    capabilities: AgentCapabilities,
    legacy_branch_prefixes: &'static [&'static str],
    protected_path_markers: &'static [&'static str],
    mutating_gate_exempt_routes: &'static [&'static str],
    pref_specs: Vec<&'static PrefSpec>,
    binary_path_pref_key: &'static str,
    default_model_pref_key: &'static str,
    default_effort_pref_key: &'static str,
    ladder_pref_key: &'static str,
    permission_mode_pref_key: Option<&'static str>,
    tool_canonicalizer: Option<fn(&str) -> CanonicalTool>,
    broad_grant_policy: Option<fn(&str) -> bool>,
    allowed_tools_renderer: Option<fn(Vec<String>) -> Option<String>>,
    uses_spawn_effort_in_force: bool,
    review_unavailable_reason: Option<&'static str>,
}

#[cfg(any(test, feature = "test-support"))]
impl StubAgentDriver {
    pub fn new(id: &str) -> Self {
        let parsed = AgentId::new(id).expect("stub agent id must be valid kebab-case");
        Self {
            display_name: format!("Stub ({})", parsed.as_str()),
            binary_name: parsed.as_str().to_string(),
            id: parsed,
            capabilities: AgentCapabilities::default(),
            legacy_branch_prefixes: &[],
            protected_path_markers: &[],
            mutating_gate_exempt_routes: &[],
            pref_specs: Vec::new(),
            binary_path_pref_key: "coding_agent_stub_path",
            default_model_pref_key: "model_stub_agent",
            default_effort_pref_key: "reasoning_stub_agent",
            ladder_pref_key: "intelligence_ladder_stub_agent",
            permission_mode_pref_key: None,
            tool_canonicalizer: None,
            broad_grant_policy: None,
            allowed_tools_renderer: None,
            uses_spawn_effort_in_force: false,
            review_unavailable_reason: None,
        }
    }

    pub fn with_review_unavailable_reason(mut self, reason: &'static str) -> Self {
        self.review_unavailable_reason = Some(reason);
        self
    }

    pub fn with_spawn_effort_in_force(mut self, yes: bool) -> Self {
        self.uses_spawn_effort_in_force = yes;
        self
    }

    pub fn with_capabilities(mut self, capabilities: AgentCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn with_legacy_branch_prefixes(mut self, prefixes: &'static [&'static str]) -> Self {
        self.legacy_branch_prefixes = prefixes;
        self
    }

    pub fn with_protected_path_markers(mut self, markers: &'static [&'static str]) -> Self {
        self.protected_path_markers = markers;
        self
    }

    pub fn with_mutating_gate_exempt_routes(mut self, routes: &'static [&'static str]) -> Self {
        self.mutating_gate_exempt_routes = routes;
        self
    }

    pub fn with_pref_specs(mut self, specs: Vec<&'static PrefSpec>) -> Self {
        self.pref_specs = specs;
        self
    }

    pub fn with_pref_keys(
        mut self,
        binary: &'static str,
        model: &'static str,
        effort: &'static str,
        ladder: &'static str,
    ) -> Self {
        self.binary_path_pref_key = binary;
        self.default_model_pref_key = model;
        self.default_effort_pref_key = effort;
        self.ladder_pref_key = ladder;
        self
    }

    pub fn with_permission_mode_pref_key(mut self, key: &'static str) -> Self {
        self.permission_mode_pref_key = Some(key);
        self
    }

    pub fn with_tool_canonicalizer(mut self, f: fn(&str) -> CanonicalTool) -> Self {
        self.tool_canonicalizer = Some(f);
        self
    }

    pub fn with_broad_grant_policy(mut self, f: fn(&str) -> bool) -> Self {
        self.broad_grant_policy = Some(f);
        self
    }

    pub fn with_allowed_tools_renderer(mut self, f: fn(Vec<String>) -> Option<String>) -> Self {
        self.allowed_tools_renderer = Some(f);
        self
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for StubAgentDriver {
    fn default() -> Self {
        Self::new("stub-agent")
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl CodingAgentDriver for StubAgentDriver {
    fn id(&self) -> &AgentId {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn review_unavailable_reason(&self) -> Option<&'static str> {
        self.review_unavailable_reason
    }

    fn binary_name(&self) -> &str {
        &self.binary_name
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.capabilities
    }

    fn legacy_branch_prefixes(&self) -> &'static [&'static str] {
        self.legacy_branch_prefixes
    }

    fn protected_path_markers(&self) -> &'static [&'static str] {
        self.protected_path_markers
    }

    fn mutating_gate_exempt_routes(&self) -> &'static [&'static str] {
        self.mutating_gate_exempt_routes
    }

    fn effort_in_force(
        &self,
        spawn_effort: Option<&str>,
        reported_effort: Option<String>,
    ) -> Option<String> {
        if self.uses_spawn_effort_in_force {
            spawn_effort.map(String::from)
        } else {
            reported_effort
        }
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        self.pref_specs.clone()
    }

    fn binary_path_pref_key(&self) -> &'static str {
        self.binary_path_pref_key
    }

    fn default_model_pref_key(&self) -> &'static str {
        self.default_model_pref_key
    }

    fn default_effort_pref_key(&self) -> &'static str {
        self.default_effort_pref_key
    }

    fn ladder_pref_key(&self) -> &'static str {
        self.ladder_pref_key
    }

    fn permission_mode_pref_key(&self) -> Option<&'static str> {
        self.permission_mode_pref_key
    }

    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        match self.tool_canonicalizer {
            Some(f) => f(raw_tool),
            None => CanonicalTool::Other,
        }
    }

    fn allows_broad_grant(&self, tool: &str) -> bool {
        self.broad_grant_policy.is_none_or(|f| f(tool))
    }

    fn render_allowed_tools(&self, standing_grants: Vec<String>) -> Option<String> {
        self.allowed_tools_renderer.and_then(|f| f(standing_grants))
    }

    async fn spawn(
        &self,
        _args: SpawnArgs<'_>,
        _cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!(
            "StubAgentDriver::spawn({}) called in a test without a runtime driver",
            self.id.as_str()
        )
        .into())
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        AgentBinaryStatus {
            path: override_path.map(str::to_owned),
            source: if override_path.is_some() {
                "override"
            } else {
                "not-found"
            },
            valid: false,
            error: None,
            version: None,
        }
    }
}
