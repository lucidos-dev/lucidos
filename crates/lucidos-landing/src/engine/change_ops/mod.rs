use super::git_ops::{git_cmd, git_ran_ok, WorkspaceRepoLock};
use super::thread_events::MessageOrigin;
use super::LandingServiceImpl;
use std::path::Path;
use uuid::Uuid;

mod apply;
pub use lucidos_engine::engine::change_ops::apply_claim;
mod discard;
mod proposal_hold;
mod propose;
mod recovery;
mod set_aside;

pub use crate::engine::ports::landing::{
    apply_must_harden, bind_in_place_conflict_resolution, branch_moved_since_last_idle,
    change_plan_context, decide_merge_ownership, emit_change_withdrawn, emit_proposal_withheld,
    held_plan, load_apply_kind_context, now_epoch_millis, read_proposal_hold,
    thread_is_external_repo, withhold_handed_off_work, AppliedMerge, ApplyKindContext, HoldReentry,
    LiveSessionInfo, MergeOwnership, PlanFloor, PlanHold, ProposalHold, ProposeChangeInput,
    ProposeOutcome, APPLIED_IN_BROADCAST, CHANGE_APPLIED_ONCE_INDEX,
    MERGE_OWNED_BY_RESOLVER_MESSAGE, SET_ASIDE_APPLY_REFUSAL,
};

#[path = "../change_ops_emitters.rs"]
mod emitters;

impl LandingServiceImpl {
    pub(crate) async fn live_session_info(&self, thread_id: Uuid) -> Option<LiveSessionInfo> {
        self.engine().live_session_info(thread_id).await
    }

    pub async fn maybe_emit_app_ui_refresh(
        &self,
        ctx: &ApplyKindContext,
        files: &[String],
        actor: Option<&MessageOrigin>,
    ) {
        self.engine()
            .maybe_emit_app_ui_refresh(ctx, files, actor)
            .await;
    }

    pub(crate) async fn merge_ownership_for_change(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
    ) -> MergeOwnership {
        self.engine()
            .merge_ownership_for_change(thread_id, change_id)
            .await
    }

    pub async fn merge_ownership_for_thread(&self, thread_id: Uuid) -> MergeOwnership {
        self.engine().merge_ownership_for_thread(thread_id).await
    }

    pub(crate) async fn conflict_pairing_open_or_unknown(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
    ) -> Option<bool> {
        self.engine()
            .conflict_pairing_open_or_unknown(thread_id, change_id)
            .await
    }

    pub async fn bind_session_to_conflict_resolution(&self, thread_id: Uuid, change_id: Uuid) {
        self.engine()
            .bind_session_to_conflict_resolution(thread_id, change_id)
            .await;
    }
}

pub(crate) async fn reset_worktree_to_main_after_apply(
    worktree_path: &Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let status = git_cmd(&["status", "--porcelain"], worktree_path)
        .await
        .map_err(|e| {
            format!(
                "git status failed in worktree {}: {}",
                worktree_path.display(),
                e
            )
        })?;
    if !status.status.success() {
        return Err(format!(
            "git status returned non-zero in worktree {}: {}",
            worktree_path.display(),
            String::from_utf8_lossy(&status.stderr).trim()
        )
        .into());
    }
    let dirty = String::from_utf8_lossy(&status.stdout);
    if !dirty.trim().is_empty() {
        return Err(format!(
            "Worktree {} is dirty after merge — refusing to reset to main. Resolve manually:\n{}",
            worktree_path.display(),
            dirty.trim()
        )
        .into());
    }

    reset_hard_to_main_and_clean(worktree_path).await
}

pub(crate) async fn reset_worktree_to_main_after_discard(
    worktree_path: &Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    reset_hard_to_main_and_clean(worktree_path).await
}

async fn reset_hard_to_main_and_clean(
    worktree_path: &Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let reset = git_cmd(&["reset", "--hard", "main"], worktree_path)
        .await
        .map_err(|e| {
            format!(
                "git reset --hard main failed in worktree {}: {}",
                worktree_path.display(),
                e
            )
        })?;
    if !reset.status.success() {
        return Err(format!(
            "git reset --hard main failed in worktree {}: {}",
            worktree_path.display(),
            String::from_utf8_lossy(&reset.stderr).trim()
        )
        .into());
    }

    // INVARIANT: `git clean -fd` removes untracked files. Untracked-but-gitignored build
    // outputs (`target/`, `node_modules/`) are preserved — `clean -fdx` would
    // touch them, which we don't want.
    let clean = git_cmd(&["clean", "-fd"], worktree_path)
        .await
        .map_err(|e| {
            format!(
                "git clean -fd failed in worktree {}: {}",
                worktree_path.display(),
                e
            )
        })?;
    if !clean.status.success() {
        return Err(format!(
            "git clean -fd failed in worktree {}: {}",
            worktree_path.display(),
            String::from_utf8_lossy(&clean.stderr).trim()
        )
        .into());
    }
    Ok(())
}

pub(crate) async fn revert_with_shas(
    held: &WorkspaceRepoLock,
    repo_root: &Path,
    pre_sha: &str,
    post_sha: &str,
    branch_name: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let log_out = git_cmd(&["log", "--pretty=%P", "-1", post_sha], repo_root)
        .await
        .map_err(|e| format!("cannot read the parents of {}: {}", post_sha, e))?;
    if !log_out.status.success() {
        return Err(format!(
            "cannot read the parents of {}: {}",
            post_sha,
            String::from_utf8_lossy(&log_out.stderr).trim()
        )
        .into());
    }
    let parents: Vec<String> = String::from_utf8_lossy(&log_out.stdout)
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();

    if parents.len() > 1 {
        let parent_num = match parents.iter().position(|p| p == pre_sha) {
            Some(i) => i + 1,
            None => {
                return Err(format!(
                    "pre_merge_sha {} does not match any parent of merge commit {} — \
                 cannot determine which side to revert. Parents: {:?}",
                    &pre_sha[..pre_sha.floor_char_boundary(8)],
                    &post_sha[..post_sha.floor_char_boundary(8)],
                    parents
                        .iter()
                        .map(|p| &p[..p.floor_char_boundary(8)])
                        .collect::<Vec<_>>(),
                )
                .into())
            }
        };
        revert_merge(held, repo_root, post_sha, parent_num).await
    } else {
        let squashed = squash_range(repo_root, pre_sha, post_sha).await?;
        match git_cmd(&["revert", "--no-commit", &squashed], repo_root).await {
            Ok(o) if o.status.success() => {
                let msg = format!("Revert changes from {}", branch_name);
                git_ran_ok(&["commit", "-m", &msg], repo_root)
                    .await
                    .map_err(|e| format!("Failed to commit revert: {}", e).into())
            }
            Ok(o) => {
                let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
                let _ = git_cmd(&["revert", "--abort"], repo_root).await;
                Err(format!("Revert failed (conflicts): {}", stderr).into())
            }
            Err(e) => Err(format!("Revert error: {}", e).into()),
        }
    }
}

/// INVARIANT: Revert exactly one landing merge: the change it landed, and nothing that
/// landed beside it. Its first parent is `main` before the landing.
pub(crate) async fn revert_landing_merge(
    held: &WorkspaceRepoLock,
    repo_root: &Path,
    landing_merge_sha: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    revert_merge(held, repo_root, landing_merge_sha, 1).await
}

async fn revert_merge(
    _held: &WorkspaceRepoLock,
    repo_root: &Path,
    merge_sha: &str,
    parent_num: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let parent = parent_num.to_string();
    match git_cmd(
        &["revert", merge_sha, "-m", &parent, "--no-edit"],
        repo_root,
    )
    .await
    {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            let _ = git_cmd(&["revert", "--abort"], repo_root).await;
            Err(format!("Revert failed (conflicts): {}", stderr).into())
        }
        Err(e) => Err(format!("Revert error: {}", e).into()),
    }
}

async fn squash_range(
    repo_root: &Path,
    pre_sha: &str,
    post_sha: &str,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let tree = format!("{post_sha}^{{tree}}");
    let msg = format!("Squash of {pre_sha}..{post_sha}");
    let out = git_cmd(
        &["commit-tree", &tree, "-p", pre_sha, "-m", &msg],
        repo_root,
    )
    .await
    .map_err(|e| format!("Revert error: cannot squash {pre_sha}..{post_sha}: {e}"))?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || sha.is_empty() {
        return Err(format!(
            "Revert error: cannot squash {pre_sha}..{post_sha}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(sha)
}

#[cfg(test)]
pub(crate) use super::git_ops::catchup_and_ff_to_main;
#[cfg(test)]
pub(crate) use super::{ApplyResult, ApplyStatus};
#[cfg(test)]
pub(crate) use discard::{revert_on_main, RevertTarget};
#[cfg(test)]
pub(crate) use propose::{
    withhold_for_landing, withhold_unfinished_work, withhold_unready, HoldOutcome,
    OpenChangeAfterHold,
};
#[cfg(test)]
pub(crate) use set_aside::withdraw_for_redecision;

#[cfg(test)]
#[path = "../change_ops_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../change_ops_engine_origin_stamping_tests.rs"]
mod engine_origin_stamping;

#[cfg(test)]
#[path = "../change_ops_withheld_work_tests.rs"]
mod withheld_work_tests;

#[cfg(test)]
#[path = "../interrupted_apply_tests.rs"]
mod interrupted_apply_tests;
