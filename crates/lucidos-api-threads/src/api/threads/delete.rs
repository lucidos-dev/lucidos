use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::error::ApiError;
use crate::api::AppState;
use crate::core::keep_before_change::NotKept;
use crate::core::store::memory_table_exists;
use crate::engine::event_bus::{turn_state, Append, CommittedSystemEvent, EventBus, SystemEvent};
use crate::engine::ports::event_wait::ThreadQueueHandle;
use crate::engine::thread_events::MessageOrigin;
use crate::engine::thread_lifecycle::Blocker;
use crate::engine::worktree_cleanup::BranchDisposal;

use super::extract_thread_uuid;
use crate::engine::archive_family_rules::{
    classify_family, coding_agent_members, every_member, load_family, with_blocker, FamilyDecision,
    FamilyRow, FamilyVerb, HOME_THREAD,
};

type Rejection = (StatusCode, Json<serde_json::Value>);

fn gate_rejection(e: ApiError) -> Rejection {
    let reason = e.reason.unwrap_or(match e.status {
        StatusCode::UNAUTHORIZED => "unidentified_caller",
        StatusCode::FORBIDDEN => "not_the_owners_device",
        _ => "internal_error",
    });
    (
        e.status,
        Json(serde_json::json!({ "reason": reason, "message": e.message })),
    )
}

fn internal(e: impl std::fmt::Display) -> Rejection {
    log_legacy!("[Delete] {}", e);
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({
            "reason": "internal_error",
            "message": e.to_string(),
        })),
    )
}

fn history_busy() -> Rejection {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "reason": "thread_history_busy",
            "message": "Thread history is being updated. Try deleting it again.",
        })),
    )
}

/// A delete statement that failed: busy when a lock wait ran out.
fn refused(e: sqlx::Error) -> Rejection {
    const LOCK_NOT_AVAILABLE: &str = "55P03";
    let code = e.as_database_error().and_then(|db| db.code());
    if code.as_deref() == Some(LOCK_NOT_AVAILABLE) {
        history_busy()
    } else {
        internal(e)
    }
}

#[derive(Debug, Serialize)]
pub(in crate::api) struct BlockingMember {
    thread_id: Uuid,
    title: Option<String>,
    reason: &'static str,
}

#[derive(Debug, Serialize)]
pub(in crate::api) struct DeletePreflight {
    thread_count: usize,
    sub_thread_titles: Vec<String>,
    memory_count: i64,
    summary_rebuild_count: i64,
    /// INVARIANT: Any coding-agent member whose change state holds work, or a recorded
    /// branch some repo still holds. Both halves are needed: `ThreadArchived`
    /// clears the branch work, so the state alone reads `none` for exactly the
    /// archived thread whose branch the delete is about to take.
    has_unapplied_branch_work: bool,
    has_applied_changes: bool,
    /// INVARIANT: A backup run has succeeded, so an archive taken earlier still holds this
    /// thread. Deliberately NOT "a provider is configured": turning backups off
    /// yesterday does not unmake the five archives that already hold it.
    backups_present: bool,
    blocked_by: Vec<BlockingMember>,
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct PreflightQuery {
    thread_id: Uuid,
}

pub(in crate::api) async fn delete_preflight(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PreflightQuery>,
) -> Result<Json<DeletePreflight>, Rejection> {
    crate::api::actor::require_owner_device(
        &headers,
        &state.pool,
        &state.engine.event_bus,
        None,
        "preview deleting a thread",
    )
    .await
    .map_err(gate_rejection)?;

    let mut tx = state.engine.pool().begin().await.map_err(internal)?;
    let family = load_family(&mut tx, query.thread_id)
        .await
        .map_err(internal)?;
    if family.is_empty() {
        let _ = tx.rollback().await;
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "reason": "thread_not_found" })),
        ));
    }
    let ids = every_member(&family);
    let event_ids = family_events(&mut tx, &ids)
        .await
        .map_err(internal)?
        .into_iter()
        .map(|event| event.id)
        .collect::<Vec<_>>();
    let memory_count = count_memory_rows(&mut tx, &event_ids)
        .await
        .map_err(internal)?;
    let summary_rebuild_count =
        crate::engine::summary_tree::store::family_rebuild_count(&mut tx, &ids)
            .await
            .map_err(internal)?;
    let facts = load_preflight_facts(&mut tx, &ids, query.thread_id)
        .await
        .map_err(internal)?;
    let coding_agents = recorded_branches(&mut tx, &coding_agent_members(&family))
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    let blocked_by = blocking_members(&state, &family, query.thread_id, &facts.titles).await;
    let backups_present = crate::core::backup::load_last_successful_backup(&state.pool)
        .await
        .map_err(internal)?
        .is_some();
    // INVARIANT: The change state alone under-reports, and it under-reports on the case
    // this feature exists for. `ThreadArchived` clears the branch work, so an
    // archived coding-agent thread always reads `none` while its branch may
    // still hold commits nothing merged. Ask git as well.
    let mut has_unapplied_branch_work = facts.has_unapplied_branch_work;
    if !has_unapplied_branch_work {
        for member in &coding_agents {
            if branch_home(&state, member).await.is_some() {
                has_unapplied_branch_work = true;
                break;
            }
        }
    }

    Ok(Json(DeletePreflight {
        thread_count: ids.len(),
        sub_thread_titles: facts.sub_thread_titles,
        memory_count,
        summary_rebuild_count,
        has_unapplied_branch_work,
        has_applied_changes: facts.has_applied_changes,
        backups_present,
        blocked_by,
    }))
}

pub(in crate::api) async fn delete_thread_family(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, Rejection> {
    let thread_uuid = extract_thread_uuid(&request).map_err(|(s, m)| {
        (
            s,
            Json(serde_json::json!({ "reason": "bad_request", "message": m })),
        )
    })?;
    let actor = crate::api::actor::require_owner_device(
        &headers,
        &state.pool,
        &state.engine.event_bus,
        None,
        "delete a thread and its sub-threads",
    )
    .await
    .map_err(gate_rejection)?;

    let mut append = begin_delete(&state.engine.event_bus)
        .await
        .map_err(refused)?;
    let family = load_family(append.tx(), thread_uuid)
        .await
        .map_err(refused)?;

    if let FamilyDecision::Reject { status, body } =
        classify_family(&family, thread_uuid, FamilyVerb::Delete)
    {
        return Err((status, Json(body)));
    }
    let live = blocking_members(&state, &family, thread_uuid, &Default::default()).await;
    if !live.is_empty() {
        return Err((
            StatusCode::CONFLICT,
            Json(live_session_body(live, thread_uuid)),
        ));
    }

    let ids = every_member(&family);
    let surviving_parent = parent_outside_family(append.tx(), thread_uuid)
        .await
        .map_err(refused)?;
    let owed_card = match surviving_parent {
        Some(_) => {
            state
                .engine
                .event_bus
                .owed_child_card(thread_uuid, crate::engine::event_bus::ChildSettle::Deleted)
                .await
        }
        None => None,
    };
    let coding_agents = recorded_branches(append.tx(), &coding_agent_members(&family))
        .await
        .map_err(refused)?;

    let (counts, committed) = delete_and_record(
        &state.engine.event_bus,
        &state.engine.thread_queue,
        append,
        &ids,
        &actor,
    )
    .await?;

    drop_live_subscriptions(&state, &ids).await;
    let worktrees_removed = reclaim_worktrees(&state, &coding_agents).await;
    let (widgets_removed, not_kept) = remove_owned_widgets(&state, &ids, &actor).await;
    if let Some(parent) = surviving_parent {
        repair_ancestor_counts(&state, parent).await;
    }
    if let Some(card) = owed_card {
        state.engine.event_bus.deliver_owed_child_card(card).await;
    }

    state.engine.event_bus.publish_system_event(committed);

    state.engine.broadcast_changes_updated().await;

    let mut reply = serde_json::json!({
        "deleted": ids,
        "event_count": counts.events,
        "memory_count": counts.memory,
        "worktrees_removed": worktrees_removed,
        "widgets_removed": widgets_removed,
    });
    if let Some(reply) = reply.as_object_mut() {
        reply.extend(not_kept.reply_fields());
    }
    Ok(Json(reply))
}

/// Longest wait for any one lock. The append lock is held meanwhile, and an
/// event wait being armed anywhere in the workspace queues behind it.
const DELETE_LOCK_WAIT: &str = "5s";

/// INVARIANT: The append lock first, then the notice lock, the card topology
/// lock and the family rows.
async fn begin_delete(bus: &EventBus) -> Result<Append, sqlx::Error> {
    let mut append = bus.begin_append().await?;
    let tx = append.tx();
    sqlx::query("SELECT set_config('lock_timeout', $1, true)")
        .bind(DELETE_LOCK_WAIT)
        .execute(&mut **tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(crate::engine::user_only_message_delivery::DELIVERY_LOCK)
        .execute(&mut **tx)
        .await?;
    EventBus::lock_card_topology_for_removal(tx).await?;
    Ok(append)
}

/// INVARIANT: The rows go and `ThreadsDeleted` lands in one commit. The record
/// is what keeps a deleted thread's id from being reserved again.
///
/// Work still waiting on a removed queue record is withheld until the commit
/// settles, so it can never start on text that is gone.
async fn delete_and_record(
    bus: &EventBus,
    queue: &ThreadQueueHandle,
    mut append: Append,
    ids: &[Uuid],
    actor: &MessageOrigin,
) -> Result<(DeletedCounts, CommittedSystemEvent), Rejection> {
    let counts = delete_family_rows(append.tx(), ids).await?;
    let record = SystemEvent::ThreadsDeleted {
        thread_ids: ids.to_vec(),
        event_count: counts.events,
        memory_count: counts.memory,
        actor: Some(actor.clone()),
    };
    let _withheld = queue.withhold(&counts.queue_entries);
    let committed = bus
        .commit_system_event(append, Uuid::new_v4(), record, 0, None)
        .await
        .map_err(|e| match e.downcast::<sqlx::Error>() {
            Ok(e) => refused(*e),
            Err(e) => internal(e),
        })?;
    Ok((counts, committed))
}

async fn remove_owned_widgets(
    state: &AppState,
    ids: &[Uuid],
    actor: &MessageOrigin,
) -> (usize, NotKept) {
    let owned = match state.app_manager.widgets_owned_by_async(ids).await {
        Ok(owned) => owned,
        Err(e) => {
            log_legacy!(
                "[Delete] Could not read the deleted threads' widgets: {}",
                e
            );
            return (0, NotKept::default());
        }
    };
    if owned.is_empty() {
        return (0, NotKept::default());
    }
    match state
        .app_manager
        .delete_widgets(&state.engine.event_bus, &owned, Some(actor.clone()))
        .await
    {
        Ok((removed, not_kept)) => (removed.len(), not_kept),
        Err(e) => {
            log_legacy!(
                "[Delete] Could not remove every widget of {:?}: {}",
                owned,
                e
            );
            let gone = owned
                .iter()
                .filter(|id| !state.app_manager.app_exists(id))
                .count();
            (gone, NotKept::default())
        }
    }
}

struct DeletedCounts {
    events: i64,
    memory: i64,
    /// The queue entries whose `ThreadQueued` record was removed.
    queue_entries: Vec<Uuid>,
}

async fn lock_removal_key(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> Result<(), Rejection> {
    if turn_state::try_lock_for_deletion(tx, id)
        .await
        .map_err(refused)?
    {
        Ok(())
    } else {
        Err(history_busy())
    }
}

async fn delete_family_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ids: &[Uuid],
) -> Result<DeletedCounts, Rejection> {
    for &id in ids {
        lock_removal_key(tx, id).await?;
    }

    // A historical row can project into two distinct keys. Snapshot the rows
    // after locking the family and reconcile the other keys of turn rows only.
    let thread_texts = thread_id_texts(ids);
    let history = family_events(tx, ids).await.map_err(refused)?;
    let mut affected: std::collections::BTreeSet<_> = ids.iter().copied().collect();
    for event in &history {
        if !turn_state::contributes(&event.event_type) {
            continue;
        }
        affected.extend(event.thread_id);
        affected.extend(
            event
                .aggregate_id
                .as_deref()
                .and_then(turn_state::canonical_thread_key),
        );
    }
    for &id in &affected {
        if !ids.contains(&id) {
            lock_removal_key(tx, id).await?;
        }
    }
    let queue_entries: Vec<Uuid> = history
        .iter()
        .filter(|event| event.event_type == QUEUE_RECORD)
        .filter_map(|event| event.aggregate_id.as_deref()?.parse().ok())
        .collect();
    let event_ids: Vec<_> = history.into_iter().map(|event| event.id).collect();
    let event_id_texts: Vec<String> = event_ids.iter().map(|id| id.to_string()).collect();

    let memory = if memory_table_exists(&mut **tx).await.map_err(refused)? {
        sqlx::query(
            "DELETE FROM memory_entries \
             WHERE source->>'type' = 'event' AND source->>'id' = ANY($1)",
        )
        .bind(&event_id_texts)
        .execute(&mut **tx)
        .await
        .map_err(refused)?
        .rows_affected() as i64
    } else {
        0
    };

    sqlx::query("DELETE FROM user_only_message_notices WHERE event_id = ANY($1) OR notice->>'thread_id' = ANY($2)")
        .bind(&event_ids).bind(&thread_texts).execute(&mut **tx).await.map_err(refused)?;

    sqlx::query("DELETE FROM notifications WHERE thread_id = ANY($1) OR event_id = ANY($2)")
        .bind(ids)
        .bind(&event_ids)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;

    sqlx::query("DELETE FROM changes WHERE thread_id = ANY($1)")
        .bind(ids)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;

    sqlx::query("DELETE FROM thread_queue WHERE thread_id = ANY($1) OR id = ANY($2)")
        .bind(ids)
        .bind(&queue_entries)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;
    sqlx::query("DELETE FROM standing_applies WHERE thread_id = ANY($1)")
        .bind(ids)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;
    sqlx::query("DELETE FROM thread_input_chains WHERE thread_id = ANY($1)")
        .bind(ids)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;
    sqlx::query("DELETE FROM permissions WHERE holder_kind = 'thread' AND holder_id = ANY($1)")
        .bind(&thread_texts)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;

    let events = sqlx::query("DELETE FROM events WHERE id = ANY($1)")
        .bind(&event_ids)
        .execute(&mut **tx)
        .await
        .map_err(refused)?
        .rows_affected() as i64;
    for id in affected {
        turn_state::rebuild_locked(tx, id).await.map_err(refused)?;
    }

    sqlx::query("DELETE FROM thread_summaries WHERE thread_id = ANY($1)")
        .bind(ids)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;

    crate::engine::summary_tree::store::delete_family(tx, ids)
        .await
        .map_err(refused)?;

    Ok(DeletedCounts {
        events,
        memory,
        queue_entries,
    })
}

fn thread_id_texts(ids: &[Uuid]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

/// The events a family owns. `$1` is its thread ids, `$2` the same as text.
///
/// INVARIANT: `data.thread_id` on a system event names the thread that owns the
/// record. A field naming a thread the record only mentions has another name.
///
/// The last arm is a trigger's copy recorded without its source event.
fn family_event_predicate() -> String {
    let card = SystemEvent::SUB_THREAD_CARD_AGGREGATE;
    format!(
        "thread_id = ANY($1)
         OR (aggregate = 'thread' AND aggregate_id = ANY($2))
         OR (aggregate = 'review' AND aggregate_id = ANY($2))
         OR (aggregate = '{card}' AND aggregate_id = ANY($2))
         OR (aggregate = '{card}' AND payload#>>'{{data,source_thread_id}}' = ANY($2))
         OR (aggregate = '{card}' AND payload#>>'{{data,child_thread_id}}' = ANY($2))
         OR (aggregate <> 'thread' AND aggregate <> 'domain'
             AND payload->'data'->>'thread_id' = ANY($2))
         OR (event_type = 'ThreadQueued'
             AND payload->'data'->'request'->>'source_event_id' IS NULL
             AND payload->'data'->'request'->>'origin_thread_id' = ANY($2))"
    )
}

/// The events that exist only because of another event. `$1` is the ids of
/// those others, as text.
///
/// A trigger's queue record holds a whole copy of the event that fired it.
const LINKED_EVENT_PREDICATE: &str =
    "(event_type = 'NotificationCreated' AND payload->'data'->>'event_id' = ANY($1))
     OR (event_type = 'ThreadQueued'
         AND payload->'data'->'request'->>'source_event_id' = ANY($1))";

const QUEUE_RECORD: &str = "ThreadQueued";

#[derive(sqlx::FromRow)]
struct FamilyEvent {
    id: Uuid,
    event_type: String,
    thread_id: Option<Uuid>,
    aggregate_id: Option<String>,
}

/// Every event that goes with the family: the ones it owns, then the ones
/// linked to those, until a pass finds nothing new.
async fn family_events(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ids: &[Uuid],
) -> Result<Vec<FamilyEvent>, sqlx::Error> {
    const COLUMNS: &str = "SELECT id, event_type, thread_id, aggregate_id FROM events WHERE";
    let mut found: Vec<FamilyEvent> =
        sqlx::query_as(&format!("{COLUMNS} {}", family_event_predicate()))
            .bind(ids)
            .bind(thread_id_texts(ids))
            .fetch_all(&mut **tx)
            .await?;
    let mut seen: std::collections::HashSet<Uuid> = found.iter().map(|event| event.id).collect();
    let mut newest = 0;
    while newest < found.len() {
        let sources: Vec<String> = found[newest..]
            .iter()
            .map(|event| event.id.to_string())
            .collect();
        newest = found.len();
        let linked: Vec<FamilyEvent> =
            sqlx::query_as(&format!("{COLUMNS} {LINKED_EVENT_PREDICATE}"))
                .bind(sources)
                .fetch_all(&mut **tx)
                .await?;
        found.extend(linked.into_iter().filter(|event| seen.insert(event.id)));
    }
    Ok(found)
}

async fn count_memory_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    event_ids: &[Uuid],
) -> Result<i64, sqlx::Error> {
    if !memory_table_exists(&mut **tx).await? {
        return Ok(0);
    }
    let texts: Vec<String> = event_ids.iter().map(|id| id.to_string()).collect();
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_entries \
         WHERE source->>'type' = 'event' AND source->>'id' = ANY($1)",
    )
    .bind(texts)
    .fetch_one(&mut **tx)
    .await
}

#[derive(Default)]
struct PreflightFacts {
    titles: std::collections::HashMap<Uuid, String>,
    sub_thread_titles: Vec<String>,
    has_unapplied_branch_work: bool,
    has_applied_changes: bool,
}

async fn load_preflight_facts(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ids: &[Uuid],
    target: Uuid,
) -> Result<PreflightFacts, sqlx::Error> {
    let rows: Vec<(Uuid, Option<String>, bool)> = sqlx::query_as(
        "SELECT thread_id, title, coding_agent_change_state <> $2 \
         FROM thread_summaries WHERE thread_id = ANY($1)",
    )
    .bind(ids)
    .bind(crate::engine::thread_lifecycle::ChangeStateKind::None)
    .fetch_all(&mut **tx)
    .await?;

    let has_applied_changes: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM changes WHERE thread_id = ANY($1) AND status = $2)",
    )
    .bind(ids)
    .bind(crate::core::changes::ChangeStatus::Applied)
    .fetch_one(&mut **tx)
    .await?;

    let mut facts = PreflightFacts {
        has_applied_changes,
        ..Default::default()
    };
    for id in ids {
        let Some((_, title, has_work)) = rows.iter().find(|(tid, _, _)| tid == id) else {
            continue;
        };
        facts.has_unapplied_branch_work |= *has_work;
        let title = title.clone().unwrap_or_default();
        if *id != target {
            facts.sub_thread_titles.push(title.clone());
        }
        facts.titles.insert(*id, title);
    }
    Ok(facts)
}

fn live_session_body(live: Vec<BlockingMember>, target: Uuid) -> serde_json::Value {
    let blocker = if live.iter().any(|m| m.thread_id == target) {
        Blocker::Running
    } else {
        Blocker::DescendantRunning
    };
    with_blocker(
        serde_json::json!({ "reason": "descendants_blocking", "blocking": live }),
        blocker,
    )
}

async fn blocking_members(
    state: &AppState,
    family: &[FamilyRow],
    target: Uuid,
    titles: &std::collections::HashMap<Uuid, String>,
) -> Vec<BlockingMember> {
    use crate::engine::thread_lifecycle::{ArchiveState, OwnBlocker};

    let mut blocked = Vec::new();
    for row in family {
        let archive_state = if row.thread_id == target {
            ArchiveState::Inbox
        } else {
            row.archive_state_enum()
        };
        let reason = if row.is_home {
            Some(HOME_THREAD)
        } else if let Some(own) = row.own_blocker(archive_state) {
            Some(match own {
                OwnBlocker::Running => "running",
                OwnBlocker::Question => "waiting_for_user_answer",
                OwnBlocker::PendingChange => "pending_change",
                OwnBlocker::HeldProposal => "held_proposal",
            })
        } else if state.engine.is_agent_running_for(row.thread_id).await {
            Some("agent_session_live")
        } else {
            None
        };
        if let Some(reason) = reason {
            blocked.push(BlockingMember {
                thread_id: row.thread_id,
                title: titles.get(&row.thread_id).cloned(),
                reason,
            });
        }
    }
    blocked
}

struct CodingAgentMember {
    thread_id: Uuid,
    branch: Option<String>,
}

async fn recorded_branches(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    coding_agents: &[Uuid],
) -> Result<Vec<CodingAgentMember>, sqlx::Error> {
    let mut members = Vec::with_capacity(coding_agents.len());
    for thread_id in coding_agents {
        let branch: Option<String> = sqlx::query_scalar(
            "SELECT payload->>'branch' FROM events \
             WHERE event_type = 'SessionStarted' AND thread_id = $1 \
               AND payload->>'branch' IS NOT NULL AND payload->>'branch' != '' \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(thread_id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten();
        members.push(CodingAgentMember {
            thread_id: *thread_id,
            branch,
        });
    }
    Ok(members)
}

async fn drop_live_subscriptions(state: &AppState, ids: &[Uuid]) {
    let mut dropped = 0usize;
    for tid in ids {
        dropped += state.engine.drop_waits_for_thread(*tid).await;
    }
    if dropped > 0 {
        log_legacy!("[Delete] Dropped {} live event wait(s)", dropped);
    }
}

async fn reclaim_worktrees(state: &AppState, coding_agents: &[CodingAgentMember]) -> usize {
    use crate::engine::worktree_cleanup::{
        deterministic_worktree_for, remove_worktree_and_optionally_delete_branch,
    };

    let mut removed = 0usize;
    for member in coding_agents {
        let worktree = deterministic_worktree_for(state.engine.workspace_path(), member.thread_id);
        if !worktree.exists() {
            delete_orphaned_branch(state, member).await;
            continue;
        }
        let on_recorded_branch =
            match detach_unless_on_recorded_branch(&worktree, member.branch.as_deref()).await {
                Ok(on_recorded) => on_recorded,
                Err(e) => {
                    log_legacy!(
                        "[Delete] Could not detach the worktree at {}, so it is left on disk: {}",
                        worktree.display(),
                        e
                    );
                    delete_orphaned_branch(state, member).await;
                    continue;
                }
            };
        // INVARIANT: `Some(0)` rather than `None`. Otherwise the helper walks the whole
        // tree to size it, synchronously on this request task. The log line
        // below is the only reader of that number.
        let Some(outcome) = remove_worktree_and_optionally_delete_branch(
            &worktree,
            Some(0),
            BranchDisposal::Always,
        )
        .await
        else {
            log_legacy!(
                "[Delete] Could not remove the worktree at {}; it is left on disk",
                worktree.display()
            );
            delete_orphaned_branch(state, member).await;
            continue;
        };
        removed += 1;
        log_legacy!(
            "[Delete] Removed the worktree at {} (branch_deleted={})",
            worktree.display(),
            outcome.branch_deleted
        );
        if let Some(branch) = outcome.branch.as_deref() {
            sweep_branch_markers(state, &outcome.repo_root, branch).await;
        }
        if !on_recorded_branch {
            delete_orphaned_branch(state, member).await;
        }
    }
    removed
}

async fn detach_unless_on_recorded_branch(
    worktree: &std::path::Path,
    recorded: Option<&str>,
) -> Result<bool, String> {
    use crate::engine::git_ops::{git_cmd, worktree_current_branch};

    let current = worktree_current_branch(worktree).await;
    if current.is_some() && current.as_deref() == recorded {
        return Ok(true);
    }
    match git_cmd(&["checkout", "--detach"], worktree).await {
        Ok(o) if o.status.success() => Ok(false),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e),
    }
}

async fn delete_orphaned_branch(state: &AppState, member: &CodingAgentMember) {
    use crate::engine::git_ops::git_cmd;

    let Some(branch) = member.branch.as_deref() else {
        return;
    };
    let Some(root) = branch_home(state, member).await else {
        log_legacy!(
            "[Delete] No repo holds the recorded branch {}; nothing to delete",
            branch
        );
        return;
    };
    match git_cmd(&["branch", "-D", branch], &root).await {
        Ok(o) if o.status.success() => {
            log_legacy!(
                "[Delete] Deleted the orphaned branch {} in {}",
                branch,
                root.display()
            );
            sweep_branch_markers(state, &root, branch).await;
        }
        Ok(o) => log_legacy!(
            "[Delete] git branch -D {} in {} failed: {}",
            branch,
            root.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => log_legacy!("[Delete] git branch -D {} errored: {}", branch, e),
    }
}

async fn branch_home(state: &AppState, member: &CodingAgentMember) -> Option<std::path::PathBuf> {
    use crate::engine::git_ops::{git_answer, main_worktree};

    let branch = member.branch.as_deref()?;
    let external = crate::core::repositories::RepositoryStore::list(&state.pool)
        .await
        .unwrap_or_else(|e| {
            log_legacy!("[Delete] Could not list external repos: {}", e);
            Vec::new()
        });
    let roots = crate::engine::ports::agent_loop::recovery_repo_roots(
        &main_worktree().await,
        state.engine.workspace_path(),
        &external,
    );
    for (root, _) in roots {
        // INVARIANT: An unanswerable probe is not a yes, so an unreadable repo is skipped
        // rather than being handed a `git branch -D`.
        let holds = git_answer(
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
            &root,
        )
        .await
        .or_unknown(false);
        if holds {
            return Some(root);
        }
    }
    None
}

async fn sweep_branch_markers(state: &AppState, repo_root: &std::path::Path, branch: &str) {
    let key = crate::engine::git_ops::canonical_repo_root(repo_root);
    let statements = [
        (
            "hardened_branches",
            "DELETE FROM hardened_branches WHERE repo_root = $1 AND branch_name = $2",
        ),
        (
            "planned_branches",
            "DELETE FROM planned_branches WHERE repo_root = $1 AND branch_name = $2",
        ),
    ];
    for (table, sql) in statements {
        if let Err(e) = sqlx::query(sql)
            .bind(&key)
            .bind(branch)
            .execute(&state.pool)
            .await
        {
            log_legacy!(
                "[Delete] Could not sweep the {} row for {}: {}",
                table,
                branch,
                e
            );
        }
    }
}

async fn parent_outside_family(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    target: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    Ok(
        sqlx::query_scalar("SELECT parent_thread_id FROM thread_summaries WHERE thread_id = $1")
            .bind(target)
            .fetch_optional(&mut **tx)
            .await?
            .flatten(),
    )
}

async fn repair_ancestor_counts(state: &AppState, surviving_parent: Uuid) {
    if let Err(e) = EventBus::rebuild_children_counts(&state.pool).await {
        log_legacy!("[Delete] Could not rebuild the child counts: {}", e);
    }
    if let Err(e) = EventBus::rebuild_blocking_descendant_count(&state.pool).await {
        log_legacy!("[Delete] Could not rebuild the descendant counts: {}", e);
    }
    state
        .engine
        .event_bus
        .request_archive_recount(surviving_parent);
}

#[cfg(test)]
#[path = "delete_tests.rs"]
mod tests;
