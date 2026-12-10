// AUTO-GENERATED. Do not edit by hand.
// Regenerate: ./scripts/codegen.sh
//
// Source of truth: registered CodingAgentDriver metadata assembled by
// crates/lucidos-engine-bin/src/bin/lucidos-codegen.rs.

export interface AgentCapabilities {
  readonly sign_in_kind: "cli-login" | "mcp-only" | "none";
  readonly mcp_sign_in_trigger: "on-tool-call" | "on-status-report" | "none";
  readonly supports_side_questions: boolean;
  readonly supports_session_copy: boolean;
  readonly supports_cache_keep_alive: boolean;
  readonly supports_plan_gate: boolean;
  readonly supports_account_pin: boolean;
  readonly supports_model_discovery: boolean;
  readonly supports_managed_install: boolean;
  readonly supports_mid_turn_queueing: boolean;
  readonly permission_model: "hook-and-flags" | "sandbox-approval" | "gate-extension";
  readonly skill_invocation: "none" | "slash" | "skill-prefix";
}

export const AGENT_CATALOG = [
  {
    id: "claude-code",
    statusKey: "claude_code",
    displayName: "Claude Code",
    binaryName: "claude",
    capabilities: {
      sign_in_kind: "cli-login",
      mcp_sign_in_trigger: "on-tool-call",
      supports_side_questions: true,
      supports_session_copy: true,
      supports_cache_keep_alive: true,
      supports_plan_gate: true,
      supports_account_pin: true,
      supports_model_discovery: true,
      supports_managed_install: true,
      supports_mid_turn_queueing: true,
      permission_model: "hook-and-flags",
      skill_invocation: "slash",
    },
    prefs: {
      binaryPath: "coding_agent_claude_path",
      defaultModel: "model_claude_code",
      defaultEffort: "reasoning_claude_code",
      ladder: "intelligence_ladder_claude_code",
      permissionMode: "coding_agent_claude_permission_mode",
    },
  },
  {
    id: "codex",
    statusKey: "codex",
    displayName: "Codex",
    binaryName: "codex",
    capabilities: {
      sign_in_kind: "cli-login",
      mcp_sign_in_trigger: "on-status-report",
      supports_side_questions: true,
      supports_session_copy: false,
      supports_cache_keep_alive: false,
      supports_plan_gate: true,
      supports_account_pin: false,
      supports_model_discovery: false,
      supports_managed_install: true,
      supports_mid_turn_queueing: false,
      permission_model: "sandbox-approval",
      skill_invocation: "slash",
    },
    prefs: {
      binaryPath: "coding_agent_codex_path",
      defaultModel: "model_codex",
      defaultEffort: "reasoning_codex",
      ladder: "intelligence_ladder_codex",
      permissionMode: null,
    },
  },
  {
    id: "pi",
    statusKey: "pi",
    displayName: "Pi",
    binaryName: "pi",
    capabilities: {
      sign_in_kind: "none",
      mcp_sign_in_trigger: "none",
      supports_side_questions: true,
      supports_session_copy: false,
      supports_cache_keep_alive: false,
      supports_plan_gate: true,
      supports_account_pin: false,
      supports_model_discovery: false,
      supports_managed_install: true,
      supports_mid_turn_queueing: true,
      permission_model: "gate-extension",
      skill_invocation: "skill-prefix",
    },
    prefs: {
      binaryPath: "coding_agent_pi_path",
      defaultModel: "model_pi",
      defaultEffort: "reasoning_pi",
      ladder: "intelligence_ladder_pi",
      permissionMode: null,
    },
  },
  {
    id: "copilot",
    statusKey: "copilot",
    displayName: "Copilot",
    binaryName: "copilot",
    capabilities: {
      sign_in_kind: "none",
      mcp_sign_in_trigger: "none",
      supports_side_questions: true,
      supports_session_copy: false,
      supports_cache_keep_alive: false,
      supports_plan_gate: true,
      supports_account_pin: false,
      supports_model_discovery: true,
      supports_managed_install: true,
      supports_mid_turn_queueing: true,
      permission_model: "sandbox-approval",
      skill_invocation: "slash",
    },
    prefs: {
      binaryPath: "coding_agent_copilot_path",
      defaultModel: "model_copilot",
      defaultEffort: "reasoning_copilot",
      ladder: "intelligence_ladder_copilot",
      permissionMode: null,
    },
  },
] as const;

export type AgentCatalogEntry = (typeof AGENT_CATALOG)[number];
export type RegisteredAgentId = AgentCatalogEntry["id"];
