use std::sync::Arc;
use std::time::Duration;

use lucidos_engine::engine::agent_host::NoAgentHost;
use lucidos_engine::engine::continuation_reason::{
    OWNER_ALLOWED_START_REASON, USER_CLICKED_CONTINUE_REASON,
};
use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};
use lucidos_engine::test_support::{
    boot_mock_engine_with_host, message_received, seed_coding_thread, setup_test_db,
    teardown_test_db,
};
use lucidos_engine_boot::engine::spawn_request_consumer::start_spawn_dispatch;
use uuid::Uuid;

async fn emit_cc(
    bus: &EventBus,
    thread_id: Uuid,
    event: ThreadEvent,
    request: Option<Uuid>,
) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            request_event_id: request,
            ..EventMeta::NONE
        },
    })
    .await
    .expect("bus accepts the event")
    .expect("event is committed")
    .event_id
}

fn requested(reason: &str) -> ThreadEvent {
    ThreadEvent::ContinuationRequested {
        reason: reason.into(),
    }
}

#[tokio::test]
async fn spawn_dispatch_runs_continue_and_waits_for_a_held_approved_start() {
    let (pool, db) = setup_test_db().await;
    let (tx, mut runs) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let ordinary = seed_coding_thread(bus, None).await;
    let parked = seed_coding_thread(bus, None).await;
    let attempt = emit_cc(bus, parked, message_received("Start this task"), None).await;
    start_spawn_dispatch(&engine);

    let continued = emit_cc(bus, ordinary, requested(USER_CLICKED_CONTINUE_REASON), None).await;
    let limit = Duration::from_secs(10);
    let run = tokio::time::timeout(limit, runs.recv())
        .await
        .expect("dispatcher hands ordinary Continue to the host")
        .unwrap();
    assert_eq!((run.thread_id, run.origin_event_id), (ordinary, continued));
    assert!(!run.input.is_empty());

    let holder = engine.claim_thread_or_refuse(parked).await.unwrap();
    let old_session = holder.entry.msg_tx.clone();
    let waiting = engine.observe_claim_wait(parked);
    let approved = emit_cc(
        bus,
        parked,
        requested(OWNER_ALLOWED_START_REASON),
        Some(attempt),
    )
    .await;
    tokio::time::timeout(limit, waiting.notified())
        .await
        .expect("approved start waits for a Starting claim instead of routing to it");
    assert!(runs.try_recv().is_err());
    drop(holder);

    let run = tokio::time::timeout(limit, runs.recv())
        .await
        .expect("approved start runs after release")
        .unwrap();
    assert_eq!((run.thread_id, run.origin_event_id), (parked, approved));
    assert_eq!(run.input, "Start this task");
    assert!(!run.session.same_channel(&old_session));

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn main_registers_each_moved_startup_worker_once() {
    let source = include_str!("../src/main.rs");
    for call in [
        "start_spawn_dispatch(",
        "todo_consumer::spawn(",
        "change_summary_consumer::spawn(",
        "pending_change_watch::spawn(",
    ] {
        assert_eq!(source.matches(call).count(), 1, "main must call {call}");
    }
}
