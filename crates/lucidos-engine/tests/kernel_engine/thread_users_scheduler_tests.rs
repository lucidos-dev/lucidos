use std::collections::BTreeSet;
use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::thread_events::{
    ActorMode, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use lucidos_engine::engine::thread_users::{
    on_user_only_message, record, roles, MessagePlan, UserOnlyMessageNotice,
};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::gateway_users::{User, UserSnapshot};
use lucidos_engine::test_support::seed_device;

fn device(id: &str) -> MessageOrigin {
    MessageOrigin::Device {
        device_id: id.into(),
    }
}

fn user(id: &str, emails: &[&str], devices: &[&str]) -> User {
    User {
        id: id.into(),
        name: id.to_uppercase(),
        emails: emails.iter().map(|e| e.to_string()).collect(),
        device_ids: devices.iter().map(|d| d.to_string()).collect(),
    }
}

fn team() -> UserSnapshot {
    UserSnapshot {
        users: vec![
            user("sam", &["sam@example.com"], &["sam-phone", "sam-laptop"]),
            user("kim", &["kim@example.com"], &["kim-phone"]),
        ],
        relayed: vec![],
    }
}

async fn start_thread(bus: &EventBus, thread_id: Uuid, origin: MessageOrigin) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "fix the login bug".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode: ActorMode::Human,
            model: None,
            reasoning_effort: None,
            origin: Some(origin),
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

async fn count(pool: &PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub async fn durable_delivery_recovers_frozen_audiences_without_rewatching(
    engine: Arc<LucidosEngine>,
) {
    let pool = engine.pool().clone();
    let bus = &engine.event_bus;
    let mut snapshot = team();
    snapshot.users.push(user("lee", &[], &["lee-phone"]));
    snapshot.users.push(user("pat", &[], &["pat-phone"]));
    seed_device(&pool, "kim-phone", Some("Lucidos-Desktop"), None).await;
    for user_only in [false, true] {
        let thread = Uuid::new_v4();
        start_thread(bus, thread, device("sam-phone")).await;
        record(
            bus,
            thread,
            ThreadEvent::RootThreadDriverTaken,
            Some(device("kim-phone")),
        )
        .await
        .unwrap();
        record(
            bus,
            thread,
            ThreadEvent::RootThreadWatched { user_id: None },
            Some(device("lee-phone")),
        )
        .await
        .unwrap();
        let id = Uuid::new_v4();
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::UserOnlyMessagePosted {
                text: "Hello".into(),
                user_image_hashes: vec![],
                device_id: None,
                mentioned_user_ids: vec!["kim".into(), "pat".into()],
            },
            meta: EventMeta {
                event_id: Some(id),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
        let notice = UserOnlyMessageNotice {
            thread_id: thread,
            event_id: Some(id),
            text: "Hello".into(),
            mentions: vec!["kim".into(), "pat".into()],
            user_only,
            sender: Some(device("sam-phone")),
        };
        sqlx::query("INSERT INTO user_only_message_notices (event_id, notice) VALUES ($1, $2)")
            .bind(id)
            .bind(sqlx::types::Json(&notice))
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            on_user_only_message(&engine, notice.clone(), &snapshot)
                .await
                .is_err(),
            "native client has not acknowledged"
        );
        lucidos_engine::core::DevicePresenceStore::record_visible(&pool, "kim-phone")
            .await
            .unwrap();
        let mut retry_events = bus.subscribe();
        assert!(on_user_only_message(&engine, notice.clone(), &snapshot)
            .await
            .is_err());
        while let Ok(event) = retry_events.try_recv() {
            assert!(
                !matches!(
                    event.typed,
                    BusEvent::System(
                        lucidos_engine::engine::event_bus::SystemEvent::PresenceCheck { .. }
                    )
                ),
                "pending retries must reuse their first presence decision"
            );
        }
        let notification_count = if user_only { 3 } else { 2 };
        let notifications: Vec<(Uuid, Option<Vec<String>>)> =
            sqlx::query_as("SELECT id, audience FROM notifications WHERE thread_id = $1")
                .bind(thread)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            notifications.len(),
            notification_count,
            "pending driver delivery cannot starve other recipients"
        );
        let recipients: BTreeSet<String> = notifications
            .iter()
            .flat_map(|(_, audience)| audience.clone().unwrap())
            .collect();
        let mut expected = BTreeSet::from(["kim-phone".to_string(), "pat-phone".to_string()]);
        if user_only {
            expected.insert("lee-phone".into());
        }
        assert_eq!(recipients, expected);
        assert_eq!(count(&pool, thread, "RootThreadWatched").await, 2);
        record(
            bus,
            thread,
            ThreadEvent::RootThreadUnwatched,
            Some(device("pat-phone")),
        )
        .await
        .unwrap();
        for (notification, audience) in &notifications {
            if !audience
                .as_ref()
                .is_some_and(|devices| devices.iter().any(|id| id == "kim-phone"))
            {
                continue;
            }
            lucidos_engine::scheduler::push::record_push_receipt(
                &pool,
                *notification,
                "native:kim-phone",
            )
            .await
            .unwrap();
        }
        let collapsed = UserSnapshot {
            users: vec![user("sam", &[], &["new-device"])],
            relayed: vec![],
        };
        on_user_only_message(&engine, notice.clone(), &collapsed)
            .await
            .unwrap();
        let frozen: sqlx::types::Json<MessagePlan> = sqlx::query_scalar(
            "SELECT deliveries FROM user_only_message_notices WHERE event_id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let frozen_devices: BTreeSet<String> = frozen
            .0
            .deliveries
            .into_iter()
            .flat_map(|delivery| delivery.devices)
            .collect();
        assert_eq!(frozen_devices, expected);
        assert_eq!(count(&pool, thread, "RootThreadWatched").await, 2);
        assert!(!roles(&pool, thread, &snapshot)
            .await
            .unwrap()
            .watchers
            .iter()
            .any(|user| user.id == "pat"));
        let incomplete: i64 = sqlx::query_scalar("SELECT count(*) FROM user_only_message_dispatches d JOIN notifications n ON n.id = d.notification_id WHERE n.thread_id = $1 AND NOT d.completed")
            .bind(thread).fetch_one(&pool).await.unwrap();
        assert_eq!(incomplete, 0);
        let mut receiver = bus.subscribe();
        on_user_only_message(&engine, notice, &collapsed)
            .await
            .unwrap();
        assert!(
            receiver.try_recv().is_err(),
            "completed dispatch must emit nothing on replay"
        );
    }
    let browser_thread = Uuid::new_v4();
    start_thread(bus, browser_thread, device("sam-phone")).await;
    let browser_event: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'MessageReceived'",
    )
    .bind(browser_thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    let browser_notice = UserOnlyMessageNotice {
        thread_id: browser_thread,
        event_id: Some(browser_event),
        text: "Hello browser".into(),
        mentions: vec!["pat".into()],
        user_only: false,
        sender: Some(device("sam-phone")),
    };
    sqlx::query("INSERT INTO user_only_message_notices (event_id, notice) VALUES ($1, $2)")
        .bind(browser_event)
        .bind(sqlx::types::Json(&browser_notice))
        .execute(&pool)
        .await
        .unwrap();
    lucidos_engine::core::DevicePresenceStore::record_visible(&pool, "pat-phone")
        .await
        .unwrap();
    let mut receiver = bus.subscribe();
    on_user_only_message(&engine, browser_notice.clone(), &snapshot)
        .await
        .unwrap();
    let mut checked_browser = false;
    while let Ok(event) = receiver.try_recv() {
        if let BusEvent::System(lucidos_engine::engine::event_bus::SystemEvent::PresenceCheck {
            audience,
            ..
        }) = event.typed
        {
            assert_eq!(audience, Some(vec!["pat-phone".into()]));
            checked_browser = true;
        }
    }
    assert!(
        checked_browser,
        "browser-only recipients need the in-app surface"
    );
    on_user_only_message(&engine, browser_notice, &snapshot)
        .await
        .unwrap();
    assert!(
        receiver.try_recv().is_err(),
        "completed browser delivery must not repeat its toast check"
    );
    let shrinking_thread = Uuid::new_v4();
    start_thread(bus, shrinking_thread, device("sam-phone")).await;
    let shrinking_event: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'MessageReceived'",
    )
    .bind(shrinking_thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    let shrinking_notice = UserOnlyMessageNotice {
        thread_id: shrinking_thread,
        event_id: Some(shrinking_event),
        text: "Hello Kim".into(),
        mentions: vec!["kim".into()],
        user_only: false,
        sender: Some(device("sam-phone")),
    };
    sqlx::query("INSERT INTO user_only_message_notices (event_id, notice) VALUES ($1, $2)")
        .bind(shrinking_event)
        .bind(sqlx::types::Json(&shrinking_notice))
        .execute(&pool)
        .await
        .unwrap();
    let one_user = UserSnapshot {
        users: vec![user("kim", &[], &["kim-phone"])],
        relayed: vec![],
    };
    assert!(
        on_user_only_message(&engine, shrinking_notice.clone(), &one_user)
            .await
            .is_err()
    );
    let notification: Uuid =
        sqlx::query_scalar("SELECT id FROM notifications WHERE thread_id = $1")
            .bind(shrinking_thread)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(lucidos_engine::scheduler::NotificationStore::mark_read(
        &pool,
        bus,
        &lucidos_engine::gateway_users::Reader::Team,
        notification,
        Some(device("kim-phone")),
    )
    .await
    .unwrap());
    let mut after_read = bus.subscribe();
    on_user_only_message(&engine, shrinking_notice, &one_user)
        .await
        .unwrap();
    while let Ok(event) = after_read.try_recv() {
        assert!(
            !matches!(
                event.typed,
                BusEvent::System(
                    lucidos_engine::engine::event_bus::SystemEvent::NativePushRequested { .. }
                )
            ),
            "reading a pending native notification cancels its retry"
        );
    }
    let shared_thread = Uuid::new_v4();
    start_thread(bus, shared_thread, device("sam-phone")).await;
    let shared_event: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'MessageReceived'",
    )
    .bind(shared_thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    let shared_notice = UserOnlyMessageNotice {
        thread_id: shared_thread,
        event_id: Some(shared_event),
        text: "Read independently".into(),
        mentions: vec!["kim".into(), "lee".into()],
        user_only: false,
        sender: Some(device("sam-phone")),
    };
    sqlx::query("INSERT INTO user_only_message_notices (event_id, notice) VALUES ($1, $2)")
        .bind(shared_event)
        .bind(sqlx::types::Json(&shared_notice))
        .execute(&pool)
        .await
        .unwrap();
    seed_device(&pool, "lee-phone", Some("Lucidos-Desktop"), None).await;
    let lee_push = Arc::new(tokio::sync::Notify::new());
    let kim_push = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut events = bus.subscribe();
    let responder = tokio::spawn({
        let engine = engine.clone();
        let lee_push = lee_push.clone();
        let kim_push = kim_push.clone();
        async move {
            while let Ok(event) = events.recv().await {
                match event.typed {
                    BusEvent::System(
                        lucidos_engine::engine::event_bus::SystemEvent::PresenceCheck {
                            notification_id,
                            audience: Some(devices),
                            ..
                        },
                    ) if devices.iter().any(|id| id == "kim-phone") => {
                        engine.presence_tracker.record(
                            lucidos_engine::engine::presence_tracker::PresencePongRequest {
                                notification_id,
                                device_id: "kim-phone".into(),
                                outcome: lucidos_engine::scheduler::PresenceOutcome::Shown,
                            },
                        );
                    }
                    BusEvent::System(
                        lucidos_engine::engine::event_bus::SystemEvent::NativePushRequested {
                            audience: Some(devices),
                            ..
                        },
                    ) => {
                        if devices.iter().any(|id| id == "lee-phone") {
                            lee_push.notify_one();
                        }
                        if devices.iter().any(|id| id == "kim-phone") {
                            kim_push.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    _ => {}
                }
            }
        }
    });
    let delivered = on_user_only_message(&engine, shared_notice, &snapshot).await;
    assert!(
        delivered.is_err(),
        "Lee still needs native delivery after Kim handles the toast"
    );
    tokio::time::timeout(std::time::Duration::from_secs(2), lee_push.notified())
        .await
        .expect("Lee must receive an OS surface request");
    assert!(
        !kim_push.load(std::sync::atomic::Ordering::SeqCst),
        "Kim already handled the in-app surface"
    );
    responder.abort();
    assert!(responder.await.unwrap_err().is_cancelled());
}
