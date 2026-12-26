use std::sync::Arc;

use sqlx::PgPool;

use super::account::{ChatGptPlanAccount, ChatGptPlanAccountStore};
use super::auth_server::AuthServer;
use super::token_endpoint::{post_token_form, revoke, GrantedTokens, TokenRefusal, TokenReply};
use super::ChatGptPlanTokens;
use crate::engine::event_bus::EventBus;
use crate::llm::renewal::{
    bounded_transaction, persist_with_retry, renew_detached, settle_commit, Bounded, HeldLock,
    Persisted, RefreshGuard, RenewalBudget,
};

pub use crate::llm::renewal::RefreshLock;

const SIGN_IN_LOCATION: &str = providers_settings!();

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct StoredChatGptPlanTokens {
    pool: PgPool,
    event_bus: EventBus,
    auth: AuthServer,
    /// INVARIANT: Serialises refreshes. OpenAI rotates the refresh token and refuses a
    /// spent one as `refresh_token_reused`, which ends the sign-in. A provider
    /// rebuild makes a new source while turns on the old one still run, so
    /// every source shares this one.
    refresh_lock: Arc<RefreshLock>,
    budget: RenewalBudget,
}

impl StoredChatGptPlanTokens {
    pub fn new(
        pool: PgPool,
        event_bus: EventBus,
        auth: AuthServer,
        refresh_lock: Arc<RefreshLock>,
    ) -> Self {
        Self {
            pool,
            event_bus,
            auth,
            refresh_lock,
            budget: RenewalBudget::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_budget(mut self, budget: RenewalBudget) -> Self {
        self.budget = budget;
        self
    }

    async fn account(&self) -> Result<ChatGptPlanAccount, BoxError> {
        ChatGptPlanAccountStore::get(&self.pool)
            .await
            .map_err(|e| format!("Could not read the ChatGPT sign-in: {e}"))?
            .ok_or_else(not_signed_in)
    }

    /// INVARIANT: Hand the send to [`Renewal::run`], which owns the lock and the outcome
    /// whether or not this caller is still waiting.
    async fn refresh(
        &self,
        account: ChatGptPlanAccount,
        guard: RefreshGuard,
    ) -> Result<String, BoxError> {
        let renewal = Renewal {
            pool: self.pool.clone(),
            event_bus: self.event_bus.clone(),
            auth: self.auth.clone(),
            account,
            budget: self.budget,
        };
        renew_detached(guard, move |held| renewal.run(held)).await
    }
}

/// One renewal from the send on: a self-contained task, so the caller can go.
struct Renewal {
    pool: PgPool,
    event_bus: EventBus,
    auth: AuthServer,
    account: ChatGptPlanAccount,
    budget: RenewalBudget,
}

impl Renewal {
    /// INVARIANT: Spend the refresh token once, then store, revoke or forget.
    async fn run(self, held: HeldLock) -> Result<String, BoxError> {
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", self.account.client_id.as_str()),
            ("refresh_token", self.account.refresh_token.as_str()),
        ];
        match post_token_form(&self.auth, &form).await {
            Ok(TokenReply::Granted(tokens)) => self.store(tokens).await,
            Ok(TokenReply::Refused(refusal)) => self.refused(refusal, held).await,
            Err(e) => {
                Err(format!("Could not renew the ChatGPT sign-in: {e}. Try again shortly.").into())
            }
        }
    }

    async fn store(self, tokens: GrantedTokens) -> Result<String, BoxError> {
        let (pool, spent) = (&self.pool, self.account.refresh_token.as_str());
        let persisted = persist_with_retry(
            self.budget,
            || ChatGptPlanAccountStore::update_tokens(pool, spent, &tokens),
            || ChatGptPlanAccountStore::row_state(pool, spent, &tokens),
        )
        .await;
        let failure = match persisted {
            Persisted::Stored => {
                crate::log_legacy!("[ChatGptPlan] Refreshed the token");
                return Ok(tokens.access_token);
            }
            Persisted::Unkept { failure } => {
                self.revoke_unkept(tokens.refresh_token).await;
                let Some(failure) = failure else {
                    return Err(not_signed_in());
                };
                failure
            }
            Persisted::Unknown { failure } => {
                crate::log_legacy!(
                    "[ChatGptPlan] The renewed sign-in may or may not be stored, so it is not \
                     revoked: {failure}"
                );
                failure
            }
        };
        Err(format!("Could not store the renewed ChatGPT sign-in: {failure}").into())
    }

    /// INVARIANT: A sign-out or another sign-in won, or the write failed. The rotated
    /// grant must not stay live at OpenAI, unless the stored sign-in holds it.
    /// Unsure what it holds, revoke nothing. The read runs under the refresh lock,
    /// so it gets the check budget.
    async fn revoke_unkept(&self, rotated: Option<String>) {
        let held = tokio::time::timeout(
            self.budget.check,
            ChatGptPlanAccountStore::held_refresh_token(&self.pool),
        )
        .await
        .map_or_else(
            |_| Err("the read did not finish in time".to_string()),
            |read| read.map_err(|e| e.to_string()),
        );
        match held {
            Ok(held) => {
                if let Some(rotated) = crate::llm::renewal::unheld(rotated, &[held.as_deref()]) {
                    tokio::spawn(revoke(
                        self.auth.clone(),
                        self.account.client_id.clone(),
                        rotated,
                    ));
                }
            }
            Err(e) => crate::log_legacy!(
                "[ChatGptPlan] Could not read the sign-in, so the unkept renewal is not \
                 revoked: {e}"
            ),
        }
    }

    async fn refused(self, refusal: TokenRefusal, held: HeldLock) -> Result<String, BoxError> {
        crate::log_legacy!("[ChatGptPlan] OpenAI refused the token refresh: {refusal}");
        if !refusal.ends_sign_in() {
            return Err(format!(
                "OpenAI refused to renew the ChatGPT sign-in ({refusal}). Try again, or sign in \
                 again in {SIGN_IN_LOCATION}."
            )
            .into());
        }
        let (pool, spent) = (&self.pool, self.account.refresh_token.as_str());
        let cleared = bounded_transaction(self.budget.write, |probe| async move {
            ChatGptPlanAccountStore::clear_rejected(pool, spent, &probe).await
        })
        .await;
        if self.settle_clearing(cleared).await {
            // INVARIANT: The clearing committed. Free the lock before announcing it, so a
            // stalled event write cannot hold up the next renewal.
            held.release();
            ChatGptPlanAccountStore::announce_rejected(&self.event_bus).await;
        }
        Err(sign_in_again())
    }

    /// INVARIANT: Whether this renewal cleared the refused sign-in, so it is announced
    /// once. A failure before `COMMIT` cleared nothing. One at or after it is
    /// settled by asking whether that transaction committed: tokens a concurrent
    /// sign-out cleared are not this renewal's. An unsure answer announces nothing.
    async fn settle_clearing(&self, cleared: Bounded<bool>) -> bool {
        let failure = match cleared {
            Bounded::Done(cleared) => return cleared,
            Bounded::Unchanged(failure) => failure,
            Bounded::Ambiguous(failure, id) => {
                if settle_commit(&self.pool, id, self.budget.check).await == Some(true) {
                    return true;
                }
                failure
            }
        };
        crate::log_legacy!("[ChatGptPlan] Could not clear the refused sign-in: {failure}");
        false
    }
}

#[async_trait::async_trait]
impl ChatGptPlanTokens for StoredChatGptPlanTokens {
    async fn access_token(&self) -> Result<String, BoxError> {
        let account = self.account().await?;
        if !account.refresh_due(chrono::Utc::now()) {
            return Ok(account.access_token);
        }
        let refreshing = self.refresh_lock.clone().lock_owned().await;
        // INVARIANT: Another turn may have refreshed while this one waited.
        let account = self.account().await?;
        if !account.refresh_due(chrono::Utc::now()) {
            return Ok(account.access_token);
        }
        self.refresh(account, refreshing).await
    }

    async fn after_rejection(&self, rejected: &str) -> Result<String, BoxError> {
        let refreshing = self.refresh_lock.clone().lock_owned().await;
        let account = self.account().await?;
        // INVARIANT: Another turn may have renewed it while this one waited.
        if account.access_token != rejected {
            return Ok(account.access_token);
        }
        self.refresh(account, refreshing).await
    }
}

fn not_signed_in() -> BoxError {
    format!("Lucidos is not signed in with ChatGPT. Sign in in {SIGN_IN_LOCATION}.").into()
}

fn sign_in_again() -> BoxError {
    format!("The ChatGPT sign-in has ended. Sign in with ChatGPT again in {SIGN_IN_LOCATION}.")
        .into()
}

#[cfg(test)]
#[path = "tokens_tests.rs"]
mod tests;
