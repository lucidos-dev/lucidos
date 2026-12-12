use super::*;
use crate::core::changes::ChangeStatus;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::git_ops::git_cmd;
use crate::engine::thread_events::{
    CancelCause, EventChannel, EventMeta, ThreadEvent, UnproposedReason,
};
use crate::engine::thread_lifecycle::CodingAgentChangeState;
use crate::test_support::{
    make_repo_and_worktree, read_change_state, setup_test_db, start_cc_session, teardown_test_db,
};
use std::path::PathBuf;

const BRANCH: &str = "claude-code/withheld-work";

async fn thread_with_work(bus: &EventBus) -> (tempfile::TempDir, PathBuf, Uuid) {
    let (tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    std::fs::write(wt.join("a.txt"), "work").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "work"], &wt).await.unwrap();
    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    (tmp, repo, thread_id)
}

fn input<'a>(
    thread_id: Uuid,
    repo_root: &'a str,
    description: &'a str,
    files: &'a [String],
) -> ProposeChangeInput<'a> {
    ProposeChangeInput {
        thread_id,
        branch_name: BRANCH,
        repo_root,
        description,
        files,
        requires_restart: false,
        channel: EventChannel::CodingAgent,
        head_sha: None,
        origin: None,
    }
}

async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await
    .expect("emit");
}

fn proposed(change_id: Uuid, description: &str, files: &[String], set_aside: bool) -> ThreadEvent {
    ThreadEvent::ChangeProposed {
        content: Default::default(),
        change_id: change_id.to_string(),
        description: Some(description.into()),
        files: files.to_vec(),
        requires_restart: false,
        origin: None,
        commit_sha: None,
        branch_name: BRANCH.into(),
        repo_root: "/repo".into(),
        hardened: false,
        incomplete: set_aside,
        set_aside,
        path: String::new(),
        diff: String::new(),
    }
}

async fn payloads(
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

async fn status_of(pool: &sqlx::PgPool, change_id: Uuid) -> ChangeStatus {
    sqlx::query_scalar("SELECT status FROM changes WHERE id = $1")
        .bind(change_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

async fn hold_of(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    input: &ProposeChangeInput<'_>,
) -> Option<ProposalHold> {
    match withhold_unready(
        pool,
        bus,
        input,
        crate::engine::change_ops::HoldReentry::default(),
    )
    .await
    .expect("withhold")
    {
        HoldOutcome::Clear { .. } => None,
        HoldOutcome::Held(hold, _) => Some(hold),
    }
}

#[tokio::test]
async fn a_plan_hold_announces_the_branch_files_and_reason_once() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let repo_str = repo.to_string_lossy().to_string();
    let work = files(&["a.txt"]);

    let hold = hold_of(&pool, &bus, &input(thread_id, &repo_str, "work", &work)).await;

    assert_eq!(hold, Some(ProposalHold::Plan(PlanHold::Missing)));
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(withheld.len(), 1, "{withheld:?}");
    assert_eq!(withheld[0]["branch_name"], BRANCH);
    assert_eq!(withheld[0]["files"], serde_json::json!(["a.txt"]));
    assert_eq!(withheld[0]["reason"], "plan_missing");
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed {
            reason: Some(UnproposedReason::PlanMissing)
        }
    );

    crate::engine::git_ops::record_planned(
        &pool,
        &repo,
        BRANCH,
        crate::engine::git_ops::PlanMarkerKind::AcknowledgedSimple,
        None,
        Some("test fixture"),
        &[],
        "abc",
    )
    .await
    .expect("record a satisfying plan marker");
    crate::engine::git_ops::record_hardened(
        &pool,
        &repo,
        BRANCH,
        &branch_head(&repo).await,
        crate::engine::git_ops::HardenTier::Full,
    )
    .await
    .expect("record the harden marker");
    assert_eq!(
        hold_of(&pool, &bus, &input(thread_id, &repo_str, "work", &work)).await,
        None
    );
    assert_eq!(
        payloads(&pool, thread_id, "ProposalWithheld").await.len(),
        1
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn unhardened_work_is_held_but_a_plan_alone_is_not() {
    use crate::engine::git_ops::{record_hardened, record_planned, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let repo_str = repo.to_string_lossy().to_string();
    let mark = |kind| record_planned(&pool, &repo, BRANCH, kind, None, None, &[], "abc");
    mark(PlanMarkerKind::Planned).await.expect("mark planned");

    let code = files(&["a.txt"]);
    let hold = hold_of(&pool, &bus, &input(thread_id, &repo_str, "work", &code)).await;
    assert_eq!(hold, Some(ProposalHold::HardeningMissing));
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(withheld.last().unwrap()["reason"], "hardening_missing");
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed {
            reason: Some(UnproposedReason::HardeningMissing)
        }
    );

    let plan = files(&["docs/plans/2026-10-10-x.md"]);
    mark(PlanMarkerKind::Planned).await.expect("mark the plan");
    assert_eq!(
        hold_of(&pool, &bus, &input(thread_id, &repo_str, "plan", &plan)).await,
        None,
        "an approved plan alone is never held for hardening"
    );
    mark(PlanMarkerKind::Proposed).await.expect("mark the plan");
    assert_eq!(
        hold_of(&pool, &bus, &input(thread_id, &repo_str, "plan", &plan)).await,
        Some(ProposalHold::Plan(PlanHold::PlanOnlyAwaitingApproval)),
        "a plan awaiting approval is held, not proposed"
    );
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(
        withheld.last().expect("a plan-only hold announces")["reason"],
        "plan_awaiting_approval"
    );

    record_hardened(
        &pool,
        &repo,
        BRANCH,
        &branch_head(&repo).await,
        crate::engine::git_ops::HardenTier::Full,
    )
    .await
    .expect("record the harden marker");
    mark(PlanMarkerKind::Planned).await.expect("mark planned");
    assert_eq!(
        hold_of(&pool, &bus, &input(thread_id, &repo_str, "work", &code)).await,
        None
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn handed_off_work_withdraws_the_pending_change_unannounced() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let plan = files(&["docs/plans/x.md"]);
    let change_id = Uuid::new_v4();
    emit(&bus, thread_id, proposed(change_id, "plan", &plan, false)).await;

    let withdrew = withhold_handed_off_work(&pool, &bus, thread_id, &repo, BRANCH)
        .await
        .expect("withhold");

    assert!(withdrew);
    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Withdrawn);
    assert!(payloads(&pool, thread_id, "ProposalWithheld")
        .await
        .is_empty());
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed { reason: None },
        "no Apply, Review or Not ready strip before the successor session starts"
    );
    assert!(
        !withhold_handed_off_work(&pool, &bus, thread_id, &repo, BRANCH)
            .await
            .expect("withhold")
    );
    assert_eq!(payloads(&pool, thread_id, "ChangeWithdrawn").await.len(), 1);

    let parked = Uuid::new_v4();
    emit(&bus, thread_id, proposed(parked, "plan", &plan, true)).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: true,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: Some(branch_head(&repo).await),
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
    assert!(
        !withhold_handed_off_work(&pool, &bus, thread_id, &repo, BRANCH)
            .await
            .expect("withhold")
    );
    assert_eq!(
        status_of(&pool, parked).await,
        ChangeStatus::SetAside,
        "a set-aside change stays where the user put it"
    );

    let wt = repo.parent().unwrap().join("wt");
    std::fs::write(wt.join("b.txt"), "more").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "more"], &wt).await.unwrap();
    assert!(
        withhold_handed_off_work(&pool, &bus, thread_id, &repo, BRANCH)
            .await
            .expect("withhold")
    );
    assert_eq!(status_of(&pool, parked).await, ChangeStatus::Withdrawn);

    pool.close().await;
    teardown_test_db(&db).await;
}

async fn branch_head(repo: &Path) -> String {
    crate::engine::git_ops::branch_head_sha(repo, BRANCH)
        .await
        .expect("branch HEAD")
}

async fn mark_planned(pool: &sqlx::PgPool, repo: &Path) {
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};
    record_planned(
        pool,
        repo,
        BRANCH,
        PlanMarkerKind::Planned,
        None,
        None,
        &[],
        "abc",
    )
    .await
    .expect("mark planned");
}

async fn mark_hardened(pool: &sqlx::PgPool, repo: &Path) -> String {
    use crate::engine::git_ops::{record_hardened, HardenTier};
    let head = branch_head(repo).await;
    record_hardened(pool, repo, BRANCH, &head, HardenTier::Full)
        .await
        .expect("record full hardening");
    head
}

async fn commit_more(worktree: &Path) {
    std::fs::write(worktree.join("a.txt"), "more work").unwrap();
    crate::engine::git_ops::git_ran_ok(&["commit", "-am", "more work"], worktree)
        .await
        .expect("commit more work");
}

#[tokio::test]
async fn a_stale_certificate_withholds_the_proposal() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let service = LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    mark_planned(&pool, &repo).await;
    mark_hardened(&pool, &repo).await;
    commit_more(&tmp.path().join("wt")).await;

    let repo_str = repo.to_string_lossy();
    let work = files(&["a.txt"]);
    let proposal = input(thread_id, &repo_str, "work", &work);
    assert_eq!(
        hold_of(&pool, bus, &proposal).await,
        Some(ProposalHold::HardeningMissing)
    );
    assert!(matches!(
        service
            .propose_change(proposal, HoldReentry::default())
            .await
            .unwrap(),
        ProposeOutcome::Held(ProposalHold::HardeningMissing)
    ));
    assert!(payloads(&pool, thread_id, "ChangeProposed")
        .await
        .is_empty());
    assert_eq!(
        payloads(&pool, thread_id, "ProposalWithheld").await[0]["reason"],
        "hardening_missing"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_stale_certificate_withdraws_a_proposal_when_only_head_changes() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let service = LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    mark_planned(&pool, &repo).await;
    let certified = mark_hardened(&pool, &repo).await;
    let repo_str = repo.to_string_lossy();
    let work = files(&["a.txt"]);
    let proposal = || input(thread_id, &repo_str, "work", &work);
    let ProposeOutcome::Proposed(id) = service
        .propose_change(proposal(), HoldReentry::default())
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };
    emit(
        bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: true,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: Some(certified),
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
    commit_more(&tmp.path().join("wt")).await;

    assert_eq!(
        withhold_unready(&pool, bus, &proposal(), HoldReentry::default())
            .await
            .unwrap(),
        HoldOutcome::Held(
            ProposalHold::HardeningMissing,
            OpenChangeAfterHold::Withdrawn
        )
    );
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Withdrawn);
    teardown_test_db(&db).await;
}

async fn assert_uncertified_snapshot_starts_hardening(commit_during_snapshot: bool) {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;
    use crate::engine::landing_lane::LaneMsg;
    use crate::engine::{ApplyResult, ApplyStatus};

    let (pool, db) = setup_test_db().await;
    let (hardening_tx, mut hardening_rx) = tokio::sync::mpsc::unbounded_channel();
    let host = std::sync::Arc::new(NoAgentHost {
        hardening_tx: Some(hardening_tx),
        ..Default::default()
    });
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let mut lane_rx = service.take_landing_lane_rx().expect("lane receiver");
    mark_planned(&pool, &repo).await;
    let certified = mark_hardened(&pool, &repo).await;
    let main = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    let proposed = payloads(&pool, thread_id, "ChangeProposed").await;
    assert_eq!(proposed[0]["commit_sha"], certified);
    assert_eq!(proposed[0]["hardened"], true);

    if commit_during_snapshot {
        std::fs::write(worktree.join("a.txt"), "uncommitted work").unwrap();
    } else {
        commit_more(&worktree).await;
    }
    let lane = tokio::spawn(async move {
        while let Some(message) = lane_rx.recv().await {
            if let LaneMsg::Submit(submission, reply) = message {
                reply
                    .send(Ok(ApplyResult {
                        status: ApplyStatus::Queued,
                        ..Default::default()
                    }))
                    .unwrap();
                return submission.snapshot_sha;
            }
        }
        panic!("lane closed");
    });
    let result = service
        .apply_change(id, None)
        .await
        .expect("apply response");
    let submitted = if result.status == ApplyStatus::Queued {
        Some(lane.await.unwrap())
    } else {
        lane.abort();
        None
    };
    assert_ne!(
        branch_head(&repo).await,
        certified,
        "the snapshot must include the new commit"
    );
    assert_eq!(
        result.status,
        ApplyStatus::Hardening,
        "uncertified submission: {submitted:?}"
    );
    assert_eq!(hardening_rx.try_recv().unwrap(), Some(id));
    assert!(payloads(&pool, thread_id, "ChangeApplied").await.is_empty());
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main.as_str())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_rejects_a_stale_certificate_even_for_a_hardened_proposal() {
    assert_uncertified_snapshot_starts_hardening(false).await;
}

#[tokio::test]
async fn apply_checks_the_commit_created_during_snapshot() {
    assert_uncertified_snapshot_starts_hardening(true).await;
}

#[tokio::test]
async fn apply_on_already_queued_change_resubmits_without_hardening_loop() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::landing_lane::{LaneMsg, RetryQueuedOutcome};
    use crate::engine::{ApplyResult, ApplyStatus};

    let (pool, db) = setup_test_db().await;
    let (hardening_tx, mut hardening_rx) = tokio::sync::mpsc::unbounded_channel();
    let host = std::sync::Arc::new(NoAgentHost {
        hardening_tx: Some(hardening_tx),
        ..Default::default()
    });
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let mut lane_rx = service.take_landing_lane_rx().expect("lane receiver");
    mark_planned(&pool, &repo).await;
    let queued_sha = mark_hardened(&pool, &repo).await;
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: queued_sha.clone(),
        },
    )
    .await;

    // Advance branch and move the single per-branch certificate to a newer SHA.
    commit_more(&worktree).await;
    let newer_sha = mark_hardened(&pool, &repo).await;
    assert_ne!(newer_sha, queued_sha);

    let lane = tokio::spawn(async move {
        while let Some(message) = lane_rx.recv().await {
            if let LaneMsg::RetryQueued(submission, reply) = message {
                assert!(reply
                    .send(RetryQueuedOutcome::Answered(Ok(ApplyResult {
                        status: ApplyStatus::Queued,
                        ..Default::default()
                    })))
                    .is_ok());
                return submission.snapshot_sha;
            }
        }
        panic!("lane closed");
    });

    let result = service
        .apply_change(id, None)
        .await
        .expect("re-applying a queued change should route back to the lane");
    assert_eq!(result.status, ApplyStatus::Queued);
    assert_eq!(lane.await.unwrap(), queued_sha);
    assert!(
        hardening_rx.try_recv().is_err(),
        "already-queued snapshot must not restart hardening on a newer branch HEAD"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_plan_floor_refusal_leaves_dirty_worktree_uncommitted() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{consume_plan_marker, worktree_dirty_files};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    mark_planned(&pool, &repo).await;
    mark_hardened(&pool, &repo).await;
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    consume_plan_marker(&pool, &repo, BRANCH).await;
    let head_before = branch_head(&repo).await;
    std::fs::write(worktree.join("dirty.rs"), "fn untouched() {}\n").unwrap();

    let err = service
        .apply_change(id, None)
        .await
        .expect_err("missing plan marker must refuse Apply");
    assert!(!err.to_string().is_empty());
    assert_eq!(
        branch_head(&repo).await,
        head_before,
        "plan refusal must not commit worktree edits"
    );
    let dirty = worktree_dirty_files(&worktree).await.unwrap();
    assert!(
        dirty.iter().any(|path| path == "dirty.rs"),
        "uncommitted edits must remain in the worktree, got {dirty:?}"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn restored_landing_lane_unqueues_uncertified_queued_snapshot() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");
    let service = std::sync::Arc::new(LandingServiceImpl::for_repo(&engine, repo.clone()));
    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    // Simulate a pre-upgrade engine queuing newer commit B while only A was hardened.
    commit_more(&worktree).await;
    let uncertified_b = branch_head(&repo).await;
    assert_ne!(uncertified_b, certified_a);
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: uncertified_b,
        },
    )
    .await;

    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let unqueued = payloads(&pool, thread_id, "ChangeUnqueued").await;
        let failed = payloads(&pool, thread_id, "ChangeApplyFailed").await;
        if !unqueued.is_empty() && !failed.is_empty() {
            assert_eq!(unqueued[0]["change_id"], id.to_string());
            assert_eq!(unqueued[0]["reason"], "landing_failed");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "restored lane must record ChangeUnqueued and ChangeApplyFailed for uncertified snapshot"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    assert!(
        payloads(&pool, thread_id, "ChangeApplied").await.is_empty(),
        "uncertified restored snapshot must never land"
    );
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main_before.as_str())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn reapplying_queued_change_refuses_dirty_repo_root() {
    use crate::engine::agent_host::NoAgentHost;

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, thread_id) = thread_with_work(bus).await;
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let mut lane_rx = service.take_landing_lane_rx().expect("lane receiver");
    mark_planned(&pool, &repo).await;
    let queued_sha = mark_hardened(&pool, &repo).await;
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: queued_sha,
        },
    )
    .await;

    std::fs::write(repo.join("root-edit.rs"), "fn keep_me() {}\n").unwrap();
    git_cmd(&["add", "root-edit.rs"], &repo).await.unwrap();

    let err = service
        .apply_change(id, None)
        .await
        .expect_err("dirty repo root must refuse queued reapply");
    assert!(err.to_string().contains("uncommitted changes"));
    assert!(
        lane_rx.try_recv().is_err(),
        "refused reapply must not send anything to the landing lane"
    );
    teardown_test_db(&db).await;
}

async fn bind_plan_version(pool: &sqlx::PgPool, repo: &std::path::Path, plan_rel: &str) {
    use crate::engine::git_ops::{canonical_repo_root, committed_plan_version};

    let version = committed_plan_version(repo, BRANCH, plan_rel)
        .await
        .expect("committed plan version")
        .expect("plan must be committed on branch");
    sqlx::query(
        "UPDATE planned_branches SET plan_version = $1 WHERE repo_root = $2 AND branch_name = $3",
    )
    .bind(version)
    .bind(canonical_repo_root(repo))
    .bind(BRANCH)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn apply_post_snapshot_plan_check_rejects_uncommitted_plan_edit() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    let plan_rel = "docs/plans/test-plan.md";
    std::fs::create_dir_all(wt.join("docs/plans")).unwrap();
    std::fs::write(
        wt.join(plan_rel),
        "## Implementation Plan\n- **Status**: Approved\n\nv1\n",
    )
    .unwrap();
    git_cmd(&["add", plan_rel], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "docs: add plan"], &wt)
        .await
        .unwrap();
    let head = branch_head(&repo).await;
    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::PlanOnly,
        Some(plan_rel),
        None,
        &[],
        &head,
    )
    .await
    .unwrap();
    bind_plan_version(&pool, &repo, plan_rel).await;

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let work = files(&[plan_rel]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "plan", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("approved plan-only branch should be proposed");
    };

    // Revise the plan file without committing it before Apply runs landing_snapshot.
    std::fs::write(
        wt.join(plan_rel),
        "## Implementation Plan\n- **Status**: Approved\n\nv2 unapproved\n",
    )
    .unwrap();

    let err = service
        .apply_change(id, None)
        .await
        .expect_err("snapshot committing an unapproved plan revision must be refused");
    assert!(
        err.to_string().to_lowercase().contains("plan"),
        "expected plan refusal, got: {err}"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn restored_landing_lane_unqueues_unpublished_uncertified_handoff() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{branch_head_sha, list_origin_refs};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");

    let origin_dir = tmp.path().join("origin.git");
    git_cmd(
        &["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()],
        tmp.path(),
    )
    .await
    .unwrap();
    git_cmd(
        &["remote", "add", "origin", origin_dir.to_str().unwrap()],
        &repo,
    )
    .await
    .unwrap();
    git_cmd(&["push", "origin", "main"], &repo).await.unwrap();

    let service = std::sync::Arc::new(LandingServiceImpl::for_repo(&engine, repo.clone()));
    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    commit_more(&worktree).await;
    let uncertified_b = branch_head(&repo).await;
    assert_ne!(uncertified_b, certified_a);
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: uncertified_b,
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeHandoffStarted {
            change_id: id.to_string(),
        },
    )
    .await;

    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let unqueued = payloads(&pool, thread_id, "ChangeUnqueued").await;
        let failed = payloads(&pool, thread_id, "ChangeApplyFailed").await;
        if !unqueued.is_empty() && !failed.is_empty() {
            assert_eq!(unqueued[0]["change_id"], id.to_string());
            assert_eq!(unqueued[0]["reason"], "landing_failed");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "unpublished uncertified handoff must be unqueued on restore"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let queue_refs = list_origin_refs(&repo, "refs/lucidos/queue/*")
        .await
        .unwrap();
    assert!(
        queue_refs.is_empty(),
        "unpublished uncertified handoff must never be pushed to origin"
    );
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main_before.as_str())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn restored_landing_lane_settles_origin_landed_uncertified_handoff_without_republishing() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{branch_head_sha, list_origin_refs};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");

    let origin_dir = tmp.path().join("origin.git");
    git_cmd(
        &["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()],
        tmp.path(),
    )
    .await
    .unwrap();
    git_cmd(
        &["remote", "add", "origin", origin_dir.to_str().unwrap()],
        &repo,
    )
    .await
    .unwrap();
    git_cmd(&["push", "origin", "main"], &repo).await.unwrap();

    let service = std::sync::Arc::new(LandingServiceImpl::for_repo(&engine, repo.clone()));
    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    commit_more(&worktree).await;
    let uncertified_b = branch_head(&repo).await;
    assert_ne!(uncertified_b, certified_a);
    // Remote lander created a real merge commit on origin/main and deleted its
    // queue ref while both local main and local origin/main stayed stale.
    let remote_wt = tmp.path().join("remote-wt");
    git_cmd(
        &[
            "clone",
            origin_dir.to_str().unwrap(),
            remote_wt.to_str().unwrap(),
        ],
        tmp.path(),
    )
    .await
    .unwrap();
    git_cmd(&["config", "user.email", "t@t"], &remote_wt)
        .await
        .unwrap();
    git_cmd(&["config", "user.name", "t"], &remote_wt)
        .await
        .unwrap();
    git_cmd(
        &["fetch", repo.to_str().unwrap(), &uncertified_b],
        &remote_wt,
    )
    .await
    .unwrap();
    git_cmd(
        &["merge", "--no-ff", "-m", "Land: work", "FETCH_HEAD"],
        &remote_wt,
    )
    .await
    .unwrap();
    let origin_merge_sha = branch_head_sha(&remote_wt, "main")
        .await
        .expect("origin merge head");
    git_cmd(&["push", "origin", "main"], &remote_wt)
        .await
        .unwrap();
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main_before.as_str())
    );
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: uncertified_b.clone(),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeHandoffStarted {
            change_id: id.to_string(),
        },
    )
    .await;

    service.start_landing_lane_driver();
    service.recover_landing_lane().await;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if status_of(&pool, id).await == ChangeStatus::Applied
            && !payloads(&pool, thread_id, "ChangeApplied").await.is_empty()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "origin-landed handoff must be settled as applied on restore"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let applied_payloads = payloads(&pool, thread_id, "ChangeApplied").await;
    assert_eq!(applied_payloads.len(), 1);
    assert_eq!(
        applied_payloads[0]
            .get("landing_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(origin_merge_sha.as_str()),
        "origin recovery must record the real landing merge SHA"
    );
    assert_eq!(
        applied_payloads[0]
            .get("pre_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(main_before.as_str())
    );
    assert_eq!(
        applied_payloads[0]
            .get("post_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(origin_merge_sha.as_str())
    );

    let applied_change = service
        .changes()
        .get_by_id(id)
        .await
        .unwrap()
        .expect("applied change row");
    service
        .settle_source_after_lane(applied_change, &uncertified_b, true)
        .await;
    assert_eq!(
        branch_head_sha(&repo, BRANCH).await.as_deref(),
        Some(uncertified_b.as_str()),
        "origin recovery must not hard-reset the worktree back to stale local main"
    );

    let queue_refs = list_origin_refs(&repo, "refs/lucidos/queue/*")
        .await
        .unwrap();
    assert!(
        queue_refs.is_empty(),
        "already-landed handoff must not be republished to origin"
    );
    assert!(
        payloads(&pool, thread_id, "ChangeApplyFailed")
            .await
            .is_empty(),
        "already-landed handoff must settle as applied, not failed"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn queued_retry_does_not_readmit_snapshot_unqueued_by_recovery() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;
    use crate::engine::ApplyStatus;

    let (pool, db) = setup_test_db().await;
    let (hardening_tx, mut hardening_rx) = tokio::sync::mpsc::unbounded_channel();
    let host = std::sync::Arc::new(NoAgentHost {
        hardening_tx: Some(hardening_tx),
        ..Default::default()
    });
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");
    let service = std::sync::Arc::new(LandingServiceImpl::for_repo(&engine, repo.clone()));
    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    commit_more(&worktree).await;
    let uncertified_b = branch_head(&repo).await;
    assert_ne!(uncertified_b, certified_a);
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: uncertified_b,
        },
    )
    .await;

    // Start the driver (holding messages in UntilRestored), then race Apply ahead of restore.
    service.start_landing_lane_driver();
    let apply_service = service.clone();
    let apply_task = tokio::spawn(async move { apply_service.apply_change(id, None).await });

    // Wait for Apply to start (and read ChangeQueued) before restore unqueues the snapshot.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while payloads(&pool, thread_id, "ChangeApplyRequested")
        .await
        .is_empty()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "Apply should emit ChangeApplyRequested"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    service.recover_landing_lane().await;

    let result = apply_task
        .await
        .unwrap()
        .expect("fallback after unqueue should start hardening");
    assert_eq!(result.status, ApplyStatus::Hardening);
    assert!(
        hardening_rx.try_recv().is_ok(),
        "raced retry must fall through to hardening rather than re-admitting uncertified snapshot"
    );
    assert!(
        payloads(&pool, thread_id, "ChangeApplied").await.is_empty(),
        "uncertified snapshot must not land"
    );
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main_before.as_str())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_reconciles_already_merged_plan_only_branch_as_noop() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};
    use crate::engine::ApplyStatus;

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    let plan_rel = "docs/plans/merged-plan.md";
    std::fs::create_dir_all(wt.join("docs/plans")).unwrap();
    std::fs::write(
        wt.join(plan_rel),
        "## Implementation Plan\n- **Status**: Approved\n\nbody\n",
    )
    .unwrap();
    git_cmd(&["add", plan_rel], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "docs: add plan"], &wt)
        .await
        .unwrap();
    let head = branch_head(&repo).await;
    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::PlanOnly,
        Some(plan_rel),
        None,
        &[],
        &head,
    )
    .await
    .unwrap();
    bind_plan_version(&pool, &repo, plan_rel).await;

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let work = files(&[plan_rel]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "plan", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("approved plan-only branch should be proposed");
    };

    // Fast-forward main to the plan-only branch outside Lucidos, leaving the branch ref intact.
    git_cmd(&["merge", "--ff-only", BRANCH], &repo)
        .await
        .unwrap();

    let result = service
        .apply_change(id, None)
        .await
        .expect("already-merged plan-only branch should reconcile as applied");
    assert_eq!(result.status, ApplyStatus::Noop);
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Applied);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_refuses_reset_plan_branch_when_main_only_has_older_plan_version() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    let plan_rel = "docs/plans/versioned-plan.md";
    std::fs::create_dir_all(repo.join("docs/plans")).unwrap();
    std::fs::write(
        repo.join(plan_rel),
        "## Implementation Plan\n- **Status**: Approved\n\nv1 on main\n",
    )
    .unwrap();
    git_cmd(&["add", plan_rel], &repo).await.unwrap();
    git_cmd(&["commit", "-m", "docs: add v1 plan on main"], &repo)
        .await
        .unwrap();

    git_cmd(&["merge", "--ff-only", "main"], &wt).await.unwrap();
    std::fs::write(
        wt.join(plan_rel),
        "## Implementation Plan\n- **Status**: Approved\n\nv2 on branch\n",
    )
    .unwrap();
    git_cmd(&["add", plan_rel], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "docs: revise plan to v2"], &wt)
        .await
        .unwrap();
    let head = branch_head(&repo).await;
    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::PlanOnly,
        Some(plan_rel),
        None,
        &[],
        &head,
    )
    .await
    .unwrap();
    bind_plan_version(&pool, &repo, plan_rel).await;

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let work = files(&[plan_rel]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "plan v2", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("approved v2 plan branch should be proposed");
    };

    // Reset the branch back to main (which still has v1) without merging v2.
    git_cmd(&["reset", "--hard", "main"], &wt).await.unwrap();

    let err = service
        .apply_change(id, None)
        .await
        .expect_err("reset branch without v2 must be refused, not marked applied");
    assert!(
        err.to_string().to_lowercase().contains("plan"),
        "expected plan refusal, got: {err}"
    );
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Pending);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_refuses_reset_multi_plan_proposal_when_only_bound_plan_landed() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    let plan_a = "docs/plans/plan-a.md";
    let plan_b = "docs/plans/plan-b.md";
    std::fs::create_dir_all(wt.join("docs/plans")).unwrap();
    std::fs::write(
        wt.join(plan_a),
        "## Implementation Plan\n- **Status**: Approved\n\nplan A\n",
    )
    .unwrap();
    std::fs::write(
        wt.join(plan_b),
        "## Implementation Plan\n- **Status**: Approved\n\nplan B\n",
    )
    .unwrap();
    git_cmd(&["add", plan_a, plan_b], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "docs: add plans A and B"], &wt)
        .await
        .unwrap();
    let head = branch_head(&repo).await;
    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::PlanOnly,
        Some(plan_a),
        None,
        &[],
        &head,
    )
    .await
    .unwrap();
    bind_plan_version(&pool, &repo, plan_a).await;

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let work = files(&[plan_a, plan_b]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "two plans", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("approved plan-only branch should be proposed");
    };

    // Only plan A lands on main, then the branch resets to main without plan B.
    std::fs::create_dir_all(repo.join("docs/plans")).unwrap();
    std::fs::write(
        repo.join(plan_a),
        "## Implementation Plan\n- **Status**: Approved\n\nplan A\n",
    )
    .unwrap();
    git_cmd(&["add", plan_a], &repo).await.unwrap();
    git_cmd(&["commit", "-m", "docs: land plan A alone"], &repo)
        .await
        .unwrap();
    git_cmd(&["reset", "--hard", "main"], &wt).await.unwrap();

    let err = service
        .apply_change(id, None)
        .await
        .expect_err("partially landed multi-plan proposal must not reconcile as applied");
    assert!(
        err.to_string().to_lowercase().contains("plan"),
        "expected plan refusal, got: {err}"
    );
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Pending);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn retry_apply_after_restart_finishes_persisted_origin_landing_without_hardening() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");

    let origin_dir = tmp.path().join("origin.git");
    git_cmd(
        &["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()],
        tmp.path(),
    )
    .await
    .unwrap();
    git_cmd(
        &["remote", "add", "origin", origin_dir.to_str().unwrap()],
        &repo,
    )
    .await
    .unwrap();
    git_cmd(&["push", "origin", "main"], &repo).await.unwrap();

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("the certified head should be proposed");
    };

    commit_more(&worktree).await;
    let uncertified_b = branch_head(&repo).await;
    assert_ne!(uncertified_b, certified_a);

    // Remote lander merges uncertified_b onto origin/main while local main stays behind.
    let remote_wt = tmp.path().join("remote-wt");
    git_cmd(
        &[
            "clone",
            origin_dir.to_str().unwrap(),
            remote_wt.to_str().unwrap(),
        ],
        tmp.path(),
    )
    .await
    .unwrap();
    git_cmd(&["config", "user.email", "t@t"], &remote_wt)
        .await
        .unwrap();
    git_cmd(&["config", "user.name", "t"], &remote_wt)
        .await
        .unwrap();
    git_cmd(
        &["fetch", repo.to_str().unwrap(), &uncertified_b],
        &remote_wt,
    )
    .await
    .unwrap();
    git_cmd(
        &["merge", "--no-ff", "-m", "Land: work", "FETCH_HEAD"],
        &remote_wt,
    )
    .await
    .unwrap();
    let origin_merge_sha = branch_head_sha(&remote_wt, "main")
        .await
        .expect("origin merge head");
    git_cmd(&["push", "origin", "main"], &remote_wt)
        .await
        .unwrap();
    git_cmd(&["fetch", "origin", "main"], &repo).await.unwrap();
    assert_eq!(
        branch_head_sha(&repo, "main").await.as_deref(),
        Some(main_before.as_str())
    );

    // Simulate a failed ChangeApplied recording that persisted the landing merge
    // SHAs on ChangeApplyFailed and emitted ChangeUnqueued before a restart.
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeApplyFailed {
            change_id: id.to_string(),
            error: "The landing could not be recorded. Retry Apply to finish recording it."
                .to_string(),
            actor: None,
            pre_merge_sha: Some(main_before.clone()),
            post_merge_sha: Some(origin_merge_sha.clone()),
            landing_merge_sha: Some(origin_merge_sha.clone()),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeUnqueued {
            change_id: id.to_string(),
            reason: crate::engine::thread_events::UnqueueReason::LandingFailed,
        },
    )
    .await;

    // Fresh Apply after restart finishes recording the persisted merge without
    // demanding hardening even though local main is still behind.
    let result = service
        .apply_change(id, None)
        .await
        .expect("retry apply must finish recording persisted origin landing");
    assert_eq!(result.status, ApplyStatus::Applied);
    assert_eq!(
        result.applied_commit.as_deref(),
        Some(origin_merge_sha.as_str())
    );
    assert_eq!(
        result.previous_commit.as_deref(),
        Some(main_before.as_str())
    );
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Applied);
    assert!(
        payloads(&pool, thread_id, "MissingHardeningDetected")
            .await
            .is_empty(),
        "already-landed change must not trigger hardening on retry"
    );
    let applied_payloads = payloads(&pool, thread_id, "ChangeApplied").await;
    assert_eq!(applied_payloads.len(), 1);
    assert_eq!(
        applied_payloads[0]
            .get("landing_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(origin_merge_sha.as_str())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_reconciles_fully_landed_multi_plan_proposal() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    let plan_a = "docs/plans/plan-a.md";
    let plan_b = "docs/plans/plan-b.md";
    std::fs::create_dir_all(wt.join("docs/plans")).unwrap();
    std::fs::write(
        wt.join(plan_a),
        "## Implementation Plan\n- **Status**: Approved\n\nplan A\n",
    )
    .unwrap();
    std::fs::write(
        wt.join(plan_b),
        "## Implementation Plan\n- **Status**: Approved\n\nplan B\n",
    )
    .unwrap();
    git_cmd(&["add", plan_a, plan_b], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "docs: add plans A and B"], &wt)
        .await
        .unwrap();
    let head = branch_head(&repo).await;
    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::PlanOnly,
        Some(plan_a),
        None,
        &[],
        &head,
    )
    .await
    .unwrap();
    bind_plan_version(&pool, &repo, plan_a).await;

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let work = files(&[plan_a, plan_b]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "two plans", &work),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("approved plan-only branch should be proposed");
    };

    // Fast-forward main onto the branch outside Lucidos while keeping the branch intact.
    git_cmd(&["merge", "--ff-only", BRANCH], &repo)
        .await
        .unwrap();

    let result = service
        .apply_change(id, None)
        .await
        .expect("fully landed multi-plan proposal must reconcile as applied");
    assert_eq!(result.status, ApplyStatus::Noop);
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Applied);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn apply_refuses_legacy_multi_plan_noop_without_proposed_sha() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    let plan_a = "docs/plans/plan-a.md";
    let plan_b = "docs/plans/plan-b.md";
    std::fs::create_dir_all(repo.join("docs/plans")).unwrap();
    std::fs::write(
        repo.join(plan_b),
        "## Implementation Plan\n- **Status**: Approved\n\nold plan B\n",
    )
    .unwrap();
    git_cmd(&["add", plan_b], &repo).await.unwrap();
    git_cmd(&["commit", "-m", "docs: older plan B on main"], &repo)
        .await
        .unwrap();

    // Only plan A lands on main, then the branch resets to main without plan B's revision.
    std::fs::write(
        repo.join(plan_a),
        "## Implementation Plan\n- **Status**: Approved\n\nplan A\n",
    )
    .unwrap();
    git_cmd(&["add", plan_a], &repo).await.unwrap();
    git_cmd(&["commit", "-m", "docs: land plan A only"], &repo)
        .await
        .unwrap();
    git_cmd(&["reset", "--hard", "main"], &wt).await.unwrap();
    let head = branch_head(&repo).await;

    let thread_id = Uuid::new_v4();
    start_cc_session(bus, thread_id, BRANCH, None).await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::PlanOnly,
        Some(plan_a),
        None,
        &[],
        &head,
    )
    .await
    .unwrap();
    bind_plan_version(&pool, &repo, plan_a).await;

    let id = Uuid::new_v4();
    let work = files(&[plan_a, plan_b]);
    let mut legacy = proposed(id, "two plans without sha", &work, false);
    if let ThreadEvent::ChangeProposed { repo_root, .. } = &mut legacy {
        *repo_root = repo.to_string_lossy().to_string();
    }
    emit(bus, thread_id, legacy).await;

    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    assert!(
        service.apply_change(id, None).await.is_err(),
        "legacy multi-plan proposal without commit_sha must fail closed"
    );
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Pending);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn reproposed_newer_snapshot_does_not_reuse_failed_landing_record() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;
    use crate::engine::landing_lane::LaneMsg;

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let mut lane_rx = service.take_landing_lane_rx().expect("lane receiver");

    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work_a = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work A", &work_a),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("certified snapshot A should be proposed");
    };

    // Snapshot A lands on main, but recording ChangeApplied fails and unqueues the change.
    git_cmd(&["merge", "--no-ff", "-m", "Land: work A", BRANCH], &repo)
        .await
        .unwrap();
    let merge_a = branch_head_sha(&repo, "main").await.expect("merge A head");
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeApplyFailed {
            change_id: id.to_string(),
            error: "The landing could not be recorded. Retry Apply to finish recording it."
                .to_string(),
            actor: None,
            pre_merge_sha: Some(main_before),
            post_merge_sha: Some(merge_a.clone()),
            landing_merge_sha: Some(merge_a),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeUnqueued {
            change_id: id.to_string(),
            reason: crate::engine::thread_events::UnqueueReason::LandingFailed,
        },
    )
    .await;

    // A newer hardened snapshot B is committed and re-proposed under the same pending change id.
    commit_more(&worktree).await;
    let certified_b = mark_hardened(&pool, &repo).await;
    assert_ne!(certified_b, certified_a);
    let work_b = files(&["a.txt", "b.txt"]);
    let ProposeOutcome::Proposed(reproposed_id) = service
        .propose_change(
            input(thread_id, &repo_str, "work B", &work_b),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("newer hardened snapshot B should be proposed");
    };
    assert_eq!(reproposed_id, id);

    let lane = tokio::spawn(async move {
        while let Some(message) = lane_rx.recv().await {
            if let LaneMsg::Submit(submission, reply) = message {
                reply
                    .send(Ok(ApplyResult {
                        status: ApplyStatus::Queued,
                        ..Default::default()
                    }))
                    .unwrap();
                return submission.snapshot_sha;
            }
        }
        panic!("lane closed");
    });
    let result = service
        .apply_change(id, None)
        .await
        .expect("apply of reproposed snapshot B should queue B");
    assert_eq!(result.status, ApplyStatus::Queued);
    assert_eq!(lane.await.unwrap(), certified_b);
    assert!(
        payloads(&pool, thread_id, "ChangeApplied").await.is_empty(),
        "re-proposed snapshot B must not close under snapshot A's failed landing record"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn retry_apply_finishing_persisted_landing_settles_follow_up_branch_work() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;

    let (pool, db) = setup_test_db().await;
    let (redecide_tx, mut redecide_rx) = tokio::sync::mpsc::unbounded_channel();
    let host = std::sync::Arc::new(NoAgentHost {
        redecide_tx: Some(redecide_tx),
        ..Default::default()
    });
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (tmp, repo, thread_id) = thread_with_work(bus).await;
    let worktree = tmp.path().join("wt");
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());

    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work_a = files(&["a.txt"]);
    let repo_str = repo.to_string_lossy();
    let ProposeOutcome::Proposed(id) = service
        .propose_change(
            input(thread_id, &repo_str, "work A", &work_a),
            HoldReentry::default(),
        )
        .await
        .unwrap()
    else {
        panic!("certified snapshot A should be proposed");
    };

    // Snapshot A is handed off to the landing lane, and follow-up B is committed while A is in flight.
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: certified_a.clone(),
        },
    )
    .await;
    commit_more(&worktree).await;
    let follow_up_b = branch_head(&repo).await;
    assert_ne!(follow_up_b, certified_a);

    // Snapshot A merges onto main, recording ChangeApplied fails, and the lane unqueues A.
    git_cmd(
        &["merge", "--no-ff", "-m", "Land: work A", &certified_a],
        &repo,
    )
    .await
    .unwrap();
    let merge_a = branch_head_sha(&repo, "main").await.expect("merge A head");
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeApplyFailed {
            change_id: id.to_string(),
            error: "The landing could not be recorded. Retry Apply to finish recording it."
                .to_string(),
            actor: None,
            pre_merge_sha: Some(main_before),
            post_merge_sha: Some(merge_a.clone()),
            landing_merge_sha: Some(merge_a),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeUnqueued {
            change_id: id.to_string(),
            reason: crate::engine::thread_events::UnqueueReason::LandingFailed,
        },
    )
    .await;

    // Manual retry finishes recording A and settles the branch so follow-up B is re-evaluated.
    let result = service
        .apply_change(id, None)
        .await
        .expect("retry apply must finish recording persisted landing");
    assert_eq!(result.status, ApplyStatus::Applied);
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Applied);
    assert_eq!(
        redecide_rx.try_recv().ok(),
        Some((thread_id, BRANCH.to_string())),
        "retry apply must settle follow-up commits through redecide_branch_work"
    );
    assert_eq!(
        branch_head_sha(&repo, BRANCH).await.as_deref(),
        Some(follow_up_b.as_str()),
        "follow-up commits must remain intact on the branch"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn same_commit_proposal_refresh_preserves_failed_landing_record() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, thread_id) = thread_with_work(bus).await;
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());

    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work_a = files(&[
        "crates/lucidos-engine/src/lib.rs",
        "crates/lucidos-app/src/App.tsx",
    ]);
    let repo_str = repo.to_string_lossy();
    let mut propose_a = input(thread_id, &repo_str, "work A", &work_a);
    propose_a.requires_restart = true;
    let ProposeOutcome::Proposed(id) = service
        .propose_change(propose_a, HoldReentry::default())
        .await
        .unwrap()
    else {
        panic!("certified snapshot A should be proposed");
    };

    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: id.to_string(),
            snapshot_sha: certified_a.clone(),
        },
    )
    .await;
    git_cmd(
        &["merge", "--no-ff", "-m", "Land: work A", &certified_a],
        &repo,
    )
    .await
    .unwrap();
    let merge_a = branch_head_sha(&repo, "main").await.expect("merge A head");
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeApplyFailed {
            change_id: id.to_string(),
            error: "The landing could not be recorded. Retry Apply to finish recording it."
                .to_string(),
            actor: None,
            pre_merge_sha: Some(main_before.clone()),
            post_merge_sha: Some(merge_a.clone()),
            landing_merge_sha: Some(merge_a.clone()),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeUnqueued {
            change_id: id.to_string(),
            reason: crate::engine::thread_events::UnqueueReason::LandingFailed,
        },
    )
    .await;

    // The emptied-change sweep must leave a recorded failed landing intact.
    service
        .reconcile_emptied_pending_change(thread_id, &repo, BRANCH)
        .await;
    assert_eq!(
        payloads(&pool, thread_id, "ChangeProposed").await.len(),
        1,
        "emptied sweep must not overwrite a pending change with a recorded landing"
    );

    // Even if a same-commit ChangeProposed refresh already exists, retry Apply keeps the SHAs.
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: id.to_string(),
            description: Some("work A".into()),
            files: Vec::new(),
            requires_restart: false,
            origin: None,
            commit_sha: Some(certified_a),
            branch_name: BRANCH.into(),
            repo_root: repo_str.to_string(),
            hardened: true,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;

    let result = service
        .apply_change(id, None)
        .await
        .expect("retry apply must keep recorded merge SHAs across same-commit refresh");
    assert_eq!(result.status, ApplyStatus::Applied);
    assert!(
        result.restart_required,
        "retry apply must keep the pre-failure proposal's restart requirement"
    );
    assert_eq!(
        result.files_changed, 2,
        "retry apply must keep the pre-failure proposal's file count"
    );
    assert_eq!(status_of(&pool, id).await, ChangeStatus::Applied);
    let applied_payloads = payloads(&pool, thread_id, "ChangeApplied").await;
    assert_eq!(applied_payloads.len(), 1);
    assert_eq!(
        applied_payloads[0]
            .get("requires_restart")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        applied_payloads[0]
            .get("client_update")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        applied_payloads[0]
            .get("pre_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(main_before.as_str())
    );
    assert_eq!(
        applied_payloads[0]
            .get("post_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(merge_a.as_str())
    );
    assert_eq!(
        applied_payloads[0]
            .get("landing_merge_sha")
            .and_then(serde_json::Value::as_str),
        Some(merge_a.as_str())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn legacy_per_commit_proposal_preserves_aggregate_files_on_recorded_retry() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::git_ops::branch_head_sha;

    let (pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, thread_id) = thread_with_work(bus).await;
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());

    mark_planned(&pool, &repo).await;
    let certified_a = mark_hardened(&pool, &repo).await;
    let main_before = branch_head_sha(&repo, "main").await.expect("main HEAD");
    let work_a = files(&[
        "crates/lucidos-engine/src/lib.rs",
        "crates/lucidos-app/src/App.tsx",
    ]);
    let repo_str = repo.to_string_lossy();
    let mut propose_a = input(thread_id, &repo_str, "work A", &work_a);
    propose_a.requires_restart = true;
    let ProposeOutcome::Proposed(id) =
        Box::pin(service.propose_change(propose_a, HoldReentry::default()))
            .await
            .unwrap()
    else {
        panic!("certified snapshot A should be proposed");
    };

    // Legacy per-commit proposal for a docs commit must not overwrite aggregate files or restart.
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: String::new(),
            description: Some("docs note".into()),
            files: files(&["README.md"]),
            requires_restart: false,
            origin: None,
            commit_sha: Some(certified_a.clone()),
            branch_name: BRANCH.into(),
            repo_root: repo_str.to_string(),
            hardened: false,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;

    git_cmd(
        &["merge", "--no-ff", "-m", "Land: work A", &certified_a],
        &repo,
    )
    .await
    .unwrap();
    let merge_a = branch_head_sha(&repo, "main").await.expect("merge A head");
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeApplyFailed {
            change_id: id.to_string(),
            error: "The landing could not be recorded. Retry Apply to finish recording it."
                .to_string(),
            actor: None,
            pre_merge_sha: Some(main_before),
            post_merge_sha: Some(merge_a.clone()),
            landing_merge_sha: Some(merge_a),
        },
    )
    .await;

    let result = Box::pin(service.apply_change(id, None))
        .await
        .expect("retry apply must preserve aggregate files across legacy per-commit event");
    assert_eq!(result.status, ApplyStatus::Applied);
    assert!(result.restart_required);
    assert_eq!(result.files_changed, 2);
    let applied_payloads = payloads(&pool, thread_id, "ChangeApplied").await;
    assert_eq!(applied_payloads.len(), 1);
    assert_eq!(
        applied_payloads[0]
            .get("requires_restart")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        applied_payloads[0]
            .get("client_update")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn legacy_per_commit_restart_survives_empty_same_commit_refresh() {
    use crate::engine::agent_host::NoAgentHost;

    let (_pool, db) = setup_test_db().await;
    let host = std::sync::Arc::new(NoAgentHost::default());
    let (engine, _workspace) = crate::test_support::boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;
    let (_tmp, repo, thread_id) = thread_with_work(bus).await;
    let service = LandingServiceImpl::for_repo(&engine, repo.clone());
    let repo_str = repo.to_string_lossy();
    let head = branch_head(&repo).await;

    // A per-commit restart flag after an aggregate proposal survives an empty same-commit refresh.
    let second_id = Uuid::new_v4();
    let second_branch = "lucidos-claude-code-legacy-or-test";
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: second_id.to_string(),
            description: Some("docs base".into()),
            files: files(&["README.md"]),
            requires_restart: false,
            origin: None,
            commit_sha: Some(head.clone()),
            branch_name: second_branch.into(),
            repo_root: repo_str.to_string(),
            hardened: true,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: String::new(),
            description: Some("rust follow-up".into()),
            files: files(&["crates/lucidos-engine/src/lib.rs"]),
            requires_restart: true,
            origin: None,
            commit_sha: Some(head.clone()),
            branch_name: second_branch.into(),
            repo_root: repo_str.to_string(),
            hardened: false,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeApplyFailed {
            change_id: second_id.to_string(),
            error: "record failed".into(),
            actor: None,
            pre_merge_sha: Some("1111111111111111111111111111111111111111".into()),
            post_merge_sha: Some("2222222222222222222222222222222222222222".into()),
            landing_merge_sha: Some("2222222222222222222222222222222222222222".into()),
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: second_id.to_string(),
            description: Some("docs base".into()),
            files: Vec::new(),
            requires_restart: false,
            origin: None,
            commit_sha: Some(head),
            branch_name: second_branch.into(),
            repo_root: repo_str.to_string(),
            hardened: true,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;

    let recorded = service
        .failed_landing_record(second_id, Some(second_branch))
        .await
        .expect("query recorded landing")
        .expect("recorded landing must survive empty same-commit refresh");
    assert_eq!(recorded.files, Some(files(&["README.md"])));
    assert_eq!(recorded.requires_restart, Some(true));
    teardown_test_db(&db).await;
}

#[test]
fn apply_and_proposal_gates_do_not_read_cached_hardening() {
    for source in [
        include_str!("change_ops/apply.rs"),
        include_str!("../../../lucidos-engine/src/engine/ports/landing.rs"),
    ] {
        for cached_flag in ["change.hardened", "c.hardened"] {
            assert!(!source.contains(cached_flag), "gate reads {cached_flag}");
        }
    }
}

#[tokio::test]
async fn an_integrated_child_hands_up_hardened_work_and_never_proposes() {
    use crate::engine::git_ops::{record_hardened, record_planned, HardenTier, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, wt) = make_repo_and_worktree(BRANCH).await;
    std::fs::write(wt.join("a.txt"), "work").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "work"], &wt).await.unwrap();
    let thread_id = Uuid::new_v4();
    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: String::new(),
            branch: BRANCH.into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: true,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
    )
    .await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::AcknowledgedSimple,
        None,
        Some("test fixture"),
        &[],
        "abc",
    )
    .await
    .expect("record a satisfying plan marker");
    let repo_str = repo.to_string_lossy().to_string();
    let code = files(&["a.txt"]);
    let work = input(thread_id, &repo_str, "work", &code);
    let hold = || hold_of(&pool, &bus, &work);

    assert_eq!(hold().await, Some(ProposalHold::HardeningMissing));

    let head = branch_head(&repo).await;
    record_hardened(&pool, &repo, BRANCH, "stale", HardenTier::Fast)
        .await
        .expect("record a stale fast marker");
    assert_eq!(
        hold().await,
        Some(ProposalHold::HardeningMissing),
        "a stale marker hands nothing up"
    );

    for tier in [HardenTier::Fast, HardenTier::Full] {
        record_hardened(&pool, &repo, BRANCH, &head, tier)
            .await
            .expect("record a fresh marker");
        assert_eq!(
            hold().await,
            Some(ProposalHold::IntegratedIntoParent),
            "{tier:?}"
        );
        assert_eq!(
            read_change_state(&pool, thread_id).await,
            CodingAgentChangeState::Unproposed {
                reason: Some(UnproposedReason::IntegratedIntoParent)
            }
        );
    }
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(withheld.last().unwrap()["reason"], "integrated_into_parent");
    assert!(payloads(&pool, thread_id, "ChangeProposed")
        .await
        .is_empty());

    let plan = files(&["docs/plans/2026-10-13-x.md"]);
    assert_eq!(
        hold_of(&pool, &bus, &input(thread_id, &repo_str, "plan", &plan)).await,
        None
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_independent_branch_with_only_a_fast_marker_is_not_hardened() {
    use crate::engine::git_ops::{
        record_hardened, record_planned, HardenCertificate, HardenTier, PlanMarkerKind,
    };

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::AcknowledgedSimple,
        None,
        Some("test fixture"),
        &[],
        "abc",
    )
    .await
    .expect("record a satisfying plan marker");
    let head = branch_head(&repo).await;
    record_hardened(&pool, &repo, BRANCH, &head, HardenTier::Fast)
        .await
        .expect("record the fast marker");
    let repo_str = repo.to_string_lossy().to_string();
    let code = files(&["a.txt"]);

    assert_eq!(
        hold_of(&pool, &bus, &input(thread_id, &repo_str, "work", &code)).await,
        Some(ProposalHold::HardeningMissing)
    );
    let kind = load_apply_kind_context(&pool, Some(thread_id)).await;
    let hardened = HardenCertificate::load(&pool, &repo, BRANCH)
        .await
        .is_some_and(|c| c.covers(&head, HardenTier::Full));
    assert!(!hardened, "a fast marker is no full marker");
    assert!(
        apply_must_harden(&kind, hardened, Some(&code)),
        "Apply hardens a branch carrying only a fast marker"
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_past_a_pending_change_withdraws_it() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let change_id = Uuid::new_v4();
    emit(
        &bus,
        thread_id,
        proposed(change_id, "first", &files(&["a.txt"]), false),
    )
    .await;
    let head =
        String::from_utf8(git_cmd(&["rev-parse", BRANCH], &repo).await.unwrap().stdout).unwrap();

    let further = files(&["a.txt", "b.txt"]);
    let withdrew = withhold_unfinished_work(
        &bus,
        &input(thread_id, "/repo", "first\nsecond", &further),
        false,
    )
    .await
    .expect("withhold");

    assert!(withdrew);
    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Withdrawn);
    assert_eq!(payloads(&pool, thread_id, "ChangeWithdrawn").await.len(), 1);
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(withheld.len(), 1);
    assert_eq!(withheld[0]["reason"], "turn_incomplete");
    assert_eq!(withheld[0]["files"], serde_json::json!(["a.txt", "b.txt"]));
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed {
            reason: Some(UnproposedReason::TurnIncomplete)
        }
    );
    assert!(bus
        .changes_projection()
        .pending_for_thread(thread_id)
        .await
        .unwrap()
        .is_empty());
    let after =
        String::from_utf8(git_cmd(&["rev-parse", BRANCH], &repo).await.unwrap().stdout).unwrap();
    assert_eq!(after, head, "withdrawing touches only the changes row");

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_with_no_new_commits_keeps_the_pending_change() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, _repo, thread_id) = thread_with_work(&bus).await;
    let change_id = Uuid::new_v4();
    let work = files(&["a.txt"]);
    emit(&bus, thread_id, proposed(change_id, "first", &work, false)).await;

    let withdrew =
        withhold_unfinished_work(&bus, &input(thread_id, "/repo", "first", &work), false)
            .await
            .expect("withhold");

    assert!(!withdrew);
    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Pending);
    assert!(payloads(&pool, thread_id, "ChangeWithdrawn")
        .await
        .is_empty());
    assert!(payloads(&pool, thread_id, "ProposalWithheld")
        .await
        .is_empty());
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Proposed {
            requires_restart: false
        }
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_that_moved_the_branch_withdraws_even_with_the_same_files() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, _repo, thread_id) = thread_with_work(&bus).await;
    let change_id = Uuid::new_v4();
    let work = files(&["a.txt"]);
    emit(&bus, thread_id, proposed(change_id, "first", &work, false)).await;

    assert!(
        withhold_unfinished_work(&bus, &input(thread_id, "/repo", "first", &work), true)
            .await
            .expect("withhold")
    );

    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Withdrawn);
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed {
            reason: Some(UnproposedReason::TurnIncomplete)
        }
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_withdraws_a_set_aside_change_it_moved_past() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, _repo, thread_id) = thread_with_work(&bus).await;
    let change_id = Uuid::new_v4();
    let work = files(&["a.txt"]);
    emit(&bus, thread_id, proposed(change_id, "first", &work, false)).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::ChangeSetAside {
            change_id: change_id.to_string(),
            hold_id: None,
        },
    )
    .await;

    assert!(
        withhold_unfinished_work(&bus, &input(thread_id, "/repo", "first", &work), true)
            .await
            .expect("withhold")
    );

    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Withdrawn);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_branch_moved_unless_the_last_idle_recorded_its_head() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let head = String::from_utf8(git_cmd(&["rev-parse", BRANCH], &repo).await.unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let idle = |sha: Option<&str>| ThreadEvent::CodingAgentIdled {
        has_changes: true,
        is_external_repo: false,
        requires_restart: false,
        cc_session_id: None,
        coding_agent: crate::runtime::CodingAgent::ClaudeCode,
        reason: None,
        worktree_path: None,
        worktree_head_sha: sha.map(str::to_string),
        bg_bash_pending: false,
        turn_end: None,
    };

    assert!(branch_moved_since_last_idle(&pool, thread_id, &repo, BRANCH).await);
    emit(&bus, thread_id, idle(Some(&head))).await;
    assert!(!branch_moved_since_last_idle(&pool, thread_id, &repo, BRANCH).await);
    emit(&bus, thread_id, idle(None)).await;
    assert!(
        !branch_moved_since_last_idle(&pool, thread_id, &repo, BRANCH).await,
        "an engine idle with no head is skipped"
    );
    emit(
        &bus,
        thread_id,
        idle(Some("0000000000000000000000000000000000000000")),
    )
    .await;
    assert!(branch_moved_since_last_idle(&pool, thread_id, &repo, BRANCH).await);
    assert!(branch_moved_since_last_idle(&pool, thread_id, Path::new("/repo"), BRANCH).await);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_never_creates_a_pending_change() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, _repo, thread_id) = thread_with_work(&bus).await;
    let work = files(&["a.txt"]);

    assert!(
        !withhold_unfinished_work(&bus, &input(thread_id, "/repo", "work", &work), false)
            .await
            .expect("withhold")
    );

    assert!(payloads(&pool, thread_id, "ChangeProposed")
        .await
        .is_empty());
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM changes WHERE branch_name = $1")
        .bind(BRANCH)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed {
            reason: Some(UnproposedReason::TurnIncomplete)
        }
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn bring_back_withdraws_an_incomplete_set_aside_row_and_redecides_it() {
    let stopped = ThreadEvent::ResponseCanceled {
        text: String::new(),
        images: Vec::new(),
        model: None,
        reasoning_effort: None,
        cause: CancelCause::UserStop,
    };
    let finished = ThreadEvent::ResponseGenerated {
        text: "Done.".into(),
        images: Vec::new(),
        model: None,
        reasoning_effort: None,
    };
    for (terminal, expected_finished) in [(stopped, false), (finished, true)] {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let (_tmp, _repo, thread_id) = thread_with_work(&bus).await;
        let work = files(&["a.txt"]);
        emit(&bus, thread_id, terminal).await;
        emit(&bus, thread_id, ThreadEvent::ThreadArchived).await;
        let change_id = Uuid::new_v4();
        emit(&bus, thread_id, proposed(change_id, "work", &work, true)).await;
        assert_eq!(status_of(&pool, change_id).await, ChangeStatus::SetAside);

        let turn_finished = withdraw_for_redecision(&pool, &bus, thread_id, change_id, None)
            .await
            .expect("withdraw");

        assert_eq!(turn_finished, expected_finished);
        assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Withdrawn);
        let archive_state: String =
            sqlx::query_scalar("SELECT archive_state FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(archive_state, "inbox", "the work needs a decision again");

        if !turn_finished {
            withhold_unfinished_work(&bus, &input(thread_id, "/repo", "work", &work), false)
                .await
                .expect("withhold");
            assert!(bus
                .changes_projection()
                .pending_for_thread(thread_id)
                .await
                .unwrap()
                .is_empty());
            assert_eq!(
                read_change_state(&pool, thread_id).await,
                CodingAgentChangeState::Unproposed {
                    reason: Some(UnproposedReason::TurnIncomplete)
                }
            );
        }

        pool.close().await;
        teardown_test_db(&db).await;
    }
}

#[test]
fn bring_back_redecides_an_incomplete_row_instead_of_restoring_it() {
    let src = include_str!("change_ops/set_aside.rs");
    let body = &src[src.find("async fn bring_back_change(").unwrap()..];
    let incomplete = &body[body.find("if change.incomplete {").unwrap()..];
    let arm = &incomplete[..incomplete.find("return Ok(());").unwrap()];
    let withdraw = arm
        .find("withdraw_for_redecision(")
        .expect("withdraws first");
    let host = arm.find(".agent_host()").expect("calls the agent host");
    let redecide = arm.find(".redecide_branch_work(").expect("then re-decides");
    assert!(withdraw < host && host < redecide);
    let read = arm
        .find("branch_changed_files_checked(")
        .expect("reads the branch first");
    assert!(
        read < withdraw,
        "a failed read must leave the row set aside"
    );
    assert!(
        arm[redecide..].contains("finished"),
        "the re-decision takes the turn's answer"
    );
    assert!(!arm.contains("ChangeBroughtBack"));
}

#[test]
fn propose_turn_work_withholds_every_unfinished_turn() {
    let src = include_str!("change_ops/propose.rs");
    let body = &src[src.find("async fn propose_turn_work(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    let finished_arm = body
        .find("if finished {")
        .expect("a finished turn proposes");
    let withhold = body
        .find("withhold_unfinished_work(&self.event_bus, &input, moved)")
        .expect("an unfinished one withholds");
    assert!(finished_arm < withhold);
    assert_eq!(body.matches("propose_change(").count(), 1);
}

#[tokio::test]
async fn a_hold_withdraws_an_open_change_the_turn_committed_past() {
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let repo_str = repo.to_string_lossy().to_string();
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::Planned,
        None,
        None,
        &[],
        "abc",
    )
    .await
    .expect("mark planned");
    let change_id = Uuid::new_v4();
    let work = files(&["a.txt"]);
    let mut hardened = proposed(change_id, "work", &work, false);
    if let ThreadEvent::ChangeProposed { hardened: h, .. } = &mut hardened {
        *h = true;
    }
    emit(&bus, thread_id, hardened).await;
    let head = String::from_utf8(git_cmd(&["rev-parse", BRANCH], &repo).await.unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: true,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: Some(head),
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;

    let same = withhold_unready(
        &pool,
        &bus,
        &input(thread_id, &repo_str, "work", &work),
        crate::engine::change_ops::HoldReentry::default(),
    )
    .await
    .expect("withhold");
    assert_eq!(
        same,
        HoldOutcome::Held(
            ProposalHold::HardeningMissing,
            OpenChangeAfterHold::StillCarries(change_id)
        )
    );
    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Pending);

    let more = files(&["a.txt", "b.txt"]);
    let moved = withhold_unready(
        &pool,
        &bus,
        &input(thread_id, &repo_str, "more", &more),
        crate::engine::change_ops::HoldReentry::default(),
    )
    .await
    .expect("withhold");
    assert_eq!(
        moved,
        HoldOutcome::Held(
            ProposalHold::HardeningMissing,
            OpenChangeAfterHold::Withdrawn
        )
    );
    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Withdrawn);
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed {
            reason: Some(UnproposedReason::HardeningMissing)
        }
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn work_after_a_queued_change_waits_for_its_landing() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (tmp, repo, thread_id) = thread_with_work(&bus).await;
    let repo_str = repo.to_string_lossy().to_string();
    let work = files(&["a.txt"]);
    let change_id = Uuid::new_v4();
    emit(&bus, thread_id, proposed(change_id, "work", &work, false)).await;
    let snapshot = String::from_utf8(git_cmd(&["rev-parse", BRANCH], &repo).await.unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    emit(
        &bus,
        thread_id,
        ThreadEvent::ChangeQueued {
            change_id: change_id.to_string(),
            snapshot_sha: snapshot,
        },
    )
    .await;

    let at_snapshot =
        withhold_for_landing(&pool, &bus, &input(thread_id, &repo_str, "work", &work))
            .await
            .expect("read the lane");
    assert_eq!(at_snapshot, Some(change_id));
    assert!(
        payloads(&pool, thread_id, "ProposalWithheld")
            .await
            .is_empty(),
        "nothing new to withhold"
    );

    let wt = tmp.path().join("wt");
    std::fs::write(wt.join("b.txt"), "more").unwrap();
    git_cmd(&["add", "."], &wt).await.unwrap();
    git_cmd(&["commit", "-m", "more"], &wt).await.unwrap();
    let more = files(&["a.txt", "b.txt"]);
    let moved = withhold_for_landing(&pool, &bus, &input(thread_id, &repo_str, "more", &more))
        .await
        .expect("read the lane");
    assert_eq!(moved, Some(change_id));
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(withheld.len(), 1);
    assert_eq!(withheld[0]["reason"], "awaiting_landing");
    assert!(payloads(&pool, thread_id, "ChangeWithdrawn")
        .await
        .is_empty());
    assert_eq!(status_of(&pool, change_id).await, ChangeStatus::Pending);

    emit(
        &bus,
        thread_id,
        ThreadEvent::ChangeApplied {
            content: Default::default(),
            change_id: change_id.to_string(),
            requires_restart: false,
            client_update: false,
            commits: vec![],
            thread_title: None,
            actor: None,
            pre_merge_sha: None,
            post_merge_sha: None,
            landing_merge_sha: None,
            path: String::new(),
        },
    )
    .await;
    let landed = withhold_for_landing(&pool, &bus, &input(thread_id, &repo_str, "more", &more))
        .await
        .expect("read the lane");
    assert_eq!(landed, None, "the landed change frees the next proposal");

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_hold_the_agent_will_reenter_announces_no_owner_action() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let repo_str = repo.to_string_lossy().to_string();
    let work = files(&["a.txt"]);
    let outcome = withhold_unready(
        &pool,
        &bus,
        &input(thread_id, &repo_str, "work", &work),
        HoldReentry {
            plan: true,
            hardening: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        HoldOutcome::Held(ProposalHold::Plan(PlanHold::Missing), _)
    ));
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(withheld[0]["reason"], "plan_missing");
    assert_eq!(withheld[0]["agent_returns"], true);
    assert_eq!(
        read_change_state(&pool, thread_id).await,
        CodingAgentChangeState::Unproposed { reason: None }
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_refusing_hook_withholds_a_proposal_and_keeps_its_sibling() {
    use crate::engine::git_ops::{record_hardened, record_planned, HardenTier, PlanMarkerKind};
    use crate::test_support::{hook_refusals, install_refusing_hook};

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    crate::LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let (_tmp, repo, thread_id) = thread_with_work(bus).await;
    let repo_str = repo.to_string_lossy().to_string();
    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::Planned,
        None,
        None,
        &[],
        "abc",
    )
    .await
    .expect("mark planned");
    record_hardened(
        &pool,
        &repo,
        BRANCH,
        &branch_head(&repo).await,
        HardenTier::Full,
    )
    .await
    .expect("record the harden marker");
    let sibling = Uuid::new_v4();
    let mut on_sibling = proposed(sibling, "older", &files(&["old.txt"]), false);
    if let ThreadEvent::ChangeProposed { branch_name, .. } = &mut on_sibling {
        *branch_name = "claude-code/sibling".into();
    }
    emit(bus, thread_id, on_sibling).await;
    let open = Uuid::new_v4();
    emit(
        bus,
        thread_id,
        proposed(open, "work", &files(&["a.txt"]), false),
    )
    .await;
    let asker = install_refusing_hook(bus, "require-a-plan", "ChangeProposed", "No plan.").await;

    let more = files(&["a.txt", "b.txt"]);
    let asked_input = input(thread_id, &repo_str, "more", &more);
    let outcome = engine
        .propose_change(asked_input, HoldReentry::default())
        .await
        .expect("propose");

    let ProposeOutcome::Refused(refusal) = outcome else {
        panic!("a refusing hook stops the proposal: {outcome:?}");
    };
    assert_eq!(refusal.reason, "No plan.");
    assert_eq!(asker.asked().len(), 1);
    assert_eq!(payloads(&pool, thread_id, "ChangeProposed").await.len(), 2);
    assert_eq!(status_of(&pool, sibling).await, ChangeStatus::Pending);
    assert_eq!(status_of(&pool, open).await, ChangeStatus::Withdrawn);
    let withheld = payloads(&pool, thread_id, "ProposalWithheld").await;
    assert_eq!(
        withheld.last().expect("announced")["reason"],
        "hook_refused"
    );
    assert_eq!(hook_refusals(&pool, "require-a-plan").await, 1);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_plan_shadow_hook_sees_both_proposal_verdicts_without_enforcing() {
    use crate::core::event_hooks::PROPOSAL_CHECK_EVENT;
    use crate::engine::git_ops::{record_planned, PlanMarkerKind};
    use crate::test_support::{hook_refusals, install_refusing_hook};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, repo, thread_id) = thread_with_work(&bus).await;
    let repo_str = repo.to_string_lossy().to_string();
    let plan = files(&["docs/plans/example.md"]);
    let slug = "shadow-plan";
    let asker = install_refusing_hook(&bus, slug, PROPOSAL_CHECK_EVENT, "shadow refused").await;

    let hold = hold_of(&pool, &bus, &input(thread_id, &repo_str, "work", &plan)).await;
    assert_eq!(hold, Some(ProposalHold::Plan(PlanHold::Missing)));

    record_planned(
        &pool,
        &repo,
        BRANCH,
        PlanMarkerKind::Planned,
        None,
        None,
        &[],
        "abc",
    )
    .await
    .unwrap();
    let hold = hold_of(&pool, &bus, &input(thread_id, &repo_str, "work", &plan)).await;
    assert_eq!(hold, None);

    let asked = asker.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(
        asked[0].payload["change_context"]["plan_marker"]["state"],
        "missing"
    );
    assert_eq!(
        asked[1].payload["change_context"]["plan_marker"]["kind"],
        "planned"
    );
    assert_eq!(
        asked[1].payload["change_context"]["landing_files"],
        serde_json::json!(plan)
    );
    assert_eq!(hook_refusals(&pool, slug).await, 0);
    teardown_test_db(&db).await;
}
