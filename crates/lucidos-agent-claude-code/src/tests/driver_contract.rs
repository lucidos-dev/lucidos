use std::sync::Arc;

use lucidos_core::runtime::{
    CodingAgent, McpSignInTrigger, NotesVisibility, PermissionModel, SignInKind, SkillInvocation,
};
use lucidos_engine::runtime::agent_driver::{CanonicalTool, CodingAgentDriver};
use lucidos_engine::runtime::agent_registry::AgentRegistry;

use crate::{prefs, ClaudeCodeDriver};

#[test]
fn claude_code_driver_identity_and_capabilities() {
    let driver = ClaudeCodeDriver::new();
    let claude_id = CodingAgent::ClaudeCode.agent_id();
    assert_eq!(driver.id(), &claude_id);
    assert_eq!(driver.display_name(), "Claude Code");
    assert_eq!(driver.review_thread_title(), "Review (Claude)");
    assert_eq!(driver.binary_name(), "claude");

    let caps = driver.capabilities();
    assert_eq!(caps.sign_in_kind, SignInKind::CliLogin);
    assert_eq!(caps.mcp_sign_in_trigger, McpSignInTrigger::OnToolCall);
    assert!(caps.supports_side_questions);
    assert!(caps.supports_session_copy);
    assert!(caps.supports_cache_keep_alive);
    assert!(caps.supports_plan_gate);
    assert!(caps.supports_account_pin);
    assert!(caps.supports_model_discovery);
    assert!(caps.supports_managed_install);
    assert_eq!(caps.permission_model, PermissionModel::HookAndFlags);
    assert_eq!(caps.skill_invocation, SkillInvocation::Slash);
    assert_eq!(driver.legacy_branch_prefixes(), &["claude-code/"]);
    assert!(driver.mutating_gate_exempt_routes().is_empty());

    let builtin = AgentRegistry::test_builtin();
    let stub = builtin
        .get_agent(CodingAgent::ClaudeCode)
        .expect("ClaudeCode in test_builtin");
    assert_eq!(driver.capabilities(), stub.capabilities());
    assert_eq!(
        driver.legacy_branch_prefixes(),
        stub.legacy_branch_prefixes()
    );
    assert_eq!(
        driver.protected_path_markers(),
        stub.protected_path_markers()
    );
    for tool in ["Bash", "Edit", "Write", "Read", "Skill", "Other"] {
        assert_eq!(
            driver.canonicalize_tool_name(tool),
            stub.canonicalize_tool_name(tool)
        );
        assert_eq!(
            driver.allows_broad_grant(tool),
            stub.allows_broad_grant(tool)
        );
    }
}

#[test]
fn claude_code_driver_pref_keys_and_specs() {
    let driver = ClaudeCodeDriver::new();
    assert_eq!(
        driver.binary_path_pref_key(),
        prefs::CODING_AGENT_CLAUDE_PATH.key()
    );
    assert_eq!(
        driver.default_model_pref_key(),
        prefs::MODEL_CLAUDE_CODE.key()
    );
    assert_eq!(
        driver.default_effort_pref_key(),
        prefs::REASONING_CLAUDE_CODE.key()
    );
    assert_eq!(
        driver.ladder_pref_key(),
        prefs::INTELLIGENCE_LADDER_CLAUDE_CODE.key()
    );
    assert_eq!(
        driver.permission_mode_pref_key(),
        Some(prefs::CODING_AGENT_CLAUDE_PERMISSION_MODE.key())
    );
    let keys: Vec<&str> = driver.pref_specs().iter().map(|s| s.key).collect();
    let expected_keys: Vec<&str> = prefs::ALL_SPECS.iter().map(|s| s.key).collect();
    assert_eq!(keys, expected_keys);
    assert!(keys.contains(&prefs::CODING_AGENT_AUTO_COMPACT_TRIAL.key()));
}

#[test]
fn claude_code_driver_tool_canonicalization_and_grants() {
    let driver = ClaudeCodeDriver::new();
    for tool in ["Bash", "Monitor", "PowerShell"] {
        assert_eq!(
            driver.canonicalize_tool_name(tool),
            CanonicalTool::Command {
                persisted_name: "Bash",
                auto_allow_safe_without_opt_in: false,
            },
            "{tool}"
        );
    }
    assert_eq!(
        driver.canonicalize_tool_name("Edit"),
        CanonicalTool::FileWrite
    );
    assert_eq!(
        driver.canonicalize_tool_name("Write"),
        CanonicalTool::FileWrite
    );
    assert_eq!(
        driver.canonicalize_tool_name("Read"),
        CanonicalTool::FileRead
    );
    assert_eq!(driver.canonicalize_tool_name("Skill"), CanonicalTool::Skill);
    assert_eq!(driver.canonicalize_tool_name("Agent"), CanonicalTool::Other);

    assert!(!driver.allows_broad_grant("Edit"));
    assert!(!driver.allows_broad_grant("Write"));
    assert!(driver.allows_broad_grant("Read"));

    let rendered = driver
        .render_allowed_tools(vec!["WebSearch".to_string()])
        .expect("Claude renders --allowedTools");
    assert!(rendered.contains("WebSearch"), "got: {rendered}");
}

#[test]
fn claude_code_driver_registers_into_agent_registry() {
    let claude_id = CodingAgent::ClaudeCode.agent_id();
    let driver: Arc<dyn CodingAgentDriver> = Arc::new(ClaudeCodeDriver::new());
    let registry = AgentRegistry::new(vec![driver], claude_id.clone())
        .expect("ClaudeCodeDriver registers cleanly");

    assert_eq!(
        registry.notes_visibility(&claude_id, Some("claude-opus-5-5")),
        NotesVisibility::Hidden
    );
    assert_eq!(
        registry.notes_visibility(&claude_id, Some("claude-opus-4-7")),
        NotesVisibility::Shown
    );
    assert!(
        registry
            .capabilities(&claude_id)
            .unwrap()
            .supports_side_questions
    );
    assert!(
        registry
            .capabilities(&claude_id)
            .unwrap()
            .supports_session_copy
    );
    assert!(
        registry
            .capabilities(&claude_id)
            .unwrap()
            .supports_model_discovery
    );
}
