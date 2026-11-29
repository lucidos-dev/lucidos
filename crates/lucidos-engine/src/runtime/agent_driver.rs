//! Generic coding-agent driver trait and temporary Step 1 bridge.
//!
//! Engine layers interact with coding agents exclusively through
//! [`CodingAgentDriver`] and [`super::agent_registry::AgentRegistry`],
//! dispatching on [`AgentCapabilities`] instead of concrete agent names.
//!
//! During the incremental migration (Steps 1 to 8), [`LegacyCodingAgentDriver`]
//! adapts the existing [`AgentBackend`] and [`AgentRuntime`] implementations
//! into [`CodingAgentDriver`] instances.

use std::ffi::OsString;
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::core::preference_catalog::PrefSpec;
use crate::engine::types::ChatImage;

use super::agent_backend::AgentBackend;
use super::agent_runtime::{
    AgentBinaryStatus, AgentRuntime, CodingAgent, RunningAgent, SessionCopyAsk, SessionCopyReply,
    SpawnArgs,
};
use lucidos_core::runtime::{
    AgentCapabilities, AgentCatalogEntry, AgentId, McpSignInTrigger, PermissionModel, SignInKind,
};

/// Contract implemented by every registered coding-agent driver crate.
#[async_trait]
pub trait CodingAgentDriver: Send + Sync {
    // -- Identity & metadata --

    fn id(&self) -> &AgentId;

    fn display_name(&self) -> &str;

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

    /// Loopback HTTP path prefixes owned by this agent that bypass the
    /// mutating-request gate.
    fn mutating_gate_exempt_prefixes(&self) -> &'static [&'static str] {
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
}

/// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
/// ("CodingAgent enum-to-AgentRegistry migration bridge").
/// Adapts an existing [`CodingAgent`] + [`AgentBackend`] pair into a
/// [`CodingAgentDriver`].
pub struct LegacyCodingAgentDriver {
    agent: CodingAgent,
    id: AgentId,
    backend: Arc<dyn AgentBackend>,
    runtime: Arc<dyn AgentRuntime>,
}

impl LegacyCodingAgentDriver {
    pub fn new(
        agent: CodingAgent,
        backend: Arc<dyn AgentBackend>,
        runtime: Arc<dyn AgentRuntime>,
    ) -> Self {
        Self {
            id: agent.agent_id(),
            agent,
            backend,
            runtime,
        }
    }

    pub fn legacy_agent(&self) -> CodingAgent {
        self.agent
    }

    pub fn legacy_capabilities(agent: CodingAgent) -> AgentCapabilities {
        match agent {
            CodingAgent::ClaudeCode => AgentCapabilities {
                sign_in_kind: SignInKind::CliLogin,
                mcp_sign_in_trigger: McpSignInTrigger::OnToolCall,
                supports_side_questions: true,
                supports_session_copy: true,
                supports_cache_keep_alive: true,
                supports_plan_gate: true,
                supports_account_pin: true,
                supports_model_discovery: true,
                supports_managed_install: false,
                permission_model: PermissionModel::HookAndFlags,
            },
            CodingAgent::Codex => AgentCapabilities {
                sign_in_kind: SignInKind::CliLogin,
                mcp_sign_in_trigger: McpSignInTrigger::OnStatusReport,
                supports_side_questions: true,
                supports_session_copy: false,
                supports_cache_keep_alive: false,
                supports_plan_gate: true,
                supports_account_pin: false,
                supports_model_discovery: false,
                supports_managed_install: false,
                permission_model: PermissionModel::SandboxApproval,
            },
            CodingAgent::Pi => AgentCapabilities {
                sign_in_kind: SignInKind::None,
                mcp_sign_in_trigger: McpSignInTrigger::None,
                supports_side_questions: true,
                supports_session_copy: false,
                supports_cache_keep_alive: false,
                supports_plan_gate: true,
                supports_account_pin: false,
                supports_model_discovery: false,
                supports_managed_install: true,
                permission_model: PermissionModel::GateExtension,
            },
        }
    }

    pub fn legacy_binary_name(agent: CodingAgent) -> &'static str {
        match agent {
            CodingAgent::ClaudeCode => "claude",
            CodingAgent::Codex => "codex",
            CodingAgent::Pi => "pi",
        }
    }

    pub fn legacy_binary_path_pref_key(agent: CodingAgent) -> &'static str {
        match agent {
            CodingAgent::ClaudeCode => crate::core::prefs::CODING_AGENT_CLAUDE_PATH.key(),
            CodingAgent::Codex => crate::core::prefs::CODING_AGENT_CODEX_PATH.key(),
            CodingAgent::Pi => crate::core::prefs::CODING_AGENT_PI_PATH.key(),
        }
    }

    pub fn legacy_default_model_pref_key(agent: CodingAgent) -> &'static str {
        match agent {
            CodingAgent::ClaudeCode => crate::core::prefs::MODEL_CLAUDE_CODE.key(),
            CodingAgent::Codex => crate::core::prefs::MODEL_CODEX.key(),
            CodingAgent::Pi => crate::core::prefs::MODEL_PI.key(),
        }
    }

    pub fn legacy_default_effort_pref_key(agent: CodingAgent) -> &'static str {
        match agent {
            CodingAgent::ClaudeCode => crate::core::prefs::REASONING_CLAUDE_CODE.key(),
            CodingAgent::Codex => crate::core::prefs::REASONING_CODEX.key(),
            CodingAgent::Pi => crate::core::prefs::REASONING_PI.key(),
        }
    }

    pub fn legacy_ladder_pref_key(agent: CodingAgent) -> &'static str {
        match agent {
            CodingAgent::ClaudeCode => crate::core::prefs::INTELLIGENCE_LADDER_CLAUDE_CODE.key(),
            CodingAgent::Codex => crate::core::prefs::INTELLIGENCE_LADDER_CODEX.key(),
            CodingAgent::Pi => crate::core::prefs::INTELLIGENCE_LADDER_PI.key(),
        }
    }

    pub fn legacy_permission_mode_pref_key(agent: CodingAgent) -> Option<&'static str> {
        match agent {
            CodingAgent::ClaudeCode => {
                Some(crate::core::prefs::CODING_AGENT_CLAUDE_PERMISSION_MODE.key())
            }
            CodingAgent::Codex | CodingAgent::Pi => None,
        }
    }

    pub fn legacy_pref_specs_for(agent: CodingAgent) -> Vec<&'static PrefSpec> {
        use crate::core::prefs;
        match agent {
            CodingAgent::ClaudeCode => vec![
                &prefs::CODING_AGENT_CLAUDE_PATH.spec,
                &prefs::CODING_AGENT_CLAUDE_PERMISSION_MODE.spec,
                &prefs::CODING_AGENT_AUTO_COMPACT_TRIAL.spec,
                &prefs::MODEL_CLAUDE_CODE.spec,
                &prefs::REASONING_CLAUDE_CODE.spec,
                &prefs::INTELLIGENCE_LADDER_CLAUDE_CODE.spec,
            ],
            CodingAgent::Codex => vec![
                &prefs::CODING_AGENT_CODEX_PATH.spec,
                &prefs::MODEL_CODEX.spec,
                &prefs::REASONING_CODEX.spec,
                &prefs::INTELLIGENCE_LADDER_CODEX.spec,
            ],
            CodingAgent::Pi => vec![
                &prefs::CODING_AGENT_PI_PATH.spec,
                &prefs::MODEL_PI.spec,
                &prefs::REASONING_PI.spec,
                &prefs::INTELLIGENCE_LADDER_PI.spec,
            ],
        }
    }

    /// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
    /// ("CodingAgent enum-to-AgentRegistry migration bridge").
    /// Builds catalog entries for all legacy agents without needing a runtime context.
    pub fn legacy_catalog_entries() -> Vec<AgentCatalogEntry> {
        CodingAgent::ALL
            .into_iter()
            .map(|agent| {
                AgentCatalogEntry::from_driver_parts(
                    agent.as_str(),
                    agent.display_name(),
                    Self::legacy_binary_name(agent),
                    Self::legacy_capabilities(agent),
                    Self::legacy_binary_path_pref_key(agent),
                    Self::legacy_default_model_pref_key(agent),
                    Self::legacy_default_effort_pref_key(agent),
                    Self::legacy_ladder_pref_key(agent),
                    Self::legacy_permission_mode_pref_key(agent),
                )
            })
            .collect()
    }

    /// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
    /// ("CodingAgent enum-to-AgentRegistry migration bridge").
    pub fn legacy_pref_specs() -> Vec<&'static PrefSpec> {
        CodingAgent::ALL
            .into_iter()
            .flat_map(Self::legacy_pref_specs_for)
            .collect()
    }
}

#[async_trait]
impl CodingAgentDriver for LegacyCodingAgentDriver {
    fn id(&self) -> &AgentId {
        &self.id
    }

    fn display_name(&self) -> &str {
        self.agent.display_name()
    }

    fn binary_name(&self) -> &str {
        Self::legacy_binary_name(self.agent)
    }

    fn capabilities(&self) -> AgentCapabilities {
        Self::legacy_capabilities(self.agent)
    }

    fn legacy_branch_prefixes(&self) -> &'static [&'static str] {
        match self.agent {
            CodingAgent::ClaudeCode => &[crate::engine::git_ops::LEGACY_BRANCH_PREFIX],
            CodingAgent::Codex | CodingAgent::Pi => &[],
        }
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        Self::legacy_pref_specs_for(self.agent)
    }

    fn binary_path_pref_key(&self) -> &'static str {
        Self::legacy_binary_path_pref_key(self.agent)
    }

    fn default_model_pref_key(&self) -> &'static str {
        Self::legacy_default_model_pref_key(self.agent)
    }

    fn default_effort_pref_key(&self) -> &'static str {
        Self::legacy_default_effort_pref_key(self.agent)
    }

    fn ladder_pref_key(&self) -> &'static str {
        Self::legacy_ladder_pref_key(self.agent)
    }

    fn permission_mode_pref_key(&self) -> Option<&'static str> {
        Self::legacy_permission_mode_pref_key(self.agent)
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        self.runtime.spawn(args, cancel).await
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        self.backend
            .detect_agent_binary_with_version(self.agent, override_path)
            .await
    }

    fn profile_env(&self, args: &SpawnArgs<'_>) -> std::io::Result<Vec<(OsString, OsString)>> {
        self.backend.profile_env(self.agent, args)
    }

    async fn ask_session_copy(
        &self,
        args: SpawnArgs<'_>,
        text: &str,
        images: &[ChatImage],
        copy: SessionCopyAsk,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        if !self.capabilities().supports_session_copy {
            return Err(format!("{} does not support session copy", self.display_name()).into());
        }
        self.backend
            .ask_session_copy(args, text, images, copy)
            .await
    }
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
    mutating_gate_exempt_prefixes: &'static [&'static str],
    pref_specs: Vec<&'static PrefSpec>,
    permission_mode_pref_key: Option<&'static str>,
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
            mutating_gate_exempt_prefixes: &[],
            pref_specs: Vec::new(),
            permission_mode_pref_key: None,
        }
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

    pub fn with_mutating_gate_exempt_prefixes(mut self, prefixes: &'static [&'static str]) -> Self {
        self.mutating_gate_exempt_prefixes = prefixes;
        self
    }

    pub fn with_pref_specs(mut self, specs: Vec<&'static PrefSpec>) -> Self {
        self.pref_specs = specs;
        self
    }

    pub fn with_permission_mode_pref_key(mut self, key: &'static str) -> Self {
        self.permission_mode_pref_key = Some(key);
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

    fn mutating_gate_exempt_prefixes(&self) -> &'static [&'static str] {
        self.mutating_gate_exempt_prefixes
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        self.pref_specs.clone()
    }

    fn binary_path_pref_key(&self) -> &'static str {
        "coding_agent_stub_path"
    }

    fn default_model_pref_key(&self) -> &'static str {
        "model_stub_agent"
    }

    fn default_effort_pref_key(&self) -> &'static str {
        "reasoning_stub_agent"
    }

    fn ladder_pref_key(&self) -> &'static str {
        "intelligence_ladder_stub_agent"
    }

    fn permission_mode_pref_key(&self) -> Option<&'static str> {
        self.permission_mode_pref_key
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
