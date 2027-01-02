pub use super::*;

mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[test]
    fn a_thread_holds_one_session_at_a_time() {
        let sessions = LiveVoiceSessions::new();
        let thread = Uuid::new_v4();
        let first = sessions.claim(thread, Uuid::new_v4());
        assert!(first.is_some());
        assert!(sessions.claim(thread, Uuid::new_v4()).is_none());
    }

    #[test]
    fn dropping_the_slot_frees_the_thread() {
        let sessions = LiveVoiceSessions::new();
        let thread = Uuid::new_v4();
        drop(sessions.claim(thread, Uuid::new_v4()));
        assert!(sessions.claim(thread, Uuid::new_v4()).is_some());
    }

    #[test]
    fn two_threads_can_each_hold_a_call() {
        let sessions = LiveVoiceSessions::new();
        let a = sessions.claim(Uuid::new_v4(), Uuid::new_v4());
        let b = sessions.claim(Uuid::new_v4(), Uuid::new_v4());
        assert!(a.is_some(), "the first thread takes its slot");
        assert!(b.is_some(), "a second thread is not blocked by the first");
    }

    async fn a_thread(pool: &sqlx::PgPool, source: &str, state: &str) -> Uuid {
        let thread_id = Uuid::new_v4();
        sqlx::query("INSERT INTO thread_summaries (thread_id, source, state) VALUES ($1, $2, $3)")
            .bind(thread_id)
            .bind(source)
            .bind(state)
            .execute(pool)
            .await
            .expect("create the thread");
        thread_id
    }

    #[tokio::test]
    async fn a_threads_source_names_who_holds_it() {
        let (pool, db_name) = setup_test_db().await;

        for state in ["composing", "active"] {
            assert_eq!(
                doer_for(&pool, a_thread(&pool, "chat", state).await).await,
                ThreadDoer::LucidosAgent
            );
            assert_eq!(
                doer_for(&pool, a_thread(&pool, "claude_code", state).await).await,
                ThreadDoer::CodingAgent
            );
        }

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_trigger_thread_is_the_lucidos_agents() {
        let (pool, db_name) = setup_test_db().await;
        let thread_id = a_thread(&pool, "trigger", "active").await;

        assert_eq!(doer_for(&pool, thread_id).await, ThreadDoer::LucidosAgent);

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_missing_thread_is_its_own_answer() {
        let (pool, db_name) = setup_test_db().await;

        assert_eq!(
            doer_for(&pool, Uuid::new_v4()).await,
            ThreadDoer::NoSuchThread
        );

        teardown_test_db(&db_name).await;
    }
}
