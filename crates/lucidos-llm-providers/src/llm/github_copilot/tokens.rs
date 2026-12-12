use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde::Deserialize;
use sqlx::PgPool;
use tokio::sync::{Mutex, RwLock};

use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::provider_events::GitHubCopilotSignOutReason;
use crate::engine::thread_events::MessageOrigin;

use super::super::device_flow::GitHubDeviceEndpoints;
use super::super::{copilot_headers, CopilotSessionAccess, CopilotSessionToken, CopilotTokenError};
use super::GitHubCopilotAccountStore;

const REFRESH_LEAD_TIME_SECS: i64 = 120;
const DEFAULT_COPILOT_API_BASE_URL: &str = "https://api.individual.githubcopilot.com";

fn token_is_fresh(token: &CopilotSessionToken, now: DateTime<Utc>) -> bool {
    token.expires_at - now > chrono::Duration::seconds(REFRESH_LEAD_TIME_SECS)
}

#[derive(Deserialize)]
struct CopilotTokenResponse {
    token: String,
    expires_at: i64,
}

/// INVARIANT: Parse `proxy-ep=...` from the Copilot session token and rewrite
/// leading `proxy.` to `api.` so individual, business, enterprise, and GHE
/// seats hit their tenant inference host.
pub fn derive_api_base_url(copilot_token: &str, enterprise_domain: Option<&str>) -> String {
    for part in copilot_token.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        if key.trim() == "proxy-ep" {
            let trimmed = value.trim();
            let host = trimmed
                .strip_prefix("https://")
                .or_else(|| trimmed.strip_prefix("http://"))
                .unwrap_or(trimmed)
                .trim_end_matches('/');
            if !host.is_empty() {
                let api_host = host
                    .strip_prefix("proxy.")
                    .map_or_else(|| host.to_string(), |rest| format!("api.{rest}"));
                return format!("https://{api_host}");
            }
        }
    }
    if let Some(domain) = enterprise_domain.filter(|d| !d.is_empty()) {
        format!("https://copilot-api.{domain}")
    } else {
        DEFAULT_COPILOT_API_BASE_URL.to_string()
    }
}

pub async fn exchange_copilot_token(
    client: &reqwest::Client,
    token_exchange_url: &str,
    oauth_token: &str,
    enterprise_domain: Option<&str>,
) -> Result<CopilotSessionToken, CopilotTokenError> {
    let mut req = client
        .get(token_exchange_url)
        .header("Authorization", format!("Bearer {oauth_token}"))
        .header("Accept", "application/json");
    for (name, value) in copilot_headers() {
        req = req.header(name, value);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| CopilotTokenError::Transport(e.to_string()))?;
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let body = resp.text().await.unwrap_or_default();
        return Err(CopilotTokenError::Unauthorized(body));
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::NOT_FOUND {
        let body = resp.text().await.unwrap_or_default();
        return Err(CopilotTokenError::NoCopilotSeat(body));
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(CopilotTokenError::Transport(format!("{status}: {body}")));
    }
    let parsed: CopilotTokenResponse = resp
        .json()
        .await
        .map_err(|e| CopilotTokenError::Transport(format!("malformed token response: {e}")))?;
    if parsed.token.is_empty() {
        return Err(CopilotTokenError::Transport(
            "empty Copilot session token".to_string(),
        ));
    }
    let expires_at = Utc
        .timestamp_opt(parsed.expires_at, 0)
        .single()
        .ok_or_else(|| {
            CopilotTokenError::Transport(format!("invalid expires_at: {}", parsed.expires_at))
        })?;
    let api_base_url = derive_api_base_url(&parsed.token, enterprise_domain);
    Ok(CopilotSessionToken {
        token: parsed.token,
        api_base_url,
        expires_at,
    })
}

/// INVARIANT: One single-flight token cache per workspace serializes
/// `copilot_internal/v2/token` refreshes and keeps the short-lived session token
/// in memory only.
#[derive(Clone)]
pub struct GitHubCopilotTokenCache {
    state: Arc<RwLock<CacheState>>,
    refresh_lock: Arc<Mutex<()>>,
    client: reqwest::Client,
    token_exchange_url_override: Option<String>,
    api_base_url_override: Option<String>,
}

#[derive(Default)]
struct CacheState {
    token: Option<CopilotSessionToken>,
    account_generation: u64,
}

pub(crate) struct CopilotAccountReplacement {
    pub enterprise_domain: Option<String>,
    pub github_login: Option<String>,
    pub oauth_token: String,
    pub session_token: CopilotSessionToken,
    pub actor: Option<MessageOrigin>,
}

impl CacheState {
    fn invalidate_account(&mut self) {
        self.token = None;
        self.account_generation += 1;
    }
}

impl Default for GitHubCopilotTokenCache {
    fn default() -> Self {
        Self::new()
    }
}

impl GitHubCopilotTokenCache {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            state: Arc::new(RwLock::new(CacheState::default())),
            refresh_lock: Arc::new(Mutex::new(())),
            client,
            token_exchange_url_override: None,
            api_base_url_override: None,
        }
    }

    #[cfg(test)]
    pub fn with_exchange_url(exchange_url: impl Into<String>) -> Self {
        let mut cache = Self::new();
        cache.token_exchange_url_override = Some(exchange_url.into());
        cache
    }

    #[cfg(test)]
    pub fn with_test_endpoints(
        exchange_url: impl Into<String>,
        api_base_url: impl Into<String>,
    ) -> Self {
        let mut cache = Self::new();
        cache.token_exchange_url_override = Some(exchange_url.into());
        cache.api_base_url_override = Some(api_base_url.into());
        cache
    }

    pub async fn invalidate(&self) {
        self.state.write().await.token = None;
    }

    #[cfg(test)]
    pub async fn seed(&self, token: CopilotSessionToken) {
        self.state.write().await.token = Some(token);
    }

    pub(crate) async fn replace_account(
        &self,
        pool: &PgPool,
        bus: &EventBus,
        replacement: CopilotAccountReplacement,
        clear_pending: impl FnOnce(),
    ) -> Result<(), sqlx::Error> {
        let CopilotAccountReplacement {
            enterprise_domain,
            github_login,
            oauth_token,
            session_token,
            actor,
        } = replacement;
        let mut state = self.state.write().await;
        state.invalidate_account();
        GitHubCopilotAccountStore::save(
            pool,
            enterprise_domain.as_deref(),
            github_login.as_deref(),
            oauth_token,
        )
        .await?;
        state.token = Some(session_token);
        drop(state);
        clear_pending();
        bus.emit_or_log(
            BusEvent::System(SystemEvent::GitHubCopilotSignedIn {
                enterprise_domain,
                github_login,
                actor,
            }),
            "[GitHubCopilot] GitHubCopilotSignedIn",
        )
        .await;
        Ok(())
    }

    pub(crate) async fn delete_account(
        &self,
        pool: &PgPool,
        bus: &EventBus,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, sqlx::Error> {
        let mut state = self.state.write().await;
        state.invalidate_account();
        let removed = GitHubCopilotAccountStore::delete(pool).await?;
        drop(state);
        if removed {
            bus.emit_or_log(
                BusEvent::System(SystemEvent::GitHubCopilotSignedOut {
                    reason: GitHubCopilotSignOutReason::SignedOut,
                    actor,
                }),
                "[GitHubCopilot] GitHubCopilotSignedOut",
            )
            .await;
        }
        Ok(removed)
    }

    pub async fn get_session_token(
        &self,
        pool: &PgPool,
    ) -> Result<CopilotSessionToken, CopilotTokenError> {
        let now = Utc::now();
        if let Some(tok) = self.state.read().await.token.as_ref() {
            if token_is_fresh(tok, now) {
                return Ok(tok.clone());
            }
        }
        let _guard = self.refresh_lock.lock().await;
        let now = Utc::now();
        let account_generation = {
            let state = self.state.read().await;
            if let Some(tok) = state.token.as_ref() {
                if token_is_fresh(tok, now) {
                    return Ok(tok.clone());
                }
            }
            state.account_generation
        };
        let account = GitHubCopilotAccountStore::load(pool)
            .await
            .map_err(|e| CopilotTokenError::Transport(e.to_string()))?
            .ok_or(CopilotTokenError::NotSignedIn)?;
        let url = self.token_exchange_url_override.clone().unwrap_or_else(|| {
            GitHubDeviceEndpoints::for_domain(account.enterprise_domain.as_deref())
                .copilot_token_url
        });
        let mut fresh = exchange_copilot_token(
            &self.client,
            &url,
            &account.oauth_token,
            account.enterprise_domain.as_deref(),
        )
        .await?;
        if let Some(base) = &self.api_base_url_override {
            fresh.api_base_url = base.clone();
        }
        let mut state = self.state.write().await;
        if state.account_generation != account_generation {
            return Err(CopilotTokenError::NotSignedIn);
        }
        state.token = Some(fresh.clone());
        Ok(fresh)
    }
}

#[async_trait::async_trait]
impl CopilotSessionAccess for GitHubCopilotTokenCache {
    async fn get_session_token(
        &self,
        pool: &PgPool,
    ) -> Result<CopilotSessionToken, CopilotTokenError> {
        self.get_session_token(pool).await
    }

    async fn invalidate(&self) {
        self.invalidate().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{routing::get, Json, Router};
    use serde_json::json;

    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[test]
    fn derive_api_base_url_rewrites_proxy_ep_for_all_tiers() {
        assert_eq!(
            derive_api_base_url(
                "tid=abc;exp=123;proxy-ep=proxy.individual.githubcopilot.com;st=dotcom",
                None
            ),
            "https://api.individual.githubcopilot.com"
        );
        assert_eq!(
            derive_api_base_url(
                "tid=abc;proxy-ep=proxy.business.githubcopilot.com;st=dotcom",
                None
            ),
            "https://api.business.githubcopilot.com"
        );
        assert_eq!(
            derive_api_base_url(
                "tid=abc;proxy-ep=https://proxy.enterprise.githubcopilot.com/",
                None
            ),
            "https://api.enterprise.githubcopilot.com"
        );
        assert_eq!(
            derive_api_base_url(
                "tid=abc;proxy-ep=proxy.company.ghe.com",
                Some("company.ghe.com")
            ),
            "https://api.company.ghe.com"
        );
    }

    #[test]
    fn derive_api_base_url_falls_back_when_proxy_ep_missing() {
        assert_eq!(
            derive_api_base_url("tid=abc;exp=123", None),
            "https://api.individual.githubcopilot.com"
        );
        assert_eq!(
            derive_api_base_url("tid=abc;exp=123", Some("company.ghe.com")),
            "https://copilot-api.company.ghe.com"
        );
    }

    #[tokio::test]
    async fn copilot_session_access_shares_refreshes_and_invalidation() {
        let (pool, db) = setup_test_db().await;
        GitHubCopilotAccountStore::seed(
            &pool,
            None,
            Some("octocat"),
            "ghu_concurrent_test".to_string(),
        )
        .await
        .unwrap();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let app = Router::new().route(
            "/copilot_internal/v2/token",
            get(move || {
                let hits = hits_clone.clone();
                async move {
                    let exchange = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let exp = (Utc::now() + chrono::Duration::minutes(30)).timestamp();
                    Json(json!({
                        "token": format!("tid={exchange};proxy-ep=proxy.business.githubcopilot.com"),
                        "expires_at": exp,
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let cache = Arc::new(GitHubCopilotTokenCache::with_exchange_url(format!(
            "http://{addr}/copilot_internal/v2/token"
        )));
        let session_access: Arc<dyn CopilotSessionAccess> = cache.clone();
        let mut handles = Vec::new();
        for _ in 0..8 {
            let c = session_access.clone();
            let p = pool.clone();
            handles.push(tokio::spawn(async move { c.get_session_token(&p).await }));
        }
        for h in handles {
            let tok = h.await.unwrap().unwrap();
            assert_eq!(tok.api_base_url, "https://api.business.githubcopilot.com");
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "concurrent callers must share one token exchange"
        );

        session_access.invalidate().await;
        let fresh = cache.get_session_token(&pool).await.unwrap();
        assert!(fresh.token.starts_with("tid=2;"));
        assert_eq!(
            session_access.get_session_token(&pool).await.unwrap().token,
            fresh.token
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        server.abort();
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn exchange_returns_no_copilot_seat_on_403_and_unauthorized_on_401() {
        let app = Router::new()
            .route(
                "/no-seat",
                get(|| async { (axum::http::StatusCode::FORBIDDEN, "no copilot seat") }),
            )
            .route(
                "/unauth",
                get(|| async { (axum::http::StatusCode::UNAUTHORIZED, "bad credentials") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = reqwest::Client::new();
        let err = exchange_copilot_token(&client, &format!("http://{addr}/no-seat"), "ghu_x", None)
            .await
            .unwrap_err();
        assert!(matches!(err, CopilotTokenError::NoCopilotSeat(_)), "{err}");

        let err = exchange_copilot_token(&client, &format!("http://{addr}/unauth"), "ghu_x", None)
            .await
            .unwrap_err();
        assert!(matches!(err, CopilotTokenError::Unauthorized(_)), "{err}");

        server.abort();
    }
}
