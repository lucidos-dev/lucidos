use lucidos_engine::core::ArtifactManager;
use lucidos_engine::engine::git_ops::{common::make_test_repo, git_cmd, MAIN_LOCKS};
use std::{fs, path::Path};

async fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
    let out = git_cmd(args, repo).await.unwrap();
    assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
    out.stdout
}

async fn seed(repo: &Path) -> ArtifactManager {
    let manager = ArtifactManager::create_for_test(repo.to_owned()).unwrap();
    fs::create_dir_all(repo.join("data")).unwrap();
    fs::write(repo.join("data/state"), "seed").unwrap();
    manager.commit_all_dirty("seed").await.unwrap().unwrap();
    fs::write(repo.join("data/state"), "script output").unwrap();
    manager
}

async fn dirty(manager: &ArtifactManager, repo: &Path) -> bool {
    lucidos_engine::engine::git_ops::lock_clean_main(&MAIN_LOCKS, manager, repo, None, "test")
        .await
        .is_err()
}

#[tokio::test]
async fn workspace_gate_commits_script_writes_and_deletions() {
    let (_tmp, repo) = make_test_repo().await;
    let manager = seed(&repo).await;
    assert!(!dirty(&manager, &repo).await);
    assert_eq!(
        git(&repo, &["show", "main:data/state"]).await,
        b"script output"
    );
    fs::remove_file(repo.join("data/state")).unwrap();
    assert!(!dirty(&manager, &repo).await);
    assert!(git(&repo, &["ls-tree", "main", "data/state"])
        .await
        .is_empty());
}

async fn assert_refused(manager: &ArtifactManager, repo: &Path) {
    let head = git(repo, &["rev-parse", "HEAD", "main"]).await;
    let index = fs::read(repo.join(".git/index")).unwrap();
    assert!(dirty(manager, repo).await);
    assert_eq!(git(repo, &["rev-parse", "HEAD", "main"]).await, head);
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(repo.join("data/state")).unwrap(), b"script output");
}

#[tokio::test]
async fn workspace_gate_refuses_edits_outside_data_before_committing() {
    for case in ["unstaged", "added", "modified", "partial"] {
        let (_tmp, repo) = make_test_repo().await;
        let manager = seed(&repo).await;
        let path = if case == "added" { "new" } else { "init.txt" };
        fs::write(repo.join(path), "user edit").unwrap();
        if case != "unstaged" {
            git(&repo, &["add", path]).await;
        }
        if case == "partial" {
            fs::write(repo.join(path), "more edits").unwrap();
        }
        assert_refused(&manager, &repo).await;
    }
}

#[tokio::test]
async fn workspace_gate_preserves_staged_plans_and_partial_data() {
    for plan in [true, false] {
        let (_tmp, repo) = make_test_repo().await;
        let manager = seed(&repo).await;
        if plan {
            fs::create_dir_all(repo.join("docs/plans")).unwrap();
            fs::write(repo.join("docs/plans/old"), "plan").unwrap();
            git(&repo, &["add", "docs"]).await;
            git(&repo, &["commit", "-m", "plan"]).await;
            git(&repo, &["mv", "docs/plans/old", "docs/plans/new"]).await;
        } else {
            fs::write(repo.join("data/state"), "index only").unwrap();
            git(&repo, &["add", "data/state"]).await;
            fs::write(repo.join("data/state"), "script output").unwrap();
        }
        assert_refused(&manager, &repo).await;
    }
}

#[tokio::test]
async fn workspace_gate_preserves_unmerged_stages() {
    let (_tmp, repo) = make_test_repo().await;
    let manager = seed(&repo).await;
    git(&repo, &["checkout", "-b", "side"]).await;
    git(&repo, &["commit", "-am", "side"]).await;
    git(&repo, &["checkout", "main"]).await;
    fs::write(repo.join("data/state"), "main").unwrap();
    git(&repo, &["commit", "-am", "main"]).await;
    assert_eq!(
        git_cmd(&["merge", "side"], &repo)
            .await
            .unwrap()
            .status
            .code(),
        Some(1)
    );
    fs::write(repo.join("data/state"), "script output").unwrap();
    assert_refused(&manager, &repo).await;
}

#[tokio::test]
async fn workspace_gate_waits_for_exclusive_head_before_writing() {
    let (_tmp, repo) = make_test_repo().await;
    let manager = seed(&repo).await;
    fs::write(repo.join(".git/HEAD.lock"), "").unwrap();
    assert_refused(&manager, &repo).await;
}

#[tokio::test]
async fn workspace_gate_refuses_another_checkout_and_a_stuck_detached_head() {
    let (_tmp, repo) = make_test_repo().await;
    let manager = seed(&repo).await;
    let (_other, external) = make_test_repo().await;
    seed(&external).await;
    assert_refused(&manager, &external).await;
    git(&repo, &["checkout", "--detach"]).await;
    fs::write(repo.join(".git/index.lock"), "").unwrap();
    assert_refused(&manager, &repo).await;
}
