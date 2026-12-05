//! Detached git worktree snapshots for *review sub-threads*.
//!
//! Each review sub-thread runs in a detached checkout at the parent's frozen
//! `HEAD` under `<workspace>/.lucidos/review-snapshots/<thread-id>`. No git
//! branch is created and `node_modules` is never hardlinked. Snapshots are
//! removed when the review session ends and swept on boot recovery.

use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::engine::git_ops::{
    prune_worktrees, worktree_add_detached, worktree_remove_force_and_prune,
};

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
    worktree_remove_force_and_prune(repo_path, snapshot_path).await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn init_repo(dir: &Path) -> String {
        git(dir, &["init", "-q"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        std::fs::write(dir.join("hello.txt"), "v1\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", "init"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    #[tokio::test]
    async fn create_and_remove_detached_snapshot_creates_no_branch_and_no_node_modules() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let head = init_repo(&repo);
        let branches_before = git(&repo, &["branch", "--list"]);

        let tid = Uuid::new_v4();
        let snap = create_review_snapshot(&repo, &ws, tid, &head)
            .await
            .unwrap();
        assert!(snap.exists());
        assert_eq!(git(&snap, &["rev-parse", "HEAD"]), head);
        // Detached HEAD: symbolic-ref fails.
        let sym = Command::new("git")
            .arg("-C")
            .arg(&snap)
            .args(["symbolic-ref", "-q", "HEAD"])
            .output()
            .unwrap();
        assert!(!sym.status.success(), "snapshot must be detached HEAD");
        assert!(!snap.join("node_modules").exists());
        assert_eq!(git(&repo, &["branch", "--list"]), branches_before);

        remove_review_snapshot(&repo, &snap).await;
        assert!(!snap.exists());
    }

    #[tokio::test]
    async fn parallel_snapshot_fanout_serialises_worktree_admin() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let head = init_repo(&repo);

        let (a, b, c) = tokio::join!(
            create_review_snapshot(&repo, &ws, Uuid::new_v4(), &head),
            create_review_snapshot(&repo, &ws, Uuid::new_v4(), &head),
            create_review_snapshot(&repo, &ws, Uuid::new_v4(), &head),
        );
        let snaps = [a.unwrap(), b.unwrap(), c.unwrap()];
        for snap in &snaps {
            assert!(snap.exists());
            assert_eq!(git(snap, &["rev-parse", "HEAD"]), head);
        }
        tokio::join!(
            remove_review_snapshot(&repo, &snaps[0]),
            remove_review_snapshot(&repo, &snaps[1]),
            remove_review_snapshot(&repo, &snaps[2]),
        );
        for snap in &snaps {
            assert!(!snap.exists());
        }
    }

    #[tokio::test]
    async fn boot_sweep_cleans_orphaned_snapshots() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let head = init_repo(&repo);

        let snap = create_review_snapshot(&repo, &ws, Uuid::new_v4(), &head)
            .await
            .unwrap();
        assert!(snap.exists());
        let swept = sweep_orphaned_review_snapshots(&ws, std::slice::from_ref(&repo)).await;
        assert_eq!(swept, 1);
        assert!(!snap.exists());
    }
}
