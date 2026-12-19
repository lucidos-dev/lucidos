use super::{quoted, REGENERATE};
use lucidos_core::runtime::{
    AgentCatalogEntry, McpSignInTrigger, PermissionModel, SignInKind, SkillInvocation,
};

fn sign_in_kind_wire(kind: SignInKind) -> &'static str {
    match kind {
        SignInKind::CliLogin => "cli-login",
        SignInKind::McpOnly => "mcp-only",
        SignInKind::None => "none",
    }
}

fn mcp_sign_in_trigger_wire(trigger: McpSignInTrigger) -> &'static str {
    match trigger {
        McpSignInTrigger::OnToolCall => "on-tool-call",
        McpSignInTrigger::OnStatusReport => "on-status-report",
        McpSignInTrigger::None => "none",
    }
}

fn permission_model_wire(model: PermissionModel) -> &'static str {
    match model {
        PermissionModel::HookAndFlags => "hook-and-flags",
        PermissionModel::SandboxApproval => "sandbox-approval",
        PermissionModel::GateExtension => "gate-extension",
    }
}

fn skill_invocation_wire(invocation: SkillInvocation) -> &'static str {
    match invocation {
        SkillInvocation::None => "none",
        SkillInvocation::Slash => "slash",
        SkillInvocation::SkillPrefix => "skill-prefix",
    }
}

pub fn render(entries: &[AgentCatalogEntry]) -> String {
    let mut out = String::new();
    out.push_str("// AUTO-GENERATED. Do not edit by hand.\n");
    out.push_str(&format!("// Regenerate: {REGENERATE}\n"));
    out.push_str("//\n");
    out.push_str("// Source of truth: registered CodingAgentDriver metadata assembled by\n");
    out.push_str("// crates/lucidos-engine-bin/src/bin/lucidos-codegen.rs.\n\n");

    out.push_str("export interface AgentCapabilities {\n");
    out.push_str("  readonly sign_in_kind: \"cli-login\" | \"mcp-only\" | \"none\";\n");
    out.push_str(
        "  readonly mcp_sign_in_trigger: \"on-tool-call\" | \"on-status-report\" | \"none\";\n",
    );
    out.push_str("  readonly supports_side_questions: boolean;\n");
    out.push_str("  readonly supports_session_copy: boolean;\n");
    out.push_str("  readonly supports_cache_keep_alive: boolean;\n");
    out.push_str("  readonly supports_plan_gate: boolean;\n");
    out.push_str("  readonly supports_account_pin: boolean;\n");
    out.push_str("  readonly supports_model_discovery: boolean;\n");
    out.push_str("  readonly supports_managed_install: boolean;\n");
    out.push_str("  readonly supports_mid_turn_queueing: boolean;\n");
    out.push_str(
        "  readonly permission_model: \"hook-and-flags\" | \"sandbox-approval\" | \"gate-extension\";\n",
    );
    out.push_str("  readonly skill_invocation: \"none\" | \"slash\" | \"skill-prefix\";\n");
    out.push_str("}\n\n");

    out.push_str("export const AGENT_CATALOG = [\n");
    for entry in entries {
        let caps = entry.capabilities;
        out.push_str("  {\n");
        out.push_str(&format!("    id: {},\n", quoted(&entry.id)));
        out.push_str(&format!("    statusKey: {},\n", quoted(&entry.status_key)));
        out.push_str(&format!(
            "    displayName: {},\n",
            quoted(&entry.display_name)
        ));
        out.push_str(&format!(
            "    binaryName: {},\n",
            quoted(&entry.binary_name)
        ));
        out.push_str("    capabilities: {\n");
        out.push_str(&format!(
            "      sign_in_kind: {},\n",
            quoted(sign_in_kind_wire(caps.sign_in_kind))
        ));
        out.push_str(&format!(
            "      mcp_sign_in_trigger: {},\n",
            quoted(mcp_sign_in_trigger_wire(caps.mcp_sign_in_trigger))
        ));
        out.push_str(&format!(
            "      supports_side_questions: {},\n",
            caps.supports_side_questions
        ));
        out.push_str(&format!(
            "      supports_session_copy: {},\n",
            caps.supports_session_copy
        ));
        out.push_str(&format!(
            "      supports_cache_keep_alive: {},\n",
            caps.supports_cache_keep_alive
        ));
        out.push_str(&format!(
            "      supports_plan_gate: {},\n",
            caps.supports_plan_gate
        ));
        out.push_str(&format!(
            "      supports_account_pin: {},\n",
            caps.supports_account_pin
        ));
        out.push_str(&format!(
            "      supports_model_discovery: {},\n",
            caps.supports_model_discovery
        ));
        out.push_str(&format!(
            "      supports_managed_install: {},\n",
            caps.supports_managed_install
        ));
        out.push_str(&format!(
            "      supports_mid_turn_queueing: {},\n",
            caps.supports_mid_turn_queueing
        ));
        out.push_str(&format!(
            "      permission_model: {},\n",
            quoted(permission_model_wire(caps.permission_model))
        ));
        out.push_str(&format!(
            "      skill_invocation: {},\n",
            quoted(skill_invocation_wire(caps.skill_invocation))
        ));
        out.push_str("    },\n");
        out.push_str("    prefs: {\n");
        out.push_str(&format!(
            "      binaryPath: {},\n",
            quoted(&entry.binary_path_pref_key)
        ));
        out.push_str(&format!(
            "      defaultModel: {},\n",
            quoted(&entry.default_model_pref_key)
        ));
        out.push_str(&format!(
            "      defaultEffort: {},\n",
            quoted(&entry.default_effort_pref_key)
        ));
        out.push_str(&format!(
            "      ladder: {},\n",
            quoted(&entry.ladder_pref_key)
        ));
        match entry.permission_mode_pref_key.as_deref() {
            Some(key) => out.push_str(&format!("      permissionMode: {},\n", quoted(key))),
            None => out.push_str("      permissionMode: null,\n"),
        }
        out.push_str("    },\n");
        out.push_str("  },\n");
    }
    out.push_str("] as const;\n\n");

    out.push_str("export type AgentCatalogEntry = (typeof AGENT_CATALOG)[number];\n");
    out.push_str("export type RegisteredAgentId = AgentCatalogEntry[\"id\"];\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_core::runtime::AgentCapabilities;

    #[test]
    fn renders_arbitrary_agent_catalog_entries_deterministically() {
        let entries = vec![AgentCatalogEntry {
            id: "alpha-agent".to_string(),
            status_key: "alpha_agent".to_string(),
            display_name: "Alpha Agent".to_string(),
            binary_name: "alpha".to_string(),
            capabilities: AgentCapabilities {
                sign_in_kind: SignInKind::McpOnly,
                mcp_sign_in_trigger: McpSignInTrigger::OnToolCall,
                supports_managed_install: true,
                permission_model: PermissionModel::GateExtension,
                ..AgentCapabilities::default()
            },
            binary_path_pref_key: "coding_agent_alpha_path".to_string(),
            default_model_pref_key: "model_alpha".to_string(),
            default_effort_pref_key: "reasoning_alpha".to_string(),
            ladder_pref_key: "intelligence_ladder_alpha".to_string(),
            permission_mode_pref_key: None,
        }];
        let rendered = render(&entries);
        assert!(rendered.contains("id: \"alpha-agent\""));
        assert!(rendered.contains("statusKey: \"alpha_agent\""));
        assert!(rendered.contains("displayName: \"Alpha Agent\""));
        assert!(rendered.contains("supports_managed_install: true"));
        assert!(rendered.contains("permissionMode: null"));
        assert_eq!(rendered, render(&entries));
    }
}
