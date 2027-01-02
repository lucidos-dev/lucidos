use super::common::git_ok;
use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};

async fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    git_ok(path, &["init", "-b", "main"]).await;
    git_ok(path, &["config", "user.name", "Test"]).await;
    git_ok(path, &["config", "user.email", "test@example.com"]).await;
    git_ok(path, &["config", "commit.gpgsign", "false"]).await;
    git_ok(path, &["config", "core.hooksPath", ".git/hooks"]).await;
    std::fs::write(path.join("base.txt"), "base\n").unwrap();
    git_ok(path, &["add", "."]).await;
    git_ok(path, &["commit", "-m", "chore: seed"]).await;
    dir
}

#[tokio::test]
async fn auto_commit_lands_all_dirty_files_but_hides_a_generic_subject() {
    let (pool, db) = setup_test_db().await;
    let dir = repo().await;
    let wt = dir.path();
    let old_head = git_ok(wt, &["rev-parse", "HEAD"]).await;
    assert_eq!(
        auto_commit_preserving_marker(&pool, wt, wt, "main", AUTO_COMMIT_FALLBACK_SUBJECT).await,
        AutoCommitOutcome::Clean,
    );
    assert_eq!(git_ok(wt, &["rev-parse", "HEAD"]).await, old_head);

    std::fs::write(wt.join("base.txt"), "edit\n").unwrap();
    std::fs::write(wt.join("new.txt"), "new\n").unwrap();
    git_ok(wt, &["add", "base.txt"]).await;
    assert_eq!(
        auto_commit_preserving_marker(&pool, wt, wt, "main", AUTO_COMMIT_FALLBACK_SUBJECT).await,
        AutoCommitOutcome::Committed,
    );
    assert_eq!(git_ok(wt, &["status", "--porcelain"]).await, "");
    let new_head = git_ok(wt, &["rev-parse", "HEAD"]).await;
    assert_ne!(new_head, old_head);
    assert_eq!(
        git_ok(wt, &["log", "-1", "--format=%s"]).await,
        AUTO_COMMIT_FALLBACK_SUBJECT
    );
    assert!(commits_in_range(wt, &old_head, &new_head).await.is_empty());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn auto_commit_does_not_publish_staged_conflict_markers() {
    let (pool, db) = setup_test_db().await;
    let dir = repo().await;
    let wt = dir.path();
    git_ok(wt, &["checkout", "-b", "side"]).await;
    std::fs::write(wt.join("base.txt"), "side\n").unwrap();
    git_ok(wt, &["commit", "-am", "chore: side"]).await;
    git_ok(wt, &["checkout", "main"]).await;
    std::fs::write(wt.join("base.txt"), "main\n").unwrap();
    git_ok(wt, &["commit", "-am", "chore: main"]).await;
    let old_head = git_ok(wt, &["rev-parse", "HEAD"]).await;
    assert!(!git_cmd(&["merge", "side"], wt)
        .await
        .unwrap()
        .status
        .success());
    let conflicted = std::fs::read(wt.join("base.txt")).unwrap();
    git_ok(wt, &["add", "base.txt"]).await;

    assert_eq!(
        auto_commit_preserving_marker(&pool, wt, wt, "main", AUTO_COMMIT_FALLBACK_SUBJECT).await,
        AutoCommitOutcome::SkippedConflicts(vec!["base.txt".into()]),
    );
    assert_eq!(git_ok(wt, &["rev-parse", "HEAD"]).await, old_head);
    assert_eq!(std::fs::read(wt.join("base.txt")).unwrap(), conflicted);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn auto_commit_finds_new_files_when_git_hides_untracked_files_by_default() {
    let (pool, db) = setup_test_db().await;
    let dir = repo().await;
    let wt = dir.path();
    git_ok(wt, &["config", "status.showUntrackedFiles", "no"]).await;
    std::fs::write(wt.join("new.txt"), "new\n").unwrap();
    assert_eq!(
        auto_commit_preserving_marker(&pool, wt, wt, "main", AUTO_COMMIT_FALLBACK_SUBJECT).await,
        AutoCommitOutcome::Committed,
    );
    assert_eq!(git_ok(wt, &["show", "HEAD:new.txt"]).await, "new");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[cfg(unix)]
#[tokio::test]
async fn auto_commit_reports_a_hook_failure_and_preserves_the_edits() {
    use std::os::unix::fs::PermissionsExt;

    let (pool, db) = setup_test_db().await;
    let dir = repo().await;
    let wt = dir.path();
    let hook = wt.join(".git/hooks/commit-msg");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\nprintf '%s\\n' 'error: fixture lint failed' >&2\nfalse\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_head = git_ok(wt, &["rev-parse", "HEAD"]).await;
    std::fs::write(wt.join("base.txt"), "keep this edit\n").unwrap();

    let outcome = auto_commit_preserving_marker(&pool, wt, wt, "main", "fix: edit the file").await;
    assert!(
        matches!(outcome, AutoCommitOutcome::Failed(_)),
        "{outcome:?}"
    );

    let outcome = auto_commit_for_hook_repair(&pool, wt, wt, "main", "fix: edit the file").await;
    assert!(
        matches!(outcome, AutoCommitOutcome::HookRejected(reason) if reason.contains("error: fixture lint failed"))
    );
    assert_eq!(git_ok(wt, &["rev-parse", "HEAD"]).await, old_head);
    assert_eq!(
        std::fs::read_to_string(wt.join("base.txt")).unwrap(),
        "keep this edit\n"
    );
    assert!(git_ok(wt, &["status", "--porcelain"])
        .await
        .contains("base.txt"));

    // A passing hook followed by Git refusing an empty message must not prompt a repair.
    std::fs::write(&hook, "#!/bin/sh\ntrue\n").unwrap();
    let failed = auto_commit_for_hook_repair(&pool, wt, wt, "main", "").await;
    assert!(matches!(failed, AutoCommitOutcome::Failed(_)), "{failed:?}");
    assert_eq!(git_ok(wt, &["rev-parse", "HEAD"]).await, old_head);
    pool.close().await;
    teardown_test_db(&db).await;
}
