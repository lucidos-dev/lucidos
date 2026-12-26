pub use lucidos_events::core::changes::*;

use sqlx::PgPool;
use std::collections::HashMap;
use uuid::Uuid;

pub const SUB_THREADS_CTE: &str = "WITH RECURSIVE sub_threads(root_id, thread_id) AS ( \
         SELECT t.parent_thread_id, t.thread_id FROM thread_summaries t \
         WHERE t.parent_thread_id = ANY($1) \
         UNION \
         SELECT s.root_id, t.thread_id FROM thread_summaries t \
         JOIN sub_threads s ON t.parent_thread_id = s.thread_id \
     )";

pub async fn pending_sub_thread_change_counts(
    pool: &PgPool,
    roots: &[Uuid],
) -> Result<HashMap<Uuid, i64>, sqlx::Error> {
    if roots.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(&format!(
        "{SUB_THREADS_CTE} \
         SELECT s.root_id, COUNT(c.id)::bigint FROM sub_threads s \
         JOIN changes c ON c.thread_id = s.thread_id AND c.status = $2 \
         WHERE s.thread_id <> s.root_id \
         GROUP BY s.root_id"
    ))
    .bind(roots)
    .bind(ChangeStatus::Pending)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

pub async fn current_statuses(
    pool: &PgPool,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, ChangeStatus>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, ChangeStatus)> =
        sqlx::query_as("SELECT id, status FROM changes WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().collect())
}

pub const UNRESOLVED_STATUSES: [ChangeStatus; 3] = [
    ChangeStatus::Pending,
    ChangeStatus::SetAside,
    ChangeStatus::Withdrawn,
];

/// INVARIANT: Every `(repo_root, branch_name)` an unresolved change lives on, once each.
/// A backup bundles these, so a restore brings the work back.
pub async fn unresolved_change_branches(
    pool: &PgPool,
) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT DISTINCT repo_root, branch_name FROM changes \
         WHERE status = ANY($1) ORDER BY repo_root, branch_name",
    )
    .bind(
        UNRESOLVED_STATUSES
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>(),
    )
    .fetch_all(pool)
    .await
}
