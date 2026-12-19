use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use lucidos_core::core::event_subscription::EventSubscription;
use lucidos_core::core::raw_credential_grants::RawCredentialGrantStore;
use lucidos_core::core::store::EventWaitSummary;
use lucidos_core::engine::event_bus_test_support::emit_thread_message;
use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::raw_credential_ask::request_app_access;
use lucidos_engine::engine::thread_events::{AnswerKind, EventMeta, MessageOrigin, ThreadEvent};
use lucidos_engine::engine::worktree_cleanup::{ActiveThreads, EngineActiveThreads};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::test_support::{
    boot_mock_engine, seed_device, setup_test_db, teardown_test_db,
};
use lucidos_event_wait::engine::event_wait::{rebuild_live_waits, LiveWaits};
use lucidos_event_wait::EventWaitServiceImpl;
use sqlx::PgPool;
use uuid::Uuid;

const WAIT_REASON: &str = "waiting for the release change";

async fn live_waits(pool: &PgPool, thread_id: Uuid) -> (i32, Vec<EventWaitSummary>) {
    let (count, waits): (i32, sqlx::types::Json<Vec<EventWaitSummary>>) = sqlx::query_as(
        "SELECT live_event_wait_count, live_event_waits FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        count as usize,
        waits.0.len(),
        "the count and the list are written by one statement and must never disagree"
    );
    (count, waits.0)
}

async fn status_of(pool: &PgPool, thread_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn emit_wait_started(bus: &EventBus, thread_id: Uuid, wait_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::EventWaitStarted {
            background_timing: None,
            wait_id,
            tool_use_id: format!("toolu_{wait_id}"),
            on: vec![EventSubscription {
                event_type: "ChangeProposed".into(),
                condition: None,
            }],
            reason: WAIT_REASON.into(),
            armed_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::hours(1),
            watermark: 0,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

async fn idle_thread_with_wait(bus: &EventBus, pool: &PgPool) -> (Uuid, Uuid) {
    let thread_id = Uuid::new_v4();
    emit_thread_message(bus, thread_id, None, "watch for the release").await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ResponseGenerated {
            text: "subscribing now".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    let wait_id = Uuid::new_v4();
    emit_wait_started(bus, thread_id, wait_id).await;
    assert_eq!(status_of(pool, thread_id).await, "idle");
    (thread_id, wait_id)
}

#[tokio::test]
async fn a_running_background_task_makes_its_thread_active() {
    let (_pool, db_name) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db_name).await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    let tmp = tempfile::tempdir().unwrap();
    let sessions = Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
    let probe = EngineActiveThreads::new(
        sessions,
        engine.bash_background.clone(),
        lucidos_engine::engine::terminal::TerminalRegistry::new(),
    );
    let thread_id = Uuid::new_v4();
    assert!(!probe.is_active(thread_id).await, "nothing running yet");

    let (task_id, _finished) = engine
        .bash_background
        .spawn("sleep 30", 60, tmp.path(), &[], Some(thread_id), None)
        .await
        .expect("spawn");
    assert!(probe.is_active(thread_id).await, "the task is running");
    assert!(
        !probe.is_active(Uuid::new_v4()).await,
        "another thread's task does not count"
    );

    assert!(engine.bash_background.kill(&task_id).await);
    assert!(
        engine
            .bash_background
            .wait_until_finished(&task_id, Duration::from_secs(10))
            .await
    );
    assert!(
        !probe.is_active(thread_id).await,
        "a finished task does not count"
    );

    engine.pool().close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_wait_id_armed_again_after_its_resolution_is_live_in_both_views() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (thread_id, wait_id) = idle_thread_with_wait(&bus, &pool).await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::EventWaitExpired { wait_id },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    assert_eq!(live_waits(&pool, thread_id).await.0, 0);

    emit_wait_started(&bus, thread_id, wait_id).await;

    let (count, waits) = live_waits(&pool, thread_id).await;
    assert_eq!(count, 1, "the re-armed wait is live again");
    assert_eq!(waits[0].wait_id, wait_id);

    let cache = LiveWaits::new();
    rebuild_live_waits(&pool, &cache).await.unwrap();
    let rebuilt: Vec<Uuid> = cache
        .for_thread(thread_id)
        .await
        .iter()
        .map(|w| w.wait_id)
        .collect();
    assert_eq!(
        rebuilt,
        vec![wait_id],
        "the dispatcher's rebuild and the projection must name the same waits"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_non_uuid_domain_row_cannot_break_the_boot_rebuild() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (thread_id, wait_id) = idle_thread_with_wait(&bus, &pool).await;

    sqlx::query(
        "INSERT INTO events (id, event_type, payload, aggregate, aggregate_id) \
         VALUES ($1, 'EventWaitStarted', $2, 'domain', 'EventWaitStarted')",
    )
    .bind(Uuid::new_v4())
    .bind(serde_json::json!({ "summary": "an app made this up" }))
    .execute(&pool)
    .await
    .unwrap();

    let cache = LiveWaits::new();
    let loaded = rebuild_live_waits(&pool, &cache)
        .await
        .expect("a non-uuid domain aggregate_id must not fail the rebuild");

    assert_eq!(loaded, 1, "the real wait is still loaded");
    let rebuilt: Vec<Uuid> = cache
        .for_thread(thread_id)
        .await
        .iter()
        .map(|w| w.wait_id)
        .collect();
    assert_eq!(rebuilt, vec![wait_id]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

fn phone() -> MessageOrigin {
    MessageOrigin::Device {
        device_id: "phone".into(),
    }
}

async fn card_option(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    label: &str,
) -> Option<(String, String)> {
    let row: Option<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT q.payload->>'tool_use_id', q.payload->'options' FROM events q \
         WHERE q.thread_id = $1 AND q.event_type = 'UserQuestionAsked' \
           AND NOT EXISTS (SELECT 1 FROM events a \
                           WHERE a.thread_id = $1 AND a.event_type = 'UserQuestionAnswered' \
                             AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id') \
         ORDER BY q.sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap();
    let (card_id, options) = row?;
    let option_id = options.as_array()?.iter().find(|o| o["label"] == label)?["id"]
        .as_str()?
        .to_string();
    Some((card_id, option_id))
}

async fn tap_when_asked(engine: &Arc<LucidosEngine>, thread_id: Uuid, label: &str) {
    for _ in 0..200 {
        if let Some((card_id, option_id)) = card_option(engine.pool(), thread_id, label).await {
            let answered = lucidos_engine::engine::agent_question::answer_pending_question(
                engine,
                thread_id,
                card_id,
                AnswerKind::Selected { option_id },
                Some(phone()),
            )
            .await;
            assert!(
                matches!(
                    answered,
                    lucidos_engine::engine::agent_question::AnswerResult::Resumed
                ),
                "{answered:?}"
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no card was raised on {thread_id}");
}

#[test]
fn app_retries_share_one_card_and_the_owner_can_grant_it() {
    lucidos_engine::test_support::run_on_engine_runtime(
        "app_retries_share_one_card_and_the_owner_can_grant_it",
        app_card_case,
    );
}

async fn app_card_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    seed_device(&pool, "phone", None, Some("Test iPhone")).await;
    let bus = &engine.event_bus;
    let (first, retry) = tokio::join!(
        request_app_access(bus, "spotify", "music-player", "Music Player"),
        request_app_access(bus, "spotify", "music-player", "Music Player"),
    );
    first.unwrap();
    retry.unwrap();
    let home = lucidos_engine::engine::home_thread::ensure_home_thread(bus, &pool)
        .await
        .unwrap();
    let cards: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type = 'UserQuestionAsked' AND thread_id = $1",
    )
    .bind(home)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(cards, 1, "concurrent retries share a card");
    tap_when_asked(&engine, home, "Always for this app").await;
    assert!(
        RawCredentialGrantStore::app_allowed(&pool, "spotify", "music-player")
            .await
            .unwrap()
    );
    assert!(
        !RawCredentialGrantStore::app_allowed(&pool, "spotify", "another-app")
            .await
            .unwrap()
    );
    let actor: serde_json::Value =
        sqlx::query_scalar("SELECT actor FROM raw_credential_grants WHERE app_id = 'music-player'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(actor.to_string().contains("phone"));
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
