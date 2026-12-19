use std::fs::{File, OpenOptions};
use std::path::Path;

const LANDER_LOCK_FILE: &str = "lucidos-lander.lock";

pub(super) const ANOTHER_LANDER: &str = "Another workspace on this host lands for this repository.";

/// INVARIANT: At most one engine per host takes in origin's queue for one repository.
/// The holder keeps it while it lives, and the OS frees it when the process exits.
pub(super) struct LanderLock {
    _file: File,
}

pub(super) enum LanderLockAttempt {
    Taken(LanderLock),
    HeldElsewhere,
}

impl LanderLock {
    pub(super) async fn try_take(repo_root: &Path) -> Result<LanderLockAttempt, String> {
        let common = crate::engine::git_ops::git_common_dir(repo_root).await?;
        Self::try_take_at(&common.join(LANDER_LOCK_FILE))
    }

    fn try_take_at(path: &Path) -> Result<LanderLockAttempt, String> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|error| format!("Could not open {}: {error}", path.display()))?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(LanderLockAttempt::Taken(Self { _file: file })),
            Err(error) if error.kind() == fs2::lock_contended_error().kind() => {
                Ok(LanderLockAttempt::HeldElsewhere)
            }
            Err(error) => Err(format!("Could not lock {}: {error}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(attempt: Result<LanderLockAttempt, String>) -> Option<LanderLock> {
        match attempt.expect("the lock file opens") {
            LanderLockAttempt::Taken(lock) => Some(lock),
            LanderLockAttempt::HeldElsewhere => None,
        }
    }

    #[test]
    fn a_second_lander_is_refused_while_the_first_lives_and_taken_after_it_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LANDER_LOCK_FILE);
        let first = taken(LanderLock::try_take_at(&path)).expect("the first lander takes it");
        assert!(taken(LanderLock::try_take_at(&path)).is_none());
        drop(first);
        // INVARIANT: A parallel test's child holds a copy of the descriptor between fork
        // and exec, so the release can lag the drop by that window.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while taken(LanderLock::try_take_at(&path)).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the lock was never freed"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn different_repositories_lock_independently() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let _first = taken(LanderLock::try_take_at(&a.path().join(LANDER_LOCK_FILE))).unwrap();
        assert!(taken(LanderLock::try_take_at(&b.path().join(LANDER_LOCK_FILE))).is_some());
    }

    #[tokio::test]
    async fn the_lock_lives_in_the_common_dir_every_worktree_shares() {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=T",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ]);
        let tree = repo.path().join("tree");
        git(&[
            "worktree",
            "add",
            "-q",
            tree.to_str().unwrap(),
            "-b",
            "side",
        ]);
        let _main = taken(LanderLock::try_take(repo.path()).await).unwrap();
        assert!(taken(LanderLock::try_take(&tree).await).is_none());
    }
}
