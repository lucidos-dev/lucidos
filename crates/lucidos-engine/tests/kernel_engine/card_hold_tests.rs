use std::time::Duration;

use super::*;
use crate::core::store::thread_hold::may_start_turn;
use crate::engine::agent_host::NoAgentHost;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::permission::{menu, raise_request, Action, RequestCard};
use crate::engine::thread_events::{
    AbortCause, AnswerKind, CancelCause, ChildCompletionStatus, EventChannel, EventMeta,
    MessageOrigin,
};
use crate::engine::{AgentSession, PreEmittedOrigin};
use crate::test_support::{
    boot_mock_engine_with_host, seed_hold, seed_idle_coding_thread, seed_thread_event,
    setup_test_db, teardown_test_db,
};

type RecordedStart = (Option<Uuid>, Option<PreEmittedOrigin>, String);

async fn boot_recording_engine(
    db: &str,
) -> (
    Arc<LucidosEngine>,
    tempfile::TempDir,
    tokio::sync::mpsc::UnboundedReceiver<RecordedStart>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        process_message_tx: Some(tx),
        ..Default::default()
    });
    let (engine, workspace) = boot_mock_engine_with_host(db, host).await;
    (engine, workspace, rx)
}

async fn seed_offered_child_report(bus: &EventBus, thread_id: Uuid, summary: &str) -> Uuid {
    let card = seed_thread_event(
        bus,
        thread_id,
        ThreadEvent::ChildThreadCompleted {
            never_started: false,
            child_terminal_event_id: None,
            child_thread_id: Uuid::new_v4(),
            child_thread_title: Some("child".into()),
            status: ChildCompletionStatus::Success,
            summary: summary.into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        },
    )
    .await;
    seed_thread_event(
        bus,
        thread_id,
        ThreadEvent::ChildReportTakeOffered {
            input_event_id: card,
        },
    )
    .await;
    card
}

async fn raise_card(bus: &EventBus, thread_id: Uuid) -> String {
    let action = Action::CreateWorkspace;
    raise_request(
        bus,
        thread_id,
        RequestCard {
            question: "Create the workspace?".into(),
            header: "Permission",
            action,
            breadth: Some("demo".into()),
            options: menu::options(action, thread_id, "Nothing was created."),
            batch: None,
        },
        EventChannel::CodingAgent,
    )
    .await
    .unwrap()
}

async fn close(bus: &EventBus, thread_id: Uuid, card: &str) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: card.into(),
            answer: AnswerKind::Superseded,
            quiet: true,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

async fn cards_raised(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 \
           AND event_type IN ('UserQuestionAsked', 'UserQuestionQueued')",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_open_card_holds_every_engine_step() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_idle_coding_thread(&bus, None).await;
    let card = raise_card(&bus, thread).await;
    assert!(!may_start_turn(&pool, thread).await);
    assert_eq!(
        cards_raised(&pool, thread).await,
        1,
        "a held step asks nothing"
    );

    close(&bus, thread, &card).await;
    assert!(may_start_turn(&pool, thread).await);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_close_names_the_card_it_closed_once() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_idle_coding_thread(&bus, None).await;
    let card = raise_card(&bus, thread).await;
    let posted: i64 = sqlx::query_scalar(
        "SELECT sequence FROM events WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    close(&bus, thread, &card).await;
    let answered: (i64, serde_json::Value) = sqlx::query_as(
        "SELECT sequence, payload FROM events WHERE thread_id = $1 \
           AND event_type = 'UserQuestionAnswered'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    let event = ThreadEvent::from_stored("UserQuestionAnswered", answered.1).unwrap();
    assert_eq!(
        closed_card_posted_at(&pool, thread, &event, answered.0)
            .await
            .unwrap(),
        Some(posted)
    );
    assert_eq!(
        closed_card_posted_at(&pool, thread, &event, answered.0 + 1)
            .await
            .unwrap(),
        None,
        "nothing was open just before a later event"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn closing_a_card_delivers_a_pre_card_offered_child_report_on_an_idle_thread() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace, mut starts) = boot_recording_engine(&db).await;
    let bus = &engine.event_bus;
    let thread = seed_idle_coding_thread(bus, None).await;
    let offered = seed_offered_child_report(bus, thread, "pre-card report").await;
    // A turn started and finished after the report so `since` is strictly after `offered`.
    seed_thread_event(
        bus,
        thread,
        ThreadEvent::CodingAgentInputRead {
            input_event_id: Uuid::new_v4(),
            started_turn: true,
            verbatim: false,
        },
    )
    .await;
    crate::test_support::end_coding_turn(bus, thread).await;
    let card = raise_card(bus, thread).await;
    close(bus, thread, &card).await;
    let (seq, payload): (i64, serde_json::Value) = sqlx::query_as(
        "SELECT sequence, payload FROM events WHERE thread_id = $1 \
           AND event_type = 'UserQuestionAnswered' ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    let event = ThreadEvent::from_stored("UserQuestionAnswered", payload).unwrap();

    release_held_wakes(&engine, thread, &event, None, seq)
        .await
        .unwrap();

    let (started_thread, origin, text) =
        tokio::time::timeout(Duration::from_secs(2), starts.recv())
            .await
            .expect("idle offer turn spawned")
            .expect("channel open");
    assert_eq!(started_thread, Some(thread));
    assert_eq!(origin, Some(PreEmittedOrigin::EngineReentry(offered)));
    assert!(text.contains("[CHILD THREAD COMPLETED]"), "{text}");
    assert!(text.contains("pre-card report"), "{text}");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn closing_a_card_queues_an_offered_child_report_on_a_live_session_without_duplicating() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace, mut starts) = boot_recording_engine(&db).await;
    let bus = &engine.event_bus;
    let thread = seed_idle_coding_thread(bus, None).await;
    let offered = seed_offered_child_report(bus, thread, "live-session report").await;
    let card = raise_card(bus, thread).await;
    let (session, mut msg_rx) = AgentSession::for_test();
    engine.agent_sessions.lock().await.insert(thread, session);

    close(bus, thread, &card).await;
    let (seq, payload): (i64, serde_json::Value) = sqlx::query_as(
        "SELECT sequence, payload FROM events WHERE thread_id = $1 \
           AND event_type = 'UserQuestionAnswered' ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    let event = ThreadEvent::from_stored("UserQuestionAnswered", payload).unwrap();

    release_held_wakes(&engine, thread, &event, None, seq)
        .await
        .unwrap();

    let queued = msg_rx.try_recv().expect("queued on live session");
    assert_eq!(queued.origin_event_id, Some(offered));
    assert!(queued.text.contains("live-session report"));
    assert!(msg_rx.try_recv().is_err());

    // A second delivery pass while the card is already queued must not duplicate it.
    assert!(deliver_owed_child_report_offers(&engine, thread, true)
        .await
        .unwrap());
    assert!(msg_rx.try_recv().is_err());
    tokio::task::yield_now().await;
    assert!(
        starts.try_recv().is_err(),
        "live session must not spawn an idle turn"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_non_quiet_resumable_answer_on_an_idle_thread_does_not_spawn_a_second_turn() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace, mut starts) = boot_recording_engine(&db).await;
    let bus = &engine.event_bus;
    let thread = seed_idle_coding_thread(bus, None).await;
    let _offered = seed_offered_child_report(bus, thread, "answered after idle").await;
    let card = raise_card(bus, thread).await;
    let answered = ThreadEvent::UserQuestionAnswered {
        compose: None,
        tool_use_id: card,
        answer: AnswerKind::Selected {
            option_id: "approve".into(),
        },
        quiet: false,
    };
    let emitted = bus
        .emit(BusEvent::Thread {
            thread_id: thread,
            event: answered.clone(),
            meta: EventMeta::NONE,
        })
        .await
        .unwrap()
        .expect("persisted");

    release_held_wakes(&engine, thread, &answered, None, emitted.seq)
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        starts.try_recv().is_err(),
        "ensure_resume_after_answer owns the idle resume for a non-quiet answer"
    );
    let continuations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 \
           AND event_type = 'ContinuationRequested'",
    )
    .bind(thread)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    assert_eq!(
        continuations, 0,
        "must not emit a competing reports_requested continuation"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn boot_sweep_wakes_only_cleanly_idle_post_restore_threads_with_unsettled_offers() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace, mut starts) = boot_recording_engine(&db).await;
    let bus = &engine.event_bus;

    // Pre-restore cleanly idle thread: must stay silent on boot.
    let pre_restore = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, pre_restore, "before restore").await;
    let floor: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(sequence), 0) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO snapshot_restore_boundary (singleton, restore_id, snapshot, restored_at, event_sequence) \
         VALUES (TRUE, $1, 'snap-1', now(), $2)",
    )
    .bind(Uuid::new_v4())
    .bind(floor)
    .execute(&pool)
    .await
    .unwrap();

    // 1. Cleanly idle post-restore thread with unsettled offer: must wake.
    let clean_idle = seed_idle_coding_thread(bus, None).await;
    let clean_card = seed_offered_child_report(bus, clean_idle, "clean idle wake").await;

    // 2. Crash-interrupted thread (`ResponseAborted` -> status `failed`): must stand down.
    let crashed = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, crashed, "after crash").await;
    crate::engine::thread_events::emit_response_aborted(
        bus,
        crashed,
        AbortCause::EngineShutdown,
        "interrupted".into(),
        vec![],
        None,
        None,
        EventMeta::NONE,
        "[CardHoldTest] Crash",
    )
    .await;

    // 3. Held thread: must stand down.
    let held = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, held, "held").await;
    seed_hold(bus, held).await;

    // 4. Stopped thread: must stand down.
    let stopped = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, stopped, "stopped").await;
    crate::engine::thread_events::emit_response_canceled(
        bus,
        &pool,
        stopped,
        CancelCause::UserStop,
        String::new(),
        vec![],
        None,
        None,
        EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })),
        "[CardHoldTest] Stop",
    )
    .await;

    // 5. Parked thread (open card): must stand down.
    let parked = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, parked, "parked").await;
    let _ = raise_card(bus, parked).await;

    // 6. Archived thread: must stand down.
    let archived = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, archived, "archived").await;
    seed_thread_event(bus, archived, ThreadEvent::ThreadArchived).await;

    // 7. Discarded thread: must stand down.
    let discarded = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, discarded, "discarded").await;
    sqlx::query("UPDATE thread_summaries SET state = 'discarded' WHERE thread_id = $1")
        .bind(discarded)
        .execute(&pool)
        .await
        .unwrap();

    // 8. Recovering thread (in `recovering_threads`): must stand down.
    let recovering = seed_idle_coding_thread(bus, None).await;
    seed_offered_child_report(bus, recovering, "recovering").await;

    // 9. Settled offer: must stay silent.
    let settled = seed_idle_coding_thread(bus, None).await;
    let settled_card = seed_offered_child_report(bus, settled, "already taken").await;
    seed_thread_event(
        bus,
        settled,
        ThreadEvent::ChildReportTaken {
            input_event_id: settled_card,
        },
    )
    .await;

    let woken = refire_owed_child_report_offers_at_boot(&engine, &[recovering]).await;
    assert_eq!(woken, 1, "only the cleanly idle post-restore thread wakes");

    let (started_thread, origin, text) =
        tokio::time::timeout(Duration::from_secs(2), starts.recv())
            .await
            .expect("boot sweep spawned turn")
            .expect("channel open");
    assert_eq!(started_thread, Some(clean_idle));
    assert_eq!(origin, Some(PreEmittedOrigin::EngineReentry(clean_card)));
    assert!(text.contains("clean idle wake"), "{text}");

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        starts.try_recv().is_err(),
        "no unsafe, pre-restore, or settled thread may wake on boot"
    );
    teardown_test_db(&db).await;
}

fn owner() -> Option<MessageOrigin> {
    Some(MessageOrigin::Device {
        device_id: "test-device".into(),
    })
}

async fn owner_stop(bus: &EventBus, thread_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ResponseCanceled {
            text: String::new(),
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: CancelCause::UserStop,
        },
        meta: EventMeta::with_actor(owner()),
    })
    .await
    .unwrap();
}

/// A parked coding thread with a held message and two reports owed since its card
/// went up: an offered child report and a plain filed one.
async fn parked_with_owed_reports(bus: &EventBus) -> (Uuid, String) {
    let thread = seed_idle_coding_thread(bus, None).await;
    let card = raise_card(bus, thread).await;
    seed_offered_child_report(bus, thread, "report filed while parked").await;
    seed_thread_event(
        bus,
        thread,
        ThreadEvent::ChildReportFiled {
            child_thread_id: Uuid::new_v4(),
            never_started: false,
            child_thread_title: Some("child".into()),
            status: ChildCompletionStatus::Success,
            summary: "plain report".into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        },
    )
    .await;
    seed_thread_event(
        bus,
        thread,
        ThreadEvent::MessageHeld {
            text: "coordinator order".into(),
            user_image_hashes: vec![],
            mode: crate::engine::thread_events::ActorMode::Agent,
            origin: None,
        },
    )
    .await;
    (thread, card)
}

/// Emit the owner's Cancel answer and hand back the exact broadcast the card
/// queue sees, so its actor travels the real path.
async fn owner_cancels(
    bus: &EventBus,
    thread_id: Uuid,
    card: &str,
) -> crate::engine::event_bus::EmittedEvent {
    let mut rx = bus.subscribe();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: card.into(),
            answer: AnswerKind::Canceled,
            quiet: false,
        },
        meta: EventMeta::with_actor(owner()),
    })
    .await
    .unwrap();
    loop {
        let emitted = rx.recv().await.unwrap();
        if matches!(
            &emitted.typed,
            BusEvent::Thread {
                event: ThreadEvent::UserQuestionAnswered { .. },
                ..
            }
        ) {
            return emitted;
        }
    }
}

async fn count(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn assert_nothing_started(
    engine: &Arc<LucidosEngine>,
    thread: Uuid,
    starts: &mut tokio::sync::mpsc::UnboundedReceiver<RecordedStart>,
) {
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(starts.try_recv().is_err(), "a Stop must start no turn");
    let pool = engine.pool();
    assert_eq!(count(pool, thread, "ContinuationRequested").await, 0);
    assert_eq!(count(pool, thread, "HeldMessageReleased").await, 0);
    assert!(
        !may_start_turn(pool, thread).await,
        "the owner's Stop must still hold"
    );
}

#[tokio::test]
async fn stop_on_a_parked_card_requests_no_resume_when_the_card_closes_first() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace, mut starts) = boot_recording_engine(&db).await;
    let bus = &engine.event_bus;
    let (thread, card) = parked_with_owed_reports(bus).await;

    // The incident order: the card queue reacts before the Stop is written.
    let answered = owner_cancels(bus, thread, &card).await;
    crate::engine::card_queue::handle_event(&engine, &answered).await;
    owner_stop(bus, thread).await;

    assert_nothing_started(&engine, thread, &mut starts).await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn stop_on_a_parked_card_holds_when_the_stop_lands_first() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace, mut starts) = boot_recording_engine(&db).await;
    let bus = &engine.event_bus;
    let (thread, card) = parked_with_owed_reports(bus).await;

    owner_stop(bus, thread).await;
    let answered = owner_cancels(bus, thread, &card).await;
    crate::engine::card_queue::handle_event(&engine, &answered).await;

    assert_nothing_started(&engine, thread, &mut starts).await;
    // A later report still wakes nothing while the Stop stands.
    crate::engine::card_hold::hand_over_held_wakes(&engine, thread, 0)
        .await
        .unwrap();
    assert_nothing_started(&engine, thread, &mut starts).await;
    teardown_test_db(&db).await;
}
