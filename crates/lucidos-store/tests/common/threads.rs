use sqlx::PgPool;
use uuid::Uuid;

pub async fn insert_thread(pool: &PgPool, id: Uuid, title: &str) {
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

pub async fn insert_message(pool: &PgPool, thread_id: Uuid, event_type: &str, text: &str) {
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

pub async fn initialize_memory_entries(pool: &PgPool) {
    lucidos_store::core::store::ensure_memory_entries_table(pool)
        .await
        .expect("init pgvector schema");
}
