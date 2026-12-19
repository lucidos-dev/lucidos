use super::*;
use crate::engine::event_bus::{BusEvent, EventBus, HistoricalReplay};
use crate::engine::thread_events::{EventMeta, ThreadEvent};
use crate::test_support::{
    seed_chat_thread, setup_test_db, start_cc_session, teardown_test_db,
    wait_until_blocked_on_locks,
};
use serde_json::{json, Value};

async fn replay(
    bus: &EventBus,
    thread_id: Uuid,
    aggregate: &str,
    aggregate_id: Uuid,
    event_type: &str,
    created: DateTime<Utc>,
    payload: Value,
) -> Uuid {
    let event_id = Uuid::new_v4();
    bus.replay_historical_event(HistoricalReplay {
        event_id,
        aggregate,
        aggregate_id: Some(&aggregate_id.to_string()),
        event_type,
        payload: &payload,
        thread_id: Some(thread_id),
        created: Some(created),
        broadcast: false,
    })
    .await
    .unwrap()
    .expect("historical row persisted");
    event_id
}

#[tokio::test]
async fn projects_keep_alive_activity_and_rolls_back_a_failed_projection() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    start_cc_session(&bus, thread, "feature/keep-alive", None).await;
    let keep_alive = bus.begin_keep_alive_turn(thread).await;
    let emit = |text: &str| BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::CodingAgentTextStreamed {
            text: text.into(),
            coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
            parent_tool_use_id: None,
            progress_note: false,
        },
        meta: EventMeta::NONE,
    };
    let event_id = bus.emit(emit("ping")).await.unwrap().unwrap().event_id;
    let matches: bool = sqlx::query_scalar(
        "SELECT e.sequence = s.lifecycle_sequence AND e.created = s.chat_activity \
         FROM thread_turn_states s JOIN events e USING (thread_id) WHERE e.id = $1",
    )
    .bind(event_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(matches);

    sqlx::query(
        "ALTER TABLE thread_turn_states ADD CHECK (chat_activity <= '-infinity') NOT VALID",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(bus.emit(emit("must roll back")).await.is_err());
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'CodingAgentTextStreamed'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    drop(keep_alive);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn branch_and_aggregate_selectors_keep_their_own_keys_and_order() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let aggregate = Uuid::new_v4();
    let now = DateTime::from_timestamp_micros(Utc::now().timestamp_micros()).unwrap();
    let earlier = now - chrono::Duration::seconds(1);
    replay(
        &bus,
        thread,
        "thread",
        aggregate,
        "SessionStarted",
        now,
        json!({"branch": "feature/live"}),
    )
    .await;
    replay(
        &bus,
        thread,
        "thread",
        aggregate,
        "TriggerStarted",
        now,
        json!({}),
    )
    .await;
    replay(
        &bus,
        thread,
        "thread",
        aggregate,
        "ResponseFailed",
        now,
        json!({}),
    )
    .await;
    replay(
        &bus,
        thread,
        "other",
        aggregate,
        "SessionEnded",
        earlier,
        json!({"reason": "shutdown"}),
    )
    .await;
    replay(
        &bus,
        thread,
        "thread",
        aggregate,
        "SessionStarted",
        earlier,
        json!({"branch": ""}),
    )
    .await;
    let still_running: bool =
        sqlx::query_scalar("SELECT lifecycle_running FROM thread_turn_states WHERE thread_id = $1")
            .bind(thread)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(still_running);
    let latest_start = replay(
        &bus,
        thread,
        "thread",
        aggregate,
        "TriggerStarted",
        earlier,
        json!({}),
    )
    .await;
    let latest_end = replay(
        &bus,
        thread,
        "other",
        aggregate,
        "SessionEnded",
        earlier,
        json!({}),
    )
    .await;

    let branch: (Option<String>, bool, Option<DateTime<Utc>>, Option<i64>) = sqlx::query_as(
        "SELECT branch, lifecycle_running, chat_start, restore_request_sequence \
         FROM thread_turn_states WHERE thread_id = $1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(branch, (Some("feature/live".into()), false, None, None));

    type AggregateState = (
        Option<String>,
        DateTime<Utc>,
        DateTime<Utc>,
        Uuid,
        Uuid,
        DateTime<Utc>,
        bool,
    );
    let state: AggregateState = sqlx::query_as(
        "SELECT s.branch, s.chat_start, s.chat_terminal, s.fire_id, s.terminal_id, \
                s.terminal_created, s.restore_request_sequence = e.sequence \
         FROM thread_turn_states s JOIN events e ON e.id = $2 WHERE s.thread_id = $1",
    )
    .bind(aggregate)
    .bind(latest_start)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        state,
        (None, now, now, latest_start, latest_end, earlier, true)
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn open_calls_match_chronological_pairing_under_ties_and_clock_regression() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_chat_thread(&bus, "call some tools").await;
    let base = Utc::now();
    let mut calls = Vec::new();
    let mut random = 927_u64;
    for step in 0..80 {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let now = base + chrono::Duration::microseconds(((random >> 32) % 20) as i64);
        let name = ["list", "read", "search"][(random >> 40) as usize % 3];
        if random >> 48 & 3 < 2 || calls.is_empty() {
            calls.push(
                replay(
                    &bus,
                    thread,
                    "thread",
                    thread,
                    "ToolCalled",
                    now,
                    json!({"name": name}),
                )
                .await,
            );
        } else {
            let id = (random >> 50 & 3 == 0).then(|| calls[(random >> 52) as usize % calls.len()]);
            replay(
                &bus,
                thread,
                "thread",
                thread,
                "ToolResult",
                now,
                json!({"name": name, "tool_called_event_id": id}),
            )
            .await;
        }
        let history: Vec<EventRow> = sqlx::query_as(
            "SELECT id, event_type, payload, created, thread_id, sequence FROM events \
             WHERE thread_id = $1 ORDER BY created, sequence",
        )
        .bind(thread)
        .fetch_all(&pool)
        .await
        .unwrap();
        let projected: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT event_id, name FROM open_tool_calls WHERE thread_id = $1 ORDER BY created, sequence",
        ).bind(thread).fetch_all(&pool).await.unwrap();
        assert_eq!(
            projected,
            store::find_orphan_tool_called_ids(&history),
            "step {step}"
        );
    }

    pool.close().await;
    teardown_test_db(&db).await;
}

mod guard_tests {
    #[test]
    fn production_event_inserts_use_the_bus() {
        use std::path::Path;
        use std::process::Command;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let files = Command::new("git")
            .args([
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                "crates",
            ])
            .current_dir(&root)
            .output()
            .expect("list workspace sources");
        assert!(files.status.success());
        let files = String::from_utf8(files.stdout).expect("UTF-8 source paths");
        let insert =
            regex::Regex::new(r"(?i)\b(?:insert\s+into|copy)\s+(?:public\.)?events\b").unwrap();
        let inline_tests = regex::Regex::new(r"(?m)^#\[cfg\(test\)\]\s*mod tests\s*\{").unwrap();
        let mut violations = Vec::new();
        for path in files.split('\0') {
            if !path.ends_with(".rs")
                || !path.contains("/src/")
                || path.ends_with("/test_support.rs")
            {
                continue;
            }
            if path.split('/').any(|part| {
                let stem = part.strip_suffix(".rs").unwrap_or(part);
                stem == "tests" || stem.ends_with("_tests") || stem.ends_with("_test")
            }) {
                continue;
            }
            let Ok(source) = std::fs::read_to_string(root.join(path)) else {
                assert!(!root.join(path).exists(), "cannot read {path}");
                continue;
            };
            if source.contains("#![cfg(test)]")
                || source.contains(r#"#![cfg(any(test, feature = "test-support"))]"#)
            {
                continue;
            }
            let production = inline_tests
                .find(&source)
                .map_or(source.as_str(), |m| &source[..m.start()]);
            let inserts = production
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            let count = insert.find_iter(&inserts).count();
            if path == "crates/lucidos-core/src/engine/event_bus/mod.rs" {
                assert_eq!(
                    count, 2,
                    "persist and historical replay own the raw inserts"
                );
            } else if count > 0 {
                violations.push(path);
            }
        }
        assert!(
            violations.is_empty(),
            "raw event inserts outside EventBus: {violations:?}"
        );
    }
}

async fn projection_snapshot(pool: &sqlx::PgPool) -> (Vec<Value>, Vec<Value>) {
    let states =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM thread_turn_states s ORDER BY thread_id")
            .fetch_all(pool)
            .await
            .unwrap();
    let tools = sqlx::query_scalar("SELECT to_jsonb(c) FROM open_tool_calls c ORDER BY event_id")
        .fetch_all(pool)
        .await
        .unwrap();
    (states, tools)
}

#[tokio::test]
async fn fill_resumes_from_committed_cursor_and_matches_live_projection() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let first = Uuid::from_u128(1);
    let second = Uuid::from_u128(2);
    let aggregate_only = Uuid::from_u128(3);
    let now = Utc::now();
    replay(
        &bus,
        first,
        "thread",
        aggregate_only,
        "SessionStarted",
        now,
        json!({"branch": "feature/cursor"}),
    )
    .await;
    replay(
        &bus,
        first,
        "thread",
        aggregate_only,
        "TriggerStarted",
        now,
        json!({}),
    )
    .await;
    replay(
        &bus,
        first,
        "thread",
        aggregate_only,
        "ResponseFailed",
        now,
        json!({}),
    )
    .await;
    replay(
        &bus,
        second,
        "thread",
        second,
        "ToolCalled",
        now,
        json!({"name": "read"}),
    )
    .await;
    let live = projection_snapshot(&pool).await;

    sqlx::raw_sql(
        "TRUNCATE thread_turn_states, open_tool_calls;
         ALTER TABLE open_tool_calls ADD CONSTRAINT interrupt_fill CHECK (name <> 'read')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(backfill::backfill(&pool).await.is_err());
    assert!(!backfill_done(&pool).await.unwrap());
    let cursor = crate::core::prefs::BACKFILL_TURN_STATE_CURSOR
        .try_stored(&pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&cursor).unwrap(),
        json!({"Thread": first})
    );
    let interrupted = projection_snapshot(&pool).await;
    assert_eq!(interrupted.0.len(), 1);
    assert_eq!(interrupted.0[0]["thread_id"], json!(first));
    assert!(interrupted.1.is_empty());

    sqlx::query("ALTER TABLE open_tool_calls DROP CONSTRAINT interrupt_fill")
        .execute(&pool)
        .await
        .unwrap();
    assert!(backfill::backfill(&pool).await.unwrap() > 0);
    assert!(backfill_done(&pool).await.unwrap());
    assert_eq!(projection_snapshot(&pool).await, live);
    assert_eq!(backfill::backfill(&pool).await.unwrap(), 0);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn append_waits_for_rebuild_and_keeps_the_result_paired() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let key = Uuid::new_v4();
    let now = Utc::now();
    let call = replay(
        &bus,
        key,
        "thread",
        key,
        "ToolCalled",
        now,
        json!({"name": "read"}),
    )
    .await;

    let mut tx = pool.begin().await.unwrap();
    EventBus::lock_thread_append(&mut tx, key).await.unwrap();
    rebuild_locked(&mut tx, key).await.unwrap();
    let append = tokio::spawn(async move {
        replay(
            &bus,
            key,
            "thread",
            key,
            "ToolResult",
            now,
            json!({"tool_called_event_id": call}),
        )
        .await
    });
    wait_until_blocked_on_locks(&pool, 1).await;
    tx.commit().await.unwrap();
    append.await.unwrap();

    let live = projection_snapshot(&pool).await;
    assert!(live.1.is_empty());
    backfill::backfill(&pool).await.unwrap();
    assert_eq!(projection_snapshot(&pool).await, live);

    pool.close().await;
    teardown_test_db(&db).await;
}
