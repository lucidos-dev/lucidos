pub use super::*;

mod tests {
    use super::*;
    #[test]
    fn only_opted_in_known_activity_holds() {
        let active = ActiveThreads {
            count: 2,
            threads: vec![],
        };
        assert!(matches!(
            build_deferral(Some("while-coding"), Some(active.clone())),
            BuildDeferral::Defer(_)
        ));
        for pref in [None, Some("never"), Some("unknown")] {
            assert_eq!(
                build_deferral(pref, Some(active.clone())),
                BuildDeferral::Admit
            );
        }
        assert_eq!(
            build_deferral(Some("while-coding"), None),
            BuildDeferral::Admit
        );
        assert_eq!(
            build_deferral(Some("while-coding"), Some(ActiveThreads::default())),
            BuildDeferral::Admit
        );
    }

    #[tokio::test]
    async fn projection_definition_covers_every_active_state() {
        use crate::test_support::{setup_test_db, teardown_test_db};
        let (pool, db) = setup_test_db().await;
        let id = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO thread_summaries(thread_id, title, status, is_coding_agent) VALUES ($1, 'Worker', 'idle', true)").bind(id).execute(&pool).await.unwrap();
        assert_eq!(prefs::DEFER_VERSION_BUILDS.read(&pool).await, "never");
        for (status, keep_alive, waits, expected) in [
            ("running", false, 0, 1),
            ("running", true, 0, 0),
            ("paused", false, 0, 1),
            ("waiting_for_user_answer", false, 0, 1),
            ("idle", false, 1, 1),
            ("finished", false, 1, 1),
            ("idle", false, 0, 0),
            ("finished", false, 0, 0),
            ("failed", false, 0, 0),
            ("canceled", false, 0, 0),
            ("archived", false, 0, 0),
        ] {
            sqlx::query("UPDATE thread_summaries SET status=$2, keep_alive_turn=$3, live_event_wait_count=$4 WHERE thread_id=$1").bind(id).bind(status).bind(keep_alive).bind(waits).execute(&pool).await.unwrap();
            assert_eq!(
                active_coding_threads(&pool).await.unwrap().count,
                expected,
                "{status}, keep_alive={keep_alive}, waits={waits}"
            );
        }
        sqlx::query(
            "UPDATE thread_summaries SET status='waiting_for_user_answer', keep_alive_turn=false, \
             live_event_wait_count=0, hold = jsonb_build_object(\
                'reason', 'Paused', 'hold_id', gen_random_uuid(), \
                'root_thread_id', $1, 'placed_at', now()) \
             WHERE thread_id=$1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            active_coding_threads(&pool).await.unwrap().count,
            0,
            "held thread waiting for answer must not defer builds"
        );
        sqlx::query("UPDATE thread_summaries SET status='running' WHERE thread_id=$1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            active_coding_threads(&pool).await.unwrap().count,
            1,
            "held thread that is still running must keep deferring builds"
        );
        sqlx::query(
            "UPDATE thread_summaries SET status='waiting_for_user_answer', hold=NULL WHERE thread_id=$1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            active_coding_threads(&pool).await.unwrap().count,
            1,
            "lifting the hold restores active coding thread deferral"
        );
        sqlx::query("UPDATE thread_summaries SET is_coding_agent=false, status='running', live_event_wait_count=1 WHERE thread_id=$1").bind(id).execute(&pool).await.unwrap();
        assert_eq!(active_coding_threads(&pool).await.unwrap().count, 0);
        pool.close().await;
        assert_eq!(automatic_build_deferral(&pool).await, BuildDeferral::Admit);
        teardown_test_db(&db).await;
    }
}
