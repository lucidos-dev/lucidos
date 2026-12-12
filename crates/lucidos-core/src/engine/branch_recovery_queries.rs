use uuid::Uuid;

use crate::engine::continuation_reason::AUTO_RESUME_AFTER_SWITCH_REASON;
use crate::engine::event_bus::turn_state::{
    backfill_done, RESTORE_REQUEST_TYPES_SQL, SESSION_ENDED_MID_TURN_REASONS_SQL,
    TURN_ENDED_EVENT_TYPES_SQL, TURN_PROGRESSION_EVENT_TYPES_SQL,
};

fn restore_request_after_sql(id: &str, floor: &str, automatic_reason: &str) -> String {
    format!("EXISTS (SELECT 1 FROM events r WHERE r.aggregate_id = {id} \
        AND r.sequence > {floor} \
        AND (r.event_type IN ({RESTORE_REQUEST_TYPES_SQL}) \
          OR (r.event_type = 'ContinuationStarted' AND r.payload->>'reason' IS DISTINCT FROM {automatic_reason})))")
}

pub async fn restored_recovery_branches(
    pool: &sqlx::PgPool,
) -> Result<Option<std::collections::HashMap<String, Uuid>>, sqlx::Error> {
    let Some(boundary) = lucidos_store::core::restore_boundary::read(pool).await? else {
        return Ok(None);
    };
    let fresh_request = restore_request_after_sql("s.aggregate_id", "$1", "$2");
    let branches: Vec<(String, Uuid)> = sqlx::query_as(&format!(
        "SELECT DISTINCT ON (s.payload->>'branch') s.payload->>'branch', s.aggregate_id::uuid FROM \
           (SELECT DISTINCT ON (aggregate_id) aggregate_id, payload, sequence FROM events \
            WHERE event_type = 'SessionStarted' ORDER BY aggregate_id, sequence DESC) s \
         WHERE s.payload->>'branch' IS NOT NULL \
         AND {fresh_request} \
         ORDER BY s.payload->>'branch', s.sequence DESC"
    ))
    .bind(boundary.event_sequence)
    .bind(AUTO_RESUME_AFTER_SWITCH_REASON)
    .fetch_all(pool)
    .await?;
    Ok(Some(branches.into_iter().collect()))
}

/// INVARIANT: Classify every coding-agent branch as `running` or `idle`, one row per thread
/// that ever emitted a `SessionStarted` with a branch. `running` means a turn was
/// in flight when the engine died, so resume it or offer Continue. `idle` means
/// the turn ended, so leave the worktree to the cleanup worker.
///
/// A branch is `running` iff its newest lifecycle event is a `SessionStarted`,
/// or a turn-progression event landed after its newest turn-ended event.
/// Both reduce to one question: is the thread's newest lifecycle or progression
/// event a progression event? `SessionStarted` is both, so one backward walk of
/// `idx_events_thread_seq` per thread answers it.
/// A *cache keep-alive* the stop cut off is `idle`: it had no work to resume.
/// Everything else is `idle`. There is no third state: the caller computes
/// `in_flight = !idle_branches.contains(branch)`, so a branch missing from both
/// sets would be treated as in-flight.
pub static BRANCH_CLASSIFICATION_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| {
        format!(
            "WITH session_branches AS ( \
            SELECT DISTINCT ON (thread_id) thread_id, payload->>'branch' AS branch \
            FROM events \
            WHERE event_type = 'SessionStarted' AND thread_id IS NOT NULL \
              AND payload->>'branch' IS NOT NULL AND payload->>'branch' != '' \
            ORDER BY thread_id, sequence DESC \
         ) \
         SELECT sb.branch, \
                CASE WHEN EXISTS (SELECT 1 FROM snapshot_restore_boundary WHERE singleton) \
                       AND NOT ({fresh_request}) THEN 'idle' \
                     WHEN COALESCE(ts.keep_alive_turn, FALSE) THEN 'idle' \
                     WHEN newest.event_type IN ({progression}) THEN 'running' \
                     ELSE 'idle' END AS status \
         FROM session_branches sb \
         CROSS JOIN LATERAL ( \
            SELECT event_type FROM events \
            WHERE thread_id = sb.thread_id \
              AND event_type IN ({progression},{turn_ended}) \
              AND NOT (event_type = 'SessionEnded' \
                       AND COALESCE(payload->>'reason','') IN ({mid_turn_ends})) \
            ORDER BY sequence DESC LIMIT 1 \
         ) newest \
         LEFT JOIN thread_summaries ts ON ts.thread_id = sb.thread_id",
            turn_ended = TURN_ENDED_EVENT_TYPES_SQL,
            mid_turn_ends = SESSION_ENDED_MID_TURN_REASONS_SQL,
            progression = TURN_PROGRESSION_EVENT_TYPES_SQL,
            fresh_request = restore_request_after_sql(
                "sb.thread_id::text",
                "(SELECT event_sequence FROM snapshot_restore_boundary WHERE singleton)",
                &format!("'{AUTO_RESUME_AFTER_SWITCH_REASON}'")
            ),
        )
    });

const PROJECTED_BRANCH_CLASSIFICATION_SQL: &str = "
    SELECT s.branch,
           CASE WHEN boundary.singleton IS NOT NULL
                  AND NOT COALESCE(s.restore_request_sequence > boundary.event_sequence, FALSE)
                THEN 'idle'
                WHEN COALESCE(ts.keep_alive_turn, FALSE) THEN 'idle'
                WHEN s.lifecycle_running THEN 'running'
                ELSE 'idle' END AS status
    FROM thread_turn_states s
    LEFT JOIN snapshot_restore_boundary boundary ON boundary.singleton
    LEFT JOIN thread_summaries ts USING (thread_id)
    WHERE s.branch IS NOT NULL AND s.lifecycle_sequence IS NOT NULL";

pub async fn branch_classification_sql(pool: &sqlx::PgPool) -> Result<&'static str, sqlx::Error> {
    Ok(if backfill_done(pool).await? {
        PROJECTED_BRANCH_CLASSIFICATION_SQL
    } else {
        &BRANCH_CLASSIFICATION_SQL
    })
}

pub async fn branch_turn_in_flight(
    pool: &sqlx::PgPool,
    branch: &str,
) -> Result<Option<bool>, sqlx::Error> {
    let sql = branch_classification_sql(pool).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let statuses: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT c.status FROM ({sql}) c WHERE c.branch = $1"
    ))
    .bind(branch)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((!statuses.is_empty()).then(|| statuses.iter().any(|s| s == "running")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::event_bus::{
        turn_state::backfill_after_serving, EventBus, HistoricalReplay,
    };
    use crate::test_support::{setup_test_db, teardown_test_db};
    use rand::{rngs::StdRng, Rng, SeedableRng};
    use serde_json::json;
    use uuid::Uuid;

    async fn classify(pool: &sqlx::PgPool, sql: &str) -> Vec<(String, String)> {
        let mut rows: Vec<_> = sqlx::query_as(sql).fetch_all(pool).await.unwrap();
        rows.sort_unstable();
        rows
    }

    #[tokio::test]
    async fn projection_matches_branch_recovery_before_and_after_fill() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let mut rng = StdRng::seed_from_u64(8633);
        let histories: Vec<_> = (0..24).map(|_| (Uuid::new_v4(), Uuid::new_v4())).collect();

        for &(thread, other) in &histories {
            for _ in 0..12 {
                let (event_type, payload) = match rng.gen_range(0..8) {
                    0 => ("SessionEnded", json!({"reason": "shutdown"})),
                    1 => ("SessionEnded", json!({})),
                    2 => ("CodingAgentPromptSent", json!({})),
                    3 => ("MessageReceived", json!({})),
                    4 => ("ResponseAborted", json!({})),
                    5 => ("ResponseFailed", json!({})),
                    6 => (
                        "ContinuationStarted",
                        json!({"reason": AUTO_RESUME_AFTER_SWITCH_REASON}),
                    ),
                    _ => (
                        "SessionStarted",
                        json!({"branch": format!("feature/{thread}")}),
                    ),
                };
                let aggregate = if rng.gen_bool(0.25) { other } else { thread };
                bus.replay_historical_event(HistoricalReplay {
                    event_id: Uuid::new_v4(),
                    aggregate: "thread",
                    aggregate_id: Some(&aggregate.to_string()),
                    event_type,
                    payload: &payload,
                    thread_id: Some(thread),
                    created: None,
                    broadcast: false,
                })
                .await
                .unwrap();
            }
        }
        let old = classify(&pool, &BRANCH_CLASSIFICATION_SQL).await;
        assert!(!old.is_empty());
        assert_eq!(
            classify(&pool, PROJECTED_BRANCH_CLASSIFICATION_SQL).await,
            old
        );

        sqlx::query(
            "INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence)
             SELECT $1, 'snapshot', now(), MAX(sequence) - 40 FROM events",
        )
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
        let old = classify(&pool, &BRANCH_CLASSIFICATION_SQL).await;
        assert_eq!(
            classify(&pool, PROJECTED_BRANCH_CLASSIFICATION_SQL).await,
            old
        );
        assert_eq!(
            branch_classification_sql(&pool).await.unwrap(),
            *BRANCH_CLASSIFICATION_SQL
        );

        sqlx::query("TRUNCATE thread_turn_states, open_tool_calls")
            .execute(&pool)
            .await
            .unwrap();
        let (_gate, serving) = tokio::sync::watch::channel(true);
        backfill_after_serving(pool.clone(), serving).await;
        let selected = branch_classification_sql(&pool).await.unwrap();
        assert_eq!(selected, PROJECTED_BRANCH_CLASSIFICATION_SQL);
        assert_eq!(classify(&pool, selected).await, old);
        for (branch, status) in old {
            assert_eq!(
                branch_turn_in_flight(&pool, &branch).await.unwrap(),
                Some(status == "running")
            );
        }

        pool.close().await;
        teardown_test_db(&db).await;
    }
}
