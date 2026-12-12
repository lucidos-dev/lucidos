use super::*;

#[tokio::test]
async fn durable_announcement_retries_emit_only_once_and_refuse_identity_reuse() {
    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    let mut receiver = bus.subscribe();
    let id = uuid::Uuid::new_v4();
    let handle = lucidos_events::core::snapshot::handle::Handle::generate();
    let event = |passed| SystemEvent::SnapshotChecked {
        workspace_id: "example".into(),
        handle: handle.clone(),
        job_id: id,
        actor: None,
        passed,
    };
    let (first, second) = tokio::join!(
        bus.emit_system_once(id, event(true)),
        bus.emit_system_once(id, event(true)),
    );
    assert_eq!(first.unwrap().seq, second.unwrap().seq);
    receiver.try_recv().unwrap();
    assert!(receiver.try_recv().is_err());

    let (restarted, _callbacks) = EventBus::new(pool.clone());
    let mut after_restart = restarted.subscribe();
    restarted.emit_system_once(id, event(true)).await.unwrap();
    assert!(after_restart.try_recv().is_err());
    assert!(restarted.emit_system_once(id, event(false)).await.is_err());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn durable_announcement_refuses_transient_events() {
    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    assert!(bus
        .emit_system_once(
            uuid::Uuid::new_v4(),
            SystemEvent::BackupProgress {
                phase: "test".into(),
                progress: 0,
                total: 1,
            }
        )
        .await
        .is_err());
    pool.close().await;
    teardown_test_db(&db).await;
}
