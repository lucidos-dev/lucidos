use chrono::{DateTime, Utc};
use sqlx::PgPool;

pub use lucidos_events::restore_floor_sql;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Boundary {
    pub restore_id: uuid::Uuid,
    pub snapshot: String,
    pub restored_at: DateTime<Utc>,
    pub event_sequence: i64,
}

pub async fn read(pool: &PgPool) -> Result<Option<Boundary>, sqlx::Error> {
    sqlx::query_as("SELECT restore_id, snapshot, restored_at, event_sequence FROM snapshot_restore_boundary WHERE singleton")
        .fetch_optional(pool).await
}

pub async fn permits_slot(pool: &PgPool, slot: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    Ok(read(pool)
        .await?
        .is_none_or(|boundary| slot > boundary.restored_at))
}

/// INVARIANT: A restore's settlement terminals are observations of archived work, not
/// fresh child completions. A real post-restore turn must precede a callback.
pub async fn thread_turn_after_restore(
    pool: &sqlx::PgPool,
    thread_id: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    let Some(boundary) = read(pool).await? else {
        return Ok(true);
    };
    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM events WHERE aggregate_id = $1 \
         AND event_type IN ({thread_start},'ChildThreadCompleted') AND sequence > $2)",
        thread_start = lucidos_events::engine::switch_recovery_sql::THREAD_START_EVENTS_SQL
    ))
    .bind(thread_id.to_string())
    .bind(boundary.event_sequence)
    .fetch_one(pool)
    .await
}
