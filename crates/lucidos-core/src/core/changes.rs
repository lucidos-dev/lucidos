pub use lucidos_store::core::changes::*;

use crate::engine::git_ops::{
    branch_changed_files_checked, branch_head_sha, canonical_repo_root, lands_plan_files_only,
    HardenCertificate, HardenTier,
};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use uuid::Uuid;

pub async fn enrich_thread_titles(
    pool: &PgPool,
    changes: &mut [Change],
) -> Result<(), sqlx::Error> {
    enrich_titles(
        pool,
        changes,
        |c| c.thread_id,
        |c, t| c.thread_title = Some(t),
    )
    .await
}

const LIVE_THREAD_STATUSES: [&str; 2] = ["running", "waiting_for_user_answer"];

const PARKED_THREAD_SQL: &str = "live_event_wait_count > 0";

pub async fn unsettled_thread_ids(
    pool: &PgPool,
    thread_ids: impl Iterator<Item = Uuid>,
) -> Result<std::collections::HashSet<Uuid>, sqlx::Error> {
    let ids: Vec<Uuid> = thread_ids.collect();
    if ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    // INVARIANT: `ts.` is load-bearing: `events` has a `thread_id` column too, so a bare
    // name inside the question subquery would bind to the event row.
    let rows: Vec<(Uuid,)> = sqlx::query_as(&format!(
        "SELECT ts.thread_id FROM thread_summaries ts \
         WHERE ts.thread_id = ANY($1) \
           AND (ts.status = ANY($2) OR ts.{PARKED_THREAD_SQL} OR {parked})",
        parked =
            crate::engine::question_park_sql::unanswered_question_exists_sql("ts.thread_id::text"),
    ))
    .bind(&ids)
    .bind(&LIVE_THREAD_STATUSES[..])
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

async fn sub_thread_ids(
    pool: &PgPool,
    root: Uuid,
) -> Result<std::collections::HashSet<Uuid>, sqlx::Error> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(&format!(
        "{SUB_THREADS_CTE} SELECT thread_id FROM sub_threads WHERE thread_id <> root_id"
    ))
    .bind(vec![root])
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

pub async fn sub_thread_pending_changes(
    pool: &PgPool,
    root: Uuid,
) -> Result<Vec<crate::engine::thread_events::SubThreadPendingChange>, sqlx::Error> {
    let rows: Vec<(Uuid, Uuid, Option<String>)> = sqlx::query_as(&format!(
        "{SUB_THREADS_CTE} \
         SELECT c.id, c.thread_id, ts.title FROM sub_threads s \
         JOIN changes c ON c.thread_id = s.thread_id AND c.status = $2 \
         LEFT JOIN thread_summaries ts ON ts.thread_id = c.thread_id \
         WHERE s.thread_id <> s.root_id \
         ORDER BY c.created_at ASC"
    ))
    .bind(vec![root])
    .bind(ChangeStatus::Pending)
    .fetch_all(pool)
    .await?;
    let unsettled = unsettled_thread_ids(pool, rows.iter().map(|(_, tid, _)| *tid)).await?;
    Ok(rows
        .into_iter()
        .map(|(change_id, thread_id, thread_title)| {
            crate::engine::thread_events::SubThreadPendingChange {
                change_id,
                thread_id,
                thread_title,
                thread_unsettled: unsettled.contains(&thread_id),
            }
        })
        .collect())
}

/// INVARIANT: Return the subset of `changes` Apply All and Discard All may act on: the
/// *apply-ready* ones, the Changes panel's Ready section. Acting on the rest in
/// bulk would merge a branch the coding agent is still working on, or delete
/// its worktree. A change that needs hardening would start a run nobody
/// pressed. The per-change
/// endpoints 409 the unsettled half via `guard_change_action`, so the bulk
/// paths cannot become the quiet way around it.
///
/// It reads thread state and hardening without probing for merge conflicts.
pub async fn keep_apply_ready_changes(
    pool: &PgPool,
    mut changes: Vec<Change>,
) -> Result<Vec<Change>, sqlx::Error> {
    let thread_ids: Vec<Uuid> = changes
        .iter()
        .filter(|c| c.is_pending())
        .filter_map(|c| c.thread_id)
        .collect();
    let unsettled = unsettled_thread_ids(pool, thread_ids.iter().copied()).await?;
    let apps = app_thread_ids(pool, thread_ids.into_iter()).await?;
    let ready = hardening_satisfied_changes(pool, &changes, &apps).await?;
    for change in changes.iter_mut() {
        let ChangeStatusData::Pending { thread, apply, .. } = &mut change.state else {
            continue;
        };
        apply.hardening_satisfied = ready.contains(&change.id);
        if let Some(tid) = change.thread_id {
            *thread = PendingThreadState::new(unsettled.contains(&tid), false, false)
                .owning_hardening(apps.contains(&tid));
        }
    }
    Ok(changes.into_iter().filter(Change::apply_ready).collect())
}

async fn hardening_satisfied_changes(
    pool: &PgPool,
    changes: &[Change],
    apps: &HashSet<Uuid>,
) -> Result<HashSet<Uuid>, sqlx::Error> {
    use futures::StreamExt;
    let targets: Vec<_> = changes
        .iter()
        .filter(|c| c.is_pending() && !c.thread_id.is_some_and(|tid| apps.contains(&tid)))
        .map(|c| {
            (
                c.id,
                (
                    canonical_repo_root(Path::new(&c.repo_root)),
                    c.branch_name.clone(),
                ),
            )
        })
        .collect();
    let branches: Vec<_> = targets.iter().map(|(_, branch)| branch.clone()).collect();
    let certificates = HardenCertificate::load_many(pool, &branches).await?;
    Ok(futures::stream::iter(targets)
        .map(|(id, branch)| {
            let certificate = certificates.get(&branch);
            async move {
                let (repo, name) = branch;
                let repo = Path::new(&repo);
                let head = branch_head_sha(repo, &name).await?;
                let certified = certificate.is_some_and(|c| c.covers(&head, HardenTier::Full));
                if certified
                    || branch_changed_files_checked(repo, &head)
                        .await
                        .is_ok_and(|files| lands_plan_files_only(&files))
                {
                    Some(id)
                } else {
                    None
                }
            }
        })
        .buffer_unordered(CHANGE_PROBE_CONCURRENCY)
        .filter_map(futures::future::ready)
        .collect()
        .await)
}

async fn app_thread_ids(
    pool: &PgPool,
    thread_ids: impl Iterator<Item = Uuid>,
) -> Result<std::collections::HashSet<Uuid>, sqlx::Error> {
    let ids: Vec<Uuid> = thread_ids.collect();
    if ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT thread_id FROM thread_summaries \
         WHERE thread_id = ANY($1) AND coding_agent_kind = $2",
    )
    .bind(&ids)
    .bind(crate::engine::thread_events::CodingAgentKind::App.as_str())
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// INVARIANT: A pending change with nothing in it: its branch's commits cancelled out, so
/// `reconcile_emptied_pending_change` re-synced the row to zero files.
///
/// Applying one can only push no-op commits onto `main` and — for an unhardened
/// Lucidos-source change — burn a whole harden-at-apply session on an empty
/// diff. `Discard` is the meaningful resolution, so Apply is refused: the UI
/// disables the button, `guard_change_action` 409s the per-change endpoint, and
/// `drop_empty_changes` keeps them out of Apply All (which calls
/// `engine.apply_change` directly and would otherwise bypass the gate).
///
/// An `applied` row legitimately reads zero files in old data, and
/// re-applying it must stay the idempotent `Noop`.
pub fn is_empty_pending_change(change: &Change) -> bool {
    change.is_pending() && change.file_count == 0
}

/// INVARIANT: Return the subset of `changes` that Apply All may act on — everything except
/// the empty pending ones. Discard All deliberately does NOT filter: discarding
/// is exactly how an empty change is resolved.
pub fn drop_empty_changes(changes: Vec<Change>) -> Vec<Change> {
    changes
        .into_iter()
        .filter(|c| !is_empty_pending_change(c))
        .collect()
}

pub fn drop_applying_changes(
    changes: Vec<Change>,
    applying: &std::collections::HashSet<Uuid>,
) -> Vec<Change> {
    changes
        .into_iter()
        .filter(|c| !applying.contains(&c.id))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingScope {
    All,
    SubThreadsOf(Uuid),
}

/// INVARIANT: The pending changes as every reader must see them: titled, and with the
/// thread-state flags filled from the thread's live status.
///
/// **The only way a pending list leaves the engine.** The flags are not
/// columns, so a bare `list_pending` serializes every change as settled. Three
/// readers drifted that way in turn: the SSE frame, then the `changes` tool,
/// which told an orchestrator a running session was done.
pub async fn list_pending_for_readers(
    pool: &PgPool,
    proj: &crate::core::changes_projection::ChangesProjection,
    scope: PendingScope,
) -> Result<Vec<Change>, sqlx::Error> {
    let mut pending = proj.list_pending().await?;
    if let PendingScope::SubThreadsOf(root) = scope {
        let below = sub_thread_ids(pool, root).await?;
        pending.retain(|c| c.thread_id.is_some_and(|tid| below.contains(&tid)));
    }
    enrich_thread_titles(pool, &mut pending).await?;
    enrich_pending_state(pool, &mut pending).await?;
    Ok(pending)
}

pub async fn list_set_aside_for_readers(
    pool: &PgPool,
    proj: &crate::core::changes_projection::ChangesProjection,
    scope: PendingScope,
) -> Result<Vec<Change>, sqlx::Error> {
    let mut set_aside = proj.list_set_aside().await?;
    if let PendingScope::SubThreadsOf(root) = scope {
        let below = sub_thread_ids(pool, root).await?;
        set_aside.retain(|c| c.thread_id.is_some_and(|tid| below.contains(&tid)));
    }
    enrich_thread_titles(pool, &mut set_aside).await?;
    Ok(set_aside)
}

/// INVARIANT: Fill the [`PendingThreadState`] and [`PendingApplyOutlook`] of each pending
/// Change. Batch the database reads and bound concurrent Git probes.
///
/// Every query always runs, because `settling` is NOT a subset of
/// `unsettled`. A `paused` coding-agent thread is settling, and its status is
/// outside `LIVE_THREAD_STATUSES`. Skipping the second query on an empty
/// `unsettled` hid the standing-apply control whenever no other change in the
/// batch had a live thread.
pub async fn enrich_pending_state(
    pool: &PgPool,
    changes: &mut [Change],
) -> Result<(), sqlx::Error> {
    if !changes.iter().any(Change::is_pending) {
        return Ok(());
    }
    let pending = || {
        changes
            .iter()
            .filter(|c| c.is_pending())
            .filter_map(|c| c.thread_id.map(|tid| (tid, c.id)))
    };
    let thread_ids = || pending().map(|(tid, _)| tid);
    let unsettled = unsettled_thread_ids(pool, thread_ids()).await?;
    let settling = settling_thread_ids(pool, thread_ids()).await?;
    let conflicts = crate::core::changes_projection::open_conflict_pairings(
        pool,
        &pending().collect::<Vec<_>>(),
    )
    .await?;
    let hardenings = open_hardening_starts(pool, &thread_ids().collect::<Vec<_>>()).await?;
    let apps = app_thread_ids(pool, thread_ids()).await?;
    let ready = hardening_satisfied_changes(pool, changes, &apps).await?;
    let predictions = predict_conflicts(changes).await;
    for change in changes.iter_mut() {
        let id = change.id;
        let ChangeStatusData::Pending { thread, apply, .. } = &mut change.state else {
            continue;
        };
        apply.predicted_conflict = predictions.get(&id).copied().unwrap_or_default();
        apply.hardening_satisfied = ready.contains(&id);
        let Some(tid) = change.thread_id else {
            continue;
        };
        *thread = PendingThreadState::new(
            unsettled.contains(&tid),
            settling.contains(&tid),
            conflicts.contains_key(&id),
        )
        .owning_hardening(apps.contains(&tid));
        apply.phase_started_at = if thread.resolving_conflict() {
            conflicts.get(&id).copied()
        } else {
            hardenings.get(&tid).copied()
        };
    }
    Ok(())
}

const CHANGE_PROBE_CONCURRENCY: usize = 4;

async fn predict_conflicts(changes: &[Change]) -> HashMap<Uuid, ConflictPrediction> {
    use futures::StreamExt;
    let targets: Vec<(Uuid, String, String)> = changes
        .iter()
        .filter(|c| c.is_pending())
        .map(|c| (c.id, c.repo_root.clone(), c.branch_name.clone()))
        .collect();
    futures::stream::iter(targets)
        .map(|(id, repo_root, branch)| async move {
            let probe = crate::core::git::predict_merge_into_main(
                std::path::Path::new(&repo_root),
                &branch,
            )
            .await;
            (id, ConflictPrediction::from(&probe))
        })
        .buffer_unordered(CHANGE_PROBE_CONCURRENCY)
        .collect()
        .await
}

pub async fn enrich_restart_group_titles(
    pool: &PgPool,
    groups: &mut [RestartGroup],
) -> Result<(), sqlx::Error> {
    enrich_titles(
        pool,
        groups,
        |g| g.thread_id,
        |g, t| g.thread_title = Some(t),
    )
    .await
}

async fn enrich_titles<T>(
    pool: &PgPool,
    items: &mut [T],
    get_id: impl Fn(&T) -> Option<Uuid>,
    set_title: impl Fn(&mut T, String),
) -> Result<(), sqlx::Error> {
    let titles = fetch_titles_for(pool, items.iter().filter_map(&get_id)).await?;
    if titles.is_empty() {
        return Ok(());
    }
    for item in items.iter_mut() {
        if let Some(tid) = get_id(item) {
            if let Some(t) = titles.get(&tid) {
                set_title(item, t.clone());
            }
        }
    }
    Ok(())
}

async fn fetch_titles_for(
    pool: &PgPool,
    thread_ids: impl Iterator<Item = Uuid>,
) -> Result<HashMap<Uuid, String>, sqlx::Error> {
    let ids: Vec<Uuid> = thread_ids.collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, Option<String>)> =
        sqlx::query_as("SELECT thread_id, title FROM thread_summaries WHERE thread_id = ANY($1)")
            .bind(&ids)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, title)| title.map(|t| (id, t)))
        .collect())
}

pub static SETTLING_THREAD_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "(status IN ({running}, {paused}) \
         OR (live_event_wait_count > 0 AND status NOT IN ({waiting_for_user_answer}, {failed})))",
        running = crate::engine::thread_lifecycle::ThreadStatus::Running.sql_literal(),
        paused = crate::engine::thread_lifecycle::ThreadStatus::Paused.sql_literal(),
        waiting_for_user_answer =
            crate::engine::thread_lifecycle::ThreadStatus::WaitingForUserAnswer.sql_literal(),
        failed = crate::engine::thread_lifecycle::ThreadStatus::Failed.sql_literal(),
    )
});

pub async fn settling_thread_ids(
    pool: &sqlx::PgPool,
    thread_ids: impl Iterator<Item = Uuid>,
) -> Result<std::collections::HashSet<Uuid>, sqlx::Error> {
    let ids: Vec<Uuid> = thread_ids.collect();
    if ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let rows: Vec<(Uuid,)> = sqlx::query_as(&format!(
        "SELECT thread_id FROM thread_summaries \
          WHERE thread_id = ANY($1) AND is_coding_agent = TRUE AND {settling}",
        settling = &*SETTLING_THREAD_SQL,
    ))
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

pub const HARDENING_START: &str = "MissingHardeningDetected";
pub const HARDENING_ENDS: &str =
    "'ChangeHardened','ChangeApplied','ChangeApplyFailed','ChangeDiscarded','MissingHardeningDetected','MergeConflictDetected'";

pub async fn open_hardening_starts(
    pool: &PgPool,
    thread_ids: &[Uuid],
) -> sqlx::Result<std::collections::HashMap<Uuid, chrono::DateTime<chrono::Utc>>> {
    if thread_ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let ids: Vec<String> = thread_ids.iter().map(Uuid::to_string).collect();
    let rows: Vec<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(&format!(
        "SELECT aggregate_id, created FROM ( \
             SELECT DISTINCT ON (aggregate_id) aggregate_id, event_type, created \
             FROM events \
             WHERE aggregate_id = ANY($1) \
               AND event_type IN ('{HARDENING_START}', {HARDENING_ENDS}) \
             ORDER BY aggregate_id, sequence DESC \
         ) latest \
         WHERE event_type = '{HARDENING_START}'"
    ))
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, at)| Uuid::parse_str(&id).ok().map(|id| (id, at)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    async fn insert_thread_summary(pool: &PgPool, thread_id: Uuid, title: &str) {
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id, title, source, message_count, last_activity, has_response, is_saved) \
             VALUES ($1, $2, 'chat', 0, NOW(), false, false)"
        )
        .bind(thread_id).bind(title)
        .execute(pool).await.expect("insert thread_summary");
    }

    fn make_change(thread_id: Option<Uuid>) -> Change {
        Change {
            id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            thread_id,
            branch_name: "branch-x".into(),
            repo_root: "/repo".into(),
            description: "desc".into(),
            file_count: 1,
            files: vec!["a.rs".into()],
            requires_restart: false,
            state: ChangeStatusData::Pending {
                merge: None,
                thread: PendingThreadState::default(),
                apply: PendingApplyOutlook::default(),
            },
            created_at: chrono::Utc::now(),
            resolved_at: None,
            hardened: true,
            thread_title: None,
            commits: vec![],
            summary: None,
            incomplete: false,
        }
    }

    fn unsettled(change: &Change) -> bool {
        change.thread_state().is_some_and(|t| t.unsettled())
    }

    #[test]
    fn apply_ready_needs_a_settled_thread_and_nothing_to_harden() {
        let with = |hardening_satisfied: bool, files: &[&str], thread: PendingThreadState| Change {
            hardened: true,
            files: files.iter().map(|f| f.to_string()).collect(),
            state: ChangeStatusData::Pending {
                merge: None,
                thread,
                apply: PendingApplyOutlook {
                    hardening_satisfied,
                    ..Default::default()
                },
            },
            ..make_change(Some(Uuid::new_v4()))
        };
        let settled = PendingThreadState::new(false, false, false);
        let running = PendingThreadState::new(true, true, false);

        let unhardened = with(false, &["src/a.rs"], settled);
        assert!(unhardened.needs_hardening() && !unhardened.apply_ready());
        assert!(with(true, &["src/a.rs"], settled).apply_ready());
        let app = with(
            false,
            &["apps/habit-tracker/index.html"],
            settled.owning_hardening(true),
        );
        assert!(!app.needs_hardening() && app.apply_ready());
        assert!(!with(true, &["src/a.rs"], running).apply_ready());

        let mut applied = with(true, &["src/a.rs"], settled);
        applied.state = ChangeStatusData::Applied(MergeShas::default());
        assert!(
            !applied.apply_ready(),
            "only a pending change is apply-ready"
        );
    }

    fn settling(change: &Change) -> bool {
        change.thread_state().is_some_and(|t| t.settling())
    }

    async fn insert_thread_summary_with_status(pool: &PgPool, thread_id: Uuid, status: &str) {
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id, title, source, message_count, last_activity, has_response, is_saved, status) \
             VALUES ($1, 'T', 'chat', 0, NOW(), false, false, $2)",
        )
        .bind(thread_id)
        .bind(status)
        .execute(pool)
        .await
        .expect("insert thread_summary with status");
    }

    #[tokio::test]
    async fn bulk_and_display_check_the_live_snapshot_not_the_proposal() {
        use crate::engine::git_ops::{git_ran_ok, record_hardened};
        let (pool, db) = setup_test_db().await;
        let tid = Uuid::new_v4();
        insert_thread_summary_with_status(&pool, tid, "idle").await;
        let branch = "bulk-readiness";
        let (_tmp, repo, worktree) = crate::test_support::make_repo_and_worktree(branch).await;
        let plan = "docs/plans/example.md";
        std::fs::create_dir_all(worktree.join("docs/plans")).unwrap();
        std::fs::write(worktree.join(plan), "plan").unwrap();
        git_ran_ok(&["add", plan], &worktree).await.unwrap();
        git_ran_ok(&["commit", "-m", "plan"], &worktree)
            .await
            .unwrap();
        let mut row = make_change(Some(tid));
        row.branch_name = branch.into();
        row.repo_root = repo.to_string_lossy().into_owned();
        row.files = vec![plan.into()];
        assert_eq!(
            keep_apply_ready_changes(&pool, vec![row.clone()])
                .await
                .unwrap()
                .len(),
            1
        );

        let plan_sha = branch_head_sha(&repo, branch).await.unwrap();
        record_hardened(&pool, &repo, branch, &plan_sha, HardenTier::Full)
            .await
            .unwrap();
        std::fs::write(worktree.join("code.rs"), "fn work() {}\n").unwrap();
        git_ran_ok(&["add", "code.rs"], &worktree).await.unwrap();
        git_ran_ok(&["commit", "-m", "source"], &worktree)
            .await
            .unwrap();
        assert!(row.hardened, "history stays stamped as hardened");
        assert!(keep_apply_ready_changes(&pool, vec![row.clone()])
            .await
            .unwrap()
            .is_empty());
        enrich_pending_state(&pool, std::slice::from_mut(&mut row))
            .await
            .unwrap();
        assert!(row.needs_hardening());
        assert!(!row.apply_ready());

        let head = branch_head_sha(&repo, branch).await.unwrap();
        record_hardened(&pool, &repo, branch, &head, HardenTier::Full)
            .await
            .unwrap();
        assert_eq!(
            keep_apply_ready_changes(&pool, vec![row])
                .await
                .unwrap()
                .len(),
            1
        );
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn enrich_pending_state_flags_only_live_pending() {
        let (pool, db) = setup_test_db().await;

        let running = Uuid::new_v4();
        let waiting_answer = Uuid::new_v4();
        let idle = Uuid::new_v4();
        let running_but_applied = Uuid::new_v4();
        insert_thread_summary_with_status(&pool, running, "running").await;
        insert_thread_summary_with_status(&pool, waiting_answer, "waiting_for_user_answer").await;
        insert_thread_summary_with_status(&pool, idle, "idle").await;
        insert_thread_summary_with_status(&pool, running_but_applied, "running").await;

        let mut changes = vec![
            make_change(Some(running)),
            make_change(Some(waiting_answer)),
            make_change(Some(idle)),
            make_change(None),
            {
                let mut c = make_change(Some(running_but_applied));
                c.state = ChangeStatusData::Applied(MergeShas::default());
                c
            },
        ];

        enrich_pending_state(&pool, &mut changes)
            .await
            .expect("enrich");

        assert!(unsettled(&changes[0]), "running thread blocks apply");
        assert!(
            unsettled(&changes[1]),
            "waiting-for-answer thread blocks apply"
        );
        assert!(!unsettled(&changes[2]), "idle thread allows apply");
        assert!(!unsettled(&changes[3]), "no thread_id stays false");
        assert!(
            !unsettled(&changes[4]),
            "already-applied change is never flagged even if its thread is running"
        );

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn only_a_live_event_wait_parks_an_idle_threads_change() {
        let (pool, db) = setup_test_db().await;

        let watching = Uuid::new_v4();
        let with_child = Uuid::new_v4();
        let settled = Uuid::new_v4();
        for tid in [watching, with_child, settled] {
            insert_thread_summary_with_status(&pool, tid, "idle").await;
            sqlx::query(
                "UPDATE thread_summaries SET coding_agent_kind = 'app' WHERE thread_id = $1",
            )
            .bind(tid)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("UPDATE thread_summaries SET live_event_wait_count = 1 WHERE thread_id = $1")
            .bind(watching)
            .execute(&pool)
            .await
            .expect("arm a wait");
        sqlx::query("UPDATE thread_summaries SET active_children_count = 1 WHERE thread_id = $1")
            .bind(with_child)
            .execute(&pool)
            .await
            .expect("give it a child");

        let mut changes = vec![
            make_change(Some(watching)),
            make_change(Some(with_child)),
            make_change(Some(settled)),
        ];
        enrich_pending_state(&pool, &mut changes)
            .await
            .expect("enrich");

        assert!(unsettled(&changes[0]), "a live event wait blocks apply");
        assert!(
            !unsettled(&changes[1]),
            "an active child alone does not block apply"
        );
        assert!(
            !unsettled(&changes[2]),
            "a settled idle thread still allows apply"
        );

        let kept = keep_apply_ready_changes(&pool, changes)
            .await
            .expect("filter");
        let kept_threads: Vec<_> = kept.iter().map(|c| c.thread_id).collect();
        assert_eq!(kept_threads, vec![Some(with_child), Some(settled)]);

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_paused_thread_is_settling_even_when_nothing_is_unsettled() {
        let (pool, db) = setup_test_db().await;

        let paused = Uuid::new_v4();
        insert_thread_summary_with_status(&pool, paused, "paused").await;
        mark_coding_agent(&pool, paused).await;

        let mut changes = vec![make_change(Some(paused))];
        enrich_pending_state(&pool, &mut changes)
            .await
            .expect("enrich");

        assert!(
            !unsettled(&changes[0]),
            "a paused thread is not mid-turn, so Apply stays offered"
        );
        assert!(
            settling(&changes[0]),
            "a standing apply on a paused thread still has a settle to wait for"
        );

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_thread_watching_an_event_is_unsettled_and_settling() {
        let (pool, db) = setup_test_db().await;

        let watching = Uuid::new_v4();
        insert_thread_summary_with_status(&pool, watching, "idle").await;
        mark_coding_agent(&pool, watching).await;
        sqlx::query("UPDATE thread_summaries SET live_event_wait_count = 1 WHERE thread_id = $1")
            .bind(watching)
            .execute(&pool)
            .await
            .expect("arm a wait");

        let mut changes = vec![make_change(Some(watching))];
        enrich_pending_state(&pool, &mut changes)
            .await
            .expect("enrich");

        assert!(unsettled(&changes[0]), "a live event wait blocks apply");
        assert!(
            settling(&changes[0]),
            "a standing apply waits through the wait"
        );

        teardown_test_db(&db).await;
    }

    async fn thread_event(
        pool: &PgPool,
        thread_id: Uuid,
        event_type: &str,
        payload: serde_json::Value,
        ago_secs: f64,
    ) {
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, created, thread_id, aggregate, aggregate_id) \
             VALUES ($1, $2, $3, now() - make_interval(secs => $4), $5, 'thread', $6)",
        )
        .bind(Uuid::new_v4())
        .bind(event_type)
        .bind(payload)
        .bind(ago_secs)
        .bind(thread_id)
        .bind(thread_id.to_string())
        .execute(pool)
        .await
        .expect("insert event");
    }

    #[tokio::test]
    async fn a_pending_change_reports_when_its_slow_phase_began() {
        let (pool, db) = setup_test_db().await;
        let (conflicting, hardening, idle) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        insert_thread_summary_with_status(&pool, conflicting, "running").await;
        let mut changes = vec![
            make_change(Some(conflicting)),
            make_change(Some(hardening)),
            make_change(Some(idle)),
        ];
        let conflict_payload = serde_json::json!({ "change_id": changes[0].id.to_string() });
        thread_event(
            &pool,
            conflicting,
            "MissingHardeningDetected",
            serde_json::json!({}),
            900.0,
        )
        .await;
        thread_event(
            &pool,
            conflicting,
            "ChangeHardened",
            serde_json::json!({}),
            700.0,
        )
        .await;
        thread_event(
            &pool,
            conflicting,
            "MergeConflictDetected",
            conflict_payload,
            600.0,
        )
        .await;
        thread_event(
            &pool,
            hardening,
            "MissingHardeningDetected",
            serde_json::json!({}),
            120.0,
        )
        .await;

        enrich_pending_state(&pool, &mut changes)
            .await
            .expect("enrich");

        let age = |c: &Change| {
            c.apply_outlook()
                .and_then(|a| a.phase_started_at)
                .map(|at| (chrono::Utc::now() - at).num_seconds())
        };
        assert!(
            matches!(age(&changes[0]), Some(550..=700)),
            "conflict began 10 min ago: {:?}",
            age(&changes[0])
        );
        assert!(
            matches!(age(&changes[1]), Some(70..=220)),
            "hardening began 2 min ago: {:?}",
            age(&changes[1])
        );
        assert_eq!(age(&changes[2]), None, "nothing slow is running");
        for change in &changes {
            assert_eq!(
                change.apply_outlook().map(|a| a.predicted_conflict),
                Some(ConflictPrediction::Unknown),
                "/repo is no repository, so the probe cannot answer"
            );
        }

        sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
            .bind(conflicting)
            .execute(&pool)
            .await
            .expect("finish the thread");
        enrich_pending_state(&pool, &mut changes)
            .await
            .expect("enrich again");
        assert_eq!(
            age(&changes[0]),
            None,
            "a stale pairing has no running phase"
        );

        teardown_test_db(&db).await;
    }

    async fn mark_coding_agent(pool: &PgPool, thread_id: Uuid) {
        sqlx::query("UPDATE thread_summaries SET is_coding_agent = TRUE WHERE thread_id = $1")
            .bind(thread_id)
            .execute(pool)
            .await
            .expect("mark it a coding-agent thread");
    }

    #[tokio::test]
    async fn enrich_thread_titles_populates_from_summaries() {
        let (pool, db) = setup_test_db().await;

        let with_title = Uuid::new_v4();
        let no_title = Uuid::new_v4();
        insert_thread_summary(&pool, with_title, "Refactor auth").await;

        let mut changes = vec![
            make_change(Some(with_title)),
            make_change(Some(no_title)),
            make_change(None),
        ];

        enrich_thread_titles(&pool, &mut changes)
            .await
            .expect("enrich");

        assert_eq!(changes[0].thread_title.as_deref(), Some("Refactor auth"));
        assert_eq!(
            changes[1].thread_title, None,
            "thread without summary stays None"
        );
        assert_eq!(changes[2].thread_title, None, "no thread_id stays None");

        let mut empty: Vec<Change> = vec![];
        enrich_thread_titles(&pool, &mut empty)
            .await
            .expect("empty no-op");

        teardown_test_db(&db).await;
    }

    #[test]
    fn drop_empty_changes_removes_only_empty_pending_rows() {
        let mut normal = make_change(None);
        normal.file_count = 2;

        let mut emptied = make_change(None);
        emptied.file_count = 0;

        let mut applied_zero = make_change(None);
        applied_zero.file_count = 0;
        applied_zero.state = ChangeStatusData::Applied(MergeShas::default());

        let (normal_id, applied_id) = (normal.id, applied_zero.id);
        let kept = drop_empty_changes(vec![normal, emptied, applied_zero]);
        let kept_ids: Vec<_> = kept.iter().map(|c| c.id).collect();
        assert_eq!(kept_ids, vec![normal_id, applied_id]);
    }

    #[test]
    fn drop_applying_changes_removes_only_the_named_ids() {
        let (a, b, c) = (make_change(None), make_change(None), make_change(None));
        let (a_id, c_id) = (a.id, c.id);
        let applying = std::collections::HashSet::from([b.id]);
        let kept: Vec<_> = drop_applying_changes(vec![a, b, c], &applying)
            .iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(kept, vec![a_id, c_id]);
    }

    #[test]
    fn is_empty_pending_change_is_scoped_to_pending() {
        let mut c = make_change(None);
        c.file_count = 0;
        assert!(is_empty_pending_change(&c));
        c.state = ChangeStatusData::Discarded;
        assert!(
            !is_empty_pending_change(&c),
            "only a pending change can be refused an Apply"
        );
    }

    #[test]
    fn every_change_status_round_trips_through_its_wire_string() {
        let wire: Vec<&str> = ChangeStatus::ALL.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            wire,
            [
                "pending",
                "set_aside",
                "applied",
                "discarded",
                "reverted",
                "withdrawn"
            ]
        );
        for status in ChangeStatus::ALL {
            assert_eq!(status.as_str().parse::<ChangeStatus>(), Ok(status));
            let json = serde_json::to_string(&status).unwrap();
            assert_eq!(json, format!("\"{}\"", status.as_str()));
            assert_eq!(serde_json::from_str::<ChangeStatus>(&json).unwrap(), status);
        }
    }

    #[test]
    fn an_unknown_change_status_is_an_error() {
        assert!("bogus".parse::<ChangeStatus>().is_err());
        assert!("Pending".parse::<ChangeStatus>().is_err());
        assert!(serde_json::from_str::<ChangeStatus>("\"bogus\"").is_err());
    }

    async fn insert_raw_change(pool: &PgPool, status: &str, merge_path: Option<&str>) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO changes (id, request_id, branch_name, repo_root, status, merge_worktree_path) \
             VALUES ($1, $2, $3, '/repo', $4, $5)",
        )
        .bind(id)
        .bind(Uuid::new_v4())
        .bind(format!("b-{id}"))
        .bind(status)
        .bind(merge_path)
        .execute(pool)
        .await
        .expect("insert raw change");
        id
    }

    #[tokio::test]
    async fn unresolved_change_branches_skip_applied_and_discarded_work() {
        let (pool, db) = setup_test_db().await;
        let mut kept = Vec::new();
        for status in ChangeStatus::ALL {
            let id = insert_raw_change(&pool, status.as_str(), None).await;
            if UNRESOLVED_STATUSES.contains(&status) {
                kept.push(("/repo".to_string(), format!("b-{id}")));
            }
        }
        kept.sort();
        assert_eq!(unresolved_change_branches(&pool).await.unwrap(), kept);
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn every_change_status_round_trips_through_postgres() {
        let (pool, db) = setup_test_db().await;
        for status in ChangeStatus::ALL {
            let (decoded, text): (ChangeStatus, String) =
                sqlx::query_as("SELECT $1::text, $1::text")
                    .bind(status)
                    .fetch_one(&pool)
                    .await
                    .expect("round trip");
            assert_eq!(decoded, status);
            assert_eq!(text, status.as_str());
        }
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_row_with_an_unknown_status_fails_to_load() {
        let (pool, db) = setup_test_db().await;
        let id = insert_raw_change(&pool, "bogus", None).await;
        let proj = crate::core::changes_projection::ChangesProjection::new(pool.clone());
        let err = proj
            .get_by_id(id)
            .await
            .expect_err("bogus status must not load");
        assert!(err.to_string().contains("bogus"), "{err}");
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn half_a_merge_worktree_is_rejected_at_the_boundary() {
        let (pool, db) = setup_test_db().await;
        let id = insert_raw_change(&pool, "pending", Some("/tmp/wt")).await;
        let proj = crate::core::changes_projection::ChangesProjection::new(pool.clone());
        let err = proj
            .get_by_id(id)
            .await
            .expect_err("half a pair must not load");
        assert!(err.to_string().contains("half a merge worktree"), "{err}");
        teardown_test_db(&db).await;
    }

    #[test]
    fn resolving_conflict_needs_a_thread_that_has_not_finished() {
        assert!(!PendingThreadState::new(false, false, true).resolving_conflict());
        assert!(PendingThreadState::new(true, false, true).resolving_conflict());
        assert!(PendingThreadState::new(false, true, true).resolving_conflict());
        assert!(!PendingThreadState::new(true, true, false).resolving_conflict());
    }

    fn fixed_change(state: ChangeStatusData) -> Change {
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        Change {
            id: Uuid::from_u128(1),
            request_id: Uuid::from_u128(2),
            thread_id: Some(Uuid::from_u128(3)),
            branch_name: "b".into(),
            repo_root: "/repo".into(),
            description: "d".into(),
            file_count: 1,
            files: vec!["a.rs".into()],
            requires_restart: false,
            state,
            created_at: at("2026-01-02T03:04:05Z"),
            resolved_at: None,
            hardened: true,
            thread_title: Some("T".into()),
            commits: vec!["c".into()],
            summary: Some("S".into()),
            incomplete: false,
        }
    }

    const IDS: &str = r#""id":"00000000-0000-0000-0000-000000000001","request_id":"00000000-0000-0000-0000-000000000002","thread_id":"00000000-0000-0000-0000-000000000003""#;
    const HEAD: &str = r#""branch_name":"b","repo_root":"/repo","description":"d","file_count":1,"files":["a.rs"],"requires_restart":false"#;

    #[test]
    fn a_pending_change_serializes_to_the_flat_wire_shape() {
        let change = fixed_change(ChangeStatusData::Pending {
            merge: Some(MergeWorktree {
                path: "/tmp/wt".into(),
                temp_branch: "merge-tmp/x".into(),
            }),
            thread: PendingThreadState::new(true, true, true),
            apply: PendingApplyOutlook {
                phase_started_at: Some(
                    chrono::DateTime::parse_from_rfc3339("2026-01-02T03:10:00Z")
                        .unwrap()
                        .with_timezone(&chrono::Utc),
                ),
                predicted_conflict: ConflictPrediction::Conflict,
                hardening_satisfied: true,
            },
        });
        let expected = format!(
            r#"{{{IDS},{HEAD},"status":"pending","created_at":"2026-01-02T03:04:05Z","resolved_at":null,"merge_worktree_path":"/tmp/wt","merge_temp_branch":"merge-tmp/x","hardened":true,"pre_merge_sha":null,"post_merge_sha":null,"thread_title":"T","commits":["c"],"summary":"S","incomplete":false,"thread_unsettled":true,"thread_settling":true,"resolving_conflict":true,"apply_phase_started_at":"2026-01-02T03:10:00Z","predicted_conflict":"conflict","needs_hardening":false,"apply_ready":false}}"#
        );
        assert_eq!(serde_json::to_string(&change).unwrap(), expected);
    }

    #[test]
    fn an_applied_change_serializes_to_the_flat_wire_shape() {
        let change = fixed_change(ChangeStatusData::Applied(MergeShas {
            pre: Some("aaa".into()),
            post: Some("bbb".into()),
        }));
        let expected = format!(
            r#"{{{IDS},{HEAD},"status":"applied","created_at":"2026-01-02T03:04:05Z","resolved_at":null,"merge_worktree_path":null,"merge_temp_branch":null,"hardened":true,"pre_merge_sha":"aaa","post_merge_sha":"bbb","thread_title":"T","commits":["c"],"summary":"S","incomplete":false,"thread_unsettled":false,"thread_settling":false,"resolving_conflict":false,"apply_phase_started_at":null,"predicted_conflict":null,"needs_hardening":false,"apply_ready":false}}"#
        );
        assert_eq!(serde_json::to_string(&change).unwrap(), expected);
    }
}
