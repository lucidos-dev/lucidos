//! Restore settlement helpers for landing and event-wait services.
//!
//! These run in `new_inner` before archive recovery and before any service
//! starts. Keeping them in `lucidos-engine` avoids a startup dependency on
//! `lucidos-landing` or `lucidos-event-wait`.

use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::ports::event_wait::{emit_cancel, live_wait_from_payload};
use crate::engine::ports::landing::StandingApply;
use crate::engine::thread_events::apply::ApplyFailure;
use crate::engine::thread_events::{
    EventMeta, EventWaitCancelCause, MessageOrigin, ThreadEvent, UnqueueReason,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

/// Shared SQL template for unresolved `EventWaitStarted` rows.
///
/// `e.aggregate = 'thread'` must stay on this query. An untrusted emit call
/// can write a non-UUID `aggregate_id`. An unscoped UUID cast would then break
/// boot rebuild permanently.
#[macro_export]
macro_rules! unresolved_waits_sql {
    ($($bound:tt)+) => {
        concat!(
            "WITH resolutions AS MATERIALIZED ( \
                 SELECT aggregate_id, payload->>'wait_id' AS wait_id, MAX(sequence) AS sequence \
                 FROM events \
                 WHERE event_type IN ('EventWaitDelivered','EventWaitExpired','EventWaitCanceled') \
                 GROUP BY aggregate_id, payload->>'wait_id' \
             ) \
             SELECT e.aggregate_id::uuid, e.payload || COALESCE(( \
                 SELECT u.payload FROM events u WHERE u.aggregate = 'thread' \
                   AND u.aggregate_id = e.aggregate_id AND u.sequence > e.sequence \
                   AND u.event_type = 'EventWaitTimingUpdated' \
                   AND u.payload->>'wait_id' = e.payload->>'wait_id' \
                 ORDER BY u.sequence DESC LIMIT 1 \
             ), '{}'::jsonb), e.sequence, e.created \
             FROM events e \
             WHERE e.aggregate = 'thread' \
               AND e.event_type = 'EventWaitStarted' \
               AND ",
            $($bound)+,
            " AND NOT EXISTS ( \
                 SELECT 1 FROM resolutions r \
                 WHERE r.aggregate_id = e.aggregate_id \
                   AND r.sequence > e.sequence \
                   AND r.wait_id = e.payload->>'wait_id' \
             ) \
             ORDER BY e.sequence"
        )
    };
}

const ARCHIVED_WAITS_SQL: &str = unresolved_waits_sql!("e.sequence <= $1");

/// INVARIANT: End archived event waits before any boot subscriber or
/// reconstructor can dispatch.
pub async fn settle_restored_waits(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(boundary) = crate::core::snapshot::boundary::read(pool).await? else {
        return Ok(());
    };
    let rows: Vec<(Uuid, Value, i64, DateTime<Utc>)> = sqlx::query_as(ARCHIVED_WAITS_SQL)
        .bind(boundary.event_sequence)
        .fetch_all(pool)
        .await?;
    for (thread_id, payload, sequence, created) in rows {
        let Some(wait) = live_wait_from_payload(thread_id, &payload, sequence, created) else {
            log_legacy!(
                "[EventWait] Skipped malformed archived EventWaitStarted on thread {} (seq {})",
                thread_id,
                sequence,
            );
            continue;
        };
        emit_cancel(bus, &wait, EventWaitCancelCause::SnapshotRestored, None).await?;
    }
    Ok(())
}

pub type PersistedBatch = (Uuid, Vec<Uuid>, Option<serde_json::Value>);

pub const STANDING_APPLY_ARM_COLUMNS: &str = "thread_id, change_id, batch_id, actor, created_at";

pub type StandingApplyRow = (
    Uuid,
    Option<Uuid>,
    Option<Uuid>,
    Option<serde_json::Value>,
    chrono::DateTime<chrono::Utc>,
);

/// INVARIANT: End archived Apply All ownership before boot subscribers or
/// archive recovery can dispatch. Eligible fresh rows remain for normal
/// reconstruction.
pub async fn settle_restored_batches(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if crate::core::snapshot::boundary::read(pool).await?.is_some() {
        recoverable_batches(pool, bus).await?;
    }
    Ok(())
}

/// INVARIANT: Read the durable admission set before reconstructing any batch
/// owners. An archived press is a canceled request, not permission to apply
/// restored changes. Announce before removing its row; failed writes refuse
/// admission and retain the row for the next boot. A crash after emit retries
/// only removal.
pub async fn recoverable_batches(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<Vec<PersistedBatch>, Box<dyn std::error::Error + Send + Sync>> {
    let boundary = crate::core::snapshot::boundary::read(pool).await?;
    let rows: Vec<PersistedBatch> = sqlx::query_as(
        "SELECT batch_id, change_ids, actor FROM apply_all_batches ORDER BY created_at",
    )
    .fetch_all(pool)
    .await?;
    let Some(boundary) = boundary else {
        return Ok(rows);
    };
    let mut eligible = Vec::new();
    for row in rows {
        // INVARIANT: A later duplicate start cannot renew the original owner's press.
        let first: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(sequence) FROM events WHERE event_type = 'ApplyAllBatchStarted' AND aggregate_id = $1",
        )
        .bind(row.0.to_string())
        .fetch_one(pool)
        .await?;
        if first.is_some_and(|seq| seq > boundary.event_sequence) {
            eligible.push(row);
            continue;
        }
        let completed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'ApplyAllBatchCompleted' AND aggregate_id = $1)",
        )
        .bind(row.0.to_string())
        .fetch_one(pool)
        .await?;
        if !completed {
            let applied: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM changes WHERE id = ANY($1) AND status = 'applied'",
            )
            .bind(&row.1)
            .fetch_all(pool)
            .await?;
            let failed = row
                .1
                .iter()
                .filter(|id| !applied.contains(id))
                .map(|id| ApplyFailure {
                    change_id: *id,
                    error: "Workspace restored from snapshot; apply this change again.".into(),
                })
                .collect();
            bus.emit(BusEvent::System(SystemEvent::ApplyAllBatchCompleted {
                batch_id: row.0,
                applied,
                failed,
            }))
            .await?;
        }
        sqlx::query("DELETE FROM apply_all_batches WHERE batch_id = $1")
            .bind(row.0)
            .execute(pool)
            .await?;
    }
    Ok(eligible)
}

/// INVARIANT: End archived instructions before subscribers or reconstruction
/// can dispatch. A durable announcement precedes deletion. The row lock
/// excludes a concurrent re-arm, and a post-boundary announcement makes a
/// crash retry idempotent.
pub async fn settle_restored_standing_applies(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(boundary) = crate::core::snapshot::boundary::read(pool).await? else {
        return Ok(());
    };
    let rows: Vec<StandingApplyRow> = sqlx::query_as(&format!(
        "SELECT {STANDING_APPLY_ARM_COLUMNS} FROM standing_applies WHERE created_at <= $1"
    ))
    .bind(boundary.restored_at)
    .fetch_all(pool)
    .await?;
    for row in rows {
        let (thread_id, _, _, _, generation) = row;
        settle_restored_arm_generation(pool, bus, thread_id, generation).await?;
    }
    Ok(())
}

/// Settle one archived standing-apply row if it predates the restore boundary.
pub async fn settle_restored_arm_generation(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    thread_id: Uuid,
    generation: chrono::DateTime<chrono::Utc>,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let Some(boundary) = crate::core::snapshot::boundary::read(pool).await? else {
        return Ok(false);
    };
    if generation > boundary.restored_at {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    let row: Option<StandingApplyRow> = sqlx::query_as(&format!(
        "SELECT {STANDING_APPLY_ARM_COLUMNS} FROM standing_applies WHERE thread_id = $1 AND created_at = $2 FOR UPDATE"
    ))
    .bind(thread_id)
    .bind(generation)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((thread_id, change_id, batch_id, actor_json, _)) = row else {
        return Ok(false);
    };
    let arm = StandingApply {
        thread_id,
        change_id,
        batch_id,
        actor: actor_json.and_then(|v| serde_json::from_value(v).ok()),
    };
    let announced: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM events WHERE sequence > $1 \
         AND event_type = 'StandingApplyDropped' \
         AND payload->'data'->>'thread_id' = $2 \
         AND payload->'data'->>'reason' = 'snapshot-restored')",
    )
    .bind(boundary.event_sequence)
    .bind(arm.thread_id.to_string())
    .fetch_one(&mut *tx)
    .await?;
    if !announced {
        bus.emit(BusEvent::System(SystemEvent::StandingApplyDropped {
            thread_id: arm.thread_id,
            change_id: arm.change_id,
            batch_id: arm.batch_id,
            reason: "snapshot-restored".into(),
            actor: arm.actor,
        }))
        .await?;
    }
    sqlx::query("DELETE FROM standing_applies WHERE thread_id = $1 AND created_at = $2")
        .bind(arm.thread_id)
        .bind(generation)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// INVARIANT: Announce cancellation before admitting any recovered lane work.
/// The floor also excludes historical worktree ownership on every later boot.
/// Emitting through the bus makes a crash retry observable.
pub async fn settle_restored_lane(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(boundary) = crate::core::snapshot::boundary::read(pool).await? else {
        return Ok(());
    };
    let batches: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT (payload->'data'->>'batch_id')::uuid FROM events start \
         WHERE event_type = 'LaneBatchStarted' AND sequence <= $1 \
         AND NOT EXISTS (SELECT 1 FROM events ended WHERE ended.event_type IN ('LaneBatchFailed', 'LaneBatchLanded') \
           AND ended.payload->'data'->>'batch_id' = start.payload->'data'->>'batch_id')",
    )
    .bind(boundary.event_sequence)
    .fetch_all(pool)
    .await?;
    for batch_id in batches {
        bus.emit(BusEvent::System(SystemEvent::LaneBatchFailed {
            batch_id,
            reason: "Workspace restored from snapshot; apply these changes again.".into(),
            actor: None,
        }))
        .await?;
    }
    // INVARIANT: Latest queue authority matters: a fresh Apply after restoration
    // must survive, including one for a change that appeared in the archive.
    let queued: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT thread_id, payload->>'change_id' FROM events queued \
         WHERE event_type = 'ChangeQueued' AND sequence <= $1 \
         AND NOT EXISTS (SELECT 1 FROM events later WHERE later.sequence > queued.sequence \
           AND later.event_type IN ('ChangeQueued', 'ChangeUnqueued', 'ChangeApplied') \
           AND later.payload->>'change_id' = queued.payload->>'change_id') \
         ORDER BY sequence",
    )
    .bind(boundary.event_sequence)
    .fetch_all(pool)
    .await?;
    for (thread_id, change_id) in queued {
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ChangeUnqueued {
                change_id,
                reason: UnqueueReason::Removed,
            },
            meta: EventMeta::NONE,
        })
        .await?;
    }
    Ok(())
}

/// INVARIANT: Settle archived main checks before any boot subscriber can dispatch.
/// The Factory trigger must not adopt a run archived in a snapshot.
pub async fn settle_restored_checks(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(boundary) = crate::core::snapshot::boundary::read(pool).await? else {
        return Ok(());
    };
    let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT event_type, payload FROM events \
         WHERE event_type IN ('MainCheckStarted', 'MainCheckRunLinked', 'MainCheckPassed', \
                              'MainCheckFailed', 'MainCheckAbandoned', 'MainCheckSuperseded') \
         ORDER BY sequence",
    )
    .fetch_all(pool)
    .await?;
    let mut running: Option<Uuid> = None;
    let mut linked: Option<(Uuid, String)> = None;
    for (event_type, payload) in &rows {
        let data = payload.get("data");
        let check_id = data
            .and_then(|d| d.get("check_id"))
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let Some(check_id) = check_id else {
            continue;
        };
        match event_type.as_str() {
            "MainCheckStarted" => {
                running = Some(check_id);
            }
            "MainCheckRunLinked" => {
                let run_url = data
                    .and_then(|d| d.get("run_url"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                if let Some(run_url) = run_url {
                    linked = Some((check_id, run_url));
                }
            }
            "MainCheckPassed"
            | "MainCheckFailed"
            | "MainCheckAbandoned"
            | "MainCheckSuperseded" => {
                if running == Some(check_id) {
                    running = None;
                }
            }
            _ => {}
        }
    }
    if let Some(check_id) = running {
        let first: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(sequence) FROM events \
             WHERE event_type = 'MainCheckStarted' AND payload->'data'->>'check_id' = $1",
        )
        .bind(check_id.to_string())
        .fetch_one(pool)
        .await?;
        let permitted = first.is_some_and(|sequence| sequence > boundary.event_sequence);
        if !permitted {
            let run_url = linked.filter(|(id, _)| *id == check_id).map(|(_, url)| url);
            bus.emit(BusEvent::System(SystemEvent::MainCheckAbandoned {
                check_id,
                reason: "Workspace restored from snapshot; check abandoned.".into(),
                run_url,
            }))
            .await?;
        }
    }
    Ok(())
}

pub const APPLY_INTERRUPTED_BRANCH_CHANGED: &str = "Lucidos restarted before this Apply finished, and the branch has changed since. Review the change, then apply it again.";
pub const APPLY_INTERRUPTED_THREAD_WORKING: &str = "Lucidos restarted before this Apply finished, and the thread is working again. Apply it when the thread is done.";
pub const APPLY_INTERRUPTED_HOOK_ARMED: &str =
    "Lucidos restarted before this Apply finished, and an Apply hook is armed. Apply it again.";
pub const APPLY_INTERRUPTED_TWICE: &str =
    "Lucidos restarted twice before this Apply finished. Apply it again.";
pub const APPLY_INTERRUPTED_SNAPSHOT_RESTORED: &str =
    "This workspace was restored from a snapshot before the Apply finished. Apply it again.";

#[derive(Debug, Clone)]
pub struct OpenApplyRequest {
    pub sequence: i64,
    pub thread_id: Uuid,
    pub change_id: Uuid,
    pub attempt: u32,
    pub commit_sha: Option<String>,
    pub actor: Option<MessageOrigin>,
}

/// Shared query for standalone tracked `ChangeApplyRequested` events with no
/// closing outcome event and a still-`pending` change.
///
/// Apply All requests carry `batch_id` and belong to `recover_apply_all_batches`
/// and `settle_restored_batches`, so standalone recovery excludes them.
pub async fn open_apply_requests(
    pool: &sqlx::PgPool,
    max_sequence: Option<i64>,
) -> Result<Vec<OpenApplyRequest>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        sequence: i64,
        thread_id: Uuid,
        change_id: Uuid,
        attempt: i64,
        commit_sha: Option<String>,
        actor: Option<Value>,
    }

    let rows: Vec<Row> = sqlx::query_as(
        "SELECT \
             req.sequence, \
             req.thread_id, \
             c.id AS change_id, \
             req.attempt, \
             req.commit_sha, \
             req.actor \
         FROM ( \
             SELECT DISTINCT ON (e.payload->>'change_id') \
                 e.sequence, \
                 e.thread_id, \
                 e.payload->>'change_id' AS change_id, \
                 COALESCE((e.payload->>'attempt')::bigint, 0) AS attempt, \
                 COALESCE(NULLIF(e.payload->>'snapshot_sha', ''), NULLIF(e.payload->>'commit_sha', '')) AS commit_sha, \
                 NULLIF(e.payload->>'batch_id', '') AS batch_id, \
                 e.payload->'actor' AS actor \
             FROM events e \
             WHERE e.aggregate = 'thread' \
               AND e.thread_id IS NOT NULL \
               AND e.event_type = 'ChangeApplyRequested' \
               AND e.payload->>'change_id' IS NOT NULL \
             ORDER BY e.payload->>'change_id', e.sequence DESC \
         ) req \
         JOIN changes c ON c.id::text = req.change_id AND c.status = 'pending' \
         WHERE req.attempt > 0 \
           AND req.batch_id IS NULL \
           AND ($1::bigint IS NULL OR req.sequence <= $1) \
           AND NOT EXISTS ( \
               SELECT 1 FROM events later \
               WHERE later.sequence > req.sequence \
                 AND ( \
                     ( \
                         later.event_type = 'ChangeApplyAnswered' \
                         AND later.payload->>'change_id' = req.change_id \
                         AND ( \
                             later.payload->>'request_sequence' IS NULL \
                             OR (later.payload->>'request_sequence')::bigint = req.sequence \
                         ) \
                     ) \
                     OR ( \
                         later.event_type IN ( \
                             'ChangeQueued', \
                             'ChangeApplied', \
                             'ChangeApplyFailed', \
                             'ChangeDiscarded', \
                             'ChangeSetAside', \
                             'ChangeWithdrawn', \
                             'MergeResolutionStarted' \
                         ) \
                         AND later.payload->>'change_id' = req.change_id \
                     ) \
                 ) \
           ) \
         ORDER BY req.sequence ASC",
    )
    .bind(max_sequence)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| OpenApplyRequest {
            sequence: row.sequence,
            thread_id: row.thread_id,
            change_id: row.change_id,
            attempt: u32::try_from(row.attempt).unwrap_or(u32::MAX),
            commit_sha: row.commit_sha,
            actor: row.actor.and_then(|v| serde_json::from_value(v).ok()),
        })
        .collect())
}

/// INVARIANT: End archived Apply requests before boot recovery can resume them.
/// Emitting `ChangeApplyFailed` closes the request, so crash retries stay
/// idempotent while any fresh post-restore Apply survives.
pub async fn settle_restored_applies(
    pool: &sqlx::PgPool,
    bus: &EventBus,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(boundary) = crate::core::snapshot::boundary::read(pool).await? else {
        return Ok(());
    };
    let open = open_apply_requests(pool, Some(boundary.event_sequence)).await?;
    for req in open {
        bus.emit(BusEvent::Thread {
            thread_id: req.thread_id,
            event: ThreadEvent::ChangeApplyFailed {
                pre_merge_sha: None,
                post_merge_sha: None,
                landing_merge_sha: None,
                change_id: req.change_id.to_string(),
                error: APPLY_INTERRUPTED_SNAPSHOT_RESTORED.into(),
                actor: None,
            },
            meta: EventMeta::NONE,
        })
        .await?;
    }
    Ok(())
}
