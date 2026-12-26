use sqlx::postgres::PgPoolOptions;
use sqlx::{Executor, Row};

/// INVARIANT: A connection goes back to the pool only outside a transaction.
///
/// sqlx 0.8 does not guarantee this. A `begin()` dropped after its `BEGIN`
/// was sent leaves the server inside a transaction that sqlx never counted,
/// so no rollback is queued. Later autocommit writes on that connection
/// report success but commit nothing. They also keep their row locks, so
/// the next writer of the same row waits.
///
/// A simple-protocol query outside a transaction starts its own, so `now()`
/// equals `statement_timestamp()`. Inside one, `now()` is the earlier start.
/// The extended protocol gives no such guarantee. A bare `&str` with no
/// arguments is what makes sqlx send the simple protocol, so keep it bare.
/// A connection that fails the check is closed, and the server rolls back.
pub fn discard_leaked_transactions(options: PgPoolOptions) -> PgPoolOptions {
    options.after_release(|conn, _meta| {
        Box::pin(async move {
            let leaked: bool = conn
                .fetch_one("SELECT now() <> statement_timestamp()")
                .await?
                .try_get(0)?;
            if leaked {
                crate::log_legacy!(
                    "[DbPool] Closed a connection returned inside an open transaction (a cancelled begin)"
                );
            }
            Ok(!leaked)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db, test_db_url};
    use std::time::Duration;

    #[tokio::test]
    async fn a_cancelled_begin_never_swallows_later_writes() {
        let (pool, db_name) = setup_test_db().await;
        sqlx::query("CREATE TABLE leak_probe (k TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        let single = discard_leaked_transactions(PgPoolOptions::new().max_connections(1))
            .connect(&test_db_url(&db_name))
            .await
            .unwrap();

        {
            let begin = single.begin_with("BEGIN; SELECT pg_sleep(1)");
            tokio::pin!(begin);
            let server_runs_begin = async {
                while sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND pid <> pg_backend_pid() \
                     AND query LIKE 'BEGIN; SELECT pg_sleep%'",
                )
                .fetch_one(&pool)
                .await
                .unwrap()
                    == 0
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::select! {
                _ = &mut begin => panic!("the begin must still be waiting on its reply"),
                seen = tokio::time::timeout(Duration::from_secs(10), server_runs_begin) => {
                    seen.expect("the server must receive the BEGIN before the cancel");
                }
            }
        }

        tokio::time::timeout(
            Duration::from_secs(10),
            sqlx::query("INSERT INTO leak_probe VALUES ('k')").execute(&single),
        )
        .await
        .expect("the write must not wait")
        .unwrap();

        let committed: i64 = sqlx::query_scalar("SELECT count(*) FROM leak_probe")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            committed, 1,
            "the write must commit, not sit in a leaked transaction"
        );

        single.close().await;
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_clean_connection_stays_in_the_pool() {
        let (pool, db_name) = setup_test_db().await;
        let single = discard_leaked_transactions(PgPoolOptions::new().max_connections(1))
            .connect(&test_db_url(&db_name))
            .await
            .unwrap();
        let backend = || sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&single);

        let first = backend().await.unwrap();
        let mut tx = single.begin().await.unwrap();
        sqlx::query("SELECT 1").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        assert_eq!(backend().await.unwrap(), first);

        single.close().await;
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
