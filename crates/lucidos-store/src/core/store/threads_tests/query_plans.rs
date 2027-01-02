use super::search::text_search_sql;
use super::summaries::{app_facets_sql, recent_threads_sql};
use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};
use sqlx::PgPool;

async fn initialize_memory_entries(pool: &PgPool) {
    crate::core::store::ensure_memory_entries_table(pool)
        .await
        .expect("init pgvector schema");
}

struct EmptyApps;

impl crate::core::store::AppLookup for EmptyApps {
    fn app_exists(&self, _id: &str) -> bool {
        false
    }

    fn app_summary(&self, _id: &str) -> Option<(String, crate::core::apps::AppKind)> {
        None
    }
}

#[tokio::test]
async fn get_recent_threads_uses_partial_indexes_for_the_archive_window() {
    let (pool, db) = setup_test_db().await;
    sqlx::query(
        "INSERT INTO thread_summaries
            (thread_id, title, source, created_at, last_user_action, archive_state,
             has_response, status, coding_agent_change_state)
         SELECT gen_random_uuid(), 'Thread ' || n, 'chat', now() - n * interval '1 minute',
                now() - n * interval '1 minute',
                CASE WHEN n % 100 = 0 THEN 'inbox' ELSE 'archived' END,
                n % 5 <> 0,
                CASE WHEN n % 111 = 0 THEN 'running' ELSE 'idle' END,
                CASE WHEN n % 221 = 0 THEN 'proposed' ELSE 'none' END
         FROM generate_series(1, 15000) n",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE thread_summaries")
        .execute(&pool)
        .await
        .unwrap();

    let plan = sqlx::query_scalar::<_, String>(&format!(
        "EXPLAIN (ANALYZE, BUFFERS) {}",
        recent_threads_sql(),
    ))
    .bind(active_thread_statuses().as_slice())
    .bind(30_i64)
    .fetch_all(&pool)
    .await
    .unwrap()
    .join("\n");
    teardown_test_db(&db).await;

    assert!(
        !plan.contains("WindowAgg") && !plan.contains("Seq Scan on thread_summaries"),
        "the archive window must not rank or scan the whole summary table:\n{plan}"
    );
    for index in [
        "idx_thread_summaries_archived_without_response",
        "idx_thread_summaries_archived_responses",
    ] {
        assert!(
            plan.contains(&format!("using {index} on ")),
            "the archive window must use {index}:\n{plan}"
        );
    }
}

#[tokio::test]
async fn get_filter_facets_uses_the_partial_app_index() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    sqlx::query(
        "INSERT INTO thread_summaries
            (thread_id, source, coding_agent_kind, coding_agent_folder, last_activity)
         SELECT gen_random_uuid(),
                CASE WHEN n % 5 = 0 THEN 'coding_agent' ELSE 'chat' END,
                CASE WHEN n % 100 = 0 THEN 'app' END,
                CASE WHEN n % 200 = 0 THEN '/workspace/data/apps/habit-tracker'
                     WHEN n % 100 = 0 THEN '/workspace/artifacts/not-an-app' END,
                now() - n * interval '1 minute'
         FROM generate_series(1, 15000) n",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE thread_summaries")
        .execute(&pool)
        .await
        .unwrap();

    let facets = store.get_filter_facets(&EmptyApps).await.unwrap();
    assert_eq!(facets.apps.len(), 1);
    assert_eq!(facets.apps[0].id, "habit-tracker");
    let latest = sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
        "SELECT MAX(last_activity) FROM thread_summaries
         WHERE coding_agent_folder = '/workspace/data/apps/habit-tracker'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(facets.apps[0].last_activity, Some(latest));

    let plan = sqlx::query_scalar::<_, String>(&format!(
        "EXPLAIN (ANALYZE, BUFFERS) {}",
        app_facets_sql(),
    ))
    .fetch_all(&pool)
    .await
    .unwrap()
    .join("\n");
    teardown_test_db(&db).await;

    assert!(
        plan.contains("idx_thread_summaries_app_facets")
            && !plan.contains("Seq Scan on thread_summaries"),
        "only app facet candidates should be scanned:\n{plan}"
    );
}

#[tokio::test]
async fn text_search_uses_projection_and_entity_indexes() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;

    sqlx::query(
        "WITH seeded AS ( \
            SELECT gen_random_uuid() AS event_id, \
                   gen_random_uuid() AS thread_id, \
                   i \
            FROM generate_series(1, 20000) AS i \
         ), ins_events AS ( \
            INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
            SELECT event_id, 'MessageReceived', \
                   jsonb_build_object('text', repeat(md5(i::text), 10)), \
                   thread_id, 'thread', thread_id::text \
            FROM seeded \
         ), ins_threads AS ( \
            INSERT INTO thread_summaries (thread_id, title, compose_text, last_activity) \
            SELECT thread_id, 'title ' || md5(i::text), \
                   CASE WHEN i <= 2 THEN 'draft ' || i::text ELSE '' END, \
                   NOW() \
            FROM seeded \
            WHERE i <= 5000 \
         ) \
         INSERT INTO memory_entries ( \
             id, source, topic, summary, importance, entities, \
             embedding, embedding_model, src_created_at, created_at \
         ) \
         SELECT gen_random_uuid(), \
                jsonb_build_object('type', 'event', 'id', event_id), \
                'topic', 'summary', 0.5, \
                jsonb_build_array('ent_' || md5(i::text)), \
                array_fill(0.0::real, ARRAY[384])::vector, \
                'multilingual-e5-small', NOW(), NOW() \
         FROM seeded \
         WHERE i <= 5000",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE thread_messages, memory_entries, thread_summaries")
        .execute(&pool)
        .await
        .unwrap();

    let explain = format!("EXPLAIN (GENERIC_PLAN) {}", text_search_sql(true, true));
    let plan = sqlx::raw_sql(&explain)
        .fetch_all(&pool)
        .await
        .unwrap()
        .iter()
        .map(|row| sqlx::Row::get::<String, _>(row, 0))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("idx_thread_messages_content_trgm"),
        "message text is not searched through its trigram index:\n{plan}"
    );
    assert!(
        plan.contains("memory_entries_entities_trgm_idx"),
        "entity arm does not filter memory_entries through its trigram index:\n{plan}"
    );
    assert!(
        plan.contains("thread_messages_pkey"),
        "entity arm does not join thread_messages by primary key:\n{plan}"
    );
    assert!(
        plan.contains("idx_thread_summaries_compose_nonempty"),
        "draft arm does not use the partial non-empty compose index:\n{plan}"
    );
    assert!(
        !plan.contains(" on events") && !plan.contains("events_pkey"),
        "thread text search must not scan or join events:\n{plan}"
    );

    teardown_test_db(&db).await;
}

#[test]
fn neither_search_arm_filters_on_archive_state() {
    const SRC: &str = include_str!("../threads/search.rs");
    assert!(
        !SRC.contains("archive_state"),
        "a search arm grew an archive filter. Archive is 'put down for now' and \
         stays fully searchable; delete is the action that removes a thread."
    );
}
