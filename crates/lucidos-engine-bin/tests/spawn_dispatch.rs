use std::sync::Arc;
use std::time::Duration;

use lucidos_engine::engine::agent_host::NoAgentHost;
use lucidos_engine::engine::continuation_reason::{
    EFFORT_RESTART_REASON, LANE_MODEL_RETRY_REASON, OWNER_ALLOWED_START_REASON,
    REPORTS_REQUESTED_REASON, USER_CLICKED_CONTINUE_REASON,
};
use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::thread_events::{
    CancelCause, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use lucidos_engine::engine::thread_stop::thread_is_stopped;
use lucidos_engine::test_support::{
    boot_mock_engine_with_host, message_received, seed_coding_thread, seed_idle_coding_thread,
    setup_test_db, teardown_test_db,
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

async fn emit_as(
    bus: &EventBus,
    thread_id: Uuid,
    event: ThreadEvent,
    actor: Option<MessageOrigin>,
) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::with_actor(actor)
        },
    })
    .await
    .expect("bus accepts the event")
    .expect("event is committed")
    .event_id
}

fn owner() -> Option<MessageOrigin> {
    Some(MessageOrigin::Device {
        device_id: "test-device".into(),
    })
}

async fn owner_stop(bus: &EventBus, thread_id: Uuid) {
    let stop = ThreadEvent::ResponseCanceled {
        text: String::new(),
        images: vec![],
        model: None,
        reasoning_effort: None,
        cause: CancelCause::UserStop,
    };
    emit_as(bus, thread_id, stop, owner()).await;
}

async fn count(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Waits for the consumer's own settle: a `ResponseCanceled { UserStop }` under the
/// system actor, distinct from the owner's device Stop.
async fn system_stop_settle(pool: &sqlx::PgPool, thread_id: Uuid) {
    let settled = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM events WHERE thread_id = $1 \
             AND event_type = 'ResponseCanceled' AND payload->>'cause' = 'user_stop' \
             AND payload->'actor'->>'kind' = 'system'",
        )
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while settled().await == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "an automatic continuation over a Stop must settle the thread"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(settled().await, 1, "the settle is written once");
}

async fn status(pool: &sqlx::PgPool, thread_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_automatic_continuation_over_the_owners_stop_settles_and_starts_nothing() {
    let (pool, db) = setup_test_db().await;
    let (tx, mut runs) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let pool_ = engine.pool();
    let idle = seed_coding_thread(bus, None).await;
    let live = seed_coding_thread(bus, None).await;
    owner_stop(bus, idle).await;
    owner_stop(bus, live).await;
    let mut holder = engine.claim_thread_or_refuse(live).await.unwrap();
    start_spawn_dispatch(&engine);

    // The incident: a card hand-over requested reports after the owner's Stop.
    emit_as(bus, idle, requested(REPORTS_REQUESTED_REASON), None).await;
    emit_as(bus, live, requested(REPORTS_REQUESTED_REASON), None).await;
    system_stop_settle(pool_, idle).await;
    system_stop_settle(pool_, live).await;

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(runs.try_recv().is_err(), "a Stop must start no turn");
    assert!(
        holder.entry.msg_rx.try_recv().is_err(),
        "a Stop must send the live run no input"
    );
    for thread in [idle, live] {
        assert_ne!(status(pool_, thread).await, "running");
        assert_eq!(count(pool_, thread, "ContinuationStarted").await, 0);
        assert_eq!(count(pool_, thread, "ResponseAborted").await, 0);
        assert!(
            thread_is_stopped(pool_, thread).await,
            "the system settle must not lift the owner's Stop"
        );
    }
    drop(holder);

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

/// The automatic request re-armed the parent's callback and cleared the stopped flag.
/// The system settle must restore it, so the parent hears "stopped" and does not wake.
#[tokio::test]
async fn a_stopped_child_settled_over_its_stop_stays_a_stopped_child() {
    let (pool, db) = setup_test_db().await;
    let host = Arc::new(NoAgentHost::default());
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let pool_ = engine.pool();
    let parent = seed_coding_thread(bus, None).await;
    let child = seed_coding_thread(bus, Some(parent)).await;
    owner_stop(bus, child).await;
    start_spawn_dispatch(&engine);

    emit_as(bus, child, requested(REPORTS_REQUESTED_REASON), None).await;
    system_stop_settle(pool_, child).await;

    let stopped_child: bool =
        sqlx::query_scalar("SELECT is_stopped_child FROM thread_summaries WHERE thread_id = $1")
            .bind(child)
            .fetch_one(pool_)
            .await
            .unwrap();
    assert!(
        stopped_child,
        "the settle must keep the child a stopped child"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        count(pool_, parent, "ChildThreadCompleted").await,
        0,
        "the parent must not hear a completion for a stopped child"
    );

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

/// A Stop recorded while the consumer waited for the prior session's claim still holds.
#[tokio::test]
async fn a_stop_recorded_during_the_claim_wait_starts_no_turn() {
    let (pool, db) = setup_test_db().await;
    let (tx, mut runs) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let pool_ = engine.pool();
    let thread = seed_coding_thread(bus, None).await;
    // An Apply hold forces the wait. A Starting claim would take the input live instead.
    let holder = engine
        .hold_thread_for_worktree_reset(thread)
        .await
        .unwrap()
        .unwrap();
    let waiting = engine.observe_claim_wait(thread);
    start_spawn_dispatch(&engine);

    emit_as(bus, thread, requested(REPORTS_REQUESTED_REASON), None).await;
    let limit = Duration::from_secs(10);
    tokio::time::timeout(limit, waiting.notified())
        .await
        .expect("the continuation waits for the Apply hold");
    owner_stop(bus, thread).await;
    drop(holder);

    assert!(
        tokio::time::timeout(Duration::from_millis(500), runs.recv())
            .await
            .is_err(),
        "a Stop recorded during the claim wait must start no turn"
    );
    assert_eq!(count(pool_, thread, "ContinuationStarted").await, 0);
    assert_ne!(status(pool_, thread).await, "running");
    assert!(thread_is_stopped(pool_, thread).await);

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

/// A Stop recorded during the wait still holds when the Apply hold passes to a live run.
#[tokio::test]
async fn a_stop_recorded_during_the_claim_wait_routes_no_input_to_the_handed_run() {
    let (pool, db) = setup_test_db().await;
    let host = Arc::new(NoAgentHost::default());
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let pool_ = engine.pool();
    let thread = seed_coding_thread(bus, None).await;
    let hold = engine
        .hold_thread_for_worktree_reset(thread)
        .await
        .unwrap()
        .unwrap();
    let waiting = engine.observe_claim_wait(thread);
    start_spawn_dispatch(&engine);

    emit_as(bus, thread, requested(REPORTS_REQUESTED_REASON), None).await;
    let limit = Duration::from_secs(10);
    tokio::time::timeout(limit, waiting.notified())
        .await
        .expect("the continuation waits for the Apply hold");
    owner_stop(bus, thread).await;
    let mut run = engine.hand_apply_hold_to_run(hold).await;

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        run.entry.msg_rx.try_recv().is_err(),
        "a Stop recorded during the claim wait must route no input to the run"
    );
    assert_eq!(count(pool_, thread, "ContinuationStarted").await, 0);
    assert!(thread_is_stopped(pool_, thread).await);
    drop(run);

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

/// The settle re-reads the Stop under the append lock, so the owner's Continue wins.
#[tokio::test]
async fn a_settle_over_a_stop_writes_nothing_once_the_owner_continued() {
    let (pool, db) = setup_test_db().await;
    let host = Arc::new(NoAgentHost::default());
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let pool_ = engine.pool();
    let stopped = seed_coding_thread(bus, None).await;
    let continued = seed_coding_thread(bus, None).await;
    for thread in [stopped, continued] {
        owner_stop(bus, thread).await;
    }
    emit_as(
        bus,
        continued,
        requested(USER_CLICKED_CONTINUE_REASON),
        owner(),
    )
    .await;
    let settle = || ThreadEvent::ResponseCanceled {
        text: String::new(),
        images: vec![],
        model: None,
        reasoning_effort: None,
        cause: CancelCause::UserStop,
    };
    let system = || EventMeta::with_actor(Some(MessageOrigin::system()));

    assert!(bus
        .emit_while_stopped(stopped, settle(), system())
        .await
        .unwrap());
    assert!(
        !bus.emit_while_stopped(continued, settle(), system())
            .await
            .unwrap(),
        "a settle must not land over the owner's new turn"
    );
    assert_eq!(count(pool_, continued, "ResponseCanceled").await, 1);
    assert_eq!(status(pool_, continued).await, "running");

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn continuations_without_a_standing_stop_still_start_or_route() {
    let (pool, db) = setup_test_db().await;
    let (tx, mut runs) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let pool_ = engine.pool();
    let live = seed_coding_thread(bus, None).await;
    let plain = seed_coding_thread(bus, None).await;
    let resumed = seed_coding_thread(bus, None).await;
    owner_stop(bus, resumed).await;
    let mut holder = engine.claim_thread_or_refuse(live).await.unwrap();
    start_spawn_dispatch(&engine);
    let limit = Duration::from_secs(10);

    // A live run takes an automatic continuation as input and keeps running.
    let routed = emit_as(bus, live, requested(REPORTS_REQUESTED_REASON), None).await;
    let input = tokio::time::timeout(limit, holder.entry.msg_rx.recv())
        .await
        .expect("an unstopped live run receives the continuation")
        .unwrap();
    assert_eq!(input.origin_event_id, Some(routed));
    assert_eq!(count(pool_, live, "ResponseCanceled").await, 0);

    // A non-boundary reason starts a run without opening a resume exchange.
    let effort = emit_as(bus, plain, requested(EFFORT_RESTART_REASON), None).await;
    // The owner's own Continue lifts the Stop and starts a run.
    let continued = emit_as(
        bus,
        resumed,
        requested(USER_CLICKED_CONTINUE_REASON),
        owner(),
    )
    .await;
    let mut started = Vec::new();
    for _ in 0..2 {
        let run = tokio::time::timeout(limit, runs.recv())
            .await
            .expect("an unstopped continuation reaches the host")
            .unwrap();
        started.push((run.thread_id, run.origin_event_id));
    }
    started.sort();
    let mut expected = vec![(plain, effort), (resumed, continued)];
    expected.sort();
    assert_eq!(started, expected);
    assert_eq!(count(pool_, plain, "ContinuationStarted").await, 0);
    assert_eq!(count(pool_, resumed, "ContinuationStarted").await, 1);
    drop(holder);

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

/// The lane retries a run that lost the model. A run the user started meanwhile works on
/// already, so the retry reaches only an idle thread, with the message nobody read.
#[tokio::test]
async fn a_lane_retry_starts_an_idle_thread_and_leaves_a_live_run_alone() {
    let (pool, db) = setup_test_db().await;
    let (tx, mut runs) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let live = seed_coding_thread(bus, None).await;
    let idle = seed_coding_thread(bus, None).await;
    emit_cc(bus, idle, message_received("Also run the tests"), None).await;
    let mut holder = engine.claim_thread_or_refuse(live).await.unwrap();
    start_spawn_dispatch(&engine);

    emit_as(bus, live, requested(LANE_MODEL_RETRY_REASON), None).await;
    let retry = emit_as(bus, idle, requested(LANE_MODEL_RETRY_REASON), None).await;
    let run = tokio::time::timeout(Duration::from_secs(10), runs.recv())
        .await
        .expect("the idle thread starts")
        .unwrap();
    assert_eq!((run.thread_id, run.origin_event_id), (idle, retry));
    assert!(run.input.contains("Also run the tests"), "{}", run.input);

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(holder.entry.msg_rx.try_recv().is_err(), "no input is added");
    assert!(runs.try_recv().is_err(), "no second run starts");
    assert_eq!(
        count(engine.pool(), live, "ContinuationStarted").await,
        0,
        "the live thread shows no resume"
    );
    drop(holder);

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

/// The incident's boot: a clean switch left a never-started resume `running` over the
/// owner's Stop. Boot settles it "stopped". Without a Stop the crash rule holds: an abort
/// that keeps Continue, and nothing auto-runs.
#[tokio::test]
async fn boot_settles_an_unstarted_continuation_over_a_stop_as_stopped() {
    let (pool, db) = setup_test_db().await;
    let (tx, mut runs) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        direct_run_tx: Some(tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let pool_ = engine.pool();
    // The previous engine wrote these, so its in-memory spawn queue died with it.
    let (previous, _rx) = EventBus::new(pool_.clone());
    let stopped = seed_idle_coding_thread(&previous, None).await;
    let unstopped = seed_idle_coding_thread(&previous, None).await;
    owner_stop(&previous, stopped).await;
    emit_as(
        &previous,
        stopped,
        requested(REPORTS_REQUESTED_REASON),
        None,
    )
    .await;
    emit_as(
        &previous,
        unstopped,
        requested(REPORTS_REQUESTED_REASON),
        None,
    )
    .await;
    let idles_before = count(pool_, stopped, "CodingAgentIdled").await;
    for thread in [stopped, unstopped] {
        assert_eq!(status(pool_, thread).await, "running");
    }

    // The recovery passes in `main.rs` order, then the dispatcher.
    let mut stages = lucidos_engine::boot_report::BootStageTimer::start();
    let recovering = lucidos_agent_loop::engine::agent_recovery::recover_orphaned_worktrees(
        &engine,
        &mut stages,
    )
    .await;
    lucidos_chat::engine::chat::recovery::recover_orphaned_threads(&engine, &recovering).await;
    lucidos_agent_loop::engine::agent_recovery::settle_orphaned_live_threads(
        pool_,
        bus,
        &recovering.iter().copied().collect(),
    )
    .await;
    start_spawn_dispatch(&engine);

    system_stop_settle(pool_, stopped).await;
    assert_eq!(count(pool_, stopped, "ResponseAborted").await, 0);
    assert_eq!(
        count(pool_, stopped, "CodingAgentIdled").await,
        idles_before
    );
    assert_ne!(status(pool_, stopped).await, "running");
    assert!(thread_is_stopped(pool_, stopped).await);

    assert_eq!(count(pool_, unstopped, "ResponseAborted").await, 1);
    assert_ne!(status(pool_, unstopped).await, "running");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(runs.try_recv().is_err(), "boot auto-runs no resume");

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
