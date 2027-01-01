use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::MessageOrigin;
use crate::llm::github_copilot::{
    device_flow, exchange_copilot_token, normalize_enterprise_domain, CopilotAccountReplacement,
    CopilotTokenError, DeviceAuthorization, GitHubCopilotAccountInfo, GitHubCopilotAccountStore,
    GitHubCopilotTokenCache, GitHubDeviceEndpoints, PollOutcome, SavedCopilotHost,
};

pub use super::provider_host::{GitHubCopilotSignInState as SignInState, GitHubCopilotStatus};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const SLOW_DOWN_STEP_SECS: u64 = 5;

/// INVARIANT: The engine's one GitHub Copilot device sign-in slot. Each start
/// bumps `generation`, so a superseded flow can never overwrite the state or
/// commit credentials for a flow that replaced it.
///
/// `store` serializes account changes and installation of a new flow. `poll_lock`
/// serializes concurrent `device/poll` requests so two callers never race on
/// seat verification or token persistence.
#[derive(Clone, Default)]
pub struct GitHubCopilotSignIn {
    inner: Arc<Mutex<Slot>>,
    poll_lock: Arc<tokio::sync::Mutex<()>>,
    store: Arc<tokio::sync::Mutex<()>>,
}

struct PendingFlow {
    enterprise_domain: Option<String>,
    endpoints: GitHubDeviceEndpoints,
    authorization: DeviceAuthorization,
    expires_at: DateTime<Utc>,
    interval_secs: u64,
    actor: Option<MessageOrigin>,
}

struct Slot {
    state: SignInState,
    pending: Option<PendingFlow>,
    generation: u64,
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            state: SignInState::Idle,
            pending: None,
            generation: 0,
        }
    }
}

impl GitHubCopilotSignIn {
    pub fn state(&self) -> SignInState {
        self.lock().state.clone()
    }

    pub async fn status(&self, pool: &PgPool) -> Result<GitHubCopilotStatus, BoxError> {
        let account = GitHubCopilotAccountStore::load(pool)
            .await?
            .as_ref()
            .map(GitHubCopilotAccountInfo::from);
        let unusable_account = match SavedCopilotHost::read(pool).await? {
            SavedCopilotHost::Unusable { reason } => Some(reason),
            SavedCopilotHost::SignedOut | SavedCopilotHost::GitHub { .. } => None,
        };
        Ok(GitHubCopilotStatus {
            account,
            unusable_account,
            sign_in: self.state(),
        })
    }

    pub async fn start(
        &self,
        event_bus: &EventBus,
        raw_domain: Option<&str>,
        actor: Option<MessageOrigin>,
    ) -> Result<SignInState, BoxError> {
        let enterprise_domain = normalize_enterprise_domain(raw_domain)?;
        let endpoints = GitHubDeviceEndpoints::for_domain(enterprise_domain.as_deref());
        self.start_with_endpoints(event_bus, enterprise_domain, endpoints, actor)
            .await
    }

    pub async fn start_with_endpoints(
        &self,
        event_bus: &EventBus,
        enterprise_domain: Option<String>,
        endpoints: GitHubDeviceEndpoints,
        actor: Option<MessageOrigin>,
    ) -> Result<SignInState, BoxError> {
        let begun = self.lock().generation;
        let authorization = device_flow::start(&endpoints).await?;
        let expires_at =
            Utc::now() + chrono::Duration::from_std(authorization.expires_in).unwrap_or_default();
        let interval_secs = authorization.interval.as_secs().max(1);
        let pending_state = SignInState::Pending {
            enterprise_domain: enterprise_domain.clone(),
            user_code: authorization.user_code.clone(),
            verification_uri: authorization.verification_uri.clone(),
            expires_at,
            interval_secs,
        };

        {
            let _store = self.store.lock().await;
            let mut slot = self.lock();
            if slot.generation != begun {
                return Err(
                    "A sign-out or another sign-in replaced this GitHub Copilot sign-in before it began."
                        .into(),
                );
            }
            slot.generation += 1;
            slot.state = pending_state.clone();
            slot.pending = Some(PendingFlow {
                enterprise_domain: enterprise_domain.clone(),
                endpoints,
                authorization,
                expires_at,
                interval_secs,
                actor: actor.clone(),
            });
        }

        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::GitHubCopilotSignInStarted {
                    enterprise_domain,
                    actor,
                }),
                "[GitHubCopilot] GitHubCopilotSignInStarted",
            )
            .await;

        Ok(pending_state)
    }

    pub async fn poll(
        &self,
        pool: &PgPool,
        event_bus: &EventBus,
        token_cache: &GitHubCopilotTokenCache,
        poll_actor: Option<MessageOrigin>,
    ) -> Result<GitHubCopilotStatus, BoxError> {
        let poll_guard = self.poll_lock.clone().lock_owned().await;

        let snapshot = {
            let slot = self.lock();
            slot.pending.as_ref().map(|pending| {
                (
                    slot.generation,
                    pending.enterprise_domain.clone(),
                    pending.endpoints.clone(),
                    pending.authorization.device_code().to_string(),
                    pending.expires_at,
                    pending.interval_secs,
                    poll_actor.or_else(|| pending.actor.clone()),
                )
            })
        };

        let Some((
            generation,
            enterprise_domain,
            endpoints,
            device_code,
            expires_at,
            interval_secs,
            actor,
        )) = snapshot
        else {
            return self.status(pool).await;
        };

        if Utc::now() >= expires_at {
            self.fail(
                generation,
                event_bus,
                enterprise_domain,
                "GitHub sign-in code expired before approval.".to_string(),
                actor,
            )
            .await;
            return self.status(pool).await;
        }

        match device_flow::poll_once(&endpoints, &device_code).await {
            Ok(PollOutcome::Pending) => {}
            Ok(PollOutcome::SlowDown { interval }) => {
                let next_secs = interval
                    .map(|d| d.as_secs().max(1))
                    .unwrap_or(interval_secs + SLOW_DOWN_STEP_SECS);
                let mut slot = self.lock();
                if slot.generation == generation {
                    if let Some(pending) = slot.pending.as_mut() {
                        pending.interval_secs = next_secs;
                    }
                    if let SignInState::Pending {
                        interval_secs: ref mut state_secs,
                        ..
                    } = slot.state
                    {
                        *state_secs = next_secs;
                    }
                }
            }
            Ok(PollOutcome::Expired) => {
                self.fail(
                    generation,
                    event_bus,
                    enterprise_domain,
                    "GitHub sign-in code expired before approval.".to_string(),
                    actor,
                )
                .await;
            }
            Ok(PollOutcome::AccessDenied) => {
                self.fail(
                    generation,
                    event_bus,
                    enterprise_domain,
                    "GitHub sign-in was canceled.".to_string(),
                    actor,
                )
                .await;
            }
            Err(e) => {
                self.fail(
                    generation,
                    event_bus,
                    enterprise_domain,
                    e.to_string(),
                    actor,
                )
                .await;
            }
            Ok(PollOutcome::Authorized { access_token }) => {
                let client = reqwest::Client::builder()
                    .use_rustls_tls()
                    .timeout(Duration::from_secs(30))
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new());
                match exchange_copilot_token(
                    &client,
                    &endpoints.copilot_token_url,
                    &access_token,
                    enterprise_domain.as_deref(),
                )
                .await
                {
                    Ok(session_token) => {
                        let github_login =
                            device_flow::fetch_github_login(&endpoints, &access_token).await;
                        let store = self.store.clone().lock_owned().await;
                        if self.lock().generation != generation {
                            return self.status(pool).await;
                        }
                        let sign_in = self.clone();
                        let pool = pool.clone();
                        let event_bus = event_bus.clone();
                        let token_cache = token_cache.clone();
                        // Hold both guards until the account, cache and slot agree,
                        // even if the poll request ends during the write.
                        tokio::spawn(async move {
                            let _poll_guard = poll_guard;
                            let _store = store;
                            token_cache
                                .replace_account(
                                    &pool,
                                    &event_bus,
                                    CopilotAccountReplacement {
                                        enterprise_domain,
                                        github_login,
                                        oauth_token: access_token,
                                        session_token,
                                        actor,
                                    },
                                    || {
                                        let mut slot = sign_in.lock();
                                        slot.pending = None;
                                        slot.state = SignInState::Idle;
                                    },
                                )
                                .await?;
                            Ok::<_, BoxError>(())
                        })
                        .await??;
                    }
                    Err(CopilotTokenError::NoCopilotSeat(detail)) => {
                        let github_login =
                            device_flow::fetch_github_login(&endpoints, &access_token).await;
                        let account = github_login
                            .as_deref()
                            .map(|login| format!("GitHub account @{login}"))
                            .unwrap_or_else(|| "This GitHub account".to_string());
                        let message = if detail.trim().is_empty() {
                            format!("{account} has no active Copilot subscription.")
                        } else {
                            format!("{account} could not obtain a Copilot token: {detail}")
                        };
                        self.fail(generation, event_bus, enterprise_domain, message, actor)
                            .await;
                    }
                    Err(err) => {
                        self.fail(
                            generation,
                            event_bus,
                            enterprise_domain,
                            err.to_string(),
                            actor,
                        )
                        .await;
                    }
                }
            }
        }

        self.status(pool).await
    }

    pub async fn sign_out(
        &self,
        pool: &PgPool,
        event_bus: &EventBus,
        token_cache: &GitHubCopilotTokenCache,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, BoxError> {
        let store = self.store.clone().lock_owned().await;
        let stopped = {
            let mut slot = self.lock();
            slot.pending = None;
            slot.generation += 1;
            std::mem::replace(&mut slot.state, SignInState::Idle)
        };
        let pool = pool.clone();
        let event_bus = event_bus.clone();
        let token_cache = token_cache.clone();
        // Keep both fences in place if the request ends while Postgres runs the delete.
        tokio::spawn(async move {
            let _store = store;
            if matches!(stopped, SignInState::Pending { .. }) {
                event_bus
                    .emit_or_log(
                        BusEvent::System(SystemEvent::GitHubCopilotSignInCanceled {
                            actor: actor.clone(),
                        }),
                        "[GitHubCopilot] GitHubCopilotSignInCanceled",
                    )
                    .await;
            }
            let removed = token_cache.delete_account(&pool, &event_bus, actor).await?;
            Ok(removed)
        })
        .await?
    }

    async fn fail(
        &self,
        generation: u64,
        event_bus: &EventBus,
        enterprise_domain: Option<String>,
        error: String,
        actor: Option<MessageOrigin>,
    ) {
        let emitted = {
            let mut slot = self.lock();
            if slot.generation != generation {
                return;
            }
            slot.pending = None;
            slot.state = SignInState::Failed {
                enterprise_domain,
                error: error.clone(),
            };
            true
        };
        if emitted {
            event_bus
                .emit_or_log(
                    BusEvent::System(SystemEvent::GitHubCopilotSignInFailed { error, actor }),
                    "[GitHubCopilot] GitHubCopilotSignInFailed",
                )
                .await;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "github_copilot_sign_in_tests.rs"]
mod tests;
