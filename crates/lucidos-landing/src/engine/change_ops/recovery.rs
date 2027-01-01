use super::*;
use crate::engine::git_ops::{
    branch_head_sha, find_worktree_for_branch, worktree_dirtiness, GitAnswer, WorktreeLookup,
};
use crate::engine::restore_boot_settlement::{
    open_apply_requests, settle_restored_applies, APPLY_INTERRUPTED_BRANCH_CHANGED,
    APPLY_INTERRUPTED_HOOK_ARMED, APPLY_INTERRUPTED_THREAD_WORKING, APPLY_INTERRUPTED_TWICE,
};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::task::JoinHandle;

async fn persisted_batch_changes(
    pool: &sqlx::PgPool,
    change_ids: &[Uuid],
) -> Result<HashSet<Uuid>, sqlx::Error> {
    if change_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let owned: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT DISTINCT cid \
         FROM apply_all_batches, unnest(change_ids) AS cid \
         WHERE cid = ANY($1)",
    )
    .bind(change_ids)
    .fetch_all(pool)
    .await?;
    Ok(owned.into_iter().map(|(id,)| id).collect())
}

/// INVARIANT: Fail closed when git cannot confirm the branch head or worktree
/// cleanliness. A resume must never land a commit the owner did not request.
pub(super) async fn branch_matches_requested_commit(
    repo_root: &Path,
    branch_name: &str,
    expected_sha: Option<&str>,
) -> bool {
    let Some(expected) = expected_sha.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(current) = branch_head_sha(repo_root, branch_name).await else {
        return false;
    };
    if current != expected {
        return false;
    }
    match find_worktree_for_branch(repo_root, branch_name).await {
        WorktreeLookup::NotFound => true,
        WorktreeLookup::Found(wt) => matches!(worktree_dirtiness(&wt).await, GitAnswer::No),
        WorktreeLookup::Unknown => false,
    }
}

impl LandingServiceImpl {
    /// INVARIANT: Recover tracked Apply requests that a restart cut off before
    /// any outcome event was written. Runs after Apply All and lane recovery,
    /// and before standing applies and switch resumes.
    pub async fn recover_interrupted_applies(self: &Arc<Self>) {
        let _ = self.recover_interrupted_applies_handles().await;
    }

    pub(crate) async fn recover_interrupted_applies_handles(
        self: &Arc<Self>,
    ) -> Vec<JoinHandle<()>> {
        if let Err(e) = settle_restored_applies(self.pool(), &self.event_bus).await {
            log_legacy!(
                "[Changes] interrupted apply recovery: restore settlement failed: {}",
                e
            );
            return Vec::new();
        }
        let open = match open_apply_requests(self.pool(), None).await {
            Ok(rows) => rows,
            Err(e) => {
                log_legacy!("[Changes] interrupted apply recovery query failed: {}", e);
                return Vec::new();
            }
        };
        if open.is_empty() {
            return Vec::new();
        }

        let change_ids: Vec<Uuid> = open.iter().map(|r| r.change_id).collect();
        let laned =
            match crate::engine::landing_lane::lane_held_changes(self.pool(), &change_ids).await {
                Ok(held) => held,
                Err(e) => {
                    log_legacy!(
                        "[Changes] interrupted apply recovery: lane lookup failed: {}",
                        e
                    );
                    return Vec::new();
                }
            };
        let persisted_batches = match persisted_batch_changes(self.pool(), &change_ids).await {
            Ok(owned) => owned,
            Err(e) => {
                log_legacy!(
                    "[Changes] interrupted apply recovery: batch lookup failed: {}",
                    e
                );
                return Vec::new();
            }
        };

        let mut handles = Vec::new();
        let mut emitted_failure = false;

        for req in open {
            let change = match self.changes().get_by_id(req.change_id).await {
                Ok(Some(c)) if c.is_pending() => c,
                Ok(_) => continue,
                Err(e) => {
                    log_legacy!(
                        "[Changes] interrupted apply recovery: change lookup for {} failed: {}",
                        req.change_id,
                        e
                    );
                    continue;
                }
            };

            if laned.contains(&req.change_id)
                || persisted_batches.contains(&req.change_id)
                || self
                    .state
                    .apply_all_batches
                    .lock()
                    .await
                    .batch_for_change(req.change_id)
                    .is_some()
            {
                continue;
            }

            let engine = self.engine();
            let resume_queued = engine.switch_resume_queued(req.thread_id);
            let session_running = engine.is_agent_running_for(req.thread_id).await;
            if self
                .merge_ownership_for_change(req.thread_id, req.change_id)
                .await
                == MergeOwnership::ResolverOwnsIt
                || ((resume_queued || session_running)
                    && self
                        .conflict_pairing_open_or_unknown(req.thread_id, req.change_id)
                        .await
                        != Some(false))
            {
                continue;
            }

            if req.attempt >= 2 {
                self.emit_apply_failed(
                    req.thread_id,
                    req.change_id,
                    APPLY_INTERRUPTED_TWICE,
                    None,
                    None,
                )
                .await;
                emitted_failure = true;
                continue;
            }

            let apply_hook_armed = match self.event_bus.hooks_armed_on("ChangeApplyRequested").await
            {
                Ok(armed) => armed,
                Err(e) => {
                    log_legacy!(
                        "[Changes] interrupted apply recovery: hook lookup for {} failed: {}",
                        req.change_id,
                        e
                    );
                    true
                }
            };
            if apply_hook_armed {
                self.emit_apply_failed(
                    req.thread_id,
                    req.change_id,
                    APPLY_INTERRUPTED_HOOK_ARMED,
                    None,
                    None,
                )
                .await;
                emitted_failure = true;
                continue;
            }

            let parked_on_question =
                match crate::engine::question_park_sql::thread_parked_on_question(
                    self.pool(),
                    req.thread_id,
                )
                .await
                {
                    Ok(parked) => parked,
                    Err(e) => {
                        log_legacy!(
                        "[Changes] interrupted apply recovery: question-park lookup for {} failed: {}",
                        req.thread_id,
                        e
                    );
                        true
                    }
                };
            if resume_queued || session_running || parked_on_question {
                self.emit_apply_failed(
                    req.thread_id,
                    req.change_id,
                    APPLY_INTERRUPTED_THREAD_WORKING,
                    None,
                    None,
                )
                .await;
                emitted_failure = true;
                continue;
            }

            let repo_root = Path::new(&change.repo_root);
            if !branch_matches_requested_commit(
                repo_root,
                &change.branch_name,
                req.commit_sha.as_deref(),
            )
            .await
            {
                self.emit_apply_failed(
                    req.thread_id,
                    req.change_id,
                    APPLY_INTERRUPTED_BRANCH_CHANGED,
                    None,
                    None,
                )
                .await;
                emitted_failure = true;
                continue;
            }

            let Some(claim) = self.apply_claims.try_claim(req.change_id) else {
                continue;
            };

            let service = Arc::clone(self);
            let change_id = req.change_id;
            let actor = req.actor;
            let expected_commit_sha = req.commit_sha;
            log_legacy!(
                "[Changes] Resuming interrupted Apply for change {} (attempt 2)",
                change_id
            );
            handles.push(tokio::spawn(async move {
                match service
                    .apply_change_with_attempt(
                        change_id,
                        actor,
                        2,
                        Some(claim),
                        expected_commit_sha,
                        None,
                    )
                    .await
                {
                    Ok(_) => {
                        service.broadcast_changes_updated().await;
                    }
                    Err(e) => {
                        log_legacy!(
                            "[Changes] Interrupted Apply recovery for {} failed: {}",
                            change_id,
                            e
                        );
                    }
                }
            }));
        }

        if emitted_failure {
            self.broadcast_changes_updated().await;
        }
        handles
    }
}
