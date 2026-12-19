use super::verdict_cache::VerdictSource;
use super::verdicts::{verify_fixture, verify_test_feed};
use super::{resolve_install, Cache, CheckedSource, ReleaseHint};
use crate::engine::managed_binary::{ArtifactFormat, BinaryLayout, ResolvedRelease, UpstreamSpec};
use axum::{routing::get, Router};
use semver::Version;
use sha2::{Digest, Sha256};
use std::path::Path;

macro_rules! fixture {
    ($name:literal, $extension:literal) => {
        include_str!(concat!("verdicts/fixtures/", $name, $extension))
    };
}

const BINARY: &str = "#!/bin/sh\necho fixture\n";
const CURRENT: (&str, &str) = (
    fixture!("current", ".json"),
    fixture!("current", ".minisig"),
);
const OLDER: (&str, &str) = (fixture!("older", ".json"), fixture!("older", ".minisig"));
const CONFLICTING: (&str, &str) = (
    fixture!("conflicting", ".json"),
    fixture!("conflicting", ".minisig"),
);

struct FeedServer {
    base: String,
    feed_url: String,
    signature_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl FeedServer {
    async fn serve((document, signature): (&'static str, &'static str)) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/verdicts.json", get(move || async move { document }))
            .route(
                "/verdicts.json.minisig",
                get(move || async move { signature }),
            )
            .route("/archive", get(|| async { BINARY }));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            feed_url: format!("{base}/verdicts.json"),
            signature_url: format!("{base}/verdicts.json.minisig"),
            base,
            task,
        }
    }

    fn source<'a>(&'a self, home: &'a Path) -> VerdictSource<'a> {
        VerdictSource::fixture(home, &self.feed_url, &self.signature_url, verify_fixture)
    }

    fn local_archive(&self, version: Version) -> ResolvedRelease {
        ResolvedRelease::new(
            version,
            &format!("{}/archive", self.base),
            &format!("{:x}", Sha256::digest(BINARY)),
            BINARY.len() as u64,
        )
        .unwrap()
    }

    async fn stop(&mut self) {
        self.task.abort();
        assert!((&mut self.task).await.unwrap_err().is_cancelled());
    }
}

impl Drop for FeedServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn signed_refresh_preserves_the_exact_cache_across_failures_and_restart() {
    let home = tempfile::tempdir().unwrap();
    let mut server = FeedServer::serve(CURRENT).await;
    let source = server.source(home.path());
    let path = lucidos_home::coding_agent_verdicts_path_in(home.path());
    assert!(source.cached().unwrap().is_none());
    assert_eq!(source.refresh().await.unwrap().feed().serial, 2);
    let saved = std::fs::read(&path).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(envelope["document"], CURRENT.0);
    assert_eq!(envelope["signature"], CURRENT.1);

    for (pair, reason) in [
        (OLDER, "older than the cached serial"),
        (CONFLICTING, "same serial"),
        ((OLDER.0, CURRENT.1), "trusted key"),
    ] {
        let other = FeedServer::serve(pair).await;
        let source = other.source(home.path());
        let error = source.refresh().await.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        assert_eq!(source.cached().unwrap().unwrap().feed().serial, 2);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }

    server.stop().await;
    let source = server.source(home.path());
    assert!(source.refresh().await.is_err());
    assert_eq!(source.cached().unwrap().unwrap().feed().serial, 2);
    assert_eq!(std::fs::read(&path).unwrap(), saved);
}

#[tokio::test]
async fn concurrent_refreshes_do_not_reset_the_serial_floor_or_fail_busy() {
    let home = tempfile::tempdir().unwrap();
    let server = FeedServer::serve(CURRENT).await;
    let source = server.source(home.path());
    let first = source.refresh();
    let second = source.refresh();
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first.unwrap().feed().serial, 2);
    assert_eq!(second.unwrap().feed().serial, 2);

    let path = lucidos_home::coding_agent_verdicts_path_in(home.path());
    let corrupt = serde_json::to_vec(&serde_json::json!({
        "document": OLDER.0,
        "signature": CURRENT.1,
    }))
    .unwrap();
    std::fs::write(&path, &corrupt).unwrap();
    assert!(source.cached().is_err());
    assert!(source.refresh().await.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), corrupt);
}

fn spec() -> UpstreamSpec {
    UpstreamSpec {
        layout: BinaryLayout {
            format: ArtifactFormat::RawBinary,
            archive_root: "example",
            executable: "example",
        },
        root_path: |home| home.join("example"),
        source_host: "example.org",
        remove_subdirectory: None,
        fixture_subpath: None,
        platform: Some("test-platform"),
        supported_platforms: &["test-platform"],
        latest: || panic!("must not check upstream metadata"),
        latest_hint: || panic!("must not check upstream metadata"),
        release: |_| panic!("must not look up an upstream release"),
        release_artifacts: |_| panic!("must not look up upstream artifacts"),
        artifact_url: |version, platform| format!("https://example.org/v{version}/{platform}"),
    }
}

#[tokio::test]
async fn install_uses_only_a_fresh_signed_target_and_a_driver_url() {
    let home = tempfile::tempdir().unwrap();
    let mut server = FeedServer::serve(CURRENT).await;
    let source = server.source(home.path());
    let spec = spec();
    let root = (spec.root_path)(home.path());
    let expected = Version::new(1, 0, 0);
    let stale = Version::new(2, 0, 0);
    let (release, _) = resolve_install(
        &spec,
        &root,
        "pi",
        Some(1),
        Some(&expected),
        false,
        Some(source),
    )
    .await
    .unwrap();
    assert_eq!(release.version(), &expected);
    assert_eq!(release.sha256(), "a".repeat(64));
    assert_eq!(release.size_bytes(), 123);
    assert_eq!(
        release.url().as_str(),
        "https://example.org/v1.0.0/test-platform"
    );

    let error = resolve_install(
        &spec,
        &root,
        "pi",
        Some(1),
        Some(&stale),
        false,
        Some(source),
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("available version changed"));

    let tampered = FeedServer::serve((OLDER.0, CURRENT.1)).await;
    server.stop().await;
    for refused in [tampered.source(home.path()), server.source(home.path())] {
        assert!(
            resolve_install(&spec, &root, "pi", Some(1), None, false, Some(refused))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn rollback_rechecks_the_managed_receipt_under_the_operation_lock() {
    let home = tempfile::tempdir().unwrap();
    let server = FeedServer::serve(CURRENT).await;
    let source = server.source(home.path());
    let spec = spec();
    let root = (spec.root_path)(home.path());
    let target = Version::new(1, 0, 0);
    let withdrawn = Version::new(2, 0, 0);
    let newer = Version::new(3, 0, 0);
    for current_under_lock in [Some(&withdrawn), Some(&newer), None] {
        spec.layout
            .install_resolved(&root, &server.local_archive(withdrawn.clone()), |_| {})
            .await
            .unwrap();
        let (release, policy) = resolve_install(
            &spec,
            &root,
            "pi",
            Some(1),
            Some(&target),
            true,
            Some(source),
        )
        .await
        .unwrap();
        assert_eq!(release.version(), &target);
        assert_eq!(policy.rollback_from.as_ref(), Some(&withdrawn));
        match current_under_lock {
            Some(current) if current != &withdrawn => {
                spec.layout
                    .install_resolved(&root, &server.local_archive(current.clone()), |_| {})
                    .await
                    .unwrap();
            }
            None => spec.remove(&root).unwrap(),
            _ => {}
        }
        spec.install(
            &root,
            &server.local_archive(release.version().clone()),
            policy,
            "Pi",
            |_| std::future::ready(()),
        )
        .await
        .unwrap();
        let installed = spec
            .layout
            .installed(&root)
            .unwrap()
            .map(|binary| binary.version);
        let expected = current_under_lock.map(|version| {
            if version == &withdrawn {
                &target
            } else {
                version
            }
        });
        assert_eq!(installed, expected.map(ToString::to_string));
    }
}

#[tokio::test]
async fn without_keys_install_keeps_the_upstream_route() {
    let home = tempfile::tempdir().unwrap();
    let mut spec = spec();
    spec.release = |version| {
        Box::pin(async move {
            ResolvedRelease::new(version, "https://example.org/upstream", &"b".repeat(64), 50)
        })
    };
    let root = (spec.root_path)(home.path());
    let expected = Version::new(2, 0, 0);
    let (release, _) = resolve_install(&spec, &root, "pi", Some(1), Some(&expected), false, None)
        .await
        .unwrap();
    assert_eq!(release.version(), &expected);
    assert_eq!(release.url().path(), "/upstream");
}

#[tokio::test]
async fn a_recent_upstream_check_does_not_satisfy_signed_freshness() {
    let home = tempfile::tempdir().unwrap();
    let server = FeedServer::serve(CURRENT).await;
    let source = server.source(home.path());
    let old: Cache = serde_json::from_value(serde_json::json!({
        "checked_at": chrono::Utc::now(), "hints": {},
    }))
    .unwrap();
    assert!(old.is_fresh(None));
    source.refresh().await.unwrap();
    assert!(!old.is_fresh(Some(source)));

    let signed = Cache {
        source: CheckedSource::Verdicts { error: None },
        ..old
    };
    assert!(signed.is_fresh(Some(source)));
    assert!(!signed.is_fresh(None));
    std::fs::write(
        lucidos_home::coding_agent_verdicts_path_in(home.path()),
        "malformed",
    )
    .unwrap();
    assert!(!signed.is_fresh(Some(source)));
}

#[tokio::test]
async fn signed_status_explains_holds_and_only_managed_copies_offer_rollback() {
    let home = tempfile::tempdir().unwrap();
    let server = FeedServer::serve(CURRENT).await;
    let source = server.source(home.path());
    let feed = source.refresh().await.unwrap();
    let spec = spec();
    let hint = ReleaseHint::from_verdict(&feed, &spec, "pi", Some(1), None).unwrap();
    assert_eq!(hint.version.as_deref(), Some("1.0.0"));
    assert_eq!(hint.size_bytes, Some(123));
    assert!(hint.error.unwrap().contains("3.0.0"));
    assert!(!hint.rollback);

    let installed = Version::new(2, 0, 0);
    let hint = ReleaseHint::from_verdict(&feed, &spec, "pi", Some(1), Some(&installed)).unwrap();
    assert_eq!(hint.version.as_deref(), Some("1.0.0"));
    assert!(hint.error.unwrap().contains("Session output missing"));
    assert!(hint.rollback);
}

// Minisign signature with key ID "retired!", distinct from fixtures/updates.pub ("fixture!").
const RETIRED_KEY_SIGNATURE: &str = concat!(
    "untrusted comment: retired fixture key\n",
    "RURyZXRpcmVkIYbh14gtvr1qx+4Nsp6nwn70YfY1Pe/2t0NphU0PFrOzst2AlPsFiLf4pi+t4kvKIYaIE2Ewnw8ulx8dfnH/DgU=\n",
    "trusted comment: verdict fixture\n",
    "QhUaHZSD7fkH3LeAmpNdjb+a+dy1tbFuQRZ/fqbK1WiZP5FKD0hWMYdf5BhG2Cqr3WB28ZnGh3lajEmUtW9mCQ==\n",
);

#[tokio::test]
async fn retired_signing_key_in_cache_upgrades_without_dropping_the_serial_floor() {
    let home = tempfile::tempdir().unwrap();
    let dir = lucidos_home::coding_agent_verdicts_dir_in(home.path());
    std::fs::create_dir_all(&dir).unwrap();
    let path = lucidos_home::coding_agent_verdicts_path_in(home.path());

    let older_server = FeedServer::serve(OLDER).await;
    let current_server = FeedServer::serve(CURRENT).await;

    // A cached serial-2 envelope from a retired key blocks replay of serial 1.
    let retired_current = serde_json::to_vec(&serde_json::json!({
        "document": CURRENT.0,
        "signature": RETIRED_KEY_SIGNATURE,
    }))
    .unwrap();
    std::fs::write(&path, &retired_current).unwrap();
    assert!(older_server.source(home.path()).cached().is_err());
    let error = older_server
        .source(home.path())
        .refresh()
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("older than the cached serial"), "{error}");

    // Re-signing the same serial with the new trusted key replaces the retired cache.
    assert_eq!(
        current_server
            .source(home.path())
            .refresh()
            .await
            .unwrap()
            .feed()
            .serial,
        2
    );
    assert_eq!(
        current_server
            .source(home.path())
            .cached()
            .unwrap()
            .unwrap()
            .feed()
            .serial,
        2
    );

    // A cached serial-1 envelope from a retired key upgrades cleanly to serial 2.
    let retired_older = serde_json::to_vec(&serde_json::json!({
        "document": OLDER.0,
        "signature": RETIRED_KEY_SIGNATURE,
    }))
    .unwrap();
    std::fs::write(&path, &retired_older).unwrap();
    assert!(current_server.source(home.path()).cached().is_err());
    assert_eq!(
        current_server
            .source(home.path())
            .refresh()
            .await
            .unwrap()
            .feed()
            .serial,
        2
    );
    assert_eq!(
        current_server
            .source(home.path())
            .cached()
            .unwrap()
            .unwrap()
            .feed()
            .serial,
        2
    );
}

#[tokio::test]
async fn in_flight_install_refuses_activation_after_withdrawal_is_cached() {
    let home = tempfile::tempdir().unwrap();
    let binary_sha = format!("{:x}", Sha256::digest(BINARY));
    let binary_size = BINARY.len() as u64;
    let serial1 = serde_json::json!({
        "schema": 1,
        "serial": 1,
        "issued_at": "2026-01-01T00:00:00Z",
        "agents": {
            "pi": {
                "verified": [{
                    "version": "2.0.0",
                    "protocol_revision": 1,
                    "artifacts": {
                        "test-platform": {"sha256": binary_sha, "size_bytes": binary_size}
                    }
                }],
                "withdrawn": []
            }
        }
    })
    .to_string();
    let serial2 = serde_json::json!({
        "schema": 1,
        "serial": 2,
        "issued_at": "2026-01-01T00:01:00Z",
        "agents": {
            "pi": {
                "verified": [{
                    "version": "2.0.0",
                    "protocol_revision": 1,
                    "artifacts": {
                        "test-platform": {"sha256": binary_sha, "size_bytes": binary_size}
                    }
                }],
                "withdrawn": [{"version": "2.0.0", "reason": "broken output"}]
            }
        }
    })
    .to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let home_for_download = home.path().to_path_buf();
    let withdraw_url = format!("{base}/v2.json");
    let sig_url = format!("{base}/sig");
    let router = Router::new()
        .route("/v1.json", get(move || async move { serial1 }))
        .route("/v2.json", get(move || async move { serial2 }))
        .route("/sig", get(|| async { "sig" }))
        .route(
            "/archive",
            get(move || async move {
                // Simulate another workspace caching a newer withdrawal feed mid-download.
                let withdraw_source = VerdictSource::fixture(
                    &home_for_download,
                    &withdraw_url,
                    &sig_url,
                    verify_test_feed,
                );
                withdraw_source.refresh().await.unwrap();
                BINARY
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let v1_url = format!("{base}/v1.json");
    let v1_sig_url = format!("{base}/sig");
    let source = VerdictSource::fixture(home.path(), &v1_url, &v1_sig_url, verify_test_feed);
    let spec = spec();
    let root = (spec.root_path)(home.path());
    let target = Version::new(2, 0, 0);
    let (release, policy) = resolve_install(
        &spec,
        &root,
        "pi",
        Some(1),
        Some(&target),
        false,
        Some(source),
    )
    .await
    .unwrap();
    let local_archive = ResolvedRelease::new(
        release.version().clone(),
        &format!("{base}/archive"),
        release.sha256(),
        release.size_bytes(),
    )
    .unwrap();

    let error = spec
        .install(&root, &local_archive, policy, "Pi", |_| {
            std::future::ready(())
        })
        .await
        .unwrap_err()
        .to_string();
    server.abort();
    assert!(error.contains("withdrawn before activation"), "{error}");
    assert!(error.contains("broken output"), "{error}");
    assert!(spec.layout.installed(&root).unwrap().is_none());
}

#[tokio::test]
async fn activation_serializes_with_verdict_cache_publish_lock() {
    let home = tempfile::tempdir().unwrap();
    let binary_sha = format!("{:x}", Sha256::digest(BINARY));
    let binary_size = BINARY.len() as u64;
    let serial1 = serde_json::json!({
        "schema": 1,
        "serial": 1,
        "issued_at": "2026-01-01T00:00:00Z",
        "agents": {
            "pi": {
                "verified": [{
                    "version": "2.0.0",
                    "protocol_revision": 1,
                    "artifacts": {
                        "test-platform": {"sha256": binary_sha, "size_bytes": binary_size}
                    }
                }],
                "withdrawn": []
            }
        }
    })
    .to_string();
    let serial2 = serde_json::json!({
        "schema": 1,
        "serial": 2,
        "issued_at": "2026-01-01T00:01:00Z",
        "agents": {
            "pi": {
                "verified": [{
                    "version": "2.0.0",
                    "protocol_revision": 1,
                    "artifacts": {
                        "test-platform": {"sha256": binary_sha, "size_bytes": binary_size}
                    }
                }],
                "withdrawn": [{"version": "2.0.0", "reason": "raced withdrawal"}]
            }
        }
    })
    .to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1.json", get(move || async move { serial1 }))
        .route("/sig", get(|| async { "sig" }))
        .route("/archive", get(|| async { BINARY }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let v1_url = format!("{base}/v1.json");
    let sig_url = format!("{base}/sig");
    let source = VerdictSource::fixture(home.path(), &v1_url, &sig_url, verify_test_feed);
    let spec = spec();
    let root = (spec.root_path)(home.path());
    let target = Version::new(2, 0, 0);
    let (release, policy) = resolve_install(
        &spec,
        &root,
        "pi",
        Some(1),
        Some(&target),
        false,
        Some(source),
    )
    .await
    .unwrap();
    let local_archive = ResolvedRelease::new(
        release.version().clone(),
        &format!("{base}/archive"),
        release.sha256(),
        release.size_bytes(),
    )
    .unwrap();

    // Hold the verdict publish lock before activation begins, write a withdrawal
    // while holding it, and confirm the installer waits and refuses activation.
    let layout = spec.layout;
    let publish_lock = super::verdict_cache::lock_publish(home.path()).unwrap();
    let install_root = root.clone();
    let mut install_task = tokio::spawn(async move {
        spec.install(&install_root, &local_archive, policy, "Pi", |_| {
            std::future::ready(())
        })
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !install_task.is_finished(),
        "activation must wait while verdict cache publish lock is held"
    );
    assert!(layout.installed(&root).unwrap().is_none());

    let envelope = serde_json::json!({ "document": serial2, "signature": "sig" }).to_string();
    std::fs::write(
        lucidos_home::coding_agent_verdicts_path_in(home.path()),
        envelope,
    )
    .unwrap();
    drop(publish_lock);

    let error = (&mut install_task).await.unwrap().unwrap_err().to_string();
    server.abort();
    assert!(error.contains("withdrawn before activation"), "{error}");
    assert!(error.contains("raced withdrawal"), "{error}");
    assert!(layout.installed(&root).unwrap().is_none());
}
