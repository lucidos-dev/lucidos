mod common;

use std::path::Path;

use common::{setup_test_db, teardown_test_db, MockEventEmitter};
use lucidos_store::core::credentials::SecretMentions;
use lucidos_store::core::raw_credential_grants::*;
use lucidos_store::core::{AuthType, CredentialStore};
use lucidos_store::engine::thread_events::MessageOrigin;
use sqlx::PgPool;
use uuid::Uuid;

fn ensure_test_secret_key() {
    let _ = lucidos_store::core::secret_store::install(
        lucidos_store::core::secret_store::SecretKey::from_bytes(&[7; 32]).expect("test key"),
    );
}

async fn seed_credential(
    pool: &PgPool,
    service_name: &str,
    base_url: &str,
    auth_type: AuthType,
    auth_value: &str,
) {
    ensure_test_secret_key();
    let bus = MockEventEmitter::with_pool(pool.clone());
    CredentialStore::upsert(
        pool,
        &bus,
        service_name,
        &[base_url.to_string()],
        auth_type,
        auth_value,
        None,
        None,
        None,
    )
    .await
    .unwrap();
}

fn write(root: &Path, rel: &str, text: &str) -> std::path::PathBuf {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

async fn events_of(pool: &PgPool, event_type: &str) -> Vec<serde_json::Value> {
    sqlx::query_scalar("SELECT payload FROM events WHERE event_type = $1 ORDER BY sequence")
        .bind(event_type)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn inventory_never_grants_existing_raw_uses() {
    let (pool, db_name) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    seed_credential(
        &pool,
        "github",
        "https://api.github.com",
        AuthType::Bearer,
        "test-key",
    )
    .await;
    write(
        workspace.path(),
        "data/scripts/fetch.py",
        "import os\nos.environ['CRED_GITHUB']\n",
    );
    for _ in 0..2 {
        let uses = inventory(&pool, workspace.path()).await.unwrap();
        assert_eq!(uses.len(), 1);
        assert!(!uses[0].granted);
        assert!(RawCredentialGrantStore::list(&pool)
            .await
            .unwrap()
            .is_empty());
    }
    assert!(events_of(&pool, "RawCredentialAccessGranted")
        .await
        .is_empty());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn app_grants_cover_only_the_named_app_and_provider_until_revoked() {
    let (pool, db_name) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let target = GrantTarget::Oauth {
        provider: "spotify".into(),
    };
    let subject = GrantSubject::App {
        app_id: "music-player".into(),
    };
    let actor = MessageOrigin::Device {
        device_id: "phone".into(),
    };
    assert!(
        RawCredentialGrantStore::grant(&pool, &bus, &target, &subject, None, Some(actor))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        RawCredentialGrantStore::grant(&pool, &bus, &target, &subject, None, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        RawCredentialGrantStore::app_allowed(&pool, "spotify", "music-player")
            .await
            .unwrap()
    );
    assert!(
        !RawCredentialGrantStore::app_allowed(&pool, "spotify", "another-app")
            .await
            .unwrap()
    );
    assert!(
        !RawCredentialGrantStore::app_allowed(&pool, "google", "music-player")
            .await
            .unwrap()
    );
    let grants = RawCredentialGrantStore::list(&pool).await.unwrap();
    assert_eq!(grants.len(), 1);
    assert!(events_of(&pool, "RawCredentialAccessGranted").await[0]
        .to_string()
        .contains("phone"));
    RawCredentialGrantStore::revoke(&pool, &bus, grants[0].id, None)
        .await
        .unwrap();
    assert!(
        !RawCredentialGrantStore::app_allowed(&pool, "spotify", "music-player")
            .await
            .unwrap()
    );
    assert_eq!(
        events_of(&pool, "RawCredentialAccessRevoked").await.len(),
        1
    );
    for sql in [
        "INSERT INTO raw_credential_grants (oauth_provider, subject_kind) VALUES ('spotify', 'app')",
        "INSERT INTO raw_credential_grants (oauth_provider, subject_kind, app_id) VALUES ('spotify', 'file', 'music-player')",
        "INSERT INTO raw_credential_grants (oauth_provider, subject_kind, app_id) VALUES ('spotify', 'command_once', 'music-player')",
    ] {
        assert!(sqlx::query(sql).execute(&pool).await.is_err());
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn credential_targets_cannot_be_granted_even_by_the_owner() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let target = GrantTarget::Credential {
        credential_id: Uuid::new_v4(),
    };
    let subject = GrantSubject::App {
        app_id: "music-player".into(),
    };
    assert!(RawCredentialGrantStore::grant(
        &pool,
        &bus,
        &target,
        &subject,
        None,
        Some(MessageOrigin::Device {
            device_id: "phone".into(),
        }),
    )
    .await
    .is_err());
    assert!(RawCredentialGrantStore::list(&pool)
        .await
        .unwrap()
        .is_empty());
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn diagnostics_ignore_prose_and_engine_context_but_refuse_raw_lookups() {
    ensure_test_secret_key();
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    CredentialStore::upsert(
        &pool,
        &bus,
        "example",
        &[],
        AuthType::Bearer,
        "stored-secret-canary",
        None,
        Some("STATUS"),
        None,
    )
    .await
    .unwrap();
    for text in [
        "echo $LUCIDOS_PROXY_URL",
        "# CRED_EXAMPLE is a legacy name",
        "env",
        "print('STATUS')",
        "print({'STATUS': 'ok'})",
        "os.environ.get('STATUS')",
        "echo $STATUS",
    ] {
        assert!(
            raw_lookup_note(&pool, &SecretMentions::scan(text))
                .await
                .unwrap()
                .is_none(),
            "{text}"
        );
    }
    for text in [
        "echo $CRED_EXAMPLE",
        "os.environ['OAUTH_GOOGLE_ACCESS_TOKEN']",
    ] {
        assert!(raw_lookup_note(&pool, &SecretMentions::scan(text))
            .await
            .unwrap()
            .unwrap()
            .contains("lucidos proxy"));
    }
    let workspace = tempfile::tempdir().unwrap();
    write(
        workspace.path(),
        "data/scripts/legacy.py",
        "os.environ['STATUS']",
    );
    let uses = inventory(&pool, workspace.path()).await.unwrap();
    assert_eq!(uses.len(), 1);
    assert_eq!(uses[0].names, ["STATUS"]);
    assert!(!uses[0].granted);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn has_ungranted_raw_use_spots_ungranted_app_calls_and_clears_once_granted() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let workspace = tempfile::tempdir().unwrap();
    assert!(!has_ungranted_raw_use(&pool, workspace.path())
        .await
        .unwrap());
    write(
        workspace.path(),
        "data/apps/music-player/app.js",
        "await lucidos.oauth.getAccessToken('spotify');\n",
    );
    assert!(has_ungranted_raw_use(&pool, workspace.path())
        .await
        .unwrap());
    RawCredentialGrantStore::grant(
        &pool,
        &bus,
        &GrantTarget::Oauth {
            provider: "spotify".into(),
        },
        &GrantSubject::App {
            app_id: "music-player".into(),
        },
        None,
        None,
    )
    .await
    .unwrap();
    assert!(!has_ungranted_raw_use(&pool, workspace.path())
        .await
        .unwrap());
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_approved_handshake_reading_what_it_is_approved_to_receive_is_no_raw_use() {
    use lucidos_store::core::handshake_approvals;
    ensure_test_secret_key();
    let (pool, db_name) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    for provider in ["google", "dropbox"] {
        sqlx::query(
            "INSERT INTO oauth_accounts (provider, access_token, scopes, desired_scopes) \
             VALUES ($1, $2, '', '')",
        )
        .bind(provider)
        .bind(lucidos_store::core::secret_store::Secret::<
            lucidos_store::core::secret_store::OAuthAccessToken,
        >::new("t"))
        .execute(&pool)
        .await
        .unwrap();
    }
    let rel = "data/scripts/auth/google-drive.py";
    let approved = "import os\nos.environ['OAUTH_GOOGLE_ACCESS_TOKEN']\nos.environ['OAUTH_DROPBOX_ACCESS_TOKEN']\n";
    let abs = write(workspace.path(), rel, approved);
    handshake_approvals::record(workspace.path(), rel, approved.as_bytes()).unwrap();
    handshake_approvals::bind_injects_if_absent(
        workspace.path(),
        rel,
        &handshake_approvals::injected_secrets(None, ["google"]),
    )
    .unwrap();

    let labels = |uses: Vec<RawUse>| -> Vec<String> { uses.into_iter().map(|u| u.label).collect() };
    assert_eq!(
        labels(inventory(&pool, workspace.path()).await.unwrap()),
        vec!["dropbox".to_string()],
        "only the secret the approval does not inject is a raw use"
    );

    std::fs::write(&abs, format!("{approved}# edited\n")).unwrap();
    let mut after_edit = labels(inventory(&pool, workspace.path()).await.unwrap());
    after_edit.sort();
    assert_eq!(
        after_edit,
        vec!["dropbox".to_string(), "google".to_string()],
        "edited bytes lose the approval's cover"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}
