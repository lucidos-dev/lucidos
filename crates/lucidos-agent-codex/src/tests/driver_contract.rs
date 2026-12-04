use std::path::PathBuf;
use std::sync::Arc;

use lucidos_core::runtime::{
    CodingAgent, McpSignInTrigger, PermissionModel, SignInKind, SkillInvocation,
};
use lucidos_engine::runtime::agent_driver::{CanonicalTool, CodingAgentDriver};
use lucidos_engine::runtime::agent_registry::AgentRegistry;
use lucidos_engine::runtime::agent_sandbox::Sandbox;
use lucidos_engine::runtime::review_roster::CODEX_REVIEW_UNAVAILABLE;

use crate::driver::codex_home;
use crate::{prefs, CodexDriver};

#[test]
fn codex_driver_identity_and_capabilities() {
    let driver = CodexDriver::new();
    let codex_id = CodingAgent::Codex.agent_id();
    assert_eq!(driver.id(), &codex_id);
    assert_eq!(driver.display_name(), "Codex");
    assert_eq!(driver.review_thread_title(), "Review (Codex)");
    assert_eq!(
        driver.review_unavailable_reason(),
        Some(CODEX_REVIEW_UNAVAILABLE)
    );
    assert_eq!(driver.binary_name(), "codex");

    let caps = driver.capabilities();
    assert_eq!(caps.sign_in_kind, SignInKind::CliLogin);
    assert_eq!(caps.mcp_sign_in_trigger, McpSignInTrigger::OnStatusReport);
    assert!(caps.supports_side_questions);
    assert!(!caps.supports_session_copy);
    assert!(!caps.supports_cache_keep_alive);
    assert!(caps.supports_plan_gate);
    assert!(!caps.supports_account_pin);
    assert!(!caps.supports_model_discovery);
    assert!(!caps.supports_managed_install);
    assert_eq!(caps.permission_model, PermissionModel::SandboxApproval);
    assert_eq!(caps.skill_invocation, SkillInvocation::Slash);
    assert!(driver.legacy_branch_prefixes().is_empty());
    assert!(driver.protected_path_markers().is_empty());
    assert!(driver.mutating_gate_exempt_routes().is_empty());

    let builtin = AgentRegistry::test_builtin();
    let stub = builtin
        .get_agent(CodingAgent::Codex)
        .expect("Codex in test_builtin");
    assert_eq!(driver.capabilities(), stub.capabilities());
    assert_eq!(
        driver.review_unavailable_reason(),
        stub.review_unavailable_reason()
    );
    assert_eq!(
        driver.legacy_branch_prefixes(),
        stub.legacy_branch_prefixes()
    );
    assert_eq!(
        driver.protected_path_markers(),
        stub.protected_path_markers()
    );
    for tool in ["command_execution", "file_change", "Edit", "Read", "Other"] {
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
fn codex_driver_pref_keys_and_specs() {
    let driver = CodexDriver::new();
    assert_eq!(
        driver.binary_path_pref_key(),
        prefs::CODING_AGENT_CODEX_PATH.key()
    );
    assert_eq!(driver.default_model_pref_key(), prefs::MODEL_CODEX.key());
    assert_eq!(
        driver.default_effort_pref_key(),
        prefs::REASONING_CODEX.key()
    );
    assert_eq!(
        driver.ladder_pref_key(),
        prefs::INTELLIGENCE_LADDER_CODEX.key()
    );
    assert_eq!(driver.permission_mode_pref_key(), None);
    let keys: Vec<&str> = driver.pref_specs().iter().map(|s| s.key).collect();
    let expected_keys: Vec<&str> = prefs::ALL_SPECS.iter().map(|s| s.key).collect();
    assert_eq!(keys, expected_keys);
}

#[test]
fn codex_driver_tool_canonicalization_and_grants() {
    let driver = CodexDriver::new();
    assert_eq!(
        driver.canonicalize_tool_name("command_execution"),
        CanonicalTool::Command {
            persisted_name: "Bash",
            auto_allow_safe_without_opt_in: true,
        }
    );
    assert_eq!(
        driver.canonicalize_tool_name("file_change"),
        CanonicalTool::MultiFilePatch
    );
    assert_eq!(driver.canonicalize_tool_name("other"), CanonicalTool::Other);

    assert!(!driver.allows_broad_grant("file_change"));
    assert!(!driver.allows_broad_grant("Edit"));
    assert!(driver.allows_broad_grant("Read"));
    assert_eq!(driver.render_allowed_tools(vec!["Bash".to_string()]), None);
}

#[test]
fn codex_home_follows_the_command_then_home() {
    let mut explicit = Sandbox::inherited().command("/bin/true").unwrap();
    explicit
        .env("CODEX_HOME", "/srv/codex")
        .env("HOME", "/home/user");
    assert_eq!(codex_home(&explicit), PathBuf::from("/srv/codex"));

    let mut defaulted = Sandbox::inherited().command("/bin/true").unwrap();
    defaulted.env("CODEX_HOME", "").env("HOME", "/home/user");
    assert_eq!(codex_home(&defaulted), PathBuf::from("/home/user/.codex"));
}

#[test]
fn codex_driver_registers_into_agent_registry() {
    let codex_id = CodingAgent::Codex.agent_id();
    let driver: Arc<dyn CodingAgentDriver> = Arc::new(CodexDriver::new());
    let registry =
        AgentRegistry::new(vec![driver], codex_id.clone()).expect("CodexDriver registers cleanly");

    let caps = registry.capabilities(&codex_id).unwrap();
    assert!(caps.supports_side_questions);
    assert!(!caps.supports_session_copy);
    assert_eq!(caps.permission_model, PermissionModel::SandboxApproval);
    let driver = CodexDriver::new();
    assert!(!driver.effort_vocabulary().is_empty());
    assert!(!driver.shipped_ladder_pairs().is_empty());

    let repo = tempfile::tempdir().unwrap();
    assert!(registry
        .discover_repo_commands(&codex_id, repo.path())
        .is_some());
}

#[test]
fn try_write_image_files_fails_on_invalid_base64() {
    let invalid = lucidos_engine::engine::types::ChatImage {
        base64: "!!!not-valid-base64!!!".to_string(),
        mime_type: "image/png".to_string(),
    };
    let err = crate::codex::try_write_image_files(&[invalid]).unwrap_err();
    assert!(
        err.contains("undecodable"),
        "expected decode error, got: {err}"
    );
}
