//! INVARIANT: The workspace's sign-in to its Claude gateway: at most one, in
//! `claude_gateway_accounts`.
//!
//! The tokens stay out of `oauth_accounts` on purpose. Every reader of that
//! table hands a token on: as a script env var, to the `http_request` tool, to
//! the app proxy and to the access-token endpoint. Nothing outside this module
//! reads this table, so a gateway token reaches only the gateway.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};

use super::gateway_managed_settings::{Fetched, GatewayManagedSettings};
use super::revocation::{revoke, EndedSignIn};
use super::token_endpoint::jwt_email;
use super::{GatewayOrigin, GrantedTokens};
use crate::core::secret_store::{
    self, ClaudeGatewayAccessToken, ClaudeGatewayRefreshToken, Secret, SecretColumn,
};
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::MessageOrigin;
use crate::llm::renewal::{begin_bounded, CommitProbe, RowState, WriteOutcome};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const ACCOUNT_COLUMNS: &str = "issuer, email, access_token, refresh_token, token_expiry, \
     created_at, updated_at, managed_settings, managed_settings_etag, managed_settings_fetched_at, \
     managed_telemetry_since";

#[derive(Clone)]
pub struct ClaudeGatewayAccount {
    /// INVARIANT: The gateway origin that issued the tokens. They go to no other host.
    pub issuer: String,
    pub email: Option<String>,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_expiry: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub managed_settings: Option<sqlx::types::Json<serde_json::Value>>,
    pub managed_settings_etag: Option<String>,
    pub managed_settings_fetched_at: Option<DateTime<Utc>>,
    /// INVARIANT: Since when the managed settings have asked for usage telemetry. `None`
    /// while they do not. A capture made earlier is never sent.
    pub managed_telemetry_since: Option<DateTime<Utc>>,
}

// INVARIANT: Manual `FromRow`: both tokens are sealed at rest, and open as they decode.
impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for ClaudeGatewayAccount {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row as _;
        Ok(Self {
            issuer: row.try_get("issuer")?,
            email: row.try_get("email")?,
            access_token: row
                .try_get::<Secret<ClaudeGatewayAccessToken>, _>("access_token")?
                .into_inner(),
            refresh_token: row
                .try_get::<Option<Secret<ClaudeGatewayRefreshToken>>, _>("refresh_token")?
                .map(Secret::into_inner),
            token_expiry: row.try_get("token_expiry")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            managed_settings: row.try_get("managed_settings")?,
            managed_settings_etag: row.try_get("managed_settings_etag")?,
            managed_settings_fetched_at: row.try_get("managed_settings_fetched_at")?,
            managed_telemetry_since: row.try_get("managed_telemetry_since")?,
        })
    }
}

impl ClaudeGatewayAccount {
    pub fn managed_settings(&self) -> Option<GatewayManagedSettings> {
        self.managed_settings
            .as_ref()
            .map(|document| GatewayManagedSettings::from_document(document))
    }
}

impl std::fmt::Debug for ClaudeGatewayAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeGatewayAccount")
            .field("issuer", &self.issuer)
            .field("email", &self.email)
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("token_expiry", &self.token_expiry)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("managed_settings", &self.managed_settings())
            .field("managed_settings_etag", &self.managed_settings_etag)
            .field(
                "managed_settings_fetched_at",
                &self.managed_settings_fetched_at,
            )
            .field("managed_telemetry_since", &self.managed_telemetry_since)
            .finish()
    }
}

pub use crate::llm::provider_factory::ClaudeGatewayAccountInfo;

impl From<&ClaudeGatewayAccount> for ClaudeGatewayAccountInfo {
    fn from(account: &ClaudeGatewayAccount) -> Self {
        Self {
            issuer: account.issuer.clone(),
            email: account
                .email
                .clone()
                .or_else(|| jwt_email(&account.access_token)),
            signed_in_at: account.created_at,
        }
    }
}

pub use crate::engine::provider_events::ClaudeGatewaySignOutReason;

/// INVARIANT: The token the gateway rejected. A sign-in is forgotten only while it
/// still holds that token.
#[derive(Clone, Copy)]
pub enum RejectedToken<'a> {
    Refresh(&'a str),
    Access(&'a str),
}

pub struct ClaudeGatewayAccountStore;

impl ClaudeGatewayAccountStore {
    pub async fn get(pool: &PgPool) -> Result<Option<ClaudeGatewayAccount>, sqlx::Error> {
        sqlx::query_as::<_, ClaudeGatewayAccount>(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM claude_gateway_accounts"
        ))
        .fetch_optional(pool)
        .await
    }

    /// INVARIANT: The stored sign-in, when its managed settings are due a fetch: never
    /// fetched, or fetched over an hour ago. The age is the database's own,
    /// so the engine clock cannot skew it.
    pub(super) async fn managed_settings_due(
        pool: &PgPool,
    ) -> Result<Option<ClaudeGatewayAccount>, sqlx::Error> {
        sqlx::query_as::<_, ClaudeGatewayAccount>(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM claude_gateway_accounts
             WHERE managed_settings_fetched_at IS NULL
                OR managed_settings_fetched_at < NOW() - INTERVAL '1 hour'"
        ))
        .fetch_optional(pool)
        .await
    }

    /// INVARIANT: Store what a managed settings fetch for `account` found, and announce
    /// a changed policy. Stores nothing once that sign-in has ended, so a
    /// fetch racing a sign-out or a new sign-in cannot attach its policy.
    pub(super) async fn store_managed_settings(
        pool: &PgPool,
        event_bus: &EventBus,
        account: &ClaudeGatewayAccount,
        fetched: Fetched,
    ) -> Result<(), sqlx::Error> {
        let (document, etag) = match fetched {
            Fetched::Unchanged => {
                sqlx::query(
                    "UPDATE claude_gateway_accounts SET managed_settings_fetched_at = NOW()
                     WHERE issuer = $1 AND created_at = $2",
                )
                .bind(&account.issuer)
                .bind(account.created_at)
                .execute(pool)
                .await?;
                return Ok(());
            }
            Fetched::NoPolicy => (None, None),
            Fetched::Policy { document, etag } => (Some(document), etag),
        };
        let policy = document.as_ref().map(GatewayManagedSettings::from_document);
        let telemetry = policy
            .as_ref()
            .is_some_and(GatewayManagedSettings::telemetry_requested);
        // INVARIANT: Telemetry applies from when a policy first asked for it. The first
        // policy after a sign-in decides from the sign-in on, since the
        // exporter holds every capture until it arrives.
        let changed: Option<bool> = sqlx::query_scalar(
            "WITH previous AS (
                 SELECT managed_settings, managed_settings_fetched_at, managed_telemetry_since
                 FROM claude_gateway_accounts
                 WHERE issuer = $1 AND created_at = $2
                 FOR UPDATE
             )
             UPDATE claude_gateway_accounts
             SET managed_settings = $3,
                 managed_settings_etag = $4,
                 managed_settings_fetched_at = NOW(),
                 managed_telemetry_since = CASE
                     WHEN NOT $5 THEN NULL
                     WHEN previous.managed_settings_fetched_at IS NULL THEN created_at
                     ELSE COALESCE(previous.managed_telemetry_since, NOW())
                 END
             FROM previous
             WHERE issuer = $1 AND created_at = $2
             RETURNING previous.managed_settings IS DISTINCT FROM $3::jsonb",
        )
        .bind(&account.issuer)
        .bind(account.created_at)
        .bind(document.as_ref().map(sqlx::types::Json))
        .bind(etag)
        .bind(telemetry)
        .fetch_optional(pool)
        .await?;
        if changed != Some(true) {
            return Ok(());
        }
        crate::log_legacy!(
            "[ClaudeGateway] {} changed its managed settings: {:?}",
            account.issuer,
            policy
        );
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::ClaudeGatewayManagedSettingsChanged {
                    issuer: account.issuer.clone(),
                    policy: policy.is_some(),
                    telemetry,
                    available_models: policy
                        .as_ref()
                        .and_then(GatewayManagedSettings::available_models),
                }),
                "[ClaudeGateway] ClaudeGatewayManagedSettingsChanged",
            )
            .await;
        Ok(())
    }

    pub async fn sign_in(
        pool: &PgPool,
        event_bus: &EventBus,
        issuer: &GatewayOrigin,
        tokens: &GrantedTokens,
        actor: Option<MessageOrigin>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO claude_gateway_accounts
                 (issuer, email, access_token, refresh_token, token_expiry)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (singleton) DO UPDATE SET
                 issuer = EXCLUDED.issuer,
                 email = EXCLUDED.email,
                 access_token = EXCLUDED.access_token,
                 refresh_token = EXCLUDED.refresh_token,
                 token_expiry = EXCLUDED.token_expiry,
                 created_at = NOW(),
                 updated_at = NOW(),
                 managed_settings = NULL,
                 managed_settings_etag = NULL,
                 managed_settings_fetched_at = NULL,
                 managed_telemetry_since = NULL",
        )
        .bind(issuer.as_str())
        .bind(tokens.email.as_deref())
        .bind(Secret::<ClaudeGatewayAccessToken>::new(
            &*tokens.access_token,
        ))
        .bind(refresh_secret(tokens))
        .bind(tokens.token_expiry)
        .execute(pool)
        .await?;
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::ClaudeGatewaySignedIn {
                    issuer: issuer.to_string(),
                    email: tokens.email.clone(),
                    actor,
                }),
                "[ClaudeGateway] ClaudeGatewaySignedIn",
            )
            .await;
        Ok(())
    }

    pub async fn sign_out(
        pool: &PgPool,
        event_bus: &EventBus,
        reason: ClaudeGatewaySignOutReason,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, sqlx::Error> {
        let removed = Self::delete_row(pool.begin().await?, None, &CommitProbe::default()).await?;
        let issuer = removed.as_ref().map(|removed| removed.issuer.as_str());
        Self::announce_sign_out(event_bus, issuer, reason, actor).await;
        let signed_out = removed.is_some();
        if let Some(ended) = removed.and_then(|removed| removed.revocable) {
            tokio::spawn(revoke(ended));
        }
        Ok(signed_out)
    }

    pub async fn forget_rejected(
        pool: &PgPool,
        event_bus: &EventBus,
        rejected: RejectedToken<'_>,
    ) -> Result<bool, sqlx::Error> {
        let removed =
            Self::delete_row(pool.begin().await?, Some(rejected), &CommitProbe::default()).await?;
        let issuer = removed.map(|removed| removed.issuer);
        if let Some(issuer) = &issuer {
            Self::announce_rejected(event_bus, issuer).await;
        }
        Ok(issuer.is_some())
    }

    /// INVARIANT: The transaction half of [`Self::forget_rejected`], for a renewal that
    /// announces after it frees the refresh lock. Its row locks give up after
    /// 2 s. Returns the removed sign-in's issuer.
    pub(super) async fn remove_rejected(
        pool: &PgPool,
        rejected: RejectedToken<'_>,
        probe: &CommitProbe,
    ) -> Result<Option<String>, sqlx::Error> {
        let removed = Self::delete_row(begin_bounded(pool).await?, Some(rejected), probe).await?;
        Ok(removed.map(|removed| removed.issuer))
    }

    pub(super) async fn announce_rejected(event_bus: &EventBus, issuer: &str) {
        Self::announce_sign_out(
            event_bus,
            Some(issuer),
            ClaudeGatewaySignOutReason::Rejected,
            None,
        )
        .await;
    }

    pub async fn rejected_last(pool: &PgPool) -> Result<bool, sqlx::Error> {
        let reason: Option<Option<String>> = sqlx::query_scalar(
            "SELECT payload->'data'->>'reason' FROM events
             WHERE aggregate = 'claude_gateway'
               AND event_type IN ('ClaudeGatewaySignedIn', 'ClaudeGatewaySignedOut')
             ORDER BY created DESC, sequence DESC
             LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;
        Ok(reason.flatten().as_deref() == Some(ClaudeGatewaySignOutReason::Rejected.as_str()))
    }

    async fn announce_sign_out(
        event_bus: &EventBus,
        removed_issuer: Option<&str>,
        reason: ClaudeGatewaySignOutReason,
        actor: Option<MessageOrigin>,
    ) {
        let Some(issuer) = removed_issuer else {
            return;
        };
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::ClaudeGatewaySignedOut {
                    issuer: issuer.to_string(),
                    reason,
                    actor,
                }),
                "[ClaudeGateway] ClaudeGatewaySignedOut",
            )
            .await;
    }

    /// INVARIANT: Delete the row, only if it holds the `rejected` token when one is
    /// given. Returns the removed sign-in.
    ///
    /// A sealed token carries a random nonce, so SQL cannot compare it. The
    /// row is locked, opened and compared here, then deleted.
    async fn delete_row(
        mut tx: Transaction<'static, Postgres>,
        rejected: Option<RejectedToken<'_>>,
        probe: &CommitProbe,
    ) -> Result<Option<RemovedSignIn>, sqlx::Error> {
        let Some((issuer, access_token, refresh_token)) =
            sqlx::query_as::<_, (String, String, Option<String>)>(
                "SELECT issuer, access_token, refresh_token FROM claude_gateway_accounts
                 FOR UPDATE",
            )
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(None);
        };
        let tokens = open_tokens(&access_token, refresh_token.as_deref());
        let holds_rejected = match (rejected, &tokens) {
            (None, _) => true,
            (Some(_), Err(_)) => false,
            (Some(RejectedToken::Access(token)), Ok((access, _))) => access == token,
            (Some(RejectedToken::Refresh(token)), Ok((_, refresh))) => {
                refresh.as_deref() == Some(token)
            }
        };
        if !holds_rejected {
            return Ok(None);
        }
        sqlx::query("DELETE FROM claude_gateway_accounts")
            .execute(&mut *tx)
            .await?;
        probe.commit(tx).await?;
        let revocable = match tokens {
            Ok((access_token, refresh_token)) => Some(EndedSignIn {
                issuer: issuer.clone(),
                access_token: Some(access_token),
                refresh_token,
            }),
            Err(e) => {
                crate::log_legacy!(
                    "[ClaudeGateway] Forgot the sign-in to {issuer} without revoking it: {e}"
                );
                None
            }
        };
        Ok(Some(RemovedSignIn { issuer, revocable }))
    }

    /// INVARIANT: Store refreshed tokens for the sign-in that held `spent_refresh_token`.
    /// A sign-in that is gone, or replaced by a newer one, is `Superseded`, so a
    /// refresh racing a sign-out cannot overwrite it. A row that already holds
    /// the grant is `AlreadyStored`, so a retry after a lost commit
    /// acknowledgement succeeds. A `None` refresh token keeps the stored one.
    pub(super) async fn update_tokens(
        pool: &PgPool,
        issuer: &str,
        spent_refresh_token: &str,
        tokens: &GrantedTokens,
    ) -> Result<WriteOutcome, sqlx::Error> {
        let mut tx = begin_bounded(pool).await?;
        match Self::locked_row_state(&mut tx, issuer, spent_refresh_token, tokens).await? {
            RowState::AlreadyStored => return Ok(WriteOutcome::AlreadyStored),
            RowState::Superseded => return Ok(WriteOutcome::Superseded),
            RowState::Spent => {}
        }
        sqlx::query(
            "UPDATE claude_gateway_accounts
             SET access_token = $1,
                 token_expiry = $2,
                 refresh_token = COALESCE($3, refresh_token),
                 updated_at = NOW()",
        )
        .bind(Secret::<ClaudeGatewayAccessToken>::new(
            &*tokens.access_token,
        ))
        .bind(tokens.token_expiry)
        .bind(refresh_secret(tokens))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(WriteOutcome::Stored)
    }

    /// INVARIANT: The stored row, judged against a grant, under a locking read so a
    /// commit still in flight is waited for. Settles a write whose outcome
    /// an error or a timeout hid.
    pub(super) async fn row_state(
        pool: &PgPool,
        issuer: &str,
        spent_refresh_token: &str,
        tokens: &GrantedTokens,
    ) -> Result<RowState, sqlx::Error> {
        let mut tx = begin_bounded(pool).await?;
        Self::locked_row_state(&mut tx, issuer, spent_refresh_token, tokens).await
    }

    /// The tokens the stored sign-in holds, for leaving them out of a revocation.
    pub(super) async fn held_tokens(
        pool: &PgPool,
    ) -> Result<(Option<String>, Option<String>), sqlx::Error> {
        let stored: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT access_token, refresh_token FROM claude_gateway_accounts")
                .fetch_optional(pool)
                .await?;
        Ok(stored.map_or((None, None), |(access, refresh)| {
            (
                secret_store::open(&ClaudeGatewayAccessToken::SPEC, &access).ok(),
                open_refresh(refresh.as_deref()),
            )
        }))
    }

    async fn locked_row_state(
        tx: &mut Transaction<'static, Postgres>,
        issuer: &str,
        spent_refresh_token: &str,
        tokens: &GrantedTokens,
    ) -> Result<RowState, sqlx::Error> {
        let stored: Option<StoredGrant> = sqlx::query_as(
            "SELECT issuer, access_token, refresh_token, token_expiry
             FROM claude_gateway_accounts FOR UPDATE",
        )
        .fetch_optional(&mut **tx)
        .await?;
        Ok(stored.map_or(RowState::Superseded, |stored| {
            stored.state(issuer, spent_refresh_token, tokens)
        }))
    }
}

#[derive(sqlx::FromRow)]
struct StoredGrant {
    issuer: String,
    access_token: String,
    refresh_token: Option<String>,
    token_expiry: Option<DateTime<Utc>>,
}

impl StoredGrant {
    /// INVARIANT: Grant first: `COALESCE` keeps the spent refresh token on a non-rotating
    /// grant, so a landed write still holds it. Only every written field
    /// matching proves the grant is stored. A token that does not open is not
    /// one this engine wrote.
    fn state(&self, issuer: &str, spent_refresh_token: &str, tokens: &GrantedTokens) -> RowState {
        if self.issuer != issuer {
            return RowState::Superseded;
        }
        let access = secret_store::open(&ClaudeGatewayAccessToken::SPEC, &self.access_token).ok();
        let refresh = open_refresh(self.refresh_token.as_deref());
        let holds_grant = access.as_deref() == Some(tokens.access_token.as_str())
            && tokens
                .refresh_token
                .as_ref()
                .is_none_or(|granted| refresh.as_ref() == Some(granted))
            && self.token_expiry.map(micros) == tokens.token_expiry.map(micros);
        if holds_grant {
            RowState::AlreadyStored
        } else if refresh.as_deref() == Some(spent_refresh_token) {
            RowState::Spent
        } else {
            RowState::Superseded
        }
    }
}

/// Postgres keeps a timestamp to the microsecond.
fn micros(at: DateTime<Utc>) -> i64 {
    at.timestamp_micros()
}

fn open_refresh(sealed: Option<&str>) -> Option<String> {
    sealed.and_then(|sealed| secret_store::open(&ClaudeGatewayRefreshToken::SPEC, sealed).ok())
}

struct RemovedSignIn {
    issuer: String,
    revocable: Option<EndedSignIn>,
}

fn open_tokens(
    access_token: &str,
    refresh_token: Option<&str>,
) -> Result<(String, Option<String>), BoxError> {
    let access_token = secret_store::open(&ClaudeGatewayAccessToken::SPEC, access_token)?;
    let refresh_token = refresh_token
        .map(|sealed| secret_store::open(&ClaudeGatewayRefreshToken::SPEC, sealed))
        .transpose()?;
    Ok((access_token, refresh_token))
}

fn refresh_secret(tokens: &GrantedTokens) -> Option<Secret<ClaudeGatewayRefreshToken>> {
    tokens.refresh_token.as_deref().map(Secret::new)
}
