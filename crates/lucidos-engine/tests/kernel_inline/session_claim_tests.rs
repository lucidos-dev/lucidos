pub use super::*;

mod backend_tests {
    use super::*;

    #[tokio::test]
    async fn backend_resolution_distinguishes_an_absent_backend_from_an_unknown_one() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        let thread_id = Uuid::new_v4();

        assert_eq!(
            engine.thread_coding_agent(thread_id).await.unwrap(),
            CodingAgent::ClaudeCode
        );
        assert_eq!(
            resolve_thread_coding_agent(&pool, thread_id, None)
                .await
                .unwrap(),
            CodingAgent::ClaudeCode
        );
        sqlx::query(
            "INSERT INTO thread_summaries
             (thread_id, title, source, coding_agent, message_count, last_activity, has_response, is_saved)
             VALUES ($1, 't', 'claude_code', 'pi-next', 1, NOW(), FALSE, FALSE)"
        )
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();

        assert!(engine
            .thread_coding_agent(thread_id)
            .await
            .unwrap_err()
            .to_string()
            .contains("pi-next"));
        assert!(
            resolve_thread_coding_agent(&pool, thread_id, Some(CodingAgent::ClaudeCode))
                .await
                .unwrap_err()
                .to_string()
                .contains("pi-next")
        );
        drop(engine);
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }
}
