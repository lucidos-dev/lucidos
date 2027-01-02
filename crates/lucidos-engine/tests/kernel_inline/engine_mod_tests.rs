pub use super::*;

mod model_call_trigger_tests {
    use crate::engine::event_bus::EventBus;
    use crate::engine::model_call::CallDetail;
    use crate::engine::{AuxCapture, ContextPurpose};
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn a_capture_stated_as_a_trigger_fire_stamps_its_row() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());

        AuxCapture::for_thread_or_home(&bus, None, ContextPurpose::Proxy)
            .for_trigger_fire(Some("trg-hourly".into()))
            .record_usage_detailed("gpt-5.4", 10, None, CallDetail::default())
            .await;
        crate::scheduler::user_tasks::ACTIVE_TRIGGER_ID
            .scope("trg-ambient".into(), async {
                AuxCapture::for_thread_or_home(&bus, None, ContextPurpose::Proxy)
                    .record_usage_detailed("gpt-5.4", 10, None, CallDetail::default())
                    .await;
            })
            .await;

        let stamps: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT emitting_trigger_id FROM events \
             WHERE event_type = 'ContextCaptured' ORDER BY sequence",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(stamps, vec![Some("trg-hourly".to_string()), None]);
        teardown_test_db(&db).await;
    }
}
