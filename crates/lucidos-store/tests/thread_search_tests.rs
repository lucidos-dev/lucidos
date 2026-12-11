mod common;

use common::{setup_test_db, teardown_test_db};
use lucidos_store::core::store::{ensure_memory_entries_table, EventStore};
use sqlx::PgPool;
use uuid::Uuid;

async fn insert_thread(pool: &PgPool, id: Uuid, title: &str) {
    sqlx::query(
        "INSERT INTO thread_summaries (thread_id, title, source, message_count, last_activity, has_response) \
         VALUES ($1, $2, 'chat', 0, NOW(), TRUE)",
    )
    .bind(id)
    .bind(title)
    .execute(pool)
    .await
    .expect("insert thread_summaries");
}

async fn insert_message(pool: &PgPool, thread_id: Uuid, event_type: &str, text: &str) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, $2, $3, $4, 'thread', $4::text)",
    )
    .bind(Uuid::new_v4())
    .bind(event_type)
    .bind(serde_json::json!({ "text": text }))
    .bind(thread_id)
    .execute(pool)
    .await
    .expect("insert event");
}

async fn initialize_memory_entries(pool: &PgPool) {
    ensure_memory_entries_table(pool)
        .await
        .expect("init pgvector schema");
}

#[tokio::test]
async fn search_threads_by_text_matches_per_token_across_events() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let phrase_in_title = Uuid::new_v4();
    insert_thread(&pool, phrase_in_title, "Bil reparasjon").await;

    let split_across_events = Uuid::new_v4();
    insert_thread(&pool, split_across_events, "Verkstedet timeavtale").await;
    insert_message(
        &pool,
        split_across_events,
        "MessageReceived",
        "min bil til service",
    )
    .await;
    insert_message(
        &pool,
        split_across_events,
        "MessageReceived",
        "reparasjonen er ferdig om to dager",
    )
    .await;

    let only_one_token = Uuid::new_v4();
    insert_thread(&pool, only_one_token, "Bil mappa dokumenter").await;
    insert_message(
        &pool,
        only_one_token,
        "MessageReceived",
        "fant fram dokumentene",
    )
    .await;

    let irrelevant = Uuid::new_v4();
    insert_thread(&pool, irrelevant, "Varmepumpe logging").await;
    insert_message(&pool, irrelevant, "MessageReceived", "varmepumpe styring").await;

    let results = store
        .search_threads_by_text("bil reparasjon", 20)
        .await
        .expect("search");

    let ids: Vec<&str> = results.iter().map(|r| r.info.thread_id.as_str()).collect();
    let phrase = phrase_in_title.to_string();
    let split = split_across_events.to_string();
    let one = only_one_token.to_string();
    let bad = irrelevant.to_string();

    assert!(
        ids.contains(&phrase.as_str()),
        "thread with both tokens in title must match. ids={:?}",
        ids
    );
    assert!(
        ids.contains(&split.as_str()),
        "thread with tokens split across separate events must match. ids={:?}",
        ids
    );
    assert!(
        !ids.contains(&one.as_str()),
        "thread missing the 'reparasjon' token must NOT match. ids={:?}",
        ids
    );
    assert!(
        !ids.contains(&bad.as_str()),
        "thread with neither token must NOT match. ids={:?}",
        ids
    );

    let phrase_pos = ids.iter().position(|id| *id == phrase.as_str()).unwrap();
    let split_pos = ids.iter().position(|id| *id == split.as_str()).unwrap();
    assert!(
        phrase_pos < split_pos,
        "title-token match must rank above content-token match. ids={:?}",
        ids
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn search_threads_by_text_treats_wildcards_as_literals() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let literal_match = Uuid::new_v4();
    insert_thread(&pool, literal_match, "foo_bar exact title").await;

    let wildcard_trap = Uuid::new_v4();
    insert_thread(&pool, wildcard_trap, "fooXbar should not match").await;

    let results = store
        .search_threads_by_text("foo_bar", 20)
        .await
        .expect("search");
    let ids: Vec<&str> = results.iter().map(|r| r.info.thread_id.as_str()).collect();
    let literal = literal_match.to_string();
    let trap = wildcard_trap.to_string();
    assert!(ids.contains(&literal.as_str()), "literal match required");
    assert!(
        !ids.contains(&trap.as_str()),
        "underscore must not act as a wildcard. ids={:?}",
        ids
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn search_threads_by_text_matches_via_entities() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let thread = Uuid::new_v4();
    insert_thread(&pool, thread, "Some title").await;
    let event_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, 'MessageReceived', $2, $3, 'thread', $3::text)",
    )
    .bind(event_id)
    .bind(serde_json::json!({"text": "ringer verkstedet om servicen i morgen"}))
    .bind(thread)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO memory_entries (id, source, topic, summary, importance, entities, embedding, embedding_model, src_created_at, created_at) \
         VALUES ($1, $2::jsonb, 'vehicle service', 'Bilen trenger service', 0.9, $3::jsonb, $4::vector, 'multilingual-e5-small', NOW(), NOW())",
    )
    .bind(Uuid::new_v4())
    .bind(serde_json::json!({"type": "event", "id": event_id}))
    .bind(serde_json::json!(["bil", "service", "verksted"]))
    .bind(format!("[{}]", vec!["0"; 384].join(",")))
    .execute(&pool)
    .await
    .unwrap();

    let results = store
        .search_threads_by_text("bil service", 20)
        .await
        .unwrap();
    let ids: Vec<&str> = results.iter().map(|r| r.info.thread_id.as_str()).collect();
    let target = thread.to_string();
    assert!(
        ids.contains(&target.as_str()),
        "thread should match via entity tokens. ids={:?}",
        ids
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn text_search_works_without_a_memory_entries_table() {
    let (pool, db) = setup_test_db().await;
    sqlx::query("DROP TABLE IF EXISTS memory_entries")
        .execute(&pool)
        .await
        .unwrap();
    let store = EventStore::new(pool.clone());

    let titled = Uuid::new_v4();
    insert_thread(&pool, titled, "foo").await;
    let body_only = Uuid::new_v4();
    insert_thread(&pool, body_only, "Release").await;
    insert_message(&pool, body_only, "MessageReceived", "the foo report").await;

    let hits = store
        .search_threads_by_text("foo", 20)
        .await
        .expect("text search must not need memory_entries");
    let ids: Vec<String> = hits.into_iter().map(|h| h.info.thread_id).collect();
    assert_eq!(ids, vec![titled.to_string(), body_only.to_string()]);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_short_token_matches_in_another_message_of_the_long_tokens_thread() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let both = Uuid::new_v4();
    insert_thread(&pool, both, "Kitchen").await;
    insert_message(&pool, both, "MessageReceived", "the dishwasher leaks").await;
    insert_message(&pool, both, "ResponseGenerated", "call them at 9 am").await;
    let long_only = Uuid::new_v4();
    insert_thread(&pool, long_only, "Laundry").await;
    insert_message(&pool, long_only, "MessageReceived", "dishwasher broken").await;

    let hits = store
        .search_threads_by_text("dishwasher am", 20)
        .await
        .unwrap();
    let ids: Vec<String> = hits.into_iter().map(|h| h.info.thread_id).collect();
    assert_eq!(ids, vec![both.to_string()]);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_repeated_token_still_matches_message_text() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let thread = Uuid::new_v4();
    insert_thread(&pool, thread, "Garden").await;
    insert_message(&pool, thread, "MessageReceived", "prune the roses").await;

    let hits = store
        .search_threads_by_text("roses roses", 20)
        .await
        .unwrap();
    let ids: Vec<String> = hits.into_iter().map(|h| h.info.thread_id).collect();
    assert_eq!(ids, vec![thread.to_string()]);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_query_of_only_short_tokens_matches_titles_but_not_message_bodies() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let titled = Uuid::new_v4();
    insert_thread(&pool, titled, "QA notes").await;
    let body_only = Uuid::new_v4();
    insert_thread(&pool, body_only, "Release").await;
    insert_message(&pool, body_only, "MessageReceived", "ask qa first").await;

    let hits = store.search_threads_by_text("qa", 20).await.unwrap();
    let ids: Vec<String> = hits.into_iter().map(|h| h.info.thread_id).collect();
    assert_eq!(ids, vec![titled.to_string()]);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn thread_messages_projection_stays_in_sync_on_insert_update_delete() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let thread = Uuid::new_v4();
    insert_thread(&pool, thread, "Sync check").await;

    let msg_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, 'MessageReceived', $2, $3, 'thread', $3::text)",
    )
    .bind(msg_id)
    .bind(serde_json::json!({"text": "initial alpha token"}))
    .bind(thread)
    .execute(&pool)
    .await
    .unwrap();

    let non_msg_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, 'TitleUpdated', $2, $3, 'thread', $3::text)",
    )
    .bind(non_msg_id)
    .bind(serde_json::json!({"text": "ignored nonmessage"}))
    .bind(thread)
    .execute(&pool)
    .await
    .unwrap();

    let non_msg_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM thread_messages WHERE event_id = $1")
            .bind(non_msg_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        non_msg_count, 0,
        "non-message events must stay out of thread_messages"
    );

    let hits = store.search_threads_by_text("alpha", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].info.thread_id, thread.to_string());

    let updated_time = chrono::Utc::now() + chrono::Duration::seconds(60);
    sqlx::query("UPDATE events SET payload = $1, created = $2 WHERE id = $3")
        .bind(serde_json::json!({"content": "revised omega token"}))
        .bind(updated_time)
        .bind(msg_id)
        .execute(&pool)
        .await
        .unwrap();

    assert!(store
        .search_threads_by_text("alpha", 10)
        .await
        .unwrap()
        .is_empty());
    let msg_matches = store.search_message_events("omega", 10).await.unwrap();
    assert_eq!(msg_matches.len(), 1);
    assert_eq!(msg_matches[0].event_id, msg_id);
    assert_eq!(msg_matches[0].created.timestamp(), updated_time.timestamp());

    sqlx::query("UPDATE events SET event_type = 'TitleUpdated' WHERE id = $1")
        .bind(msg_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(store
        .search_threads_by_text("omega", 10)
        .await
        .unwrap()
        .is_empty());

    sqlx::query("UPDATE events SET event_type = 'ResponseGenerated' WHERE id = $1")
        .bind(msg_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store
            .search_threads_by_text("omega", 10)
            .await
            .unwrap()
            .len(),
        1
    );

    sqlx::query("DELETE FROM events WHERE id = $1")
        .bind(msg_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(store
        .search_threads_by_text("omega", 10)
        .await
        .unwrap()
        .is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn search_threads_by_text_matches_entities_with_long_and_short_tokens() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let both = Uuid::new_v4();
    insert_thread(&pool, both, "Notes A").await;
    let ev_long = Uuid::new_v4();
    let ev_short = Uuid::new_v4();
    for (ev, body) in [(ev_long, "first body"), (ev_short, "second body")] {
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
             VALUES ($1, 'MessageReceived', $2, $3, 'thread', $3::text)",
        )
        .bind(ev)
        .bind(serde_json::json!({"text": body}))
        .bind(both)
        .execute(&pool)
        .await
        .unwrap();
    }

    let long_only = Uuid::new_v4();
    insert_thread(&pool, long_only, "Notes B").await;
    let ev_other = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, 'MessageReceived', $2, $3, 'thread', $3::text)",
    )
    .bind(ev_other)
    .bind(serde_json::json!({"text": "other body"}))
    .bind(long_only)
    .execute(&pool)
    .await
    .unwrap();

    let zero_vec = format!("[{}]", vec!["0"; 384].join(","));
    for (ev, ents) in [
        (ev_long, serde_json::json!(["verksted"])),
        (ev_short, serde_json::json!(["qa"])),
        (ev_other, serde_json::json!(["verksted"])),
    ] {
        sqlx::query(
            "INSERT INTO memory_entries (id, source, topic, summary, importance, entities, embedding, embedding_model, src_created_at, created_at) \
             VALUES ($1, $2::jsonb, 'topic', 'summary', 0.8, $3::jsonb, $4::vector, 'multilingual-e5-small', NOW(), NOW())",
        )
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({"type": "event", "id": ev}))
        .bind(ents)
        .bind(&zero_vec)
        .execute(&pool)
        .await
        .unwrap();
    }

    let hits = store
        .search_threads_by_text("verksted qa", 20)
        .await
        .unwrap();
    let ids: Vec<String> = hits.into_iter().map(|h| h.info.thread_id).collect();
    assert_eq!(ids, vec![both.to_string()]);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_query_of_only_short_tokens_still_matches_entities() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let single = Uuid::new_v4();
    insert_thread(&pool, single, "Deployment checklist").await;
    let ev_qa = Uuid::new_v4();

    let split = Uuid::new_v4();
    insert_thread(&pool, split, "Policy discussion").await;
    let ev_ai = Uuid::new_v4();
    let ev_eu = Uuid::new_v4();

    let unrelated = Uuid::new_v4();
    insert_thread(&pool, unrelated, "Weekend plans").await;
    let ev_other = Uuid::new_v4();

    for (thread, ev, body) in [
        (single, ev_qa, "checked staging logs"),
        (split, ev_ai, "drafted model notes"),
        (split, ev_eu, "reviewed regulation summary"),
        (unrelated, ev_other, "ask qa about ai later"),
    ] {
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
             VALUES ($1, 'MessageReceived', $2, $3, 'thread', $3::text)",
        )
        .bind(ev)
        .bind(serde_json::json!({"text": body}))
        .bind(thread)
        .execute(&pool)
        .await
        .unwrap();
    }

    let zero_vec = format!("[{}]", vec!["0"; 384].join(","));
    for (ev, ents) in [
        (ev_qa, serde_json::json!(["QA"])),
        (ev_ai, serde_json::json!(["AI"])),
        (ev_eu, serde_json::json!(["EU"])),
    ] {
        sqlx::query(
            "INSERT INTO memory_entries (id, source, topic, summary, importance, entities, embedding, embedding_model, src_created_at, created_at) \
             VALUES ($1, $2::jsonb, 'topic', 'summary', 0.8, $3::jsonb, $4::vector, 'multilingual-e5-small', NOW(), NOW())",
        )
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({"type": "event", "id": ev}))
        .bind(ents)
        .bind(&zero_vec)
        .execute(&pool)
        .await
        .unwrap();
    }

    let qa_hits = store.search_threads_by_text("qa", 20).await.unwrap();
    let qa_ids: Vec<String> = qa_hits.into_iter().map(|h| h.info.thread_id).collect();
    assert_eq!(qa_ids, vec![single.to_string()]);

    let split_hits = store.search_threads_by_text("ai eu", 20).await.unwrap();
    let split_ids: Vec<String> = split_hits.into_iter().map(|h| h.info.thread_id).collect();
    assert_eq!(split_ids, vec![split.to_string()]);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_archived_thread_is_still_returned_by_text_search() {
    let (pool, db) = setup_test_db().await;
    initialize_memory_entries(&pool).await;
    let store = EventStore::new(pool.clone());

    let archived = Uuid::new_v4();
    insert_thread(&pool, archived, "Heat pump experiments").await;
    insert_message(&pool, archived, "MessageReceived", "the defrost cycle").await;
    sqlx::query("UPDATE thread_summaries SET archive_state = 'archived' WHERE thread_id = $1")
        .bind(archived)
        .execute(&pool)
        .await
        .unwrap();

    let hits = store.search_threads_by_text("defrost", 10).await.unwrap();
    assert!(
        hits.iter()
            .any(|h| h.info.thread_id == archived.to_string()),
        "an archived thread must rank like a live one; only delete removes it"
    );

    teardown_test_db(&db).await;
}
