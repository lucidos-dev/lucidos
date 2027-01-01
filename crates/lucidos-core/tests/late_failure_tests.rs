mod common;
pub use lucidos_core::{core, engine, ports};

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use lucidos_core::engine::event_bus::late_failure::{admit, FailedRun, RunCheck, RunStart};
use lucidos_core::engine::event_bus::{BusEvent, EventBus};
use lucidos_core::engine::thread_events::{
    AbortCause, CodingAgent, EventChannel, EventMeta, ThreadEvent, WakeMode,
};

use common::{
    message_received, seed_coding_thread, setup_test_db, start_cc_session, teardown_test_db,
};

fn failure() -> ThreadEvent {
    ThreadEvent::ResponseFailed {
        error: "the old run failed".into(),
        spend_cap: None,
        agent_exit: None,
        provider_error: None,
    }
}

fn continued() -> ThreadEvent {
    ThreadEvent::ContinuationRequested {
        reason: "user clicked continue".into(),
    }
}

fn prompt(text: &str, input_event_id: Option<Uuid>) -> ThreadEvent {
    ThreadEvent::CodingAgentPromptSent {
        text: text.into(),
        coding_agent: CodingAgent::ClaudeCode,
        origin: None,
        input_event_id,
    }
}

fn removed(message: Uuid) -> ThreadEvent {
    ThreadEvent::QueuedMessageRemoved {
        removed_message_id: message,
        restore_to_compose: false,
        compose: None,
    }
}

fn answer(text: &str) -> ThreadEvent {
    ThreadEvent::from_stored("ResponseGenerated", serde_json::json!({ "text": text })).unwrap()
}

fn settle() -> ThreadEvent {
    ThreadEvent::ResponseAborted {
        text: String::new(),
        images: vec![],
        model: None,
        reasoning_effort: None,
        cause: AbortCause::StaleSettle,
    }
}

fn cc_meta(request_event_id: Option<Uuid>) -> EventMeta {
    EventMeta {
        channel: Some(EventChannel::CodingAgent),
        request_event_id,
        ..EventMeta::NONE
    }
}

async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: cc_meta(None),
    })
    .await
    .expect("bus accepts the event")
    .expect("event is committed")
    .event_id
}

async fn fail(bus: &EventBus, thread_id: Uuid, starter: Uuid) -> bool {
    bus.emit_run_failure(
        thread_id,
        failure(),
        cc_meta(Some(starter)),
        FailedRun::answering(starter),
    )
    .await
    .unwrap()
}

async fn fail_in_background(bus: &EventBus, thread_id: Uuid, start: RunStart) -> bool {
    bus.emit_run_failure(
        thread_id,
        failure(),
        cc_meta(Some(start.starter())),
        FailedRun::background(start),
    )
    .await
    .unwrap()
}

async fn count(pool: &PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn request_ids(pool: &PgPool, thread_id: Uuid, event_type: &str) -> Vec<Option<String>> {
    sqlx::query_scalar(
        "SELECT payload->>'request_event_id' FROM events \
          WHERE thread_id = $1 AND event_type = $2 ORDER BY sequence",
    )
    .bind(thread_id)
    .bind(event_type)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn status(pool: &PgPool, thread_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn active_children(pool: &PgPool, parent: Uuid) -> i32 {
    sqlx::query_scalar("SELECT active_children_count FROM thread_summaries WHERE thread_id = $1")
        .bind(parent)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn turn_running(pool: &PgPool, thread_id: Uuid) -> bool {
    sqlx::query_scalar("SELECT lifecycle_running FROM thread_turn_states WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Waits until the parent holds `want` of `event_type`, then checks no more arrive.
async fn settles_at(pool: &PgPool, thread_id: Uuid, event_type: &str, want: i64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while count(pool, thread_id, event_type).await < want {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{event_type} never reached {want}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        count(pool, thread_id, event_type).await,
        want,
        "{event_type}"
    );
}

#[tokio::test]
async fn a_newer_run_keeps_its_thread_and_reports_to_the_parent_once() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for newer in [
        continued(),
        message_received("One more thing"),
        prompt("Resolve the conflict", None),
    ] {
        let parent = seed_coding_thread(&bus, None).await;
        let thread = seed_coding_thread(&bus, Some(parent)).await;
        let old = emit(&bus, thread, continued()).await;
        let new = emit(&bus, thread, newer).await;

        assert!(fail(&bus, thread, old).await);
        assert_eq!(count(&pool, thread, "ResponseFailed").await, 0);
        assert_eq!(
            request_ids(&pool, thread, "SupersededRunFailed").await,
            [Some(old.to_string())]
        );
        assert_eq!(status(&pool, thread).await, "running");
        assert!(turn_running(&pool, thread).await);
        assert_eq!(active_children(&pool, parent).await, 1);
        settles_at(&pool, parent, "ChildThreadCompleted", 0).await;

        assert!(!fail(&bus, thread, old).await, "one failure is stored once");
        assert!(fail(&bus, thread, new).await);
        assert_eq!(status(&pool, thread).await, "failed");
        assert_eq!(active_children(&pool, parent).await, 0);
        settles_at(&pool, parent, "ChildThreadCompleted", 1).await;
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn input_the_failed_run_took_in_is_no_newer_run() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for case in ["none", "forwarded", "answered", "removed", "reaction"] {
        let thread = seed_coding_thread(&bus, None).await;
        let old = emit(&bus, thread, continued()).await;
        match case {
            "forwarded" => {
                let message = emit(&bus, thread, message_received("Also this")).await;
                emit(&bus, thread, prompt("Also this", Some(message))).await;
            }
            "answered" => {
                emit(&bus, thread, prompt("", None)).await;
            }
            "removed" => {
                let message = emit(&bus, thread, message_received("Never mind")).await;
                emit(&bus, thread, removed(message)).await;
                assert_eq!(
                    status(&pool, thread).await,
                    "running",
                    "the run still works"
                );
            }
            "reaction" => {
                let mut wake = message_received("reacted");
                if let ThreadEvent::MessageReceived {
                    reaction_event_id, ..
                } = &mut wake
                {
                    *reaction_event_id = Some(old);
                }
                emit(&bus, thread, wake).await;
            }
            _ => {}
        }
        assert!(fail(&bus, thread, old).await, "{case}");
        assert_eq!(count(&pool, thread, "ResponseFailed").await, 1, "{case}");
        assert_eq!(
            count(&pool, thread, "SupersededRunFailed").await,
            0,
            "{case}"
        );
        assert_eq!(status(&pool, thread).await, "failed", "{case}");
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn removing_the_last_waiting_message_ends_a_thread_whose_failure_came_late() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let parent = seed_coding_thread(&bus, None).await;
    let thread = seed_coding_thread(&bus, Some(parent)).await;
    let old = emit(&bus, thread, continued()).await;
    let first = emit(&bus, thread, message_received("One")).await;
    let second = emit(&bus, thread, message_received("Two")).await;
    assert!(fail(&bus, thread, old).await);

    emit(&bus, thread, removed(first)).await;
    assert_eq!(
        status(&pool, thread).await,
        "running",
        "a message still waits"
    );
    assert_eq!(count(&pool, thread, "ResponseFailed").await, 0);

    emit(&bus, thread, removed(second)).await;
    assert_eq!(status(&pool, thread).await, "failed");
    assert_eq!(count(&pool, thread, "SupersededRunFailed").await, 1);
    assert_eq!(
        request_ids(&pool, thread, "ResponseFailed").await,
        [Some(old.to_string())]
    );
    assert_eq!(active_children(&pool, parent).await, 0);
    settles_at(&pool, parent, "ChildThreadCompleted", 1).await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn removing_a_follow_up_after_a_plain_failure_settles_without_a_second_failure() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let old = emit(&bus, thread, continued()).await;
    assert!(fail(&bus, thread, old).await);
    let message = emit(&bus, thread, message_received("Try again")).await;
    assert_eq!(status(&pool, thread).await, "running");

    emit(&bus, thread, removed(message)).await;
    assert_ne!(status(&pool, thread).await, "running");
    assert_eq!(count(&pool, thread, "ResponseFailed").await, 1);
    let cause: String = sqlx::query_scalar(
        "SELECT payload->>'cause' FROM events WHERE thread_id = $1 \
          AND event_type = 'ResponseAborted'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(cause, "stale_settle");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn removing_a_message_leaves_a_newer_run_working() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for case in ["owed", "took-a-message-in", "session-started"] {
        let thread = seed_coding_thread(&bus, None).await;
        let old = emit(&bus, thread, continued()).await;
        let waiting = emit(&bus, thread, message_received("Waiting")).await;
        let other = message_received("Another");
        match case {
            "owed" => {
                emit(&bus, thread, continued()).await;
                assert!(fail(&bus, thread, old).await);
            }
            "took-a-message-in" => {
                let taken = emit(&bus, thread, other).await;
                assert!(fail(&bus, thread, old).await);
                emit(&bus, thread, prompt("Another", Some(taken))).await;
            }
            _ => {
                assert!(fail(&bus, thread, old).await);
                start_cc_session(&bus, thread, "claude-code/newer", None).await;
            }
        }
        emit(&bus, thread, removed(waiting)).await;
        assert_eq!(status(&pool, thread).await, "running", "{case}");
        assert_eq!(count(&pool, thread, "ResponseFailed").await, 0, "{case}");
        assert_eq!(count(&pool, thread, "ResponseAborted").await, 0, "{case}");
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn removing_a_message_leaves_the_failed_runs_own_session_working() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let old = emit(&bus, thread, continued()).await;
    let taken = emit(&bus, thread, message_received("Also this")).await;
    emit(&bus, thread, prompt("Also this", Some(taken))).await;
    assert!(fail(&bus, thread, old).await);
    let read = ThreadEvent::CodingAgentInputRead {
        input_event_id: taken,
        started_turn: true,
        verbatim: false,
    };
    emit(&bus, thread, read).await;
    let waiting = emit(&bus, thread, message_received("Waiting")).await;

    emit(&bus, thread, removed(waiting)).await;
    assert_eq!(status(&pool, thread).await, "running");
    assert_eq!(count(&pool, thread, "ResponseAborted").await, 0);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_settle_writes_nothing_over_a_thread_that_already_ended() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let old = emit(&bus, thread, continued()).await;
    let waiting = emit(&bus, thread, message_received("Waiting")).await;
    assert!(fail(&bus, thread, old).await);
    emit(&bus, thread, removed(waiting)).await;
    assert_eq!(status(&pool, thread).await, "failed");

    let written = bus
        .emit_unless_newer_run(thread, settle(), EventMeta::NONE, RunStart::stored(old))
        .await
        .unwrap();
    assert!(!written);
    assert_eq!(status(&pool, thread).await, "failed");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn removing_a_batch_childs_follow_up_wakes_the_parent() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let parent = seed_coding_thread(&bus, None).await;
    let mut children = Vec::new();
    for _ in 0..2 {
        let child = Uuid::new_v4();
        let mut brief = message_received("work");
        if let ThreadEvent::MessageReceived {
            parent_thread_id,
            wake_mode,
            ..
        } = &mut brief
        {
            *parent_thread_id = Some(parent);
            *wake_mode = Some(WakeMode::WakeWhenAllDone);
        }
        let starter = emit(&bus, child, brief).await;
        start_cc_session(&bus, child, &format!("claude-code/{child}"), None).await;
        children.push((child, starter));
    }
    let [(failed, starter), (sibling, _)] = children[..] else {
        unreachable!()
    };
    assert!(fail(&bus, failed, starter).await);
    settles_at(&pool, parent, "ChildThreadCompleted", 1).await;
    let follow_up = emit(&bus, failed, message_received("Try again")).await;

    emit(&bus, sibling, answer("the sibling's result")).await;
    common::end_coding_turn(&bus, sibling).await;
    settles_at(&pool, parent, "ChildReportFiled", 1).await;
    settles_at(&pool, parent, "ChildThreadCompleted", 1).await;

    emit(&bus, failed, removed(follow_up)).await;
    settles_at(&pool, parent, "ChildThreadCompleted", 2).await;
    assert_eq!(active_children(&pool, parent).await, 0);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_background_report_adds_nothing_to_the_runs_own_failure() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for overtaken in [false, true] {
        let thread = seed_coding_thread(&bus, None).await;
        let old = emit(&bus, thread, continued()).await;
        if overtaken {
            emit(&bus, thread, continued()).await;
        }
        assert!(fail(&bus, thread, old).await);
        assert!(!fail_in_background(&bus, thread, RunStart::stored(old)).await);
        let failures = count(&pool, thread, "ResponseFailed").await
            + count(&pool, thread, "SupersededRunFailed").await;
        assert_eq!(failures, 1);
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_run_that_failed_before_its_starter_was_stored_is_placed_by_sequence() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let start = RunStart::note(&pool, thread, Uuid::new_v4()).await;
    emit(&bus, thread, continued()).await;
    assert!(fail_in_background(&bus, thread, start).await);
    assert_eq!(
        request_ids(&pool, thread, "SupersededRunFailed").await,
        [None],
        "an id that was never stored names no turn"
    );
    assert_eq!(status(&pool, thread).await, "running");

    let alone = seed_coding_thread(&bus, None).await;
    let start = RunStart::note(&pool, alone, Uuid::new_v4()).await;
    assert!(fail_in_background(&bus, alone, start).await);
    assert_eq!(status(&pool, alone).await, "failed");
    pool.close().await;
    teardown_test_db(&db).await;
}

/// Waits until `want` appends queue on a lock behind the test's own transaction.
async fn appends_waiting(pool: &PgPool, want: i64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
              AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting >= want {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{waiting} of {want} wait"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn the_order_under_the_append_lock_decides_how_the_failure_lands() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for continue_first in [true, false] {
        let thread = seed_coding_thread(&bus, None).await;
        let old = emit(&bus, thread, continued()).await;
        let mut lock = pool.begin().await.unwrap();
        EventBus::lock_thread_append(&mut lock, thread)
            .await
            .unwrap();
        let newer = {
            let bus = bus.clone();
            async move {
                emit(&bus, thread, continued()).await;
            }
        };
        let late = {
            let bus = bus.clone();
            async move {
                assert!(fail(&bus, thread, old).await);
            }
        };
        let (first, second) = if continue_first {
            let first = tokio::spawn(newer);
            appends_waiting(&pool, 1).await;
            (first, tokio::spawn(late))
        } else {
            let first = tokio::spawn(late);
            appends_waiting(&pool, 1).await;
            (first, tokio::spawn(newer))
        };
        appends_waiting(&pool, 2).await;
        lock.rollback().await.unwrap();
        first.await.unwrap();
        second.await.unwrap();

        let landed = if continue_first {
            "SupersededRunFailed"
        } else {
            "ResponseFailed"
        };
        assert_eq!(count(&pool, thread, landed).await, 1, "{landed}");
        assert_eq!(status(&pool, thread).await, "running", "{landed}");
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_settle_writes_nothing_over_a_newer_run() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for overtaken in [false, true] {
        let thread = seed_coding_thread(&bus, None).await;
        let old = emit(&bus, thread, continued()).await;
        if overtaken {
            emit(&bus, thread, message_received("One more thing")).await;
        }
        let written = bus
            .emit_unless_newer_run(thread, settle(), EventMeta::NONE, RunStart::stored(old))
            .await
            .unwrap();
        assert_eq!(written, !overtaken);
        assert_eq!(status(&pool, thread).await == "running", overtaken);
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_failed_read_leaves_the_append_usable() {
    let (pool, db) = setup_test_db().await;
    let mut tx = pool.begin().await.unwrap();
    // The check cannot read this table once it is gone. The rollback restores it.
    sqlx::query("ALTER TABLE thread_summaries RENAME TO hidden_summaries")
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut events = vec![(failure(), EventMeta::NONE)];
    let check = RunCheck::Failure(FailedRun::answering(Uuid::new_v4()));
    assert!(admit(&mut tx, Uuid::new_v4(), &check, &mut events)
        .await
        .unwrap());
    assert!(matches!(events[0].0, ThreadEvent::ResponseFailed { .. }));
    sqlx::query("SELECT 1").execute(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    pool.close().await;
    teardown_test_db(&db).await;
}
