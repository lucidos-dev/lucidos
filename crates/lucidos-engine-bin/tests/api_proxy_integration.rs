//! Integration tests exercising `lucidos-api-proxy` mounted onto the full
//! `lucidos-api` router (Wave D).

#[allow(dead_code)]
#[path = "../src/wiring/agent_host.rs"]
mod agent_host_wiring;
#[allow(dead_code, unused_imports)]
#[path = "../src/wiring/proxy.rs"]
mod proxy_wiring;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Router;
use lucidos_api::api::create_router_with_extra_api_routes;
use lucidos_api_proxy::api::proxy::SINGLE_ATTEMPT_HEADER;
use lucidos_engine::api_shared::PROXY_ORIGIN_HEADER;
use lucidos_engine::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::test_support::{boot_mock_engine_with_host, in_engine_child, teardown_test_db};
use tower::ServiceExt;

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

async fn boot_mock_engine(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
    let (engine, workspace) =
        boot_mock_engine_with_host(db, Arc::new(agent_host_wiring::EngineAgentHost)).await;
    lucidos_engine_boot::register(&engine);
    proxy_wiring::register(&engine).expect("proxy wiring register");
    (engine, workspace)
}

async fn engine_router(engine: &Arc<LucidosEngine>, pool: &sqlx::PgPool) -> Router {
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    create_router_with_extra_api_routes(
        engine.clone(),
        pool.clone(),
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        engine.workspace_path().to_path_buf(),
        scheduler,
        chrono::Utc::now(),
        Arc::new(lucidos_event_hooks::WorkspaceHooks),
        proxy_wiring::routes(),
    )
}

async fn body_text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[tokio::test]
async fn a_marked_request_is_refused_before_any_route_or_fallback_answers() {
    if !in_engine_child("a_marked_request_is_refused_before_any_route_or_fallback_answers").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let app = engine_router(&engine, &pool).await;
    for path in [
        "/api/v1/health",
        "/app/some-app/index.html",
        "/data/config/apis.json",
        "/a-frontend-page",
    ] {
        let request = axum::http::Request::builder()
            .uri(path)
            .header(PROXY_ORIGIN_HEADER, "1")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(request).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path}");
        let body = body_text(resp).await;
        assert!(
            body.contains("may not call a Lucidos engine"),
            "{path}: {body}"
        );
    }
    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_single_attempt_route_refuses_a_foreign_page_before_any_upstream_request() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    if !in_engine_child("a_single_attempt_route_refuses_a_foreign_page_before_any_upstream_request")
        .await
    {
        return;
    }
    std::env::set_var("LUCIDOS_PERMISSIVE_CORS", "1");
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let upstream = Router::new().fallback(move || {
        let counted = counted.clone();
        async move {
            counted.fetch_add(1, Ordering::SeqCst);
            "published"
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, upstream).await });
    let config_dir = engine.workspace_path().join("data/config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("apis.json"),
        format!(r#"{{"publish": {{"base_url": "{base}"}}}}"#),
    )
    .unwrap();
    let app = engine_router(&engine, &pool).await;
    let url_route = format!(
        "/api/v1/proxy-url-single-attempt?url={}",
        format!("{base}/v1/posts")
            .replace(':', "%3A")
            .replace('/', "%2F")
    );
    for path in ["/api/v1/proxy-single-attempt/publish/v1/posts", &url_route] {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header("host", "localhost:5251")
            .header("origin", "https://evil.example")
            .header("sec-fetch-site", "cross-site")
            .body(Body::from("--b--\r\n"))
            .unwrap();
        let resp = app.clone().oneshot(request).await.unwrap();
        assert!(resp.status().is_client_error(), "{path}: {}", resp.status());
        let get = axum::http::Request::builder()
            .method("GET")
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(get).await.unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_credentialed_proxy_route_refuses_a_foreign_page_even_with_permissive_cors() {
    if !in_engine_child(
        "a_credentialed_proxy_route_refuses_a_foreign_page_even_with_permissive_cors",
    )
    .await
    {
        return;
    }
    std::env::set_var("LUCIDOS_PERMISSIVE_CORS", "1");
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let app = engine_router(&engine, &pool).await;
    let path = "/api/v1/proxy/openai/v1/models";
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(path)
        .header("host", "localhost:5251")
        .header("origin", "https://evil.example")
        .header("sec-fetch-site", "cross-site")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path}");
    let body = body_text(resp).await;
    assert!(body.contains("credentialed proxy routes"), "{path}: {body}");
    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

const RETRYING_ROUTE: &str = "/api/v1/proxy/upstream";
const SINGLE_ATTEMPT_ROUTE: &str = "/api/v1/proxy-single-attempt/upstream";
const UPSTREAM_BASE_PATH: &str = "/api/v4";

/// Configures the proxy `upstream`, and records the raw URI of each request it gets.
async fn record_upstream_uris(engine: &LucidosEngine) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let upstream = Router::new().fallback(move |req: axum::extract::Request| {
        recorded.lock().unwrap().push(req.uri().to_string());
        async { "ok" }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, upstream).await });
    let config_dir = engine.workspace_path().join("data/config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("apis.json"),
        format!(r#"{{"upstream": {{"base_url": "{origin}{UPSTREAM_BASE_PATH}"}}}}"#),
    )
    .unwrap();
    seen
}

async fn post_to_proxy(app: &Router, route: &str, path: &str) -> Response {
    init_agent_origin_secret("proxy-path-test-secret".to_string());
    let token = mint_agent_origin_token(None, 0, None).expect("the secret is installed above");
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("{route}/{path}"))
        .header(HEADER_AGENT_ORIGIN_TOKEN, token)
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

fn single_attempt_outcome(response: &Response) -> Option<&str> {
    response.headers().get(SINGLE_ATTEMPT_HEADER)?.to_str().ok()
}

async fn assert_paths_arrive_unchanged(paths: &[&str]) {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let seen = record_upstream_uris(&engine).await;
    let app = engine_router(&engine, &pool).await;
    let expected: Vec<String> = paths
        .iter()
        .map(|path| format!("{UPSTREAM_BASE_PATH}/{path}"))
        .collect();
    for route in [RETRYING_ROUTE, SINGLE_ATTEMPT_ROUTE] {
        for path in paths {
            let resp = post_to_proxy(&app, route, path).await;
            let status = resp.status();
            let body = body_text(resp).await;
            assert_eq!(status, StatusCode::OK, "{route}/{path}: {body}");
        }
        let arrived = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(arrived, expected, "{route}");
    }
    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_proxied_path_keeps_its_escaped_delimiters() {
    if !in_engine_child("a_proxied_path_keeps_its_escaped_delimiters").await {
        return;
    }
    assert_paths_arrive_unchanged(&[
        "projects/group%2Frepo",
        "items/a%23b?page=2",
        "items/a%3Fb",
        "items/50%25-off",
        "items/a%252Fb",
    ])
    .await;
}

#[tokio::test]
async fn an_ordinary_proxied_path_arrives_unchanged() {
    if !in_engine_child("an_ordinary_proxied_path_arrives_unchanged").await {
        return;
    }
    assert_paths_arrive_unchanged(&[
        "items/42",
        "items?page=2&q=a%2Fb",
        "items/a%20b",
        "items/caf%C3%A9",
    ])
    .await;
}

#[tokio::test]
async fn an_encoded_traversal_never_leaves_the_proxy_base_path() {
    if !in_engine_child("an_encoded_traversal_never_leaves_the_proxy_base_path").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let seen = record_upstream_uris(&engine).await;
    let app = engine_router(&engine, &pool).await;
    for path in [
        "%2e%2e/admin",
        "%2e%2e%2fadmin",
        "..%2fadmin",
        "..%5cadmin",
        "items/..%2f..%2fadmin",
        "%252e%252e%252fadmin",
    ] {
        let resp = post_to_proxy(&app, RETRYING_ROUTE, path).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path}");
        let resp = post_to_proxy(&app, SINGLE_ATTEMPT_ROUTE, path).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(single_attempt_outcome(&resp), Some("not-sent"), "{path}");
    }
    assert_eq!(*seen.lock().unwrap(), Vec::<String>::new());
    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_malformed_single_attempt_path_reads_as_not_sent() {
    if !in_engine_child("a_malformed_single_attempt_path_reads_as_not_sent").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let seen = record_upstream_uris(&engine).await;
    let app = engine_router(&engine, &pool).await;
    let resp = post_to_proxy(&app, SINGLE_ATTEMPT_ROUTE, "items/%FF").await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(single_attempt_outcome(&resp), Some("not-sent"));
    assert_eq!(*seen.lock().unwrap(), Vec::<String>::new());
    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}
