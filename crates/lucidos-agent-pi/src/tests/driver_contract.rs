use std::sync::Arc;

use crate::prefs;
use crate::runtime::{AgentRegistry, CodingAgent, CodingAgentDriver, PermissionModel};
use crate::PiDriver;

#[test]
fn pi_driver_preserves_registry_metadata_and_its_managed_binary() {
    let driver = Arc::new(PiDriver::new());
    let id = CodingAgent::Pi.agent_id();
    let registry = AgentRegistry::new(vec![driver.clone()], id.clone()).unwrap();
    assert_eq!(driver.id(), &id);
    assert_eq!(driver.review_thread_title(), "Review (Pi)");
    assert_eq!(driver.binary_name(), crate::managed::BINARY_NAME);
    assert_eq!(
        driver.binary_path_pref_key(),
        prefs::CODING_AGENT_PI_PATH.key()
    );
    assert_eq!(driver.default_model_pref_key(), prefs::MODEL_PI.key());
    assert_eq!(driver.default_effort_pref_key(), prefs::REASONING_PI.key());
    let capabilities = registry.capabilities(&id).unwrap();
    assert_eq!(
        capabilities.permission_model,
        PermissionModel::GateExtension
    );
    assert!(capabilities.supports_managed_install);
    assert!(capabilities.supports_side_questions);
    let spec = driver.upstream_install_spec().unwrap();
    assert_eq!(
        driver.protocol_revision(),
        Some(crate::managed::PROTOCOL_REVISION)
    );
    assert_eq!(spec.layout.executable, driver.binary_name());
    assert_eq!(
        registry.mutating_gate_exempt_routes(),
        crate::pi_session_keys::ALL_CALL_ROUTES
    );

    let builtin = AgentRegistry::test_builtin();
    let stub = builtin
        .get_agent(CodingAgent::Pi)
        .expect("Pi in test_builtin");
    assert_eq!(driver.capabilities(), stub.capabilities());
    assert_eq!(
        driver.legacy_branch_prefixes(),
        stub.legacy_branch_prefixes()
    );
    assert_eq!(
        driver.protected_path_markers(),
        stub.protected_path_markers()
    );
    for tool in [
        "command_execution",
        "Edit",
        "Write",
        "Read",
        "Skill",
        "Other",
    ] {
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
