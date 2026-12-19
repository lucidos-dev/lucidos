use std::path::{Path, PathBuf};

use crate::engine::git_ops::{git_cmd, has_branch_commits};

pub const SNAPSHOT_COMMIT_MESSAGE: &str = "Coding agent changes (snapshot before worktree removal)";

pub const RECLAIMING_PREFIX: &str = "reclaiming-";

pub async fn directory_size_bytes(path: &Path) -> u64 {
    measure_on_blocking_pool(path, walk_directory_size_bytes).await
}

pub async fn measure_on_blocking_pool(path: &Path, walk: fn(&Path) -> u64) -> u64 {
    let walk_path = path.to_path_buf();
    match tokio::task::spawn_blocking(move || walk(&walk_path)).await {
        Ok(bytes) => bytes,
        Err(e) => {
            log_legacy!(
                "[WorktreeCleanup] size walk of {} failed: {}",
                path.display(),
                e
            );
            0
        }
    }
}

/// INVARIANT: The blocking walk behind [`directory_size_bytes`]. Best-effort: silently
/// skips entries it can't stat. Call it only from the blocking pool.
pub fn walk_directory_size_bytes(path: &Path) -> u64 {
    directory_size_bytes_skipping(path, &[])
}

pub fn directory_size_bytes_skipping(path: &Path, skip: &[PathBuf]) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                let child = entry.path();
                if !skip.contains(&child) {
                    stack.push(child);
                }
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
            // INVARIANT: Symlinks: counted as 0; we do not follow.
        }
    }
    total
}

pub async fn resolve_repo_root_from_worktree(worktree: &Path) -> Option<PathBuf> {
    let common = crate::engine::git_ops::git_common_dir(worktree)
        .await
        .ok()?;
    Some(common.parent()?.to_path_buf())
}

pub async fn is_worktree_dirty(worktree: &Path) -> bool {
    crate::engine::git_ops::worktree_dirtiness(worktree)
        .await
        .or_unknown(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchDisposal {
    Keep,
    WhenMerged,
    /// INVARIANT: Delete the branch whatever it holds. Two callers pass this. A thread
    /// delete does: the owner asked for the thread and its work to be gone,
    /// and the confirmation said unapplied branch work goes with it. Once the
    /// thread's events are removed, nothing can resolve this branch back to a
    /// thread. The landing lane does for a closed batch's integration branch,
    /// which is its own.
    Always,
}

pub struct RemoveWorktreeOutcome {
    pub freed_bytes: u64,
    pub branch_deleted: bool,
    /// INVARIANT: The branch the worktree was on, read before the removal. `None` for a
    /// detached HEAD or a git call that could not answer.
    ///
    /// Carried so a caller can clean up rows keyed on the branch. The delete
    /// path sweeps `hardened_branches` and `planned_branches` with it.
    pub branch: Option<String>,
    pub repo_root: PathBuf,
}

/// INVARIANT: Move `worktree` aside to a `reclaiming-` sibling, then drop git's
/// registration of the old path. Returns the new path.
///
/// The rename is atomic on one volume. So a crash leaves the whole tree at its
/// path or a `reclaiming-` directory, never a half-deleted tree. Such a tree
/// reads as dirty, and a later snapshot would commit its deletions.
pub async fn move_worktree_aside(worktree: &Path, repo_root: &Path) -> Option<PathBuf> {
    let name = worktree.file_name()?.to_string_lossy();
    let aside = worktree.with_file_name(format!("{RECLAIMING_PREFIX}{name}"));
    if aside.exists() && !remove_reclaiming_dir(&aside).await {
        return None;
    }
    if let Err(e) = tokio::fs::rename(worktree, &aside).await {
        log_legacy!(
            "[WorktreeCleanup] could not move {} aside: {}",
            worktree.display(),
            e
        );
        return None;
    }
    crate::engine::git_ops::prune_worktrees(repo_root).await;
    Some(aside)
}

pub async fn remove_reclaiming_dir(dir: &Path) -> bool {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => true,
        Err(_) if !dir.exists() => true,
        Err(e) => {
            log_legacy!(
                "[WorktreeCleanup] remove_dir_all failed for {}: {}; the next pass retries",
                dir.display(),
                e
            );
            false
        }
    }
}

/// INVARIANT: Remove a worktree directory and delete its branch per `disposal`.
///
/// Deletes the tree regardless of dirt, so callers gate on
/// [`is_worktree_dirty`] or commit first. Only three callers skip the gate:
/// disk-usage Tier 3, thread delete (both user-confirmed), and closed-batch
/// landing-lane cleanup. Every other caller must add the gate (`rg is_worktree_dirty`).
///
/// Moves the tree aside via [`move_worktree_aside`] before deleting, so a
/// mid-delete crash never leaves a partial tree at `worktree`.
///
/// `pre_size` avoids re-walking a tree Tier 2 already measured in `run_once`.
/// Pass `None` to measure here. Returns `None` untouched if the repo root
/// cannot be resolved or the move fails.
pub async fn remove_worktree_and_optionally_delete_branch(
    worktree: &Path,
    pre_size: Option<u64>,
    disposal: BranchDisposal,
) -> Option<RemoveWorktreeOutcome> {
    // INVARIANT: Capture the branch + repo root BEFORE we remove the worktree —
    // once the directory is gone we can't read either.
    let branch = crate::engine::git_ops::worktree_current_branch(worktree).await;
    let repo_root = match resolve_repo_root_from_worktree(worktree).await {
        Some(p) => p,
        None => {
            log_legacy!(
                "[WorktreeCleanup] cannot resolve repo root from worktree {}",
                worktree.display()
            );
            return None;
        }
    };

    let total_size = match pre_size {
        Some(size) => size,
        None => directory_size_bytes(worktree).await,
    };

    let aside = move_worktree_aside(worktree, &repo_root).await?;

    // INVARIANT: The default branch can be checked out in an agent worktree and reads
    // as merged into itself. Preserve it even when branch disposal is requested.
    let mut branch_deleted = false;
    if let Some(branch_name) = branch
        .as_deref()
        .filter(|_| disposal != BranchDisposal::Keep)
    {
        let kept_because =
            if branch_name == crate::engine::git_ops::default_local_branch(&repo_root).await {
                Some("it is the repo's default branch")
            } else if disposal == BranchDisposal::WhenMerged
                && has_branch_commits(&repo_root, branch_name).await
            {
                Some("it has unmerged commits")
            } else {
                None
            };
        if let Some(reason) = kept_because {
            log_legacy!(
                "[WorktreeCleanup] preserving branch {}: {}",
                branch_name,
                reason
            );
        } else {
            match git_cmd(&["branch", "-D", branch_name], &repo_root).await {
                Ok(o) if o.status.success() => {
                    branch_deleted = true;
                    log_legacy!(
                        "[WorktreeCleanup] deleted branch {} ({:?})",
                        branch_name,
                        disposal
                    );
                }
                Ok(o) => log_legacy!(
                    "[WorktreeCleanup] git branch -D {} failed: {}",
                    branch_name,
                    String::from_utf8_lossy(&o.stderr).trim()
                ),
                Err(e) => log_legacy!(
                    "[WorktreeCleanup] git branch -D {} errored: {}",
                    branch_name,
                    e
                ),
            }
        }
    }

    let freed_bytes = if remove_reclaiming_dir(&aside).await {
        total_size
    } else {
        0
    };

    Some(RemoveWorktreeOutcome {
        freed_bytes,
        branch_deleted,
        branch,
        repo_root,
    })
}
