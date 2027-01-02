use super::*;

async fn make_test_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().to_path_buf();
    let _ = git_cmd(&["init"], &repo).await;
    let _ = git_cmd(&["checkout", "-b", "main"], &repo).await;
    tokio::fs::write(repo.join("init.txt"), "initial")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "initial commit"], &repo).await;
    (tmp, repo)
}

async fn rev_parse(repo: &Path, refname: &str) -> String {
    String::from_utf8_lossy(&git_cmd(&["rev-parse", refname], repo).await.unwrap().stdout)
        .trim()
        .to_string()
}

#[tokio::test]
async fn revert_fast_forward_commits() {
    let (_tmp, repo) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo).await;
    tokio::fs::write(repo.join("feature.txt"), "feature work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add feature"], &repo).await;

    let pre_sha = rev_parse(&repo, "main").await;
    let post_sha = rev_parse(&repo, "feature").await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    let _ = git_cmd(&["merge", "--ff-only", "feature"], &repo).await;

    assert!(repo.join("feature.txt").exists());

    let result = revert_with_shas(
        &crate::core::repository_lock::held_for_test(),
        &repo,
        &pre_sha,
        &post_sha,
        "feature",
    )
    .await;
    assert!(result.is_ok(), "revert should succeed: {:?}", result.err());

    assert!(
        !repo.join("feature.txt").exists(),
        "feature.txt should be removed after revert"
    );
}

#[tokio::test]
async fn revert_catchup_merge_uses_correct_parent() {
    let (_tmp, repo) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo).await;
    tokio::fs::write(repo.join("feature.txt"), "feature work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add feature"], &repo).await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    tokio::fs::write(repo.join("main-work.txt"), "main work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "main work"], &repo).await;

    let pre_sha = rev_parse(&repo, "main").await;

    let _ = git_cmd(&["checkout", "feature"], &repo).await;
    let _ = git_cmd(&["merge", "main", "--no-edit"], &repo).await;
    let post_sha = rev_parse(&repo, "feature").await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    let _ = git_cmd(&["merge", "--ff-only", "feature"], &repo).await;

    assert!(repo.join("feature.txt").exists());
    assert!(repo.join("main-work.txt").exists());

    let result = revert_with_shas(
        &crate::core::repository_lock::held_for_test(),
        &repo,
        &pre_sha,
        &post_sha,
        "feature",
    )
    .await;
    assert!(result.is_ok(), "revert should succeed: {:?}", result.err());

    assert!(
        !repo.join("feature.txt").exists(),
        "feature.txt should be removed — branch changes should be reverted"
    );
    assert!(
        repo.join("main-work.txt").exists(),
        "main-work.txt should remain — main's changes should be preserved"
    );
}

#[tokio::test]
async fn revert_regular_merge_uses_correct_parent() {
    let (_tmp, repo) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo).await;
    tokio::fs::write(repo.join("feature.txt"), "feature work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add feature"], &repo).await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    tokio::fs::write(repo.join("main-work.txt"), "main work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "main work"], &repo).await;

    let pre_sha = rev_parse(&repo, "main").await;

    let _ = git_cmd(&["merge", "feature", "--no-edit"], &repo).await;
    let post_sha = rev_parse(&repo, "main").await;

    assert!(repo.join("feature.txt").exists());
    assert!(repo.join("main-work.txt").exists());

    let result = revert_with_shas(
        &crate::core::repository_lock::held_for_test(),
        &repo,
        &pre_sha,
        &post_sha,
        "feature",
    )
    .await;
    assert!(result.is_ok(), "revert should succeed: {:?}", result.err());

    assert!(
        !repo.join("feature.txt").exists(),
        "feature.txt should be removed — branch changes should be reverted"
    );
    assert!(
        repo.join("main-work.txt").exists(),
        "main-work.txt should remain — main's changes should be preserved"
    );
}

#[tokio::test]
async fn revert_multiple_fast_forward_commits() {
    let (_tmp, repo) = make_test_repo().await;

    let pre_sha = rev_parse(&repo, "main").await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo).await;
    tokio::fs::write(repo.join("a.txt"), "a").await.unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add a"], &repo).await;
    tokio::fs::write(repo.join("b.txt"), "b").await.unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add b"], &repo).await;

    let post_sha = rev_parse(&repo, "feature").await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    let _ = git_cmd(&["merge", "--ff-only", "feature"], &repo).await;

    assert!(repo.join("a.txt").exists());
    assert!(repo.join("b.txt").exists());

    let result = revert_with_shas(
        &crate::core::repository_lock::held_for_test(),
        &repo,
        &pre_sha,
        &post_sha,
        "feature",
    )
    .await;
    assert!(result.is_ok(), "revert should succeed: {:?}", result.err());

    assert!(
        !repo.join("a.txt").exists(),
        "a.txt should be removed after revert"
    );
    assert!(
        !repo.join("b.txt").exists(),
        "b.txt should be removed after revert"
    );
}

#[tokio::test]
async fn revert_fast_forward_range_containing_a_merge_of_main() {
    let (_tmp, repo) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo).await;
    tokio::fs::write(repo.join("feature.txt"), "feature")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add feature"], &repo).await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    tokio::fs::write(repo.join("main-work.txt"), "main")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "main work"], &repo).await;
    let pre_sha = rev_parse(&repo, "main").await;

    let _ = git_cmd(&["checkout", "feature"], &repo).await;
    let _ = git_cmd(&["merge", "main", "--no-edit"], &repo).await;
    tokio::fs::write(repo.join("fix.txt"), "fix").await.unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "harden fix"], &repo).await;
    let post_sha = rev_parse(&repo, "feature").await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    let _ = git_cmd(&["merge", "--ff-only", "feature"], &repo).await;

    let result = revert_with_shas(
        &crate::core::repository_lock::held_for_test(),
        &repo,
        &pre_sha,
        &post_sha,
        "feature",
    )
    .await;
    assert!(result.is_ok(), "revert should succeed: {:?}", result.err());

    assert!(!repo.join("feature.txt").exists(), "branch work reverted");
    assert!(!repo.join("fix.txt").exists(), "harden fix reverted");
    assert!(repo.join("main-work.txt").exists(), "main's work kept");
}

#[test]
fn a_live_resolver_owns_its_change_merge() {
    assert_eq!(
        decide_merge_ownership(Some(true), true),
        MergeOwnership::ResolverOwnsIt
    );
}

#[test]
fn a_stranded_pairing_with_no_resolver_does_not_block_apply() {
    assert_eq!(
        decide_merge_ownership(Some(true), false),
        MergeOwnership::CallerMayMerge
    );
}

#[test]
fn a_closed_pairing_never_blocks_apply() {
    assert_eq!(
        decide_merge_ownership(Some(false), true),
        MergeOwnership::CallerMayMerge
    );
    assert_eq!(
        decide_merge_ownership(Some(false), false),
        MergeOwnership::CallerMayMerge
    );
}

#[test]
fn an_unanswerable_pairing_probe_refuses_only_while_a_resolver_is_present() {
    assert_eq!(
        decide_merge_ownership(None, true),
        MergeOwnership::ResolverOwnsIt
    );
    assert_eq!(
        decide_merge_ownership(None, false),
        MergeOwnership::CallerMayMerge
    );
}

#[test]
fn apply_result_applied_without_restart() {
    let cid = Uuid::new_v4();
    let tid = Uuid::new_v4();
    let result = ApplyResult::applied(cid, Some(tid), false);
    assert_eq!(result.status, ApplyStatus::Applied);
    assert_eq!(result.change_id, cid);
    assert_eq!(result.thread_id, Some(tid));
    assert!(!result.restart_required);
    assert!(result.conflict_thread_id.is_none());
    assert!(result.review_thread_id.is_none());
    assert!(!result.message.contains("restart"));
}

#[test]
fn apply_result_applied_with_restart() {
    let cid = Uuid::new_v4();
    let result = ApplyResult::applied(cid, None, true);
    assert_eq!(result.status, ApplyStatus::Applied);
    assert!(result.restart_required);
    assert!(
        result.message.contains("restart"),
        "message should mention restart: {}",
        result.message
    );
    assert!(result.conflict_thread_id.is_none());
    assert!(result.review_thread_id.is_none());
}

#[test]
fn apply_result_applied_with_merge_carries_shas_and_counts() {
    let cid = Uuid::new_v4();
    let tid = Uuid::new_v4();
    let pre = "0".repeat(40);
    let post = "1".repeat(40);
    let commits = vec!["fix: a".to_string(), "fix: b".to_string()];
    let result = ApplyResult::applied_with_merge(
        cid,
        Some(tid),
        false,
        pre.clone(),
        post.clone(),
        &commits,
        5,
    );
    assert_eq!(result.status, ApplyStatus::Applied);
    assert_eq!(result.change_id, cid);
    assert_eq!(result.thread_id, Some(tid));
    assert_eq!(result.previous_commit.as_deref(), Some(pre.as_str()));
    assert_eq!(result.applied_commit.as_deref(), Some(post.as_str()));
    assert_eq!(result.commits_applied, 2);
    assert_eq!(result.files_changed, 5);
}

#[test]
fn now_epoch_millis_is_reasonable() {
    let ms = now_epoch_millis();
    assert!(
        ms > 1_767_225_600_000,
        "epoch millis {} is too small (before 2026)",
        ms
    );
    assert!(
        ms < 4_102_444_800_000,
        "epoch millis {} is too large (after 2100)",
        ms
    );
}

#[tokio::test]
async fn revert_merge_with_wrong_pre_sha_fails() {
    let (_tmp, repo) = make_test_repo().await;

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo).await;
    tokio::fs::write(repo.join("feature.txt"), "feature")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add feature"], &repo).await;

    let _ = git_cmd(&["checkout", "main"], &repo).await;
    tokio::fs::write(repo.join("main-work.txt"), "main")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "main work"], &repo).await;

    let _ = git_cmd(&["merge", "feature", "--no-edit"], &repo).await;
    let post_sha = rev_parse(&repo, "main").await;

    let result = revert_with_shas(
        &crate::core::repository_lock::held_for_test(),
        &repo,
        "0000000000000000000000000000000000000000",
        &post_sha,
        "feature",
    )
    .await;
    assert!(
        result.is_err(),
        "should fail when pre_sha doesn't match any parent"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("does not match any parent"),
        "error should explain the mismatch: {}",
        err
    );
}

async fn make_repo_with_worktree() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    tempfile::TempDir,
    std::path::PathBuf,
) {
    let (tmp, repo) = make_test_repo().await;

    let wt_tmp = tempfile::tempdir().unwrap();
    let wt_dir = wt_tmp.path().join("wt");

    let _ = git_cmd(
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            wt_dir.to_str().unwrap(),
            "main",
        ],
        &repo,
    )
    .await;
    tokio::fs::write(wt_dir.join("feature.txt"), "feature work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &wt_dir).await;
    let _ = git_cmd(&["commit", "-m", "add feature"], &wt_dir).await;
    let _ = git_cmd(&["checkout", "main"], &repo).await;

    (tmp, repo, wt_tmp, wt_dir)
}

#[tokio::test]
async fn apply_keeps_worktree_and_resets_branch_to_main() {
    let (_tmp, repo, _wt_tmp, wt_dir) = make_repo_with_worktree().await;

    let merge = catchup_and_ff_to_main(&repo, &wt_dir, "feature")
        .await
        .expect("ff merge should succeed for a fast-forwardable branch");
    let (pre_sha, post_sha) = merge;
    assert_ne!(pre_sha, post_sha, "main should advance");

    let reset = reset_worktree_to_main_after_apply(&wt_dir).await;
    assert!(reset.is_ok(), "reset should succeed: {:?}", reset.err());

    assert!(
        wt_dir.exists(),
        "worktree dir should persist after Apply: {}",
        wt_dir.display()
    );
    assert!(
        wt_dir.join(".git").exists(),
        "worktree's .git pointer should still be valid"
    );

    let branch_check = git_cmd(&["rev-parse", "--verify", "feature"], &repo)
        .await
        .unwrap();
    assert!(
        branch_check.status.success(),
        "branch 'feature' should still exist: {}",
        String::from_utf8_lossy(&branch_check.stderr)
    );

    let branch_sha = rev_parse(&repo, "feature").await;
    let main_sha = rev_parse(&repo, "main").await;
    assert_eq!(
        branch_sha, main_sha,
        "branch should be at main HEAD after apply"
    );
}

#[tokio::test]
async fn reset_worktree_to_main_refuses_when_dirty() {
    let (_tmp, repo, _wt_tmp, wt_dir) = make_repo_with_worktree().await;

    let _ = catchup_and_ff_to_main(&repo, &wt_dir, "feature")
        .await
        .unwrap();

    tokio::fs::write(wt_dir.join("feature.txt"), "user edit after merge")
        .await
        .unwrap();

    let reset = reset_worktree_to_main_after_apply(&wt_dir).await;
    assert!(reset.is_err(), "reset must refuse when worktree is dirty");
    let err = reset.unwrap_err().to_string();
    assert!(
        err.contains("dirty"),
        "error should mention dirty state: {}",
        err
    );
    let contents = tokio::fs::read_to_string(wt_dir.join("feature.txt"))
        .await
        .unwrap();
    assert_eq!(
        contents, "user edit after merge",
        "user edit must be preserved when reset refuses"
    );
}

#[tokio::test]
async fn reset_worktree_to_main_is_noop_when_at_main_head() {
    let (_tmp, repo, _wt_tmp, wt_dir) = make_repo_with_worktree().await;

    let _ = catchup_and_ff_to_main(&repo, &wt_dir, "feature")
        .await
        .unwrap();

    let pre = rev_parse(&wt_dir, "HEAD").await;
    let reset = reset_worktree_to_main_after_apply(&wt_dir).await;
    assert!(reset.is_ok());
    let post = rev_parse(&wt_dir, "HEAD").await;
    assert_eq!(pre, post, "no SHA movement on a no-op reset");
}

#[tokio::test]
async fn apply_round_trip_branch_can_advance_again() {
    let (_tmp, repo, _wt_tmp, wt_dir) = make_repo_with_worktree().await;

    let _ = catchup_and_ff_to_main(&repo, &wt_dir, "feature")
        .await
        .unwrap();
    reset_worktree_to_main_after_apply(&wt_dir).await.unwrap();

    tokio::fs::write(wt_dir.join("turn2.txt"), "second turn work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &wt_dir).await;
    let commit = git_cmd(&["commit", "-m", "turn 2"], &wt_dir).await.unwrap();
    assert!(
        commit.status.success(),
        "commit on preserved branch must succeed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );

    let merge = catchup_and_ff_to_main(&repo, &wt_dir, "feature").await;
    assert!(
        merge.is_ok(),
        "second ff-merge round-trip should succeed: {:?}",
        merge.err()
    );
    reset_worktree_to_main_after_apply(&wt_dir).await.unwrap();

    assert!(wt_dir.exists());
    let branch_check = git_cmd(&["rev-parse", "--verify", "feature"], &repo)
        .await
        .unwrap();
    assert!(
        branch_check.status.success(),
        "branch must persist across multiple applies"
    );
    let branch_sha = rev_parse(&repo, "feature").await;
    let main_sha = rev_parse(&repo, "main").await;
    assert_eq!(branch_sha, main_sha);
}

#[tokio::test]
async fn discard_resets_worktree_and_preserves_branch() {
    let (_tmp, repo, _wt_tmp, wt_dir) = make_repo_with_worktree().await;

    let main_sha_before = rev_parse(&repo, "main").await;
    let branch_sha_before = rev_parse(&repo, "feature").await;
    assert_ne!(
        main_sha_before, branch_sha_before,
        "precondition: branch must be ahead of main"
    );

    let reset = reset_worktree_to_main_after_discard(&wt_dir).await;
    assert!(
        reset.is_ok(),
        "discard reset should succeed: {:?}",
        reset.err()
    );

    assert!(
        wt_dir.exists(),
        "worktree dir must persist after discard: {}",
        wt_dir.display()
    );
    assert!(
        wt_dir.join(".git").exists(),
        "worktree's .git pointer must still be valid"
    );

    let branch_check = git_cmd(&["rev-parse", "--verify", "feature"], &repo)
        .await
        .unwrap();
    assert!(
        branch_check.status.success(),
        "branch 'feature' must still exist: {}",
        String::from_utf8_lossy(&branch_check.stderr)
    );

    let branch_sha_after = rev_parse(&repo, "feature").await;
    let main_sha_after = rev_parse(&repo, "main").await;
    assert_eq!(
        branch_sha_after, main_sha_after,
        "branch must be reset to main HEAD after discard"
    );

    assert!(
        !wt_dir.join("feature.txt").exists(),
        "discarded commit's file must be removed from the worktree"
    );
}

#[tokio::test]
async fn discard_resets_even_when_worktree_is_dirty() {
    let (_tmp, _repo, _wt_tmp, wt_dir) = make_repo_with_worktree().await;

    tokio::fs::write(wt_dir.join("scratch.txt"), "throw me away")
        .await
        .unwrap();
    tokio::fs::write(wt_dir.join("feature.txt"), "dirty edit")
        .await
        .unwrap();

    let reset = reset_worktree_to_main_after_discard(&wt_dir).await;
    assert!(
        reset.is_ok(),
        "discard reset must succeed even when dirty: {:?}",
        reset.err()
    );

    assert!(
        !wt_dir.join("feature.txt").exists(),
        "tracked file from discarded commits must be removed"
    );
    assert!(
        !wt_dir.join("scratch.txt").exists(),
        "untracked file must be removed by clean -fd"
    );
}

#[tokio::test]
async fn discard_round_trip_branch_can_advance_again() {
    let (_tmp, repo, _wt_tmp, wt_dir) = make_repo_with_worktree().await;

    reset_worktree_to_main_after_discard(&wt_dir).await.unwrap();

    tokio::fs::write(wt_dir.join("turn2.txt"), "second turn work")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &wt_dir).await;
    let commit = git_cmd(&["commit", "-m", "turn 2"], &wt_dir).await.unwrap();
    assert!(
        commit.status.success(),
        "commit on preserved branch must succeed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );

    reset_worktree_to_main_after_discard(&wt_dir).await.unwrap();

    assert!(wt_dir.exists());
    let branch_check = git_cmd(&["rev-parse", "--verify", "feature"], &repo)
        .await
        .unwrap();
    assert!(
        branch_check.status.success(),
        "branch must persist across multiple discards"
    );
    let branch_sha = rev_parse(&repo, "feature").await;
    let main_sha = rev_parse(&repo, "main").await;
    assert_eq!(branch_sha, main_sha);
}

#[test]
fn tier2_merge_session_is_detached_from_the_caller_future() {
    let source = include_str!("change_ops/apply.rs");

    let call = source
        .find("run_merge_session_tier2(")
        .expect("Tier 2 must still drive a merge session");
    let spawn = source
        .find("spawn_cc_task_guarded(")
        .expect("the Tier-2 merge must be handed to a spawned task");

    assert!(
        spawn < call,
        "the Tier-2 merge session must be spawned, not awaited inline — an HTTP \
         handler's future must never own a coding-agent session (the caller \
         disconnecting would kill the merge and leave a phantom session behind)"
    );

    let tail = &source[call..];
    let window_end = tail.find("// Tier 3: No worktree").unwrap_or(tail.len());
    let after_spawn = &tail[..window_end];
    assert!(
        after_spawn.contains("ApplyResult::conflict("),
        "after spawning the merge, Tier 2 must return ApplyResult::conflict so \
         the caller stops waiting. Body was:\n{}",
        after_spawn
    );

    assert!(
        after_spawn.contains("discard_orphaned_pending_siblings"),
        "the detached Tier-2 task must reconcile orphaned sibling pending changes — \
         apply_change's gate can't, because this path returns Conflict before the \
         merge lands. Body was:\n{}",
        after_spawn
    );
    assert!(
        after_spawn.contains("c.status() == ChangeStatus::Applied"),
        "the detached reconcile must be gated on the change really applying, not on \
         the merge task merely finishing. Body was:\n{}",
        after_spawn
    );
}

#[test]
fn a_live_session_harden_re_enters_the_apply() {
    let apply = include_str!("change_ops/apply.rs");
    let send = apply
        .find(".request_hardening_in_session(thread_id, &session.msg_tx)")
        .expect("the live-session arm still routes hardening through the session");
    let arm = &apply[send..];
    let arm = &arm[..arm
        .find("ApplyResult::hardening(")
        .expect("the arm reports hardening")];
    assert!(
        arm.contains("Ok(answered) =>") && arm.contains("spawn_apply_after_session_harden("),
        "the live-session harden must hand its receiver to the follow-up apply. Arm was:\n{arm}"
    );

    let spawn = include_str!("../../../lucidos-agent-loop/src/engine/coding_agent/spawn.rs");
    let production = &spawn[..spawn.find("\n#[cfg(test)]").unwrap()];
    let follow_up = &production[production
        .find("fn spawn_apply_after_session_harden(")
        .unwrap()..];
    let follow_up = &follow_up[..follow_up.find("\n    }\n").unwrap()];
    let turn = follow_up.find("wait_for_prompt_turn(").unwrap();
    let settle = follow_up.find(".hardening_settle(").unwrap();
    let apply_again = follow_up.find(".apply_after_hardening(").unwrap();
    assert!(
        turn < settle && settle < apply_again,
        "the follow-up waits for the turn, then its settle, then applies"
    );
    let settle = &production[production.find("async fn hardening_settle(").unwrap()..];
    let settle = &settle[..settle.find("\n    }\n").unwrap()];
    assert!(
        settle.contains("wait_until_settled(") && settle.contains("HardeningRun::Unsettled"),
        "a turn that never settles must not apply: its proposal may still write the branch"
    );

    let after = &production[production.find("async fn apply_after_hardening(").unwrap()..];
    let after = &after[..after.find("\n    }\n").unwrap()];
    let resolve = after
        .find(".change_to_apply(")
        .expect("a hardening turn can withdraw the asked change and propose the branch again");
    assert!(resolve < after.find(".apply_change(").unwrap());
    assert!(
        !after.contains("ThreadEvent::ChangeApplyFailed"),
        "every post-hardening failure goes through an emitter that notifies Apply All"
    );
    let unsettled = &after[after.find("HardeningRun::Unsettled =>").unwrap()..];
    let unsettled = &unsettled[..unsettled.find("return;").unwrap()];
    assert!(
        unsettled.contains("emit_apply_failed(")
            && !unsettled.contains("apply_change(")
            && !unsettled.contains("apply_change_for_batch("),
        "an unsettled hardening turn reports the apply failed. Arm was:\n{unsettled}"
    );
    assert!(
        after.contains(".apply_change_for_batch("),
        "post-hardening apply preserves batch_id for Apply All members"
    );
}

#[test]
fn api_handlers_never_drive_a_coding_agent_session_directly() {
    for (name, source) in [
        (
            "api/chat.rs",
            include_str!("../../../lucidos-api-threads/src/api/chat.rs"),
        ),
        (
            "api/coding_agent.rs",
            include_str!("../../../lucidos-api/src/api/coding_agent.rs"),
        ),
        (
            "api/changes.rs",
            include_str!("../../../lucidos-api-threads/src/api/changes.rs"),
        ),
        (
            "api/history.rs",
            include_str!("../../../lucidos-api-threads/src/api/history.rs"),
        ),
    ] {
        assert!(
            !source.contains("run_direct_agent("),
            "{name} calls run_direct_agent directly — an HTTP handler must never own a \
             coding-agent session; hand it to a spawned task and answer the caller \
             immediately (see the Tier-2 detach in change_ops/apply.rs)"
        );
    }
}

fn apply_change_call_offsets(source: &str) -> Vec<usize> {
    let mut calls = Vec::new();
    for needle in [".apply_change(", ".apply_change_for_batch("] {
        let mut cursor = 0;
        while let Some(hit) = source[cursor..].find(needle) {
            let call = cursor + hit;
            cursor = call + 1;
            let line_start = source[..call].rfind('\n').map_or(0, |i| i + 1);
            if source[line_start..call].contains("//") {
                continue;
            }
            calls.push(call);
        }
    }
    calls.sort_unstable();
    calls
}

const APPLY_CHANGE_CALLERS: &[(&str, &str)] = &[
    (
        "api/changes.rs",
        "requesting: the Apply button, via guard_change_action",
    ),
    (
        "api/chat.rs",
        "internal: auto-apply of the change a chat turn just produced",
    ),
    (
        "engine/agent_session/apply_now.rs",
        "internal: the session's own Apply Now, mid-turn by design",
    ),
    (
        "engine/apply_all_driver.rs",
        "internal: the batch driver, which drops unsettled members up front",
    ),
    (
        "engine/coding_agent/spawn.rs",
        "internal: auto-apply once hardening finishes",
    ),
    (
        "engine/ports/landing.rs",
        "port facade: forwards LucidosEngine::apply_change to LandingPort",
    ),
    (
        "engine/standing_apply.rs",
        "internal: the resolver, which fires BECAUSE the thread settled",
    ),
    (
        "engine/tools/mod.rs",
        "requesting: the `changes` LLM tool, via change_action_refusal",
    ),
    (
        "service.rs",
        "port impl: forwards LandingPort::apply_change to LandingServiceImpl",
    ),
];

fn apply_change_result_blocks(source: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    for call in apply_change_call_offsets(source) {
        let Some(open) = source[call..].find('{').map(|i| call + i) else {
            continue;
        };
        let mut depth = 0usize;
        for (offset, ch) in source[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        blocks.push(&source[open..=open + offset]);
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    blocks
}

mod unknown_worktree_lookup_is_not_a_no {

    use super::super::apply::resolve_harden_worktree;
    use super::super::discard::settle_discarded_branch;
    use super::{git_cmd, rev_parse};
    use crate::engine::git_ops::WorktreeLookup;
    use crate::test_support::make_repo_and_worktree;
    use std::path::PathBuf;
    use uuid::Uuid;

    const BRANCH: &str = "lucidos-claude-code-repo-add-streaks-1c0ffee0";
    const UNHELD: &str = "lucidos-claude-code-repo-no-tree-2d0ffee0";

    async fn repo_with_live_harden_worktree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let (tmp, repo, _wt) = make_repo_and_worktree(BRANCH).await;
        git_cmd(&["branch", UNHELD, "main"], &repo).await.unwrap();

        let harden = tmp.path().join("harden-1c0ffee0");
        git_cmd(
            &[
                "worktree",
                "add",
                harden.to_str().unwrap(),
                "-b",
                "harden-work",
            ],
            &repo,
        )
        .await
        .unwrap();
        std::fs::write(harden.join("uncommitted.txt"), "hardening in progress").unwrap();
        (tmp, repo, harden)
    }

    #[tokio::test]
    async fn an_unknown_lookup_never_clears_the_hardening_worktree() {
        let (_tmp, repo, harden) = repo_with_live_harden_worktree().await;

        let err = resolve_harden_worktree(&repo, BRANCH, &harden, WorktreeLookup::Unknown)
            .await
            .expect_err("an unanswerable lookup must refuse, not clear the tree");
        assert!(
            err.contains("Try Apply again"),
            "the refusal must say the click is retryable; got: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(harden.join("uncommitted.txt")).unwrap(),
            "hardening in progress",
            "a live hardening session's uncommitted work must survive the refusal"
        );
    }

    #[tokio::test]
    async fn a_not_found_lookup_clears_and_recreates_the_hardening_worktree() {
        let (_tmp, repo, harden) = repo_with_live_harden_worktree().await;

        let path = resolve_harden_worktree(&repo, UNHELD, &harden, WorktreeLookup::NotFound)
            .await
            .expect("no worktree holds the branch, so a fresh one is created");

        assert_eq!(path, harden, "the fresh tree lands at the path Apply chose");
        assert!(
            !harden.join("uncommitted.txt").exists(),
            "NotFound clears the tree, which is what Unknown must never do"
        );
    }

    async fn repo_with_orphan_branch_ahead_of_main() -> (tempfile::TempDir, PathBuf) {
        let (tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
        std::fs::write(wt.join("work.txt"), "the only copy").unwrap();
        git_cmd(&["add", "."], &wt).await.unwrap();
        git_cmd(&["commit", "-m", "feat: work"], &wt).await.unwrap();
        git_cmd(
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
            &repo,
        )
        .await
        .unwrap();
        (tmp, repo)
    }

    #[tokio::test]
    async fn an_unknown_lookup_never_moves_the_discarded_branch_ref() {
        let (_tmp, repo) = repo_with_orphan_branch_ahead_of_main().await;

        let before = rev_parse(&repo, BRANCH).await;
        assert_ne!(
            before,
            rev_parse(&repo, "main").await,
            "setup: the branch holds a commit main does not"
        );

        settle_discarded_branch(&repo, BRANCH, Uuid::new_v4(), WorktreeLookup::Unknown)
            .await
            .expect("the change is still discarded; only the ref move is skipped");

        assert_eq!(
            rev_parse(&repo, BRANCH).await,
            before,
            "git branch -f moves a ref with no old-value guard, so an unanswerable \
             lookup must not run it over the only copy of the work"
        );
    }

    #[tokio::test]
    async fn a_not_found_lookup_still_resets_the_discarded_branch_ref() {
        let (_tmp, repo) = repo_with_orphan_branch_ahead_of_main().await;

        settle_discarded_branch(&repo, BRANCH, Uuid::new_v4(), WorktreeLookup::NotFound)
            .await
            .expect("git branch -f runs when git said no worktree holds the branch");

        assert_eq!(
            rev_parse(&repo, BRANCH).await,
            rev_parse(&repo, "main").await,
            "the discarded branch is back at main"
        );
    }

    #[tokio::test]
    async fn a_branch_checked_out_in_the_primary_checkout_is_never_reset() {
        let (_tmp, repo, _wt) = make_repo_and_worktree(BRANCH).await;
        git_cmd(&["checkout", "-b", UNHELD], &repo).await.unwrap();
        std::fs::write(repo.join("tracked-work.txt"), "committed on the branch").unwrap();
        git_cmd(&["add", "tracked-work.txt"], &repo).await.unwrap();
        git_cmd(&["commit", "-m", "feat: work"], &repo)
            .await
            .unwrap();
        std::fs::write(repo.join("scratch.txt"), "the user's untracked notes").unwrap();
        let before = rev_parse(&repo, UNHELD).await;

        settle_discarded_branch(
            &repo,
            UNHELD,
            Uuid::new_v4(),
            WorktreeLookup::Found(repo.clone()),
        )
        .await
        .expect("the change is still discarded; the primary checkout is left alone");

        assert_eq!(
            std::fs::read_to_string(repo.join("scratch.txt")).unwrap(),
            "the user's untracked notes",
            "git clean -fd must not run in the primary checkout"
        );
        assert_eq!(rev_parse(&repo, UNHELD).await, before);
    }
}

mod guard_tests {
    #[test]
    fn every_merging_apply_result_keeps_the_requested_build_outcome() {
        for source in [
            include_str!("change_ops/apply.rs"),
            include_str!("landing_lane/driver.rs"),
        ] {
            for block in source.split("ApplyResult::applied_with_merge(").skip(1) {
                let end = block.find(".with_version_build(build_request)");
                assert!(
                    end.is_some_and(|end| end < 500),
                    "Apply dropped its build outcome"
                );
            }
        }
        let api = include_str!("../../../lucidos-api-threads/src/api/history.rs");
        assert!(api.contains("join_or_start_background_rebuild"));
        assert!(api.contains("restart_background_rebuild"));
    }

    use super::*;
    use crate::test_support::source_scan::production_sources;

    #[test]
    fn apply_change_callers_do_not_re_announce_the_failure() {
        for (path, source) in production_sources() {
            for block in apply_change_result_blocks(&source) {
                for banned in ["emit_apply_failed(", "ThreadEvent::ChangeApplyFailed"] {
                    assert!(
                        !block.contains(banned),
                        "{path} handles an apply_change result with `{banned}`. The apply path \
                     already emitted that failure, so this draws the same card twice. Log it \
                     and let the event stand, as apply_all_driver.rs does. Block was:\n{block}"
                    );
                }
            }
        }
    }

    #[test]
    fn every_apply_change_caller_is_classified() {
        let mut found: Vec<String> = production_sources()
            .into_iter()
            .filter(|(_, source)| !apply_change_call_offsets(source).is_empty())
            .map(|(path, _)| path)
            .collect();
        found.sort();
        let mut enrolled: Vec<String> = APPLY_CHANGE_CALLERS
            .iter()
            .map(|(path, _)| (*path).to_string())
            .collect();
        enrolled.sort();
        assert_eq!(
            found, enrolled,
            "the set of apply_change callers moved. Add the file to APPLY_CHANGE_CALLERS with its \
         reason. A surface a person or an agent drives must call \
         api::changes::change_action_refusal first, or it will merge a branch whose coding agent \
         is still writing to it. An engine-internal path must not."
        );
    }
}

#[test]
fn apply_result_wire_explains_the_same_deferred_request() {
    let result = ApplyResult::applied(Uuid::new_v4(), None, true)
        .with_version_build(crate::engine::build_deferral::BuildRequest::Deferred(2));
    let wire = serde_json::to_value(result).unwrap();
    assert_eq!(wire["status"], "applied");
    assert_eq!(wire["version_build"], "deferred");
    assert_eq!(wire["deferred_coding_threads"], 2);
    assert_eq!(
        wire["message"],
        "Applied. The new version waits for 2 coding threads to finish."
    );
}

#[test]
fn apply_result_wire_distinguishes_started_and_no_build() {
    for (request, expected) in [
        (
            crate::engine::build_deferral::BuildRequest::Started,
            "started",
        ),
        (crate::engine::build_deferral::BuildRequest::None, "none"),
    ] {
        let result = ApplyResult::applied(Uuid::new_v4(), None, true).with_version_build(request);
        let wire = serde_json::to_value(result).unwrap();
        assert_eq!(wire["version_build"], expected);
        assert_eq!(wire["deferred_coding_threads"], 0);
    }
}

async fn thread_rows(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_refusing_hook_stops_an_apply_before_its_request_is_recorded() {
    use crate::test_support::{
        hook_refusals, install_refusing_hook, setup_test_db, start_cc_session, teardown_test_db,
    };
    use apply_outcome_tracking::{make_committed_branch, seed_proposed};
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let branch = "claude-code/gated-apply";
    let (_tmp, repo, _wt, head) = make_committed_branch(branch, "note.txt", "work").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    let thread_id = Uuid::new_v4();
    start_cc_session(&engine.event_bus, thread_id, branch, None).await;
    let change_id = seed_proposed(
        &engine.event_bus,
        thread_id,
        branch,
        &repo,
        vec!["note.txt".into()],
        Some(head.clone()),
    )
    .await;
    let asker = install_refusing_hook(
        &engine.event_bus,
        "require-a-plan",
        "ChangeApplyRequested",
        "No plan approved.",
    )
    .await;

    let error = service.apply_change(change_id, None).await.unwrap_err();

    assert!(error.to_string().contains("No plan approved."), "{error}");
    let asks = asker.asked();
    assert_eq!(asks[0].payload["snapshot_sha"], head);
    assert_eq!(asks[0].payload["files"], serde_json::json!(["note.txt"]));
    assert_eq!(
        thread_rows(&pool, thread_id, "ChangeApplyRequested").await,
        0
    );
    assert_eq!(
        thread_rows(&pool, thread_id, "ChangeApplyAnswered").await,
        0
    );
    let announced: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'error' FROM events \
         WHERE thread_id = $1 AND event_type = 'ChangeApplyFailed'",
    )
    .bind(thread_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(announced.len(), 1, "{announced:?}");
    assert!(announced[0].contains("No plan approved."), "{announced:?}");
    assert_eq!(hook_refusals(&pool, "require-a-plan").await, 1);
    let change = engine
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap();
    assert!(change.is_pending(), "{:?}", change.state);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_after_hardening_follows_the_proposal_that_replaced_its_change() {
    use crate::engine::event_bus::BusEvent;
    use crate::engine::thread_events::{EventMeta, ThreadEvent};
    use crate::test_support::{setup_test_db, start_cc_session, teardown_test_db};
    use apply_outcome_tracking::seed_proposed;
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let repo = std::path::Path::new("/tmp/replaced-change-repo");
    let branch = "claude-code/replaced-change";
    let thread_id = Uuid::new_v4();
    start_cc_session(&engine.event_bus, thread_id, branch, None).await;
    let other = "claude-code/other-change";
    let other_thread = Uuid::new_v4();
    start_cc_session(&engine.event_bus, other_thread, other, None).await;
    let requested = seed_proposed(&engine.event_bus, thread_id, branch, repo, vec![], None).await;
    assert_eq!(
        engine.changes().change_to_apply(requested).await.unwrap(),
        requested
    );
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ChangeWithdrawn {
                change_id: requested.to_string(),
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
    seed_proposed(&engine.event_bus, other_thread, other, repo, vec![], None).await;
    let replacement = seed_proposed(&engine.event_bus, thread_id, branch, repo, vec![], None).await;
    assert_eq!(
        engine.changes().change_to_apply(requested).await.unwrap(),
        replacement,
        "a hardening turn withdrew the change Apply asked for and proposed its branch again"
    );
    teardown_test_db(&db).await;
}

mod apply_outcome_tracking {
    use super::*;
    use crate::engine::event_bus::BusEvent;
    use crate::engine::git_ops::{
        branch_head_sha, git_cmd, record_hardened, record_planned, HardenTier, PlanMarkerKind,
    };
    use crate::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};
    use crate::test_support::{
        boot_mock_engine, make_repo_and_worktree, setup_test_db, start_cc_session, teardown_test_db,
    };

    async fn read_events(
        pool: &sqlx::PgPool,
        thread_id: Uuid,
        event_type: &str,
    ) -> Vec<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT payload FROM events WHERE thread_id = $1 AND event_type = $2 ORDER BY sequence",
        )
        .bind(thread_id)
        .bind(event_type)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    pub(super) async fn seed_proposed(
        bus: &crate::engine::event_bus::EventBus,
        thread_id: Uuid,
        branch: &str,
        repo_root: &std::path::Path,
        files: Vec<String>,
        commit_sha: Option<String>,
    ) -> Uuid {
        let change_id = Uuid::new_v4();
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ChangeProposed {
                content: Default::default(),
                change_id: change_id.to_string(),
                description: Some("test change".into()),
                files,
                requires_restart: false,
                origin: None,
                commit_sha,
                branch_name: branch.into(),
                repo_root: repo_root.to_string_lossy().into_owned(),
                hardened: false,
                incomplete: false,
                set_aside: false,
                path: String::new(),
                diff: String::new(),
            },
            meta: EventMeta {
                channel: Some(EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
        change_id
    }

    pub(super) async fn make_committed_branch(
        branch: &str,
        file: &str,
        content: &str,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        String,
    ) {
        let (tmp, repo, wt) = make_repo_and_worktree(branch).await;
        std::fs::write(wt.join(file), content).unwrap();
        git_cmd(&["add", "."], &wt).await.unwrap();
        git_cmd(&["commit", "-m", "work"], &wt).await.unwrap();
        let sha = branch_head_sha(&repo, branch).await.unwrap();
        (tmp, repo, wt, sha)
    }

    #[tokio::test]
    async fn apply_change_records_request_and_answer_for_applied_return() {
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let branch = "claude-code/track-applied";
        let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "hello").await;
        let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
        service.start_landing_lane_driver();
        service.recover_landing_lane().await;
        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, branch, None).await;
        record_planned(
            &pool,
            &repo,
            branch,
            PlanMarkerKind::AcknowledgedSimple,
            None,
            Some("test simple"),
            &[],
            &head_sha,
        )
        .await
        .unwrap();
        record_hardened(&pool, &repo, branch, &head_sha, HardenTier::Full)
            .await
            .unwrap();
        let change_id = seed_proposed(
            &engine.event_bus,
            thread_id,
            branch,
            &repo,
            vec!["note.txt".into()],
            Some(head_sha.clone()),
        )
        .await;

        let result = service.apply_change(change_id, None).await.unwrap();
        assert_eq!(result.status, ApplyStatus::Applied);

        let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["attempt"], 1);
        assert_eq!(reqs[0]["commit_sha"], head_sha);
        assert_eq!(reqs[0]["snapshot_sha"], head_sha);
        assert_eq!(reqs[0]["files"], serde_json::json!(["note.txt"]));

        let answers = read_events(&pool, thread_id, "ChangeApplyAnswered").await;
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["change_id"], change_id.to_string());
        assert_eq!(answers[0]["status"], "applied");

        teardown_test_db(&db).await;
    }

    fn sh(dir: &Path, script: &str) {
        let done = std::process::Command::new("sh")
            .args(["-ec", script])
            .current_dir(dir)
            .status();
        assert!(done.unwrap().success(), "{script}");
    }

    /// Apply a change that `edit` makes, while a command that ran `before` is
    /// still running. Returns the workspace and the repairs of the two checks.
    async fn apply_in_a_protected_workspace(
        edit: &str,
        before: &str,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        Vec<crate::core::history_copy::RepairReport>,
    ) {
        use crate::core::history_copy::{HistoryCopy, HistorySave};
        use crate::core::repository_lock::MAIN_LOCKS;
        const WAIT: std::time::Duration = std::time::Duration::from_secs(60);

        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let branch = "claude-code/history-copy";
        let (tmp, repo, wt) = make_repo_and_worktree(branch).await;
        sh(
            &repo,
            "mkdir -p data/artifacts && echo one > data/artifacts/one.md && \
             echo two > data/artifacts/two.md && echo .lucidos/ > .gitignore && \
             git add -A && git commit -qm files",
        );
        sh(&wt, "git merge -q --ff-only main");
        sh(
            &wt,
            &format!("{edit} && git add -A && git commit -qm change"),
        );
        let head_sha = branch_head_sha(&repo, branch).await.unwrap();
        let (copy, mut reports) = HistoryCopy::new(repo.clone());
        MAIN_LOCKS.protect(copy);
        assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);

        let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
        service.start_landing_lane_driver();
        service.recover_landing_lane().await;
        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, branch, None).await;
        record_planned(
            &pool,
            &repo,
            branch,
            PlanMarkerKind::AcknowledgedSimple,
            None,
            Some("test simple"),
            &[],
            &head_sha,
        )
        .await
        .unwrap();
        record_hardened(&pool, &repo, branch, &head_sha, HardenTier::Full)
            .await
            .unwrap();
        let change_id = seed_proposed(
            &engine.event_bus,
            thread_id,
            branch,
            &repo,
            vec!["data/artifacts/one.md".into()],
            Some(head_sha),
        )
        .await;

        let running = MAIN_LOCKS.watch_command(None);
        sh(&repo, before);
        let result = service.apply_change(change_id, None).await.unwrap();
        assert_eq!(result.status, ApplyStatus::Applied, "{result:?}");
        drop(running);
        assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);
        let seen = std::iter::from_fn(|| reports.try_recv().ok()).collect();
        teardown_test_db(&db).await;
        (tmp, repo, seen)
    }

    #[tokio::test]
    async fn an_apply_during_a_wiping_command_repairs_it_and_lands_only_its_change() {
        let test = "engine::change_ops::tests::apply_outcome_tracking::\
                    an_apply_during_a_wiping_command_repairs_it_and_lands_only_its_change";
        if !crate::test_support::in_engine_child(test).await {
            return;
        }
        let edit = "echo three > data/artifacts/three.md";
        let (_tmp, repo, reports) = apply_in_a_protected_workspace(edit, "rm -rf .git data").await;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].result.is_ok(), "{reports:?}");
        for name in ["one", "two", "three"] {
            let path = format!("data/artifacts/{name}.md");
            let text = std::fs::read_to_string(repo.join(&path)).unwrap();
            assert_eq!(text, format!("{name}\n"));
            sh(&repo, &format!("git cat-file -e main:{path}"));
        }
        sh(&repo, "git fsck --full --strict");
    }

    #[tokio::test]
    async fn an_applied_change_that_removes_every_file_is_never_undone() {
        let test = "engine::change_ops::tests::apply_outcome_tracking::\
                    an_applied_change_that_removes_every_file_is_never_undone";
        if !crate::test_support::in_engine_child(test).await {
            return;
        }
        let (_tmp, repo, reports) = apply_in_a_protected_workspace("git rm -rq data", "true").await;
        assert_eq!(reports, []);
        assert!(!repo.join("data/artifacts/one.md").exists());
        sh(&repo, "test -z \"$(git ls-tree -r main -- data)\"");
    }

    #[tokio::test]
    async fn apply_change_records_request_and_answer_for_error_return() {
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let branch = "claude-code/track-error";
        let (_tmp, repo, _wt, head_sha) =
            make_committed_branch(branch, "lib.rs", "fn a() {}").await;
        let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, branch, None).await;
        let change_id = seed_proposed(
            &engine.event_bus,
            thread_id,
            branch,
            &repo,
            vec!["lib.rs".into()],
            Some(head_sha.clone()),
        )
        .await;

        let err = service.apply_change(change_id, None).await.unwrap_err();
        assert!(!err.to_string().is_empty());

        let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["attempt"], 1);
        assert_eq!(reqs[0]["commit_sha"], head_sha);

        let answers = read_events(&pool, thread_id, "ChangeApplyAnswered").await;
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["change_id"], change_id.to_string());
        assert_eq!(answers[0]["status"], "error");

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn apply_change_records_request_and_answer_for_conflict_return() {
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let branch = "claude-code/track-conflict";
        let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "a.txt", "work").await;
        let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, branch, None).await;
        let change_id = seed_proposed(
            &engine.event_bus,
            thread_id,
            branch,
            &repo,
            vec!["a.txt".into()],
            Some(head_sha.clone()),
        )
        .await;

        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::MergeConflictDetected {
                    change_id: change_id.to_string(),
                    files: vec!["a.txt".into()],
                    origin: None,
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();
        let (session, _rx) = crate::engine::AgentSession::for_test();
        engine
            .agent_sessions
            .lock()
            .await
            .insert(thread_id, session);
        service
            .bind_session_to_conflict_resolution(thread_id, change_id)
            .await;

        let result = service.apply_change(change_id, None).await.unwrap();
        assert_eq!(result.status, ApplyStatus::Conflict);

        let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["attempt"], 1);
        assert_eq!(reqs[0]["commit_sha"], head_sha);

        let answers = read_events(&pool, thread_id, "ChangeApplyAnswered").await;
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["change_id"], change_id.to_string());
        assert_eq!(answers[0]["status"], "conflict");

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn apply_change_records_request_and_answer_for_hardening_return() {
        let (pool, db) = setup_test_db().await;
        let (harden_tx, mut harden_rx) = tokio::sync::mpsc::unbounded_channel();
        let host = std::sync::Arc::new(crate::engine::agent_host::NoAgentHost {
            hardening_tx: Some(harden_tx),
            ..Default::default()
        });
        let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
        let branch = "claude-code/track-hardening";
        let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "a.rs", "fn x() {}").await;
        let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, branch, None).await;
        record_planned(
            &pool,
            &repo,
            branch,
            PlanMarkerKind::AcknowledgedSimple,
            None,
            Some("test simple"),
            &[],
            &head_sha,
        )
        .await
        .unwrap();
        let change_id = seed_proposed(
            &engine.event_bus,
            thread_id,
            branch,
            &repo,
            vec!["a.rs".into()],
            Some(head_sha.clone()),
        )
        .await;

        let result = service.apply_change(change_id, None).await.unwrap();
        assert_eq!(result.status, ApplyStatus::Hardening);
        assert_eq!(harden_rx.try_recv().unwrap(), Some(change_id));

        let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["attempt"], 1);
        assert_eq!(reqs[0]["commit_sha"], head_sha);

        let answers = read_events(&pool, thread_id, "ChangeApplyAnswered").await;
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["change_id"], change_id.to_string());
        assert_eq!(answers[0]["status"], "hardening");

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn apply_change_records_request_and_answer_for_queued_return() {
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let branch = "claude-code/track-queued";
        let (_tmp, repo, _wt, head_sha) =
            make_committed_branch(branch, "conflict.txt", "branch-version\n").await;
        std::fs::write(repo.join("conflict.txt"), "main-version\n").unwrap();
        git_cmd(&["add", "conflict.txt"], &repo).await.unwrap();
        git_cmd(&["commit", "-m", "main edit"], &repo)
            .await
            .unwrap();

        let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
        service.start_landing_lane_driver();
        service.recover_landing_lane().await;

        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, branch, None).await;
        record_planned(
            &pool,
            &repo,
            branch,
            PlanMarkerKind::AcknowledgedSimple,
            None,
            Some("test simple"),
            &[],
            &head_sha,
        )
        .await
        .unwrap();
        record_hardened(&pool, &repo, branch, &head_sha, HardenTier::Full)
            .await
            .unwrap();
        let change_id = seed_proposed(
            &engine.event_bus,
            thread_id,
            branch,
            &repo,
            vec!["conflict.txt".into()],
            Some(head_sha.clone()),
        )
        .await;

        let result = service.apply_change(change_id, None).await.unwrap();
        assert_eq!(result.status, ApplyStatus::Queued);

        let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["attempt"], 1);
        assert_eq!(reqs[0]["commit_sha"], head_sha);

        let answers = read_events(&pool, thread_id, "ChangeApplyAnswered").await;
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["change_id"], change_id.to_string());
        assert_eq!(answers[0]["status"], "queued");

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn apply_change_records_request_and_answer_when_branch_ref_is_missing() {
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let existing_branch = "claude-code/existing-repo-base";
        let (_tmp, repo, _wt, _head_sha) =
            make_committed_branch(existing_branch, "base.txt", "base\n").await;
        let missing_branch = "claude-code/missing-branch-ref";

        let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
        let thread_id = Uuid::new_v4();
        start_cc_session(&engine.event_bus, thread_id, missing_branch, None).await;
        record_planned(
            &pool,
            &repo,
            missing_branch,
            PlanMarkerKind::AcknowledgedSimple,
            None,
            Some("test simple"),
            &[],
            "",
        )
        .await
        .unwrap();
        let change_id = seed_proposed(
            &engine.event_bus,
            thread_id,
            missing_branch,
            &repo,
            vec!["missing.txt".into()],
            None,
        )
        .await;

        let err = service.apply_change(change_id, None).await.unwrap_err();
        assert!(err.to_string().contains("no longer exists"), "{err}");

        let event_types: Vec<String> = sqlx::query_scalar(
            "SELECT event_type FROM events \
             WHERE thread_id = $1 \
               AND event_type IN ('ChangeApplyRequested', 'ChangeApplyFailed', 'ChangeApplyAnswered') \
             ORDER BY sequence",
        )
        .bind(thread_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            event_types,
            vec![
                "ChangeApplyRequested",
                "ChangeApplyFailed",
                "ChangeApplyAnswered",
            ]
        );

        let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0]["commit_sha"].is_null());
        assert!(reqs[0]["snapshot_sha"].is_null());

        let answers = read_events(&pool, thread_id, "ChangeApplyAnswered").await;
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["status"], "error");

        teardown_test_db(&db).await;
    }
}

/// Reverts a change that touches a file directly in the workspace folder, where
/// sandboxed git may add or remove no entry on Linux.
#[cfg(unix)]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_revert_undoes_a_change_at_the_workspace_root() {
    use crate::core::git::test_support::{enforced_for, PlantedRepo};
    use crate::core::git::with_git_sandbox;

    for merged in [false, true] {
        let planted = PlantedRepo::new().await;
        let sandbox = enforced_for(&planted.workspace);
        let root = planted.workspace.as_path();
        let git = |args: &'static [&'static str]| async move {
            crate::core::git::git_ran_ok(args, root).await.unwrap();
        };
        git(&["init", "-b", "main"]).await;
        git(&["config", "user.name", "Test"]).await;
        git(&["config", "user.email", "test@example.com"]).await;
        std::fs::write(root.join(".gitignore"), "/.lucidos/\n").unwrap();
        std::fs::write(root.join("edited.txt"), "old\n").unwrap();
        git(&["add", "."]).await;
        git(&["commit", "-m", "init"]).await;
        let pre = rev_parse(root, "main").await;
        git(&["checkout", "-b", "work"]).await;
        std::fs::write(root.join("edited.txt"), "new\n").unwrap();
        std::fs::write(root.join("added.txt"), "new\n").unwrap();
        git(&["add", "."]).await;
        git(&["commit", "-m", "work"]).await;
        git(&["checkout", "main"]).await;
        if merged {
            git(&["merge", "--no-ff", "-m", "Land: work", "work"]).await;
        } else {
            git(&["merge", "--ff-only", "work"]).await;
        }
        let post = rev_parse(root, "main").await;
        let target = if merged {
            RevertTarget::LandingMerge(&post)
        } else {
            RevertTarget::Range {
                pre_sha: &pre,
                post_sha: &post,
                branch_name: "work",
            }
        };
        let artifacts = crate::core::ArtifactManager::create_for_test(root.to_path_buf()).unwrap();
        let before = rev_parse(root, "main").await;
        with_git_sandbox(
            move |_| Ok(sandbox.clone()),
            revert_on_main(
                crate::engine::git_ops::MainLocks::private_for_test(),
                &artifacts,
                root,
                target,
            ),
        )
        .await
        .unwrap();
        let text = std::fs::read_to_string(root.join("edited.txt")).unwrap();
        assert_eq!(text, "old\n");
        assert!(!root.join("added.txt").exists());
        assert_eq!(rev_parse(root, "main~1").await, before);
        let status = git_cmd(&["status", "--porcelain"], root).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");
        let worktrees = git_cmd(&["worktree", "list"], root).await.unwrap();
        assert_eq!(
            String::from_utf8_lossy(&worktrees.stdout).lines().count(),
            1
        );
    }
}
