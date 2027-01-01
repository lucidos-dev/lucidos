mod common;

use common::{setup_test_db, teardown_test_db, MockEventEmitter};
use lucidos_store::core::raw_credential_grants::*;
use lucidos_store::engine::event_bus::{BusEvent, EventEmitter, SystemEvent};
use lucidos_store::engine::thread_events::{EventMeta, ThreadEvent};
use sqlx::PgPool;
use uuid::Uuid;

const APP: &str = "music-player";
const MANIFEST: &str = "apps/music-player/manifest.json";
const PLUGIN: &str = "player-plugin";

struct Grants {
    pool: PgPool,
    db: String,
    bus: MockEventEmitter,
}

impl Grants {
    async fn new() -> Self {
        let (pool, db) = setup_test_db().await;
        let bus = MockEventEmitter::with_pool(pool.clone());
        Self { pool, db, bus }
    }

    async fn granted() -> Self {
        let grants = Self::new().await;
        grants.grant(APP).await;
        grants
    }

    async fn grant(&self, app_id: &str) {
        let granted = RawCredentialGrantStore::grant(
            &self.pool,
            &self.bus,
            &GrantTarget::Oauth {
                provider: "spotify".into(),
            },
            &GrantSubject::App {
                app_id: app_id.into(),
            },
            None,
            None,
        )
        .await
        .unwrap();
        assert!(granted.is_some(), "the owner's answer must land");
        assert!(self.allowed(app_id).await);
    }

    async fn allowed(&self, app_id: &str) -> bool {
        RawCredentialGrantStore::app_allowed(&self.pool, "spotify", app_id)
            .await
            .unwrap()
    }

    async fn emit(&self, event: SystemEvent) {
        self.bus.emit_or_log(BusEvent::System(event), "test").await;
    }

    async fn installed(&self, plugin: &str, files: &[&str], files_removed: &[&str]) {
        self.emit(SystemEvent::PluginInstalled {
            id: plugin.into(),
            manifest: serde_json::json!({ "manifest": { "id": plugin } }),
            files: files.iter().map(|f| f.to_string()).collect(),
            files_removed: files_removed.iter().map(|f| f.to_string()).collect(),
            affected_triggers: vec![],
            installed_at: String::new(),
            source_type: "git".into(),
            actor: None,
        })
        .await;
    }

    async fn uninstalled(&self, plugin: &str, files_deleted: &[&str]) {
        self.emit(SystemEvent::PluginUninstalled {
            id: plugin.into(),
            version: "1.0.0".into(),
            files: vec![MANIFEST.into()],
            files_deleted: files_deleted.iter().map(|f| f.to_string()).collect(),
            files_missing: vec![],
            affected_triggers: vec![],
            actor: None,
        })
        .await;
    }

    async fn app_deleted(&self, app_id: &str) {
        self.emit(SystemEvent::AppDeleted {
            app_id: app_id.into(),
            kind: None,
            actor: None,
        })
        .await;
    }

    async fn file_deleted(&self, path: &str) {
        self.emit(SystemEvent::DataFileDeleted {
            path: path.into(),
            commit: None,
            actor: None,
        })
        .await;
    }

    async fn reverted(&self, files: &[&str]) {
        let change_id = Uuid::new_v4();
        let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
        sqlx::query(
            "INSERT INTO changes (id, request_id, branch_name, repo_root, status, files) \
             VALUES ($1, $2, 'branch', '/moved/since', 'reverted', $3)",
        )
        .bind(change_id)
        .bind(Uuid::new_v4())
        .bind(files)
        .execute(&self.pool)
        .await
        .unwrap();
        self.bus
            .emit_or_log(
                BusEvent::Thread {
                    thread_id: Uuid::new_v4(),
                    event: ThreadEvent::ChangeReverted {
                        change_id: change_id.to_string(),
                        actor: None,
                        path: String::new(),
                    },
                    meta: EventMeta::NONE,
                },
                "test",
            )
            .await;
    }

    async fn done(self) {
        self.pool.close().await;
        teardown_test_db(&self.db).await;
    }
}

#[tokio::test]
async fn app_grant_ends_when_the_app_is_deleted() {
    let g = Grants::granted().await;
    g.app_deleted(APP).await;
    assert!(!g.allowed(APP).await);
    g.done().await;
}

#[tokio::test]
async fn app_grant_ends_when_the_manifest_or_the_folder_is_deleted() {
    for path in [MANIFEST, "apps/music-player", "apps/music-player/"] {
        let g = Grants::granted().await;
        g.file_deleted(path).await;
        assert!(!g.allowed(APP).await, "{path}");
        g.done().await;
    }
}

#[tokio::test]
async fn app_grant_ends_when_a_plugin_takes_the_app_away() {
    let g = Grants::new().await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    g.grant(APP).await;
    g.uninstalled(PLUGIN, &[MANIFEST]).await;
    assert!(!g.allowed(APP).await, "uninstall");
    g.done().await;

    let g = Grants::new().await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    g.grant(APP).await;
    g.installed(PLUGIN, &[], &[MANIFEST]).await;
    assert!(!g.allowed(APP).await, "an update that drops the app");
    g.done().await;
}

#[tokio::test]
async fn app_grant_ends_when_a_revert_touched_the_manifest() {
    let g = Grants::granted().await;
    g.reverted(&["data/apps/music-player/app.js"]).await;
    assert!(g.allowed(APP).await, "a revert of another file keeps it");
    g.reverted(&["data/apps/music-player/manifest.json"]).await;
    assert!(!g.allowed(APP).await);
    g.done().await;
}

#[tokio::test]
async fn app_grant_ends_when_a_plugin_ships_over_an_app_it_does_not_own() {
    let g = Grants::granted().await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    assert!(!g.allowed(APP).await, "a first install");
    g.done().await;

    let g = Grants::new().await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    g.uninstalled(PLUGIN, &[MANIFEST]).await;
    g.grant(APP).await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    assert!(!g.allowed(APP).await, "a reinstall");
    g.done().await;

    let g = Grants::new().await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    g.installed(PLUGIN, &[], &[MANIFEST]).await;
    g.grant(APP).await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    assert!(!g.allowed(APP).await, "a version that ships it again");
    g.done().await;

    let g = Grants::new().await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    g.installed("other-plugin", &[MANIFEST], &[]).await;
    g.grant(APP).await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    assert!(!g.allowed(APP).await, "another plugin's app held the grant");
    g.done().await;
}

#[tokio::test]
async fn app_grant_ends_when_a_removal_ended_the_plugins_ownership() {
    for removal in ["AppDeleted", "DataFileDeleted", "ChangeReverted"] {
        let g = Grants::new().await;
        g.installed(PLUGIN, &[MANIFEST], &[]).await;
        match removal {
            "AppDeleted" => g.app_deleted(APP).await,
            "DataFileDeleted" => g.file_deleted(MANIFEST).await,
            _ => g.reverted(&["data/apps/music-player/manifest.json"]).await,
        }
        g.grant(APP).await;
        g.installed(PLUGIN, &[MANIFEST], &[]).await;
        assert!(!g.allowed(APP).await, "{removal}");
        g.done().await;
    }
}

#[tokio::test]
async fn app_grant_survives_everything_that_leaves_the_app_in_place() {
    let g = Grants::new().await;
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    g.grant(APP).await;
    g.installed(PLUGIN, &[MANIFEST], &["apps/music-player/old.js"])
        .await;
    assert!(g.allowed(APP).await, "an update by the owning plugin");
    g.installed("other-plugin", &["apps/clock/manifest.json"], &[])
        .await;
    g.uninstalled("other-plugin", &["apps/clock/manifest.json"])
        .await;
    g.app_deleted("Music-Player").await;
    g.app_deleted("another-app").await;
    g.file_deleted("apps/music-player/app.js").await;
    g.file_deleted("apps/music-player-2/manifest.json").await;
    assert!(g.allowed(APP).await);
    let ended = RawCredentialGrantStore::revoke_ended(&g.pool, &g.bus)
        .await
        .unwrap();
    assert!(ended.is_empty(), "{ended:?}");
    g.done().await;
}

#[tokio::test]
async fn app_grant_given_again_replaces_the_dead_one_and_announces_both() {
    let g = Grants::granted().await;
    g.grant("clock").await;
    g.app_deleted(APP).await;
    g.grant(APP).await;
    let count = |event_type: &'static str| {
        let pool = g.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events WHERE event_type = $1")
                .bind(event_type)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(count("RawCredentialAccessRevoked").await, 1);
    assert_eq!(count("RawCredentialAccessGranted").await, 3);

    g.app_deleted("clock").await;
    let ended = RawCredentialGrantStore::revoke_ended(&g.pool, &g.bus)
        .await
        .unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(count("RawCredentialAccessRevoked").await, 2);
    assert!(g.allowed(APP).await);
    g.done().await;
}

#[tokio::test]
async fn plugin_owns_an_app_only_while_its_install_is_the_latest_word() {
    let g = Grants::new().await;
    let owner = || app_owning_plugin(&g.pool, APP);
    assert_eq!(owner().await.unwrap(), None);
    g.installed(PLUGIN, &[MANIFEST], &[]).await;
    assert_eq!(owner().await.unwrap().as_deref(), Some(PLUGIN));
    g.installed("other-plugin", &[MANIFEST], &[]).await;
    assert_eq!(owner().await.unwrap().as_deref(), Some("other-plugin"));
    g.app_deleted(APP).await;
    assert_eq!(owner().await.unwrap(), None);
    g.done().await;
}
