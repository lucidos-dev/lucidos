//! GitHub Copilot authentication for the Copilot coding-agent driver (ADR 0881).
//!
//! Reads the workspace's sealed `gho_` OAuth token from `github_copilot_accounts`
//! and delivers it exclusively over stdio JSON-RPC via `copilot_sdk::GitHubTokenProvider`.
//! The token never enters child env vars, argv, disk files, logs, or the Postgres agent role.

use async_trait::async_trait;
use copilot_sdk::{
    GitHubToken, GitHubTokenProvider, GitHubTokenProviderArgs, GitHubTokenProviderResult,
};
use sqlx::PgPool;

use crate::core::secret_store::{GitHubCopilotOAuthToken, Secret};

/// Actionable sign-in prompt when no GitHub Copilot account is configured.
pub const SIGN_IN_REQUIRED_ERROR: &str =
    "Copilot needs GitHub Copilot sign-in. Open Settings → Providers → GitHub Copilot to sign in, then retry.";

/// Lifetime reported to the Copilot runtime for session-scoped OAuth tokens.
/// `copilot-sdk` requires strictly more than 3600 seconds remaining.
const TOKEN_LIFETIME_SECS: i64 = 28_800;

/// Unsealed GitHub Copilot account credentials loaded from Postgres.
#[derive(Clone)]
pub struct CopilotAuth {
    pub oauth_token: String,
    pub enterprise_domain: Option<String>,
    pub github_login: Option<String>,
}

impl std::fmt::Debug for CopilotAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopilotAuth")
            .field("enterprise_domain", &self.enterprise_domain)
            .field("github_login", &self.github_login)
            .field("oauth_token", &"<redacted>")
            .finish()
    }
}

impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for CopilotAuth {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row as _;
        Ok(Self {
            enterprise_domain: row.try_get("enterprise_domain")?,
            github_login: row.try_get("github_login")?,
            oauth_token: row
                .try_get::<Secret<GitHubCopilotOAuthToken>, _>("oauth_token")?
                .into_inner(),
        })
    }
}

/// Normalize an optional GitHub Enterprise Cloud hostname (e.g. `company.ghe.com`).
/// Returns `None` for blank values or public `github.com`.
pub fn normalized_enterprise_host(domain: Option<&str>) -> Option<String> {
    let raw = domain?.trim();
    let stripped = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw)
        .trim_end_matches('/')
        .trim();
    if stripped.is_empty() || stripped.eq_ignore_ascii_case("github.com") {
        None
    } else {
        Some(stripped.to_string())
    }
}

/// Load the workspace's GitHub Copilot account from `github_copilot_accounts`.
pub async fn load_copilot_auth(pool: &PgPool) -> Result<CopilotAuth, String> {
    let row: Option<CopilotAuth> = sqlx::query_as(
        "SELECT enterprise_domain, github_login, oauth_token FROM github_copilot_accounts",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("Could not read GitHub Copilot sign-in state: {e}"))?;

    match row {
        Some(auth) if !auth.oauth_token.trim().is_empty() => Ok(auth),
        _ => Err(SIGN_IN_REQUIRED_ERROR.to_string()),
    }
}

/// Session-scoped stdio token provider backed by `github_copilot_accounts`.
///
/// Re-reads the workspace table on every initial/refresh call so sign-out or
/// token rotation takes effect immediately without leaking any token to env or disk.
pub struct LucidosGitHubTokenProvider {
    pool: PgPool,
}

impl LucidosGitHubTokenProvider {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl GitHubTokenProvider for LucidosGitHubTokenProvider {
    async fn get_token(
        &self,
        _args: GitHubTokenProviderArgs,
    ) -> Result<GitHubTokenProviderResult, copilot_sdk::Error> {
        let auth = load_copilot_auth(&self.pool).await.map_err(|e| {
            copilot_sdk::Error::with_message(copilot_sdk::ErrorKind::GitHubTokenProvider, e)
        })?;
        Ok(GitHubTokenProviderResult::Token(GitHubToken::new(
            auth.oauth_token,
            TOKEN_LIFETIME_SECS,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use copilot_sdk::GitHubTokenRequestReason;

    #[test]
    fn debug_redacts_oauth_token_and_normalizes_enterprise_hosts() {
        let auth = CopilotAuth {
            oauth_token: "gho_super_secret_token_value".into(),
            enterprise_domain: Some("company.ghe.com".into()),
            github_login: Some("octocat".into()),
        };
        let debug = format!("{auth:?}");
        assert!(!debug.contains("gho_super_secret_token_value"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");

        assert_eq!(normalized_enterprise_host(None), None);
        assert_eq!(normalized_enterprise_host(Some("")), None);
        assert_eq!(normalized_enterprise_host(Some("github.com")), None);
        assert_eq!(
            normalized_enterprise_host(Some("https://GITHUB.COM/")),
            None
        );
        assert_eq!(
            normalized_enterprise_host(Some("https://company.ghe.com/")),
            Some("company.ghe.com".to_string())
        );
        assert_eq!(
            normalized_enterprise_host(Some("  corp.ghe.com  ")),
            Some("corp.ghe.com".to_string())
        );
    }

    #[tokio::test]
    async fn load_and_provider_require_sign_in_and_unseal_token() {
        let (pool, db) = setup_test_db().await;

        let err = load_copilot_auth(&pool)
            .await
            .expect_err("missing account must fail with actionable sign-in error");
        assert_eq!(err, SIGN_IN_REQUIRED_ERROR);

        sqlx::query(
            "INSERT INTO github_copilot_accounts
                (singleton, enterprise_domain, github_login, oauth_token, signed_in_at, updated_at)
             VALUES (TRUE, $1, $2, $3, NOW(), NOW())",
        )
        .bind(Some("company.ghe.com"))
        .bind(Some("octocat"))
        .bind(Secret::<GitHubCopilotOAuthToken>::new(
            "gho_sealed_test_token".to_string(),
        ))
        .execute(&pool)
        .await
        .unwrap();

        let loaded = load_copilot_auth(&pool).await.unwrap();
        assert_eq!(loaded.oauth_token, "gho_sealed_test_token");
        assert_eq!(loaded.enterprise_domain.as_deref(), Some("company.ghe.com"));
        assert_eq!(loaded.github_login.as_deref(), Some("octocat"));

        let provider = LucidosGitHubTokenProvider::new(pool.clone());
        let res = provider
            .get_token(GitHubTokenProviderArgs {
                host: "https://company.ghe.com".into(),
                session_id: None,
                reason: GitHubTokenRequestReason::Initial,
            })
            .await
            .unwrap();
        assert!(matches!(res, GitHubTokenProviderResult::Token(_)));

        pool.close().await;
        teardown_test_db(&db).await;
    }
}
