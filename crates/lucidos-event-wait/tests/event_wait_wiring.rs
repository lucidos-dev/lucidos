use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use lucidos_core::core::event_subscription::EventSubscription;
use lucidos_core::core::raw_credential_grants::{
    GrantSubject, GrantTarget, RawCredentialGrantStore,
};
use lucidos_core::core::store::EventWaitSummary;
use lucidos_core::engine::event_bus_test_support::emit_thread_message;
use lucidos_engine::core::NewAppKind;
use lucidos_engine::engine::event_bus::{BusEvent, EmittedEvent, EventBus, SystemEvent};
use lucidos_engine::engine::raw_credential_ask::request_app_access;
use lucidos_engine::engine::raw_credential_cleanup;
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

const APP: &str = "music-player";

struct AppCards {
    engine: Arc<LucidosEngine>,
    _workspace: tempfile::TempDir,
    pool: PgPool,
    db: String,
    home: Uuid,
}

impl AppCards {
    async fn new() -> Self {
        let (pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        EventWaitServiceImpl::register(&engine).await;
        seed_device(&pool, "phone", None, Some("Test iPhone")).await;
        let home =
            lucidos_engine::engine::home_thread::ensure_home_thread(&engine.event_bus, &pool)
                .await
                .unwrap();
        let cards = Self {
            engine,
            _workspace: workspace,
            pool,
            db,
            home,
        };
        cards.create(APP).await;
        cards
    }

    fn app_dir(&self, app_id: &str) -> std::path::PathBuf {
        self.engine.workspace_path().join("data/apps").join(app_id)
    }

    async fn create(&self, app_id: &str) -> EmittedEvent {
        let mut rx = self.engine.event_bus.subscribe();
        self.engine
            .app_manager
            .create_app(
                &self.engine.event_bus,
                app_id,
                "Music Player",
                "Plays music",
                "<h1>",
                NewAppKind::App,
            )
            .await
            .unwrap();
        loop {
            let emitted = rx.recv().await.unwrap();
            if matches!(
                emitted.typed,
                BusEvent::System(SystemEvent::AppCreated { .. })
            ) {
                return emitted;
            }
        }
    }

    async fn delete(&self, app_id: &str) {
        self.engine
            .app_manager
            .delete_app(&self.engine.event_bus, app_id, None)
            .await
            .unwrap();
    }

    fn remove_by_hand(&self, app_id: &str) {
        std::fs::remove_dir_all(self.app_dir(app_id)).unwrap();
    }

    async fn ask(&self, app_id: &str) -> Vec<String> {
        request_app_access(&self.engine.event_bus, "spotify", app_id, "Music Player")
            .await
            .unwrap();
        self.cards(app_id).await
    }

    async fn cards(&self, app_id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT payload->>'tool_use_id' FROM events \
             WHERE event_type IN ('UserQuestionAsked', 'UserQuestionQueued') \
               AND payload->'permission_request'->>'breadth' = $1 \
             GROUP BY 1 ORDER BY min(sequence)",
        )
        .bind(serde_json::to_string(&("app-token", app_id, "spotify")).unwrap())
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn answers(&self, card: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT payload->'answer'->>'kind' FROM events \
             WHERE event_type = 'UserQuestionAnswered' AND payload->>'tool_use_id' = $1",
        )
        .bind(card)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn allow(&self, card: &str) {
        let options: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'options' FROM events WHERE event_type = 'UserQuestionAsked' \
             AND payload->>'tool_use_id' = $1",
        )
        .bind(card)
        .fetch_one(&self.pool)
        .await
        .expect("the card is on screen");
        let option_id = options
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["label"] == "Always for this app")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        lucidos_engine::engine::agent_question::answer_pending_question(
            &self.engine,
            self.home,
            card.to_string(),
            AnswerKind::Selected { option_id },
            Some(phone()),
        )
        .await;
        assert_eq!(self.answers(card).await, ["Selected"]);
    }

    async fn grant(&self, app_id: &str) {
        RawCredentialGrantStore::grant(
            &self.pool,
            &self.engine.event_bus,
            &GrantTarget::Oauth {
                provider: "spotify".into(),
            },
            &GrantSubject::App {
                app_id: app_id.into(),
            },
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
    }

    async fn allowed(&self, app_id: &str) -> bool {
        RawCredentialGrantStore::app_allowed(&self.pool, "spotify", app_id)
            .await
            .unwrap()
    }

    async fn granted_apps(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT app_id FROM raw_credential_grants ORDER BY app_id")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    async fn event(&self, event: SystemEvent) -> EmittedEvent {
        let mut rx = self.engine.event_bus.subscribe();
        self.engine
            .event_bus
            .emit(BusEvent::System(event))
            .await
            .unwrap();
        rx.recv().await.unwrap()
    }

    async fn clean_after(&self, emitted: &EmittedEvent) {
        raw_credential_cleanup::handle_event(&self.engine, emitted).await;
    }

    async fn done(self) {
        self.engine.pool().close().await;
        self.pool.close().await;
        teardown_test_db(&self.db).await;
    }
}

fn unrelated_removal() -> SystemEvent {
    SystemEvent::AppDeleted {
        app_id: "unrelated".into(),
        kind: None,
        actor: None,
    }
}

fn on_engine<F: std::future::Future<Output = ()> + 'static>(name: &'static str, case: fn() -> F) {
    lucidos_engine::test_support::run_on_engine_runtime(name, case);
}

#[test]
fn an_answer_to_a_removed_apps_card_grants_nothing() {
    on_engine(
        "an_answer_to_a_removed_apps_card_grants_nothing",
        stale_answer_case,
    );
}

async fn stale_answer_case() {
    let t = AppCards::new().await;
    let old = t.ask(APP).await.remove(0);
    t.delete(APP).await;
    t.create(APP).await;
    let cards = t.ask(APP).await;
    assert_eq!(cards.len(), 2, "the new app gets a card of its own");
    t.allow(&old).await;
    assert!(!t.allowed(APP).await);
    assert!(t.granted_apps().await.is_empty());
    t.done().await;
}

#[test]
fn a_card_that_was_queued_before_the_removal_grants_nothing() {
    on_engine(
        "a_card_that_was_queued_before_the_removal_grants_nothing",
        queued_card_case,
    );
}

async fn queued_card_case() {
    let t = AppCards::new().await;
    t.create("clock").await;
    let blocker = t.ask("clock").await.remove(0);
    let queued = t.ask(APP).await.remove(0);
    t.delete(APP).await;
    t.create(APP).await;
    t.allow(&blocker).await;
    lucidos_engine::engine::card_queue::release(&t.engine, t.home)
        .await
        .unwrap();
    assert_eq!(
        t.ask(APP).await.len(),
        2,
        "posting it late makes it no newer"
    );
    t.allow(&queued).await;
    assert!(!t.allowed(APP).await);
    assert!(t.allowed("clock").await);
    t.done().await;
}

#[test]
fn an_app_removed_by_hand_and_created_again_starts_with_nothing() {
    on_engine(
        "an_app_removed_by_hand_and_created_again_starts_with_nothing",
        by_hand_case,
    );
}

async fn by_hand_case() {
    let t = AppCards::new().await;
    t.create("clock").await;
    t.grant("clock").await;
    let old = t.ask(APP).await.remove(0);
    for app in [APP, "clock"] {
        t.remove_by_hand(app);
        let created = t.create(app).await;
        t.clean_after(&created).await;
        if app == APP {
            assert_eq!(t.answers(&old).await, ["Superseded"]);
            assert!(
                t.allowed("clock").await,
                "another app's creation ends nothing"
            );
            let cards = t.ask(APP).await;
            assert_eq!(cards.len(), 2);
            t.clean_after(&created).await;
            assert!(
                t.answers(&cards[1]).await.is_empty(),
                "the new app's own card stays"
            );
        }
    }
    assert!(!t.allowed("clock").await);
    assert!(t.granted_apps().await.is_empty());
    t.done().await;
}

#[test]
fn the_start_ends_every_grant_whose_app_is_gone() {
    on_engine("the_start_ends_every_grant_whose_app_is_gone", start_case);
}

async fn start_case() {
    let t = AppCards::new().await;
    for app in ["by-hand", "reused"] {
        t.create(app).await;
        t.grant(app).await;
    }
    t.grant(APP).await;
    let card = t.ask("clock").await.remove(0);
    t.remove_by_hand("by-hand");
    t.delete("reused").await;
    t.create("reused").await;

    let task = raw_credential_cleanup::spawn(t.engine.clone());
    for _ in 0..200 {
        if !t.answers(&card).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    task.abort();
    assert_eq!(t.answers(&card).await, ["Superseded"]);
    assert_eq!(t.granted_apps().await, [APP], "a live app keeps its grant");
    assert!(t.allowed(APP).await);
    let revoked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type = 'RawCredentialAccessRevoked'",
    )
    .fetch_one(&t.pool)
    .await
    .unwrap();
    assert_eq!(revoked, 2, "one event for each revoke");
    t.done().await;
}

#[test]
fn a_folder_that_cannot_be_read_ends_no_grant() {
    on_engine("a_folder_that_cannot_be_read_ends_no_grant", unknown_case);
}

async fn unknown_case() {
    let t = AppCards::new().await;
    t.create("linked").await;
    let target = tempfile::tempdir().unwrap();
    let away = target.path().join("disk");
    std::fs::rename(t.app_dir("linked"), &away).unwrap();
    std::os::unix::fs::symlink(&away, t.app_dir("linked")).unwrap();
    t.grant("linked").await;
    t.grant(APP).await;

    std::fs::rename(&away, target.path().join("unplugged")).unwrap();
    t.clean_after(&t.event(unrelated_removal()).await).await;
    assert_eq!(
        t.granted_apps().await,
        ["linked", APP],
        "a disk that is away"
    );

    let apps = t.engine.workspace_path().join("data/apps");
    let aside = apps.with_extension("aside");
    std::fs::rename(&apps, &aside).unwrap();
    t.clean_after(&t.event(unrelated_removal()).await).await;
    assert_eq!(t.granted_apps().await, ["linked", APP], "no apps folder");

    std::fs::rename(&aside, &apps).unwrap();
    t.remove_by_hand(APP);
    t.clean_after(&t.event(unrelated_removal()).await).await;
    assert_eq!(t.granted_apps().await, ["linked"]);
    t.done().await;
}
