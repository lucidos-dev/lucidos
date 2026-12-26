use sqlx::PgPool;
use uuid::Uuid;

use crate::engine::session_capture_sql::{begin_latest_capture_read, current_session_capture_sql};

pub const OFFER_DECLINE_HOLD_TOKENS: u64 = 100_000;

pub async fn thread_model(pool: &PgPool, thread_id: Uuid) -> Result<Option<String>, sqlx::Error> {
    let sql = format!(
        "SELECT payload->>'model' FROM events \
         WHERE thread_id = $1 AND {} \
         ORDER BY sequence DESC LIMIT 1",
        current_session_capture_sql("$1")
    );
    let mut tx = begin_latest_capture_read(pool).await?;
    let model = sqlx::query_scalar::<_, Option<String>>(&sql)
        .bind(thread_id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
    tx.commit().await?;
    Ok(model)
}

#[doc(hidden)]
pub async fn thread_effort_in_force(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let sql = format!(
        "SELECT payload->>'reasoning_effort' FROM events \
         WHERE thread_id = $1 AND {} \
         ORDER BY sequence DESC LIMIT 1",
        current_session_capture_sql("$1")
    );
    let mut tx = begin_latest_capture_read(pool).await?;
    let captured = sqlx::query_scalar::<_, Option<String>>(&sql)
        .bind(thread_id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten()
        .filter(|s| !s.is_empty());
    tx.commit().await?;
    if captured.is_some() {
        return Ok(captured);
    }
    let rows: Vec<(i64, serde_json::Value)> = sqlx::query_as(
        "SELECT sequence, payload FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentSettingsChanged' \
         ORDER BY sequence DESC",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await?;
    Ok(crate::engine::engine_impl::resolve_cc_settings(&rows)
        .applied
        .1)
}
