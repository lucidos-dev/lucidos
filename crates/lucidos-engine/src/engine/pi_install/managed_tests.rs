use super::*;
use crate::llm::model_registry::{ModelRouting, ProviderKind};
use crate::runtime::intelligence_ladder::ModelRoutes;

fn routes(vertex: bool) -> ModelRoutes {
    ModelRoutes {
        registry: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::from([(
            "gemini-4-neon".into(),
            ModelRouting::single(ProviderKind::Vertex, "gemini-4-neon"),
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
    publish_version(root, pin::VERSION);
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
        release.join(RECEIPT),
        serde_json::to_vec(&Receipt {
            version: version.into(),
            sha256: pin::for_target().unwrap().sha256.into(),
        })
        .unwrap(),
    )
    .unwrap();
    let current = root.join("current");
    match fs::remove_file(&current) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => panic!("{e}"),
        _ => {}
    }
    symlink(&Path::new("releases").join(version).join("pi"), &current).unwrap();
}

const OLDER: &str = "0.0.1";

#[tokio::test]
async fn a_managed_pi_older_than_the_pin_stays_usable_with_an_update_pending() {
    let tmp = tempfile::tempdir().unwrap();
    publish_version(tmp.path(), OLDER);
    let status = managed::status(tmp.path(), None, true, true);
    assert_eq!(status.state, managed::State::Installed);
    assert!(status.update_pending);
    assert_eq!(status.installed_version.as_deref(), Some(OLDER));
    assert!(managed::usable(tmp.path(), None, &routes(true)).await);
    assert!(managed::resolve(tmp.path(), None).unwrap().is_none());
    let as_installed = managed::resolve_installed(tmp.path(), None)
        .unwrap()
        .expect("the older pi runs as it is");
    assert_eq!(as_installed.version.as_deref(), Some(OLDER));
    publish(tmp.path());
    assert!(!managed::status(tmp.path(), None, true, true).update_pending);
}

#[tokio::test]
async fn a_turn_waits_for_another_install_instead_of_failing() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let (bus, _receiver) = crate::engine::event_bus::EventBus::new(pool.clone());
    let tmp = tempfile::tempdir().unwrap();
    publish_version(tmp.path(), OLDER);
    let other_install = managed::begin(tmp.path()).unwrap();
    let turn = managed::ensure_pinned_before_turn(tmp.path(), None, &bus);
    let other_finishes = async {
        tokio::time::sleep(managed::BUSY_RECHECK * 2).await;
        publish(tmp.path());
        drop(other_install);
    };
    let (binary, ()) = tokio::join!(turn, other_finishes);
    assert_eq!(binary.unwrap().version.as_deref(), Some(pin::VERSION));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_update_looks_again_under_the_lock() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let (bus, _receiver) = crate::engine::event_bus::EventBus::new(pool.clone());
    let tmp = tempfile::tempdir().unwrap();
    let no_source = "http://127.0.0.1:1";

    let removed = managed::install(tmp.path(), no_source, true, &bus, None).await;
    assert!(
        matches!(removed, Err(InstallError::InvalidInstall(_))),
        "an update never installs into a removed tree"
    );
    let status = managed::status(tmp.path(), None, true, true);
    assert_eq!(status.state, managed::State::NotInstalled);
    assert!(status.last_error.is_none());

    publish(tmp.path());
    let pinned = managed::install(tmp.path(), no_source, true, &bus, None).await;
    assert_eq!(
        pinned.ok().map(|pi| pi.version).as_deref(),
        Some(pin::VERSION),
        "an update another turn finished is not fetched again"
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_install_that_cannot_close_its_journal_still_ends_with_one_event() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    use axum::{http::StatusCode, routing::get, Router};
    let (pool, db) = setup_test_db().await;
    let (bus, _receiver) = crate::engine::event_bus::EventBus::new(pool.clone());
    let tmp = tempfile::tempdir().unwrap();
    let journal = tmp.path().join("attempt.json");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    // The download starts after the journal opened. A folder in the journal's
    // place then fails only the write that closes it.
    let answer = get(move || async move {
        if journal.is_file() {
            fs::remove_file(&journal).unwrap();
            fs::create_dir(&journal).unwrap();
        }
        StatusCode::NOT_FOUND
    });
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/*path", answer))
            .await
            .unwrap();
    });

    let outcome = managed::install(tmp.path(), &base, false, &bus, None).await;
    server.abort();
    assert!(
        matches!(outcome, Err(InstallError::Download(_))),
        "the failed download is the outcome: {outcome:?}"
    );
    assert!(
        tmp.path().join("attempt.json").is_dir(),
        "the closing journal write did fail"
    );
    let events: Vec<(String, String)> = sqlx::query_as(
        "SELECT event_type, payload::text FROM events \
         WHERE event_type LIKE 'PiInstall%' ORDER BY sequence",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let kinds: Vec<&str> = events.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["PiInstallStarted", "PiInstallFailed"]);
    assert!(
        events[1].1.contains("Pi download failed"),
        "the terminal event carries the real error: {}",
        events[1].1
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn disk_status_covers_all_states_and_interrupted_install() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(
        managed::status(root, None, true, true).state,
        managed::State::NotInstalled
    );
    assert_eq!(
        managed::status(root, None, false, true).state,
        managed::State::ProviderMissing
    );
    assert_eq!(
        managed::status(root, None, true, false).state,
        managed::State::UnavailableOnThisPlatform
    );
    let lock = managed::begin(root).unwrap();
    assert_eq!(
        managed::status(root, None, true, true).state,
        managed::State::Installing
    );
    drop(lock); // a restart releases the OS lock; no process-local state is consulted
    let restarted = managed::status(root, None, true, true);
    assert_eq!(restarted.state, managed::State::NotInstalled);
    assert!(restarted.last_error.unwrap().contains("interrupted"));
    publish(root);
    assert_eq!(
        managed::status(root, None, true, true).state,
        managed::State::Installed
    );
    assert!(managed::usable(root, None, &routes(true)).await);
    assert!(!managed::usable(root, None, &routes(false)).await);
}

#[tokio::test]
async fn override_is_explicit_and_requires_a_vertex_route() {
    let tmp = tempfile::tempdir().unwrap();
    publish(tmp.path());
    let binary = installed(tmp.path()).unwrap().unwrap().binary;
    assert!(managed::usable(tmp.path(), binary.to_str(), &routes(true)).await);
    assert!(!managed::usable(tmp.path(), binary.to_str(), &routes(false)).await);
    assert!(!managed::usable(tmp.path(), Some("/missing/pi"), &routes(true)).await);

    // Universal Pi availability (ADR 0836): any configured provider serving a Pi model unlocks Pi.
    let mut copilot_map = std::collections::HashMap::new();
    copilot_map.insert(
        "claude-opus-5-5".to_string(),
        crate::llm::model_registry::ModelRouting {
            routes: vec![crate::llm::model_registry::RouteEntry::new(
                crate::llm::model_registry::ProviderKind::GitHubCopilot,
                "claude-opus-5.5",
            )],
            preferred: None,
            vision: true,
            default_effort: None,
            successor: None,
        },
    );
    let copilot_routes = crate::runtime::intelligence_ladder::ModelRoutes {
        registry: std::sync::Arc::new(std::sync::RwLock::new(copilot_map)),
        configured: vec![crate::llm::model_registry::ProviderKind::GitHubCopilot],
        provider: None,
    };
    assert!(managed::provider_available(&copilot_routes).await);
    assert!(managed::usable(tmp.path(), binary.to_str(), &copilot_routes).await);
}

#[test]
fn remove_clears_tree_profiles_and_error_but_keeps_lock_inodes() {
    let tmp = tempfile::tempdir().unwrap();
    publish(tmp.path());
    fs::create_dir(tmp.path().join(managed::PROFILES_DIR)).unwrap();
    let lock = managed::begin(tmp.path()).unwrap();
    drop(lock);
    managed::remove(tmp.path()).unwrap();
    let status = managed::status(tmp.path(), None, true, true);
    assert_eq!(status.state, managed::State::NotInstalled);
    assert!(status.last_error.is_none());
    assert!(!tmp.path().join(managed::PROFILES_DIR).exists());
    assert!(tmp.path().join(".install.lock").is_file());
    assert!(tmp.path().join(".operation.lock").is_file());
}

#[tokio::test]
async fn usable_follows_live_routes_and_explicit_preference() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let tmp = tempfile::tempdir().unwrap();
    publish(tmp.path());
    let binary = installed(tmp.path()).unwrap().unwrap().binary;
    crate::core::PreferenceStore::set_row_for_test(
        &pool,
        crate::core::prefs::CODING_AGENT_PI_PATH.key(),
        binary.to_str().unwrap(),
    )
    .await
    .unwrap();
    assert!(
        crate::runtime::coding_agent_is_installed_and_usable(
            &pool,
            crate::runtime::CodingAgent::Pi,
            &routes(true)
        )
        .await
    );
    assert!(
        !crate::runtime::coding_agent_is_installed_and_usable(
            &pool,
            crate::runtime::CodingAgent::Pi,
            &routes(false)
        )
        .await
    );
    for vertex in [true, false] {
        assert_eq!(
            crate::runtime::installed_coding_agents(&pool, &routes(vertex))
                .await
                .contains(&crate::runtime::CodingAgent::Pi),
            vertex,
            "Pi enters a picker only while Vertex can serve it"
        );
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn before_turn_uses_immutable_path_and_never_replaces_override() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let (bus, _receiver) = crate::engine::event_bus::EventBus::new(pool.clone());
    let tmp = tempfile::tempdir().unwrap();
    let missing = managed::ensure_pinned_before_turn(tmp.path(), None, &bus).await;
    assert!(missing.err().unwrap().to_string().contains("Settings"));
    publish(tmp.path());
    let expected = installed(tmp.path()).unwrap().unwrap().binary;
    let binary = managed::ensure_pinned_before_turn(tmp.path(), None, &bus)
        .await
        .unwrap();
    assert_eq!(binary.path, expected);
    assert!(!binary.path.to_str().unwrap().contains("current"));
    let own = tmp.path().join("custom-pi");
    fs::copy(&expected, &own).unwrap();
    let binary = managed::ensure_pinned_before_turn(tmp.path(), own.to_str(), &bus)
        .await
        .unwrap();
    assert_eq!(binary.path, own);
    assert!(
        !tmp.path().join("attempt.json").exists(),
        "an override must never install or update"
    );
    pool.close().await;
    teardown_test_db(&db).await;
}
