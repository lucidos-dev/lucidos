//! Detached git worktree snapshots for *review sub-threads*.
//!
//! Each review sub-thread runs in a detached checkout at the parent's frozen
//! `HEAD` under `<workspace>/.lucidos/review-snapshots/<thread-id>`. No git
//! branch is created and `node_modules` is never hardlinked. Snapshots are
//! removed when the review session ends and swept on boot recovery.

use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::engine::git_ops::{prune_worktrees, remove_snapshot_and_prune, worktree_add_detached};

const REVIEW_SNAPSHOTS_DIR: &str = "review-snapshots";

/// Root directory holding detached review snapshots for a workspace.
pub fn review_snapshots_root(workspace_path: &Path) -> PathBuf {
    workspace_path.join(".lucidos").join(REVIEW_SNAPSHOTS_DIR)
}

/// Deterministic snapshot path for a given review sub-thread.
pub fn review_snapshot_path(workspace_path: &Path, thread_id: Uuid) -> PathBuf {
    review_snapshots_root(workspace_path).join(thread_id.to_string())
}

/// Creates a detached git worktree at `head_sha` under
/// `<workspace>/.lucidos/review-snapshots/<thread-id>`.
///
/// Re-entrant: if an old directory already exists at that path, removes it
/// cleanly before creating the detached checkout. Serialised under
/// `WORKTREE_ADMIN_MUTEX` so parallel review fan-out and coding-agent spawns
/// never race `git worktree prune` against `git worktree add`.
pub async fn create_review_snapshot(
    repo_path: &Path,
    workspace_path: &Path,
    thread_id: Uuid,
    head_sha: &str,
) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let root = review_snapshots_root(workspace_path);
    tokio::fs::create_dir_all(&root).await?;
    let snapshot_path = review_snapshot_path(workspace_path, thread_id);
    if snapshot_path.exists() {
        remove_review_snapshot(repo_path, &snapshot_path).await;
    }

    tokio::fs::create_dir(&snapshot_path).await?;

    let output = worktree_add_detached(repo_path, &snapshot_path, head_sha)
        .await
        .map_err(|e| format!("git worktree add --detach failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "git worktree add --detach {} {} failed: {}",
            snapshot_path.display(),
            head_sha,
            stderr.trim()
        )
        .into());
    }
    Ok(snapshot_path)
}

/// Best-effort removal of a detached review snapshot and its git worktree entry.
pub async fn remove_review_snapshot(repo_path: &Path, snapshot_path: &Path) {
    remove_snapshot_and_prune(repo_path, snapshot_path).await;
}

/// Boot-recovery sweep: deletes any leftover snapshot directories under
/// `<workspace>/.lucidos/review-snapshots/` and prunes stale worktree metadata
/// across all known repository paths.
pub async fn sweep_orphaned_review_snapshots(
    workspace_path: &Path,
    repo_paths: &[PathBuf],
) -> usize {
    let root = review_snapshots_root(workspace_path);
    let mut removed = 0;
    if let Ok(mut entries) = tokio::fs::read_dir(&root).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let res = if path.is_dir() {
                tokio::fs::remove_dir_all(&path).await
            } else {
                tokio::fs::remove_file(&path).await
            };
            if res.is_ok() {
                removed += 1;
            }
        }
    }
    for repo in repo_paths {
        if repo.exists() {
            prune_worktrees(repo).await;
        }
    }
    removed
}
