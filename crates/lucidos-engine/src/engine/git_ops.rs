pub use lucidos_core::engine::git_ops::*;

use crate::core::{repository_lock::MergeLock, ArtifactManager};
use std::path::Path;

#[derive(Debug)]
pub enum MainRefusal {
    PrimaryCheckout,
    Dirty,
}

/// Keep both locks through Undo. Apply releases them before starting a coding agent.
pub async fn lock_clean_main(
    locks: &MainLocks,
    artifacts: &ArtifactManager,
    repo: &Path,
    change_branch: Option<&str>,
    holder: &'static str,
) -> Result<(MergeLock, WorkspaceRepoLock), MainRefusal> {
    let workspace = is_same_checkout(repo, artifacts.workspace_path());
    let mut prepared = if workspace {
        artifacts.prepare_dirty().await
    } else {
        None
    };
    let merge = locks.lock_merge_named(holder).await;
    let mut held = locks.lock_repo_named(holder).await;
    if let Some(branch) = change_branch {
        if worktree_current_branch(repo).await.as_deref() == Some(branch) {
            return Err(MainRefusal::PrimaryCheckout);
        }
    }
    ensure_head_on_main(&held, repo).await;
    const MAX_COMMITS: usize = 3;
    for attempt in 0..=MAX_COMMITS {
        match check_main_tree(&held, repo).await {
            MainTree::Clean => {
                if attempt > 0 && worktree_current_branch(repo).await.as_deref() != Some("main") {
                    return Err(MainRefusal::Dirty);
                }
                return Ok((merge, held));
            }
            MainTree::Data if workspace && attempt < MAX_COMMITS => {
                let (result, guard) = artifacts
                    .commit_all_dirty_holding(
                        "Coding agent changes (pre-merge auto-commit)",
                        prepared.take(),
                        held,
                    )
                    .await;
                held = guard;
                if let Err(err) = result {
                    log_legacy!("[Git] Pre-merge data commit failed: {err}");
                    return Err(MainRefusal::Dirty);
                }
            }
            _ => return Err(MainRefusal::Dirty),
        }
    }
    Err(MainRefusal::Dirty)
}
