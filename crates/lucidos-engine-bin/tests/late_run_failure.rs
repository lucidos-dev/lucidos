use std::sync::Arc;
use std::time::Duration;

use lucidos_engine::engine::agent_host::NoAgentHost;
use lucidos_engine::engine::continuation_reason::USER_CLICKED_CONTINUE_REASON;
use lucidos_engine::engine::event_bus::late_failure::RunStart;
use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::failure_terminator::ensure_run_failure_terminator_emitted;
use lucidos_engine::engine::ports::agent_loop::emit_background_task_failure;
use lucidos_engine::engine::start_failure::StartAwaitsOwner;
use lucidos_engine::engine::thread_events::{CodingAgent, EventChannel, EventMeta, ThreadEvent};
use lucidos_engine::test_support::{
    boot_mock_engine_with_drivers, boot_mock_engine_with_host, message_received,
    seed_coding_thread, setup_test_db, teardown_test_db, test_coding_agent_registry,
};
use lucidos_engine_boot::engine::spawn_request_consumer::start_spawn_dispatch;
use tokio::sync::mpsc;
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(10);

async fn emit_cc(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await
    .expect("bus accepts the event")
    .expect("event is committed")
    .event_id
}

fn continued() -> ThreadEvent {
    ThreadEvent::ContinuationRequested {
        reason: USER_CLICKED_CONTINUE_REASON.into(),
    }
}

async fn status(pool: &sqlx::PgPool, thread_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn turn_running(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
    sqlx::query_scalar("SELECT lifecycle_running FROM thread_turn_states WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn active_children(pool: &sqlx::PgPool, parent: Uuid) -> i32 {
    sqlx::query_scalar("SELECT active_children_count FROM thread_summaries WHERE thread_id = $1")
        .bind(parent)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn count(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn wait_for(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) {
    let deadline = tokio::time::Instant::now() + LIMIT;
    while count(pool, thread_id, event_type).await == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no {event_type} was stored"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_anchored_late_failure_leaves_the_newer_run_running() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) =
        boot_mock_engine_with_host(&db, Arc::new(NoAgentHost::default())).await;
    let bus = &engine.event_bus;
    for newer in [continued(), message_received("One more thing")] {
        let parent = seed_coding_thread(bus, None).await;
        let thread = seed_coding_thread(bus, Some(parent)).await;
        let old = emit_cc(bus, thread, continued()).await;
        emit_cc(bus, thread, newer).await;

        ensure_run_failure_terminator_emitted(
            bus,
            thread,
            old,
            Some(EventChannel::CODING_AGENT),
            &std::io::Error::other("the old run failed"),
        )
        .await;

        assert_eq!(status(&pool, thread).await, "running");
        assert_eq!(active_children(&pool, parent).await, 1);
        assert!(turn_running(&pool, thread).await);
    }
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_background_late_failure_leaves_the_newer_run_running() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) =
        boot_mock_engine_with_host(&db, Arc::new(NoAgentHost::default())).await;
    let bus = &engine.event_bus;
    for newer in [continued(), message_received("One more thing")] {
        let parent = seed_coding_thread(bus, None).await;
        let thread = seed_coding_thread(bus, Some(parent)).await;
        let old = emit_cc(bus, thread, message_received("Start")).await;
        emit_cc(bus, thread, newer).await;

        emit_background_task_failure(
            &engine,
            thread,
            &std::io::Error::other("the old run failed"),
            RunStart::stored(old),
            "[Test]",
        )
        .await;

        assert_eq!(count(&pool, thread, "SupersededRunFailed").await, 1);
        assert_eq!(status(&pool, thread).await, "running");
        assert_eq!(active_children(&pool, parent).await, 1);
        assert!(turn_running(&pool, thread).await);
    }
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_background_run_parked_on_the_owners_card_writes_no_failure() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) =
        boot_mock_engine_with_host(&db, Arc::new(NoAgentHost::default())).await;
    let bus = &engine.event_bus;
    let thread = seed_coding_thread(bus, None).await;
    let starter = emit_cc(bus, thread, message_received("Start")).await;
    emit_background_task_failure(
        &engine,
        thread,
        &StartAwaitsOwner,
        RunStart::stored(starter),
        "[Test]",
    )
    .await;
    assert_eq!(count(&pool, thread, "ResponseFailed").await, 0);
    assert_eq!(status(&pool, thread).await, "running");
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

/// Drives the dispatcher through a Continue that fails while a newer run is asked for.
async fn dispatch_an_overtaken_continue(newer: ThreadEvent, stored_its_own_failure: bool) {
    let (pool, db) = setup_test_db().await;
    let (runs_tx, mut runs) = mpsc::unbounded_channel();
    let (fail_tx, fail_rx) = mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(runs_tx),
        direct_run_failures: Some(tokio::sync::Mutex::new(fail_rx)),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let thread = seed_coding_thread(bus, None).await;
    start_spawn_dispatch(&engine);

    let old = emit_cc(bus, thread, continued()).await;
    let run = tokio::time::timeout(LIMIT, runs.recv())
        .await
        .expect("the dispatcher starts the first Continue")
        .unwrap();
    assert_eq!(run.origin_event_id, old);
    if stored_its_own_failure {
        ensure_run_failure_terminator_emitted(
            bus,
            thread,
            old,
            Some(EventChannel::CODING_AGENT),
            &std::io::Error::other("the old run failed"),
        )
        .await;
    }
    emit_cc(bus, thread, newer).await;
    fail_tx.send("the old run failed".into()).unwrap();

    let failure = if stored_its_own_failure {
        "ResponseFailed"
    } else {
        "SupersededRunFailed"
    };
    wait_for(&pool, thread, failure).await;
    // The settle step follows the claim's release and has no event to wait for here.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(count(&pool, thread, "ResponseAborted").await, 0);
    assert_eq!(
        count(&pool, thread, "ResponseFailed").await
            + count(&pool, thread, "SupersededRunFailed").await,
        1
    );
    assert_eq!(status(&pool, thread).await, "running");

    let opened: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'request_event_id' FROM events WHERE thread_id = $1 \
          AND event_type = 'ContinuationStarted' ORDER BY sequence LIMIT 1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(opened, Some(old.to_string()));

    drop(fail_tx);
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_failed_continue_leaves_a_waiting_message_its_thread() {
    dispatch_an_overtaken_continue(message_received("One more thing"), false).await;
}

#[tokio::test]
async fn a_failed_continue_that_stored_its_failure_leaves_a_waiting_message_its_thread() {
    dispatch_an_overtaken_continue(message_received("One more thing"), true).await;
}

#[tokio::test]
async fn a_failed_continue_leaves_a_second_continue_its_thread() {
    dispatch_an_overtaken_continue(continued(), false).await;
}

#[tokio::test]
async fn a_failed_continue_that_stored_its_failure_leaves_a_second_continue_its_thread() {
    dispatch_an_overtaken_continue(continued(), true).await;
}

#[tokio::test]
async fn a_continue_whose_claim_is_refused_settles_the_thread() {
    let (pool, db) = setup_test_db().await;
    let (runs_tx, _runs) = mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(runs_tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_drivers(&db, host, |_| {
        let registry = test_coding_agent_registry();
        vec![registry.get_agent(CodingAgent::Codex).unwrap().clone()]
    })
    .await;
    let bus = &engine.event_bus;
    let thread = seed_coding_thread(bus, None).await;
    start_spawn_dispatch(&engine);

    emit_cc(bus, thread, continued()).await;
    wait_for(&pool, thread, "ResponseAborted").await;
    let cause: String = sqlx::query_scalar(
        "SELECT payload->>'cause' FROM events WHERE thread_id = $1 \
          AND event_type = 'ResponseAborted'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(cause, "stale_settle");
    assert_ne!(status(&pool, thread).await, "running");
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
