use super::*;
use crate::engine::managed_binary::begin;
use crate::llm::model_registry::{ModelRouting, ProviderKind};
use crate::runtime::intelligence_ladder::ModelRoutes;
use crate::runtime::{CodingAgent, CodingAgentDriver};
use std::{fs, io};

fn routes(vertex: bool) -> ModelRoutes {
    ModelRoutes {
        registry: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::from([(
            "gemini-4-neon".into(),
            ModelRouting {
                is_builtin: true,
                ..ModelRouting::single(ProviderKind::Vertex, "gemini-4-neon")
            },
        )]))),
        configured: if vertex {
            vec![ProviderKind::Vertex]
        } else {
            vec![]
        },
        provider: None,
    }
}

fn publish(root: &Path) {
    publish_version(root, "1.2.3");
}

fn publish_version(root: &Path, version: &str) {
    let release = root.join("releases").join(version);
    fs::create_dir_all(release.join("pi")).unwrap();
    fs::write(release.join("pi/pi"), "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(release.join("pi/pi"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        release.join("pi/package.json"),
        format!(r#"{{"version":"{version}"}}"#),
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
    std::os::unix::fs::symlink(Path::new("releases").join(version).join("pi"), &current).unwrap();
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
async fn provider_readiness_accepts_any_configured_route_that_serves_a_pi_model() {
    assert!(provider_available(&routes(true)).await);
    assert!(!provider_available(&routes(false)).await);
    let mut copilot_map = std::collections::HashMap::new();
    copilot_map.insert(
        "claude-opus-5-5".to_string(),
        crate::llm::model_registry::ModelRouting {
            routes: vec![crate::llm::model_registry::RouteEntry::new(
                ProviderKind::GitHubCopilot,
                "claude-opus-5.5",
            )],
            enabled: true,
            is_builtin: true,
            vision: true,
            ..crate::llm::model_registry::ModelRouting::default()
        },
    );
    let copilot_routes = crate::runtime::intelligence_ladder::ModelRoutes {
        registry: std::sync::Arc::new(std::sync::RwLock::new(copilot_map)),
        configured: vec![crate::llm::model_registry::ProviderKind::GitHubCopilot],
        provider: None,
    };
    assert!(provider_available(&copilot_routes).await);
}

#[tokio::test]
async fn usable_follows_live_routes_and_explicit_preference() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let tmp = tempfile::tempdir().unwrap();
    publish(tmp.path());
    let binary = UPSTREAM
        .layout
        .installed(tmp.path())
        .unwrap()
        .unwrap()
        .binary;
    crate::core::PreferenceStore::set_row_for_test(
        &pool,
        crate::prefs::CODING_AGENT_PI_PATH.key(),
        binary.to_str().unwrap(),
    )
    .await
    .unwrap();
    assert!(
        crate::PiDriver::new()
            .installed_and_usable(&pool, &routes(true))
            .await
    );
    assert!(
        !crate::PiDriver::new()
            .installed_and_usable(&pool, &routes(false))
            .await
    );
    for vertex in [true, false] {
        assert_eq!(
            crate::runtime::AgentRegistry::new(
                vec![std::sync::Arc::new(crate::PiDriver::new())],
                CodingAgent::Pi.agent_id()
            )
            .unwrap()
            .installed_coding_agents(&pool, &routes(vertex))
            .await
            .contains(&crate::runtime::CodingAgent::Pi),
            vertex,
            "Pi enters a picker only while Vertex can serve it"
        );
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn before_turn_uses_immutable_path_and_never_replaces_override() {
    let tmp = tempfile::tempdir().unwrap();
    publish(tmp.path());
    let expected = UPSTREAM
        .layout
        .installed(tmp.path())
        .unwrap()
        .unwrap()
        .binary;
    let binary = resolve_for_turn(tmp.path(), None).unwrap();
    assert_eq!(binary.path, expected);
    assert!(!binary.path.to_str().unwrap().contains("current"));
    let own = tmp.path().join("custom-pi");
    fs::copy(&expected, &own).unwrap();
    let binary = resolve_for_turn(tmp.path(), own.to_str()).unwrap();
    assert_eq!(binary.path, own);
    assert!(
        !tmp.path().join("attempt.json").exists(),
        "an override must never install or update"
    );
}

#[test]
fn driver_registers_upstream_release_and_protocol() {
    let driver = crate::PiDriver::new();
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

#[test]
fn override_then_managed_then_path_without_installing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("managed");
    let external = tmp.path().join("pi");
    fs::write(&external, "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&external, fs::Permissions::from_mode(0o755)).unwrap();
    let resolve = |override_path| {
        UPSTREAM.resolve_binary(
            &root,
            override_path,
            Some(tmp.path().as_os_str()),
            "Pi",
            crate::prefs::CODING_AGENT_PI_PATH.key(),
        )
    };

    assert_eq!(resolve(None).unwrap().unwrap().path, external);
    assert!(!root.exists());

    publish_version(&root, OLDER);
    let managed = UPSTREAM.layout.installed(&root).unwrap().unwrap();
    assert_eq!(resolve(None).unwrap().unwrap().path, managed.binary);
    assert_eq!(resolve(external.to_str()).unwrap().unwrap().path, external);
    assert!(resolve(Some("/missing/pi")).is_err());
    assert!(!root.join("attempt.json").exists());
}
