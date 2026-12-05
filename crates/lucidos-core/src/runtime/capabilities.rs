//! Capability data reported by every registered coding-agent driver.
//!
//! Engine crates branch on these flags and enums rather than inspecting an
//! agent identifier. The same struct serializes into the generated frontend
//! `agent-catalog.ts` so UI screens render from driver metadata.

/// How a coding agent signs in when credentials are missing or expired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignInKind {
    /// Interactive CLI login (or gateway-provided token) suggested by the driver.
    CliLogin,
    /// Only MCP server sign-in applies; the agent binary itself has no CLI login.
    McpOnly,
    /// The agent uses Lucidos-managed model routes and needs no separate sign-in.
    #[default]
    None,
}

/// When the engine watches for an MCP server sign-in prompt from this agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpSignInTrigger {
    /// Detect sign-in prompts when the agent invokes an MCP tool.
    OnToolCall,
    /// Detect sign-in needs from the agent's reported MCP server statuses.
    OnStatusReport,
    /// No MCP sign-in watcher applies.
    #[default]
    None,
}

/// How the driver enforces Lucidos's generic permission grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionModel {
    /// Out-of-band hook + CLI allowlist flags (for example `--allowedTools`).
    #[default]
    HookAndFlags,
    /// In-band sandbox approval channel (`RunningAgent::permission_rx`).
    SandboxApproval,
    /// In-process gate extension that queries Lucidos's permission endpoint.
    GateExtension,
}

/// How a picked skill from the command menu is inserted into the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkillInvocation {
    /// No command or skill menu.
    #[default]
    None,
    /// Insert as `/<name>`.
    Slash,
    /// Insert as `/skill:<name>`.
    SkillPrefix,
}

/// Pure data contract describing what a registered coding-agent driver supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct AgentCapabilities {
    pub sign_in_kind: SignInKind,
    pub mcp_sign_in_trigger: McpSignInTrigger,
    pub supports_side_questions: bool,
    pub supports_session_copy: bool,
    pub supports_cache_keep_alive: bool,
    pub supports_plan_gate: bool,
    pub supports_account_pin: bool,
    pub supports_model_discovery: bool,
    pub supports_managed_install: bool,
    #[serde(default)]
    pub supports_mid_turn_queueing: bool,
    pub permission_model: PermissionModel,
    pub skill_invocation: SkillInvocation,
}

/// Static metadata describing a registered coding agent for frontend codegen
/// (`agent-catalog.ts`) and settings panels.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentCatalogEntry {
    pub id: String,
    pub status_key: String,
    pub display_name: String,
    pub binary_name: String,
    pub capabilities: AgentCapabilities,
    pub binary_path_pref_key: String,
    pub default_model_pref_key: String,
    pub default_effort_pref_key: String,
    pub ladder_pref_key: String,
    pub permission_mode_pref_key: Option<String>,
}

impl AgentCatalogEntry {
    /// Construct a catalog entry from driver metadata, deriving `status_key`
    /// from `id` in one place.
    #[allow(clippy::too_many_arguments)]
    pub fn from_driver_parts(
        id: &str,
        display_name: &str,
        binary_name: &str,
        capabilities: AgentCapabilities,
        binary_path_pref_key: &str,
        default_model_pref_key: &str,
        default_effort_pref_key: &str,
        ladder_pref_key: &str,
        permission_mode_pref_key: Option<&str>,
    ) -> Self {
        Self {
            id: id.to_string(),
            status_key: id.replace('-', "_"),
            display_name: display_name.to_string(),
            binary_name: binary_name.to_string(),
            capabilities,
            binary_path_pref_key: binary_path_pref_key.to_string(),
            default_model_pref_key: default_model_pref_key.to_string(),
            default_effort_pref_key: default_effort_pref_key.to_string(),
            ladder_pref_key: ladder_pref_key.to_string(),
            permission_mode_pref_key: permission_mode_pref_key.map(str::to_string),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_serialize_kebab_case_enums_and_roundtrip() {
        let caps = AgentCapabilities {
            sign_in_kind: SignInKind::CliLogin,
            mcp_sign_in_trigger: McpSignInTrigger::OnStatusReport,
            supports_side_questions: true,
            supports_session_copy: false,
            supports_cache_keep_alive: true,
            supports_plan_gate: true,
            supports_account_pin: true,
            supports_model_discovery: true,
            supports_managed_install: false,
            supports_mid_turn_queueing: true,
            permission_model: PermissionModel::SandboxApproval,
            skill_invocation: SkillInvocation::SkillPrefix,
        };
        let value = serde_json::to_value(caps).expect("serializes");
        assert_eq!(value["sign_in_kind"], "cli-login");
        assert_eq!(value["mcp_sign_in_trigger"], "on-status-report");
        assert_eq!(value["permission_model"], "sandbox-approval");
        assert_eq!(value["skill_invocation"], "skill-prefix");
        assert_eq!(value["supports_side_questions"], true);
        assert_eq!(value["supports_managed_install"], false);
        assert_eq!(value["supports_mid_turn_queueing"], true);

        let back: AgentCapabilities = serde_json::from_value(value).expect("deserializes");
        assert_eq!(back, caps);
    }

    #[test]
    fn default_capabilities_are_minimal() {
        let caps = AgentCapabilities::default();
        assert_eq!(caps.sign_in_kind, SignInKind::None);
        assert_eq!(caps.mcp_sign_in_trigger, McpSignInTrigger::None);
        assert_eq!(caps.permission_model, PermissionModel::HookAndFlags);
        assert_eq!(caps.skill_invocation, SkillInvocation::None);
        assert!(!caps.supports_side_questions);
        assert!(!caps.supports_session_copy);
        assert!(!caps.supports_cache_keep_alive);
        assert!(!caps.supports_plan_gate);
        assert!(!caps.supports_account_pin);
        assert!(!caps.supports_model_discovery);
        assert!(!caps.supports_managed_install);
        assert!(!caps.supports_mid_turn_queueing);
    }
}
