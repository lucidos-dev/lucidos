pub use lucidos_store::core::credentials::*;

use sqlx::PgPool;

#[derive(Debug)]
pub struct UrlCredential {
    pub stored: Option<Credential>,
    pub oauth: crate::core::oauth::UrlAccount,
}

/// INVARIANT: Single credential resolver shared by `http_request` and
/// `/api/v1/proxy-url`, so both pick identically for every URL, refusals
/// included. `oauth_provider` names the connected account when several could
/// send a token.
pub async fn credential_for_url(
    pool: &PgPool,
    url: &str,
    oauth_provider: Option<&str>,
) -> Result<UrlCredential, sqlx::Error> {
    Ok(UrlCredential {
        stored: CredentialStore::find_by_url(pool, url).await?,
        oauth: crate::core::oauth::account_for_url(pool, url, oauth_provider).await?,
    })
}
