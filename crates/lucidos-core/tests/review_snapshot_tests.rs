use std::path::Path;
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

mod engine {
    mod review_snapshot {
        use super::super::{git, init_repo};
        use lucidos_core::engine::review_snapshot::{
            create_review_snapshot, remove_review_snapshot, sweep_orphaned_review_snapshots,
        };
        use std::process::Command;
        use uuid::Uuid;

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

    mod review_verdict {
        use super::super::git;
        use lucidos_core::engine::review_verdict::expected_changed_files;
        use std::collections::BTreeSet;
        use std::process::Command;

        #[tokio::test]
        async fn expected_changed_files_handles_non_ascii_and_renames() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let git_status = |args: &[&str]| {
                let status = Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?} failed");
            };
            git_status(&["init", "-q"]);
            git_status(&["config", "user.email", "test@example.com"]);
            git_status(&["config", "user.name", "Test"]);

            std::fs::write(dir.join("old.txt"), "hello world\nline 2\n").unwrap();
            git_status(&["add", "."]);
            git_status(&["commit", "-q", "-m", "base"]);
            let base = git(dir, &["rev-parse", "HEAD"]);

            // Rename + add a non-ASCII filename.
            git_status(&["mv", "old.txt", "new.txt"]);
            std::fs::write(dir.join("café.txt"), "non-ascii\n").unwrap();
            git_status(&["add", "."]);
            git_status(&["commit", "-q", "-m", "head"]);
            let head = git(dir, &["rev-parse", "HEAD"]);

            let files = expected_changed_files(dir, &base, &head).await.unwrap();
            let set: BTreeSet<&str> = files.iter().map(String::as_str).collect();
            // With --no-renames, a rename appears as both old.txt and new.txt;
            // with core.quotePath=false, café.txt is unquoted UTF-8.
            assert_eq!(set, BTreeSet::from(["café.txt", "new.txt", "old.txt"]));
        }
    }
}
