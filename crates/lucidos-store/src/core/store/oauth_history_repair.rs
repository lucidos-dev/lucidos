//! Bounded, authorized callers only. Ordinary ingestion never rewrites events.

use crate::core::{credentials::stored_oauth_values, oauth_event_content};
use crate::engine::{
    event_bus::{lock_thread_append, SystemEvent},
    thread_events::ThreadEvent,
};
use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

pub const MAX_REPAIR_EVENTS: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairMode {
    DryRun,
    Apply,
}

impl RepairMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry-run",
            Self::Apply => "apply",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RepairSelection {
    thread: Uuid,
    first: i64,
    last: i64,
}

impl RepairSelection {
    pub fn new(thread: Uuid, first: i64, last: i64) -> Result<Self, RepairError> {
        if thread.is_nil() || first <= 0 || last < first {
            return Err(RepairError::InvalidRange);
        }
        Ok(Self {
            thread,
            first,
            last,
        })
    }

    pub fn thread(self) -> Uuid {
        self.thread
    }
    pub fn first(self) -> i64 {
        self.first
    }
    pub fn last(self) -> i64 {
        self.last
    }
}

#[derive(Debug)]
pub enum RepairError {
    InvalidRange,
    TooManyRows,
    ThreadNotFound,
    Database(sqlx::Error),
}

impl std::fmt::Display for RepairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRange => {
                f.write_str("Select a thread and an ascending, positive sequence range")
            }
            Self::TooManyRows => write!(
                f,
                "Selection exceeds the limit of {MAX_REPAIR_EVENTS} events"
            ),
            Self::ThreadNotFound => f.write_str("The selected thread is not present"),
            Self::Database(_) => f.write_str("OAuth history repair could not complete safely"),
        }
    }
}

impl std::error::Error for RepairError {}

impl From<sqlx::Error> for RepairError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Debug, Serialize)]
pub struct RepairReport {
    pub scanned_events: usize,
    pub matched_events: usize,
    pub changed_events: usize,
    pub preview_matched: bool,
    pub preview_changed: bool,
}

#[derive(sqlx::FromRow)]
struct SelectedEvent {
    id: Uuid,
    event_type: String,
    aggregate: String,
    payload: Value,
}

/// INVARIANT: The API spends a verified-device once grant before calling this.
/// A dry run has no write-capable transaction. Apply locks the same thread as
/// ordinary append, and never updates an event outside the selected range.
pub async fn repair(
    pool: &PgPool,
    selection: RepairSelection,
    mode: RepairMode,
) -> Result<RepairReport, RepairError> {
    let secrets = stored_oauth_values(pool).await?;
    let mut tx = pool.begin().await?;
    let apply = mode == RepairMode::Apply;
    if apply {
        sqlx::query("SET LOCAL lock_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        lock_thread_append(&mut tx, selection.thread).await?;
    } else {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
    }
    let preview_sql = if apply {
        "SELECT first_message FROM thread_summaries WHERE thread_id = $1 FOR UPDATE"
    } else {
        "SELECT first_message FROM thread_summaries WHERE thread_id = $1"
    };
    let preview: Option<String> = sqlx::query_scalar(preview_sql)
        .bind(selection.thread)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(RepairError::ThreadNotFound)?;
    let range_sql = "SELECT id, event_type, aggregate, payload FROM events \
        WHERE thread_id = $1 AND sequence BETWEEN $2 AND $3 ORDER BY sequence LIMIT $4";
    let sql = if apply {
        format!("{range_sql} FOR UPDATE")
    } else {
        range_sql.to_owned()
    };
    let selected = sqlx::query_as::<_, SelectedEvent>(&sql)
        .bind(selection.thread)
        .bind(selection.first)
        .bind(selection.last)
        .bind(MAX_REPAIR_EVENTS + 1)
        .fetch_all(&mut *tx)
        .await?;
    let scanned_events = selected.len();
    if scanned_events > MAX_REPAIR_EVENTS as usize {
        return Err(RepairError::TooManyRows);
    }
    let mut updates = Vec::new();
    for mut row in selected {
        let changed =
            if row.aggregate == "thread" && ThreadEvent::is_reserved_type_name(&row.event_type) {
                oauth_event_content::mask_thread(&row.event_type, &mut row.payload, &secrets)?
            } else if SystemEvent::is_reserved_type_name(&row.event_type) {
                oauth_event_content::mask_system(&row.event_type, &mut row.payload, &secrets)?
            } else {
                oauth_event_content::mask_stored_domain(&mut row.payload, &secrets)?
            };
        if changed {
            updates.push((row.id, row.payload));
        }
    }
    let masked_preview = match preview {
        Some(text) => oauth_event_content::mask_text(&text, &secrets)?,
        None => None,
    };
    drop(secrets);

    // INVARIANT: The event-history generation trigger is statement-level. No
    // events UPDATE is allowed when nothing matched, including preview-only repair.
    if apply && !updates.is_empty() {
        let mut query =
            QueryBuilder::<Postgres>::new("UPDATE events AS e SET payload = patch.payload FROM (");
        query.push_values(&updates, |mut row, (id, payload)| {
            row.push_bind(id).push_bind(payload);
        });
        query.push(") AS patch(id, payload) WHERE e.id = patch.id");
        if query.build().execute(&mut *tx).await?.rows_affected() != updates.len() as u64 {
            return Err(sqlx::Error::Protocol("OAuth repair event count changed".into()).into());
        }
    }
    if let (true, Some(preview)) = (apply, &masked_preview) {
        let result =
            sqlx::query("UPDATE thread_summaries SET first_message = $1 WHERE thread_id = $2")
                .bind(preview)
                .bind(selection.thread)
                .execute(&mut *tx)
                .await?;
        if result.rows_affected() != 1 {
            return Err(sqlx::Error::Protocol("OAuth repair preview count changed".into()).into());
        }
    }
    tx.commit().await?;
    Ok(RepairReport {
        scanned_events,
        matched_events: updates.len(),
        changed_events: if apply { updates.len() } else { 0 },
        preview_matched: masked_preview.is_some(),
        preview_changed: apply && masked_preview.is_some(),
    })
}

#[cfg(test)]
#[path = "oauth_history_repair_tests.rs"]
mod tests;
