use super::*;
use crate::engine::managed_binary::begin;
use crate::llm::ProviderKind;
use crate::runtime::intelligence_ladder::ModelRoutes;
use crate::runtime::{CodingAgent, CodingAgentDriver};
use std::{fs, io};

fn routes(github_copilot: bool) -> ModelRoutes {
    ModelRoutes {
        registry: Default::default(),
        configured: if github_copilot {
            vec![ProviderKind::GitHubCopilot]
        } else {
            vec![]
        },
        provider: None,
    }
}

fn publish_version(root: &Path, version: &str) {
    let release = root.join("releases").join(version);
    fs::create_dir_all(release.join("copilot")).unwrap();
    fs::write(release.join("copilot/copilot"), "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        release.join("copilot/copilot"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::write(
        release.join("receipt.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": version,
            "sha256": "0".repeat(64),
        }))
        .unwrap(),
    )
    .unwrap();
    let current = root.join("current");
    match fs::remove_file(&current) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => panic!("{e}"),
        _ => {}
    }
    std::os::unix::fs::symlink(
        Path::new("releases").join(version).join("copilot"),
        &current,
    )
    .unwrap();
}

const OLDER: &str = "0.0.1";

#[test]
fn turn_uses_existing_release_during_an_update() {
    let tmp = tempfile::tempdir().unwrap();
    publish_version(tmp.path(), OLDER);
    let _other_install = begin(tmp.path()).unwrap();
    let binary = resolve_for_turn(tmp.path(), None).unwrap();
    assert_eq!(binary.version.as_deref(), Some(OLDER));
    assert!(binary.path.starts_with(tmp.path().join("releases")));
}

#[tokio::test]
async fn driver_usability_requires_github_copilot_sign_in() {
    let tmp = tempfile::tempdir().unwrap();
    let driver = crate::CopilotDriver::new();
    assert!(
        driver
            .managed_install_usable(tmp.path(), &routes(true))
            .await
    );
    assert!(
        !driver
            .managed_install_usable(tmp.path(), &routes(false))
            .await
    );
    let id = CodingAgent::Copilot.agent_id();
    let registry = crate::runtime::AgentRegistry::new(
        vec![std::sync::Arc::new(crate::CopilotDriver::new())],
        id.clone(),
    )
    .unwrap();
    assert_eq!(registry.get(&id).unwrap().display_name(), "Copilot");
}

#[test]
fn driver_registers_upstream_release_and_protocol() {
    let driver = crate::CopilotDriver::new();
    assert!(std::ptr::eq(
        driver.upstream_install_spec().unwrap(),
        &UPSTREAM
    ));
    assert_eq!(driver.protocol_revision(), Some(PROTOCOL_REVISION));
}

#[test]
fn upstream_remove_clears_releases_and_profiles_only_in_managed_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("managed");
    publish_version(&root, OLDER);
    fs::create_dir(root.join(PROFILES_DIR)).unwrap();
    let external = tmp.path().join("custom-agent");
    fs::write(&external, "owned by the user").unwrap();

    UPSTREAM.remove(&root).unwrap();

    assert!(!root.join(PROFILES_DIR).exists());
    assert!(!root.join("releases").exists());
    assert!(UPSTREAM.layout.installed(&root).unwrap().is_none());
    assert!(external.is_file());
}
