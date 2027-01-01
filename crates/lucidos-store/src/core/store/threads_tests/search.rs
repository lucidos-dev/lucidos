use super::test_helpers::*;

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

    let explain = format!(
        "EXPLAIN (GENERIC_PLAN) {}",
        super::search::text_search_sql(true, true)
    );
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
