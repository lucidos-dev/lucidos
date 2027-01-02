use super::{
    canonical_thread_key, rebuild_tool_calls, AUTO_RESUME_AFTER_SWITCH_REASON, EVENT_FLAGS_SQL,
    TURN_EVENT_TYPES,
};
use crate::core::{prefs, PreferenceStore};
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::LazyLock;
use tokio::sync::watch;
use uuid::Uuid;

use super::super::{EventBus, THREAD_APPEND_LOCK_CLASS};

// INVARIANT: Keep boot on history until the fill commits its completion marker.
// See docs/temporary-measures.md, "Turn state recovery history fallback".
pub async fn backfill_done(pool: &PgPool) -> Result<bool, sqlx::Error> {
    Ok(prefs::BACKFILL_TURN_STATE_DONE
        .try_stored(pool)
        .await?
        .is_some())
}

pub async fn backfill_after_serving(pool: PgPool, mut serving: watch::Receiver<bool>) {
    if serving.wait_for(|serving| *serving).await.is_ok() {
        match backfill(&pool).await {
            Ok(0) => {}
            Ok(keys) => crate::log!(
                "[TurnState] Backfill completed after processing {} keys",
                keys
            ),
            Err(error) => crate::log!(
                "[TurnState] Backfill paused: {}",
                lucidos_diagnostic_log::private(error)
            ),
        }
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
enum Cursor {
    #[default]
    Start,
    Thread(Uuid),
    Aggregate(String),
}

pub(super) async fn backfill(pool: &PgPool) -> Result<usize, sqlx::Error> {
    if backfill_done(pool).await? {
        return Ok(0);
    }
    let mut cursor: Cursor = prefs::BACKFILL_TURN_STATE_CURSOR
        .try_stored(pool)
        .await?
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))?
        .unwrap_or_default();
    let mut keys = 0;
    while let Some(next) = cursor.next(pool).await? {
        cursor = next;
        let mut tx = pool.begin().await?;
        if let Some(key) = cursor.thread_key() {
            EventBus::lock_thread_append(&mut tx, key).await?;
            rebuild_locked(&mut tx, key).await?;
        }
        PreferenceStore::set_silent(
            &mut *tx,
            prefs::BACKFILL_TURN_STATE_CURSOR.key(),
            &serde_json::to_string(&cursor)
                .map_err(|error| sqlx::Error::Encode(Box::new(error)))?,
        )
        .await?;
        tx.commit().await?;
        keys += 1;
        tokio::task::yield_now().await;
    }
    PreferenceStore::set_silent(pool, prefs::BACKFILL_TURN_STATE_DONE.key(), "1").await?;
    Ok(keys)
}

impl Cursor {
    fn thread_key(&self) -> Option<Uuid> {
        match self {
            Self::Start => None,
            Self::Thread(key) => Some(*key),
            Self::Aggregate(key) => canonical_thread_key(key),
        }
    }

    // INVARIANT: Advance by distinct key with index range probes. An event can
    // contribute through either key, including when the other is NULL.
    async fn next(&self, pool: &PgPool) -> Result<Option<Self>, sqlx::Error> {
        let thread = match self {
            Self::Start => sqlx::query_scalar(
                "SELECT thread_id FROM events WHERE thread_id IS NOT NULL ORDER BY thread_id LIMIT 1",
            )
            .fetch_optional(pool)
            .await?,
            Self::Thread(key) => sqlx::query_scalar(
                "SELECT thread_id FROM events WHERE thread_id > $1 ORDER BY thread_id LIMIT 1",
            )
            .bind(key)
            .fetch_optional(pool)
            .await?,
            Self::Aggregate(_) => None,
        };
        if let Some(thread) = thread {
            return Ok(Some(Self::Thread(thread)));
        }

        let aggregate = match self {
            Self::Aggregate(key) => sqlx::query_scalar(
                "SELECT aggregate_id FROM events WHERE aggregate_id > $1 ORDER BY aggregate_id LIMIT 1",
            )
            .bind(key)
            .fetch_optional(pool)
            .await?,
            _ => sqlx::query_scalar(
                "SELECT aggregate_id FROM events WHERE aggregate_id IS NOT NULL ORDER BY aggregate_id LIMIT 1",
            )
            .fetch_optional(pool)
            .await?,
        };
        Ok(aggregate.map(Self::Aggregate))
    }
}

/// Acquire the same lock as an append. Thread removal already holds the card
/// topology lock, which a card append takes after its thread lock.
pub async fn try_lock_for_deletion(
    tx: &mut Transaction<'_, Postgres>,
    key: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1, hashtext($2::text))")
        .bind(THREAD_APPEND_LOCK_CLASS)
        .bind(key.to_string())
        .fetch_one(&mut **tx)
        .await
}

/// Recompute both projections while the caller holds the key's append lock.
/// Also clears rows when no contributing history survives a deletion.
pub async fn rebuild_locked(
    tx: &mut Transaction<'_, Postgres>,
    key: Uuid,
) -> Result<(), sqlx::Error> {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        format!(
            r#"
WITH history AS (
    SELECT id, sequence, aggregate, created, event_type, payload,
           true AS by_thread, COALESCE(aggregate_id = $2, false) AS by_aggregate
    FROM events WHERE thread_id = $1 AND event_type = ANY($3)
    UNION ALL
    SELECT id, sequence, aggregate, created, event_type, payload, false, true
    FROM events WHERE aggregate_id = $2 AND thread_id IS DISTINCT FROM $1
                  AND event_type = ANY($3)
), classified AS (
    SELECT *, {flags} FROM history
)
INSERT INTO thread_turn_states (
    thread_id, branch, branch_sequence, lifecycle_sequence, lifecycle_running,
    restore_request_sequence, chat_start, chat_activity, chat_terminal,
    fire_id, fire_sequence, terminal_id, terminal_sequence, terminal_created, tool_created
)
SELECT $1,
       (array_agg(payload->>'branch' ORDER BY sequence DESC, id DESC)
           FILTER (WHERE by_thread AND carries_branch))[1],
       max(sequence) FILTER (WHERE by_thread AND carries_branch),
       max(sequence) FILTER (WHERE by_thread AND (progressing OR ended)),
       (array_agg(progressing ORDER BY sequence DESC, id DESC)
           FILTER (WHERE by_thread AND (progressing OR ended)))[1],
       max(sequence) FILTER (WHERE by_aggregate AND restore_request),
       max(created) FILTER (WHERE by_aggregate AND aggregate = 'thread' AND chat_starts),
       max(created) FILTER (WHERE by_aggregate AND aggregate = 'thread' AND active),
       max(created) FILTER (WHERE by_aggregate AND aggregate = 'thread' AND terminal),
       (array_agg(id ORDER BY sequence DESC, id DESC)
           FILTER (WHERE by_aggregate AND event_type = 'TriggerStarted'))[1],
       max(sequence) FILTER (WHERE by_aggregate AND event_type = 'TriggerStarted'),
       (array_agg(id ORDER BY sequence DESC, id DESC) FILTER (WHERE by_aggregate AND terminal))[1],
       max(sequence) FILTER (WHERE by_aggregate AND terminal),
       (array_agg(created ORDER BY sequence DESC, id DESC) FILTER (WHERE by_aggregate AND terminal))[1],
       max(created) FILTER (WHERE by_thread AND is_tool)
FROM classified
HAVING count(*) > 0
RETURNING tool_created IS NOT NULL
"#,
            flags = *EVENT_FLAGS_SQL,
        )
    });
    sqlx::query("DELETE FROM thread_turn_states WHERE thread_id = $1")
        .bind(key)
        .execute(&mut **tx)
        .await?;
    let has_tools = sqlx::query_scalar::<_, bool>(&SQL)
        .bind(key)
        .bind(key.to_string())
        .bind(TURN_EVENT_TYPES.as_slice())
        .bind(AUTO_RESUME_AFTER_SWITCH_REASON)
        .fetch_optional(&mut **tx)
        .await?;
    if has_tools == Some(true) {
        rebuild_tool_calls(tx, key).await?;
    } else {
        sqlx::query("DELETE FROM open_tool_calls WHERE thread_id = $1")
            .bind(key)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
