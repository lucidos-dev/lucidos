mod common;

use common::{setup_test_db, teardown_test_db, MockEventEmitter};
use lucidos_store::core::{AuthType, CredentialStore};
use sqlx::PgPool;

async fn setup() -> (PgPool, String) {
    let _ = lucidos_store::core::secret_store::install(
        lucidos_store::core::secret_store::SecretKey::from_bytes(&[7; 32]).expect("test key"),
    );
    setup_test_db().await
}

async fn seed(pool: &PgPool, name: &str, base_url: &str, auth_type: AuthType, value: &str) {
    let bus = MockEventEmitter::with_pool(pool.clone());
    CredentialStore::upsert(
        pool,
        &bus,
        name,
        &[base_url.to_string()],
        auth_type,
        value,
        None,
        None,
        None,
    )
    .await
    .unwrap();
}

async fn found_name(pool: &PgPool, url: &str) -> Option<String> {
    CredentialStore::find_by_url(pool, url)
        .await
        .unwrap()
        .map(|c| c.service_name)
}

#[tokio::test]
async fn find_by_url_never_returns_an_oauth_client() {
    let (pool, db) = setup().await;
    let bus = MockEventEmitter::with_pool(pool.clone());

    for (name, auth_type, value) in [
        ("acme", AuthType::OauthClient, "{\"client_id\":\"cid\"}"),
        ("acme", AuthType::ApiKey, "the-real-key"),
    ] {
        CredentialStore::upsert(
            &pool,
            &bus,
            name,
            &["https://api.acme.test".to_string()],
            auth_type,
            value,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    }

    let found = CredentialStore::find_by_url(&pool, "https://api.acme.test/v1/things")
        .await
        .unwrap()
        .expect("the API key still matches");
    assert_eq!(found.stored_value(), "the-real-key");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn find_by_url_finds_nothing_when_only_an_oauth_client_matches() {
    let (pool, db) = setup().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    CredentialStore::upsert(
        &pool,
        &bus,
        "acme",
        &["https://api.acme.test".to_string()],
        AuthType::OauthClient,
        "{\"client_id\":\"cid\"}",
        None,
        None,
        None,
    )
    .await
    .unwrap();

    assert!(
        CredentialStore::find_by_url(&pool, "https://api.acme.test/v1")
            .await
            .unwrap()
            .is_none()
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn find_by_url_ranks_on_the_matching_scope_not_the_widest_row() {
    let (pool, db) = setup().await;
    let bus = MockEventEmitter::with_pool(pool.clone());

    for (name, scopes, value) in [
        (
            "wide",
            vec![
                "https://api.acme.test".to_string(),
                "https://other.acme.test/a/very/long/path".to_string(),
            ],
            "wide-key",
        ),
        (
            "narrow",
            vec!["https://api.acme.test/v1".to_string()],
            "narrow-key",
        ),
    ] {
        CredentialStore::upsert(
            &pool,
            &bus,
            name,
            &scopes,
            AuthType::ApiKey,
            value,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    }

    let found = CredentialStore::find_by_url(&pool, "https://api.acme.test/v1/things")
        .await
        .unwrap()
        .expect("both scope it, so one must answer");
    assert_eq!(found.stored_value(), "narrow-key");

    let outside = CredentialStore::find_by_url(&pool, "https://api.acme.test/v2/things")
        .await
        .unwrap()
        .expect("only the wide credential reaches here");
    assert_eq!(outside.stored_value(), "wide-key");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn find_by_url_agrees_with_the_proxied_flag_for_every_type() {
    let (pool, db) = setup().await;
    for auth_type in AuthType::ALL {
        let name = auth_type.to_string();
        let host = format!("https://{}.example.test", name.replace('_', "-"));
        seed(&pool, &name, &host, *auth_type, "value").await;
    }

    let listed = CredentialStore::list(&pool).await.unwrap();
    assert_eq!(listed.len(), AuthType::ALL.len());
    for info in listed {
        let found = found_name(&pool, &info.base_urls[0]).await;
        assert_eq!(
            found.is_some(),
            info.proxied,
            "{} is shown as proxied: {}, but the lookup found {found:?}",
            info.service_name,
            info.proxied
        );
    }

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn find_by_url_never_returns_a_type_from_a_newer_engine() {
    let (pool, db) = setup().await;
    seed(
        &pool,
        "future",
        "https://api.acme.test",
        AuthType::Bearer,
        "value",
    )
    .await;
    sqlx::query("UPDATE credentials SET auth_type = 'from_a_newer_engine'")
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(found_name(&pool, "https://api.acme.test/v1").await, None);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_narrower_secret_never_hides_a_sendable_credential() {
    let (pool, db) = setup().await;
    seed(
        &pool,
        "signing",
        "https://api.acme.test/v1",
        AuthType::Secret,
        "signing-key",
    )
    .await;
    seed(
        &pool,
        "key",
        "https://api.acme.test",
        AuthType::ApiKey,
        "api-key",
    )
    .await;

    assert_eq!(
        found_name(&pool, "https://api.acme.test/v1/things")
            .await
            .as_deref(),
        Some("key")
    );
    let by_name = CredentialStore::get(&pool, "signing")
        .await
        .unwrap()
        .expect("a signer still resolves its key by name");
    assert_eq!(by_name.stored_value(), "signing-key");

    pool.close().await;
    teardown_test_db(&db).await;
}
