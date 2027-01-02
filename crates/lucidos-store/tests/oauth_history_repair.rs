mod common;

use common::{setup_test_db, teardown_test_db};
use lucidos_store::core::secret_store::{self, OAuthAccessToken, OAuthRefreshToken, Secret};
use lucidos_store::core::store::oauth_history_repair::*;
use lucidos_store::core::store::{EventHistoryStamp, EventStore};
use lucidos_store::engine::event_bus::lock_thread_append;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

const ACCESS: &str = "fixture-repair-access-value";
const REFRESH: &str = "fixture-repair-refresh-value";

async fn account(pool: &PgPool) {
    let key = secret_store::SecretKey::from_bytes(&[7; 32]).unwrap();
    secret_store::install(key).unwrap();
    sqlx::query("INSERT INTO oauth_accounts (provider, access_token, refresh_token, scopes) VALUES ('fixture', $1, $2, '')")
        .bind(Secret::<OAuthAccessToken>::new(ACCESS))
        .bind(Secret::<OAuthRefreshToken>::new(REFRESH))
        .execute(pool).await.unwrap();
}

async fn thread(pool: &PgPool, preview: &str, title: Option<&str>) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries (thread_id, first_message, title) VALUES ($1, $2, $3)",
    )
    .bind(id)
    .bind(preview)
    .bind(title)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn event(pool: &PgPool, thread: Uuid, kind: &str, body: Value) -> (Uuid, i64) {
    sqlx::query_as("INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) VALUES (gen_random_uuid(), $1, $2, $3, 'thread', $4) RETURNING id, sequence")
        .bind(kind).bind(body).bind(thread).bind(thread.to_string()).fetch_one(pool).await.unwrap()
}

async fn preview(pool: &PgPool, thread: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT first_message, title FROM thread_summaries WHERE thread_id = $1")
        .bind(thread)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn oauth_history_repair_is_bounded_idempotent_and_survives_rotation() {
    let (pool, db) = setup_test_db().await;
    account(&pool).await;
    let tid = thread(&pool, REFRESH, Some("explicit title")).await;
    let other = thread(&pool, REFRESH, None).await;
    let (outside, _) = event(&pool, tid, "MessageReceived", json!({"text": REFRESH})).await;
    let (selected, seq) = event(
        &pool,
        tid,
        "MessageReceived",
        json!({"text":format!("message {ACCESS}")}),
    )
    .await;
    let (_, last) = event(
        &pool,
        tid,
        "ToolResult",
        json!({"name":"fixture-tool", "result":REFRESH}),
    )
    .await;
    let selection = RepairSelection::new(tid, seq, last).unwrap();
    let store = EventStore::new(pool.clone());
    let before = EventHistoryStamp::read(&pool).await.unwrap();
    let dry = repair(&pool, selection, RepairMode::DryRun).await.unwrap();
    assert_eq!(
        (dry.scanned_events, dry.matched_events, dry.changed_events),
        (2, 2, 0)
    );
    assert!(dry.preview_matched && !dry.preview_changed);
    assert_eq!(EventHistoryStamp::read(&pool).await.unwrap(), before);
    assert_eq!(preview(&pool, tid).await.0, REFRESH);
    assert_eq!(
        store
            .get_event_by_id(selected)
            .await
            .unwrap()
            .unwrap()
            .payload["text"],
        format!("message {ACCESS}")
    );

    let applied = repair(&pool, selection, RepairMode::Apply).await.unwrap();
    assert_eq!(
        (
            applied.scanned_events,
            applied.matched_events,
            applied.changed_events
        ),
        (2, 2, 2)
    );
    assert!(applied.preview_changed);
    let after = EventHistoryStamp::read(&pool).await.unwrap();
    assert_eq!(after.generation, before.generation + 1);
    assert_eq!(after.restore_id, before.restore_id);
    assert_eq!(
        preview(&pool, tid).await,
        ("[REDACTED]".into(), Some("explicit title".into()))
    );
    assert_eq!(preview(&pool, other).await.0, REFRESH);
    assert_eq!(
        store
            .get_event_by_id(outside)
            .await
            .unwrap()
            .unwrap()
            .payload["text"],
        REFRESH
    );
    let selected_row = store.get_event_by_id(selected).await.unwrap().unwrap();
    assert_eq!(selected_row.sequence, Some(seq));
    assert_eq!(selected_row.payload["text"], "message [REDACTED]");
    let indexed: String =
        sqlx::query_scalar("SELECT content FROM thread_messages WHERE event_id = $1")
            .bind(selected)
            .fetch_one(&pool)
            .await
            .unwrap();
    // The search projection joins the text and content fields with a space.
    assert_eq!(indexed, "message [REDACTED] ");

    let repeated = repair(&pool, selection, RepairMode::Apply).await.unwrap();
    assert_eq!(repeated.changed_events, 0);
    assert!(!repeated.preview_matched);
    assert_eq!(EventHistoryStamp::read(&pool).await.unwrap(), after);
    // A preview need not have an attributable event. A preview-only repair
    // performs no UPDATE on events, not even a zero-row statement.
    let preview_only = RepairSelection::new(other, seq, last).unwrap();
    let report = repair(&pool, preview_only, RepairMode::Apply)
        .await
        .unwrap();
    assert_eq!(report.scanned_events, 0);
    assert!(report.preview_changed);
    assert_eq!(EventHistoryStamp::read(&pool).await.unwrap(), after);
    sqlx::query("UPDATE oauth_accounts SET refresh_token = $1 WHERE provider = 'fixture'")
        .bind(Secret::<OAuthRefreshToken>::new(
            "fixture-repair-after-rotation",
        ))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store.thread_display_title(other).await.as_deref(),
        Some("[REDACTED]")
    );
    drop(store);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn oauth_history_repair_waits_for_same_thread_append_and_respects_closed_range() {
    let (pool, db) = setup_test_db().await;
    account(&pool).await;
    let tid = thread(&pool, "unrelated preview", None).await;
    let mut append = pool.begin().await.unwrap();
    lock_thread_append(&mut append, tid).await.unwrap();
    let mut rows = Vec::new();
    for value in [ACCESS, REFRESH] {
        let row: (Uuid, i64) = sqlx::query_as("INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) VALUES (gen_random_uuid(), 'MessageReceived', $1, $2, 'thread', $3) RETURNING id, sequence")
            .bind(json!({"text":value})).bind(tid).bind(tid.to_string()).fetch_one(&mut *append).await.unwrap();
        rows.push(row);
    }
    let selection = RepairSelection::new(tid, rows[0].1, rows[0].1).unwrap();
    let applying = tokio::spawn({
        let pool = pool.clone();
        async move { repair(&pool, selection, RepairMode::Apply).await.unwrap() }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted AND locktype = 'advisory' AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))")
                .fetch_one(&pool).await.unwrap();
            if waiting { break; }
            assert!(!applying.is_finished(), "repair skipped the thread append lock");
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    append.commit().await.unwrap();
    let report = applying.await.unwrap();
    assert_eq!(report.changed_events, 1);
    assert!(!report.preview_changed);
    let store = EventStore::new(pool.clone());
    assert_eq!(
        store
            .get_event_by_id(rows[0].0)
            .await
            .unwrap()
            .unwrap()
            .payload["text"],
        "[REDACTED]"
    );
    assert_eq!(
        store
            .get_event_by_id(rows[1].0)
            .await
            .unwrap()
            .unwrap()
            .payload["text"],
        REFRESH
    );
    drop(store);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn oauth_history_repair_refuses_oversized_selections_and_rolls_back_unsafe_content() {
    let (pool, db) = setup_test_db().await;
    account(&pool).await;
    let tid = thread(&pool, REFRESH, None).await;
    let (id, first) = event(&pool, tid, "MessageReceived", json!({"text": ACCESS})).await;
    let (_, bad) = event(
        &pool,
        tid,
        "MessageReceived",
        json!({"unclassified": REFRESH}),
    )
    .await;
    let stamp = EventHistoryStamp::read(&pool).await.unwrap();
    let range = RepairSelection::new(tid, first, bad).unwrap();
    assert!(repair(&pool, range, RepairMode::Apply).await.is_err());
    assert_eq!(EventHistoryStamp::read(&pool).await.unwrap(), stamp);
    assert_eq!(preview(&pool, tid).await.0, REFRESH);
    let original: Value = sqlx::query_scalar("SELECT payload FROM events WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(original["text"], ACCESS);

    // Force a failure after the event UPDATE, so rollback must undo the event,
    // its search projection, and the history-generation change together.
    sqlx::raw_sql("CREATE FUNCTION fixture_reject_preview() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'fixture preview refused'; END; $$;
        CREATE TRIGGER fixture_reject_preview BEFORE UPDATE OF first_message ON thread_summaries FOR EACH ROW EXECUTE FUNCTION fixture_reject_preview()")
        .execute(&pool).await.unwrap();
    let expected_rollback = repair(
        &pool,
        RepairSelection::new(tid, first, first).unwrap(),
        RepairMode::Apply,
    )
    .await;
    assert!(
        matches!(expected_rollback, Err(RepairError::Database(sqlx::Error::Database(ref db))) if db.code().as_deref() == Some("23514"))
    );
    assert_eq!(EventHistoryStamp::read(&pool).await.unwrap(), stamp);
    let indexed: String =
        sqlx::query_scalar("SELECT content FROM thread_messages WHERE event_id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(indexed, format!("{ACCESS} "));
    assert_eq!(preview(&pool, tid).await.0, REFRESH);

    sqlx::query("INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) SELECT gen_random_uuid(), 'MessageReceived', '{}'::jsonb, $1, 'thread', $2 FROM generate_series(1::bigint, $3::bigint)")
        .bind(tid).bind(tid.to_string()).bind(MAX_REPAIR_EVENTS).execute(&pool).await.unwrap();
    let wide = RepairSelection::new(tid, first, i64::MAX).unwrap();
    assert!(matches!(
        repair(&pool, wide, RepairMode::DryRun).await,
        Err(RepairError::TooManyRows)
    ));
    assert!(matches!(
        repair(&pool, wide, RepairMode::Apply).await,
        Err(RepairError::TooManyRows)
    ));
    assert_eq!(EventHistoryStamp::read(&pool).await.unwrap(), stamp);
    assert!(RepairSelection::new(tid, 0, first).is_err());
    assert!(RepairSelection::new(tid, bad, first).is_err());
    pool.close().await;
    teardown_test_db(&db).await;
}
