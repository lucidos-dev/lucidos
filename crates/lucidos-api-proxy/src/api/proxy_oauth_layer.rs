use crate::core::oauth::{self, AccountLookupError};
use crate::proxy_auth_layer::{AuthLayer, AuthMutation, LayerInput, RetryHint, ScopeBinding};
use async_trait::async_trait;
use axum::http::{HeaderName, StatusCode};
use sqlx::PgPool;
use std::sync::atomic::{AtomicBool, Ordering};

#[async_trait]
pub trait OAuthTokenSource: Send + Sync {
    async fn access_token(
        &self,
        provider: &str,
        force_refresh: bool,
    ) -> Result<String, (StatusCode, String)>;
}

pub struct DbOAuthTokenSource {
    pool: PgPool,
}

impl DbOAuthTokenSource {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn lookup_refusal(provider: &str, err: AccountLookupError) -> (StatusCode, String) {
    match err {
        AccountLookupError::NotConnected => (
            StatusCode::BAD_GATEWAY,
            oauth::provider_not_connected_msg(provider),
        ),
        AccountLookupError::DbError(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to load the {provider} OAuth account: {e}"),
        ),
        AccountLookupError::RefreshFailed(msg) => (StatusCode::BAD_GATEWAY, msg),
    }
}

#[async_trait]
impl OAuthTokenSource for DbOAuthTokenSource {
    async fn access_token(
        &self,
        provider: &str,
        force_refresh: bool,
    ) -> Result<String, (StatusCode, String)> {
        let mut account = oauth::get_account_with_fresh_token(&self.pool, provider)
            .await
            .map_err(|e| lookup_refusal(provider, e))?;
        if force_refresh {
            oauth::force_refresh_oauth(&self.pool, &mut account)
                .await
                .map_err(|e| {
                    (
                        StatusCode::BAD_GATEWAY,
                        format!("the {provider} token was refused and could not be renewed: {e}"),
                    )
                })?;
        }
        Ok(account.access_token)
    }
}

pub struct OAuthLayer {
    namespace: String,
    provider: String,
    source: Box<dyn OAuthTokenSource>,
    refresh_next: AtomicBool,
}

impl OAuthLayer {
    pub fn new(namespace: String, provider: String, source: Box<dyn OAuthTokenSource>) -> Self {
        Self {
            namespace,
            provider,
            source,
            refresh_next: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl AuthLayer for OAuthLayer {
    fn output_namespace(&self) -> &str {
        &self.namespace
    }

    fn scope_bindings(&self) -> Vec<ScopeBinding> {
        vec![ScopeBinding::OAuthProvider(self.provider.clone())]
    }

    fn retry_on_401(&self) -> RetryHint {
        RetryHint::InvalidateAndRetry
    }

    async fn invalidate_cache(&self) {
        self.refresh_next.store(true, Ordering::SeqCst);
    }

    async fn apply(&self, _input: &LayerInput<'_>) -> Result<AuthMutation, (StatusCode, String)> {
        let force_refresh = self.refresh_next.swap(false, Ordering::SeqCst);
        let token = self
            .source
            .access_token(&self.provider, force_refresh)
            .await?;
        Ok(AuthMutation {
            add_headers: vec![(
                HeaderName::from_static("authorization"),
                format!("Bearer {token}"),
            )],
            cache_was_hit: !force_refresh,
            outputs: serde_json::json!({}),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy_auth_layer::BodyView;
    use axum::http::Method;
    use bytes::Bytes;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct CountingSource {
        refreshes: Mutex<usize>,
    }

    #[async_trait]
    impl OAuthTokenSource for std::sync::Arc<CountingSource> {
        async fn access_token(
            &self,
            _provider: &str,
            force_refresh: bool,
        ) -> Result<String, (StatusCode, String)> {
            let mut refreshes = self.refreshes.lock().unwrap();
            if force_refresh {
                *refreshes += 1;
            }
            Ok(match *refreshes {
                0 => "stale".to_string(),
                _ => "fresh".to_string(),
            })
        }
    }

    async fn header_of(layer: &OAuthLayer) -> (String, bool) {
        let body = Bytes::new();
        let prior = HashMap::new();
        let input = LayerInput {
            method: &Method::GET,
            url: "https://api.github.com/user",
            headers: &[],
            body: BodyView::Raw(&body),
            prior_layer_outputs: &prior,
        };
        let m = layer.apply(&input).await.unwrap();
        (m.add_headers[0].1.clone(), m.cache_was_hit)
    }

    #[tokio::test]
    async fn a_401_forces_one_refresh_and_the_next_apply_sends_the_new_token() {
        let source = std::sync::Arc::new(CountingSource::default());
        let layer = OAuthLayer::new("oauth".into(), "github".into(), Box::new(source.clone()));

        assert_eq!(header_of(&layer).await, ("Bearer stale".into(), true));
        assert_eq!(layer.retry_on_401(), RetryHint::InvalidateAndRetry);
        layer.invalidate_cache().await;
        assert_eq!(header_of(&layer).await, ("Bearer fresh".into(), false));
        assert_eq!(*source.refreshes.lock().unwrap(), 1);

        header_of(&layer).await;
        assert_eq!(
            *source.refreshes.lock().unwrap(),
            1,
            "the refresh is one-shot, not sticky"
        );
    }

    #[test]
    fn the_layer_binds_to_its_provider() {
        let layer = OAuthLayer::new(
            "oauth".into(),
            "github".into(),
            Box::new(std::sync::Arc::new(CountingSource::default())),
        );
        assert_eq!(
            layer.scope_bindings(),
            vec![ScopeBinding::OAuthProvider("github".into())]
        );
    }
}
