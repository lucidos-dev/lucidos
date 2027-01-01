use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use lucidos_agent_pi::{PiDriver, ANTHROPIC_CALL_ROUTE};
use lucidos_engine::llm::ProviderKind;
use lucidos_engine::runtime::{agent_driver::AgentRouteContext, CodingAgentDriver};
use lucidos_engine::test_support::in_engine_child;
use serde_json::{json, Value};
use tower::ServiceExt;

struct GatewayRouteResult {
    status: StatusCode,
    body: Value,
    lookups: usize,
    discovery: usize,
    tokens: usize,
    models: usize,
    origin: String,
    exhaustion: Option<String>,
}

enum GatewayTokenPost {
    Grant,
    Disconnect,
}

async fn run_claude_gateway_route(
    expiry_secs: i64,
    failed_lookups: usize,
    model_status: StatusCode,
    token_post: GatewayTokenPost,
) -> GatewayRouteResult {
    use lucidos_engine::core::prefs;
    use lucidos_engine::engine::event_bus::EventBus;
    use lucidos_engine::test_support::{
        boot_mock_engine_with_context, seed_preference, setup_test_db, teardown_test_db,
    };
    use lucidos_llm_providers::gateway_test_support::{
        ClaudeGatewayAccountStore, GrantedTokens, ManualClock, MockGateway, RefreshLock,
        ScriptedResolver, StoredGatewayAccess,
    };

    let gateway = MockGateway::start_with_dns().await;
    gateway.reply_to_messages(model_status, json!({"scripted": model_status.as_u16()}));
    match token_post {
        GatewayTokenPost::Grant => gateway.reply_to_token(
            StatusCode::OK,
            json!({"access_token": "renewed", "expires_in": 3600}),
        ),
        GatewayTokenPost::Disconnect => gateway.disconnect_after_token_post(),
    }
    let resolver = ScriptedResolver::new(failed_lookups);
    let clock = ManualClock::new(true);
    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    seed_preference(
        &pool,
        prefs::CLAUDE_GATEWAY_URL.key(),
        gateway.origin.as_str(),
    )
    .await
    .unwrap();
    ClaudeGatewayAccountStore::sign_in(
        &pool,
        &bus,
        &gateway.origin,
        &GrantedTokens {
            access_token: "old-bearer".into(),
            refresh_token: Some("refresh-token".into()),
            token_expiry: Some(chrono::Utc::now() + chrono::Duration::seconds(expiry_secs)),
            email: None,
        },
        None,
    )
    .await
    .unwrap();
    let refresh_lock = Arc::new(RefreshLock::default());
    let (engine, _workspace) = boot_mock_engine_with_context(&db, |context| {
        let (pool, resolver, refresh_lock) = (pool.clone(), resolver.clone(), refresh_lock.clone());
        context.claude_gateway_access = Some(Arc::new(move |origin| {
            Arc::new(
                StoredGatewayAccess::new(pool.clone(), bus.clone(), origin, refresh_lock.clone())
                    .with_discovery_resolver(resolver.clone(), clock.clone()),
            )
        }));
    })
    .await;
    let driver = PiDriver::new();
    let model = "claude-sonnet-5-5";
    let key = driver.mint_model_route_test_key(model, ProviderKind::ClaudeGateway);
    let app = driver.extra_routes(AgentRouteContext {
        engine,
        pool: pool.clone(),
        vertex_fallback_cache: Arc::default(),
    });
    let answer = app
        .oneshot(
            Request::post(ANTHROPIC_CALL_ROUTE)
                .header("x-api-key", key.value())
                .body(Body::from(
                    json!({"model": model, "messages": [], "max_tokens": 10}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = answer.status();
    let bytes = to_bytes(answer.into_body(), 16_384).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap();
    pool.close().await;
    teardown_test_db(&db).await;
    GatewayRouteResult {
        status,
        body,
        lookups: resolver.lookups(),
        discovery: gateway.discovery_gets(),
        tokens: gateway.token_forms().len(),
        models: gateway.model_posts(),
        origin: gateway.origin.to_string(),
        exhaustion: refresh_lock.discovery_exhaustion(&gateway.origin).await,
    }
}

#[tokio::test]
async fn claude_gateway_route_recovers_discovery_before_one_model_post() {
    if !in_engine_child("claude_gateway_route_recovers_discovery_before_one_model_post").await {
        return;
    }
    let r = run_claude_gateway_route(-1, 1, StatusCode::OK, GatewayTokenPost::Grant).await;
    assert_eq!(
        (r.status, r.lookups, r.discovery, r.tokens, r.models),
        (StatusCode::OK, 2, 1, 1, 1),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn claude_gateway_route_does_not_replay_a_model_503() {
    if !in_engine_child("claude_gateway_route_does_not_replay_a_model_503").await {
        return;
    }
    let r = run_claude_gateway_route(
        -1,
        0,
        StatusCode::SERVICE_UNAVAILABLE,
        GatewayTokenPost::Grant,
    )
    .await;
    assert_eq!(
        (r.status, r.lookups, r.discovery, r.tokens, r.models),
        (StatusCode::SERVICE_UNAVAILABLE, 1, 1, 1, 1),
        "{}",
        r.body
    );
    assert_eq!(r.body, json!({"scripted": 503}));
}

#[tokio::test]
async fn claude_gateway_route_preserves_a_401_when_discovery_fails() {
    if !in_engine_child("claude_gateway_route_preserves_a_401_when_discovery_fails").await {
        return;
    }
    let r = run_claude_gateway_route(
        3600,
        usize::MAX,
        StatusCode::UNAUTHORIZED,
        GatewayTokenPost::Grant,
    )
    .await;
    assert_eq!(
        (r.status, r.lookups, r.discovery, r.tokens, r.models),
        (StatusCode::UNAUTHORIZED, 3, 0, 0, 1),
        "{}",
        r.body
    );
    assert_eq!(r.body, json!({"scripted": 401}));
    assert_eq!(
        r.exhaustion,
        Some(format!(
            "could not reach {} (DNS lookup failed; 3 tries over 3.0 s)",
            r.origin
        )),
    );
}

#[tokio::test]
async fn claude_gateway_route_reports_exhaustion_in_the_initial_503() {
    if !in_engine_child("claude_gateway_route_reports_exhaustion_in_the_initial_503").await {
        return;
    }
    let r = run_claude_gateway_route(-1, usize::MAX, StatusCode::OK, GatewayTokenPost::Grant).await;
    assert_eq!(
        (r.status, r.lookups, r.discovery, r.tokens, r.models),
        (StatusCode::SERVICE_UNAVAILABLE, 3, 0, 0, 0),
    );
    let text = r.body.to_string();
    assert!(
        text.contains(&r.exhaustion.unwrap()) && text.contains("then try again"),
        "{text}"
    );
    assert!(
        !text.contains("old-bearer") && !text.contains("refresh-token"),
        "{text}"
    );
}

#[tokio::test]
async fn claude_gateway_route_does_not_replay_an_ambiguous_token_post() {
    if !in_engine_child("claude_gateway_route_does_not_replay_an_ambiguous_token_post").await {
        return;
    }
    let r = run_claude_gateway_route(-1, 1, StatusCode::OK, GatewayTokenPost::Disconnect).await;
    assert_eq!(
        (r.status, r.lookups, r.discovery, r.tokens, r.models),
        (StatusCode::SERVICE_UNAVAILABLE, 2, 1, 1, 0),
        "{}",
        r.body,
    );
}
