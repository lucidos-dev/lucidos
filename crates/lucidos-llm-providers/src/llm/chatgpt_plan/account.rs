//! INVARIANT: The workspace's Sign in with ChatGPT registration and sign-in: at most one
//! row, in `chatgpt_plan_accounts`.
//!
//! The tokens stay out of `oauth_accounts` on purpose. Every reader of that
//! table hands a token on, and nothing outside this module reads this one.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};

use super::auth_server::AuthServer;
use super::id_token::Identity;
use super::token_endpoint::{revoke, GrantedTokens};
use crate::core::secret_store::{
    self, ChatGptPlanAccessToken, ChatGptPlanIdToken, ChatGptPlanRefreshToken, Secret, SecretColumn,
};
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::MessageOrigin;
use crate::llm::renewal::{begin_bounded, CommitProbe, RowState, WriteOutcome};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub struct Registration {
    pub host_id: String,
    pub client_id: Option<String>,
    pub id_token: Option<String>,
}

impl std::fmt::Debug for Registration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registration")
            .field("host_id", &self.host_id)
            .field("client_id", &self.client_id)
            .field("id_token", &self.id_token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Clone)]
pub struct ChatGptPlanAccount {
    pub client_id: String,
    pub email: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
    pub token_expiry: Option<DateTime<Utc>>,
    pub refresh_due_at: Option<DateTime<Utc>>,
    pub signed_in_at: DateTime<Utc>,
}

impl std::fmt::Debug for ChatGptPlanAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatGptPlanAccount")
            .field("client_id", &self.client_id)
            .field("email", &self.email)
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("token_expiry", &self.token_expiry)
            .field("refresh_due_at", &self.refresh_due_at)
            .field("signed_in_at", &self.signed_in_at)
            .finish()
    }
}

impl ChatGptPlanAccount {
    pub fn refresh_due(&self, now: DateTime<Utc>) -> bool {
        self.refresh_due_at
            .or_else(|| {
                self.token_expiry
                    .map(|expiry| expiry - chrono::Duration::seconds(REFRESH_MARGIN_SECS))
            })
            .is_some_and(|due| now >= due)
    }
}

const REFRESH_MARGIN_SECS: i64 = 60;

impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for ChatGptPlanAccount {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row as _;
        Ok(Self {
            client_id: row.try_get("client_id")?,
            email: row.try_get("email")?,
            access_token: row
                .try_get::<Secret<ChatGptPlanAccessToken>, _>("access_token")?
                .into_inner(),
            refresh_token: row
                .try_get::<Secret<ChatGptPlanRefreshToken>, _>("refresh_token")?
                .into_inner(),
            token_expiry: row.try_get("token_expiry")?,
            refresh_due_at: row.try_get("refresh_due_at")?,
            signed_in_at: row.try_get("signed_in_at")?,
        })
    }
}

pub use crate::llm::provider_factory::ChatGptPlanAccountInfo;

impl From<&ChatGptPlanAccount> for ChatGptPlanAccountInfo {
    fn from(account: &ChatGptPlanAccount) -> Self {
        Self {
            email: account.email.clone(),
            signed_in_at: account.signed_in_at,
        }
    }
}

pub use crate::engine::provider_events::ChatGptPlanSignOutReason;

pub(super) struct CompletedSignIn {
    pub client_id: String,
    pub identity: Identity,
    pub id_token: String,
    pub tokens: GrantedTokens,
}

pub struct ChatGptPlanAccountStore;

const ACCOUNT_COLUMNS: &str =
    "client_id, email, access_token, refresh_token, token_expiry, refresh_due_at, signed_in_at";

impl ChatGptPlanAccountStore {
    pub async fn registration(pool: &PgPool) -> Result<Registration, BoxError> {
        sqlx::query(
            "INSERT INTO chatgpt_plan_accounts (host_id) VALUES ($1)
             ON CONFLICT (singleton) DO NOTHING",
        )
        .bind(format!("urn:uuid:{}", uuid::Uuid::new_v4()))
        .execute(pool)
        .await?;
        let (host_id, client_id, id_token): (String, Option<String>, Option<String>) =
            sqlx::query_as("SELECT host_id, client_id, id_token FROM chatgpt_plan_accounts")
                .fetch_one(pool)
                .await?;
        Ok(Registration {
            host_id,
            client_id,
            id_token: id_token
                .map(|sealed| secret_store::open(&ChatGptPlanIdToken::SPEC, &sealed))
                .transpose()?,
        })
    }

    pub async fn get(pool: &PgPool) -> Result<Option<ChatGptPlanAccount>, sqlx::Error> {
        sqlx::query_as::<_, ChatGptPlanAccount>(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM chatgpt_plan_accounts WHERE access_token IS NOT NULL"
        ))
        .fetch_optional(pool)
        .await
    }

    pub async fn is_signed_in(pool: &PgPool) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM chatgpt_plan_accounts WHERE access_token IS NOT NULL)",
        )
        .fetch_one(pool)
        .await
    }

    /// INVARIANT: Store a completed sign-in and announce it.
    ///
    /// Refused when the registration moved on since the sign-in began: another
    /// client id was stored, or the account is not the registered one.
    pub(super) async fn sign_in(
        pool: &PgPool,
        event_bus: &EventBus,
        signed_in: &CompletedSignIn,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        let refresh_token = signed_in
            .tokens
            .refresh_token
            .as_deref()
            .ok_or("OpenAI granted no refresh token")?;
        let stored = sqlx::query(
            "UPDATE chatgpt_plan_accounts SET
                 client_id = $1, issuer = $2, subject = $3, email = $4, id_token = $5,
                 access_token = $6, refresh_token = $7, token_expiry = $8,
                 refresh_due_at = $9, signed_in_at = NOW(), updated_at = NOW()
             WHERE (client_id IS NULL OR client_id = $1)
               AND (subject IS NULL OR (issuer = $2 AND subject = $3))",
        )
        .bind(&signed_in.client_id)
        .bind(&signed_in.identity.issuer)
        .bind(&signed_in.identity.subject)
        .bind(signed_in.identity.email.as_deref())
        .bind(Secret::<ChatGptPlanIdToken>::new(&*signed_in.id_token))
        .bind(Secret::<ChatGptPlanAccessToken>::new(
            &*signed_in.tokens.access_token,
        ))
        .bind(Secret::<ChatGptPlanRefreshToken>::new(refresh_token))
        .bind(signed_in.tokens.token_expiry)
        .bind(signed_in.tokens.refresh_due_at)
        .execute(pool)
        .await?;
        if stored.rows_affected() == 0 {
            return Err(
                "This workspace is registered with another ChatGPT account. Sign in \
                        with that account."
                    .into(),
            );
        }
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::ChatGptPlanSignedIn {
                    email: signed_in.identity.email.clone(),
                    actor,
                }),
                "[ChatGptPlan] ChatGptPlanSignedIn",
            )
            .await;
        Ok(())
    }

    pub async fn sign_out(
        pool: &PgPool,
        event_bus: &EventBus,
        auth: &AuthServer,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, BoxError> {
        let Some(ended) =
            Self::clear_tokens(pool.begin().await?, None, &CommitProbe::default()).await?
        else {
            return Ok(false);
        };
        Self::announce_sign_out(event_bus, ChatGptPlanSignOutReason::SignedOut, actor).await;
        ended.revoke_at(auth);
        Ok(true)
    }

    pub async fn forget_account(
        pool: &PgPool,
        event_bus: &EventBus,
        auth: &AuthServer,
        actor: Option<MessageOrigin>,
    ) -> Result<SignOutOutcome, BoxError> {
        let Some((client_id, sealed)) = Self::clear_registration(pool).await? else {
            return Ok(SignOutOutcome::default());
        };
        Self::announce_sign_out(event_bus, ChatGptPlanSignOutReason::Forgotten, actor).await;
        let signed_out = sealed.is_some();
        if let Some(sealed) = sealed {
            EndedSignIn {
                client_id,
                refresh_token: secret_store::open(&ChatGptPlanRefreshToken::SPEC, &sealed),
            }
            .revoke_at(auth);
        }
        Ok(SignOutOutcome {
            signed_out,
            account_forgotten: true,
        })
    }

    pub async fn is_registered(pool: &PgPool) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM chatgpt_plan_accounts WHERE client_id IS NOT NULL)",
        )
        .fetch_one(pool)
        .await
    }

    /// INVARIANT: Clear a sign-in whose refresh token OpenAI refused for good. A sign-in
    /// made since, with another token, is kept. The renewal announces after it
    /// frees the refresh lock. Row locks give up after 2 s. Returns whether it
    /// cleared the sign-in.
    pub(super) async fn clear_rejected(
        pool: &PgPool,
        rejected_refresh_token: &str,
        probe: &CommitProbe,
    ) -> Result<bool, sqlx::Error> {
        let cleared = Self::clear_tokens(
            begin_bounded(pool).await?,
            Some(rejected_refresh_token),
            probe,
        )
        .await?;
        Ok(cleared.is_some())
    }

    pub(super) async fn announce_rejected(event_bus: &EventBus) {
        Self::announce_sign_out(event_bus, ChatGptPlanSignOutReason::Rejected, None).await;
    }

    pub async fn rejected_last(pool: &PgPool) -> Result<bool, sqlx::Error> {
        let reason: Option<Option<String>> = sqlx::query_scalar(
            "SELECT payload->'data'->>'reason' FROM events
             WHERE aggregate = 'chatgpt_plan'
               AND event_type IN ('ChatGptPlanSignedIn', 'ChatGptPlanSignedOut')
             ORDER BY created DESC, sequence DESC
             LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;
        Ok(reason.flatten().as_deref() == Some(ChatGptPlanSignOutReason::Rejected.as_str()))
    }

    async fn announce_sign_out(
        event_bus: &EventBus,
        reason: ChatGptPlanSignOutReason,
        actor: Option<MessageOrigin>,
    ) {
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::ChatGptPlanSignedOut { reason, actor }),
                "[ChatGptPlan] ChatGptPlanSignedOut",
            )
            .await;
    }

    /// INVARIANT: Clear the tokens, only while the row holds `rejected` when one is
    /// given. Returns the ended sign-in.
    ///
    /// A sealed token carries a random nonce, so SQL cannot compare it. The
    /// row is locked, opened and compared here.
    async fn clear_tokens(
        mut tx: Transaction<'static, Postgres>,
        rejected: Option<&str>,
        probe: &CommitProbe,
    ) -> Result<Option<EndedSignIn>, sqlx::Error> {
        let Some((client_id, sealed)) = sqlx::query_as::<_, (String, String)>(
            "SELECT client_id, refresh_token FROM chatgpt_plan_accounts
             WHERE refresh_token IS NOT NULL FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        let refresh_token = secret_store::open(&ChatGptPlanRefreshToken::SPEC, &sealed);
        // INVARIANT: A token that does not open is not the one OpenAI refused: the
        // engine opened that one to present it.
        let holds_rejected = match (rejected, &refresh_token) {
            (None, _) => true,
            (Some(rejected), Ok(stored)) => stored == rejected,
            (Some(_), Err(_)) => false,
        };
        if !holds_rejected {
            return Ok(None);
        }
        sqlx::query(
            "UPDATE chatgpt_plan_accounts SET access_token = NULL, refresh_token = NULL,
                 token_expiry = NULL, refresh_due_at = NULL, signed_in_at = NULL,
                 updated_at = NOW()",
        )
        .execute(&mut *tx)
        .await?;
        probe.commit(tx).await?;
        Ok(Some(EndedSignIn {
            client_id,
            refresh_token,
        }))
    }

    async fn clear_registration(
        pool: &PgPool,
    ) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
        let mut tx = pool.begin().await?;
        let Some(forgotten) = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT client_id, refresh_token FROM chatgpt_plan_accounts
             WHERE client_id IS NOT NULL FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        sqlx::query(
            "UPDATE chatgpt_plan_accounts SET client_id = NULL, issuer = NULL, subject = NULL,
                 email = NULL, id_token = NULL, access_token = NULL, refresh_token = NULL,
                 token_expiry = NULL, refresh_due_at = NULL, signed_in_at = NULL,
                 updated_at = NOW()",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(forgotten))
    }

    /// INVARIANT: Store refreshed tokens for the sign-in that held `spent_refresh_token`,
    /// all in one write. A sign-in that is gone, or replaced by a newer one,
    /// is `Superseded`, so a refresh racing a sign-out cannot overwrite it. A
    /// row that already holds the grant is `AlreadyStored`, so a retry after a
    /// lost commit acknowledgement succeeds.
    pub(super) async fn update_tokens(
        pool: &PgPool,
        spent_refresh_token: &str,
        tokens: &GrantedTokens,
    ) -> Result<WriteOutcome, sqlx::Error> {
        let mut tx = begin_bounded(pool).await?;
        match Self::locked_row_state(&mut tx, spent_refresh_token, tokens).await? {
            RowState::AlreadyStored => return Ok(WriteOutcome::AlreadyStored),
            RowState::Superseded => return Ok(WriteOutcome::Superseded),
            RowState::Spent => {}
        }
        sqlx::query(
            "UPDATE chatgpt_plan_accounts
             SET access_token = $1,
                 refresh_token = COALESCE($2, refresh_token),
                 id_token = COALESCE($3, id_token),
                 token_expiry = $4,
                 refresh_due_at = $5,
                 updated_at = NOW()",
        )
        .bind(Secret::<ChatGptPlanAccessToken>::new(&*tokens.access_token))
        .bind(
            tokens
                .refresh_token
                .as_deref()
                .map(Secret::<ChatGptPlanRefreshToken>::new),
        )
        .bind(
            tokens
                .id_token
                .as_deref()
                .map(Secret::<ChatGptPlanIdToken>::new),
        )
        .bind(tokens.token_expiry)
        .bind(tokens.refresh_due_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(WriteOutcome::Stored)
    }

    /// INVARIANT: The stored row, judged against a grant, under a locking read so a
    /// commit still in flight is waited for. Settles a write whose outcome an
    /// error or a timeout hid.
    pub(super) async fn row_state(
        pool: &PgPool,
        spent_refresh_token: &str,
        tokens: &GrantedTokens,
    ) -> Result<RowState, sqlx::Error> {
        let mut tx = begin_bounded(pool).await?;
        Self::locked_row_state(&mut tx, spent_refresh_token, tokens).await
    }

    /// The refresh token the stored sign-in holds, for leaving it out of a
    /// revocation.
    pub(super) async fn held_refresh_token(pool: &PgPool) -> Result<Option<String>, sqlx::Error> {
        let sealed: Option<Option<String>> =
            sqlx::query_scalar("SELECT refresh_token FROM chatgpt_plan_accounts")
                .fetch_optional(pool)
                .await?;
        Ok(open_refresh(sealed.flatten().as_deref()))
    }

    async fn locked_row_state(
        tx: &mut Transaction<'static, Postgres>,
        spent_refresh_token: &str,
        tokens: &GrantedTokens,
    ) -> Result<RowState, sqlx::Error> {
        let stored: Option<StoredGrant> = sqlx::query_as(
            "SELECT access_token, refresh_token, id_token, token_expiry, refresh_due_at
             FROM chatgpt_plan_accounts FOR UPDATE",
        )
        .fetch_optional(&mut **tx)
        .await?;
        Ok(stored.map_or(RowState::Superseded, |stored| {
            stored.state(spent_refresh_token, tokens)
        }))
    }
}

#[derive(sqlx::FromRow)]
struct StoredGrant {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    token_expiry: Option<DateTime<Utc>>,
    refresh_due_at: Option<DateTime<Utc>>,
}

impl StoredGrant {
    /// INVARIANT: Grant first: `COALESCE` keeps the spent refresh token on a non-rotating
    /// grant, so a landed write still holds it. Only every written field
    /// matching proves the grant is stored. A token that does not open is not
    /// one this engine wrote.
    fn state(&self, spent_refresh_token: &str, tokens: &GrantedTokens) -> RowState {
        let open = |spec, sealed: &Option<String>| {
            sealed
                .as_deref()
                .and_then(|sealed| secret_store::open(spec, sealed).ok())
        };
        let refresh = open(&ChatGptPlanRefreshToken::SPEC, &self.refresh_token);
        let kept_or = |granted: &Option<String>, stored: Option<String>| {
            granted.is_none() || granted.as_ref() == stored.as_ref()
        };
        let micros = |at: Option<DateTime<Utc>>| at.map(|at| at.timestamp_micros());
        let holds_grant = open(&ChatGptPlanAccessToken::SPEC, &self.access_token).as_deref()
            == Some(tokens.access_token.as_str())
            && kept_or(&tokens.refresh_token, refresh.clone())
            && kept_or(
                &tokens.id_token,
                open(&ChatGptPlanIdToken::SPEC, &self.id_token),
            )
            && micros(self.token_expiry) == micros(tokens.token_expiry)
            && micros(self.refresh_due_at) == micros(tokens.refresh_due_at);
        if holds_grant {
            RowState::AlreadyStored
        } else if refresh.as_deref() == Some(spent_refresh_token) {
            RowState::Spent
        } else {
            RowState::Superseded
        }
    }
}

fn open_refresh(sealed: Option<&str>) -> Option<String> {
    sealed.and_then(|sealed| secret_store::open(&ChatGptPlanRefreshToken::SPEC, sealed).ok())
}

#[cfg(test)]
impl ChatGptPlanAccountStore {
    pub(crate) async fn seed_sign_in(pool: &PgPool, event_bus: &EventBus, access_token: &str) {
        Self::registration(pool).await.expect("mint the host id");
        let signed_in = CompletedSignIn {
            client_id: "oaiapp_test".into(),
            identity: Identity {
                issuer: "https://auth.openai.com".into(),
                subject: "user-test".into(),
                email: Some("user@example.com".into()),
            },
            id_token: "id-token".into(),
            tokens: GrantedTokens {
                access_token: access_token.into(),
                refresh_token: Some("refresh-token".into()),
                id_token: None,
                token_expiry: Some(Utc::now() + chrono::Duration::hours(1)),
                refresh_due_at: Some(Utc::now() + chrono::Duration::minutes(50)),
            },
        };
        Self::sign_in(pool, event_bus, &signed_in, None)
            .await
            .expect("store the sign-in");
    }
}

pub use crate::llm::provider_factory::SignOutOutcome;

struct EndedSignIn {
    client_id: String,
    refresh_token: Result<String, BoxError>,
}

impl EndedSignIn {
    fn revoke_at(self, auth: &AuthServer) {
        match self.refresh_token {
            Ok(token) => {
                tokio::spawn(revoke(auth.clone(), self.client_id, token));
            }
            Err(e) => crate::log_legacy!("[ChatGptPlan] Signed out without revoking: {e}"),
        }
    }
}
