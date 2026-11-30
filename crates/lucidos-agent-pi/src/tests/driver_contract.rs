use std::sync::Arc;

use crate::core::prefs;
use crate::runtime::{AgentRegistry, CodingAgent, CodingAgentDriver, PermissionModel};
use crate::PiDriver;

#[test]
fn pi_driver_preserves_registry_metadata_and_its_managed_binary() {
    let driver = Arc::new(PiDriver::new());
    let id = CodingAgent::Pi.agent_id();
    let registry = AgentRegistry::new(vec![driver.clone()], id.clone()).unwrap();
    assert_eq!(driver.id(), &id);
    assert_eq!(driver.binary_name(), crate::install_pin::BINARY_NAME);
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
    let spec = driver.managed_install_spec().unwrap();
    assert_eq!(spec.version, crate::install_pin::VERSION);
    assert_eq!(spec.layout.executable, driver.binary_name());
    assert_eq!(
        registry.mutating_gate_exempt_routes(),
        crate::pi_session_keys::ALL_CALL_ROUTES
    );
}
