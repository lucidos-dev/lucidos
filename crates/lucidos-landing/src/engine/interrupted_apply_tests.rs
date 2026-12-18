use super::*;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::git_ops::{
    branch_head_sha, catchup_and_ff_to_main_pinned, git_cmd, pinned_merge_matches_expected,
    record_hardened, record_planned, HardenTier, PlanMarkerKind,
};
use crate::engine::restore_boot_settlement::{
    open_apply_requests, settle_restored_applies, APPLY_INTERRUPTED_BRANCH_CHANGED,
    APPLY_INTERRUPTED_HOOK_ARMED, APPLY_INTERRUPTED_SNAPSHOT_RESTORED,
    APPLY_INTERRUPTED_THREAD_WORKING, APPLY_INTERRUPTED_TWICE,
};
use crate::engine::thread_events::{
    emit_change_apply_answered, emit_change_apply_requested,
    emit_change_apply_requested_with_batch, ApplyAnswerStatus, ApplyNowOutcome, ApplyRequestError,
    EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::test_support::{
    boot_mock_engine, make_repo_and_worktree, refuse_event_type, setup_test_db, start_cc_session,
    teardown_test_db,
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

async fn make_committed_branch(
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

async fn seed_ready_change(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    repo: &Path,
    thread_id: Uuid,
    branch: &str,
    file: &str,
    head_sha: &str,
) -> Uuid {
    start_cc_session(bus, thread_id, branch, None).await;
    record_planned(
        pool,
        repo,
        branch,
        PlanMarkerKind::AcknowledgedSimple,
        None,
        Some("test simple"),
        &[],
        head_sha,
    )
    .await
    .unwrap();
    record_hardened(pool, repo, branch, head_sha, HardenTier::Full)
        .await
        .unwrap();
    let change_id = Uuid::new_v4();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: change_id.to_string(),
            description: Some("test change".into()),
            files: vec![file.into()],
            requires_restart: false,
            origin: None,
            commit_sha: Some(head_sha.into()),
            branch_name: branch.into(),
            repo_root: repo.to_string_lossy().into_owned(),
            hardened: true,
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

#[tokio::test]
async fn open_attempt_1_resumes_with_attempt_2_and_original_actor() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-attempt-1";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "hello").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    let actor = MessageOrigin::Device {
        device_id: "phone-1".into(),
    };
    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        Some(actor.clone()),
    )
    .await
    .unwrap();

    let handles = service.recover_interrupted_applies_handles().await;
    assert_eq!(handles.len(), 1);
    for handle in handles {
        handle.await.unwrap();
    }

    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(change.status(), crate::core::changes::ChangeStatus::Applied);

    let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["attempt"], 1);
    assert_eq!(reqs[1]["attempt"], 2);
    assert_eq!(reqs[1]["actor"]["device_id"], "phone-1");

    let answers = read_events(&pool, thread_id, "ChangeApplyAnswered").await;
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["status"], "applied");

    let applied = read_events(&pool, thread_id, "ChangeApplied").await;
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0]["actor"]["device_id"], "phone-1");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn open_attempt_2_emits_failed_once_and_never_retries_a_third_time() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-attempt-2";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "hello").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        2,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());

    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap();
    assert!(change.is_pending());

    let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
    assert_eq!(reqs.len(), 1, "must never attempt a third time");

    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1, "must emit exactly one Failed card");
    assert_eq!(failed[0]["error"], APPLY_INTERRUPTED_TWICE);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn moved_branch_head_emits_branch_changed_failed_and_never_lands_new_commit() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-moved-head";
    let (_tmp, repo, wt, old_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &old_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&old_sha),
        None,
    )
    .await
    .unwrap();

    std::fs::write(wt.join("note.txt"), "v2").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "follow-up"], &wt).await.unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());

    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap();
    assert!(change.is_pending());
    assert!(read_events(&pool, thread_id, "ChangeQueued")
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeApplied")
        .await
        .is_empty());

    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error"], APPLY_INTERRUPTED_BRANCH_CHANGED);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn dirty_worktree_emits_branch_changed_failed_and_never_lands() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-dirty-wt";
    let (_tmp, repo, wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    std::fs::write(wt.join("uncommitted.txt"), "dirty").unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());

    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap();
    assert!(change.is_pending());
    assert!(read_events(&pool, thread_id, "ChangeQueued")
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeApplied")
        .await
        .is_empty());

    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error"], APPLY_INTERRUPTED_BRANCH_CHANGED);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn untracked_pre_upgrade_request_is_ignored() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-legacy";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        0,
        None,
        None,
    )
    .await
    .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());

    let change = service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap();
    assert!(change.is_pending());
    assert!(read_events(&pool, thread_id, "ChangeApplyFailed")
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeApplied")
        .await
        .is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn lane_owned_change_is_skipped_silently() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-lane-owned";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ChangeQueued {
                change_id: change_id.to_string(),
                snapshot_sha: head_sha.clone(),
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeApplyFailed")
        .await
        .is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_all_batch_owned_change_is_skipped_silently() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-batch-owned";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    sqlx::query("INSERT INTO apply_all_batches (batch_id, change_ids) VALUES ($1, $2)")
        .bind(Uuid::new_v4())
        .bind(&[change_id][..])
        .execute(&pool)
        .await
        .unwrap();

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeApplyFailed")
        .await
        .is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn conflict_resolver_owned_change_is_skipped_silently() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-resolver-owned";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MergeConflictDetected {
                change_id: change_id.to_string(),
                files: vec!["note.txt".into()],
                origin: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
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

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeApplyFailed")
        .await
        .is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn queued_switch_resume_emits_thread_working_failed() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-switch-resume";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    engine.enqueue_switch_resume(thread_id);

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());

    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error"], APPLY_INTERRUPTED_THREAD_WORKING);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn discarded_and_set_aside_changes_emit_nothing() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;

    let b1 = "claude-code/recover-discarded";
    let (_tmp1, repo1, _wt1, sha1) = make_committed_branch(b1, "a.txt", "1").await;
    let b2 = "claude-code/recover-set-aside";
    let (_tmp2, repo2, _wt2, sha2) = make_committed_branch(b2, "b.txt", "2").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo1.clone());

    let t1 = Uuid::new_v4();
    let c1 = seed_ready_change(&pool, &engine.event_bus, &repo1, t1, b1, "a.txt", &sha1).await;
    emit_change_apply_requested(
        &engine.event_bus,
        t1,
        c1,
        b1,
        &repo1.to_string_lossy(),
        1,
        Some(&sha1),
        None,
    )
    .await
    .unwrap();
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id: t1,
            event: ThreadEvent::ChangeDiscarded {
                change_id: c1.to_string(),
                path: String::new(),
                actor: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    let t2 = Uuid::new_v4();
    let c2 = seed_ready_change(&pool, &engine.event_bus, &repo2, t2, b2, "b.txt", &sha2).await;
    emit_change_apply_requested(
        &engine.event_bus,
        t2,
        c2,
        b2,
        &repo2.to_string_lossy(),
        1,
        Some(&sha2),
        None,
    )
    .await
    .unwrap();
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id: t2,
            event: ThreadEvent::ChangeSetAside {
                change_id: c2.to_string(),
                hold_id: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(read_events(&pool, t1, "ChangeApplyFailed").await.is_empty());
    assert!(read_events(&pool, t2, "ChangeApplyFailed").await.is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn correlated_change_apply_answered_closes_only_its_request_and_apply_now_ended_does_not() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;

    let b_stale = "claude-code/recover-stale-answer";
    let (_t1, repo1, _w1, sha1) = make_committed_branch(b_stale, "a.txt", "1").await;
    let b_answered = "claude-code/recover-correlated-answer";
    let (_t2, repo2, _w2, sha2) = make_committed_branch(b_answered, "b.txt", "2").await;

    let service = crate::LandingServiceImpl::for_repo(&engine, repo1.clone());
    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let t_stale = Uuid::new_v4();
    let c_stale = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo1,
        t_stale,
        b_stale,
        "a.txt",
        &sha1,
    )
    .await;
    let req1 = emit_change_apply_requested(
        &engine.event_bus,
        t_stale,
        c_stale,
        b_stale,
        &repo1.to_string_lossy(),
        1,
        Some(&sha1),
        None,
    )
    .await
    .unwrap();
    let _req2 = emit_change_apply_requested(
        &engine.event_bus,
        t_stale,
        c_stale,
        b_stale,
        &repo1.to_string_lossy(),
        1,
        Some(&sha1),
        None,
    )
    .await
    .unwrap();
    // Stale answer for req1 arriving after req2, plus an unrelated ApplyNowEnded,
    // must NOT close req2.
    emit_change_apply_answered(
        &engine.event_bus,
        t_stale,
        c_stale,
        ApplyAnswerStatus::Error,
        Some(req1),
    )
    .await;
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id: t_stale,
            event: ThreadEvent::ApplyNowEnded {
                outcome: ApplyNowOutcome::Finished,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    let t_answered = Uuid::new_v4();
    let c_answered = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo2,
        t_answered,
        b_answered,
        "b.txt",
        &sha2,
    )
    .await;
    let req_answered = emit_change_apply_requested(
        &engine.event_bus,
        t_answered,
        c_answered,
        b_answered,
        &repo2.to_string_lossy(),
        1,
        Some(&sha2),
        None,
    )
    .await
    .unwrap();
    emit_change_apply_answered(
        &engine.event_bus,
        t_answered,
        c_answered,
        ApplyAnswerStatus::Error,
        Some(req_answered),
    )
    .await;

    let handles = service.recover_interrupted_applies_handles().await;
    assert_eq!(handles.len(), 1);
    for h in handles {
        h.await.unwrap();
    }

    assert_eq!(
        service
            .changes()
            .get_by_id(c_stale)
            .await
            .unwrap()
            .unwrap()
            .status(),
        crate::core::changes::ChangeStatus::Applied
    );
    assert!(service
        .changes()
        .get_by_id(c_answered)
        .await
        .unwrap()
        .unwrap()
        .is_pending());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn recovered_apply_refuses_branch_drift_before_landing() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-mid-flight-drift";
    let (_tmp, repo, wt, sha_a) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &sha_a,
    )
    .await;

    // Advance branch to B before attempt 2 runs.
    std::fs::write(wt.join("note.txt"), "unapproved-v2").unwrap();
    git_cmd(&["add", "-A"], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "unapproved follow-up"], &wt)
        .await
        .unwrap();
    let sha_b = branch_head_sha(&repo, branch).await.unwrap();
    assert_ne!(sha_a, sha_b);

    let err = service
        .apply_change_with_attempt(change_id, None, 2, None, Some(sha_a), None)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), APPLY_INTERRUPTED_BRANCH_CHANGED);
    assert!(service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap()
        .is_pending());
    assert!(!repo.join("note.txt").exists());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn armed_apply_hook_fails_closed_on_recovery_without_publishing_request() {
    use crate::core::event_hooks::{EventHookAsker, HookAsk, HookVerdict, Refusal, RefusalCause};
    use crate::engine::event_bus::SystemEvent;
    use std::sync::Arc;

    struct RefusingHook;
    #[async_trait::async_trait]
    impl EventHookAsker for RefusingHook {
        async fn ask(&self, _ask: HookAsk<'_>) -> HookVerdict {
            HookVerdict::Refused(Refusal::new(
                RefusalCause::Refused,
                "blocked by hook".into(),
                None,
            ))
        }
    }

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-hook-order";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    // 1. Persisting failure must return Err(Persist), never Ok.
    refuse_event_type(&pool, "ChangeApplyRequested").await;
    let persist_err = emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(persist_err, ApplyRequestError::Persist(_)));
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&pool)
        .await
        .unwrap();

    // Seed attempt 1 before arming the hook.
    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    // 2. Arm a refusing ChangeApplyRequested hook and subscribe to the bus.
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(RefusingHook))
        .await
        .unwrap();
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: "block-apply".into(),
            event_type: "ChangeApplyRequested".into(),
            content_hash: "hash-1".into(),
            mode: Default::default(),
            actor: None,
        }))
        .await
        .unwrap();
    let mut rx = engine.event_bus.subscribe();

    // Boot recovery must fail closed with APPLY_INTERRUPTED_HOOK_ARMED without
    // publishing ChangeApplyRequested or invoking the hook.
    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    let failures = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"], APPLY_INTERRUPTED_HOOK_ARMED);

    // 3. Even a direct attempt 2 must refuse before persisting or publishing.
    let err = service
        .apply_change_with_attempt(change_id, None, 2, None, Some(head_sha), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("blocked by hook"), "{err}");

    let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
    assert_eq!(
        reqs.len(),
        1,
        "no attempt=2 ChangeApplyRequested may persist on hook refusal"
    );
    while let Ok(emitted) = rx.try_recv() {
        if let BusEvent::Thread {
            event: ThreadEvent::ChangeApplyRequested { .. },
            ..
        } = emitted.typed
        {
            panic!("refused recovery must never publish ChangeApplyRequested");
        }
    }

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn canceled_apply_all_member_is_not_replayed_as_single_apply() {
    use crate::engine::apply_all_batches::BatchProgress;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch_batch = "claude-code/recover-canceled-batch";
    let (_tmp1, repo, _wt1, head_sha1) =
        make_committed_branch(branch_batch, "note.txt", "v1").await;
    let branch_standalone = "claude-code/recover-queued-standalone";
    let (_tmp2, repo2, _wt2, head_sha2) =
        make_committed_branch(branch_standalone, "other.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let thread_batch = Uuid::new_v4();
    let change_batch = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_batch,
        branch_batch,
        "note.txt",
        &head_sha1,
    )
    .await;
    let thread_standalone = Uuid::new_v4();
    let change_standalone = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo2,
        thread_standalone,
        branch_standalone,
        "other.txt",
        &head_sha2,
    )
    .await;

    let batch_id = Uuid::new_v4();
    emit_change_apply_requested_with_batch(
        &engine.event_bus,
        thread_batch,
        change_batch,
        branch_batch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha1),
        Some(batch_id),
        None,
    )
    .await
    .unwrap();
    // Standalone Apply on a queued batch member has batch_id: None.
    let standalone_seq = emit_change_apply_requested(
        &engine.event_bus,
        thread_standalone,
        change_standalone,
        branch_standalone,
        &repo2.to_string_lossy(),
        1,
        Some(&head_sha2),
        None,
    )
    .await
    .unwrap();

    // Seed an active Apply All batch with both members pending, then cancel it.
    sqlx::query("INSERT INTO apply_all_batches (batch_id, change_ids) VALUES ($1, $2)")
        .bind(batch_id)
        .bind(vec![change_batch, change_standalone])
        .execute(&pool)
        .await
        .unwrap();
    let progress = BatchProgress::new(batch_id, vec![change_batch, change_standalone], None);
    service
        .state
        .apply_all_batches
        .lock()
        .await
        .insert(progress);
    assert_eq!(service.cancel_apply_all_batches(None).await, 1);

    let batch_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM apply_all_batches WHERE batch_id = $1")
            .bind(batch_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(batch_rows, 0);

    // Cancel must not emit premature ChangeApplyAnswered for either member.
    assert!(read_events(&pool, thread_batch, "ChangeApplyAnswered")
        .await
        .is_empty());
    assert!(read_events(&pool, thread_standalone, "ChangeApplyAnswered")
        .await
        .is_empty());

    // Batch-owned requests are excluded from standalone recovery, while the
    // unrelated standalone request stays open.
    let open = open_apply_requests(&pool, None).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].change_id, change_standalone);
    assert_eq!(open[0].sequence, standalone_seq);

    assert!(service
        .changes()
        .get_by_id(change_batch)
        .await
        .unwrap()
        .unwrap()
        .is_pending());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn cancel_apply_all_removes_batch_row_even_when_completed_event_fails() {
    use crate::engine::apply_all_batches::BatchProgress;
    use crate::test_support::refuse_event_type;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-canceled-batch-emit-fail";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    let batch_id = Uuid::new_v4();
    emit_change_apply_requested_with_batch(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        Some(batch_id),
        None,
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO apply_all_batches (batch_id, change_ids) VALUES ($1, $2)")
        .bind(batch_id)
        .bind(vec![change_id])
        .execute(&pool)
        .await
        .unwrap();
    service
        .state
        .apply_all_batches
        .lock()
        .await
        .insert(BatchProgress::new(batch_id, vec![change_id], None));

    refuse_event_type(&pool, "ApplyAllBatchCompleted").await;
    assert_eq!(service.cancel_apply_all_batches(None).await, 1);

    // Durable batch row must still be gone so restart does not revive it.
    let batch_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM apply_all_batches WHERE batch_id = $1")
            .bind(batch_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(batch_rows, 0);

    // Standalone recovery must still exclude the batch-owned request.
    assert!(open_apply_requests(&pool, None).await.unwrap().is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_change_for_batch_rejects_inactive_batch_and_tags_active_requests() {
    use crate::engine::apply_all_batches::BatchProgress;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/batch-apply-followup";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let (_other_tmp, other_repo, _other_wt) = make_repo_and_worktree("claude-code/other").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, other_repo);
    let mut drive_rx = service
        .take_apply_all_drive_rx()
        .expect("fresh service owns its apply-all drive receiver");

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    let canceled_batch_id = Uuid::new_v4();
    // Inactive/canceled batch: must return Err without writing ChangeApplyRequested.
    let canceled = service
        .apply_change_for_batch(canceled_batch_id, change_id, None)
        .await
        .expect_err("inactive batch must not succeed or report Noop");
    assert!(canceled
        .to_string()
        .contains(crate::LandingServiceImpl::APPLY_ALL_BATCH_INACTIVE));
    assert!(read_events(&pool, thread_id, "ChangeApplyRequested")
        .await
        .is_empty());

    // Replacement batch owns the change: a stale apply_batch_member from the
    // canceled batch must error and must NOT resolve or complete the active batch.
    let active_batch_id = Uuid::new_v4();
    let mut progress = BatchProgress::new(active_batch_id, vec![change_id], None);
    progress.start_next();
    service
        .state
        .apply_all_batches
        .lock()
        .await
        .insert(progress);
    let stale = service
        .apply_batch_member(canceled_batch_id, change_id, None)
        .await
        .expect_err("stale batch member must error");
    assert!(stale.contains(crate::LandingServiceImpl::APPLY_ALL_BATCH_INACTIVE));
    let stale_delivery = drive_rx
        .try_recv()
        .expect("stale apply_batch_member enqueued a batch-scoped notification");
    service.advance_apply_all_batch(stale_delivery).await;
    {
        let mut reg = service.state.apply_all_batches.lock().await;
        assert_eq!(reg.batch_for_change(change_id), Some(active_batch_id));
        let active = reg
            .get_mut(active_batch_id)
            .expect("replacement batch must remain active");
        assert!(active.applied_ids().is_empty());
        assert!(active.failures().is_empty());
    }
    assert!(read_events(&pool, thread_id, "ChangeApplyRequested")
        .await
        .is_empty());

    // Active batch: records batch_id on ChangeApplyRequested and lands cleanly.
    let applied = service
        .apply_change_for_batch(active_batch_id, change_id, None)
        .await
        .unwrap();
    assert_eq!(applied.status, ApplyStatus::Applied);
    let reqs = read_events(&pool, thread_id, "ChangeApplyRequested").await;
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["batch_id"], active_batch_id.to_string());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn queued_apply_failure_does_not_resolve_replacement_batch() {
    use crate::engine::apply_all_batches::BatchProgress;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/stale-apply-failure";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    let mut drive_rx = service.take_apply_all_drive_rx().unwrap();
    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;
    let original = Uuid::new_v4();
    let replacement = Uuid::new_v4();
    let mut progress = BatchProgress::new(original, vec![change_id], None);
    progress.start_next();
    service
        .state
        .apply_all_batches
        .lock()
        .await
        .insert(progress);

    refuse_event_type(&pool, "ChangeApplyRequested").await;
    let error = service
        .apply_change_for_batch(original, change_id, None)
        .await
        .expect_err("request persistence must fail");
    assert!(
        error.to_string().contains("Could not record Apply request"),
        "{error}"
    );
    let delivery = drive_rx.try_recv().expect("Apply failure notification");

    {
        let mut registry = service.state.apply_all_batches.lock().await;
        registry.remove(original).unwrap();
        let mut progress = BatchProgress::new(replacement, vec![change_id], None);
        progress.start_next();
        registry.insert(progress);
    }
    service.advance_apply_all_batch(delivery).await;
    assert_eq!(
        service
            .state
            .apply_all_batches
            .lock()
            .await
            .batch_for_change(change_id),
        Some(replacement),
        "the old failure must leave the replacement batch active"
    );

    service
        .apply_change_for_batch(replacement, change_id, None)
        .await
        .expect_err("the replacement's Apply request must also fail");
    let delivery = drive_rx
        .try_recv()
        .expect("replacement failure notification");
    service.advance_apply_all_batch(delivery).await;
    assert_eq!(
        service
            .state
            .apply_all_batches
            .lock()
            .await
            .batch_for_change(change_id),
        None,
        "the replacement's own failure must resolve it"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn earlier_batch_failure_does_not_close_later_standalone_apply() {
    use crate::engine::event_bus::SystemEvent;
    use crate::engine::thread_events::apply::ApplyFailure;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-after-batch-fail";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    // 1. Member fails inside an Apply All batch while the batch continues.
    let batch_id = Uuid::new_v4();
    emit_change_apply_requested_with_batch(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        Some(batch_id),
        None,
    )
    .await
    .unwrap();
    service
        .emit_apply_failed(
            thread_id,
            change_id,
            "transient failure",
            None,
            Some(batch_id),
        )
        .await;

    // 2. Owner retries this change standalone before the batch completes.
    let retry_seq = emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    // 3. The earlier batch now completes, reporting the earlier member failure.
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::ApplyAllBatchCompleted {
            batch_id,
            applied: Vec::new(),
            failed: vec![ApplyFailure {
                change_id,
                error: "transient failure".into(),
            }],
        }))
        .await
        .unwrap();

    // 4. The standalone Apply is still open and must recover on boot.
    let open = open_apply_requests(&pool, None).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].sequence, retry_seq);

    let handles = service.recover_interrupted_applies_handles().await;
    assert_eq!(handles.len(), 1);
    for h in handles {
        h.await.unwrap();
    }
    assert!(repo.join("note.txt").exists());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn catchup_and_ff_to_main_pinned_rejects_drifted_branch() {
    let branch = "claude-code/pinned-ff-drift";
    let (_tmp, repo, wt, sha_a) = make_committed_branch(branch, "note.txt", "v1").await;
    let main_before = branch_head_sha(&repo, "main").await.unwrap();

    std::fs::write(wt.join("note.txt"), "v2").unwrap();
    assert!(git_cmd(&["add", "."], &wt).await.unwrap().status.success());
    assert!(git_cmd(&["commit", "-m", "v2"], &wt)
        .await
        .unwrap()
        .status
        .success());
    let sha_b = branch_head_sha(&repo, branch).await.unwrap();
    assert_ne!(sha_a, sha_b);

    let err = catchup_and_ff_to_main_pinned(&repo, &wt, branch, Some(&sha_a))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Branch changed"), "{err}");
    assert_eq!(branch_head_sha(&repo, "main").await.unwrap(), main_before);
}

#[tokio::test]
async fn catchup_and_ff_to_main_pinned_rejects_switched_branch_at_same_sha() {
    let branch = "claude-code/pinned-ff-branch-switch";
    let (_tmp, repo, wt, sha_a) = make_committed_branch(branch, "note.txt", "v1").await;

    // Advance main cleanly so a catch-up merge would move whichever branch is checked out.
    std::fs::write(repo.join("main_only.txt"), "from-main").unwrap();
    assert!(git_cmd(&["add", "."], &repo)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["commit", "-m", "main edit"], &repo)
        .await
        .unwrap()
        .status
        .success());
    let main_before = branch_head_sha(&repo, "main").await.unwrap();

    // Switch the worktree to a different branch at the exact same commit SHA.
    assert!(git_cmd(&["checkout", "-b", "other-branch"], &wt)
        .await
        .unwrap()
        .status
        .success());

    let err = catchup_and_ff_to_main_pinned(&repo, &wt, branch, Some(&sha_a))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Branch changed"), "{err}");
    assert_eq!(branch_head_sha(&repo, "main").await.unwrap(), main_before);
    assert_eq!(
        branch_head_sha(&repo, "other-branch").await.unwrap(),
        sha_a,
        "switched branch must not receive a catch-up merge"
    );
}

#[tokio::test]
async fn catchup_and_ff_to_main_pinned_does_not_misclassify_ff_only_refusal_as_conflict() {
    let branch = "claude-code/pinned-ff-only-refusal";
    let (_tmp, repo, wt, sha_a) = make_committed_branch(branch, "note.txt", "v1").await;

    // Advance main on a disjoint file so merging requires a merge commit.
    std::fs::write(repo.join("main_only.txt"), "from-main").unwrap();
    assert!(git_cmd(&["add", "."], &repo)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["commit", "-m", "main edit"], &repo)
        .await
        .unwrap()
        .status
        .success());
    let main_before = branch_head_sha(&repo, "main").await.unwrap();

    // Configure merge.ff=only so `git merge main` refuses without conflicts.
    assert!(git_cmd(&["config", "merge.ff", "only"], &repo)
        .await
        .unwrap()
        .status
        .success());

    let err = catchup_and_ff_to_main_pinned(&repo, &wt, branch, Some(&sha_a))
        .await
        .unwrap_err();
    assert!(
        !crate::engine::git_ops::is_concurrent_main_conflict(&err.to_string()),
        "ordinary git refusal must not be misclassified as a concurrent-main conflict: {err}"
    );
    assert_eq!(branch_head_sha(&repo, "main").await.unwrap(), main_before);
    assert_eq!(branch_head_sha(&repo, branch).await.unwrap(), sha_a);
}

#[tokio::test]
async fn catchup_and_ff_to_main_pinned_classifies_real_conflict_under_rerere_autoupdate() {
    let branch = "claude-code/pinned-rerere-conflict";
    let (_tmp, repo, wt, sha_a) = make_committed_branch(branch, "note.txt", "branch-side\n").await;

    // Create a real content conflict on the same file on main.
    std::fs::write(repo.join("note.txt"), "main-side\n").unwrap();
    assert!(git_cmd(&["add", "."], &repo)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["commit", "-m", "main conflict"], &repo)
        .await
        .unwrap()
        .status
        .success());
    let main_before = branch_head_sha(&repo, "main").await.unwrap();

    // Enable rerere + autoupdate and record a resolution so plain `git merge` stages it.
    assert!(git_cmd(&["config", "rerere.enabled", "true"], &repo)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["config", "rerere.autoupdate", "true"], &repo)
        .await
        .unwrap()
        .status
        .success());
    let first = git_cmd(&["merge", "main", "--no-edit"], &wt).await.unwrap();
    assert!(!first.status.success());
    std::fs::write(wt.join("note.txt"), "resolved-side\n").unwrap();
    assert!(git_cmd(&["add", "note.txt"], &wt)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["rerere"], &wt).await.unwrap().status.success());
    assert!(git_cmd(&["merge", "--abort"], &wt)
        .await
        .unwrap()
        .status
        .success());

    let err = catchup_and_ff_to_main_pinned(&repo, &wt, branch, Some(&sha_a))
        .await
        .unwrap_err();
    assert!(
        crate::engine::git_ops::is_concurrent_main_conflict(&err.to_string()),
        "real merge conflict must still be classified as concurrent-main conflict under rerere.autoupdate: {err}"
    );
    assert_eq!(branch_head_sha(&repo, "main").await.unwrap(), main_before);
    assert_eq!(branch_head_sha(&repo, branch).await.unwrap(), sha_a);
}

#[tokio::test]
async fn catchup_and_ff_to_main_pinned_keeps_checked_out_branch_for_worktree_reset() {
    let branch = "claude-code/pinned-ff-worktree-reset";
    let (_tmp, repo, wt, sha_a) = make_committed_branch(branch, "note.txt", "v1").await;

    // Advance main cleanly on a disjoint file so catch-up creates a merge commit.
    std::fs::write(repo.join("main_only.txt"), "from-main").unwrap();
    assert!(git_cmd(&["add", "."], &repo)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["commit", "-m", "main edit"], &repo)
        .await
        .unwrap()
        .status
        .success());

    let (_pre, post) = catchup_and_ff_to_main_pinned(&repo, &wt, branch, Some(&sha_a))
        .await
        .unwrap();
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(post.as_str())
    );
    assert!(
        branch_head_sha(&repo, branch).await.is_some(),
        "checked-out branch ref must stay alive for the worktree"
    );
    crate::engine::change_ops::reset_worktree_to_main_after_apply(&wt)
        .await
        .unwrap();
    assert!(repo.join("note.txt").exists());
    assert!(repo.join("main_only.txt").exists());
}

#[test]
fn pinned_merge_matches_expected_rejects_ordinary_follow_up_commit() {
    let expected = "1111111111111111111111111111111111111111";
    let main_sha = "2222222222222222222222222222222222222222";
    let merged = "3333333333333333333333333333333333333333";

    assert!(pinned_merge_matches_expected(
        expected,
        main_sha,
        expected,
        &[]
    ));
    assert!(pinned_merge_matches_expected(
        expected,
        main_sha,
        main_sha,
        &[]
    ));
    assert!(pinned_merge_matches_expected(
        expected,
        main_sha,
        merged,
        &[expected.into(), main_sha.into()],
    ));
    // A 1-parent ordinary follow-up commit whose sole parent is `expected` must fail.
    assert!(!pinned_merge_matches_expected(
        expected,
        main_sha,
        merged,
        &[expected.into()],
    ));
    // A merge against some other second parent must fail.
    assert!(!pinned_merge_matches_expected(
        expected,
        main_sha,
        merged,
        &[
            expected.into(),
            "4444444444444444444444444444444444444444".into()
        ],
    ));
}

#[tokio::test]
async fn tier2_pinned_recovery_fails_closed_on_merge_conflict() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/tier2-pinned-conflict";
    let (_tmp, repo, _wt, sha_a) = make_committed_branch(branch, "note.txt", "branch-v1").await;
    // Different service repo root so `apply_change` takes Tier 2 instead of the landing lane.
    let (_other_tmp, other_repo, _other_wt) = make_repo_and_worktree("claude-code/other").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, other_repo);

    // Conflicting edit on main.
    std::fs::write(repo.join("note.txt"), "main-conflict").unwrap();
    assert!(git_cmd(&["add", "."], &repo)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["commit", "-m", "conflicting main"], &repo)
        .await
        .unwrap()
        .status
        .success());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &sha_a,
    )
    .await;

    let err = service
        .apply_change_with_attempt(change_id, None, 2, None, Some(sha_a), None)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("New conflicts from concurrent main changes"),
        "{err}"
    );
    assert!(service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap()
        .is_pending());
    assert!(read_events(&pool, thread_id, "MergeResolutionStarted")
        .await
        .is_empty());
    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn tier2_pinned_recovery_applies_cleanly_and_resets_worktree() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/tier2-pinned-clean";
    let (_tmp, repo, wt, sha_a) = make_committed_branch(branch, "note.txt", "branch-v1").await;
    // Different service repo root so `apply_change` takes Tier 2 instead of the landing lane.
    let (_other_tmp, other_repo, _other_wt) = make_repo_and_worktree("claude-code/other-ok").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, other_repo);

    // Non-conflicting commit on main so catch-up merges and resets the worktree.
    std::fs::write(repo.join("main_only.txt"), "from-main").unwrap();
    assert!(git_cmd(&["add", "."], &repo)
        .await
        .unwrap()
        .status
        .success());
    assert!(git_cmd(&["commit", "-m", "main edit"], &repo)
        .await
        .unwrap()
        .status
        .success());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &sha_a,
    )
    .await;

    let result = service
        .apply_change_with_attempt(change_id, None, 2, None, Some(sha_a), None)
        .await
        .unwrap();
    assert_eq!(result.status, crate::engine::ApplyStatus::Applied);
    assert_eq!(
        service
            .changes()
            .get_by_id(change_id)
            .await
            .unwrap()
            .unwrap()
            .status(),
        crate::core::changes::ChangeStatus::Applied
    );
    assert!(repo.join("note.txt").exists());
    assert!(repo.join("main_only.txt").exists());
    assert!(
        branch_head_sha(&repo, branch).await.is_some(),
        "Tier 2 must leave the checked-out worktree branch ref intact"
    );
    let wt_status = git_cmd(&["status", "--porcelain"], &wt).await.unwrap();
    assert!(
        String::from_utf8_lossy(&wt_status.stdout).trim().is_empty(),
        "worktree must be clean after Tier 2 reset"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn open_question_card_refuses_boot_replay() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-open-question";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAsked {
                tool_use_id: "q-open".into(),
                batch: None,
                cc_session_id: String::new(),
                question: "Which way?".into(),
                options: vec![],
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(service
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .unwrap()
        .is_pending());
    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error"], APPLY_INTERRUPTED_THREAD_WORKING);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn restored_snapshot_settles_archived_apply_and_preserves_fresh_apply() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-restored";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "hello").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());
    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) \
         SELECT $1, 'snapshot', now(), MAX(sequence) FROM events",
    )
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();

    refuse_event_type(&pool, "ChangeApplyFailed").await;
    assert!(settle_restored_applies(&pool, &engine.event_bus)
        .await
        .is_err());
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&pool)
        .await
        .unwrap();

    settle_restored_applies(&pool, &engine.event_bus)
        .await
        .unwrap();
    settle_restored_applies(&pool, &engine.event_bus)
        .await
        .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeQueued")
        .await
        .is_empty());

    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error"], APPLY_INTERRUPTED_SNAPSHOT_RESTORED);

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    settle_restored_applies(&pool, &engine.event_bus)
        .await
        .unwrap();
    let handles = service.recover_interrupted_applies_handles().await;
    assert_eq!(handles.len(), 1);
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(
        service
            .changes()
            .get_by_id(change_id)
            .await
            .unwrap()
            .unwrap()
            .status(),
        crate::core::changes::ChangeStatus::Applied
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn queued_switch_resume_for_conflict_resolver_is_skipped_silently() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-queued-resolver";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MergeConflictDetected {
                change_id: change_id.to_string(),
                files: vec!["note.txt".into()],
                origin: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        Some(&head_sha),
        None,
    )
    .await
    .unwrap();

    engine.enqueue_switch_resume(thread_id);

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    assert!(read_events(&pool, thread_id, "ChangeApplyFailed")
        .await
        .is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn missing_commit_sha_fails_closed_as_branch_changed() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let branch = "claude-code/recover-missing-sha";
    let (_tmp, repo, _wt, head_sha) = make_committed_branch(branch, "note.txt", "v1").await;
    let service = crate::LandingServiceImpl::for_repo(&engine, repo.clone());

    let thread_id = Uuid::new_v4();
    let change_id = seed_ready_change(
        &pool,
        &engine.event_bus,
        &repo,
        thread_id,
        branch,
        "note.txt",
        &head_sha,
    )
    .await;

    emit_change_apply_requested(
        &engine.event_bus,
        thread_id,
        change_id,
        branch,
        &repo.to_string_lossy(),
        1,
        None,
        None,
    )
    .await
    .unwrap();

    assert!(service
        .recover_interrupted_applies_handles()
        .await
        .is_empty());
    let failed = read_events(&pool, thread_id, "ChangeApplyFailed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error"], APPLY_INTERRUPTED_BRANCH_CHANGED);

    teardown_test_db(&db).await;
}

#[test]
fn landing_recovery_runs_interrupted_applies_after_lane_and_before_standing() {
    let wiring = include_str!("../../../lucidos-engine-bin/src/wiring/landing.rs");
    let recover = &wiring[wiring.find("pub async fn recover(").unwrap()..];
    let batches = recover.find("recover_apply_all_batches").unwrap();
    let lane = recover.find("recover_landing_lane").unwrap();
    let interrupted = recover.find("recover_interrupted_applies").unwrap();
    let standing = recover.find("recover_standing_applies").unwrap();
    assert!(batches < interrupted);
    assert!(lane < interrupted);
    assert!(interrupted < standing);
}
