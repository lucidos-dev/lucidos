#![cfg(any(test, feature = "test-support"))]

pub use lucidos_store::test_support::*;

use sqlx::PgPool;

pub async fn setup_test_db() -> (PgPool, String) {
    crate::core::secret_store::key_store::install_test_key_store();
    lucidos_store::test_support::setup_test_db().await
}

/// A connected account plus the OAuth client it was connected through, whose
/// `token_url` decides the account's issuer.
pub async fn seed_oauth_connection(
    pool: &PgPool,
    provider: &str,
    token_url: &str,
    access_token: &str,
) -> uuid::Uuid {
    let client = serde_json::json!({
        "client_id": format!("{provider}-client"),
        "auth_url": token_url,
        "token_url": token_url,
    });
    seed_credential(
        pool,
        provider,
        token_url,
        crate::core::AuthType::OauthClient,
        &client.to_string(),
    )
    .await;
    seed_oauth_account(pool, provider, None, None, access_token, None, None, "")
        .await
        .unwrap_or_else(|e| panic!("seed oauth account {provider}: {e}"))
}

#[allow(clippy::too_many_arguments)]
pub async fn seed_oauth_account(
    pool: &PgPool,
    provider: &str,
    email: Option<&str>,
    display_name: Option<&str>,
    access_token: &str,
    refresh_token: Option<&str>,
    token_expiry: Option<chrono::DateTime<chrono::Utc>>,
    scopes: &str,
) -> Result<uuid::Uuid, sqlx::Error> {
    seed_oauth_account_with_desired(
        pool,
        provider,
        email,
        display_name,
        access_token,
        refresh_token,
        token_expiry,
        scopes,
        scopes,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn seed_oauth_account_with_desired(
    pool: &PgPool,
    provider: &str,
    email: Option<&str>,
    display_name: Option<&str>,
    access_token: &str,
    refresh_token: Option<&str>,
    token_expiry: Option<chrono::DateTime<chrono::Utc>>,
    scopes: &str,
    desired_scopes: &str,
) -> Result<uuid::Uuid, sqlx::Error> {
    let bus = MockEventEmitter::with_pool(pool.clone());
    crate::core::OAuthStore::connect(
        pool,
        &bus,
        provider,
        email,
        display_name,
        access_token,
        refresh_token,
        token_expiry,
        scopes,
        desired_scopes,
        None,
    )
    .await
    .map(|stored| stored.id)
}
