use std::collections::HashMap;
use std::sync::Arc;

use sqlx::PgPool;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::time::Instant;

use super::account::{ClaudeGatewayAccount, ClaudeGatewayAccountStore, RejectedToken};
use super::discovery::{DiscoveryAttempts, DiscoveryTransport, DiscoveryUnreachable};
use super::gateway_managed_settings::{self, GatewayManagedSettings};
use super::revocation::{self, EndedSignIn};
use super::token_endpoint::{post_token_form, OAuthRefusal, TokenReply};
use super::{GatewayAccess, GatewayOrigin, GrantedTokens, SIGN_IN_LOCATION};
use crate::engine::event_bus::EventBus;
use crate::engine::model_reachability::GATEWAY_UNREACHABLE_ADVICE;
use crate::llm::renewal::{
    bounded_transaction, persist_with_retry, renew_detached, settle_commit, Bounded, HeldLock,
    Persisted, RenewalBudget,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const REFRESH_MARGIN_SECS: i64 = 60;

pub struct StoredGatewayAccess {
    pool: PgPool,
    event_bus: EventBus,
    origin: GatewayOrigin,
    discovery: DiscoveryTransport,
    /// INVARIANT: Serialises refreshes. A gateway may rotate the refresh token, so two
    /// turns refreshing at once would leave one holding a spent token. Every
    /// source the engine builds shares one, since a provider rebuild makes a
    /// new source while turns on the old one still run.
    refresh_lock: Arc<RefreshLock>,
    budget: RenewalBudget,
}

type Exhaustions = HashMap<String, (Instant, DiscoveryUnreachable)>;

/// The refresh lock as a renewal holds it, from the wait through the detached task.
type RefreshGuard = OwnedMutexGuard<Exhaustions>;

/// INVARIANT: Serialises refreshes and remembers each origin's latest discovery
/// exhaustion for the callers queued behind it. Shared through an `Arc`, so a
/// renewal can move its guard into the task that outlives its caller.
#[derive(Default)]
pub struct RefreshLock(Arc<Mutex<Exhaustions>>);

impl RefreshLock {
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub async fn discovery_exhaustion(&self, origin: &GatewayOrigin) -> Option<String> {
        self.0
            .lock()
            .await
            .get(origin.as_str())
            .map(|(_, failure)| failure.to_string())
    }
}

impl StoredGatewayAccess {
    pub fn new(
        pool: PgPool,
        event_bus: EventBus,
        origin: GatewayOrigin,
        refresh_lock: Arc<RefreshLock>,
    ) -> Self {
        Self {
            pool,
            event_bus,
            origin,
            refresh_lock,
            discovery: DiscoveryTransport::default(),
            budget: RenewalBudget::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_budget(mut self, budget: RenewalBudget) -> Self {
        self.budget = budget;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_discovery_resolver(
        mut self,
        resolver: Arc<super::mock_gateway::ScriptedResolver>,
        clock: Arc<super::mock_gateway::ManualClock>,
    ) -> Self {
        self.discovery = DiscoveryTransport::with_clock(resolver.client(), clock);
        self
    }

    async fn wait_for_refresh(&self) -> (Instant, RefreshGuard) {
        let wait_started = self.discovery.now();
        let lock = self.refresh_lock.0.clone();
        if let Ok(mut recent) = lock.clone().try_lock_owned() {
            // INVARIANT: No one is queued when try_lock succeeds. Previous failures are spent.
            recent.clear();
            return (wait_started, recent);
        }
        (wait_started, lock.lock_owned().await)
    }

    async fn account_for_origin(&self) -> Result<ClaudeGatewayAccount, BoxError> {
        let account = ClaudeGatewayAccountStore::get(&self.pool)
            .await
            .map_err(|e| format!("Could not read the Claude gateway sign-in: {e}"))?
            .ok_or_else(not_signed_in)?;
        if account.issuer != self.origin.as_str() {
            return Err(format!(
                "Lucidos is signed in to the Claude gateway at {}, not the one configured at {}. \
                 Sign in again in {SIGN_IN_LOCATION}.",
                account.issuer, self.origin
            )
            .into());
        }
        Ok(account)
    }

    /// INVARIANT: Everything before the handoff runs here and is cancellable: it spends
    /// nothing. From the handoff on, [`Renewal::run`] owns the lock and the
    /// outcome, whether or not this caller is still waiting.
    async fn refresh(
        &self,
        account: ClaudeGatewayAccount,
        wait_started: Instant,
        mut recent: RefreshGuard,
    ) -> Result<String, BoxError> {
        let Some(refresh_token) = account.refresh_token.clone() else {
            return Err(sign_in_again());
        };
        if let Some((ended, failure)) = recent.get(self.origin.as_str()) {
            if wait_started < *ended {
                return Err(unreachable_gateway(failure));
            }
        }
        let endpoints = match self
            .discovery
            .discover(&self.origin, DiscoveryAttempts::WithinRecoveryWindow)
            .await
        {
            Ok(endpoints) => endpoints,
            Err(error) => {
                let report = unreachable_gateway(&*error);
                if let Ok(failure) = error.downcast::<DiscoveryUnreachable>() {
                    recent.insert(failure.origin.to_string(), (self.discovery.now(), *failure));
                    crate::log_legacy!("[ClaudeGateway] {report}");
                }
                return Err(report);
            }
        };
        let renewal = Renewal {
            pool: self.pool.clone(),
            event_bus: self.event_bus.clone(),
            origin: self.origin.clone(),
            account,
            refresh_token,
            token_url: endpoints.token,
            budget: self.budget,
        };
        renew_detached(recent, move |held| renewal.run(held)).await
    }

    async fn forget(&self, rejected: RejectedToken<'_>) {
        if let Err(e) =
            ClaudeGatewayAccountStore::forget_rejected(&self.pool, &self.event_bus, rejected).await
        {
            crate::log_legacy!(
                "[ClaudeGateway] Could not forget the rejected sign-in: {}",
                e
            );
        }
    }
}

/// One renewal from the send on: a self-contained task, so the caller can go.
struct Renewal {
    pool: PgPool,
    event_bus: EventBus,
    origin: GatewayOrigin,
    /// INVARIANT: Already checked against `origin` by `account_for_origin`.
    account: ClaudeGatewayAccount,
    refresh_token: String,
    token_url: String,
    budget: RenewalBudget,
}

impl Renewal {
    /// INVARIANT: Spend the refresh token once, then store, revoke or forget.
    async fn run(self, held: HeldLock<RefreshGuard>) -> Result<String, BoxError> {
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", self.refresh_token.as_str()),
        ];
        match post_token_form(&self.token_url, &form).await {
            Ok(TokenReply::Granted(tokens)) => self.store(tokens).await,
            Ok(TokenReply::Refused(refusal)) => self.refused(refusal, held).await,
            Err(e) => Err(unreachable_gateway(&*e)),
        }
    }

    async fn store(self, tokens: GrantedTokens) -> Result<String, BoxError> {
        let (pool, issuer, spent) = (&self.pool, &self.account.issuer, &self.refresh_token);
        let persisted = persist_with_retry(
            self.budget,
            || ClaudeGatewayAccountStore::update_tokens(pool, issuer, spent, &tokens),
            || ClaudeGatewayAccountStore::row_state(pool, issuer, spent, &tokens),
        )
        .await;
        let failure = match persisted {
            Persisted::Stored => {
                crate::log_legacy!("[ClaudeGateway] Refreshed the token for {}", issuer);
                let bearer = tokens.access_token.clone();
                let Self {
                    pool,
                    event_bus,
                    account,
                    ..
                } = self;
                tokio::spawn(async move {
                    gateway_managed_settings::refresh(&pool, &event_bus, &account, &bearer).await;
                });
                return Ok(tokens.access_token);
            }
            Persisted::Unkept { failure } => {
                self.revoke_unkept(&tokens).await;
                let Some(failure) = failure else {
                    return Err(not_signed_in());
                };
                failure
            }
            Persisted::Unknown { failure } => {
                crate::log_legacy!(
                    "[ClaudeGateway] The renewed sign-in for {issuer} may or may not be stored, \
                     so it is not revoked: {failure}"
                );
                failure
            }
        };
        Err(format!("Could not store the renewed Claude gateway sign-in: {failure}").into())
    }

    /// INVARIANT: Revoke what the gateway granted, except a token the stored sign-in
    /// still holds. Unsure what it holds, revoke nothing. The read runs under the
    /// refresh lock, so it gets the check budget.
    async fn revoke_unkept(&self, tokens: &GrantedTokens) {
        let held = tokio::time::timeout(
            self.budget.check,
            ClaudeGatewayAccountStore::held_tokens(&self.pool),
        )
        .await
        .map_or_else(
            |_| Err("the read did not finish in time".to_string()),
            |read| read.map_err(|e| e.to_string()),
        );
        match held {
            Ok((access, refresh)) => {
                let ended = EndedSignIn::unkept(&self.origin, tokens)
                    .unheld(&[access.as_deref(), refresh.as_deref()]);
                tokio::spawn(revocation::revoke(ended));
            }
            Err(e) => crate::log_legacy!(
                "[ClaudeGateway] Could not read the sign-in, so the unkept renewal is not \
                 revoked: {e}"
            ),
        }
    }

    async fn refused(
        self,
        refusal: OAuthRefusal,
        held: HeldLock<RefreshGuard>,
    ) -> Result<String, BoxError> {
        let issuer = &self.account.issuer;
        crate::log_legacy!(
            "[ClaudeGateway] {} refused the token refresh: {}",
            issuer,
            refusal
        );
        if refusal.error != "invalid_grant" {
            return Err(format!(
                "The Claude gateway refused to renew the sign-in ({refusal}). Sign in again in \
                 {SIGN_IN_LOCATION}."
            )
            .into());
        }
        let (pool, spent) = (&self.pool, self.refresh_token.as_str());
        let removed = bounded_transaction(self.budget.write, |probe| async move {
            ClaudeGatewayAccountStore::remove_rejected(pool, RejectedToken::Refresh(spent), &probe)
                .await
        })
        .await;
        if let Some(issuer) = self.settle_removal(removed).await {
            // INVARIANT: The removal committed. Free the lock before announcing it, so a
            // stalled event write cannot hold up the next renewal.
            held.release();
            ClaudeGatewayAccountStore::announce_rejected(&self.event_bus, &issuer).await;
        }
        Err(sign_in_again())
    }

    /// INVARIANT: The issuer of a rejected sign-in this renewal removed, so it is
    /// announced once. A failure before `COMMIT` removed nothing. One at or
    /// after it is settled by asking whether that transaction committed: a row a
    /// concurrent sign-out removed is not this renewal's. An unsure answer
    /// announces nothing.
    async fn settle_removal(&self, removed: Bounded<Option<String>>) -> Option<String> {
        let failure = match removed {
            Bounded::Done(issuer) => return issuer,
            Bounded::Unchanged(failure) => failure,
            Bounded::Ambiguous(failure, id) => {
                if settle_commit(&self.pool, id, self.budget.check).await == Some(true) {
                    return Some(self.account.issuer.clone());
                }
                failure
            }
        };
        crate::log_legacy!(
            "[ClaudeGateway] Could not forget the rejected sign-in: {}",
            failure
        );
        None
    }
}

#[async_trait::async_trait]
impl GatewayAccess for StoredGatewayAccess {
    async fn bearer(&self) -> Result<String, BoxError> {
        let account = self.account_for_origin().await?;
        if !expiring(&account) {
            return Ok(account.access_token);
        }
        let (wait_started, recent) = self.wait_for_refresh().await;
        // INVARIANT: Another turn may have refreshed while this one waited.
        let account = self.account_for_origin().await?;
        if !expiring(&account) {
            return Ok(account.access_token);
        }
        self.refresh(account, wait_started, recent).await
    }

    async fn managed_settings(&self) -> Result<Option<GatewayManagedSettings>, BoxError> {
        Ok(self.account_for_origin().await?.managed_settings())
    }

    async fn renew_rejected(&self, rejected: &str) -> Result<String, BoxError> {
        let (wait_started, recent) = self.wait_for_refresh().await;
        let account = self.account_for_origin().await?;
        // INVARIANT: Another turn may have renewed it while this one waited.
        if account.access_token != rejected {
            return Ok(account.access_token);
        }
        if account.refresh_token.is_none() {
            self.forget(RejectedToken::Access(rejected)).await;
            return Err(sign_in_again());
        }
        self.refresh(account, wait_started, recent).await
    }
}

fn expiring(account: &ClaudeGatewayAccount) -> bool {
    account.token_expiry.is_some_and(|expiry| {
        expiry < chrono::Utc::now() + chrono::Duration::seconds(REFRESH_MARGIN_SECS)
    })
}

fn not_signed_in() -> BoxError {
    format!("Lucidos is not signed in to the Claude gateway. Sign in in {SIGN_IN_LOCATION}.").into()
}

fn sign_in_again() -> BoxError {
    format!("The Claude gateway sign-in has expired. Sign in to the Claude gateway again in {SIGN_IN_LOCATION}.").into()
}

fn unreachable_gateway(e: &(dyn std::error::Error + Send + Sync + 'static)) -> BoxError {
    let advice = if e.is::<DiscoveryUnreachable>() {
        GATEWAY_UNREACHABLE_ADVICE
    } else {
        "check that you are connected to it"
    };
    format!(
        "Could not renew the Claude gateway sign-in: {e}. If the gateway is on a private \
         network, {advice}."
    )
    .into()
}

#[cfg(test)]
#[path = "tokens_tests.rs"]
mod tests;
