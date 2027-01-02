use crate::engine::agent_permission::{
    DedupKey, PermissionAnswer, PermissionEntry, PermissionState,
};
use crate::engine::command_permission::{
    recover_orphan_command_permission_requests, resolve_pending_command_permissions_as_superseded,
    SUPERSEDED_REASON,
};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};
use crate::test_support::{setup_test_db, teardown_test_db};
use sqlx::PgPool;
use std::sync::Mutex;
use uuid::Uuid;

async fn seed_chat_thread(bus: &EventBus, thread_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: crate::test_support::message_received("run a command"),
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

async fn emit_command_request(bus: &EventBus, thread_id: Uuid, request_id: &str) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::CommandPermissionRequested {
            decision_trace: None,
            judge_failure: None,
            request_id: request_id.into(),
            tool_use_id: format!("tu-{request_id}"),
            tool_name: "run_bash".into(),
            command: "curl -X POST https://api.example.com/charge".into(),
            summary: "May perform a mutating HTTP request.".into(),
            grant_head: None,
            grant_offer: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

async fn status_of(pool: &PgPool, thread_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn command_resolved_count(pool: &PgPool, request_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE event_type = 'CommandPermissionResolved' \
           AND payload->>'request_id' = $1",
    )
    .bind(request_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn command_permission_request_waits_then_resolution_clears() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_chat_thread(&bus, thread_id).await;

    emit_command_request(&bus, thread_id, "req-1").await;
    assert_eq!(
        status_of(&pool, thread_id).await,
        "waiting_for_user_answer",
        "CommandPermissionRequested must hold the thread in waiting_for_user_answer"
    );

    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::CommandPermissionResolved {
            standing_deny: None,
            covered_by: None,
            request_id: "req-1".into(),
            allowed: true,
            reason: None,
            persist_scope: None,
            unsaved_scope: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    assert_eq!(
        status_of(&pool, thread_id).await,
        "running",
        "CommandPermissionResolved must clear the waiting status"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn startup_resolves_orphan_command_permission_request() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_chat_thread(&bus, thread_id).await;
    emit_command_request(&bus, thread_id, "req-orphan").await;

    assert_eq!(status_of(&pool, thread_id).await, "waiting_for_user_answer");
    assert_eq!(command_resolved_count(&pool, "req-orphan").await, 0);

    recover_orphan_command_permission_requests(&pool, &bus).await;

    assert_eq!(
        command_resolved_count(&pool, "req-orphan").await,
        1,
        "recovery must emit exactly one Resolved per orphan request"
    );
    assert_eq!(
        status_of(&pool, thread_id).await,
        "running",
        "orphan resolution must clear the waiting status"
    );
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'reason' FROM events \
         WHERE event_type = 'CommandPermissionResolved' AND payload->>'request_id' = 'req-orphan'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        reason.as_deref(),
        Some(crate::engine::agent_permission::RESTART_CLOSED_REASON),
        "the card says a restart closed it, the reason every lane's sweep shares"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn startup_skips_already_resolved_command_permission() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_chat_thread(&bus, thread_id).await;
    emit_command_request(&bus, thread_id, "req-done").await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::CommandPermissionResolved {
            standing_deny: None,
            covered_by: None,
            request_id: "req-done".into(),
            allowed: true,
            reason: None,
            persist_scope: None,
            unsaved_scope: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();

    recover_orphan_command_permission_requests(&pool, &bus).await;

    assert_eq!(
        command_resolved_count(&pool, "req-done").await,
        1,
        "recovery must not duplicate an existing resolution"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn superseded_resolves_pending_command_permission_and_unblocks_waiter() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_chat_thread(&bus, thread_id).await;
    emit_command_request(&bus, thread_id, "req-super").await;

    let pending = Mutex::new(PermissionState::default());
    let mut waiter = {
        let mut state = pending.lock().unwrap();
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        let key: DedupKey = (thread_id, "run_bash".into(), "{}".into());
        state.by_dedup_key.insert(
            key.clone(),
            PermissionEntry {
                grant_offer: Default::default(),
                recheck: None,
                thread_id,
                request_id: "req-super".into(),
                tool_name: "run_bash".into(),
                input: serde_json::json!({}),
                tx,
            },
        );
        state.by_request_id.insert("req-super".into(), key);
        rx
    };

    resolve_pending_command_permissions_as_superseded(&pool, &bus, &pending, thread_id, None).await;

    assert_eq!(
        waiter.recv().await.unwrap(),
        PermissionAnswer::Withdrawn(SUPERSEDED_REASON),
        "supersede must unblock the parked loop without reading as a user deny"
    );
    assert_eq!(command_resolved_count(&pool, "req-super").await, 1);
    assert_eq!(status_of(&pool, thread_id).await, "running");

    pool.close().await;
    teardown_test_db(&db_name).await;
}
