use super::super::change_ops::{emit_change_withdrawn, emit_proposal_withheld};
use super::super::event_bus::EventBus;
use super::super::git_ops::{
    branch_head_sha, default_local_branch, describe_branch_changes, files_require_restart,
    main_worktree, proposal_files_for_branch, worktrees_dir,
};
use super::super::thread_events::{
    EngineReason, EventChannel, EventMeta, MessageOrigin, ThreadEvent, UnproposedReason,
};
use super::super::thread_lifecycle::ChangeStateKind;
use super::helpers::*;
use crate::engine::session_queries::change_description_fallback;
use crate::engine::session_queries::{deterministic_worktree_path, resolve_worktree_path};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// INVARIANT: Re-emit `CodingAgentPermissionResolved` for every persisted
/// `CodingAgentPermissionRequest` that has no paired resolution.
///
/// `pending_agent_permission` lives only in memory, so any Claude Code subprocess that
/// was blocked on a permission card before an engine restart is dead — the
/// MCP HTTP request was severed, the in-memory waiter is gone, and any
/// subsequent click on the (still rendered) PermissionCard hits a 404 from
/// `submit_mcp_consent`. Emitting the resolution clears the card buttons
/// (the projection flips status from `waiting_for_user_answer` back to
/// `running`); the follow-up `orphan running → idle` reset in `main.rs`
/// then settles the thread to `idle` since no live CC owns it.
pub async fn recover_orphan_cc_permission_requests(
    pool: &sqlx::PgPool,
    event_bus: &crate::engine::event_bus::EventBus,
) {
    let rows: Vec<(Uuid, String)> = match sqlx::query_as(
        "SELECT e.thread_id, e.payload->>'request_id' AS request_id \
         FROM events e \
         WHERE e.event_type = 'CodingAgentPermissionRequest' \
           AND e.thread_id IS NOT NULL \
           AND NOT EXISTS ( \
             SELECT 1 FROM events r \
             WHERE r.event_type = 'CodingAgentPermissionResolved' \
               AND r.payload->>'request_id' = e.payload->>'request_id' \
           )",
    )
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            log_legacy!("[Recovery] orphan CC permission query failed: {}", e);
            return;
        }
    };

    if rows.is_empty() {
        return;
    }

    log_legacy!(
        "[Recovery] Auto-resolving {} orphan CC permission request(s) (Claude Code session gone after restart)",
        rows.len()
    );

    for (thread_id, request_id) in rows {
        crate::engine::agent_permission::emit_coding_agent_permission_resolved(
            event_bus,
            thread_id,
            request_id,
            false,
            Some(crate::engine::agent_permission::RESTART_CLOSED_REASON.to_string()),
            crate::engine::thread_events::CardGrant::NotAsked,
            None,
            EventMeta::NONE,
            "[Recovery] CodingAgentPermissionResolved (orphan)",
        )
        .await;
    }
}

pub(crate) fn lost_session_worktree_path(
    workspace_path: &Path,
    branch_thread_id: Option<Uuid>,
) -> PathBuf {
    match branch_thread_id {
        Some(thread_id) => deterministic_worktree_path(workspace_path, thread_id),
        None => {
            let wt_id = Uuid::new_v4().as_simple().to_string();
            worktrees_dir(workspace_path).join(format!("cc-{}", wt_id))
        }
    }
}

pub(crate) async fn reconcile_thread_branch_work(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    repo_root: &Path,
    branch_name: &str,
    worktree_path: &Path,
) {
    if !worktree_path.exists() {
        if let Err(e) = sqlx::query(&format!(
            "UPDATE thread_summaries SET {} WHERE thread_id = $1",
            crate::engine::event_bus::branch_work_sql("FALSE")
        ))
        .bind(thread_id)
        .execute(pool)
        .await
        {
            log_legacy!(
                "[Recovery] Failed to clear the branch work for thread {} (missing worktree {}): {}",
                thread_id,
                worktree_path.display(),
                e
            );
        }
        return;
    }
    crate::engine::session_seed::seed_branch_work(pool, thread_id, repo_root, branch_name).await;
}

/// INVARIANT: Engine-startup sweep that walks every active CC thread in
/// `thread_summaries` and reconciles its branch work with on-disk git
/// state. Must run BEFORE the HTTP server starts accepting frontend
/// connections — a frontend that hits a stale projection sees the wrong
/// WaitingBanner Diff button state.
///
/// Why this exists: live updates to the branch work flow through the
/// `ChangeProposed` / `ChangeApplied` / `ChangeDiscarded` / `ThreadArchived`
/// projection handlers, fed by the per-commit `curl` call from the
/// post-commit hook installed in every CC worktree. That `curl` call
/// trails `|| true` — if the engine is down at commit time, the
/// `ChangeProposed` event never lands and the projection stays at its
/// pre-commit value. On engine restart, this sweep reconciles every active
/// CC thread against on-disk git state so the Diff button reflects reality
/// before the first SSE connection.
///
/// The enumeration filters on `is_coding_agent=true AND state='active' AND
/// archive_state!='archived'`. Discarded and archived threads are
/// intentionally skipped — `ThreadArchived` already clears
/// the branch work via its projection handler, and discarded threads
/// were never user-active. The archive filter is on `archive_state` (not
/// `state`) because the state↔archive_state collapse left archived rows
/// carrying `state='active'`. External-repo CC threads are included (the
/// single-signal Diff button design treats them as first-class — they get
/// the Diff signal, just no Apply path).
///
/// Threads reconcile concurrently, up to [`RECOVERY_GIT_CONCURRENCY`]. Each
/// one writes only its own row, and the sweep runs before the HTTP bind, so
/// its git calls sit directly on the boot splash.
///
/// `lucidos_repo_root` is the main Lucidos repo path used for CC threads not
/// bound to an external repo (`cc_repo_id IS NULL`). Tests inject a temp
/// repo here; the engine boot path passes
/// `crate::engine::git_ops::main_worktree().await`.
pub(crate) async fn refresh_branch_work_for_active_cc_threads(
    pool: &sqlx::PgPool,
    workspace_path: &Path,
    lucidos_repo_root: &Path,
) {
    let mut repo_root_by_id: std::collections::HashMap<String, PathBuf> =
        std::collections::HashMap::new();
    match crate::core::repositories::RepositoryStore::list(pool).await {
        Ok(repos) => {
            for repo in repos {
                repo_root_by_id.insert(repo.id.to_string(), PathBuf::from(repo.path));
            }
        }
        Err(e) => {
            log_legacy!(
                "[Recovery] Failed to list repositories for the branch-work sweep: {}",
                e
            );
        }
    }

    #[derive(sqlx::FromRow)]
    struct ActiveCcThread {
        thread_id: Uuid,
        cc_repo_id: Option<String>,
        coding_agent_kind: Option<String>,
    }

    let active_threads: Vec<ActiveCcThread> = match sqlx::query_as(
        "SELECT thread_id, cc_repo_id, coding_agent_kind FROM thread_summaries \
         WHERE is_coding_agent = TRUE AND state = 'active' \
           AND archive_state != 'archived'",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log_legacy!(
                "[Recovery] Failed to enumerate active CC threads for the branch-work sweep: {}",
                e
            );
            return;
        }
    };

    if active_threads.is_empty() {
        return;
    }

    let total = active_threads.len();
    let started = std::time::Instant::now();

    let outcomes: Vec<HasDiffOutcome> = {
        use futures::StreamExt;
        futures::stream::iter(active_threads.into_iter().map(|thread| {
            reconcile_one_active_thread(
                pool,
                workspace_path,
                lucidos_repo_root,
                &repo_root_by_id,
                thread.thread_id,
                thread.cc_repo_id,
                thread.coding_agent_kind,
            )
        }))
        .buffer_unordered(RECOVERY_GIT_CONCURRENCY)
        .collect()
        .await
    };
    let count = |wanted: HasDiffOutcome| outcomes.iter().filter(|o| **o == wanted).count();
    let missing_worktree = count(HasDiffOutcome::VisitedMissingWorktree);
    let visited = count(HasDiffOutcome::Visited) + missing_worktree;
    let skipped_no_branch = count(HasDiffOutcome::NoBranch);

    log_legacy!(
        "[Recovery] branch-work sweep: visited {}/{} active CC threads ({} skipped (no branch), {} missing worktree, {}ms)",
        visited,
        total,
        skipped_no_branch,
        missing_worktree,
        started.elapsed().as_millis()
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HasDiffOutcome {
    Visited,
    VisitedMissingWorktree,
    NoBranch,
    LookupFailed,
}

async fn reconcile_one_active_thread(
    pool: &sqlx::PgPool,
    workspace_path: &Path,
    lucidos_repo_root: &Path,
    repo_root_by_id: &std::collections::HashMap<String, PathBuf>,
    thread_id: Uuid,
    cc_repo_id: Option<String>,
    coding_agent_kind: Option<String>,
) -> HasDiffOutcome {
    let branch: Option<String> = match sqlx::query_scalar(
        "SELECT payload->>'branch' FROM events \
         WHERE event_type = 'SessionStarted' AND thread_id = $1 \
           AND payload->>'branch' IS NOT NULL AND payload->>'branch' != '' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    {
        Ok(b) => b,
        Err(e) => {
            log_legacy!(
                "[Recovery] Failed to look up branch for thread {} during the branch-work sweep: {}",
                thread_id,
                e
            );
            return HasDiffOutcome::LookupFailed;
        }
    };

    let branch_name = match branch {
        Some(b) => b,
        None => {
            log_legacy!(
                "[Recovery WARN] active CC thread {} has no SessionStarted with branch: projection invariant violated, skipping",
                thread_id
            );
            return HasDiffOutcome::NoBranch;
        }
    };

    let repo_root = if coding_agent_kind.as_deref() == Some("app") {
        workspace_path.to_path_buf()
    } else {
        match cc_repo_id.as_deref() {
            Some(rid) => repo_root_by_id.get(rid).cloned().unwrap_or_else(|| {
                log_legacy!(
                    "[Recovery WARN] cc_repo_id {} not found in repositories map for thread {}; falling back to lucidos_repo_root",
                    rid,
                    thread_id
                );
                lucidos_repo_root.to_path_buf()
            }),
            None => lucidos_repo_root.to_path_buf(),
        }
    };

    let worktree_path = resolve_worktree_path(
        pool,
        thread_id,
        workspace_path,
        &repo_root,
        Some(&branch_name),
    )
    .await;
    let worktree_missing = !worktree_path.exists();

    reconcile_thread_branch_work(pool, thread_id, &repo_root, &branch_name, &worktree_path).await;
    if worktree_missing {
        HasDiffOutcome::VisitedMissingWorktree
    } else {
        HasDiffOutcome::Visited
    }
}

pub async fn refresh_branch_work_on_startup(pool: &sqlx::PgPool, workspace_path: &Path) {
    let lucidos_repo_root = main_worktree().await;
    refresh_branch_work_for_active_cc_threads(pool, workspace_path, &lucidos_repo_root).await;
}

pub async fn propose_held_back_changes_on_startup(
    pool: &sqlx::PgPool,
    event_bus: &EventBus,
    workspace_path: &Path,
) {
    let thread_ids = select_unproposed_idle_cc_threads(pool).await;
    if thread_ids.is_empty() {
        return;
    }
    let lucidos_repo_root = main_worktree().await;
    propose_held_back_changes_on_startup_with_roots(
        pool,
        event_bus,
        &lucidos_repo_root,
        workspace_path,
        &thread_ids,
    )
    .await;
}

pub async fn withdraw_incomplete_pending_changes_on_startup(
    pool: &sqlx::PgPool,
    event_bus: &EventBus,
) {
    type IncompleteRow = (Uuid, Option<Uuid>, String, Vec<String>);
    let rows: Vec<IncompleteRow> = match sqlx::query_as(
        "SELECT id, thread_id, branch_name, files FROM changes \
         WHERE status = $1 AND incomplete",
    )
    .bind(crate::core::changes::ChangeStatus::Pending)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log_legacy!(
                "[Recovery] Failed to list incomplete pending changes: {}",
                e
            );
            return;
        }
    };
    for (change_id, thread_id, branch_name, files) in rows {
        let Some(thread_id) = thread_id else { continue };
        log_legacy!(
            "[Recovery] Withdrawing incomplete change {} on branch {}",
            change_id,
            branch_name
        );
        if let Err(e) = emit_change_withdrawn(
            event_bus,
            thread_id,
            change_id,
            Some(MessageOrigin::engine(EngineReason::OrphanRecovery)),
        )
        .await
        {
            log_legacy!("[Recovery] {}", e);
            continue;
        }
        emit_proposal_withheld(
            event_bus,
            thread_id,
            &branch_name,
            &files,
            UnproposedReason::TurnIncomplete,
            false,
        )
        .await;
    }
}

pub async fn select_unproposed_idle_cc_threads(pool: &sqlx::PgPool) -> Vec<Uuid> {
    match sqlx::query_scalar::<_, Uuid>(
        "SELECT thread_id FROM thread_summaries \
         WHERE is_coding_agent = TRUE \
           AND archive_state != 'archived' \
           AND coding_agent_change_state = $1 \
           AND coding_agent_is_external_repo = FALSE",
    )
    .bind(ChangeStateKind::Unproposed.as_str())
    .fetch_all(pool)
    .await
    {
        Ok(ids) => ids,
        Err(e) => {
            log_legacy!(
                "[Recovery] Failed to select unproposed idle CC threads: {}",
                e
            );
            Vec::new()
        }
    }
}

pub async fn propose_held_back_changes_on_startup_with_roots(
    pool: &sqlx::PgPool,
    event_bus: &EventBus,
    lucidos_repo_root: &Path,
    workspace_path: &Path,
    thread_ids: &[Uuid],
) {
    let started = std::time::Instant::now();
    let mut proposed = 0usize;
    for &thread_id in thread_ids {
        match propose_one_held_back_change(
            pool,
            event_bus,
            lucidos_repo_root,
            workspace_path,
            thread_id,
        )
        .await
        {
            Ok(true) => proposed += 1,
            Ok(false) => {}
            Err(e) => log_legacy!(
                "[Recovery] Failed to propose held-back change for thread {}: {}",
                thread_id,
                e
            ),
        }
    }
    if proposed > 0 {
        log_legacy!(
            "[Recovery] Proposed held-back changes for {}/{} candidate thread(s) in {}ms",
            proposed,
            thread_ids.len(),
            started.elapsed().as_millis()
        );
    }
}

async fn propose_one_held_back_change(
    pool: &sqlx::PgPool,
    event_bus: &EventBus,
    lucidos_repo_root: &Path,
    workspace_path: &Path,
    thread_id: Uuid,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    if crate::engine::landing_lane::lane_batch_of_stale_session(
        pool,
        workspace_path,
        thread_id,
        None,
        false,
    )
    .await?
    .is_some()
    {
        return Ok(false);
    }
    type EligibilityRow = (
        String,
        Option<String>,
        bool,
        bool,
        Option<String>,
        Option<sqlx::types::Json<crate::core::event_hooks::ProposalHookRefusal>>,
    );
    let row: Option<EligibilityRow> = sqlx::query_as(
        "SELECT coding_agent_change_state, coding_agent_unproposed_reason, \
                coding_agent_is_external_repo, live_event_wait_count > 0, \
                coding_agent_kind, proposal_hook_refusal \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    let (change_state, projected_reason, is_external, holds_live_wait, kind, projected_refusal) =
        match row {
            Some(r) => r,
            None => return Ok(false),
        };
    if ChangeStateKind::parse(&change_state) != Some(ChangeStateKind::Unproposed) || is_external {
        return Ok(false);
    }
    let Some(turn_end) = last_turn_end(pool, thread_id).await else {
        return Ok(false);
    };
    if holds_live_wait && turn_end == TurnEnd::Finished {
        return Ok(false);
    }
    let repo_root: &Path = match kind.as_deref() {
        Some("app") => workspace_path,
        _ => lucidos_repo_root,
    };

    let branch: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'branch' FROM events \
         WHERE event_type = 'SessionStarted' AND thread_id = $1 \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    let branch_name = match branch {
        Some(b) if !b.is_empty() => b,
        _ => return Ok(false),
    };
    if crate::engine::git_ops::is_lane_branch(&branch_name) {
        log_legacy!(
            "[Recovery] Skipping held-back lane branch {} for thread {}: the landing lane lands it",
            branch_name,
            thread_id
        );
        return Ok(false);
    }

    if event_bus
        .changes_projection()
        .get_open_by_branch(&branch_name)
        .await?
        .is_some()
    {
        return Ok(false);
    }

    let Some(head) = branch_head_sha(repo_root, &branch_name).await else {
        return Ok(false);
    };
    let changed_files = match proposal_files_for_branch(repo_root, &head).await {
        Some(f) if !f.is_empty() => f,
        _ => return Ok(false),
    };

    let readiness = match turn_end {
        TurnEnd::Unfinished => Err((UnproposedReason::TurnIncomplete, None)),
        TurnEnd::Finished => crate::engine::ports::landing::read_proposal_readiness(
            pool,
            event_bus,
            thread_id,
            repo_root,
            &branch_name,
            &changed_files,
            Some(&head),
        )
        .await
        .map_err(|hold| (UnproposedReason::from(hold), Some(hold))),
    };
    let hardened = match readiness {
        Ok(hardened) => hardened,
        Err((reason, hold)) => {
            if projected_reason.as_deref() == Some(reason.as_str()) {
                return Ok(false);
            }
            if let Some(hold) = hold.filter(|hold| {
                matches!(
                    hold,
                    crate::engine::ports::landing::ProposalHold::Plan(_)
                        | crate::engine::ports::landing::ProposalHold::HardeningMissing
                )
            }) {
                if event_bus
                    .observing_hooks_armed_on("ChangeProposed")
                    .await
                    .unwrap_or(false)
                {
                    let hardened = match hold {
                        crate::engine::ports::landing::ProposalHold::Plan(_) => {
                            crate::engine::git_ops::HardenCertificate::load(
                                pool,
                                repo_root,
                                &branch_name,
                            )
                            .await
                            .is_some_and(|c| {
                                c.covers(&head, crate::engine::git_ops::HardenTier::Full)
                            })
                        }
                        _ => false,
                    };
                    let event = ThreadEvent::ChangeProposed {
                        content: crate::engine::thread_events::ChangeContent::from_files(
                            &changed_files,
                        ),
                        change_id: String::new(),
                        description: None,
                        files: changed_files.clone(),
                        requires_restart: files_require_restart(&changed_files),
                        origin: Some(MessageOrigin::engine(EngineReason::StaleSession)),
                        commit_sha: Some(head.clone()),
                        branch_name: branch_name.clone(),
                        repo_root: repo_root.to_string_lossy().to_string(),
                        hardened,
                        incomplete: false,
                        set_aside: false,
                        path: String::new(),
                        diff: String::new(),
                    };
                    let meta = EventMeta {
                        channel: Some(EventChannel::CODING_AGENT),
                        ..EventMeta::NONE
                    };
                    let pending =
                        crate::core::event_hooks::PendingEvent::of_thread(thread_id, &event, &meta);
                    event_bus
                        .observe_change_hooks(&pending, thread_id, true)
                        .await;
                }
            }
            log_legacy!(
                "[Recovery] Withholding held-back branch {} for thread {}: {}",
                branch_name,
                thread_id,
                reason.as_str()
            );
            emit_proposal_withheld(
                event_bus,
                thread_id,
                &branch_name,
                &changed_files,
                reason,
                false,
            )
            .await;
            return Ok(false);
        }
    };

    let change_id = Uuid::new_v4();
    let requires_restart = files_require_restart(&changed_files);
    let fallback = change_description_fallback(pool, thread_id, &branch_name).await;
    let base = default_local_branch(repo_root).await;
    let log_range = format!("{}..{}", base, head);
    let description = describe_branch_changes(repo_root, &log_range, &fallback, None).await;
    let event = ThreadEvent::ChangeProposed {
        content: crate::engine::thread_events::ChangeContent::from_files(&changed_files),
        change_id: change_id.to_string(),
        description: Some(description),
        files: changed_files.clone(),
        requires_restart,
        origin: Some(MessageOrigin::engine(EngineReason::StaleSession)),
        commit_sha: Some(head),
        branch_name: branch_name.clone(),
        repo_root: repo_root.to_string_lossy().to_string(),
        hardened,
        incomplete: false,
        set_aside: false,
        path: String::new(),
        diff: String::new(),
    };
    let meta = EventMeta {
        channel: Some(EventChannel::CODING_AGENT),
        ..EventMeta::NONE
    };
    let asked = match event_bus
        .ask_hooks_with_built_in_refused(thread_id, &event, &meta, false)
        .await
    {
        Ok(asked) => asked,
        Err(refusal) => {
            log_legacy!(
                "[Recovery] Withholding held-back branch {} for thread {}: {}",
                branch_name,
                thread_id,
                refusal
            );
            if projected_reason.as_deref() != Some(UnproposedReason::HookRefused.as_str())
                || projected_refusal.map(|refusal| refusal.0) != Some(refusal.proposal_refusal())
            {
                crate::engine::ports::landing::emit_refused_proposal(
                    event_bus,
                    thread_id,
                    &branch_name,
                    &changed_files,
                    &refusal,
                )
                .await;
            }
            return Ok(false);
        }
    };
    if let Err(e) = event_bus.emit_asked(asked, thread_id, event, meta).await {
        log_legacy!(
            "[Recovery] ChangeProposed (held-back-on-startup) emit failed for {}: {}",
            thread_id,
            e
        );
    }
    Ok(true)
}

/// INVARIANT: Engine-startup sweep for the mirror of `propose_held_back_changes_on_startup`:
/// a pending change EXISTS but its branch diff has since gone empty.
///
/// The live path reconciles such a row at the next clean idle, which covers the
/// common case (the same session commits the revert). It cannot cover a row
/// that went stale while no session was running — the branch was emptied by an
/// engine-side apply, a hand-run `git` in the worktree, or a session that died
/// before idling. Those rows sit in Review advertising files the Diff button no
/// longer shows (real change `2cc8391f`), so reconcile them before the frontend
/// makes its first SSE connection.
///
/// Reads `repo_root` off each change row rather than guessing a root, so
/// Lucidos-source, app, and external-repo changes are all handled by the same
/// pass. Every per-row decision — pending row exists, git could actually
/// answer, the diff really is empty — belongs to
/// `reconcile_emptied_pending_change`; this function only enumerates and skips
/// the rows that obviously can't need work.
///
/// Deliberately NOT gated on the thread's last turn having ended cleanly (which
/// `propose_one_held_back_change` does check). That gate exists to avoid
/// *surfacing* half-finished work as a new Apply card; here there is no new
/// card — an existing row is being corrected to match committed git state, the
/// same state the Diff button renders. Uncommitted work in a crashed session's
/// worktree is in neither surface, and the next real proposal restores the file
/// list.
///
/// Rows reconcile concurrently. Each is its own change, because one branch has
/// at most one open change (`idx_changes_unique_open_branch`).
pub async fn reconcile_emptied_changes_on_startup(engine: &crate::engine::LucidosEngine) {
    let started = std::time::Instant::now();
    let pending = match engine.changes().list_pending().await {
        Ok(p) => p,
        Err(e) => {
            log_legacy!(
                "[Recovery] emptied-change sweep: list_pending: {}, skipping",
                e
            );
            return;
        }
    };
    let to_check = pending
        .into_iter()
        .filter(|change| change.file_count != 0 || change.requires_restart)
        .filter_map(|change| Some((change.thread_id?, change)));
    for_each_recovering(to_check, |(thread_id, change)| async move {
        engine
            .reconcile_emptied_pending_change(
                thread_id,
                Path::new(&change.repo_root),
                &change.branch_name,
            )
            .await;
    })
    .await;
    log_legacy!(
        "[Recovery] emptied-change sweep finished in {}ms",
        started.elapsed().as_millis()
    );
}
