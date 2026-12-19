use super::{
    review_switch_resume_candidates_sql, unengaged_switch_resume_candidates_sql,
    unresumed_switch_threads_sql,
};
use crate::engine::chat::recovery::switch_resume_candidates_sql;
use crate::engine::switch_recovery_sql::{
    switch_abort_unsuperseded_sql, SWITCH_TEARDOWN_ABORT_SQL,
};
use crate::engine::undelivered_input::agent_never_engaged_sql;
use crate::test_support::{setup_test_db, teardown_test_db};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

fn legacy_switch_candidates_sql(projection: &str, filter: &str) -> String {
    format!(
        "SELECT e.aggregate_id::uuid AS thread_id {projection}
         FROM events e
         JOIN thread_summaries t ON t.thread_id = e.aggregate_id::uuid
         WHERE e.aggregate = 'thread'
           AND {filter}
           AND {SWITCH_TEARDOWN_ABORT_SQL}
           AND {}
         ORDER BY e.sequence ASC",
        switch_abort_unsuperseded_sql("e.aggregate_id", "e.sequence"),
    )
}

async fn history_event(pool: &PgPool, thread: Uuid, kind: &str, payload: Value) {
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload)
         VALUES (gen_random_uuid(), 'thread', $1::uuid::text, $1, $2, $3)",
    )
    .bind(thread)
    .bind(kind)
    .bind(payload)
    .execute(pool)
    .await
    .unwrap();
}

async fn paused_thread(pool: &PgPool, source: &str, archived: bool, review: bool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries (thread_id, source, state, status, archive_state,
          coding_agent_review, review_base_sha, review_head_sha)
         VALUES ($1, $2, 'active', 'paused', $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(source)
    .bind(if archived { "archived" } else { "inbox" })
    .bind(review)
    .bind(review.then_some("base"))
    .bind(review.then_some("head"))
    .execute(pool)
    .await
    .unwrap();
    history_event(pool, id, "MessageReceived", json!({})).await;
    id
}

async fn query_rows(pool: &PgPool, sql: &str) -> Vec<Value> {
    sqlx::query_scalar(&format!(
        "SELECT to_jsonb(candidate) FROM ({sql}) candidate"
    ))
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn boot_switch_candidates_filter_first_and_match_legacy_recovery() {
    let (pool, db) = setup_test_db().await;
    let switch = json!({"cause": "engine_shutdown", "actor": {"kind": "device", "device_id": "test-device"}, "request_event_id": Uuid::new_v4()});
    let restored = paused_thread(&pool, "chat", false, false).await;
    history_event(&pool, restored, "ResponseAborted", switch.clone()).await;
    sqlx::query(
        "INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence)
         SELECT gen_random_uuid(), 'snapshot', now(), MAX(sequence) FROM events",
    )
    .execute(&pool)
    .await
    .unwrap();

    let unengaged = paused_thread(&pool, "coding_agent", false, false).await;
    let review = paused_thread(&pool, "claude_code", false, true).await;
    history_event(&pool, review, "CodingAgentInputRead", json!({})).await;
    let chat = paused_thread(&pool, "chat", false, false).await;
    let archived = paused_thread(&pool, "trigger", true, false).await;
    let superseded = paused_thread(&pool, "chat", false, false).await;
    let continued = paused_thread(&pool, "coding_agent", false, false).await;
    for id in [unengaged, review, chat, archived, superseded, continued] {
        history_event(&pool, id, "ResponseAborted", switch.clone()).await;
    }
    history_event(
        &pool,
        superseded,
        "ResponseAborted",
        json!({"cause": "engine_shutdown"}),
    )
    .await;
    history_event(&pool, continued, "ContinuationStarted", json!({})).await;

    let unrelated = paused_thread(&pool, "chat", false, false).await;
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload)
         SELECT gen_random_uuid(), 'thread', $1::uuid::text, $1, 'ResponseAborted',
                '{\"cause\":\"stale_settle\",\"actor\":{\"kind\":\"device\"}}'::jsonb
         FROM generate_series(1, 2000)",
    )
    .bind(unrelated)
    .execute(&pool)
    .await
    .unwrap();

    let active_agent = "t.source IN ('coding_agent', 'claude_code') AND t.state = 'active' AND t.archive_state != 'archived'";
    let legacy_cases = [
        (unengaged_switch_resume_candidates_sql(), legacy_switch_candidates_sql("", &format!("{active_agent} AND {}", agent_never_engaged_sql("e.aggregate_id"))), vec![unengaged]),
        (review_switch_resume_candidates_sql(), legacy_switch_candidates_sql("", &format!("{active_agent} AND t.coding_agent_review = TRUE AND t.review_base_sha IS NOT NULL AND t.review_head_sha IS NOT NULL AND t.status = 'paused'")), vec![review]),
        (switch_resume_candidates_sql(), legacy_switch_candidates_sql(", e.sequence AS abort_sequence", "t.source IN ('chat', 'trigger') AND t.state = 'active' AND t.archive_state != 'archived'"), vec![chat]),
        (unresumed_switch_threads_sql(), legacy_switch_candidates_sql(", e.payload->>'request_event_id' AS request_event_id, e.payload->'actor' AS actor", "t.state = 'active' AND t.status = 'paused'"), vec![unengaged, review, chat, archived]),
    ];
    for (sql, legacy, expected) in legacy_cases {
        let started = Instant::now();
        let actual = query_rows(&pool, &sql).await;
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "switch lookup took {elapsed:?}: {sql}"
        );
        assert_eq!(actual, query_rows(&pool, &legacy).await);
        let ids: Vec<_> = actual.iter().map(|row| row["thread_id"].clone()).collect();
        assert_eq!(
            ids,
            expected.into_iter().map(|id| json!(id)).collect::<Vec<_>>()
        );
        let plan: Value = sqlx::query_scalar(&format!("EXPLAIN (FORMAT JSON) {sql}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(
            plan.to_string().contains("CTE filtered_switch_aborts"),
            "planner inlined the candidate filter"
        );
    }
    pool.close().await;
    teardown_test_db(&db).await;
}
