use super::*;
use crate::test_support::{
    boot_mock_engine_with_host, in_engine_child, setup_test_db, teardown_test_db,
};
use axum::{body::Body, http::Request};
use tower::ServiceExt;

#[tokio::test]
async fn owner_api_preserves_hash_failure_and_remove_clears_it() {
    if !in_engine_child("pi_install::tests::owner_api_preserves_hash_failure_and_remove_clears_it")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine_with_host(
        &db,
        std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let state = route_context(engine, pool);
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/*path", get(|| async { "wrong archive" })),
        )
        .await
        .unwrap();
    });
    let mut owner = HeaderMap::new();
    owner.insert("x-test-owner", "yes".parse().unwrap());
    let failure = install_at(&state, &owner, root.path(), &base)
        .await
        .unwrap_err();
    let body = axum::body::to_bytes(failure.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("SHA-256 mismatch"));
    let status = managed::spec().status(root.path(), None, true, true);
    assert_eq!(
        status.state,
        crate::engine::managed_binary::State::NotInstalled
    );
    assert!(status.last_error.unwrap().contains("SHA-256 mismatch"));
    assert!(managed::spec()
        .layout
        .installed(root.path())
        .unwrap()
        .is_none());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events WHERE event_type = 'PiInstallFailed'"
        )
        .fetch_one(&state.pool)
        .await
        .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events WHERE event_type = 'PiDownloadProgressed'"
        )
        .fetch_one(&state.pool)
        .await
        .unwrap(),
        0,
        "progress is transient"
    );
    let Json(removed) = remove_at(&state, &owner, root.path()).await.unwrap();
    assert!(removed.installed_version.is_none());
    assert!(removed.last_error.is_none());
    let status = managed::spec().status(root.path(), None, true, true);
    assert_eq!(
        status.state,
        crate::engine::managed_binary::State::NotInstalled
    );
    assert!(status.last_error.is_none());
    // Exercise the actual router: neither agent-origin mutation reaches disk.
    for uri in ["/coding-agents/pi/install", "/coding-agents/pi/remove"] {
        let request = Request::post(uri).body(Body::empty()).unwrap();
        let response = router(state.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
    }
    server.abort();
    state.pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_install_outlives_the_caller_that_started_it() {
    if !in_engine_child("pi_install::tests::an_install_outlives_the_caller_that_started_it").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine_with_host(
        &db,
        std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let state = route_context(engine, pool);
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let caller_left = std::sync::Arc::new(tokio::sync::Notify::new());
    let download_may_answer = caller_left.clone();
    let server = tokio::spawn(async move {
        let answer = get(move || async move {
            download_may_answer.notified().await;
            "wrong archive"
        });
        axum::serve(listener, Router::new().route("/*path", answer))
            .await
            .unwrap();
    });
    let mut owner = HeaderMap::new();
    owner.insert("x-test-owner", "yes".parse().unwrap());
    let terminal_events = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events WHERE event_type = 'PiInstallFailed'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap()
    };
    let call = install_at(&state, &owner, root.path(), &base);
    let disconnect = tokio::time::timeout(std::time::Duration::from_millis(300), call).await;
    assert!(disconnect.is_err(), "the download is still held open");
    assert_eq!(terminal_events().await, 0);
    caller_left.notify_one();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while terminal_events().await == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the abandoned install never reported its outcome"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    server.abort();
    state.pool.close().await;
    teardown_test_db(&db).await;
}

pub(crate) fn route_context(
    engine: crate::engine::types::SharedEngine,
    pool: sqlx::PgPool,
) -> AgentRouteContext {
    fn attest_owner(headers: &HeaderMap, message: &'static str) -> Result<(), Box<Response>> {
        if headers.contains_key("x-test-owner") {
            Ok(())
        } else {
            Err(Box::new(api_error(StatusCode::FORBIDDEN, message)))
        }
    }

    AgentRouteContext {
        engine,
        pool,
        attest_owner,
        owner_actor: std::sync::Arc::new(|headers, message| {
            Box::pin(async move {
                attest_owner(&headers, message).map_err(|response| *response)?;
                Ok(crate::engine::thread_events::MessageOrigin::Device {
                    device_id: "owner-device".into(),
                })
            })
        }),
        vertex_fallback_cache: std::sync::Arc::default(),
    }
}
