//! INVARIANT: The workspace's GitHub Copilot sign-in: at most one row, in
//! `github_copilot_accounts`.
//!
//! Kept apart from `oauth_accounts` on purpose. Every reader of `oauth_accounts`
//! hands tokens out to scripts, apps, or proxies. A GitHub Copilot OAuth token
//! reaches only GitHub's token exchange endpoint and never leaves the engine.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::core::secret_store::{GitHubCopilotOAuthToken, Secret};

use super::{GitHubCopilotAccountInfo, SavedCopilotHost};

// The cache can reach the private writers. Production callers use its emitting methods.
#[path = "tokens.rs"]
pub(super) mod tokens;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const ACCOUNT_COLUMNS: &str =
    "enterprise_domain, github_login, oauth_token, signed_in_at, created_at, updated_at";

#[derive(Clone)]
pub struct GitHubCopilotAccount {
    pub enterprise_domain: Option<String>,
    pub github_login: Option<String>,
    pub oauth_token: String,
    pub signed_in_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

// INVARIANT: Manual `FromRow`: `oauth_token` is sealed at rest and opens on decode.
impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for GitHubCopilotAccount {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row as _;
        Ok(Self {
            enterprise_domain: row.try_get("enterprise_domain")?,
            github_login: row.try_get("github_login")?,
            oauth_token: row
                .try_get::<Secret<GitHubCopilotOAuthToken>, _>("oauth_token")?
                .into_inner(),
            signed_in_at: row.try_get("signed_in_at")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

impl std::fmt::Debug for GitHubCopilotAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubCopilotAccount")
            .field("enterprise_domain", &self.enterprise_domain)
            .field("github_login", &self.github_login)
            .field("oauth_token", &"<redacted>")
            .field("signed_in_at", &self.signed_in_at)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl From<&GitHubCopilotAccount> for GitHubCopilotAccountInfo {
    fn from(account: &GitHubCopilotAccount) -> Self {
        Self {
            enterprise_domain: account.enterprise_domain.clone(),
            github_login: account.github_login.clone(),
            signed_in_at: account.signed_in_at,
        }
    }
}

pub struct GitHubCopilotAccountStore;

impl GitHubCopilotAccountStore {
    /// The account Lucidos may use. One saved with another address is `None`.
    pub async fn load(pool: &PgPool) -> Result<Option<GitHubCopilotAccount>, BoxError> {
        let query = format!("SELECT {ACCOUNT_COLUMNS} FROM github_copilot_accounts");
        let saved: Option<GitHubCopilotAccount> =
            sqlx::query_as(&query).fetch_optional(pool).await?;
        Ok(saved.and_then(|mut account| {
            match SavedCopilotHost::of_saved_domain(account.enterprise_domain.as_deref()) {
                SavedCopilotHost::GitHub { enterprise_domain } => {
                    account.enterprise_domain = enterprise_domain;
                    Some(account)
                }
                SavedCopilotHost::Unusable { .. } | SavedCopilotHost::SignedOut => None,
            }
        }))
    }

    pub async fn has_account(pool: &PgPool) -> Result<bool, BoxError> {
        Ok(SavedCopilotHost::read(pool).await?.is_signed_in())
    }

    async fn save(
        pool: &PgPool,
        enterprise_domain: Option<&str>,
        github_login: Option<&str>,
        oauth_token: String,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO github_copilot_accounts
                (singleton, enterprise_domain, github_login, oauth_token, signed_in_at, updated_at)
             VALUES (TRUE, $1, $2, $3, NOW(), NOW())
             ON CONFLICT (singleton) DO UPDATE SET
                enterprise_domain = EXCLUDED.enterprise_domain,
                github_login = EXCLUDED.github_login,
                oauth_token = EXCLUDED.oauth_token,
                signed_in_at = NOW(),
                updated_at = NOW()",
        )
        .bind(enterprise_domain)
        .bind(github_login)
        .bind(Secret::<GitHubCopilotOAuthToken>::new(oauth_token))
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn delete(pool: &PgPool) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("DELETE FROM github_copilot_accounts")
            .execute(pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    #[cfg(test)]
    pub(crate) async fn seed(
        pool: &PgPool,
        enterprise_domain: Option<&str>,
        github_login: Option<&str>,
        oauth_token: String,
    ) -> Result<(), sqlx::Error> {
        Self::save(pool, enterprise_domain, github_login, oauth_token).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn save_load_redacts_token_and_sign_out_deletes_row() {
        let (pool, db) = setup_test_db().await;
        assert!(!GitHubCopilotAccountStore::has_account(&pool).await.unwrap());
        assert!(GitHubCopilotAccountStore::load(&pool)
            .await
            .unwrap()
            .is_none());

        GitHubCopilotAccountStore::save(
            &pool,
            Some("company.ghe.com"),
            Some("octocat"),
            "ghu_test_secret_token".to_string(),
        )
        .await
        .unwrap();
        let saved = GitHubCopilotAccountStore::load(&pool)
            .await
            .unwrap()
            .expect("row must exist");
        assert_eq!(saved.enterprise_domain.as_deref(), Some("company.ghe.com"));
        assert_eq!(saved.github_login.as_deref(), Some("octocat"));
        assert_eq!(saved.oauth_token, "ghu_test_secret_token");
        let debug = format!("{saved:?}");
        assert!(!debug.contains("ghu_test_secret_token"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");

        let raw: String = sqlx::query_scalar("SELECT oauth_token FROM github_copilot_accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(raw.starts_with("lsec1:"), "must be sealed at rest: {raw}");

        assert!(GitHubCopilotAccountStore::has_account(&pool).await.unwrap());

        assert!(GitHubCopilotAccountStore::delete(&pool).await.unwrap());
        assert!(!GitHubCopilotAccountStore::has_account(&pool).await.unwrap());
        assert!(!GitHubCopilotAccountStore::delete(&pool).await.unwrap());

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_account_saved_with_a_foreign_address_counts_as_signed_out() {
        let (pool, db) = setup_test_db().await;
        GitHubCopilotAccountStore::seed(
            &pool,
            Some("evil.example"),
            Some("octocat"),
            "ghu_seeded".to_string(),
        )
        .await
        .unwrap();

        let has_account = GitHubCopilotAccountStore::has_account(&pool).await.unwrap();
        let loaded = GitHubCopilotAccountStore::load(&pool).await.unwrap();

        pool.close().await;
        teardown_test_db(&db).await;
        assert!(!has_account);
        assert!(loaded.is_none());
    }
}
