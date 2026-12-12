use sqlx::{PgPool, Postgres, Transaction};

// INVARIANT: Prefer ordered index scans for latest-capture probes. Bitmap scans
// read and sort the whole session, and JIT costs more than the probes.
pub async fn begin_latest_capture_read(
    pool: &PgPool,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    for setting in ["SET LOCAL jit = off", "SET LOCAL enable_bitmapscan = off"] {
        sqlx::query(setting).execute(&mut *tx).await?;
    }
    Ok(tx)
}

pub const MAIN_SESSION_CAPTURE: &str = "event_type = 'ContextCaptured' \
     AND payload->>'parent_tool_use_id' IS NULL \
     AND payload->'usage'->>'input_tokens' IS NOT NULL \
     AND COALESCE(payload->>'purpose', 'turn') = 'turn'";

pub(crate) fn current_session_capture_sql(thread: &str) -> String {
    format!(
        "{MAIN_SESSION_CAPTURE} AND {}",
        super::session_scope::in_current_session_sql(thread, "sequence")
    )
}

fn latest_capture_started(thread: &str, predicate: &str) -> String {
    latest_capture_started_in_any_session(
        thread,
        &format!(
            "{predicate} AND {}",
            super::session_scope::in_current_session_sql(thread, "e.sequence")
        ),
    )
}

pub const CAPTURE_STARTED: &str =
    "e.created - make_interval(secs => COALESCE((e.payload->>'duration_ms')::float8, 0) / 1000)";

fn latest_capture_started_in_any_session(thread: &str, predicate: &str) -> String {
    format!(
        "(SELECT {CAPTURE_STARTED} \
            FROM events e \
           WHERE e.thread_id = {thread} AND {predicate} \
           ORDER BY e.sequence DESC LIMIT 1)"
    )
}

pub fn last_turn_started_sql(thread: &str) -> String {
    latest_capture_started(thread, MAIN_SESSION_CAPTURE)
}

fn real_request_sql() -> String {
    format!(
        "{MAIN_SESSION_CAPTURE} AND NOT EXISTS ( \
           SELECT 1 FROM events a \
            WHERE a.id = NULLIF(e.payload->>'request_event_id', '')::uuid \
              AND a.event_type = 'PromptInjected' \
              AND a.payload->'origin'->'reason'->>'kind' = '{}')",
        crate::engine::thread_events::CACHE_KEEP_ALIVE_REASON_KIND
    )
}

pub fn last_real_request_started_sql(thread: &str) -> String {
    latest_capture_started_in_any_session(thread, &real_request_sql())
}

pub fn first_real_request_started_after_sql(thread: &str, sequence: &str) -> String {
    format!(
        "(SELECT {CAPTURE_STARTED} \
            FROM events e \
           WHERE e.thread_id = {thread} AND e.sequence > {sequence} AND {} \
           ORDER BY e.sequence LIMIT 1)",
        real_request_sql()
    )
}

pub fn last_cache_refresh_started_sql(thread: &str) -> String {
    let beat = latest_capture_started(
        thread,
        &format!(
            "event_type = 'ContextCaptured' AND payload->>'purpose' = '{}'",
            crate::engine::ContextPurpose::CacheKeepAlive.wire()
        ),
    );
    format!("GREATEST({}, {beat})", last_turn_started_sql(thread))
}

#[cfg(test)]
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
