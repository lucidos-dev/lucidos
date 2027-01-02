use super::helpers::*;
use super::*;

use crate::engine::event_bus::EventBus;
use crate::test_support::{setup_test_db, teardown_test_db};

const MANIFEST: &str = "apps/clock/manifest.json";

struct Plugin {
    _tmp: tempfile::TempDir,
    ws: std::path::PathBuf,
    root: std::path::PathBuf,
    pool: sqlx::PgPool,
    db: String,
    bus: EventBus,
    rx: tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
}

impl Plugin {
    async fn new() -> Self {
        let (tmp, ws) = fresh_workspace();
        let archive = build_archive(
            tmp.path(),
            "clock.lucidos-plugin",
            FIXTURE_MANIFEST,
            &[
                (MANIFEST, br#"{"name":"Clock","description":""}"#),
                ("knowhow/clock.md", b"note"),
            ],
        );
        let root = extract_to(tmp.path(), &archive);
        let (pool, db) = setup_test_db().await;
        let (bus, _parents) = EventBus::new(pool.clone());
        let rx = bus.subscribe();
        Self {
            _tmp: tmp,
            ws,
            root,
            pool,
            db,
            bus,
            rx,
        }
    }

    async fn install(&mut self) -> (Result<InstallWrite, String>, usize) {
        let result = install_from_unpacked_with_bus(
            &crate::engine::git_ops::lock_workspace_repo().await,
            &self.ws,
            &self.bus,
            &self.root,
            InstallContext {
                pool: Some(&self.pool),
                ..InstallContext::plain(SourceType::Archive, true)
            },
        )
        .await;
        let mut created = 0;
        while let Ok(emitted) = self.rx.try_recv() {
            created += usize::from(matches!(
                &emitted.typed,
                BusEvent::System(SystemEvent::AppCreated { app_id, .. }) if app_id == "clock"
            ));
        }
        (result, created)
    }

    /// The app is committed, so keeping its old version commits nothing and
    /// only the install's own commit can fail.
    async fn own_app(&self) {
        std::fs::create_dir_all(self.ws.join("data/apps/clock")).unwrap();
        std::fs::write(self.ws.join("data").join(MANIFEST), "{}").unwrap();
        crate::core::ArtifactManager::create_for_test(self.ws.clone())
            .unwrap()
            .commit_all_dirty("an app the plugin does not own")
            .await
            .unwrap();
    }

    fn remove_app(&self) {
        std::fs::remove_dir_all(self.ws.join("data/apps/clock")).unwrap();
    }

    fn block_the_later_copy(&self) {
        let note = self.ws.join("data/knowhow/clock.md");
        let _ = std::fs::remove_file(&note);
        std::fs::create_dir_all(note.join("taken")).unwrap();
    }

    fn block_the_commit(&self) {
        std::fs::write(self.ws.join(".git/index.lock"), "").unwrap();
    }

    async fn done(self) {
        self.pool.close().await;
        teardown_test_db(&self.db).await;
    }
}

#[tokio::test]
async fn an_update_announces_an_app_only_when_it_was_gone() {
    let mut plugin = Plugin::new().await;
    let (installed, created) = plugin.install().await;
    installed.unwrap();
    assert_eq!(created, 1, "a first install");
    let (updated, created) = plugin.install().await;
    updated.unwrap();
    assert_eq!(created, 0, "an update of the plugin's own live app");
    plugin.remove_app();
    let (restored, created) = plugin.install().await;
    restored.unwrap();
    assert_eq!(created, 1, "an update that restores the app");
    plugin.done().await;
}

#[tokio::test]
async fn a_failed_update_of_the_plugins_own_app_announces_nothing() {
    let mut plugin = Plugin::new().await;
    plugin.install().await.0.unwrap();
    plugin.block_the_commit();
    let (failed, created) = plugin.install().await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(created, 0);
    plugin.done().await;
}

#[tokio::test]
async fn a_failed_install_over_an_app_it_does_not_own_still_announces_it() {
    for broken in ["the commit", "a later copy"] {
        let mut plugin = Plugin::new().await;
        plugin.own_app().await;
        match broken {
            "the commit" => plugin.block_the_commit(),
            _ => plugin.block_the_later_copy(),
        }
        let (failed, created) = plugin.install().await;
        assert!(failed.is_err(), "{broken}: {failed:?}");
        assert_eq!(created, 1, "{broken}");
        plugin.done().await;
    }
}

#[tokio::test]
async fn a_failed_update_over_an_app_the_plugin_lost_announces_it() {
    let mut plugin = Plugin::new().await;
    plugin.install().await.0.unwrap();
    plugin
        .bus
        .emit(BusEvent::System(SystemEvent::AppDeleted {
            app_id: "clock".into(),
            kind: None,
            actor: None,
        }))
        .await
        .unwrap();
    plugin.block_the_commit();
    let (failed, created) = plugin.install().await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(created, 1);
    plugin.done().await;
}
