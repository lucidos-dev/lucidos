use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde_json::json;

use super::*;
use crate::engine::event_bus::EventBus;
use crate::test_support::{setup_test_db, teardown_test_db};

struct MockGitHub {
    endpoints: GitHubDeviceEndpoints,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for MockGitHub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn spawn_mock_github(
    poll_responses: Vec<serde_json::Value>,
    seat_status: StatusCode,
) -> MockGitHub {
    let poll_index = Arc::new(AtomicUsize::new(0));
    let poll_responses = Arc::new(poll_responses);

    let app = Router::new()
        .route(
            "/login/device/code",
            post(|| async {
                Json(json!({
                    "device_code": "dev_code_secret",
                    "user_code": "ABCD-1234",
                    "verification_uri": "https://github.com/login/device",
                    "expires_in": 900,
                    "interval": 5
                }))
            }),
        )
        .route(
            "/login/oauth/access_token",
            post({
                let poll_index = poll_index.clone();
                let poll_responses = poll_responses.clone();
                move || {
                    let poll_index = poll_index.clone();
                    let poll_responses = poll_responses.clone();
                    async move {
                        let idx = poll_index.fetch_add(1, Ordering::SeqCst);
                        let resp = poll_responses
                            .get(idx)
                            .or_else(|| poll_responses.last())
                            .cloned()
                            .unwrap_or_else(|| json!({ "error": "authorization_pending" }));
                        Json(resp)
                    }
                }
            }),
        )
        .route(
            "/copilot_internal/v2/token",
            get(move || async move {
                if seat_status == StatusCode::OK {
                    let exp = (Utc::now() + chrono::Duration::minutes(30)).timestamp();
                    (
                        StatusCode::OK,
                        Json(json!({
                            "token": "tid=1;proxy-ep=proxy.business.githubcopilot.com",
                            "expires_at": exp
                        })),
                    )
                } else {
                    (
                        seat_status,
                        Json(json!({ "message": "no copilot subscription" })),
                    )
                }
            }),
        )
        .route(
            "/user",
            get(|| async { Json(json!({ "login": "octocat" })) }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");
    MockGitHub {
        endpoints: GitHubDeviceEndpoints {
            device_code_url: format!("{base}/login/device/code"),
            access_token_url: format!("{base}/login/oauth/access_token"),
            copilot_token_url: format!("{base}/copilot_internal/v2/token"),
            user_url: format!("{base}/user"),
        },
        server,
    }
}

#[tokio::test]
async fn device_flow_happy_path_verifies_seat_saves_account_and_signs_out() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let cache = GitHubCopilotTokenCache::new();
    let sign_in = GitHubCopilotSignIn::default();

    let mock = spawn_mock_github(
        vec![
            json!({ "error": "authorization_pending" }),
            json!({ "error": "slow_down", "interval": 10 }),
            json!({ "access_token": "ghu_happy_path_token" }),
        ],
        StatusCode::OK,
    )
    .await;

    let started = sign_in
        .start_with_endpoints(
            &bus,
            Some("company.ghe.com".to_string()),
            mock.endpoints.clone(),
            None,
        )
        .await
        .unwrap();
    match &started {
        SignInState::Pending {
            enterprise_domain,
            user_code,
            verification_uri,
            interval_secs,
            ..
        } => {
            assert_eq!(enterprise_domain.as_deref(), Some("company.ghe.com"));
            assert_eq!(user_code, "ABCD-1234");
            assert_eq!(verification_uri, "https://github.com/login/device");
            assert_eq!(*interval_secs, 5);
        }
        other => panic!("expected Pending, got {other:?}"),
    }

    // 1st poll: authorization_pending
    let s1 = sign_in.poll(&pool, &bus, &cache, None).await.unwrap();
    assert!(s1.account.is_none());
    assert!(matches!(
        s1.sign_in,
        SignInState::Pending {
            interval_secs: 5,
            ..
        }
    ));

    // 2nd poll: slow_down bumps interval
    let s2 = sign_in.poll(&pool, &bus, &cache, None).await.unwrap();
    assert!(s2.account.is_none());
    assert!(matches!(
        s2.sign_in,
        SignInState::Pending {
            interval_secs: 10,
            ..
        }
    ));

    // 3rd poll: authorized -> verifies seat, fetches login, saves account, seeds cache
    let s3 = sign_in.poll(&pool, &bus, &cache, None).await.unwrap();
    assert_eq!(s3.sign_in, SignInState::Idle);
    let acct = s3.account.expect("account must be saved");
    assert_eq!(acct.enterprise_domain.as_deref(), Some("company.ghe.com"));
    assert_eq!(acct.github_login.as_deref(), Some("octocat"));

    // Session token was seeded in cache without another HTTP exchange.
    let cached = cache.get_session_token(&pool).await.unwrap();
    assert_eq!(
        cached.api_base_url,
        "https://api.business.githubcopilot.com"
    );

    // Sign out deletes account and invalidates cache.
    let removed = sign_in.sign_out(&pool, &bus, &cache, None).await.unwrap();
    assert!(removed);
    let after = sign_in.status(&pool).await.unwrap();
    assert!(after.account.is_none());
    assert_eq!(after.sign_in, SignInState::Idle);
    assert!(matches!(
        cache.get_session_token(&pool).await,
        Err(CopilotTokenError::NotSignedIn)
    ));

    pool.close().await;
    teardown_test_db(&db).await;
}

async fn spawn_delayed_exchange() -> (
    GitHubCopilotTokenCache,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
    tokio::task::JoinHandle<()>,
) {
    let exchange_started = Arc::new(tokio::sync::Notify::new());
    let release_exchange = Arc::new(tokio::sync::Notify::new());
    let app = Router::new().route(
        "/copilot_internal/v2/token",
        get({
            let exchange_started = Arc::clone(&exchange_started);
            let release_exchange = Arc::clone(&release_exchange);
            move || {
                let exchange_started = Arc::clone(&exchange_started);
                let release_exchange = Arc::clone(&release_exchange);
                async move {
                    exchange_started.notify_one();
                    release_exchange.notified().await;
                    Json(json!({
                        "token": "tid=old;proxy-ep=proxy.individual.githubcopilot.com",
                        "expires_at": (Utc::now() + chrono::Duration::minutes(30)).timestamp(),
                    }))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cache = GitHubCopilotTokenCache::with_exchange_url(format!(
        "http://{addr}/copilot_internal/v2/token"
    ));
    (cache, exchange_started, release_exchange, server)
}

#[tokio::test]
async fn sign_out_discards_an_in_flight_token_exchange() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let sign_in = GitHubCopilotSignIn::default();
    GitHubCopilotAccountStore::seed(&pool, None, None, "ghu_test".into())
        .await
        .unwrap();

    let (cache, exchange_started, release_exchange, server) = spawn_delayed_exchange().await;
    let lookup = tokio::spawn({
        let pool = pool.clone();
        let cache = cache.clone();
        async move { cache.get_session_token(&pool).await }
    });

    let deadline = Duration::from_secs(10);
    tokio::time::timeout(deadline, exchange_started.notified())
        .await
        .expect("refresh must load the account and reach the exchange");
    let removed = tokio::time::timeout(deadline, sign_in.sign_out(&pool, &bus, &cache, None))
        .await
        .expect("sign-out must complete while the exchange is blocked")
        .unwrap();
    release_exchange.notify_one();
    let pending = lookup.await.unwrap();
    server.abort();
    let later = cache.get_session_token(&pool).await;

    pool.close().await;
    teardown_test_db(&db).await;
    assert!(removed);
    assert!(matches!(pending, Err(CopilotTokenError::NotSignedIn)));
    assert!(matches!(later, Err(CopilotTokenError::NotSignedIn)));
}

#[tokio::test]
async fn account_replacement_discards_an_in_flight_token_exchange() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let sign_in = GitHubCopilotSignIn::default();
    GitHubCopilotAccountStore::seed(&pool, None, None, "ghu_old".into())
        .await
        .unwrap();

    let (cache, exchange_started, release_exchange, server) = spawn_delayed_exchange().await;
    let lookup = tokio::spawn({
        let pool = pool.clone();
        let cache = cache.clone();
        async move { cache.get_session_token(&pool).await }
    });

    let deadline = Duration::from_secs(10);
    tokio::time::timeout(deadline, exchange_started.notified())
        .await
        .expect("refresh must load the old account and reach the exchange");
    let replacement = spawn_mock_github(
        vec![json!({ "access_token": "ghu_replacement" })],
        StatusCode::OK,
    )
    .await;
    sign_in
        .start_with_endpoints(
            &bus,
            Some("replacement.ghe.com".into()),
            replacement.endpoints.clone(),
            None,
        )
        .await
        .unwrap();
    let completed = tokio::time::timeout(deadline, sign_in.poll(&pool, &bus, &cache, None))
        .await
        .expect("sign-in must complete while the old exchange is blocked")
        .unwrap();

    release_exchange.notify_one();
    let pending = lookup.await.unwrap();
    server.abort();
    let later = cache.get_session_token(&pool).await.unwrap();

    pool.close().await;
    teardown_test_db(&db).await;
    assert_eq!(completed.sign_in, SignInState::Idle);
    assert_eq!(
        completed.account.unwrap().enterprise_domain.as_deref(),
        Some("replacement.ghe.com")
    );
    assert!(matches!(pending, Err(CopilotTokenError::NotSignedIn)));
    assert_eq!(later.api_base_url, "https://api.business.githubcopilot.com");
}

#[tokio::test]
async fn account_without_copilot_seat_fails_cleanly_and_stays_signed_out() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let cache = GitHubCopilotTokenCache::new();
    let sign_in = GitHubCopilotSignIn::default();

    let mock = spawn_mock_github(
        vec![json!({ "access_token": "ghu_no_seat_token" })],
        StatusCode::FORBIDDEN,
    )
    .await;

    sign_in
        .start_with_endpoints(&bus, None, mock.endpoints.clone(), None)
        .await
        .unwrap();

    let status = sign_in.poll(&pool, &bus, &cache, None).await.unwrap();
    assert!(status.account.is_none(), "must stay signed out");
    match status.sign_in {
        SignInState::Failed { error, .. } => {
            assert!(
                error.contains("@octocat"),
                "expected @login in error: {error}"
            );
            assert!(
                error.contains("403 Forbidden"),
                "expected HTTP status in error: {error}"
            );
            assert!(
                error.contains("no copilot subscription"),
                "expected GitHub message in error: {error}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(!GitHubCopilotAccountStore::has_account(&pool).await.unwrap());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn expired_and_denied_flows_transition_to_failed() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let cache = GitHubCopilotTokenCache::new();
    let sign_in = GitHubCopilotSignIn::default();

    let mock_expired =
        spawn_mock_github(vec![json!({ "error": "expired_token" })], StatusCode::OK).await;
    sign_in
        .start_with_endpoints(&bus, None, mock_expired.endpoints.clone(), None)
        .await
        .unwrap();
    let s = sign_in.poll(&pool, &bus, &cache, None).await.unwrap();
    assert!(
        matches!(s.sign_in, SignInState::Failed { ref error, .. } if error.contains("expired"))
    );

    let mock_denied =
        spawn_mock_github(vec![json!({ "error": "access_denied" })], StatusCode::OK).await;
    sign_in
        .start_with_endpoints(&bus, None, mock_denied.endpoints.clone(), None)
        .await
        .unwrap();
    let s = sign_in.poll(&pool, &bus, &cache, None).await.unwrap();
    assert!(
        matches!(s.sign_in, SignInState::Failed { ref error, .. } if error.contains("canceled"))
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn sign_out_cancels_pending_flow() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let cache = GitHubCopilotTokenCache::new();
    let sign_in = GitHubCopilotSignIn::default();

    let mock = spawn_mock_github(vec![], StatusCode::OK).await;
    sign_in
        .start_with_endpoints(&bus, None, mock.endpoints.clone(), None)
        .await
        .unwrap();
    assert!(matches!(sign_in.state(), SignInState::Pending { .. }));

    let removed = sign_in.sign_out(&pool, &bus, &cache, None).await.unwrap();
    assert!(!removed);
    assert_eq!(sign_in.state(), SignInState::Idle);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn status_explains_an_account_saved_with_a_foreign_address() {
    let (pool, db) = setup_test_db().await;
    GitHubCopilotAccountStore::seed(&pool, Some("evil.example"), None, "ghu_seeded".into())
        .await
        .unwrap();
    let token = GitHubCopilotTokenCache::new()
        .get_session_token(&pool)
        .await;
    let status = GitHubCopilotSignIn::default().status(&pool).await.unwrap();

    pool.close().await;
    teardown_test_db(&db).await;
    assert!(matches!(token, Err(CopilotTokenError::NotSignedIn)));
    assert!(status.account.is_none());
    let reason = status.unusable_account.expect("the reason is named");
    assert!(reason.contains("evil.example"), "{reason}");
}
