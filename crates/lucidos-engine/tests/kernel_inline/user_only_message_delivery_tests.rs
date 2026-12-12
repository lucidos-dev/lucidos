pub use super::*;

mod tests {
    use super::*;
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::{EventMeta, ThreadEvent};
    use crate::test_support::{setup_test_db, teardown_test_db};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn recorded_intent_recovers_and_completed_intent_does_not_replay() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = Uuid::new_v4();
        let id = Uuid::new_v4();
        let notice = UserOnlyMessageNotice {
            thread_id: thread,
            event_id: Some(id),
            text: "Hello".into(),
            mentions: vec!["sam".into()],
            user_only: true,
            sender: None,
        };
        sqlx::query("INSERT INTO user_only_message_notices (event_id, notice) VALUES ($1, $2)")
            .bind(id)
            .bind(sqlx::types::Json(notice))
            .execute(&pool)
            .await
            .unwrap();
        let attempts = AtomicUsize::new(0);
        drain_with(&pool, |_| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            0,
            "unrecorded sends cannot push"
        );
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::UserOnlyMessagePosted {
                text: "Hello".into(),
                user_image_hashes: vec![],
                device_id: None,
                mentioned_user_ids: vec!["sam".into()],
            },
            meta: EventMeta {
                event_id: Some(id),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
        assert!(
            drain_with(&pool, |_| async { Err("interrupted delivery".into()) })
                .await
                .is_err()
        );
        sqlx::query("UPDATE user_only_message_notices SET retry_after = now()")
            .execute(&pool)
            .await
            .unwrap();
        drain_with(&pool, |notice| {
            assert_eq!(notice.event_id, Some(id));
            async {
                attempts.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
        drain_with(&pool, |_| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "completed notices do not replay after recovery"
        );
        teardown_test_db(&db).await;
    }
    async fn seed_notice(pool: &sqlx::PgPool, bus: &EventBus) -> Uuid {
        let id = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let notice = UserOnlyMessageNotice {
            thread_id: thread,
            event_id: Some(id),
            text: "Hello".into(),
            mentions: vec!["sam".into()],
            user_only: true,
            sender: None,
        };
        sqlx::query("INSERT INTO user_only_message_notices (event_id, notice) VALUES ($1, $2)")
            .bind(id)
            .bind(sqlx::types::Json(notice))
            .execute(pool)
            .await
            .unwrap();
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::UserOnlyMessagePosted {
                text: "Hello".into(),
                user_image_hashes: vec![],
                device_id: None,
                mentioned_user_ids: vec!["sam".into()],
            },
            meta: EventMeta {
                event_id: Some(id),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn failed_notice_does_not_starve_later_messages() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let failed = seed_notice(&pool, &bus).await;
        let later = seed_notice(&pool, &bus).await;
        let delivered = std::sync::Mutex::new(Vec::new());
        assert!(drain_with(&pool, |notice| {
            let delivered = &delivered;
            async move {
                if notice.event_id == Some(failed) {
                    return Err("transport failed".into());
                }
                delivered.lock().unwrap().push(notice.event_id.unwrap());
                Ok(())
            }
        })
        .await
        .is_err());
        assert_eq!(*delivered.lock().unwrap(), vec![later]);
        let attempts = AtomicUsize::new(0);
        drain_with(&pool, |_| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            0,
            "failed sends back off and completed sends stay completed"
        );
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn concurrent_workers_dispatch_once() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        seed_notice(&pool, &bus).await;
        let entered = tokio::sync::Notify::new();
        let attempts = AtomicUsize::new(0);
        let first = drain_with(&pool, |_| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            entered.notify_one();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            Ok(())
        });
        let second = async {
            entered.notified().await;
            drain_with(&pool, |_| async {
                attempts.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await
        };
        let (first, second) = tokio::join!(first, second);
        first.unwrap();
        second.unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
