//! Adapts `core::oauth` to `lucidos_snapshot::core::backup::BackupOAuthLookup`
//! so `lucidos-snapshot` stays free of any dependency on `lucidos-content` or
//! `lucidos-core`.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;

use crate::core::backup::{BackupOAuthAccount, BackupOAuthLookup};
use crate::core::oauth::{self, AccountLookupError};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct OAuthBackupLookup;

pub fn backup_oauth_lookup() -> Arc<dyn BackupOAuthLookup> {
    Arc::new(OAuthBackupLookup)
}

#[async_trait]
impl BackupOAuthLookup for OAuthBackupLookup {
    async fn stored_scopes(
        &self,
        pool: &PgPool,
        provider: &str,
    ) -> Result<Option<String>, BoxError> {
        let account = oauth::OAuthStore::get_by_provider(pool, provider)
            .await
            .map_err(|e| -> BoxError {
                format!("Failed to query OAuth account for {provider}: {e}").into()
            })?;
        Ok(account.map(|a| a.scopes))
    }

    async fn fresh_account(
        &self,
        pool: &PgPool,
        provider: &str,
    ) -> Result<BackupOAuthAccount, BoxError> {
        let account = oauth::get_account_with_fresh_token(pool, provider)
            .await
            .map_err(|e| -> BoxError {
                match e {
                    AccountLookupError::NotConnected => {
                        format!("No {provider} account connected. Connect it in Settings first.")
                            .into()
                    }
                    AccountLookupError::DbError(err) => err,
                    AccountLookupError::RefreshFailed(msg) => msg.into(),
                }
            })?;
        Ok(BackupOAuthAccount {
            access_token: account.access_token,
            scopes: account.scopes,
        })
    }
}
