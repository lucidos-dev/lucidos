use super::common::*;
use super::*;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{
    AbortCause, CancelCause, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::test_support::{message_received, setup_test_db, teardown_test_db};
use uuid::Uuid;

async fn emit_with_id(bus: &EventBus, thread_id: Uuid, event: ThreadEvent, id: Uuid) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta {
            event_id: Some(id),
            ..EventMeta::NONE
        },
    })
    .await
    .expect("event must persist");
    id
}

fn record_anchor(
    threads: &Arc<std::sync::Mutex<HashMap<Uuid, ThreadHandle>>>,
    thread_id: Uuid,
    guard: &ThreadGuard,
    anchor: Uuid,
) {
    crate::engine::record_request_event_id(threads, thread_id, guard.generation(), anchor);
}

fn read_anchor(
    threads: &Arc<std::sync::Mutex<HashMap<Uuid, ThreadHandle>>>,
    thread_id: Uuid,
) -> Option<Uuid> {
    threads
        .lock()
        .unwrap()
        .get(&thread_id)
        .and_then(|h| *h.request_event_id.lock().unwrap())
}

async fn count_of(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE aggregate_id = $1 AND event_type = $2")
        .bind(thread_id.to_string())
        .bind(event_type)
        .fetch_one(pool)
        .await
        .expect("count query")
}

#[tokio::test]
async fn queued_followup_does_not_steal_the_in_flight_anchor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let threads = make_threads();
    let thread_id = Uuid::new_v4();

    let in_flight = emit_with_id(
        &bus,
        thread_id,
        message_received("summarize the tickets"),
        Uuid::new_v4(),
    )
    .await;
    let (_token, _rx2, guard) = register(&threads, thread_id);
    record_anchor(&threads, thread_id, &guard, in_flight);

    let queued = emit_with_id(
        &bus,
        thread_id,
        message_received("actually, only the open ones"),
        Uuid::new_v4(),
    )
    .await;

    assert_eq!(
        crate::engine::session_queries::latest_originating_event_id(
            &pool,
            thread_id,
            crate::engine::thread_events::CHAT_ORIGINATING_EVENT_TYPES,
        )
        .await,
        Some(queued),
        "decoy check: the origin-type query returns the queued follow-up"
    );

    let resolved = crate::engine::in_flight_request_event_id(
        &threads,
        &pool,
        thread_id,
        crate::engine::thread_events::CHAT_ORIGINATING_EVENT_TYPES,
    )
    .await;
    assert_eq!(
        resolved,
        Some(in_flight),
        "the abort must name the turn in flight, not the queued follow-up"
    );

    let turn_meta = EventMeta {
        request_event_id: resolved,
        ..EventMeta::NONE
    };
    crate::engine::thread_events::emit_response_aborted(
        &bus,
        thread_id,
        AbortCause::EngineShutdown,
        String::new(),
        vec![],
        None,
        None,
        EventMeta {
            actor: Some(MessageOrigin::Device {
                device_id: "dev-1".into(),
            }),
            ..turn_meta.clone()
        },
        "[Test] teardown abort",
    )
    .await;
    crate::engine::thread_events::emit_response_canceled(
        &bus,
        &pool,
        thread_id,
        CancelCause::UserStop,
        String::new(),
        vec![],
        None,
        None,
        EventMeta {
            request_event_id: Some(in_flight),
            ..EventMeta::NONE
        },
        "[Test] loop cancel arm",
    )
    .await;

    assert_eq!(
        count_of(&pool, thread_id, "ResponseAborted").await,
        1,
        "the teardown abort is the one terminator for this turn"
    );
    assert_eq!(
        count_of(&pool, thread_id, "ResponseCanceled").await,
        0,
        "no phantom 'Response canceled' boundary: the gate in \
         emit_response_canceled must recognise the abort by request id"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn continuation_started_turn_keeps_its_own_anchor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let threads = make_threads();
    let thread_id = Uuid::new_v4();

    let stale = emit_with_id(
        &bus,
        thread_id,
        message_received("the finished turn"),
        Uuid::new_v4(),
    )
    .await;
    let resumed = emit_with_id(
        &bus,
        thread_id,
        ThreadEvent::ContinuationStarted {
            branch: String::new(),
            origin: None,
            reason: Some(crate::engine::continuation_reason::USER_CLICKED_CONTINUE_REASON.into()),
            resumed_abort_id: None,
        },
        Uuid::new_v4(),
    )
    .await;

    let (_token, _rx2, guard) = register(&threads, thread_id);
    record_anchor(&threads, thread_id, &guard, resumed);

    assert_eq!(
        crate::engine::session_queries::latest_originating_event_id(
            &pool,
            thread_id,
            crate::engine::thread_events::CHAT_ORIGINATING_EVENT_TYPES,
        )
        .await,
        Some(stale),
        "decoy check: ContinuationStarted is absent from the origin-type list, \
         so the query returns the already-finished turn's MessageReceived"
    );

    let resolved = crate::engine::in_flight_request_event_id(
        &threads,
        &pool,
        thread_id,
        crate::engine::thread_events::CHAT_ORIGINATING_EVENT_TYPES,
    )
    .await;
    assert_eq!(
        resolved,
        Some(resumed),
        "a Continue turn anchors on its own ContinuationStarted"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn continuation_requested_turn_keeps_its_own_anchor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let threads = make_threads();
    let thread_id = Uuid::new_v4();

    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: "sid-test".into(),
            branch: "claude-code/test".into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
        meta: EventMeta {
            channel: Some(crate::engine::thread_events::EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await
    .expect("SessionStarted must persist");

    let stale = emit_with_id(
        &bus,
        thread_id,
        message_received("the finished coding-agent turn"),
        Uuid::new_v4(),
    )
    .await;
    let resumed = emit_with_id(
        &bus,
        thread_id,
        ThreadEvent::ContinuationRequested {
            reason: crate::engine::continuation_reason::USER_CLICKED_CONTINUE_REASON.into(),
        },
        Uuid::new_v4(),
    )
    .await;

    let (_token, _rx2, guard) = register(&threads, thread_id);
    record_anchor(&threads, thread_id, &guard, resumed);

    assert_eq!(
        crate::engine::session_queries::latest_originating_event_id(
            &pool,
            thread_id,
            crate::engine::thread_events::CC_ORIGINATING_EVENT_TYPES,
        )
        .await,
        Some(stale),
        "decoy check: ContinuationRequested is absent from the origin-type list"
    );

    let resolved = crate::engine::in_flight_request_event_id(
        &threads,
        &pool,
        thread_id,
        crate::engine::thread_events::CC_ORIGINATING_EVENT_TYPES,
    )
    .await;
    assert_eq!(
        resolved,
        Some(resumed),
        "a coding-agent resume anchors on its own ContinuationRequested"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn falls_back_to_the_origin_type_query_without_a_handle() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let threads = make_threads();
    let thread_id = Uuid::new_v4();

    emit_with_id(&bus, thread_id, message_received("older"), Uuid::new_v4()).await;
    let newest = emit_with_id(&bus, thread_id, message_received("newest"), Uuid::new_v4()).await;

    let resolved = crate::engine::in_flight_request_event_id(
        &threads,
        &pool,
        thread_id,
        crate::engine::thread_events::CHAT_ORIGINATING_EVENT_TYPES,
    )
    .await;
    assert_eq!(
        resolved,
        Some(newest),
        "with no handle the resolver falls back to latest_originating_event_id"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn falls_back_when_the_handle_has_not_recorded_yet() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let threads = make_threads();
    let thread_id = Uuid::new_v4();

    let only = emit_with_id(&bus, thread_id, message_received("hi"), Uuid::new_v4()).await;
    let (_token, _rx2, _guard) = register(&threads, thread_id);

    let resolved = crate::engine::in_flight_request_event_id(
        &threads,
        &pool,
        thread_id,
        crate::engine::thread_events::CHAT_ORIGINATING_EVENT_TYPES,
    )
    .await;
    assert_eq!(resolved, Some(only));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn dropping_the_guard_clears_the_anchor() {
    let threads = make_threads();
    let thread_id = Uuid::new_v4();
    let anchor = Uuid::new_v4();

    let (_token, _rx, guard) = register(&threads, thread_id);
    record_anchor(&threads, thread_id, &guard, anchor);
    assert_eq!(read_anchor(&threads, thread_id), Some(anchor));

    drop(guard);
    assert_eq!(
        read_anchor(&threads, thread_id),
        None,
        "the guard removes the handle, and the anchor goes with it"
    );
}

#[test]
fn a_stale_generation_cannot_overwrite_the_live_anchor() {
    let threads = make_threads();
    let thread_id = Uuid::new_v4();

    let (_token, _rx, evicted_guard) = register(&threads, thread_id);

    threads.lock().unwrap().remove(&thread_id);
    let (_token2, _rx2, live_guard) = register(&threads, thread_id);
    let live_anchor = Uuid::new_v4();
    record_anchor(&threads, thread_id, &live_guard, live_anchor);

    record_anchor(&threads, thread_id, &evicted_guard, Uuid::new_v4());

    assert_eq!(
        read_anchor(&threads, thread_id),
        Some(live_anchor),
        "the generation filter must reject the evicted turn's late write"
    );
}
