use super::{build_event_query, EventQueryFilters, EventStore};
use crate::core::EventRow;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct EventHistoryStamp {
    pub generation: i64,
    pub restore_id: Option<Uuid>,
    pub restore_boundary_sequence: Option<i64>,
}

impl EventHistoryStamp {
    pub async fn read(pool: &PgPool) -> Result<Self, sqlx::Error> {
        Self::read_in(&mut *pool.acquire().await?).await
    }

    async fn read_in(conn: &mut PgConnection) -> Result<Self, sqlx::Error> {
        sqlx::query_as(
            "SELECT history.generation, restore.restore_id, \
             restore.event_sequence AS restore_boundary_sequence \
             FROM event_history_generation history \
             LEFT JOIN snapshot_restore_boundary restore USING (singleton) \
             WHERE history.singleton",
        )
        .fetch_one(conn)
        .await
    }
}

pub struct SequencePage {
    pub stamp: EventHistoryStamp,
    pub events: Vec<EventRow>,
}

impl EventStore {
    pub fn covers_committed_horizon(&self, stamp: &EventHistoryStamp, through: i64) -> bool {
        self.committed_horizon.lock().is_ok_and(|known| {
            known
                .as_ref()
                .is_some_and(|(current, horizon)| current == stamp && *horizon >= through)
        })
    }

    pub fn remember_committed_horizon(&self, stamp: EventHistoryStamp, horizon: i64) {
        if let Ok(mut known) = self.committed_horizon.lock() {
            if known
                .as_ref()
                .is_none_or(|(current, upper)| *current != stamp || *upper < horizon)
            {
                *known = Some((stamp, horizon));
            }
        }
    }

    pub async fn sequence_page(
        &self,
        mut filters: EventQueryFilters<'_>,
        after: i64,
        through: i64,
        limit: i64,
    ) -> Result<SequencePage, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let stamp = EventHistoryStamp::read_in(&mut tx).await?;
        filters.after_sequence = Some(after.max(stamp.restore_boundary_sequence.unwrap_or(0)));
        let events = match build_event_query(&filters, None, None, limit, Some(through)) {
            Some(mut query) => {
                query
                    .build_query_as()
                    .persistent(false)
                    .fetch_all(&mut *tx)
                    .await?
            }
            None => Vec::new(),
        };
        tx.commit().await?;
        Ok(SequencePage { stamp, events })
    }
}
