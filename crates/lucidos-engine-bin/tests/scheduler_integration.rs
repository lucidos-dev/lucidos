//! Integration tests exercising `lucidos-scheduler` wired onto `LucidosEngine`
//! and `lucidos-api` (Wave C).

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
#[path = "../src/wiring/scheduler.rs"]
mod scheduler_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/tools.rs"]
mod tools_wiring;

use std::sync::Arc;

use lucidos_engine::engine::thread_events::MessageOrigin;
use lucidos_engine::engine::thread_queue::ThreadQueueRequest;
use lucidos_engine::engine::LucidosEngine;
use lucidos_scheduler::ports::scheduler::{QueueSubmitOutcome, SchedulerQueueBridge};
use lucidos_scheduler::SharedHost;
use uuid::Uuid;

struct DirectSchedulerQueueBridge {
    queue: Arc<lucidos_event_wait::engine::thread_queue::ThreadQueue>,
}

impl DirectSchedulerQueueBridge {
    fn new(queue: Arc<lucidos_event_wait::engine::thread_queue::ThreadQueue>) -> Self {
        Self { queue }
    }
}

#[lucidos_scheduler::async_trait::async_trait]
impl SchedulerQueueBridge for DirectSchedulerQueueBridge {
    async fn submit(
        &self,
        request: ThreadQueueRequest,
        actor: Option<MessageOrigin>,
    ) -> QueueSubmitOutcome {
        let outcome = self.queue.submit(request, actor).await;
        QueueSubmitOutcome {
            entry_id: outcome.entry_id,
            admitted: outcome.admitted,
            position: outcome.position,
            coalesced: outcome.coalesced,
            completion: outcome.completion,
        }
    }

    async fn submit_boot_retry(
        &self,
        request: ThreadQueueRequest,
    ) -> Result<Option<Uuid>, Box<dyn std::error::Error + Send + Sync>> {
        self.queue.submit_boot_retry(request).await
    }

    async fn drop_entry(
        &self,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        self.queue.drop_entry(entry_id, reason, actor).await
    }

    async fn drain(&self) {
        self.queue.drain().await;
    }

    async fn max_event_trigger_depth(&self) -> u32 {
        self.queue.policy().await.max_event_trigger_depth
    }

    async fn record_entry_thread(&self, entry_id: Uuid, thread_id: Uuid) {
        self.queue.record_entry_thread(entry_id, thread_id).await;
    }
}

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

/// INVARIANT: A session's private TMPDIR is a folder the guard never grants, so
/// a folder a test asks to grant lives in the working directory instead.
fn tempdir_outside_shared_temp() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("tempdir")
}

async fn boot_scheduler_engine(db: &str) -> (Arc<LucidosEngine>, SharedHost, tempfile::TempDir) {
    api_threads_wiring::install_test_support();
    let (engine, workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        db,
        Arc::new(agent_host_wiring::EngineAgentHost),
    )
    .await;
    let _event_wait = lucidos_event_wait::EventWaitServiceImpl::register(&engine).await;
    guard_wiring::register(&engine);
    tools_wiring::register(&engine);
    chat_wiring::register(&engine);
    agent_session_wiring::register(&engine);
    agent_loop_wiring::register(&engine);
    lucidos_engine_boot::register(&engine);
    let host = scheduler_wiring::register_scheduler(&engine);
    (engine, host, workspace)
}

mod push_integration {
    use lucidos_engine::core::plain_text::plain_text_body;
    use lucidos_scheduler::ports::notifications::{Notification, PushSubscription, Tap};
    use lucidos_scheduler::scheduler::push::{
        badge_deliveries, build_push_payload_fitted, build_wake_payload_with_plain_body,
        gateway_unread_totals_at, BadgeScope, GATEWAY_TOTAL_TIMEOUT,
    };

    fn sub_with_device(device_id: &str) -> PushSubscription {
        PushSubscription {
            endpoint: format!("https://example.com/push/{}", device_id),
            p256dh: "p256dh-test".into(),
            auth: "auth-test".into(),
            device_id: Some(device_id.into()),
            scope_url: None,
        }
    }

    fn sub_without_device() -> PushSubscription {
        PushSubscription {
            endpoint: "https://example.com/push/anon".into(),
            p256dh: "p256dh-test".into(),
            auth: "auth-test".into(),
            device_id: None,
            scope_url: None,
        }
    }

    #[test]
    fn a_markdown_body_reaches_the_banner_as_plain_text() {
        let n = Notification {
            id: uuid::Uuid::new_v4(),
            task_id: None,
            app_id: None,
            thread_id: None,
            event_id: None,
            title: "Lucidos is asking".into(),
            message: "**The fix is live.**\n\n- **Weight:** normal\n\nWhat next?".into(),
            read: false,
            created_at: chrono::Utc::now(),
            tap: Tap::Modal,
        };
        let plain = plain_text_body(&n.message);
        let payload = build_wake_payload_with_plain_body(None, &n, &plain, None, None, None);
        assert_eq!(
            payload["notification"]["body"],
            "The fix is live.\n\n• Weight: normal\n\nWhat next?"
        );
    }

    #[tokio::test]
    async fn recipient_gateway_totals_reach_normal_and_wake_payloads_without_cross_reader_fallback()
    {
        use axum::{extract::Query, routing::get, Json, Router};
        use std::{
            collections::HashMap,
            sync::{Arc, Mutex},
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let app = Router::new().route(
            "/~/api/v1/control/unread-total",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let seen = seen.clone();
                async move {
                    let id = q
                        .get("recipient-device-id")
                        .expect("every push count selects a recipient");
                    let relayed = q.get("relayed").map(String::as_str) == Some("true");
                    assert!(!relayed || id == "peer:relayed");
                    seen.lock().unwrap().push(id.clone());
                    if id == "slow" {
                        tokio::time::sleep(GATEWAY_TOTAL_TIMEOUT * 3).await;
                    }
                    Json(serde_json::json!({"total": match (id.as_str(), relayed) {
                        ("first", false) => Some(0),
                        ("second", false) => Some(9),
                        ("peer:relayed", true) => Some(7),
                        ("peer:relayed", false) => Some(11),
                        _ => None::<i64>,
                    }}))
                }
            }),
        );
        let server = lucidos_scheduler::lucidos_local_token::test_support::serve_https(app);
        let port = server.port().to_string();
        let mut subs: Vec<_> = [
            "first",
            "second",
            "first",
            "unknown",
            "slow",
            "peer:relayed",
        ]
        .into_iter()
        .map(|id| {
            let mut sub = sub_with_device(id);
            sub.scope_url = Some("http://gateway.test/dev/".into());
            sub
        })
        .collect();
        let mut missing = sub_without_device();
        missing.scope_url = Some("http://gateway.test/dev/".into());
        subs.push(missing);
        let mut relayed = sub_with_device("peer:relayed");
        relayed.scope_url = Some("http://gateway.test/dev@remote/".into());
        subs.push(relayed);
        subs.push(sub_with_device("direct"));
        let started = std::time::Instant::now();
        let totals = gateway_unread_totals_at(&subs, Some(&port)).await;
        assert!(started.elapsed() < GATEWAY_TOTAL_TIMEOUT * 2);
        let mut seen = requests.lock().unwrap().clone();
        seen.sort();
        assert_eq!(
            seen,
            [
                "first",
                "peer:relayed",
                "peer:relayed",
                "second",
                "slow",
                "unknown"
            ]
        );
        assert_eq!(
            totals[&(Some("first".into()), BadgeScope::Gateway)],
            Some(0)
        );
        assert_eq!(
            totals[&(Some("second".into()), BadgeScope::Gateway)],
            Some(9)
        );
        assert_eq!(totals[&(Some("unknown".into()), BadgeScope::Gateway)], None);
        assert_eq!(totals[&(Some("slow".into()), BadgeScope::Gateway)], None);
        let own = [
            ((Some("first".into()), BadgeScope::Gateway), Some(1)),
            ((Some("second".into()), BadgeScope::Gateway), Some(2)),
            ((Some("slow".into()), BadgeScope::Gateway), Some(4)),
            ((Some("direct".into()), BadgeScope::Own), Some(5)),
            ((None, BadgeScope::Own), Some(12)),
        ]
        .into_iter()
        .collect();
        let notification = Notification {
            id: uuid::Uuid::new_v4(),
            task_id: None,
            app_id: None,
            thread_id: None,
            event_id: None,
            title: "Hi".into(),
            message: "Body".into(),
            read: false,
            created_at: chrono::Utc::now(),
            tap: Tap::Modal,
        };
        let plain = plain_text_body(&notification.message);
        for wake in [false, true] {
            let deliveries = badge_deliveries(subs.clone(), &own, &totals, |sub, badge| {
                if wake {
                    build_wake_payload_with_plain_body(
                        None,
                        &notification,
                        &plain,
                        sub.scope_url.as_deref(),
                        badge,
                        None,
                    )
                } else {
                    build_push_payload_fitted(
                        None,
                        "Hi",
                        "Body",
                        None,
                        None,
                        None,
                        None,
                        &Tap::Modal,
                        sub.scope_url.as_deref(),
                        badge,
                        None,
                    )
                }
            });
            let values: Vec<_> = deliveries
                .iter()
                .map(|(_, body)| {
                    serde_json::from_str::<serde_json::Value>(body).unwrap()["app_badge"].clone()
                })
                .collect();
            assert_eq!(
                values,
                vec![
                    serde_json::json!(0),
                    serde_json::json!(9),
                    serde_json::json!(0),
                    serde_json::Value::Null,
                    serde_json::json!(4),
                    serde_json::json!(11),
                    serde_json::Value::Null,
                    serde_json::json!(7),
                    serde_json::json!(5)
                ]
            );
        }
        assert!(gateway_unread_totals_at(&subs, None).await.is_empty());
        server.abort();
    }
}

mod cut_fires_integration {
    use std::sync::Arc;

    use lucidos_engine::engine::event_bus::{BusEvent, EventBus, SystemEvent};
    use lucidos_engine::engine::thread_events::{
        emit_response_aborted, AbortCause, EventChannel, EventMeta, FireRetry, MessageOrigin,
        RetrySkipReason, ThreadEvent,
    };
    use lucidos_engine::test_support::teardown_test_db;
    use lucidos_engine::triggers::{TriggerConfig, TriggerRunStatus};
    use lucidos_event_wait::engine::thread_queue::{
        CapacityPolicy, ThreadQueue, ThreadQueueRequest,
    };
    use lucidos_scheduler::ports::scheduler::record_trigger_executed_at;
    use lucidos_scheduler::scheduler::cut_fires::{
        failure_stamp_needed, find_cut_fires, notify_cut_fire, prepare_retry, rebuild_request,
        report_cut_fire, CutFire,
    };
    use serde_json::json;
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::setup_test_db;
    use crate::DirectSchedulerQueueBridge as EngineSchedulerQueueBridge;

    fn boot_queue(pool: &PgPool, bus: &EventBus) -> Arc<ThreadQueue> {
        let queue = Arc::new(ThreadQueue::new(
            pool.clone(),
            bus.clone(),
            Arc::default(),
            std::path::PathBuf::new(),
            Arc::default(),
            CapacityPolicy::default(),
            Arc::default(),
        ));
        queue.begin_boot_recovery();
        queue
    }

    fn test_config() -> TriggerConfig {
        TriggerConfig::from_created_payload(&json!({
            "trigger_id": "cut-fire",
            "name": "Nightly report",
            "run": {"type": "intent", "intent": "Prepare a report"},
            "timezone": "UTC",
        }))
        .unwrap()
    }

    async fn emit(bus: &EventBus, thread: Uuid, kind: &str, payload: serde_json::Value) {
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::from_stored(kind, payload).unwrap(),
            meta: EventMeta {
                channel: Some(EventChannel::Trigger),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
    }

    async fn start(bus: &EventBus, thread: Uuid, review: bool) {
        emit(
            bus,
            thread,
            "TriggerStarted",
            json!({
                "trigger_id": "cut-fire",
                "trigger_name": "Nightly report",
                "go_to_review": review,
            }),
        )
        .await;
    }

    async fn abort(bus: &EventBus, thread: Uuid, cause: AbortCause, device: bool) {
        emit_response_aborted(
            bus,
            thread,
            cause,
            "Interrupted".into(),
            vec![],
            None,
            None,
            EventMeta {
                actor: Some(if device {
                    MessageOrigin::Device {
                        device_id: "test-device".into(),
                    }
                } else {
                    MessageOrigin::system()
                }),
                ..EventMeta::NONE
            },
            "[Test] cut fire",
        )
        .await;
    }

    async fn seed_request(bus: &EventBus, thread: Uuid, request: ThreadQueueRequest) {
        let entry_id = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::ThreadQueued {
            entry_id,
            kind: request.kind(),
            trigger_id: Some("cut-fire".into()),
            trigger_name: None,
            thread_id: None,
            summary: "Report".into(),
            request: serde_json::to_value(request).unwrap(),
            requeued: false,
            actor: None,
        }))
        .await
        .unwrap();
        bus.emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
            entry_id,
            thread_id: Some(thread),
            actor: None,
        }))
        .await
        .unwrap();
        bus.emit(BusEvent::System(SystemEvent::ThreadQueueCompleted {
            entry_id,
        }))
        .await
        .unwrap();
    }

    async fn cut_with_request(pool: &PgPool, bus: &EventBus, event: bool) -> CutFire {
        let thread = Uuid::new_v4();
        let request = if event {
            ThreadQueueRequest::EventTrigger {
                retry_of: None,
                trigger_id: "cut-fire".into(),
                event_type: "ReportRequested".into(),
                event_payload: json!({"summary": "Generate report", "count": 3}),
                depth: 2,
                origin_thread_id: Some(Uuid::new_v4()),
                source_event_id: Some(Uuid::new_v4()),
            }
        } else {
            ThreadQueueRequest::Cron {
                trigger_id: "cut-fire".into(),
                retry_of: None,
            }
        };
        seed_request(bus, thread, request).await;
        start(bus, thread, false).await;
        abort(bus, thread, AbortCause::RecoveryAfterRestart, false).await;
        find_cut_fires(pool).await.unwrap().pop().unwrap()
    }

    async fn finish_report(pool: &PgPool, bus: &EventBus, fire: &CutFire, retry: FireRetry) {
        if failure_stamp_needed(pool, fire).await.unwrap() {
            record_trigger_executed_at(
                bus,
                &std::sync::RwLock::default(),
                &fire.trigger_id,
                TriggerRunStatus::Failed,
                fire.started_at,
            )
            .await
            .unwrap();
        }
        report_cut_fire(pool, bus, fire, retry, None).await.unwrap();
    }

    #[tokio::test]
    async fn reporting_resumes_after_every_durable_step_without_duplicates() {
        for crash_after in 0..=4 {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let queue = boot_queue(&pool, &bus);
            let queue_bridge = EngineSchedulerQueueBridge::new(queue.clone());
            let mut fire = cut_with_request(&pool, &bus, true).await;
            fire.trigger_name = "Long trigger name ".repeat(200);
            sqlx::query(
                "UPDATE events SET payload = jsonb_set(payload, '{trigger_name}', $2) WHERE id = $1",
            )
            .bind(fire.fire_event_id)
            .bind(json!(fire.trigger_name))
            .execute(&pool)
            .await
            .unwrap();
            let config = test_config();
            let original =
                serde_json::to_value(rebuild_request(&pool, &fire).await.unwrap().unwrap())
                    .unwrap();
            if crash_after > 0 {
                let retry = prepare_retry(&pool, &queue_bridge, Some(&config), &fire)
                    .await
                    .unwrap();
                assert!(matches!(retry, FireRetry::Queued { .. }));
                if crash_after > 1 {
                    record_trigger_executed_at(
                        &bus,
                        &std::sync::RwLock::default(),
                        &fire.trigger_id,
                        TriggerRunStatus::Failed,
                        fire.started_at,
                    )
                    .await
                    .unwrap();
                }
                if crash_after > 2 {
                    notify_cut_fire(&pool, &bus, &fire, &retry).await.unwrap();
                }
                if crash_after > 3 {
                    report_cut_fire(&pool, &bus, &fire, retry, None)
                        .await
                        .unwrap();
                }
            }
            let next_queue = boot_queue(&pool, &bus);
            next_queue.recover_persisted_entries().await;
            let next_bridge = EngineSchedulerQueueBridge::new(next_queue.clone());
            for candidate in find_cut_fires(&pool).await.unwrap() {
                let retry = prepare_retry(&pool, &next_bridge, Some(&config), &candidate)
                    .await
                    .unwrap();
                finish_report(&pool, &bus, &candidate, retry).await;
            }
            assert!(find_cut_fires(&pool).await.unwrap().is_empty());
            let counts: (i64, i64, i64, i64) = sqlx::query_as(
                "SELECT \
                 (SELECT count(*) FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->'request' ? 'retry_of'), \
                 (SELECT count(*) FROM events WHERE event_type = 'TriggerExecuted'), \
                 (SELECT count(*) FROM events WHERE event_type = 'NotificationCreated'), \
                 (SELECT count(*) FROM events WHERE event_type = 'TriggerRunInterrupted')",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(counts, (1, 1, 1, 1), "crash after step {crash_after}");
            let queued: serde_json::Value =
                sqlx::query_scalar("SELECT request FROM thread_queue WHERE request ? 'retry_of'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let mut expected = original;
            expected["retry_of"] = queued["retry_of"].clone();
            assert_eq!(queued, expected, "event request context survives exactly");
            let status: String =
                sqlx::query_scalar("SELECT status FROM thread_queue WHERE request ? 'retry_of'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                status, "queued",
                "boot never admits or waits for completion"
            );
            pool.close().await;
            teardown_test_db(&db).await;
        }
    }

    #[tokio::test]
    async fn cron_coalesces_both_before_and_after_retry_submission() {
        for existing in [false, true] {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let queue = boot_queue(&pool, &bus);
            let queue_bridge = EngineSchedulerQueueBridge::new(queue.clone());
            let fire = cut_with_request(&pool, &bus, false).await;
            let request = || ThreadQueueRequest::Cron {
                trigger_id: "cut-fire".into(),
                retry_of: None,
            };
            if existing {
                assert!(queue.submit_boot_retry(request()).await.unwrap().is_some());
            }
            let retry = prepare_retry(&pool, &queue_bridge, Some(&test_config()), &fire)
                .await
                .unwrap();
            if existing {
                assert_eq!(
                    retry,
                    FireRetry::Skipped {
                        reason: RetrySkipReason::AlreadyQueued
                    }
                );
            } else {
                assert!(matches!(retry, FireRetry::Queued { .. }));
                assert!(queue.submit_boot_retry(request()).await.unwrap().is_none());
            }
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_queue")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 1);
            pool.close().await;
            teardown_test_db(&db).await;
        }
    }

    #[tokio::test]
    async fn a_cut_retry_is_reported_but_never_retried_across_more_boots() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let queue = boot_queue(&pool, &bus);
        let queue_bridge = EngineSchedulerQueueBridge::new(queue.clone());
        let original = cut_with_request(&pool, &bus, true).await;
        let retry = prepare_retry(&pool, &queue_bridge, Some(&test_config()), &original)
            .await
            .unwrap();
        finish_report(&pool, &bus, &original, retry).await;
        let (entry_id, request_json): (Uuid, serde_json::Value) =
            sqlx::query_as("SELECT id, request FROM thread_queue")
                .fetch_one(&pool)
                .await
                .unwrap();
        let retry_thread = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
            entry_id,
            thread_id: Some(retry_thread),
            actor: None,
        }))
        .await
        .unwrap();
        emit(
            &bus,
            retry_thread,
            "TriggerStarted",
            json!({
                "trigger_id": "cut-fire",
                "trigger_name": "Nightly report",
                "retry_of": request_json["retry_of"],
            }),
        )
        .await;
        abort(&bus, retry_thread, AbortCause::RecoveryAfterRestart, false).await;
        let retry_queued_before: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->'request' ? 'retry_of'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(retry_queued_before, 1);
        for boot in 0..3 {
            let next = boot_queue(&pool, &bus);
            let next_bridge = EngineSchedulerQueueBridge::new(next);
            let fires = find_cut_fires(&pool).await.unwrap();
            assert_eq!(fires.len(), usize::from(boot == 0));
            for fire in fires {
                assert!(fire.already_retried);
                let outcome = prepare_retry(&pool, &next_bridge, Some(&test_config()), &fire)
                    .await
                    .unwrap();
                assert_eq!(
                    outcome,
                    FireRetry::Skipped {
                        reason: RetrySkipReason::AlreadyRetried
                    }
                );
                finish_report(&pool, &bus, &fire, outcome).await;
            }
        }
        let retry_queued_after: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->'request' ? 'retry_of'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(retry_queued_after, retry_queued_before);
        let notices: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'NotificationCreated'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(notices, 2);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

mod task_runner_integration {
    use std::collections::HashMap;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    use lucidos_engine::engine::event_bus::EventBus;
    use lucidos_engine::test_support::teardown_test_db;
    use lucidos_event_wait::engine::thread_queue::{
        CapacityPolicy, ExecutableEntry, ThreadQueue, ThreadQueueExecutor,
    };
    use lucidos_scheduler::scheduler::{
        cancel_tracked_task, fire_scheduled_slot, SlotEnd, TrackedTask,
    };
    use lucidos_scheduler::tokio_util::sync::CancellationToken;
    use tokio::sync::RwLock;

    use crate::setup_test_db;
    use crate::DirectSchedulerQueueBridge as EngineSchedulerQueueBridge;

    struct ParkedRunExecutor {
        gate: tokio::sync::Semaphore,
        entered: tokio::sync::mpsc::UnboundedSender<()>,
        finished: tokio::sync::mpsc::UnboundedSender<()>,
    }

    #[lucidos_scheduler::async_trait::async_trait]
    impl ThreadQueueExecutor for ParkedRunExecutor {
        async fn execute(
            &self,
            _entry: ExecutableEntry,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let _ = self.entered.send(());
            self.gate.acquire().await.expect("gate open").forget();
            let _ = self.finished.send(());
            Ok(())
        }
    }

    #[tokio::test]
    async fn stopping_runners_drops_a_queued_fire_and_leaves_an_admitted_run_alone() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
        let (finished_tx, mut finished) = tokio::sync::mpsc::unbounded_channel();
        let executor = Arc::new(ParkedRunExecutor {
            gate: tokio::sync::Semaphore::new(0),
            entered: entered_tx,
            finished: finished_tx,
        });
        let queue = Arc::new(ThreadQueue::new(
            pool.clone(),
            bus,
            Arc::new(std::sync::RwLock::new(HashMap::new())),
            workspace.path().to_path_buf(),
            Arc::new(tokio::sync::Mutex::new(())),
            CapacityPolicy {
                max_concurrent_total: 1,
                ..Default::default()
            },
            Arc::new(AtomicBool::new(false)),
        ));
        queue.set_executor(executor.clone());

        let runner_token = CancellationToken::new();
        let (slot_tx, slot) = tokio::sync::oneshot::channel();
        let slot_handle = tokio::spawn({
            let (queue, token) = (queue.clone(), runner_token.clone());
            async move {
                let bridge = EngineSchedulerQueueBridge::new(queue);
                slot_tx
                    .send(
                        fire_scheduled_slot(&bridge, "save-mid-run", "Save mid run", &token).await,
                    )
                    .unwrap();
            }
        });
        entered.recv().await.expect("the run was admitted");

        let queued_token = CancellationToken::new();
        let (queued_tx, queued_slot) = tokio::sync::oneshot::channel();
        let queued_handle = tokio::spawn({
            let (queue, token) = (queue.clone(), queued_token.clone());
            async move {
                let bridge = EngineSchedulerQueueBridge::new(queue);
                queued_tx
                    .send(fire_scheduled_slot(&bridge, "queued-save", "Queued save", &token).await)
                    .unwrap();
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if queue.snapshot().await.unwrap().entries.iter().any(|entry| {
                    entry.trigger_id.as_deref() == Some("queued-save") && entry.status == "queued"
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the second fire must be queued before stopping its runner");

        let tracked = Arc::new(RwLock::new(HashMap::new()));
        for (token, slot_handle) in [(runner_token, slot_handle), (queued_token, queued_handle)] {
            let task_id = uuid::Uuid::new_v4();
            tracked.write().await.insert(
                task_id,
                TrackedTask {
                    handle: slot_handle,
                    task_name: "Saved trigger".to_string(),
                    cancel_token: token,
                    schedule: vec![],
                    timezone: "UTC".to_string(),
                },
            );
            cancel_tracked_task(&tracked, task_id).await;
        }
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), queued_slot)
                .await
                .expect("the queued runner stops promptly")
                .unwrap(),
            SlotEnd::RunnerStopped
        );
        assert!(
            queue
                .snapshot()
                .await
                .unwrap()
                .entries
                .iter()
                .all(|entry| entry.trigger_id.as_deref() != Some("queued-save")),
            "stopping the runner must drop its queued scheduled fire"
        );

        let slot_end = tokio::time::timeout(std::time::Duration::from_secs(5), slot)
            .await
            .expect("the runner stops waiting promptly")
            .unwrap();
        assert_eq!(slot_end, SlotEnd::RunnerStopped);

        assert!(
            finished.try_recv().is_err(),
            "the run is still in flight after its runner stopped"
        );
        executor.gate.add_permits(1);
        finished.recv().await.expect("the run finished");

        pool.close().await;
        teardown_test_db(&db).await;
    }
}

mod user_tasks_integration {
    use lucidos_engine::core::shell::BashDirectoryResolution;
    use lucidos_engine::engine::agent_question::{
        answer_pending_question, resolve_pending_question_as_canceled, AnswerResult,
    };
    use lucidos_engine::engine::command_guard::{GuardDecision, TriggerCommandBlocked};
    use lucidos_engine::engine::command_permission::CommandGuardCtx;
    use lucidos_engine::engine::event_bus::{BusEvent, SystemEvent};
    use lucidos_engine::engine::permission::menu::{
        ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL, DONT_ALLOW_LABEL,
    };
    use lucidos_engine::engine::permission::tool_grants::AnsweredBy;
    use lucidos_engine::engine::permission::{
        card_request, standing_deny, Holder, PermissionChoice,
    };
    use lucidos_engine::engine::thread_events::permission::batch::TriggerModelPick;
    use lucidos_engine::engine::thread_events::permission::batch::{BatchItem, BatchItemOutcome};
    use lucidos_engine::engine::thread_events::permission::{JudgedCommand, RecheckOutcome};
    use lucidos_engine::engine::thread_events::{
        AnswerKind, CancelCause, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
        TriggerInvocation,
    };
    use lucidos_engine::engine::thread_queue::{OverflowPolicy, ThreadQueueRequest};
    use lucidos_engine::engine::trigger_writes::TriggerWrite;
    use lucidos_engine::engine::types::SharedEngine;
    use lucidos_engine::gateway_users::Reader;
    use lucidos_engine::scheduler::notifications::{default_tap, NavigateTarget, NavigateUi, Tap};
    use lucidos_engine::scheduler::user_tasks::{
        answered_park, in_trigger_run, AnsweredPark, TriggerModelFailure, TriggerRunGrants,
    };
    use lucidos_engine::scheduler::user_tasks::{BlockedCommand, BlockedGrant};
    use lucidos_engine::test_support::{
        in_engine_child, seed_coding_thread, seed_thread_event, teardown_test_db,
    };
    use lucidos_engine::triggers::config::TriggerProgramGrant;
    use lucidos_engine::triggers::folder_grant::{
        script_refusal_thread_events, TriggerFolderGrant,
    };
    use lucidos_engine::triggers::TriggerConfig;
    use lucidos_guard::engine::command_recheck::{
        parked_commands, record_recheck, trigger_still_waits_for, RecheckCause,
    };
    use lucidos_scheduler::scheduler::user_tasks::{
        execute_user_task, notify_blocked_trigger, notify_blocked_trigger_failure,
        park_failed_model_run, raise_finished_script_refusal, refresh_trigger_waiting,
        retry_parked_model_runs, BlockedRun,
    };
    use lucidos_scheduler::SharedHost;
    use serde_json::json;
    use uuid::Uuid;

    use crate::{boot_scheduler_engine, setup_test_db, tempdir_outside_shared_temp};

    async fn handle_delayed_script_failure(
        engine: &SharedEngine,
        thread_id: Uuid,
        events: &mut tokio::sync::broadcast::Receiver<
            lucidos_engine::engine::event_bus::EmittedEvent,
        >,
    ) {
        let failure = loop {
            let emitted = events
                .try_recv()
                .expect("the script failure was already emitted");
            if matches!(&emitted.typed, BusEvent::Thread {
                thread_id: id,
                event: ThreadEvent::ResponseFailed { .. },
                ..
            } if *id == thread_id)
            {
                break emitted;
            }
        };
        lucidos_engine::engine::card_queue::handle_event(engine, &failure).await;
        let status: String =
            sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_one(engine.pool())
                .await
                .unwrap();
        assert_eq!(status, "waiting_for_user_answer");
    }

    #[tokio::test]
    async fn trigger_grant_card_retries_the_original_event_once() {
        assert_trigger_grant_retry("trigger_grant_card_retries_the_original_event_once", false)
            .await;
    }

    #[tokio::test]
    async fn trigger_folder_grant_card_retries_the_original_event_once() {
        assert_trigger_grant_retry(
            "trigger_folder_grant_card_retries_the_original_event_once",
            true,
        )
        .await;
    }

    async fn assert_trigger_grant_retry(test_name: &str, use_folder: bool) {
        let test_path = format!("{}::{test_name}", module_path!());
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, host, _workspace) = boot_scheduler_engine(&db).await;
        let outside = tempdir_outside_shared_temp();
        let folder = use_folder
            .then(|| TriggerFolderGrant::inspect(outside.path(), engine.workspace_path()).unwrap());
        let bus = &engine.event_bus;
        let trigger_id = Uuid::new_v4().to_string();
        engine
            .trigger_registry_writer()
            .write(
                TriggerWrite::Created,
                &trigger_id,
                json!({
                    "trigger_id": trigger_id,
                    "name": "Event trigger",
                    "run": { "type": "intent", "intent": "Handle the test event" }
                }),
                None,
            )
            .await
            .unwrap();
        let config = engine.trigger_configs.read().unwrap()[&trigger_id].clone();
        let thread_id = seed_coding_thread(bus, None).await;
        let request = ThreadQueueRequest::EventTrigger {
            retry_of: None,
            trigger_id: trigger_id.clone(),
            event_type: "ExampleReceived".into(),
            event_payload: json!({ "value": [1, 2, 3] }),
            depth: 2,
            origin_thread_id: Some(Uuid::new_v4()),
            source_event_id: Some(Uuid::new_v4()),
        };
        engine.thread_queue.begin_boot_recovery();
        let first = engine.thread_queue.submit(request.clone(), None).await;
        assert!(!first.admitted && first.position > 0);
        engine
            .thread_queue
            .drop_entry(first.entry_id, "test fire finished", None)
            .await
            .unwrap();
        let mut policy = engine.thread_queue.policy().await;
        policy.max_queued_per_trigger = 1;
        policy.overflow = OverflowPolicy::DropOldest;
        engine.thread_queue.set_policy(policy, None).await.unwrap();
        let waiting = engine.thread_queue.submit(request.clone(), None).await;
        assert!(waiting.position > 0);
        let mut delayed = bus.subscribe();
        seed_thread_event(
            bus,
            thread_id,
            ThreadEvent::ResponseFailed {
                error: "A command needs a program grant".into(),
                spend_cap: None,
                agent_exit: None,
                provider_error: None,
            },
        )
        .await;
        notify_blocked_trigger(
            &host,
            &config,
            BlockedRun::Script {
                queue_entry_id: first.entry_id,
                finished: false,
            },
            &TriggerCommandBlocked {
                judge_failure: None,
                saved_deny_reason: None,
                reason: "A command needs a program grant".into(),
                grant: match folder.clone() {
                    Some(folder) => BlockedGrant::Folder(folder),
                    None => BlockedGrant::Program("Python".into()),
                },
                thread_id,
            },
        )
        .await
        .unwrap();

        let (event_id, card_id): (Uuid, String) = sqlx::query_as(
            "SELECT id, payload->>'tool_use_id' FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        handle_delayed_script_failure(&engine, thread_id, &mut delayed).await;
        let (linked_event, tap): (Option<Uuid>, serde_json::Value) =
            sqlx::query_as("SELECT event_id, tap FROM notifications WHERE task_id = $1::uuid")
                .bind(&trigger_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(linked_event, Some(event_id));
        assert_eq!(
            tap,
            serde_json::to_value(default_tap(Some(thread_id), Some(event_id))).unwrap()
        );
        let card = card_request(&pool, thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let (option_id, _) = card
            .choices
            .iter()
            .find(|(_, choice)| matches!(choice, PermissionChoice::Grant { .. }))
            .unwrap();
        let answer = AnswerKind::Selected {
            option_id: option_id.clone(),
        };
        let owner = Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        });
        let mut events = bus.subscribe();
        assert!(matches!(
            answer_pending_question(
                &engine,
                thread_id,
                card_id.clone(),
                answer.clone(),
                owner.clone()
            )
            .await,
            AnswerResult::Resumed,
        ));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let BusEvent::Thread {
                    event: ThreadEvent::BatchItemRan { outcome, .. },
                    thread_id: id,
                    ..
                } = &events.recv().await.unwrap().typed
                {
                    if *id == thread_id {
                        assert!(matches!(outcome, BatchItemOutcome::Applied), "{outcome:?}");
                        break;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            answer_pending_question(&engine, thread_id, card_id, answer, owner).await,
            AnswerResult::Conflict(_),
        ));
        let status: String =
            sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "failed");
        let queued: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload->'data'->'request' FROM events WHERE event_type = 'ThreadQueued' \
             AND payload->'data'->>'trigger_id' = $1 ORDER BY sequence",
        )
        .bind(&trigger_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(queued.len(), 3);
        let mut retry = queued[2].clone();
        assert_eq!(retry["retry_of"]["thread_id"], thread_id.to_string());
        retry.as_object_mut().unwrap().remove("retry_of");
        assert_eq!(retry, serde_json::to_value(request).unwrap());
        let waiting_still_queued: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM thread_queue WHERE id = $1)")
                .bind(waiting.entry_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!waiting_still_queued);
        {
            let configs = engine.trigger_configs.read().unwrap();
            let config = &configs[&trigger_id];
            if let Some(folder) = folder {
                assert_eq!(config.folder_grants, vec![folder]);
                assert!(config.program_grants.is_empty());
            } else {
                assert_eq!(config.program_grants[0].pattern, "Python");
                assert!(config.folder_grants.is_empty());
            }
        }
        drop(host);
        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_queued_trigger_grant_card_keeps_its_notice_and_taps_the_thread() {
        let test_path = format!(
            "{}::a_queued_trigger_grant_card_keeps_its_notice_and_taps_the_thread",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, host, _workspace) = boot_scheduler_engine(&db).await;
        let bus = &engine.event_bus;
        let trigger_id = Uuid::new_v4().to_string();
        engine
            .trigger_registry_writer()
            .write(
                TriggerWrite::Created,
                &trigger_id,
                json!({
                    "trigger_id": trigger_id,
                    "name": "Event trigger",
                    "run": { "type": "intent", "intent": "Handle the test event" }
                }),
                None,
            )
            .await
            .unwrap();
        let config = engine.trigger_configs.read().unwrap()[&trigger_id].clone();
        let thread_id = seed_coding_thread(bus, None).await;
        seed_thread_event(
            bus,
            thread_id,
            ThreadEvent::UserQuestionAsked {
                tool_use_id: "open".into(),
                batch: None,
                cc_session_id: String::new(),
                question: "Open question?".into(),
                options: vec![],
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: None,
            },
        )
        .await;

        notify_blocked_trigger(
            &host,
            &config,
            BlockedRun::Script {
                queue_entry_id: Uuid::new_v4(),
                finished: false,
            },
            &TriggerCommandBlocked {
                judge_failure: None,
                saved_deny_reason: None,
                reason: "A command needs a program grant".into(),
                grant: BlockedGrant::Program("Python".into()),
                thread_id,
            },
        )
        .await
        .unwrap();

        let queued: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionQueued')",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(queued, "the grant card queues behind the open card");
        let (message, linked_event, tap): (String, Option<Uuid>, serde_json::Value) =
            sqlx::query_as(
                "SELECT message, event_id, tap FROM notifications WHERE task_id = $1::uuid",
            )
            .bind(&trigger_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(message.contains("run Python"), "{message}");
        assert_eq!(linked_event, None);
        assert_eq!(
            tap,
            serde_json::to_value(default_tap(Some(thread_id), None)).unwrap()
        );
        drop(host);
        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    struct IntentRun {
        engine: SharedEngine,
        host: SharedHost,
        config: TriggerConfig,
        thread_id: Uuid,
        turn: Uuid,
    }

    async fn start_a_run(db: &str) -> (IntentRun, tempfile::TempDir) {
        let (engine, host, workspace) = boot_scheduler_engine(db).await;
        let trigger_id = Uuid::new_v4().to_string();
        engine
            .trigger_registry_writer()
            .write(
                TriggerWrite::Created,
                &trigger_id,
                json!({
                    "trigger_id": trigger_id,
                    "name": "Report trigger",
                    "run": { "type": "intent", "intent": "Write the report" }
                }),
                None,
            )
            .await
            .unwrap();
        let config = engine.trigger_configs.read().unwrap()[&trigger_id].clone();
        let run = start_run_of(engine, host, config).await;
        (run, workspace)
    }

    async fn start_run_of(
        engine: SharedEngine,
        host: SharedHost,
        config: TriggerConfig,
    ) -> IntentRun {
        let thread_id = Uuid::new_v4();
        let on_trigger = EventMeta {
            channel: Some(EventChannel::Trigger),
            ..EventMeta::NONE
        };
        let turn = engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::TriggerStarted {
                    retry_of: None,
                    trigger_id: config.id.clone(),
                    trigger_name: Some(config.name.clone()),
                    prompt: Some("Write the report".into()),
                    invocation: Some(TriggerInvocation::Schedule),
                    origin: None,
                    go_to_review: false,
                    model: None,
                    reasoning_effort: None,
                    provider: None,
                    continue_key: None,
                },
                meta: on_trigger,
            })
            .await
            .unwrap()
            .unwrap()
            .event_id;
        IntentRun {
            engine,
            host,
            config,
            thread_id,
            turn,
        }
    }

    async fn park_run(run: &IntentRun, blocked: &TriggerCommandBlocked) {
        run.engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: run.thread_id,
                event: ThreadEvent::ToolResult {
                    outcome: None,
                    failure_kind: None,
                    summary: None,
                    name: "run_bash".into(),
                    result: blocked.reason.clone(),
                    images: vec![],
                    success: false,
                    tool_called_event_id: None,
                    retry_of_tool_called_event_id: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::Trigger),
                    request_event_id: Some(run.turn),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
        notify_blocked_trigger(&run.host, &run.config, BlockedRun::Intent, blocked)
            .await
            .unwrap();
    }

    async fn park_a_run(db: &str) -> (IntentRun, tempfile::TempDir) {
        let (run, workspace) = start_a_run(db).await;
        let blocked = TriggerCommandBlocked {
            judge_failure: None,
            saved_deny_reason: None,
            reason: "A command needs a program grant".into(),
            grant: BlockedGrant::Program("Python".into()),
            thread_id: run.thread_id,
        };
        park_run(&run, &blocked).await;
        (run, workspace)
    }

    async fn parked_card(run: &IntentRun) -> (String, Vec<(String, PermissionChoice)>) {
        let (card_id, options): (String, serde_json::Value) = sqlx::query_as(
            "SELECT payload->>'tool_use_id', payload->'options' FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
        )
        .bind(run.thread_id)
        .fetch_one(run.engine.pool())
        .await
        .unwrap();
        let request = card_request(run.engine.pool(), run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let options = options
            .as_array()
            .unwrap()
            .iter()
            .map(|option| {
                let id = option["id"].as_str().unwrap();
                let label = option["label"].as_str().unwrap().to_string();
                (label, request.choices[id].clone())
            })
            .collect();
        (card_id, options)
    }

    fn owner() -> Option<MessageOrigin> {
        Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })
    }

    #[tokio::test]
    async fn a_blocked_intent_run_waits_on_four_options_in_its_own_thread() {
        let test_path = format!(
            "{}::a_blocked_intent_run_waits_on_four_options_in_its_own_thread",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        let judge_failure = lucidos_engine::engine::thread_events::permission::JudgeFailureInfo {
            reason: "The selected model is no longer served by its provider.".into(),
            permanent: true,
            suggestion: None,
            command: None,
        };
        park_run(
            &run,
            &TriggerCommandBlocked {
                judge_failure: Some(judge_failure.clone()),
                saved_deny_reason: None,
                reason: "The command guard could not classify this command.".into(),
                grant: BlockedGrant::Program("Python".into()),
                thread_id: run.thread_id,
            },
        )
        .await;

        let (card_id, options) = parked_card(&run).await;
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.judge_failure, Some(judge_failure));
        let labels: Vec<&str> = options.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(
            labels,
            [
                ALLOW_ONCE_LABEL,
                ALWAYS_ALLOW_LABEL,
                ALWAYS_DENY_LABEL,
                DONT_ALLOW_LABEL
            ]
        );
        let holder = |choice: &PermissionChoice| match choice {
            PermissionChoice::Grant { holder, .. } => Some(holder.clone()),
            _ => None,
        };
        assert_eq!(
            holder(&options[0].1),
            Some(Holder::Thread {
                thread_id: run.thread_id
            }),
            "Allow once is held by this run's thread"
        );
        assert_eq!(
            holder(&options[1].1),
            Some(Holder::Trigger {
                trigger_id: run.config.id.clone()
            }),
            "Always allow is held by the trigger"
        );
        assert_eq!(options[2].1, PermissionChoice::RefuseStanding);
        assert_eq!(options[3].1, PermissionChoice::Refuse);
        let item: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'permission_request'->'batch'->'items'->0 FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(item["queue_entry_id"].is_null(), "{item}");
        assert_eq!(item["run_thread_id"], run.thread_id.to_string());
        let status: String =
            sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
                .bind(run.thread_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "waiting_for_user_answer");
        let title: String =
            sqlx::query_scalar("SELECT title FROM notifications WHERE task_id = $1::uuid")
                .bind(&run.config.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            title,
            format!("{} is waiting for you", run.config.name),
            "a judge-failure park posts the trigger's waiting notification"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn dont_allow_ends_the_parked_run_refused() {
        let test_path = format!("{}::dont_allow_ends_the_parked_run_refused", module_path!());
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = park_a_run(&db).await;
        let (card_id, _) = parked_card(&run).await;
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let (option_id, _) = request
            .choices
            .iter()
            .find(|(_, choice)| matches!(choice, PermissionChoice::Refuse))
            .unwrap();

        let mut events = run.engine.event_bus.subscribe();
        let answer = AnswerKind::Selected {
            option_id: option_id.clone(),
        };
        assert!(matches!(
            answer_pending_question(&run.engine, run.thread_id, card_id, answer, owner()).await,
            AnswerResult::Resumed,
        ));
        let (cause, request_event_id) =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let event = events.recv().await.unwrap();
                    if let BusEvent::Thread {
                        thread_id,
                        event: ThreadEvent::ResponseCanceled { cause, .. },
                        meta,
                    } = &event.typed
                    {
                        if *thread_id == run.thread_id {
                            break (*cause, meta.request_event_id);
                        }
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(cause, CancelCause::Refused);
        assert_eq!(request_event_id, Some(run.turn), "the parked turn ends");
        let failed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM events \
             WHERE thread_id = $1 AND event_type = 'ResponseFailed')",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!failed, "a refused run is not a failed one");
        assert!(run.engine.trigger_configs.read().unwrap()[&run.config.id]
            .program_grants
            .is_empty());
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_stale_allow_ends_the_parked_run_failed() {
        let test_path = format!(
            "{}::a_stale_allow_ends_the_parked_run_failed",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = park_a_run(&db).await;
        let (card_id, options) = parked_card(&run).await;
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let allow_once = &options
            .iter()
            .find(|(label, _)| label == ALLOW_ONCE_LABEL)
            .unwrap()
            .1;
        let (option_id, _) = request
            .choices
            .iter()
            .find(|(_, choice)| *choice == allow_once)
            .unwrap();
        run.engine
            .trigger_registry_writer()
            .write(
                TriggerWrite::Updated,
                &run.config.id,
                json!({ "run": { "type": "intent", "intent": "Write a different report" } }),
                None,
            )
            .await
            .unwrap();

        let mut events = run.engine.event_bus.subscribe();
        let answer = AnswerKind::Selected {
            option_id: option_id.clone(),
        };
        assert!(matches!(
            answer_pending_question(&run.engine, run.thread_id, card_id, answer, owner()).await,
            AnswerResult::Resumed,
        ));
        let request_event_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.unwrap();
                if let BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::ResponseFailed { .. },
                    meta,
                } = &event.typed
                {
                    if *thread_id == run.thread_id {
                        break meta.request_event_id;
                    }
                }
            }
        })
        .await
        .expect("the stale Allow ends the run");
        assert_eq!(request_event_id, Some(run.turn), "the parked turn ends");
        assert_eq!(answered_park(&pool, run.thread_id).await.unwrap(), None);
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn allowing_a_parked_intent_run_marks_the_thread_running_not_failed() {
        let test_path = format!(
            "{}::allowing_a_parked_intent_run_marks_the_thread_running_not_failed",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = park_a_run(&db).await;
        let (card_id, _) = parked_card(&run).await;
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let (option_id, _) = request
            .choices
            .iter()
            .find(|(_, choice)| matches!(choice, PermissionChoice::Grant { .. }))
            .unwrap();

        let answer = AnswerKind::Selected {
            option_id: option_id.clone(),
        };
        assert!(matches!(
            answer_pending_question(&run.engine, run.thread_id, card_id.clone(), answer, owner())
                .await,
            AnswerResult::Resumed,
        ));
        let quiet: bool = sqlx::query_scalar(
            "SELECT COALESCE((payload->>'quiet')::bool, false) FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered' \
               AND payload->>'tool_use_id' = $2",
        )
        .bind(run.thread_id)
        .bind(&card_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!quiet, "allowing a parked intent run resumes the thread");
        let status: String =
            sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
                .bind(run.thread_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            status, "running",
            "a resumed intent trigger must be running, not failed"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn refusing_a_parked_intent_run_does_not_mark_the_thread_failed() {
        let test_path = format!(
            "{}::refusing_a_parked_intent_run_does_not_mark_the_thread_failed",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = park_a_run(&db).await;
        let (card_id, _) = parked_card(&run).await;
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let (option_id, _) = request
            .choices
            .iter()
            .find(|(_, choice)| matches!(choice, PermissionChoice::Refuse))
            .unwrap();

        let answer = AnswerKind::Selected {
            option_id: option_id.clone(),
        };
        assert!(matches!(
            answer_pending_question(&run.engine, run.thread_id, card_id.clone(), answer, owner())
                .await,
            AnswerResult::Resumed,
        ));
        let quiet: bool = sqlx::query_scalar(
            "SELECT COALESCE((payload->>'quiet')::bool, false) FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered' \
               AND payload->>'tool_use_id' = $2",
        )
        .bind(run.thread_id)
        .bind(&card_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(quiet, "refusing a parked intent run starts no new work");
        let status: String =
            sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
                .bind(run.thread_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            status, "idle",
            "refusing a parked intent run must settle to idle, not failed"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_allow_once_grant_holds_for_its_own_run_only() {
        let test_path = format!(
            "{}::an_allow_once_grant_holds_for_its_own_run_only",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, workspace) = start_a_run(&db).await;
        std::fs::create_dir_all(workspace.path().join("data")).unwrap();
        let input = json!({ "command":
            "cd data; ID='demo'; curl -X POST https://example.invalid --data \"$ID\" 2>&1 | tail -5"
        });
        let decide = || async {
            let mut judge_cache = std::collections::HashMap::new();
            let mut ctx = CommandGuardCtx {
                enabled: true,
                judge_enabled: false,
                judge_cache: &mut judge_cache,
                bash_directory_resolution: Some(BashDirectoryResolution::CurrentDirectory),
            };
            let meta = EventMeta {
                channel: Some(EventChannel::Trigger),
                ..EventMeta::NONE
            };
            run.engine
                .command_guard_decision(
                    &mut ctx,
                    "run_bash",
                    &input,
                    run.thread_id,
                    "call-1",
                    &meta,
                    &lucidos_scheduler::tokio_util::sync::CancellationToken::new(),
                    None,
                )
                .await
        };
        let blocked = in_trigger_run(&run.config, TriggerRunGrants::default(), decide()).await;
        let GuardDecision::FailTrigger(blocked) = blocked else {
            panic!("an ungranted run is blocked: {blocked:?}");
        };
        assert_eq!(blocked.grant, BlockedGrant::Program("Bash(curl:*)".into()));
        assert!(blocked
            .reason
            .contains("Review the command before granting it"));
        park_run(&run, &blocked).await;
        let (card_id, options) = parked_card(&run).await;
        assert!(options.iter().any(|(label, choice)| {
            label == ALLOW_ONCE_LABEL
                && matches!(choice, PermissionChoice::Grant {
                    holder: Holder::Thread { thread_id }, ..
                } if *thread_id == run.thread_id)
        }));
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let items = request.batch.unwrap().items;
        let [BatchItem::TriggerProgramGrant {
            trigger_id,
            pattern,
            queue_entry_id: None,
            run_thread_id,
            ..
        }] = items.as_slice()
        else {
            panic!("expected a grant for the parked run: {items:?}");
        };
        assert_eq!(trigger_id, &run.config.id);
        assert_eq!(*run_thread_id, run.thread_id);
        assert_eq!(BlockedGrant::Program(pattern.clone()), blocked.grant);
        let once = TriggerRunGrants {
            programs: vec![TriggerProgramGrant {
                pattern: pattern.clone(),
                legacy: None,
            }],
            ..TriggerRunGrants::default()
        };
        assert!(matches!(
            in_trigger_run(&run.config, once.clone(), decide()).await,
            GuardDecision::Proceed
        ));
        assert!(matches!(
            in_trigger_run(&run.config, TriggerRunGrants::default(), decide()).await,
            GuardDecision::FailTrigger(_)
        ));
        standing_deny::record(
            &run.engine,
            run.thread_id,
            pattern.clone(),
            AnsweredBy::tap(owner()),
        )
        .await
        .unwrap();
        let denied = in_trigger_run(&run.config, once, decide()).await;
        assert!(
            matches!(
                denied,
                GuardDecision::Refuse(ref reason) if reason.contains("standing deny")
            ),
            "{denied:?}"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_command_no_single_grant_covers_parks_on_a_command_card() {
        let test_path = format!(
            "{}::a_command_no_single_grant_covers_parks_on_a_command_card",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        let command =
            "curl -X POST https://example.invalid/a; wget --post-data=x https://example.invalid/b";
        let decide = |command: &str| {
            let input = json!({ "command": command });
            let run = &run;
            async move {
                let mut judge_cache = std::collections::HashMap::new();
                let mut ctx = CommandGuardCtx {
                    enabled: true,
                    judge_enabled: false,
                    judge_cache: &mut judge_cache,
                    bash_directory_resolution: Some(BashDirectoryResolution::CurrentDirectory),
                };
                let meta = EventMeta {
                    channel: Some(EventChannel::Trigger),
                    ..EventMeta::NONE
                };
                run.engine
                    .command_guard_decision(
                        &mut ctx,
                        "run_bash",
                        &input,
                        run.thread_id,
                        "call-1",
                        &meta,
                        &lucidos_scheduler::tokio_util::sync::CancellationToken::new(),
                        None,
                    )
                    .await
            }
        };
        let decision =
            in_trigger_run(&run.config, TriggerRunGrants::default(), decide(command)).await;
        let GuardDecision::FailTrigger(mut blocked) = decision else {
            panic!("an ungranted run is blocked: {decision:?}");
        };
        let BlockedGrant::Command(BlockedCommand {
            command: offered,
            covering,
            programs,
        }) = &blocked.grant
        else {
            panic!("no single program grant covers it: {:?}", blocked.grant);
        };
        assert_eq!(offered, command);
        assert_eq!(covering, &["Bash(curl:*)", "Bash(wget:*)"]);
        assert_eq!(programs, covering);
        let covering = covering.clone();
        assert!(
            !blocked.reason.contains("No permission card"),
            "{}",
            blocked.reason
        );

        park_run(&run, &blocked).await;
        let (card_id, options) = parked_card(&run).await;
        let labels: Vec<_> = options.iter().map(|(label, _)| label.as_str()).collect();
        assert!(labels.contains(&ALLOW_ONCE_LABEL), "{labels:?}");
        assert!(
            !labels.contains(&ALWAYS_DENY_LABEL),
            "two programs: {labels:?}"
        );
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let items = request.batch.unwrap().items;
        let [BatchItem::TriggerCommandGrant {
            command: carried,
            covering: carried_covering,
            run_thread_id,
            ..
        }] = items.as_slice()
        else {
            panic!("expected a command grant for the parked run: {items:?}");
        };
        assert_eq!(carried, command);
        assert_eq!(carried_covering, &covering);
        assert_eq!(*run_thread_id, run.thread_id);

        let once = TriggerRunGrants {
            commands: vec![command.to_string()],
            ..TriggerRunGrants::default()
        };
        let respaced = command.replace("; ", " ;  ");
        for issued in [command, respaced.as_str()] {
            let decision = in_trigger_run(&run.config, once.clone(), decide(issued)).await;
            assert!(
                matches!(decision, GuardDecision::Proceed),
                "{issued}: {decision:?}"
            );
        }
        let changed = command.replace("/b", "/c");
        assert!(matches!(
            in_trigger_run(&run.config, once, decide(&changed)).await,
            GuardDecision::FailTrigger(_)
        ));
        let lasting = TriggerRunGrants {
            programs: covering
                .iter()
                .map(|pattern: &String| TriggerProgramGrant {
                    pattern: pattern.clone(),
                    legacy: None,
                })
                .collect(),
            ..TriggerRunGrants::default()
        };
        assert!(matches!(
            in_trigger_run(&run.config, lasting, decide(&changed)).await,
            GuardDecision::Proceed
        ));

        let mut config = run.config.clone();
        config.deny(&["Bash(wget:*)".to_string()], &[]);
        run.engine
            .trigger_configs
            .write()
            .unwrap()
            .insert(config.id.clone(), config.clone());
        let parked = in_trigger_run(&config, TriggerRunGrants::default(), async {
            lucidos_scheduler::scheduler::user_tasks::park_blocked_run(&run.host, &mut blocked)
                .await
        })
        .await
        .unwrap();
        assert!(!parked, "a denied segment ends the run");
        assert!(blocked.saved_deny_reason.unwrap().contains("Bash(wget:*)"));
        assert_eq!(blocked.grant, BlockedGrant::Nothing);
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    async fn park_on_a_failed_judge(run: &IntentRun, command: &str) {
        let blocked = TriggerCommandBlocked {
            judge_failure: Some(
                lucidos_engine::engine::thread_events::permission::JudgeFailureInfo {
                    reason: "The command judge timed out.".into(),
                    permanent: false,
                    suggestion: None,
                    command: Some(JudgedCommand {
                        tool_name: "run_bash".into(),
                        input: json!({ "command": command }),
                    }),
                },
            ),
            saved_deny_reason: None,
            reason: "The command judge failed".into(),
            grant: BlockedGrant::Command(BlockedCommand {
                command: command.into(),
                covering: vec![],
                programs: vec![],
            }),
            thread_id: run.thread_id,
        };
        park_run(run, &blocked).await;
    }

    async fn age_card(pool: &sqlx::PgPool, thread_id: Uuid, minutes: i32) {
        sqlx::query(
            "UPDATE events SET created = now() - make_interval(mins => $2) \
              WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
        )
        .bind(thread_id)
        .bind(minutes)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_judge_clearance_resumes_the_parked_run_with_no_owner_grant() {
        let test_path = format!(
            "{}::a_judge_clearance_resumes_the_parked_run_with_no_owner_grant",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        let command = "echo report > out.txt && sync";
        park_on_a_failed_judge(&run, command).await;
        assert!(
            parked_commands(&pool, RecheckCause::Scheduled)
                .await
                .unwrap()
                .is_empty(),
            "nothing is due before five minutes"
        );
        age_card(&pool, run.thread_id, 6).await;
        let due = parked_commands(&pool, RecheckCause::Scheduled)
            .await
            .unwrap();
        let [parked] = due.as_slice() else {
            panic!("the parked run is due: {due:?}");
        };
        assert_eq!(parked.thread_id, run.thread_id);

        let guard_host = crate::guard_wiring::EngineGuardHost::new(run.engine.clone());
        record_recheck(
            &guard_host,
            parked,
            RecheckOutcome::Cleared {
                judge: "test-judge".into(),
                command: command.into(),
            },
        )
        .await;

        let answer: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'answer' FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            answer,
            json!({ "kind": "JudgeCleared", "judge": "test-judge" })
        );
        let owner_grants: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'PermissionGranted'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(owner_grants, 0, "a judge clearance is never an owner grant");
        let status: String =
            sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
                .bind(run.thread_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "running", "the cleared run resumes");
        assert!(parked_commands(&pool, RecheckCause::Now)
            .await
            .unwrap()
            .is_empty());
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn parked_runs_of_one_trigger_share_one_waiting_notification() {
        let test_path = format!(
            "{}::parked_runs_of_one_trigger_share_one_waiting_notification",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (first, _workspace) = start_a_run(&db).await;
        park_on_a_failed_judge(&first, "echo one > a.txt && sync").await;
        let mut runs = vec![first];
        for command in ["echo two > b.txt && sync", "echo three > c.txt && sync"] {
            let run = start_run_of(
                runs[0].engine.clone(),
                runs[0].host.clone(),
                runs[0].config.clone(),
            )
            .await;
            park_on_a_failed_judge(&run, command).await;
            runs.push(run);
        }

        let rows: Vec<(String, String, bool, Option<Uuid>)> = sqlx::query_as(
            "SELECT title, message, read, thread_id FROM notifications \
              WHERE task_id = $1::uuid",
        )
        .bind(&runs[0].config.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 3, "each park posts the new count: {rows:?}");
        let unread: Vec<_> = rows.iter().filter(|(_, _, read, _)| !read).collect();
        let [(title, message, _, thread)] = unread.as_slice() else {
            panic!("exactly one waiting notification stays unread: {rows:?}");
        };
        assert_eq!(title, "Report trigger is waiting for you");
        assert_eq!(
            message,
            "The command judge could not check a command, so 3 runs are paused. \
             Tap to review them."
        );
        assert_eq!(
            *thread,
            Some(runs[0].thread_id),
            "the tap opens the oldest run"
        );
        drop(runs);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    async fn park_on_a_failed_model(run: &IntentRun) -> bool {
        let failure = TriggerModelFailure {
            thread_id: run.thread_id,
            turn: run.turn,
            model: "test-model".into(),
            reason: "test-model timed out.".into(),
            switch_to: Some(TriggerModelPick {
                model: "other-model".into(),
                provider: lucidos_engine::llm::ProviderKind::Anthropic,
                reasoning_effort: Some("low".into()),
            }),
        };
        in_trigger_run(
            &run.config,
            TriggerRunGrants::default(),
            park_failed_model_run(&run.host, &failure),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_failed_trigger_model_parks_the_run_and_retries_the_same_model() {
        let test_path = format!(
            "{}::a_failed_trigger_model_parks_the_run_and_retries_the_same_model",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        assert!(park_on_a_failed_model(&run).await, "the run parks");
        let (_, options) = parked_card(&run).await;
        let labels: Vec<_> = options.iter().map(|(label, _)| label.as_str()).collect();
        let switch = format!(
            "Switch this trigger to other-model ({})",
            lucidos_engine::llm::ProviderKind::Anthropic.label()
        );
        assert_eq!(labels, ["Try again", switch.as_str(), "End this run"]);
        let (title, message): (String, String) = sqlx::query_as(
            "SELECT title, message FROM notifications WHERE task_id = $1::uuid AND NOT read",
        )
        .bind(&run.config.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(title, "Report trigger is waiting for you");
        assert_eq!(
            message,
            "test-model is not answering, so 1 run is paused. Tap to review it."
        );
        let failed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ResponseFailed'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(failed, 0, "a parked run has not failed");

        retry_parked_model_runs(&run.host).await;
        let answered: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id = $1 \
              AND event_type = 'UserQuestionAnswered'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(answered, 0, "nothing retries before five minutes");

        age_card(&pool, run.thread_id, 6).await;
        retry_parked_model_runs(&run.host).await;
        let answer: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'answer' FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            answer,
            json!({ "kind": "ModelRetried", "model": "test-model" })
        );
        let owner_grants: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'PermissionGranted'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(owner_grants, 0, "a scheduled retry is never an owner grant");
        assert_eq!(
            run.engine.trigger_configs.read().unwrap()[&run.config.id].model,
            None,
            "a retry never changes the trigger's model"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_answered_model_retry_hands_the_failed_model_to_the_resume() {
        let test_path = format!(
            "{}::an_answered_model_retry_hands_the_failed_model_to_the_resume",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        assert!(park_on_a_failed_model(&run).await);
        let (card_id, _) = parked_card(&run).await;
        run.engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: run.thread_id,
                event: ThreadEvent::UserQuestionAnswered {
                    compose: None,
                    tool_use_id: card_id,
                    answer: AnswerKind::ModelRetried {
                        model: "test-model".into(),
                    },
                    quiet: false,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::Trigger),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
        assert_eq!(
            answered_park(&pool, run.thread_id).await.unwrap(),
            Some(AnsweredPark {
                turn: run.turn,
                granted: true,
                retry_model: Some("test-model".into()),
            }),
            "the resume runs the model that failed, whatever the default is now"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_closed_waiting_card_moves_the_notice_to_the_runs_still_waiting() {
        let test_path = format!(
            "{}::a_closed_waiting_card_moves_the_notice_to_the_runs_still_waiting",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (first, _workspace) = start_a_run(&db).await;
        assert!(park_on_a_failed_model(&first).await);
        let second = start_run_of(
            first.engine.clone(),
            first.host.clone(),
            first.config.clone(),
        )
        .await;
        assert!(park_on_a_failed_model(&second).await);
        let (first_card, _) = parked_card(&first).await;
        first
            .engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: first.thread_id,
                event: ThreadEvent::UserQuestionAnswered {
                    compose: None,
                    tool_use_id: first_card.clone(),
                    answer: AnswerKind::ModelRetried {
                        model: "test-model".into(),
                    },
                    quiet: false,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::Trigger),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();

        refresh_trigger_waiting(&first.host, first.thread_id, &first_card).await;
        let expected = (
            "test-model is not answering, so 1 run is paused. Tap to review it.".to_string(),
            Some(second.thread_id),
        );
        let unread = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let unread: Vec<(String, Option<Uuid>)> = sqlx::query_as(
                    "SELECT message, thread_id FROM notifications \
                      WHERE task_id = $1::uuid AND NOT read",
                )
                .bind(&first.config.id)
                .fetch_all(&pool)
                .await
                .unwrap();
                if unread == [expected.clone()] {
                    break unread;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(
            unread.is_ok(),
            "one unread notice names the run still waiting"
        );
        drop((first, second));
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn switch_writes_only_this_triggers_model_and_resumes_the_run() {
        let test_path = format!(
            "{}::switch_writes_only_this_triggers_model_and_resumes_the_run",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        assert!(park_on_a_failed_model(&run).await);
        let (card_id, options) = parked_card(&run).await;
        let request = card_request(&pool, run.thread_id, &card_id)
            .await
            .unwrap()
            .unwrap();
        let switch_choice = &options[1].1;
        let (option_id, _) = request
            .choices
            .iter()
            .find(|(_, choice)| *choice == switch_choice)
            .unwrap();
        let mut events = run.engine.event_bus.subscribe();
        let answer = AnswerKind::Selected {
            option_id: option_id.clone(),
        };
        assert!(matches!(
            answer_pending_question(&run.engine, run.thread_id, card_id, answer, owner()).await,
            AnswerResult::Resumed,
        ));
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let BusEvent::Thread {
                    event: ThreadEvent::BatchItemRan { outcome, .. },
                    thread_id,
                    ..
                } = events.recv().await.unwrap().typed
                {
                    if thread_id == run.thread_id {
                        break outcome;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(outcome, BatchItemOutcome::Applied);
        let config = run.engine.trigger_configs.read().unwrap()[&run.config.id].clone();
        assert_eq!(config.model.as_deref(), Some("other-model"));
        assert_eq!(config.provider.as_deref(), Some("anthropic"));
        assert_eq!(config.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(config.name, run.config.name, "nothing else changes");
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_judge_verdict_leaves_the_card_to_the_owner_and_stops_re_checks() {
        let test_path = format!(
            "{}::a_judge_verdict_leaves_the_card_to_the_owner_and_stops_re_checks",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        park_on_a_failed_judge(&run, "curl -X POST https://example.invalid").await;
        age_card(&pool, run.thread_id, 6).await;
        let due = parked_commands(&pool, RecheckCause::Scheduled)
            .await
            .unwrap();
        let guard_host = crate::guard_wiring::EngineGuardHost::new(run.engine.clone());
        record_recheck(
            &guard_host,
            &due[0],
            RecheckOutcome::StillFailing {
                reason: "The command judge timed out.".into(),
            },
        )
        .await;
        assert!(
            parked_commands(&pool, RecheckCause::Scheduled)
                .await
                .unwrap()
                .is_empty(),
            "the second attempt waits for minute fifteen"
        );
        record_recheck(
            &guard_host,
            &due[0],
            RecheckOutcome::Judged {
                judge: "test-judge".into(),
            },
        )
        .await;
        assert!(
            parked_commands(&pool, RecheckCause::Now)
                .await
                .unwrap()
                .is_empty(),
            "a judge that answered leaves the card to the owner"
        );
        assert_eq!(answered_park(&pool, run.thread_id).await.unwrap(), None);
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_deny_saved_while_a_run_waits_beats_its_re_check_and_once_grant() {
        let test_path = format!(
            "{}::a_deny_saved_while_a_run_waits_beats_its_re_check_and_once_grant",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        let command = "curl -X POST https://example.invalid";
        park_on_a_failed_judge(&run, command).await;
        let parked = parked_commands(&pool, RecheckCause::Now).await.unwrap();
        let guard_host = crate::guard_wiring::EngineGuardHost::new(run.engine.clone());
        assert!(trigger_still_waits_for(&guard_host, &parked[0]));
        let input = json!({ "command": command });
        let decide = || async {
            let mut judge_cache = std::collections::HashMap::new();
            let mut ctx = CommandGuardCtx {
                enabled: true,
                judge_enabled: false,
                judge_cache: &mut judge_cache,
                bash_directory_resolution: Some(BashDirectoryResolution::CurrentDirectory),
            };
            let meta = EventMeta {
                channel: Some(EventChannel::Trigger),
                ..EventMeta::NONE
            };
            run.engine
                .command_guard_decision(
                    &mut ctx,
                    "run_bash",
                    &input,
                    run.thread_id,
                    "call-1",
                    &meta,
                    &lucidos_scheduler::tokio_util::sync::CancellationToken::new(),
                    None,
                )
                .await
        };
        let once = TriggerRunGrants {
            commands: vec![command.into()],
            ..TriggerRunGrants::default()
        };
        assert!(matches!(
            in_trigger_run(&run.config, once.clone(), decide()).await,
            GuardDecision::Proceed
        ));

        run.engine
            .trigger_configs
            .write()
            .unwrap()
            .get_mut(&run.config.id)
            .unwrap()
            .program_denies
            .push("Bash(curl:*)".into());
        assert!(
            !trigger_still_waits_for(&guard_host, &parked[0]),
            "a re-check leaves a denied command to the owner"
        );
        let GuardDecision::FailTrigger(blocked) = in_trigger_run(&run.config, once, decide()).await
        else {
            panic!("a deny beats the once grant");
        };
        let BlockedGrant::Command(BlockedCommand { programs, .. }) = &blocked.grant else {
            panic!("the card lists the denied program: {:?}", blocked.grant);
        };
        assert!(
            programs.contains(&"Bash(curl:*)".to_string()),
            "{programs:?}"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_trigger_edited_while_the_judge_answers_keeps_the_card_with_the_owner() {
        let test_path = format!(
            "{}::a_trigger_edited_while_the_judge_answers_keeps_the_card_with_the_owner",
            module_path!()
        );
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        let command = "curl -X POST https://example.invalid";
        park_on_a_failed_judge(&run, command).await;
        let parked = parked_commands(&pool, RecheckCause::Now).await.unwrap();
        run.engine
            .trigger_configs
            .write()
            .unwrap()
            .get_mut(&run.config.id)
            .unwrap()
            .program_denies
            .push("Bash(curl:*)".into());

        let guard_host = crate::guard_wiring::EngineGuardHost::new(run.engine.clone());
        record_recheck(
            &guard_host,
            &parked[0],
            RecheckOutcome::Cleared {
                judge: "test-judge".into(),
                command: command.into(),
            },
        )
        .await;
        let answers: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(answers, 0, "a stale clearance leaves the card open");
        assert_eq!(answered_park(&pool, run.thread_id).await.unwrap(), None);
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn stop_cancels_a_blocked_runs_card() {
        let test_path = format!("{}::stop_cancels_a_blocked_runs_card", module_path!());
        if !in_engine_child(test_path.trim_start_matches("scheduler_integration::")).await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = park_a_run(&db).await;

        assert!(resolve_pending_question_as_canceled(&run.engine, run.thread_id, owner()).await);
        let answer: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'answer' FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered'",
        )
        .bind(run.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(answer["kind"], "Canceled", "{answer}");
        assert_eq!(
            answered_park(&pool, run.thread_id).await.unwrap(),
            Some(AnsweredPark {
                turn: run.turn,
                granted: false,
                retry_model: None,
            }),
            "a canceled card grants nothing"
        );
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_non_parked_judge_failure_links_push_to_the_stored_settings_tap() {
        if !in_engine_child("user_tasks_integration::a_non_parked_judge_failure_links_push_to_the_stored_settings_tap").await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (run, _workspace) = start_a_run(&db).await;
        let _connection = run.engine.sse_connections.connect();
        let mut events = run.engine.event_bus.subscribe();
        let reason = "The selected model is no longer served by its provider.";
        let private_diagnostic = "Provider diagnostic that must not appear in a notice";
        let mut blocked = TriggerCommandBlocked {
            saved_deny_reason: None,
            reason: private_diagnostic.into(),
            judge_failure: Some(
                lucidos_engine::engine::thread_events::permission::JudgeFailureInfo {
                    reason: reason.into(),
                    permanent: true,
                    suggestion: None,
                    command: None,
                },
            ),
            grant: BlockedGrant::Nothing,
            thread_id: run.thread_id,
        };
        assert!(!lucidos_scheduler::scheduler::user_tasks::park_blocked_run(
            &run.host,
            &mut blocked
        )
        .await
        .unwrap());
        notify_blocked_trigger_failure(&run.host, &run.config, &blocked).await;
        let (notice, push_tap) = next_trigger_push_notice(&pool, &mut events).await;
        assert!(
            notice.message.contains("command judge failed"),
            "{notice:?}"
        );
        assert!(notice.message.contains(reason), "{notice:?}");
        assert!(!notice.message.contains(private_diagnostic), "{notice:?}");
        assert_judge_settings_tap(&notice, push_tap);

        for long in [false, true] {
            let mut config = run.config.clone();
            let pattern = if long {
                config.name = "Regional report ".repeat(17).trim_end().into();
                format!("Bash(report-{}:*)", "regional-".repeat(24) + "rollup")
            } else {
                "Bash(python:*)".into()
            };
            config.deny(std::slice::from_ref(&pattern), &[]);
            run.engine
                .trigger_configs
                .write()
                .unwrap()
                .insert(config.id.clone(), config.clone());
            blocked.grant = BlockedGrant::Program(pattern.clone());
            let parked = in_trigger_run(&config, TriggerRunGrants::default(), async {
                lucidos_scheduler::scheduler::user_tasks::park_blocked_run(&run.host, &mut blocked)
                    .await
            })
            .await
            .unwrap();
            assert!(!parked);
            let deny = blocked.saved_deny_reason.as_ref().unwrap();
            assert!(
                deny.contains(ALWAYS_DENY_LABEL) && deny.contains(&pattern),
                "{deny}"
            );

            // The Allow once resume exits through this service, not execute_user_task.
            run.engine
                .scheduler_service()
                .unwrap()
                .notify_resumed_trigger_failure(&config, &blocked)
                .await;
            let (notice, push_tap) = next_trigger_push_notice(&pool, &mut events).await;
            assert!(notice.message.contains(reason), "{notice:?}");
            assert!(
                notice.message.contains("command judge failed"),
                "{notice:?}"
            );
            assert!(
                notice.message.contains("You chose Always deny"),
                "{notice:?}"
            );
            assert!(notice.message.contains("trigger's details"), "{notice:?}");
            if !long {
                assert!(notice.message.contains(&pattern), "{notice:?}");
            }
            assert!(!notice.message.contains(private_diagnostic), "{notice:?}");
            assert_judge_settings_tap(&notice, push_tap);
        }
        drop(run);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    async fn next_trigger_push_notice(
        pool: &sqlx::PgPool,
        events: &mut tokio::sync::broadcast::Receiver<
            lucidos_engine::engine::event_bus::EmittedEvent,
        >,
    ) -> (lucidos_scheduler::scheduler::Notification, Tap) {
        let (notification_id, push_tap) =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let BusEvent::System(SystemEvent::NativePushRequested {
                        notification_id,
                        tap,
                        ..
                    }) = events.recv().await.unwrap().typed
                    {
                        break (notification_id, tap);
                    }
                }
            })
            .await
            .expect("push fan-out carries the notification ID and tap");
        let notice = lucidos_scheduler::scheduler::NotificationStore::get_by_id(
            pool,
            &Reader::Team,
            notification_id,
        )
        .await
        .unwrap()
        .expect("the push ID resolves to the stored notification");
        (notice, push_tap)
    }

    fn assert_judge_settings_tap(
        notice: &lucidos_scheduler::scheduler::Notification,
        push_tap: Tap,
    ) {
        assert_eq!(
            notice.tap,
            Tap::Navigate {
                to: Box::new(NavigateUi {
                    target: NavigateTarget::Settings,
                    settings_view: Some("models".into()),
                    fragment: Some("models:command-judge".into()),
                    ..Default::default()
                })
            }
        );
        assert_eq!(push_tap, notice.tap);
        let wake = lucidos_scheduler::scheduler::push::build_wake_payload_with_plain_body(
            None,
            notice,
            &notice.message,
            None,
            None,
            None,
        );
        assert_eq!(
            wake["notification"]["data"]["notification_id"],
            notice.id.to_string()
        );
        assert_eq!(
            wake["notification"]["data"]["tap"],
            serde_json::to_value(&notice.tap).unwrap()
        );
    }

    #[tokio::test]
    async fn script_retries_report_outcomes_without_owning_the_foreground_turn() {
        if !in_engine_child("user_tasks_integration::script_retries_report_outcomes_without_owning_the_foreground_turn").await {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, host, workspace) = boot_scheduler_engine(&db).await;
        let scripts = workspace.path().join("data/scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let bus = &engine.event_bus;
        for (body, success, expected) in [
            ("echo finished", true, "finished"),
            ("echo broken >&2; exit 1", false, "broken"),
        ] {
            for parked in [false, true] {
                std::fs::write(scripts.join("report.sh"), format!("#!/bin/sh\n{body}\n")).unwrap();
                let trigger_id = Uuid::new_v4().to_string();
                let config = TriggerConfig::from_created_payload(&json!({
                    "trigger_id": trigger_id,
                    "name": "Report",
                    "run": { "type": "script", "path": "scripts/report.sh" },
                }))
                .unwrap();
                let thread_id = Uuid::new_v4();
                let original_events = script_refusal_thread_events(
                    "Run the report".into(),
                    "Report failed".into(),
                    "A write was refused",
                );
                bus.emit_atomically(thread_id, original_events)
                    .await
                    .unwrap()
                    .unwrap();
                let send = |event, request_event_id| async move {
                    bus.emit(BusEvent::Thread {
                        thread_id,
                        event,
                        meta: EventMeta {
                            request_event_id,
                            ..EventMeta::NONE
                        },
                    })
                    .await
                    .unwrap()
                    .unwrap()
                };
                let anchor = send(
                    lucidos_engine::test_support::message_received("Explain the first run"),
                    None,
                )
                .await
                .event_id;
                let mut last = send(
                    ThreadEvent::TextStreamed {
                        text: "Foreground work".into(),
                    },
                    Some(anchor),
                )
                .await;
                if parked {
                    last = send(serde_json::from_value(json!({
                    "type": "UserQuestionAsked", "tool_use_id": "foreground-question",
                    "cc_session_id": "", "question": "What should I explain?", "multi_select": false,
                    "options": [{ "id": "first", "label": "The first run" }],
                })).unwrap(), Some(anchor)).await;
                }
                let snapshot = || async {
                    sqlx::query_as::<_, (String, serde_json::Value, i32)>(
                        "SELECT summary.status, to_jsonb(turn), summary.message_count::int4 \
                     FROM thread_summaries summary JOIN thread_turn_states turn USING (thread_id) \
                     WHERE thread_id = $1",
                    )
                    .bind(thread_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                };
                type Orphan = (
                    Uuid,
                    Option<String>,
                    Option<Uuid>,
                    Option<String>,
                    Option<String>,
                );
                let recovery = || async {
                    let rows: Vec<Orphan> =
                        sqlx::query_as(&lucidos_chat::test_support::orphan_threads_sql())
                            .bind(Vec::<Uuid>::new())
                            .fetch_all(&pool)
                            .await
                            .unwrap();
                    rows.into_iter()
                        .find(|row| row.0 == thread_id)
                        .and_then(|row| row.2)
                };
                let before = snapshot().await;
                assert_eq!(
                    before.0,
                    if parked {
                        "waiting_for_user_answer"
                    } else {
                        "running"
                    }
                );
                assert_eq!(recovery().await, (!parked).then_some(anchor));

                let queue_entry_id = Uuid::new_v4();
                let mut live = bus.subscribe();
                for retry_of in [
                    None,
                    Some(lucidos_engine::engine::thread_events::RetryOf {
                        thread_id,
                        deadline: chrono::Utc::now() + chrono::Duration::minutes(5),
                    }),
                ] {
                    let id = if retry_of.is_some() {
                        queue_entry_id
                    } else {
                        Uuid::new_v4()
                    };
                    let result = execute_user_task(
                        host.clone(),
                        &pool,
                        &config,
                        TriggerInvocation::Schedule,
                        None,
                        id,
                        retry_of,
                    )
                    .await;
                    assert_eq!(result.is_ok(), success, "{result:?}");
                    assert_eq!(
                        snapshot().await,
                        before,
                        "script outcomes must not move a foreground turn"
                    );
                    assert_eq!(recovery().await, (!parked).then_some(anchor));
                }
                let persisted: Vec<(Uuid, String, serde_json::Value)> = sqlx::query_as(
                    "SELECT id, event_type, payload FROM events \
                     WHERE thread_id = $1 AND sequence > $2 ORDER BY sequence",
                )
                .bind(thread_id)
                .bind(last.seq)
                .fetch_all(&pool)
                .await
                .unwrap();
                let [(id, event_type, report)] = persisted.as_slice() else {
                    panic!(
                        "expected only the retry report after foreground activity: {persisted:?}"
                    );
                };
                assert_eq!(event_type, "ScriptTriggerRetryFinished");
                assert!(matches!(
                    ThreadEvent::from_stored(event_type, report.clone()),
                    Ok(ThreadEvent::ScriptTriggerRetryFinished { .. })
                ));
                assert_eq!(report["queue_entry_id"], queue_entry_id.to_string());
                assert_eq!(report["trigger_id"], trigger_id);
                assert_eq!(
                    report["outcome"]["kind"],
                    if success { "success" } else { "failure" }
                );
                assert!(
                    report["outcome"][if success { "summary" } else { "reason" }]
                        .as_str()
                        .unwrap()
                        .contains(expected)
                );
                assert!(
                    report.get("request_event_id").is_none(),
                    "the report has no foreground anchor"
                );
                let live_report = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        let event = live.recv().await.unwrap();
                        if event.event_id == *id {
                            break event;
                        }
                    }
                })
                .await
                .unwrap();
                let wire: serde_json::Value =
                    serde_json::from_str(&live_report.to_sse_json()).unwrap();
                assert_eq!(wire["data"]["thread_id"], thread_id.to_string());
                assert_eq!(wire["data"]["event"]["type"], event_type.as_str());
                assert_eq!(wire["data"]["event"]["outcome"], report["outcome"]);
                assert!(lucidos_scheduler::scheduler::trigger_dispatch(&live_report).is_none());
                let completions: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE thread_id IS NULL AND event_type = 'TriggerCompleted' \
                 AND payload->'data'->>'trigger_id' = $1",
            ).bind(&trigger_id).fetch_one(&pool).await.unwrap();
                assert_eq!(completions, if success { 2 } else { 0 });

                if parked {
                    assert!(
                        resolve_pending_question_as_canceled(&engine, thread_id, owner()).await
                    );
                }
                let terminal = send(serde_json::from_value(json!({
                "type": "ResponseGenerated", "text": "Finished the explanation", "images": [],
            })).unwrap(), Some(anchor)).await.event_id;
                let (status, turn, _) = snapshot().await;
                assert_eq!(status, "idle");
                assert_eq!(turn["lifecycle_running"], false);
                assert_eq!(turn["terminal_id"], terminal.to_string());
                assert_eq!(recovery().await, None);
            }
        }
        drop(host);
        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_finished_script_with_a_refused_write_asks_unless_the_folder_is_denied() {
        let (pool, db) = setup_test_db().await;
        let (engine, host, _workspace) = boot_scheduler_engine(&db).await;
        let outside = tempdir_outside_shared_temp();
        let grant = TriggerFolderGrant::inspect(outside.path(), engine.workspace_path()).unwrap();
        engine
            .trigger_registry_writer()
            .write(
                TriggerWrite::Created,
                "clips",
                json!({
                    "trigger_id": "clips",
                    "name": "Clips",
                    "run": { "type": "intent", "intent": "Speak the cues" }
                }),
                None,
            )
            .await
            .unwrap();
        let config = engine.trigger_configs.read().unwrap()["clips"].clone();
        let raise = |config: TriggerConfig| {
            let (host, grant) = (host.clone(), grant.clone());
            async move {
                raise_finished_script_refusal(
                    &host,
                    &config,
                    &TriggerInvocation::Schedule,
                    Uuid::new_v4(),
                    grant,
                    "skipped a cue\n",
                )
                .await
                .unwrap();
            }
        };
        let cards = || async {
            sqlx::query_as::<_, (Uuid, String)>(
                "SELECT thread_id, payload->>'question' FROM events \
                 WHERE event_type = 'UserQuestionAsked'",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };

        let mut denied = config.clone();
        denied.folder_denies = vec![grant.folder.clone()];
        raise(denied).await;
        assert!(cards().await.is_empty(), "a trigger deny keeps it silent");

        let mut delayed = engine.event_bus.subscribe();
        raise(config).await;
        let cards = cards().await;
        assert_eq!(cards.len(), 1);
        let (thread_id, question) = &cards[0];
        handle_delayed_script_failure(&engine, *thread_id, &mut delayed).await;
        assert!(
            question.contains("finished without that write"),
            "{question}"
        );
        assert!(question.contains("run it again"), "{question}");
        let (title, reason): (String, String) = sqlx::query_as(
            "SELECT s.title, e.payload->>'error' FROM thread_summaries s \
             JOIN events e ON e.thread_id = s.thread_id AND e.event_type = 'ResponseFailed' \
             WHERE s.thread_id = $1",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(title, "Clips was refused a write");
        assert!(reason.contains("skipped a cue"), "{reason}");
        assert!(
            reason.contains(&grant.folder.display().to_string()),
            "{reason}"
        );
        assert!(engine.trigger_configs.read().unwrap()["clips"]
            .folder_grants
            .is_empty());
        drop(host);
        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

mod startup_sweep_cut_fire_integration {
    use std::collections::HashSet;
    use std::sync::Arc;

    use lucidos_agent_loop::test_support::{
        settle_orphaned_live_threads, settle_stranded_trigger_runs, settle_unresumed_switch_threads,
    };
    use lucidos_chat::test_support::{emit_restart_abort, orphan_threads_sql};
    use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
    use lucidos_engine::engine::thread_events::{
        emit_response_aborted, AbortCause, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
        TriggerInvocation,
    };
    use lucidos_engine::test_support::teardown_test_db;
    use lucidos_event_wait::engine::thread_queue::{CapacityPolicy, ThreadQueue};
    use lucidos_scheduler::scheduler::cut_fires::report_all_with_queue;
    use uuid::Uuid;

    use crate::setup_test_db;
    use crate::DirectSchedulerQueueBridge as EngineSchedulerQueueBridge;

    enum Cut {
        ChatSweep,
        RunningSettle,
        StrandedSettle,
        UnkeptSwitch,
        GracefulStop,
    }

    async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) -> Uuid {
        bus.emit(BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta {
                channel: Some(EventChannel::Trigger),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id
    }

    async fn start(bus: &EventBus, thread_id: Uuid) -> Uuid {
        emit(
            bus,
            thread_id,
            ThreadEvent::TriggerStarted {
                retry_of: None,
                provider: None,
                trigger_id: "cut-fire".into(),
                trigger_name: Some("Nightly report".into()),
                prompt: Some("Prepare the report".into()),
                invocation: Some(TriggerInvocation::Schedule),
                origin: None,
                go_to_review: false,
                model: None,
                reasoning_effort: None,
                continue_key: None,
            },
        )
        .await
    }

    async fn abort(bus: &EventBus, thread_id: Uuid, start_id: Uuid, switch: bool) {
        emit_response_aborted(
            bus,
            thread_id,
            AbortCause::EngineShutdown,
            "This response was interrupted by an engine shutdown.".into(),
            vec![],
            None,
            None,
            EventMeta {
                request_event_id: Some(start_id),
                actor: Some(if switch {
                    MessageOrigin::Device {
                        device_id: "test-device".into(),
                    }
                } else {
                    MessageOrigin::system()
                }),
                ..EventMeta::NONE
            },
            "[Test] teardown boundary",
        )
        .await;
    }

    async fn characterize(cut: Cut) {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let start_id = start(&bus, thread_id).await;
        match cut {
            Cut::ChatSweep => {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                emit(
                    &bus,
                    thread_id,
                    ThreadEvent::TextStreamed {
                        text: "Partial report".into(),
                    },
                )
                .await;
                type Orphan = (
                    Uuid,
                    Option<String>,
                    Option<Uuid>,
                    Option<String>,
                    Option<String>,
                );
                let rows: Vec<Orphan> = sqlx::query_as(&orphan_threads_sql())
                    .bind(Vec::<Uuid>::new())
                    .fetch_all(&pool)
                    .await
                    .unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].0, thread_id);
                assert_eq!(rows[0].2, Some(start_id));
                emit_restart_abort(
                    &bus,
                    thread_id,
                    "Restart interrupted the report".into(),
                    Some(start_id),
                    Some(EventChannel::Trigger),
                )
                .await
                .unwrap();
            }
            Cut::RunningSettle => {
                settle_orphaned_live_threads(&pool, &bus, &HashSet::new()).await;
            }
            Cut::StrandedSettle => {
                sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
                    .bind(thread_id)
                    .execute(&pool)
                    .await
                    .unwrap();
                settle_stranded_trigger_runs(&pool, &bus).await;
            }
            Cut::UnkeptSwitch => {
                abort(&bus, thread_id, start_id, true).await;
                settle_unresumed_switch_threads(&pool, &bus, &HashSet::new()).await;
            }
            Cut::GracefulStop => {
                abort(&bus, thread_id, start_id, false).await;
            }
        }

        let queue = Arc::new(ThreadQueue::new(
            pool.clone(),
            bus.clone(),
            Arc::default(),
            std::path::PathBuf::new(),
            Arc::default(),
            CapacityPolicy::default(),
            Arc::default(),
        ));
        queue.begin_boot_recovery();
        let bridge = EngineSchedulerQueueBridge::new(queue);
        report_all_with_queue(&pool, &bus, &bridge).await;

        let state: (String, String, String) = sqlx::query_as(
            "SELECT status, archive_state, source FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, ("failed".into(), "inbox".into(), "trigger".into()));
        let terminal: (String, String) = sqlx::query_as(
            "SELECT payload->>'cause', payload->>'request_event_id' FROM events \
             WHERE aggregate_id = $1 AND event_type = 'ResponseAborted' ORDER BY sequence DESC LIMIT 1",
        )
        .bind(thread_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(terminal.1, start_id.to_string());
        assert_eq!(
            terminal.0,
            if matches!(cut, Cut::GracefulStop) {
                "engine_shutdown"
            } else {
                "recovery_after_restart"
            }
        );
        let reports: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE event_type IN ('TriggerExecuted', 'NotificationCreated', 'TriggerRunInterrupted')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(reports, 3, "boot reports a cut fire visibly");

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn chat_sweep_reports_in_the_inbox() {
        characterize(Cut::ChatSweep).await;
    }

    #[tokio::test]
    async fn running_settle_reports_in_the_inbox() {
        characterize(Cut::RunningSettle).await;
    }

    #[tokio::test]
    async fn stranded_settle_reports_in_the_inbox() {
        characterize(Cut::StrandedSettle).await;
    }

    #[tokio::test]
    async fn unkept_switch_reports_in_the_inbox() {
        characterize(Cut::UnkeptSwitch).await;
    }

    #[tokio::test]
    async fn graceful_stop_reports_in_the_inbox() {
        characterize(Cut::GracefulStop).await;
    }
}

mod blocked_run_integration {
    use lucidos_engine::engine::agent_question::{answer_pending_question, AnswerResult};
    use lucidos_engine::engine::event_bus::{BusEvent, SystemEvent};
    use lucidos_engine::engine::permission::menu::{
        ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL,
    };
    use lucidos_engine::engine::thread_events::{AnswerKind, MessageOrigin, TriggerInvocation};
    use lucidos_engine::engine::LucidosEngine;
    use lucidos_engine::llm::mock::MOCK_TOOL_CALL_SENTINEL;
    use lucidos_engine::scheduler::user_tasks::{in_trigger_run, run_awaits_owner};
    use lucidos_engine::test_support::{run_on_engine_runtime, teardown_test_db};
    use lucidos_engine::triggers::continue_key::FireTarget;
    use lucidos_engine::triggers::TriggerConfig;
    use serde_json::json;
    use uuid::Uuid;

    use crate::{boot_scheduler_engine, setup_test_db};

    const BLOCKED_COMMAND: &str = "curl -X POST https://example.com";
    const PROGRAM_GRANT: &str = "Bash(curl:*)";

    async fn create_trigger(engine: &LucidosEngine) -> TriggerConfig {
        create_named_trigger(engine, "Report trigger").await
    }

    async fn create_named_trigger(engine: &LucidosEngine, name: &str) -> TriggerConfig {
        let trigger_id = Uuid::new_v4().to_string();
        engine
            .trigger_registry_writer()
            .write_created_minting_slug(
                &trigger_id,
                json!({
                    "trigger_id": trigger_id,
                    "name": name,
                    "run": { "type": "intent", "intent": "Post the report" }
                }),
                name,
                None,
            )
            .await
            .unwrap();
        engine.trigger_configs.read().unwrap()[&trigger_id].clone()
    }

    async fn fire(engine: &LucidosEngine, config: &TriggerConfig) -> Uuid {
        let (outcome, thread_id) = fire_outcome(engine, config).await;
        let error = outcome.expect_err("the blocked run parks");
        assert!(run_awaits_owner(error.as_ref()), "{error}");
        thread_id
    }

    async fn fire_outcome(
        engine: &LucidosEngine,
        config: &TriggerConfig,
    ) -> (Result<(), Box<dyn std::error::Error + Send + Sync>>, Uuid) {
        let args = json!({ "command": BLOCKED_COMMAND });
        let prompt = format!("{MOCK_TOOL_CALL_SENTINEL} run_bash {args}");
        let run = engine.agent_host().process_trigger(
            engine,
            &config.id,
            &config.name,
            &config.slug,
            &prompt,
            TriggerInvocation::Schedule,
            false,
            Vec::new(),
            None,
            None,
            None,
            Uuid::new_v4(),
            None,
            FireTarget::NewThread(None),
            None,
        );
        let outcome = in_trigger_run(config, Default::default(), run)
            .await
            .map(drop);
        let thread_id = sqlx::query_scalar(
            "SELECT thread_id FROM thread_summaries WHERE trigger_id = $1 \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&config.id)
        .fetch_one(engine.pool())
        .await
        .unwrap();
        (outcome, thread_id)
    }

    async fn count(engine: &LucidosEngine, thread_id: Uuid, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = $2")
            .bind(thread_id)
            .bind(event_type)
            .fetch_one(engine.pool())
            .await
            .unwrap()
    }

    async fn status(engine: &LucidosEngine, thread_id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_one(engine.pool())
            .await
            .unwrap()
    }

    async fn answer(engine: &std::sync::Arc<LucidosEngine>, thread_id: Uuid, label: &str) {
        let (card_id, option_id): (String, String) = sqlx::query_as(
            "SELECT payload->>'tool_use_id', o->>'id' FROM events, \
                    jsonb_array_elements(payload->'options') o \
              WHERE thread_id = $1 AND event_type = 'UserQuestionAsked' AND o->>'label' = $2",
        )
        .bind(thread_id)
        .bind(label)
        .fetch_one(engine.pool())
        .await
        .unwrap();
        let owner = Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        });
        let answer = AnswerKind::Selected { option_id };
        assert!(matches!(
            answer_pending_question(engine, thread_id, card_id, answer, owner).await,
            AnswerResult::Resumed,
        ));
    }

    async fn reply_turn(engine: &LucidosEngine, thread_id: Uuid) -> Option<Uuid> {
        for _ in 0..100 {
            let turn: Option<Option<Uuid>> = sqlx::query_scalar(
                "SELECT NULLIF(payload->>'request_event_id', '')::uuid FROM events \
                 WHERE thread_id = $1 AND event_type = 'ResponseGenerated'",
            )
            .bind(thread_id)
            .fetch_optional(engine.pool())
            .await
            .unwrap();
            if let Some(turn) = turn {
                return turn;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("the resumed run never replied");
    }

    async fn executions(engine: &LucidosEngine, config: &TriggerConfig) -> i64 {
        for _ in 0..100 {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE aggregate = 'trigger' AND aggregate_id = $1 \
                 AND event_type = 'TriggerExecuted'",
            )
            .bind(&config.id)
            .fetch_one(engine.pool())
            .await
            .unwrap();
            if count > 0 {
                return count;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        0
    }

    async fn resumes_in_place(label: &'static str) {
        let (_pool, db) = setup_test_db().await;
        let (engine, _host, _workspace) = boot_scheduler_engine(&db).await;
        let config = create_trigger(&engine).await;

        let thread_id = fire(&engine, &config).await;
        assert_eq!(status(&engine, thread_id).await, "waiting_for_user_answer");
        assert_eq!(count(&engine, thread_id, "ResponseFailed").await, 0);
        let started: Uuid = sqlx::query_scalar(
            "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'TriggerStarted'",
        )
        .bind(thread_id)
        .fetch_one(engine.pool())
        .await
        .unwrap();

        answer(&engine, thread_id, label).await;

        assert_eq!(
            reply_turn(&engine, thread_id).await,
            Some(started),
            "the reply joins the parked turn"
        );
        assert_eq!(count(&engine, thread_id, "TriggerStarted").await, 1);
        assert_eq!(
            count(&engine, thread_id, "ToolCalled").await,
            1,
            "the transcript stays"
        );
        assert_eq!(count(&engine, thread_id, "ResponseFailed").await, 0);
        let runs: i64 =
            sqlx::query_scalar("SELECT count(*) FROM thread_summaries WHERE trigger_id = $1")
                .bind(&config.id)
                .fetch_one(engine.pool())
                .await
                .unwrap();
        assert_eq!(runs, 1, "no new thread");
        assert_eq!(
            executions(&engine, &config).await,
            1,
            "the resumed run closes the fire"
        );
        let grants: Vec<String> = engine.trigger_configs.read().unwrap()[&config.id]
            .program_grants
            .iter()
            .map(|grant| grant.pattern.clone())
            .collect();
        let lasting: &[&str] = if label == ALWAYS_ALLOW_LABEL {
            &[PROGRAM_GRANT]
        } else {
            &[]
        };
        assert_eq!(grants, lasting);
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn allow_once_resumes_the_blocked_run_in_place() {
        run_on_engine_runtime(
            "blocked_run_integration::allow_once_resumes_the_blocked_run_in_place",
            || resumes_in_place(ALLOW_ONCE_LABEL),
        );
    }

    #[test]
    fn always_allow_grants_the_trigger_and_resumes_in_place() {
        run_on_engine_runtime(
            "blocked_run_integration::always_allow_grants_the_trigger_and_resumes_in_place",
            || resumes_in_place(ALWAYS_ALLOW_LABEL),
        );
    }

    async fn always_deny_holds_for_that_trigger_only() {
        let (_pool, db) = setup_test_db().await;
        let (engine, _host, _workspace) = boot_scheduler_engine(&db).await;
        let denied = create_named_trigger(&engine, "Report trigger").await;
        let other = create_named_trigger(&engine, "Digest trigger").await;

        let first = fire(&engine, &denied).await;
        answer(&engine, first, ALWAYS_DENY_LABEL).await;
        let mut config = None;
        for _ in 0..100 {
            let current = engine.trigger_configs.read().unwrap()[&denied.id].clone();
            if !current.program_denies.is_empty() {
                config = Some(current);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let config = config.expect("Always deny reached the trigger");
        assert_eq!(config.program_denies, [PROGRAM_GRANT]);
        assert!(config.program_grants.is_empty(), "a deny grants nothing");
        assert!(config.folder_denies.is_empty());
        let granted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'PermissionGranted'",
        )
        .fetch_one(engine.pool())
        .await
        .unwrap();
        assert_eq!(granted, 0, "no standing deny and no grant");

        let (outcome, second) = fire_outcome(&engine, &config).await;
        let error = outcome.expect_err("the denied run fails");
        assert!(!run_awaits_owner(error.as_ref()), "{error}");
        assert_ne!(second, first);
        assert_eq!(count(&engine, second, "UserQuestionAsked").await, 0);
        let failure: String = sqlx::query_scalar(
            "SELECT payload->>'error' FROM events \
             WHERE thread_id = $1 AND event_type = 'ResponseFailed'",
        )
        .bind(second)
        .fetch_one(engine.pool())
        .await
        .unwrap();
        assert!(failure.contains(ALWAYS_DENY_LABEL), "{failure}");
        assert!(failure.contains(PROGRAM_GRANT), "{failure}");

        let asked = fire(&engine, &other).await;
        assert_eq!(count(&engine, asked, "UserQuestionAsked").await, 1);
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    async fn always_allow_resolves_covered_cards_only() {
        let (_pool, db) = setup_test_db().await;
        let (engine, _host, _workspace) = boot_scheduler_engine(&db).await;
        let granted = create_named_trigger(&engine, "Report trigger").await;
        let other = create_named_trigger(&engine, "Digest trigger").await;
        let first = fire(&engine, &granted).await;
        let second = fire(&engine, &granted).await;
        let elsewhere = fire(&engine, &other).await;
        let first_card: String = sqlx::query_scalar(
            "SELECT payload->>'tool_use_id' FROM events \
             WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
        )
        .bind(first)
        .fetch_one(engine.pool())
        .await
        .unwrap();

        answer(&engine, first, ALWAYS_ALLOW_LABEL).await;

        assert!(
            reply_turn(&engine, first).await.is_some(),
            "the granted run resumes"
        );
        let covered_by: serde_json::Value = {
            let mut found = None;
            for _ in 0..100 {
                found = sqlx::query_scalar(
                    "SELECT payload->'answer'->'by' FROM events \
                     WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered' \
                       AND payload->'answer'->>'kind' = 'GrantCovered'",
                )
                .bind(second)
                .fetch_optional(engine.pool())
                .await
                .unwrap();
                if found.is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            found.expect("the second run's card was resolved by the first card's grant")
        };
        assert_eq!(
            covered_by,
            json!({ "thread_id": first, "card_id": first_card }),
            "the resolution cites the card that made the grant"
        );
        assert!(
            reply_turn(&engine, second).await.is_some(),
            "the covered run resumes"
        );
        assert_eq!(
            count(&engine, second, "PermissionGranted").await,
            0,
            "no new grant"
        );
        assert_eq!(count(&engine, second, "ResponseFailed").await, 0);
        assert_eq!(
            count(&engine, elsewhere, "UserQuestionAnswered").await,
            0,
            "another trigger's grants do not cover its card"
        );
        assert_eq!(status(&engine, elsewhere).await, "waiting_for_user_answer");
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn always_allow_resolves_the_other_cards_it_covers_and_no_others() {
        run_on_engine_runtime(
            "blocked_run_integration::always_allow_resolves_the_other_cards_it_covers_and_no_others",
            always_allow_resolves_covered_cards_only,
        );
    }

    #[test]
    fn always_deny_ends_later_runs_of_that_trigger_without_a_card() {
        run_on_engine_runtime(
            "blocked_run_integration::always_deny_ends_later_runs_of_that_trigger_without_a_card",
            always_deny_holds_for_that_trigger_only,
        );
    }

    async fn parked_fire_reports_thread_case() {
        let (_pool, db) = setup_test_db().await;
        let (engine, _host, _workspace) = boot_scheduler_engine(&db).await;
        let config = create_trigger(&engine).await;
        let mut rx = engine.event_bus.subscribe();
        let entry_id = Uuid::new_v4();
        let args = json!({ "command": BLOCKED_COMMAND });
        let prompt = format!("{MOCK_TOOL_CALL_SENTINEL} run_bash {args}");
        let run = engine.agent_host().process_trigger(
            &engine,
            &config.id,
            &config.name,
            &config.slug,
            &prompt,
            TriggerInvocation::Schedule,
            false,
            Vec::new(),
            None,
            None,
            None,
            entry_id,
            None,
            FireTarget::NewThread(None),
            None,
        );
        let outcome = in_trigger_run(&config, Default::default(), run).await;
        let error = outcome.expect_err("the blocked run parks");
        assert!(run_awaits_owner(error.as_ref()), "{error}");
        let thread_id: Uuid = sqlx::query_scalar(
            "SELECT thread_id FROM thread_summaries WHERE trigger_id = $1 \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&config.id)
        .fetch_one(engine.pool())
        .await
        .unwrap();
        let mut reported = None;
        loop {
            match rx.try_recv() {
                Ok(emitted) => {
                    if let BusEvent::System(SystemEvent::ThreadQueueAdmitted {
                        entry_id: id,
                        thread_id: Some(thread),
                        ..
                    }) = &emitted.typed
                    {
                        if *id == entry_id {
                            reported = Some(*thread);
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
        assert_eq!(
            reported,
            Some(thread_id),
            "a fire that parks reaches no later point to report its thread"
        );
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn a_parked_fire_reports_its_thread_to_its_queue_entry() {
        run_on_engine_runtime(
            "blocked_run_integration::a_parked_fire_reports_its_thread_to_its_queue_entry",
            parked_fire_reports_thread_case,
        );
    }
}

#[tokio::test]
async fn every_slice_is_the_body_its_own_route_answers() {
    if !lucidos_engine::test_support::in_engine_child(
        "every_slice_is_the_body_its_own_route_answers",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _host, workspace) = boot_scheduler_engine(&db).await;
    lucidos_api::test_support::bootstrap_scheduler_cases::every_slice_is_the_body_its_own_route_answers_case(
        engine.clone(),
        workspace.path().to_path_buf(),
    )
    .await;
    engine.pool().close().await;
    pool.close().await;
    lucidos_engine::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unchanged_workspace_answers_not_modified() {
    if !lucidos_engine::test_support::in_engine_child("an_unchanged_workspace_answers_not_modified")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _host, workspace) = boot_scheduler_engine(&db).await;
    lucidos_api::test_support::bootstrap_scheduler_cases::an_unchanged_workspace_answers_not_modified_case(
        engine.clone(),
        workspace.path().to_path_buf(),
    )
    .await;
    engine.pool().close().await;
    pool.close().await;
    lucidos_engine::test_support::teardown_test_db(&db).await;
}

#[path = "../../lucidos-engine/tests/kernel_engine/thread_users_scheduler_tests.rs"]
mod thread_users_scheduler_cases;

#[tokio::test]
async fn durable_delivery_recovers_frozen_audiences_without_rewatching() {
    if !lucidos_engine::test_support::in_engine_child(
        "durable_delivery_recovers_frozen_audiences_without_rewatching",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _host, _workspace) = boot_scheduler_engine(&db).await;
    thread_users_scheduler_cases::durable_delivery_recovers_frozen_audiences_without_rewatching(
        engine.clone(),
    )
    .await;
    engine.pool().close().await;
    pool.close().await;
    lucidos_engine::test_support::teardown_test_db(&db).await;
}
