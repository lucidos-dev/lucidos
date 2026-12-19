//! Cross-crate integration tests for `lucidos-api-threads` (Wave D Unit 6).
//!
//! Holds tests spanning `lucidos-api-threads` and `lucidos-api` (full
//! combined router, 25-slice bootstrap, and owning-agent workspace operations).

#[allow(dead_code)]
#[path = "../src/wiring/agent_host.rs"]
mod agent_host_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_loop.rs"]
mod agent_loop_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_session.rs"]
mod agent_session_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/api_threads.rs"]
mod api_threads_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/chat.rs"]
mod chat_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/guard.rs"]
mod guard_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/tools.rs"]
mod tools_wiring;

use std::sync::Arc;

use axum::{body::Body, http::Request};
use serde_json::json;
use tower::ServiceExt as _;
use uuid::Uuid;

use lucidos_api::api::create_router_with_api_surface;
use lucidos_api::api::gateway_stamp::test_support::stamped_device_headers;
use lucidos_api::test_support::{bootstrap_scheduler_cases, workspace_operations_cases};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::test_support::{
    boot_mock_engine_with_host, in_engine_child, seed_coding_thread, teardown_test_db,
};
use lucidos_event_wait::EventWaitServiceImpl;

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

async fn boot_threads_engine(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
    api_threads_wiring::install_test_support();
    let (engine, workspace) =
        boot_mock_engine_with_host(db, Arc::new(agent_host_wiring::EngineAgentHost)).await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    guard_wiring::register(&engine);
    tools_wiring::register(&engine);
    chat_wiring::register(&engine);
    agent_session_wiring::register(&engine);
    agent_loop_wiring::register(&engine);
    lucidos_engine_boot::register(&engine);
    (engine, workspace)
}

async fn router_for(engine: &Arc<LucidosEngine>, pool: &sqlx::PgPool) -> axum::Router {
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    create_router_with_api_surface(
        engine.clone(),
        pool.clone(),
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        engine.workspace_path().to_path_buf(),
        scheduler,
        chrono::Utc::now(),
        Arc::new(lucidos_event_hooks::WorkspaceHooks),
        api_threads_wiring::routes(),
        api_threads_wiring::surface(),
    )
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/v1{uri}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request
        .headers_mut()
        .extend(stamped_device_headers("device-abc"));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
    (status, value)
}

#[test]
fn the_api_threads_surface_exposes_all_four_bootstrap_slices() {
    let surface = api_threads_wiring::surface();
    let keys: Vec<&str> = surface.bootstrap_slices.iter().map(|row| row.key).collect();
    assert_eq!(
        keys,
        [
            "thread_queue",
            "filter_facets",
            "changes_state",
            "engine_version_status",
        ]
    );
}

#[tokio::test]
async fn the_answer_route_refuses_a_client_superseded_answer_and_a_missing_thread_leaves_no_chain_row(
) {
    if !in_engine_child(
        "the_answer_route_refuses_a_client_superseded_answer_and_a_missing_thread_leaves_no_chain_row",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_threads_engine(&db).await;
    let app = router_for(&engine, &pool).await;
    let thread = seed_coding_thread(&engine.event_bus, None).await;

    let (status, body) = send(
        &app,
        "POST",
        &format!("/threads/{thread}/answer-question"),
        json!({"tool_use_id": "tool-1", "answer": {"kind": "Superseded"}}),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("engine-internal"), "{body}");

    let missing = Uuid::new_v4();
    let chain = Uuid::new_v4();
    let (status, body) = send(
        &app,
        "POST",
        &format!("/threads/{missing}/answer-question"),
        json!({
            "tool_use_id": "tool-2",
            "answer": {"kind": "Canceled"},
            "event_id": Uuid::new_v4(),
            "input_chain": chain,
            "input_seq": 1,
        }),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM thread_input_chains WHERE input_chain = $1")
            .bind(chain)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows, 0,
        "a refused answer must not make its thread addressable"
    );

    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn saving_a_saved_thread_is_a_200_no_op_not_a_409() {
    if !in_engine_child("saving_a_saved_thread_is_a_200_no_op_not_a_409").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_threads_engine(&db).await;
    let app = router_for(&engine, &pool).await;
    let thread = seed_coding_thread(&engine.event_bus, None).await;

    for _ in 0..2 {
        let (status, body) =
            send(&app, "POST", "/threads/save", json!({"thread_id": thread})).await;
        assert_eq!(status, 200, "{body}");
    }

    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_caller_naming_no_device_is_refused_the_way_the_route_refuses_it() {
    if !in_engine_child("a_caller_naming_no_device_is_refused_the_way_the_route_refuses_it").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_threads_engine(&db).await;
    bootstrap_scheduler_cases::a_caller_naming_no_device_is_refused_the_way_the_route_refuses_it_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_snapshot_stays_inside_its_size_budget() {
    if !in_engine_child("the_snapshot_stays_inside_its_size_budget").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_threads_engine(&db).await;
    bootstrap_scheduler_cases::the_snapshot_stays_inside_its_size_budget_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn only_a_gateway_signed_act_runs_and_it_runs_as_the_recorded_owning_agent() {
    if !in_engine_child("only_a_gateway_signed_act_runs_and_it_runs_as_the_recorded_owning_agent")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_threads_engine(&db).await;
    workspace_operations_cases::run_only_a_gateway_signed_act_runs_and_it_runs_as_the_recorded_owning_agent(
        engine,
        &pool,
        workspace.path().to_path_buf(),
    )
    .await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_owning_agent_edits_data_settings_and_grants_but_never_a_human_only_key() {
    if !in_engine_child("an_owning_agent_edits_data_settings_and_grants_but_never_a_human_only_key")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_threads_engine(&db).await;
    workspace_operations_cases::run_an_owning_agent_edits_data_settings_and_grants_but_never_a_human_only_key(
        engine,
        &pool,
        workspace.path().to_path_buf(),
    )
    .await;
    pool.close().await;
    teardown_test_db(&db).await;
}
