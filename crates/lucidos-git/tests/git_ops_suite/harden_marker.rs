use super::common::make_test_repo;
use super::*;

async fn is_fresh(pool: &sqlx::PgPool, repo: &std::path::Path, branch: &str) -> bool {
    full_harden_marker_state(pool, repo, branch).await == HardenMarkerState::Fresh
}

#[test]
fn a_full_marker_covers_a_fast_need_and_never_the_reverse() {
    let marker = |tier| HardenMarker::Recorded {
        head_sha: "abc".into(),
        fresh: true,
        tier,
    };
    assert_eq!(
        marker(HardenTier::Full).state_for(HardenTier::Full),
        HardenMarkerState::Fresh
    );
    assert_eq!(
        marker(HardenTier::Full).state_for(HardenTier::Fast),
        HardenMarkerState::Fresh
    );
    assert_eq!(
        marker(HardenTier::Fast).state_for(HardenTier::Fast),
        HardenMarkerState::Fresh
    );
    assert_eq!(
        marker(HardenTier::Fast).state_for(HardenTier::Full),
        HardenMarkerState::Missing
    );
    assert_eq!(
        HardenMarker::Missing.state_for(HardenTier::Fast),
        HardenMarkerState::Missing
    );
}

#[test]
fn the_tier_check_lists_the_rust_tiers() {
    const MIGRATION: &str = include_str!(
        "../../../lucidos-store/migrations/20261013034934_add_tier_to_hardened_branches.sql"
    );
    let tiers: Vec<String> = HardenTier::ALL
        .iter()
        .map(|t| format!("'{}'", t.as_str()))
        .collect();
    assert!(
        MIGRATION.contains(&format!("tier IN ({})", tiers.join(", "))),
        "{MIGRATION}"
    );
    for tier in HardenTier::ALL {
        assert_eq!(HardenTier::parse(tier.as_str()), Some(tier));
    }
}

#[tokio::test]
async fn the_marker_stores_its_tier() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;
    let _ = git_cmd(&["checkout", "-b", "child"], &repo_path).await;
    let head_sha = current_head_sha(&repo_path).await.unwrap();

    record_hardened(&pool, &repo_path, "child", &head_sha, HardenTier::Fast)
        .await
        .unwrap();
    let marker = harden_marker(&pool, &repo_path, "child").await;
    assert_eq!(marker.tier(), Some(HardenTier::Fast));
    assert_eq!(marker.state_for(HardenTier::Fast), HardenMarkerState::Fresh);
    assert!(!HardenCertificate::load(&pool, &repo_path, "child")
        .await
        .unwrap()
        .covers(&head_sha, HardenTier::Full));

    record_hardened(&pool, &repo_path, "child", &head_sha, HardenTier::Full)
        .await
        .unwrap();
    assert_eq!(
        harden_marker(&pool, &repo_path, "child").await.tier(),
        Some(HardenTier::Full)
    );
    assert!(HardenCertificate::load(&pool, &repo_path, "child")
        .await
        .unwrap()
        .covers(&head_sha, HardenTier::Full));
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_missing_when_no_db_row() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;
    assert_eq!(
        full_harden_marker_state(&pool, &repo_path, "any-branch").await,
        HardenMarkerState::Missing,
        "No DB row should report Missing"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_with_matching_head_sha_is_fresh() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "test-branch"], &repo_path).await;
    tokio::fs::write(repo_path.join("test.txt"), "hello")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "test.txt"], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "add test file"], &repo_path).await;

    let head_sha = current_head_sha(&repo_path).await.unwrap();
    record_hardened(
        &pool,
        &repo_path,
        "test-branch",
        &head_sha,
        HardenTier::Full,
    )
    .await
    .unwrap();

    assert!(
        is_fresh(&pool, &repo_path, "test-branch").await,
        "Marker with matching HEAD SHA should be fresh"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_becomes_stale_after_new_commit() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "test-branch"], &repo_path).await;
    tokio::fs::write(repo_path.join("file1.txt"), "first")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "file1.txt"], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "first commit"], &repo_path).await;

    let head_sha = current_head_sha(&repo_path).await.unwrap();
    record_hardened(
        &pool,
        &repo_path,
        "test-branch",
        &head_sha,
        HardenTier::Full,
    )
    .await
    .unwrap();
    assert!(
        is_fresh(&pool, &repo_path, "test-branch").await,
        "Should be fresh right after hardening"
    );

    tokio::fs::write(repo_path.join("file2.txt"), "second")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "file2.txt"], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "fix harden finding"], &repo_path).await;

    assert!(
        !is_fresh(&pool, &repo_path, "test-branch").await,
        "Should be STALE after new commit changes HEAD"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_stays_fresh_when_branch_merged_to_main() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo_path).await;
    tokio::fs::write(repo_path.join("badge.tsx"), "<Badge/>")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "add badge"], &repo_path).await;

    let head_sha = current_head_sha(&repo_path).await.unwrap();
    record_hardened(&pool, &repo_path, "feature", &head_sha, HardenTier::Full)
        .await
        .unwrap();
    assert!(is_fresh(&pool, &repo_path, "feature").await);

    let _ = git_cmd(&["checkout", "main"], &repo_path).await;
    let _ = git_cmd(&["merge", "--ff-only", "feature"], &repo_path).await;
    let _ = git_cmd(&["checkout", "feature"], &repo_path).await;

    assert!(
        is_fresh(&pool, &repo_path, "feature").await,
        "Marker must stay fresh when branch is merged to main without HEAD changing"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_stays_fresh_when_main_advances() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo_path).await;
    tokio::fs::write(repo_path.join("feature.txt"), "f")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "feature work"], &repo_path).await;

    let head_sha = current_head_sha(&repo_path).await.unwrap();
    record_hardened(&pool, &repo_path, "feature", &head_sha, HardenTier::Full)
        .await
        .unwrap();

    let _ = git_cmd(&["checkout", "main"], &repo_path).await;
    tokio::fs::write(repo_path.join("other.txt"), "o")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "main work"], &repo_path).await;
    let _ = git_cmd(&["checkout", "feature"], &repo_path).await;

    assert!(
        is_fresh(&pool, &repo_path, "feature").await,
        "Marker must stay fresh when main advances without touching branch HEAD"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_state_distinguishes_missing_stale_fresh() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;

    assert_eq!(
        full_harden_marker_state(&pool, &repo_path, "feature").await,
        HardenMarkerState::Missing,
        "No DB row should report Missing"
    );

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo_path).await;
    tokio::fs::write(repo_path.join("a.txt"), "a")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "initial feature"], &repo_path).await;

    let head_sha = current_head_sha(&repo_path).await.unwrap();
    record_hardened(&pool, &repo_path, "feature", &head_sha, HardenTier::Full)
        .await
        .unwrap();
    assert_eq!(
        full_harden_marker_state(&pool, &repo_path, "feature").await,
        HardenMarkerState::Fresh,
    );

    tokio::fs::write(repo_path.join("b.txt"), "b")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "new commit after harden"], &repo_path).await;
    assert_eq!(
        full_harden_marker_state(&pool, &repo_path, "feature").await,
        HardenMarkerState::Stale,
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_reports_the_recorded_sha() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;

    assert_eq!(
        harden_marker(&pool, &repo_path, "feature").await,
        HardenMarker::Missing,
    );

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo_path).await;
    let hardened_sha = current_head_sha(&repo_path).await.unwrap();
    record_hardened(
        &pool,
        &repo_path,
        "feature",
        &hardened_sha,
        HardenTier::Full,
    )
    .await
    .unwrap();
    assert_eq!(
        harden_marker(&pool, &repo_path, "feature").await,
        HardenMarker::Recorded {
            head_sha: hardened_sha.clone(),
            fresh: true,
            tier: HardenTier::Full,
        },
    );

    tokio::fs::write(repo_path.join("b.txt"), "b")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "new commit after harden"], &repo_path).await;
    assert_eq!(
        harden_marker(&pool, &repo_path, "feature").await,
        HardenMarker::Recorded {
            head_sha: hardened_sha,
            fresh: false,
            tier: HardenTier::Full,
        },
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn harden_marker_survives_worktree_removal() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;

    let wt_dir = tempfile::tempdir().unwrap();
    let wt_path = wt_dir.path().join("wt");
    let branch_name = "claude-code/survives-removal";
    let o = git_cmd(
        &[
            "worktree",
            "add",
            "-b",
            branch_name,
            wt_path.to_str().unwrap(),
            "main",
        ],
        &repo_path,
    )
    .await
    .unwrap();
    assert!(
        o.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );

    tokio::fs::write(wt_path.join("file.txt"), "work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &wt_path).await;
    let _ = git_cmd(&["commit", "-m", "work"], &wt_path).await;

    let head_sha = current_head_sha(&wt_path).await.unwrap();
    record_hardened(&pool, &repo_path, branch_name, &head_sha, HardenTier::Full)
        .await
        .unwrap();
    assert_eq!(
        full_harden_marker_state(&pool, &repo_path, branch_name).await,
        HardenMarkerState::Fresh,
    );

    let o = git_cmd(
        &["worktree", "remove", "--force", wt_path.to_str().unwrap()],
        &repo_path,
    )
    .await
    .unwrap();
    assert!(o.status.success());

    assert_eq!(
        full_harden_marker_state(&pool, &repo_path, branch_name).await,
        HardenMarkerState::Fresh,
        "DB-backed marker must survive worktree removal",
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn floor_char_boundary_truncation_handles_multibyte() {
    let mut s = String::new();
    for _ in 0..198 {
        s.push('a');
    }
    s.push('\u{2014}');
    s.push_str("after");
    assert_eq!(s.len(), 206);

    let safe_end = s.floor_char_boundary(200.min(s.len()));
    let truncated = &s[..safe_end];
    assert_eq!(truncated.len(), 198);
    assert!(truncated.is_char_boundary(truncated.len()));

    let short = "h\u{00e9}llo w\u{00f6}rld";
    let safe_end = short.floor_char_boundary(200.min(short.len()));
    let truncated = &short[..safe_end];
    assert_eq!(truncated, short);
}

#[tokio::test]
async fn auto_commit_preserving_marker_does_not_certify_dirty_source_edits() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;
    let branch = "feat-dirty-source";
    let _ = git_cmd(&["checkout", "-b", branch], &repo_path).await;
    tokio::fs::write(repo_path.join("lib.rs"), "pub fn v1() {}\n")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "v1"], &repo_path).await;

    let certified = current_head_sha(&repo_path).await.unwrap();
    record_hardened(&pool, &repo_path, branch, &certified, HardenTier::Full)
        .await
        .unwrap();

    tokio::fs::write(repo_path.join("lib.rs"), "pub fn unreviewed() {}\n")
        .await
        .unwrap();
    auto_commit_preserving_marker(&pool, &repo_path, &repo_path, branch, "auto-commit").await;

    let after = current_head_sha(&repo_path).await.unwrap();
    assert_ne!(after, certified, "dirty edit should be committed");
    let cert = HardenCertificate::load(&pool, &repo_path, branch)
        .await
        .expect("old certificate remains recorded");
    assert!(cert.covers(&certified, HardenTier::Full));
    assert!(
        !cert.covers(&after, HardenTier::Full),
        "unreviewed source edit must not inherit the harden certificate"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn auto_commit_preserving_marker_restamps_plan_only_edits() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (_tmp, repo_path) = make_test_repo().await;
    let branch = "feat-dirty-plan";
    let _ = git_cmd(&["checkout", "-b", branch], &repo_path).await;
    tokio::fs::write(repo_path.join("lib.rs"), "pub fn v1() {}\n")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_path).await;
    let _ = git_cmd(&["commit", "-m", "v1"], &repo_path).await;

    let certified = current_head_sha(&repo_path).await.unwrap();
    record_hardened(&pool, &repo_path, branch, &certified, HardenTier::Full)
        .await
        .unwrap();

    tokio::fs::create_dir_all(repo_path.join("docs/plans"))
        .await
        .unwrap();
    tokio::fs::write(repo_path.join("docs/plans/note.md"), "# Plan note\n")
        .await
        .unwrap();
    auto_commit_preserving_marker(&pool, &repo_path, &repo_path, branch, "auto-commit").await;

    let after = current_head_sha(&repo_path).await.unwrap();
    assert_ne!(after, certified);
    let cert = HardenCertificate::load(&pool, &repo_path, branch)
        .await
        .expect("certificate should be re-stamped");
    assert!(
        cert.covers(&after, HardenTier::Full),
        "plan-only auto-commit preserves the fresh certificate"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}
