use super::{replay_trigger_events, TriggerEventRow, TRIGGER_REPLAY_SQL};
use crate::test_support::{setup_test_db, teardown_test_db};
use serde_json::{json, Value};
use sqlx::PgPool;

/// Keys a row the way `SystemEvent::aggregate_id` does: by its `trigger_id`.
fn aggregate_id(payload: &Value) -> &str {
    payload["trigger_id"]
        .as_str()
        .or_else(|| payload["task_id"].as_str())
        .unwrap_or("legacy")
}

async fn insert(pool: &PgPool, kind: &str, payload: Value) {
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload)
         VALUES (gen_random_uuid(), 'trigger', $1, $2, $3)",
    )
    .bind(aggregate_id(&payload))
    .bind(kind)
    .bind(&payload)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn compact_trigger_replay_matches_full_history_with_legacy_events_and_every_epoch() {
    let (pool, db) = setup_test_db().await;
    let created = |id: &str, name: &str| json!({"trigger_id": id, "name": name, "run": {"type": "prompt", "text": "Test"}});
    for (kind, payload) in [
        ("TriggerCreated", created("kept", "Kept")),
        ("TriggerCreated", created("reset", "Old")),
        ("TriggerCreated", created("deleted", "Deleted")),
        ("TriggerCreated", created("17", "Numeric ID")),
        (
            "TriggerExecuted",
            json!({"trigger_id": "late", "status": "failed"}),
        ),
        ("TriggerCreated", created("late", "Created after a run")),
        (
            "TriggerExecuted",
            json!({"trigger_id": "late", "status": "ok", "last_run": "2026-01-06T00:00:00Z"}),
        ),
        (
            "TriggerExecuted",
            json!({"trigger_id": "late", "last_run": "2026-01-07T00:00:00Z"}),
        ),
    ] {
        insert(&pool, kind, payload).await;
    }
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload)
         SELECT gen_random_uuid(), 'trigger', 'kept', kind,
                '{\"trigger_id\":\"kept\",\"status\":\"failed\"}'::jsonb
         FROM generate_series(1, 5000)
         CROSS JOIN (VALUES ('TriggerExecuted'), ('TriggerCompleted')) AS history(kind)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (kind, payload) in [
        (
            "TriggerExecuted",
            json!({"trigger_id": "kept", "status": "ok"}),
        ),
        (
            "TriggerCreated",
            json!({"trigger_id": "kept", "name": "Malformed"}),
        ),
        (
            "ScheduledTriggerUpdated",
            json!({"task_id": "kept", "name": "Updated"}),
        ),
        ("ScheduledTriggerDisabled", json!({"task_id": "kept"})),
        ("TriggerEnabled", json!({"trigger_id": "kept"})),
        (
            "ScheduledTriggerStarted",
            json!({"trigger_id": 17, "task_id": "kept", "last_run": "2026-01-02T00:00:00Z"}),
        ),
        (
            "TriggerExecuted",
            json!({"trigger_id": "kept", "status": "unknown", "last_run": "2026-01-01T00:00:00Z"}),
        ),
        (
            "TriggerStarted",
            json!({"trigger_id": "kept", "last_run": "2026-01-04T00:00:00Z"}),
        ),
        (
            "TriggerExecuted",
            json!({"trigger_id": "kept", "last_run": "2026-01-03T00:00:00Z"}),
        ),
        (
            "TriggerExecuted",
            json!({"trigger_id": "", "task_id": "kept", "status": "failed"}),
        ),
        (
            "TriggerExecuted",
            json!({"trigger_id": "reset", "status": "failed"}),
        ),
        ("ScheduledTriggerDeleted", json!({"task_id": "reset"})),
        (
            "TriggerExecuted",
            json!({"trigger_id": "reset", "status": "failed"}),
        ),
        ("ScheduledTriggerCreated", created("reset", "New")),
        (
            "ScheduledTriggerStarted",
            json!({"trigger_id": 17, "task_id": "reset", "last_run": "2026-01-05T00:00:00Z"}),
        ),
        ("TriggerDeleted", json!({"trigger_id": "deleted"})),
        (
            "TriggerExecuted",
            json!({"trigger_id": "deleted", "status": "failed"}),
        ),
        (
            "ScheduledTriggerExecuted",
            json!({"trigger_id": "kept", "status": "failed"}),
        ),
    ] {
        insert(&pool, kind, payload).await;
    }

    let full: Vec<TriggerEventRow> = sqlx::query_as(
        "SELECT event_type, payload, created FROM events WHERE aggregate = 'trigger' ORDER BY sequence",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL statement_timeout = '3s'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let compact: Vec<TriggerEventRow> = sqlx::query_as(TRIGGER_REPLAY_SQL)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    pool.close().await;
    teardown_test_db(&db).await;

    assert!(full.len() > 10_000);
    assert!(compact.len() <= 40, "loaded {} replay rows", compact.len());
    assert_eq!(
        serde_json::to_value(replay_trigger_events(compact)).unwrap(),
        serde_json::to_value(replay_trigger_events(full)).unwrap()
    );
}
