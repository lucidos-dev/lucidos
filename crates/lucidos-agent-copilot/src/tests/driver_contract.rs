use std::sync::Arc;

use crate::prefs;
use crate::runtime::{AgentRegistry, CodingAgent, CodingAgentDriver, PermissionModel};
use crate::CopilotDriver;

#[test]
fn copilot_driver_preserves_registry_metadata_and_its_managed_binary() {
    let driver = Arc::new(CopilotDriver::new());
    let id = CodingAgent::Copilot.agent_id();
    let registry = AgentRegistry::new(vec![driver.clone()], id.clone()).unwrap();
    assert_eq!(driver.id(), &id);
    assert_eq!(driver.review_thread_title(), "Review (Copilot)");
    assert_eq!(driver.binary_name(), crate::managed::BINARY_NAME);
    assert_eq!(
        driver.binary_path_pref_key(),
        prefs::CODING_AGENT_COPILOT_PATH.key()
    );
    assert_eq!(driver.default_model_pref_key(), prefs::MODEL_COPILOT.key());
    assert_eq!(
        driver.default_effort_pref_key(),
        prefs::REASONING_COPILOT.key()
    );
    assert_eq!(
        driver.ladder_pref_key(),
        prefs::INTELLIGENCE_LADDER_COPILOT.key()
    );
    let capabilities = registry.capabilities(&id).unwrap();
    assert_eq!(
        capabilities.permission_model,
        PermissionModel::SandboxApproval
    );
    assert!(capabilities.supports_managed_install);
    assert!(capabilities.supports_side_questions);
    assert!(capabilities.supports_model_discovery);
    assert!(capabilities.supports_mid_turn_queueing);
    let spec = driver.upstream_install_spec().unwrap();
    assert_eq!(
        driver.protocol_revision(),
        Some(crate::managed::PROTOCOL_REVISION)
    );
    assert_eq!(spec.layout.executable, driver.binary_name());
    assert_eq!(driver.protected_path_markers(), &[".copilot/"]);

    let builtin = AgentRegistry::test_builtin();
    let stub = builtin
        .get_agent(CodingAgent::Copilot)
        .expect("Copilot in test_builtin");
    assert_eq!(driver.capabilities(), stub.capabilities());
    assert_eq!(
        driver.legacy_branch_prefixes(),
        stub.legacy_branch_prefixes()
    );
    assert_eq!(
        driver.protected_path_markers(),
        stub.protected_path_markers()
    );
    assert_eq!(
        driver.canonicalize_tool_name("apply_patch"),
        crate::runtime::agent_driver::CanonicalTool::MultiFilePatch
    );
    assert!(!driver.allows_broad_grant("apply_patch"));
    for tool in [
        "apply_patch",
        "bash",
        "shell",
        "command_execution",
        "edit",
        "create",
        "view",
        "Edit",
        "Write",
        "Read",
        "Skill",
        "Other",
    ] {
        assert_eq!(
            driver.canonicalize_tool_name(tool),
            stub.canonicalize_tool_name(tool),
            "tool {tool}"
        );
        assert_eq!(
            driver.allows_broad_grant(tool),
            stub.allows_broad_grant(tool),
            "broad grant {tool}"
        );
    }
}

#[test]
fn every_copilot_tool_has_a_presentable_step_label() {
    let empty = serde_json::json!({});
    for tool in [
        "bash",
        "shell",
        "run_shell_command",
        "powershell",
        "command_execution",
        "edit",
        "create",
        "write",
        "apply_patch",
        "str_replace_editor",
        "view",
        "read",
        "grep",
        "glob",
        "rg",
        "list_dir",
        "skill",
        "ask_user",
        "web_fetch",
        "web_search",
        "task",
        "update_todo",
        "report_intent",
        "sql",
    ] {
        let label = lucidos_core::core::cc_tool_label(tool, &empty).unwrap_or_else(|| {
            panic!(
                "Copilot tool {tool:?} has no explicit arm in lucidos_core::core::cc_tool_label; \
                 add a presentable step label so raw tool names never appear in steps."
            )
        });
        assert!(
            !label.is_empty(),
            "Copilot tool {tool:?} produced empty label"
        );
        assert!(
            !label.contains('_'),
            "Copilot tool {tool:?} produced snake_case label: {label:?}"
        );
        assert!(
            label.chars().next().is_some_and(char::is_uppercase),
            "Copilot tool {tool:?} label must be sentence-cased: {label:?}"
        );
        assert_ne!(
            label, tool,
            "Copilot tool {tool:?} echoed its raw tool name as the step label"
        );
    }
}
