use std::path::PathBuf;

use lucidos_core::engine::git_ops::{create_sparse_app_worktree, git_cmd, git_ref_exists};

async fn git_ok(args: &[&str], repo: &std::path::Path) {
    let out = git_cmd(args, repo).await.unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn init_workspace_repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().to_path_buf();
    git_ok(&["init", "-q", "-b", "main"], &repo).await;
    git_ok(&["config", "user.email", "t@e.com"], &repo).await;
    git_ok(&["config", "user.name", "T"], &repo).await;
    let files = [
        ("README.md", "workspace\n"),
        (
            "data/apps/habit-tracker/manifest.json",
            "{\"id\":\"habit-tracker\"}\n",
        ),
        (
            "data/apps/demo-director/manifest.json",
            "{\"id\":\"demo-director\"}\n",
        ),
        ("data/artifacts/notes.md", "artifact\n"),
    ];
    for (path, body) in files {
        let path = repo.join(path);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(path, body).await.unwrap();
    }
    git_ok(&["add", "-A"], &repo).await;
    git_ok(&["commit", "-q", "-m", "seed workspace"], &repo).await;
    (tmp, repo)
}

#[tokio::test]
async fn sparse_app_worktree_isolates_cone_with_clean_status_and_branch_head() {
    let (_tmp, repo) = init_workspace_repo().await;
    let wt_tmp = tempfile::tempdir().unwrap();
    let wt_path = wt_tmp.path().join("wt-habit-tracker");
    let branch = "lucidos-app-habit-tracker-test";

    let created = create_sparse_app_worktree(&repo, "habit-tracker", branch, &wt_path)
        .await
        .expect("sparse app worktree creation should succeed");
    assert!(created, "fresh branch should report created=true");

    assert!(wt_path.join("README.md").exists());
    assert!(wt_path
        .join("data/apps/habit-tracker/manifest.json")
        .exists());
    assert!(!wt_path.join("data/apps/demo-director").exists());
    assert!(!wt_path.join("data/artifacts").exists());

    let head = git_cmd(&["rev-parse", "--abbrev-ref", "HEAD"], &wt_path)
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), branch);

    let status = git_cmd(&["status", "--porcelain"], &wt_path).await.unwrap();
    assert!(
        status.status.success() && status.stdout.is_empty(),
        "worktree should be clean, got: {}",
        String::from_utf8_lossy(&status.stdout)
    );

    let sparse_cfg = git_cmd(&["config", "--get", "index.sparse"], &wt_path)
        .await
        .unwrap();
    if sparse_cfg.status.success() {
        assert_eq!(String::from_utf8_lossy(&sparse_cfg.stdout).trim(), "true");
        let ls = git_cmd(&["ls-files", "--sparse"], &wt_path).await.unwrap();
        let listed = String::from_utf8_lossy(&ls.stdout);
        assert!(
            listed.lines().any(|l| l == "data/artifacts/"),
            "outside dir should stay collapsed in sparse index: {listed}"
        );
        assert!(
            !listed.lines().any(|l| l == "data/artifacts/notes.md"),
            "outside file should not expand in sparse index: {listed}"
        );
    }
}

#[tokio::test]
async fn sparse_app_worktree_failure_deletes_new_branch_and_keeps_existing_branch() {
    let (_tmp, repo) = init_workspace_repo().await;
    let wt_tmp = tempfile::tempdir().unwrap();

    let new_branch = "lucidos-app-new-branch-fail";
    let wt_new = wt_tmp.path().join("wt-new-fail");
    let err = create_sparse_app_worktree(&repo, "../../../invalid", new_branch, &wt_new).await;
    assert!(err.is_err(), "invalid cone path should fail");
    assert!(!wt_new.exists(), "failed worktree dir should be removed");
    assert!(
        !git_ref_exists(&repo, &format!("refs/heads/{new_branch}")).await,
        "newly created branch should be deleted after checkout failure"
    );

    let existing_branch = "lucidos-app-existing-branch-fail";
    git_ok(&["branch", existing_branch, "main"], &repo).await;

    let wt_existing = wt_tmp.path().join("wt-existing-fail");
    let err =
        create_sparse_app_worktree(&repo, "../../../invalid", existing_branch, &wt_existing).await;
    assert!(err.is_err(), "invalid cone path should fail on reuse");
    assert!(
        !wt_existing.exists(),
        "failed worktree dir should be removed on reuse"
    );
    assert!(
        git_ref_exists(&repo, &format!("refs/heads/{existing_branch}")).await,
        "pre-existing branch must survive a failed sparse checkout"
    );
}
