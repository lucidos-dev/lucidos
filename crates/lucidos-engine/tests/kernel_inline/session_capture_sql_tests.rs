pub use super::*;

mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use sqlx::postgres::PgPoolOptions;

    #[tokio::test]
    async fn capture_planner_settings_do_not_leak_to_the_pool() {
        let (pool, db) = setup_test_db().await;
        let single = PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let bitmapscan = || sqlx::query_scalar::<_, String>("SHOW enable_bitmapscan");
        assert_eq!(bitmapscan().fetch_one(&single).await.unwrap(), "on");
        let mut tx = begin_latest_capture_read(&single).await.unwrap();
        assert_eq!(bitmapscan().fetch_one(&mut *tx).await.unwrap(), "off");
        tx.commit().await.unwrap();
        assert_eq!(bitmapscan().fetch_one(&single).await.unwrap(), "on");
        single.close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
