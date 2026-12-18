use std::sync::Arc;
use uuid::Uuid;

use super::thread_users::{on_user_only_message, UserOnlyMessageNotice};
use crate::engine::types::SharedEngine;

pub const DELIVERY_LOCK: i64 = 706467821;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub fn start(engine: &SharedEngine) {
    let engine = Arc::downgrade(engine);
    tokio::spawn(async move {
        loop {
            let Some(engine) = engine.upgrade() else {
                return;
            };
            if let Some(snapshot) = crate::gateway_users::known() {
                if let Err(error) = drain(&engine, &snapshot).await {
                    log_legacy!("[UserOnlyMessages] Delivery will retry: {}", error);
                }
            }
            drop(engine);
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
}

async fn drain(
    engine: &SharedEngine,
    snapshot: &crate::gateway_users::UserSnapshot,
) -> Result<(), BoxError> {
    drain_with(engine.pool(), |notice| {
        on_user_only_message(engine, notice, snapshot)
    })
    .await
}

#[doc(hidden)]
pub async fn drain_with<F, Fut>(pool: &sqlx::PgPool, mut deliver: F) -> Result<(), BoxError>
where
    F: FnMut(UserOnlyMessageNotice) -> Fut,
    Fut: std::future::Future<Output = Result<(), BoxError>>,
{
    let pending: Vec<(Uuid, sqlx::types::Json<UserOnlyMessageNotice>)> = sqlx::query_as(
        "SELECT n.event_id, n.notice FROM user_only_message_notices n \
         JOIN events e ON e.id = n.event_id \
         WHERE NOT n.completed AND n.retry_after <= now() AND e.event_type IN ('UserOnlyMessagePosted', 'MessageReceived', 'UserQuestionAnswered', 'CodingAgentCommandReceived') \
         ORDER BY e.sequence LIMIT 50",
    )
    .fetch_all(pool)
    .await?;
    let mut failure = None;
    for (id, notice) in pending {
        // INVARIANT: The transaction owns only a lock, not the side effects: each completed
        // notification stays committed if the worker dies before the notice does.
        let mut lock = pool.begin().await?;
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
            .bind(DELIVERY_LOCK)
            .fetch_one(&mut *lock)
            .await?;
        if !acquired {
            continue;
        }
        let ready: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM user_only_message_notices n JOIN events e ON e.id = n.event_id WHERE n.event_id = $1 AND NOT n.completed AND n.retry_after <= now())")
            .bind(id).fetch_one(pool).await?;
        if !ready {
            continue;
        }

        if let Err(error) = deliver(notice.0).await {
            sqlx::query("UPDATE user_only_message_notices SET retry_after = now() + least(3600, 30 * (1 << least(retry_attempts, 7))) * interval '1 second', retry_attempts = retry_attempts + 1 WHERE event_id = $1")
                .bind(id).execute(pool).await?;
            failure = Some(error);
            lock.commit().await?;
            continue;
        }
        sqlx::query("UPDATE user_only_message_notices SET completed = true WHERE event_id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        lock.commit().await?;
    }
    failure.map_or(Ok(()), Err)
}
