use super::driver::load_lane_records;
use super::recovery::{fold, LaneRecord};
use super::state::Place;
use super::*;
use crate::engine::change_ops::ApplyKindContext;
use crate::engine::continuation_reason::LANE_MODEL_RETRY_REASON;
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::{CodingAgentKind, ProviderError};
use crate::engine::thread_events::{EventChannel, EventMeta, ThreadEvent, UnqueueReason};
use crate::test_support::{setup_test_db, start_cc_session, teardown_test_db};

fn kind(kind: CodingAgentKind) -> ApplyKindContext {
    ApplyKindContext { kind, app_id: None }
}

#[test]
fn only_lucidos_source_in_the_engine_repo_takes_the_lane() {
    let engine_repo = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let lane = engine_repo.path();
    assert!(takes_landing_lane(
        &kind(CodingAgentKind::Lucidos),
        lane,
        lane
    ));
    assert!(!takes_landing_lane(&kind(CodingAgentKind::App), lane, lane));
    assert!(!takes_landing_lane(
        &kind(CodingAgentKind::External),
        lane,
        lane
    ));
    assert!(!takes_landing_lane(
        &kind(CodingAgentKind::Lucidos),
        other.path(),
        lane
    ));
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

async fn propose(bus: &EventBus, thread_id: Uuid, change_id: Uuid, branch: &str) {
    propose_in(bus, thread_id, change_id, branch, "/repo").await;
}

async fn propose_in(bus: &EventBus, thread_id: Uuid, change_id: Uuid, branch: &str, repo: &str) {
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: change_id.to_string(),
            description: Some("work".into()),
            files: vec!["a.rs".into()],
            requires_restart: false,
            origin: None,
            commit_sha: None,
            branch_name: branch.into(),
            repo_root: repo.into(),
            hardened: true,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;
}

fn queued_event(change_id: Uuid, snapshot: &str) -> ThreadEvent {
    ThreadEvent::ChangeQueued {
        change_id: change_id.to_string(),
        snapshot_sha: snapshot.into(),
    }
}

fn applied(change_id: Uuid, landing: Option<&str>) -> ThreadEvent {
    ThreadEvent::ChangeApplied {
        content: Default::default(),
        change_id: change_id.to_string(),
        requires_restart: false,
        client_update: false,
        commits: vec![],
        thread_title: None,
        actor: None,
        pre_merge_sha: landing.map(|_| "pre".to_string()),
        post_merge_sha: landing.map(str::to_string),
        landing_merge_sha: landing.map(str::to_string),
        path: String::new(),
    }
}

#[tokio::test]
async fn a_change_is_queued_until_it_lands_or_leaves() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    start_cc_session(&bus, thread, "work", None).await;
    let change = Uuid::new_v4();
    propose(&bus, thread, change, "work").await;
    assert_eq!(queued_snapshot(&pool, thread, change).await.unwrap(), None);

    emit(&bus, thread, queued_event(change, "snap1")).await;
    assert_eq!(
        queued_snapshot(&pool, thread, change).await.unwrap(),
        Some("snap1".into())
    );

    emit(
        &bus,
        thread,
        ThreadEvent::ChangeUnqueued {
            change_id: change.to_string(),
            reason: UnqueueReason::BatchFailed,
        },
    )
    .await;
    assert_eq!(queued_snapshot(&pool, thread, change).await.unwrap(), None);

    emit(&bus, thread, queued_event(change, "snap2")).await;
    assert_eq!(
        queued_changes(&pool, thread).await.unwrap(),
        vec![LaneMember {
            change_id: change,
            snapshot_sha: "snap2".into(),
            remote: None,
        }]
    );
    emit(&bus, thread, applied(change, Some("landing"))).await;
    assert!(queued_changes(&pool, thread).await.unwrap().is_empty());
    assert_eq!(
        landing_merge_of(&pool, thread, change).await.unwrap(),
        Some("landing".into())
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_change_stays_handed_off_until_it_lands_or_leaves() {
    use crate::engine::ports::landing::any_handed_off;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    start_cc_session(&bus, thread, "work", None).await;
    let queued = Uuid::new_v4();
    let change = Uuid::new_v4();
    propose(&bus, thread, change, "work").await;
    emit(&bus, thread, queued_event(queued, "snap1")).await;
    let handoff = || ThreadEvent::ChangeHandoffStarted {
        change_id: change.to_string(),
    };
    assert!(!any_handed_off(&pool, &[queued, change]).await.unwrap());

    emit(&bus, thread, handoff()).await;
    assert!(any_handed_off(&pool, &[queued, change]).await.unwrap());
    assert!(!any_handed_off(&pool, &[queued]).await.unwrap());
    assert!(!any_handed_off(&pool, &[]).await.unwrap());

    let left = ThreadEvent::ChangeUnqueued {
        change_id: change.to_string(),
        reason: UnqueueReason::Removed,
    };
    emit(&bus, thread, left).await;
    assert!(!any_handed_off(&pool, &[change]).await.unwrap());

    emit(&bus, thread, handoff()).await;
    emit(&bus, thread, applied(change, Some("landing"))).await;
    assert!(!any_handed_off(&pool, &[change]).await.unwrap());
    teardown_test_db(&db).await;
}

#[test]
fn origin_answers_never_pile_up_behind_a_slow_pass() {
    let state = crate::service::LandingState::new();
    assert!(state.claim_origin_answer());
    assert!(!state.claim_origin_answer(), "one unread answer is enough");
    state.take_origin_answer();
    assert!(
        state.claim_origin_answer(),
        "an answer during a pass buys one more"
    );

    let driver = include_str!("driver.rs");
    assert!(fn_body(driver, "notify_origin_answered").contains("claim_origin_answer()"));
    let handle = fn_body(driver, "handle");
    let (_, arm) = handle.split_once("LaneMsg::OriginAnswered =>").unwrap();
    let taken = arm.find("take_origin_answer()").expect("frees the slot");
    let read = arm.find("heal_landed_waiting()").expect("reads main");
    assert!(taken < read, "the slot frees before the pass reads");
}

#[tokio::test]
async fn lane_held_changes_names_the_queued_pending_changes_only() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (thread_a, thread_b) = (Uuid::new_v4(), Uuid::new_v4());
    start_cc_session(&bus, thread_a, "work-a", None).await;
    start_cc_session(&bus, thread_b, "work-b", None).await;
    let (queued, unqueued, landed, idle) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    for (thread, change, branch) in [
        (thread_a, queued, "work-a"),
        (thread_a, unqueued, "work-a2"),
        (thread_b, landed, "work-b"),
        (thread_b, idle, "work-b2"),
    ] {
        propose(&bus, thread, change, branch).await;
    }
    for (thread, change) in [(thread_a, queued), (thread_a, unqueued), (thread_b, landed)] {
        emit(&bus, thread, queued_event(change, "snap")).await;
    }
    emit(
        &bus,
        thread_a,
        ThreadEvent::ChangeUnqueued {
            change_id: unqueued.to_string(),
            reason: UnqueueReason::Removed,
        },
    )
    .await;
    emit(&bus, thread_b, applied(landed, Some("landing"))).await;

    let held = lane_held_changes(&pool, &[queued, unqueued, landed, idle])
        .await
        .unwrap();
    assert_eq!(held, std::collections::HashSet::from([queued]));
    assert!(lane_held_changes(&pool, &[]).await.unwrap().is_empty());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_removed_change_leaves_the_queue_and_is_not_rebuilt() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    start_cc_session(&bus, thread, "work", None).await;
    let change = Uuid::new_v4();
    propose(&bus, thread, change, "work").await;
    emit(&bus, thread, queued_event(change, "snap1")).await;
    emit(
        &bus,
        thread,
        ThreadEvent::ChangeUnqueued {
            change_id: change.to_string(),
            reason: UnqueueReason::Removed,
        },
    )
    .await;

    assert!(queued_changes(&pool, thread).await.unwrap().is_empty());
    let lane = fold(&load_lane_records(&pool).await.unwrap(), |_| true);
    assert_eq!(lane.place(change), Place::Absent);
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'reason' FROM events \
         WHERE thread_id = $1 AND event_type = 'ChangeUnqueued'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("removed"));
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_apply_without_a_landing_merge_reverts_as_before() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    start_cc_session(&bus, thread, "work", None).await;
    let change = Uuid::new_v4();
    propose(&bus, thread, change, "work").await;
    emit(&bus, thread, applied(change, None)).await;
    assert_eq!(landing_merge_of(&pool, thread, change).await.unwrap(), None);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn recovery_rebuilds_the_lane_from_stored_events() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let [landed, resolving, waiting] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for (change, branch) in [(landed, "b1"), (resolving, "b2"), (waiting, "b3")] {
        start_cc_session(&bus, change, branch, None).await;
        propose(&bus, change, change, branch).await;
    }
    emit(&bus, landed, queued_event(landed, "s1")).await;
    emit(&bus, landed, applied(landed, Some("m1"))).await;
    emit(&bus, resolving, queued_event(resolving, "s2")).await;
    let batch_id = Uuid::new_v4();
    let lane_thread_id = Uuid::new_v4();
    let member = LaneMember {
        change_id: resolving,
        snapshot_sha: "s2".into(),
        remote: None,
    };
    bus.emit(BusEvent::System(SystemEvent::LaneBatchStarted {
        batch_id,
        members: vec![member.clone()],
        base_sha: "base".into(),
        lane_thread_id,
    }))
    .await
    .expect("batch started");
    emit(&bus, waiting, queued_event(waiting, "s3")).await;

    let records = load_lane_records(&pool).await.unwrap();
    assert!(records.contains(&LaneRecord::BatchStarted {
        batch_id,
        base_sha: "base".into(),
        lane_thread_id,
        members: vec![member],
    }));
    let lane = fold(&records, |id| id != landed);
    assert_eq!(lane.place(landed), Place::Absent);
    assert_eq!(lane.place(resolving), Place::Resolving);
    assert_eq!(lane.place(waiting), Place::Waiting);

    bus.emit(BusEvent::System(SystemEvent::LaneBatchFailed {
        batch_id,
        reason: "aborted".into(),
        actor: None,
    }))
    .await
    .expect("batch failed");
    let lane = fold(&load_lane_records(&pool).await.unwrap(), |id| id != landed);
    assert!(lane.resolving().is_none(), "a failed batch stays closed");
    assert_eq!(lane.place(resolving), Place::Absent, "and requeues nothing");

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_restart_during_a_hold_lands_its_arrivals_in_order_after_the_batch() {
    use super::recovery::LaneRestore;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let [resolving, first, second] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for (change, branch) in [(resolving, "b1"), (first, "b2"), (second, "b3")] {
        start_cc_session(&bus, change, branch, None).await;
        propose(&bus, change, change, branch).await;
    }
    emit(&bus, resolving, queued_event(resolving, "s1")).await;
    let batch_id = Uuid::new_v4();
    let member = |change_id, snapshot: &str| LaneMember {
        change_id,
        snapshot_sha: snapshot.into(),
        remote: None,
    };
    emit_system(
        &bus,
        started(batch_id, Uuid::new_v4(), vec![member(resolving, "s1")]),
    )
    .await;
    emit_system(&bus, SystemEvent::LaneArrivalsHeld { batch_id }).await;
    emit(&bus, first, queued_event(first, "s2")).await;
    emit(&bus, second, queued_event(second, "s3")).await;

    let records = load_lane_records(&pool).await.unwrap();
    let mut restore = LaneRestore::of(&records, |_| true);
    let hold = restore.lane.arrival_hold().expect("the hold survives");
    assert_eq!(hold.arrivals(), &[first, second]);
    let age = restore.hold_age_secs.expect("its age is read");
    assert!(age < 60, "the hold began moments ago: {age}s");

    assert!(
        restore.lane.take_pass().is_empty(),
        "nothing passes during it"
    );
    restore.lane.end_batch(batch_id).expect("the batch lands");
    assert_eq!(
        restore.lane.take_pass(),
        vec![member(first, "s2"), member(second, "s3")]
    );

    emit_system(
        &bus,
        SystemEvent::LaneArrivalsReleased {
            batch_id,
            cause: LaneHoldRelease::CapReached,
            arrivals: vec![first, second],
        },
    )
    .await;
    let restore = LaneRestore::of(&load_lane_records(&pool).await.unwrap(), |_| true);
    assert!(
        restore.lane.arrival_hold().is_none(),
        "a released hold stays closed"
    );
    assert_eq!(restore.lane.waiting().len(), 2, "its arrivals still wait");

    teardown_test_db(&db).await;
}

fn calls(source: &str, primitive: &str) -> bool {
    source.lines().any(|line| {
        let code = line.split("//").next().unwrap_or("");
        code.contains(primitive) && !code.contains(&format!("fn {primitive}"))
    })
}

async fn emit_system(bus: &EventBus, event: SystemEvent) {
    bus.emit(BusEvent::System(event)).await.expect("emit");
}

fn started(batch_id: Uuid, lane_thread_id: Uuid, members: Vec<LaneMember>) -> SystemEvent {
    SystemEvent::LaneBatchStarted {
        batch_id,
        members,
        base_sha: "base".into(),
        lane_thread_id,
    }
}

#[tokio::test]
async fn a_lane_thread_that_still_works_has_not_settled() {
    use super::lane_thread::lane_thread_still_works;
    use crate::engine::thread_events::{EventWaitCancelCause, WakeMode};
    use crate::test_support::{
        end_coding_turn, event_wait_started, message_received, seed_coding_thread,
    };

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let lane = seed_coding_thread(&bus, None).await;
    emit_system(&bus, started(Uuid::new_v4(), lane, vec![])).await;
    assert!(
        lane_thread_still_works(&pool, lane).await.unwrap(),
        "running"
    );
    end_coding_turn(&bus, lane).await;
    assert!(!lane_thread_still_works(&pool, lane).await.unwrap(), "idle");

    let mut child_message = message_received("review this batch");
    let ThreadEvent::MessageReceived {
        parent_thread_id,
        wake_mode,
        ..
    } = &mut child_message
    else {
        unreachable!();
    };
    *parent_thread_id = Some(lane);
    *wake_mode = Some(WakeMode::WakeWhenAllDone);
    let child = Uuid::new_v4();
    emit(&bus, child, child_message).await;
    start_cc_session(&bus, child, "review", None).await;
    assert!(
        lane_thread_still_works(&pool, lane).await.unwrap(),
        "awaited child"
    );
    end_coding_turn(&bus, child).await;
    assert!(
        lane_thread_still_works(&pool, lane).await.unwrap(),
        "the last child's completion wakes the lane"
    );
    end_coding_turn(&bus, lane).await;
    assert!(
        !lane_thread_still_works(&pool, lane).await.unwrap(),
        "the wake turn settled"
    );

    let wait_id = Uuid::new_v4();
    emit(&bus, lane, event_wait_started(wait_id)).await;
    assert!(
        lane_thread_still_works(&pool, lane).await.unwrap(),
        "live event wait"
    );
    emit(
        &bus,
        lane,
        ThreadEvent::EventWaitCanceled {
            wait_id,
            cause: EventWaitCancelCause::UserStop,
            on: vec![],
            reason: String::new(),
        },
    )
    .await;
    assert!(
        !lane_thread_still_works(&pool, lane).await.unwrap(),
        "wait ended"
    );

    let queued_child = Uuid::new_v4();
    let queued_entry = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_queue (id, kind, thread_id, summary, request, status) \
         VALUES ($1, 'coding-agent', $2, 'Review (Codex)', \
                 jsonb_build_object('parent_thread_id', $3::text, 'wake_mode', 'wake-when-all-done'), \
                 'queued')",
    )
    .bind(queued_entry)
    .bind(queued_child)
    .bind(lane)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        lane_thread_still_works(&pool, lane).await.unwrap(),
        "queued awaited child with no thread_summaries row yet"
    );
    sqlx::query("DELETE FROM thread_queue WHERE id = $1")
        .bind(queued_entry)
        .execute(&pool)
        .await
        .unwrap();

    let quiet_entry = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_queue (id, kind, thread_id, summary, request, status) \
         VALUES ($1, 'sub-thread', $2, 'Quiet child', \
                 jsonb_build_object('parent_thread_id', $3::text, 'wake_mode', 'no-wake'), \
                 'queued')",
    )
    .bind(quiet_entry)
    .bind(Uuid::new_v4())
    .bind(lane)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        !lane_thread_still_works(&pool, lane).await.unwrap(),
        "queued no-wake child does not hold the lane open"
    );
    sqlx::query("DELETE FROM thread_queue WHERE id = $1")
        .bind(quiet_entry)
        .execute(&pool)
        .await
        .unwrap();

    emit(
        &bus,
        lane,
        ThreadEvent::UserQuestionAsked {
            tool_use_id: "toolu_review".into(),
            batch: None,
            cc_session_id: "lane".into(),
            question: "Continue landing?".into(),
            options: vec![],
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
    )
    .await;
    assert!(
        lane_thread_still_works(&pool, lane).await.unwrap(),
        "open card"
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn every_landing_setting_read_resolves_through_the_machine_made_guard() {
    let driver = include_str!("driver.rs");
    let resolver = fn_body(driver, stringify!(landing_setting));
    assert!(resolver.contains("LandingSetting::effective("));
    assert!(resolver.contains("self.machine_made_workspace"));
    assert_eq!(driver.matches(".try_read(").count(), 1, "one stored read");
    for reader in ["read_setting_for_landing", "reject_remote"] {
        assert!(
            fn_body(driver, reader).contains("self.engine.landing_setting()"),
            "{reader}"
        );
    }
    let follow = include_str!("../../../../lucidos-engine-boot/src/engine/follow_main.rs");
    let host = &follow[follow.find("impl FollowHost for LucidosEngine").unwrap()..];
    assert!(fn_body(host, "landing_order").contains("self.landing_setting()"));
    assert!(!follow.contains("LANDING_SETTING"));
}

#[test]
fn origin_intake_stops_unless_this_engine_lands_and_holds_the_lander_lock() {
    let driver = include_str!("driver.rs");
    let body = fn_body(driver, "intake_origin");
    let read = body.find("remote::read_queue(").expect("reads the queue");
    let setting = body
        .find("self.setting == LandingSetting::AnotherHost")
        .expect("checks the setting");
    let reconcile = body
        .find("self.multiple_landers.observe(")
        .expect("reconciles consumed members");
    let lock = body
        .find("self.hold_lander_lock()")
        .expect("takes the lock");
    let intake = body
        .find("self.lane.attach_remote(")
        .expect("takes in arrivals");
    assert!(setting < read, "only a lander reads the queue");
    assert!(
        reconcile < lock,
        "restored remote members are reconciled even without the lock"
    );
    assert!(lock < intake, "only the lock holder takes in arrivals");
    let refused = &body[lock..intake];
    assert!(
        refused.contains("self.give_queue_to_lander().await"),
        "a refused engine hands its remote members back to the lock holder"
    );
    let give = fn_body(driver, "give_queue_to_lander");
    assert!(give.contains("self.lane.unqueue("));
    assert!(give.contains("self.end_from_outside("));
    let reject = fn_body(driver, "reject_remote");
    let skip = reject
        .find("self.lander_lock.is_none()")
        .expect("an engine without the lock publishes no result");
    let publish = reject
        .find("remote::reject(")
        .expect("the lock holder publishes results");
    assert!(
        skip < publish,
        "ending a refused engine's batch leaves its remote members advertised"
    );
}

#[test]
fn a_completed_lane_turn_checks_whether_it_settled_before_landing() {
    let driver = include_str!("driver.rs");
    for entry in [
        "thread_ended",
        "restore_batch",
        "land_batch_waiting_for_origin",
    ] {
        let body = fn_body(driver, entry);
        assert!(body.contains("self.land_settled_thread("), "{entry}");
        assert!(!body.contains("self.land_when_free("), "{entry}");
    }
    let body = fn_body(driver, "land_settled_thread");
    let settle = body
        .find("lane_thread_still_works(")
        .expect("check for outstanding work");
    assert!(settle < body.find("self.landing = Some(batch_id)").unwrap());
    assert!(settle < body.find("self.land_when_free(").unwrap());
    assert!(
        body.contains("self.deferred_landing = Some((batch_id, thread_id))"),
        "deferring must remember the batch so silent settle events re-check it"
    );
    let handle = fn_body(driver, "handle");
    assert!(handle.contains("LaneMsg::ThreadSettleChanged"));
    assert!(handle.contains("self.recheck_deferred_landing("));
}

#[tokio::test]
async fn settle_changing_events_reach_the_landing_lane_feed() {
    use super::driver::{forward_lane_events, lane_event_types, LaneMsg};
    use crate::engine::event_bus::{LagReplay, ReplayScope};
    use crate::engine::thread_events::{ChildCompletionStatus, EventWaitCancelCause};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (mut rx, mut replay) =
        LagReplay::subscribe(&bus, ReplayScope::Workspace, Some(lane_event_types()));
    let lane = Uuid::new_v4();
    emit(
        &bus,
        lane,
        ThreadEvent::EventWaitCanceled {
            wait_id: Uuid::new_v4(),
            cause: EventWaitCancelCause::UserStop,
            on: vec![],
            reason: String::new(),
        },
    )
    .await;
    emit(
        &bus,
        lane,
        ThreadEvent::ChildReportFiled {
            never_started: false,
            child_thread_id: Uuid::new_v4(),
            child_thread_title: Some("Child".into()),
            status: ChildCompletionStatus::Success,
            summary: "done".into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        },
    )
    .await;

    emit_system(
        &bus,
        SystemEvent::ThreadQueueDropped {
            entry_id: Uuid::new_v4(),
            reason: "canceled".into(),
            actor: None,
        },
    )
    .await;

    let seen = std::sync::Mutex::new(Vec::new());
    for _ in 0..3 {
        assert!(
            forward_lane_events(rx.recv().await, &mut replay, &pool, |msg| {
                if let LaneMsg::ThreadSettleChanged(t) = msg {
                    seen.lock().unwrap().push(t);
                }
            })
            .await
        );
    }
    assert_eq!(
        seen.into_inner().unwrap(),
        vec![Some(lane), Some(lane), None]
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_failed_batch_leaves_every_member_pending_apply_ready_and_unqueued() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for actor in [
        None,
        Some(crate::engine::thread_events::MessageOrigin::Device {
            device_id: "test-device".into(),
        }),
    ] {
        use crate::engine::git_ops::{branch_head_sha, record_hardened, HardenTier};
        let members: Vec<(Uuid, Uuid)> = (0..2).map(|_| (Uuid::new_v4(), Uuid::new_v4())).collect();
        let mut repos = Vec::new();
        let mut lane_members = Vec::new();
        for (n, (thread, change)) in members.iter().enumerate() {
            let branch = format!("lucidos-b{n}-{thread}");
            let (tmp, repo, _wt) = crate::test_support::make_repo_and_worktree(&branch).await;
            repos.push(tmp);
            let snapshot_sha = branch_head_sha(&repo, &branch).await.unwrap();
            record_hardened(&pool, &repo, &branch, &snapshot_sha, HardenTier::Full)
                .await
                .unwrap();
            start_cc_session(&bus, *thread, &branch, None).await;
            propose_in(&bus, *thread, *change, &branch, repo.to_str().unwrap()).await;
            emit(&bus, *thread, queued_event(*change, &snapshot_sha)).await;
            lane_members.push(LaneMember {
                change_id: *change,
                snapshot_sha,
                remote: None,
            });
        }
        let batch_id = Uuid::new_v4();
        emit_system(&bus, started(batch_id, Uuid::new_v4(), lane_members)).await;
        emit_system(
            &bus,
            SystemEvent::LaneBatchFailed {
                batch_id,
                reason: "The lane thread was stopped.".into(),
                actor: actor.clone(),
            },
        )
        .await;
        for (thread, change) in &members {
            emit(
                &bus,
                *thread,
                ThreadEvent::ChangeUnqueued {
                    change_id: change.to_string(),
                    reason: UnqueueReason::BatchFailed,
                },
            )
            .await;
            sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
                .bind(thread)
                .execute(&pool)
                .await
                .unwrap();
        }

        let lane = fold(&load_lane_records(&pool).await.unwrap(), |_| true);
        assert!(
            lane.resolving_batch(batch_id).is_none(),
            "the batch stays closed"
        );
        for (thread, change) in &members {
            assert!(queued_changes(&pool, *thread).await.unwrap().is_empty());
            assert_eq!(lane.place(*change), Place::Absent, "nothing re-queues it");
            let row = crate::core::changes_projection::ChangesProjection::new(pool.clone())
                .get_by_id(*change)
                .await
                .unwrap()
                .expect("the change row");
            assert!(row.is_pending(), "still pending");
            let ready = crate::core::changes::keep_apply_ready_changes(&pool, vec![row])
                .await
                .unwrap();
            assert_eq!(ready.len(), 1, "still apply-ready");
        }
        let stored: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload->'data'->'actor' FROM events \
             WHERE event_type = 'LaneBatchFailed' AND aggregate_id = $1",
        )
        .bind(batch_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            stored.filter(|v| !v.is_null()).is_some(),
            actor.is_some(),
            "a Cancel names who canceled"
        );
    }
    teardown_test_db(&db).await;
}

fn fn_body(source: &str, name: &str) -> String {
    let start = source
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("no fn {name}"));
    let open = start + source[start..].find('{').expect("a body");
    let mut depth = 0usize;
    for (offset, ch) in source[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return source[open..=open + offset]
                        .lines()
                        .filter(|line| !line.trim_start().starts_with("//"))
                        .collect::<Vec<_>>()
                        .join("\n");
                }
            }
            _ => {}
        }
    }
    panic!("fn {name} never closes");
}

#[tokio::test]
async fn a_run_on_the_lane_thread_carries_the_open_batch() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let repo = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let git = |args: &'static [&'static str]| {
        let dir = repo.path().to_path_buf();
        async move {
            let out = crate::engine::git_ops::git_cmd(args, &dir).await.unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    };
    git(&["init", "-b", "main"]).await;
    git(&[
        "-c",
        "user.email=t@example.com",
        "-c",
        "user.name=T",
        "commit",
        "--allow-empty",
        "-m",
        "init",
    ])
    .await;

    let lane_thread = Uuid::new_v4();
    let batch_id = Uuid::new_v4();
    let user_turn = Uuid::new_v4();
    let duty_for_run =
        || lane_duty_for_run(&pool, workspace.path(), repo.path(), lane_thread, user_turn);
    assert_eq!(duty_for_run().await.unwrap(), None, "not a lane thread yet");
    emit_system(&bus, started(batch_id, lane_thread, vec![])).await;
    let duty = duty_for_run().await.unwrap().expect("the open batch");
    assert_eq!(duty.batch_id, batch_id);
    assert_eq!(duty.base_sha, "base");
    assert_eq!(
        duty.worktree.branch,
        crate::engine::git_ops::lane_branch(batch_id)
    );

    emit_system(
        &bus,
        SystemEvent::LaneBatchLanded {
            batch_id,
            pre_sha: "a".into(),
            post_sha: "b".into(),
        },
    )
    .await;
    let branch = crate::engine::git_ops::lane_branch(batch_id);
    let branch_exists = || {
        let refname = format!("refs/heads/{branch}");
        let dir = repo.path().to_path_buf();
        async move {
            crate::engine::git_ops::git_answer(
                &["rev-parse", "--verify", "--quiet", &refname],
                &dir,
            )
            .await
        }
    };
    let holder = workspace.path().join("holder");
    let holder_str = holder.to_string_lossy().to_string();
    let out = crate::engine::git_ops::git_cmd(
        &["worktree", "add", "-b", &branch, &holder_str],
        repo.path(),
    )
    .await
    .unwrap();
    assert!(out.status.success());
    let refused = duty_for_run().await;
    assert!(
        refused.is_err_and(|e| e.to_string()
            == "This landing batch landed. Start a new coding-agent thread for follow-up work."),
        "no run on a closed batch's branch while it stays"
    );
    assert_eq!(
        branch_exists().await,
        crate::engine::git_ops::GitAnswer::Yes
    );

    let out = crate::engine::git_ops::git_cmd(
        &["worktree", "remove", "--force", &holder_str],
        repo.path(),
    )
    .await
    .unwrap();
    assert!(out.status.success());
    assert!(
        duty_for_run().await.is_err(),
        "cleanup never grants ordinary duty"
    );
    assert_eq!(branch_exists().await, crate::engine::git_ops::GitAnswer::No);
    teardown_test_db(&db).await;
}

#[test]
fn every_lane_run_exit_answers_the_lane() {
    use crate::engine::continuation_reason::STALE_RESUME_ERROR;
    use lucidos_engine::engine::ports::landing::{unanswered_run_end, LaneThreadEnd};
    assert_eq!(
        unanswered_run_end(Ok(()), false),
        Some(LaneThreadEnd::Stopped),
        "a Stop during startup keeps the batch open"
    );
    assert_eq!(
        unanswered_run_end(Err("Failed to start the coding agent: no binary"), false),
        Some(LaneThreadEnd::Stopped)
    );
    assert!(
        matches!(LaneThreadEnd::of_unstarted_turn("no binary"), LaneThreadEnd::Failed(reason) if reason.contains("no binary"))
    );
    let unreachable = "Couldn't load settings from Cloud gateway https://gateway.example. \
         Check your network connection, or sign in again with /login.";
    assert_eq!(
        unanswered_run_end(Err(unreachable), false),
        Some(LaneThreadEnd::ModelUnreachable(unreachable.into())),
        "a start that could not reach the model keeps the batch open"
    );
    assert!(matches!(
        unanswered_run_end(
            Err("The lane worktree could not be prepared: disk full"),
            false
        ),
        Some(LaneThreadEnd::Stopped)
    ));
    assert_eq!(
        unanswered_run_end(Err(STALE_RESUME_ERROR), false),
        None,
        "the caller's retry answers instead"
    );
    for outcome in [Ok(()), Err("anything")] {
        assert_eq!(
            unanswered_run_end(outcome, true),
            None,
            "a shutdown leaves the batch to the restart"
        );
    }
}

#[test]
fn a_resolved_waiting_change_leaves_with_its_reason() {
    use super::driver::unqueue_reason_for;
    use crate::core::changes::ChangeStatus;
    assert_eq!(
        unqueue_reason_for(Some(ChangeStatus::SetAside)),
        Some(UnqueueReason::SetAside)
    );
    for gone in [
        Some(ChangeStatus::Discarded),
        Some(ChangeStatus::Withdrawn),
        None,
    ] {
        assert_eq!(unqueue_reason_for(gone), Some(UnqueueReason::Discarded));
    }
    for stays_silent in [
        ChangeStatus::Pending,
        ChangeStatus::Applied,
        ChangeStatus::Reverted,
    ] {
        assert_eq!(unqueue_reason_for(Some(stays_silent)), None);
    }
}

#[test]
fn every_member_leaving_a_pass_settles_its_source_thread() {
    use super::driver::PassOutcome;
    use super::landing::{LandingMerge, LandingStep};
    let merge = LandingMerge {
        first_parent: "p".into(),
        merge_sha: "m".into(),
    };
    let landed = LandingStep::Landed(merge.clone());
    let landed_earlier = LandingStep::AlreadyOnMain(Some(merge.clone()));
    let cases = [
        (&landed, None, Some(true)),
        (&landed, Some("update-ref failed"), Some(false)),
        (&LandingStep::AlreadyOnMain(None), None, Some(true)),
        (&landed_earlier, Some("update-ref failed"), Some(true)),
        (&LandingStep::Refused("protected".into()), None, Some(false)),
        (&LandingStep::SetAside, None, None),
        (&LandingStep::CheckFailed("over budget".into()), None, None),
    ];
    for (step, failed, settles) in cases {
        assert_eq!(
            PassOutcome::of(step, failed).settles_source(),
            settles,
            "{step:?} with {failed:?}"
        );
    }
}

#[tokio::test]
async fn recovery_reads_where_the_lane_thread_stood() {
    use super::recovery::{batch_recovery, BatchRecovery, LaneThreadState};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let state = |thread: Uuid, branch: String| {
        let pool = pool.clone();
        async move {
            super::lane_thread::lane_thread_state(&pool, thread, &branch)
                .await
                .unwrap()
        }
    };
    let cc = EventMeta {
        channel: Some(EventChannel::CodingAgent),
        ..EventMeta::NONE
    };
    let terminal = |event: ThreadEvent, thread: Uuid| BusEvent::Thread {
        thread_id: thread,
        event,
        meta: cc.clone(),
    };

    let not_opened = Uuid::new_v4();
    let branch = crate::engine::git_ops::lane_branch(Uuid::new_v4());
    assert_eq!(state(not_opened, branch).await, LaneThreadState::NotOpened);
    assert_eq!(
        batch_recovery(LaneThreadState::NotOpened),
        BatchRecovery::OpenLaneThread
    );

    let mid = Uuid::new_v4();
    let mid_branch = crate::engine::git_ops::lane_branch(Uuid::new_v4());
    start_cc_session(&bus, mid, &mid_branch, None).await;
    assert_eq!(
        state(mid, mid_branch.clone()).await,
        LaneThreadState::Unfinished
    );
    bus.emit(terminal(
        ThreadEvent::ResponseAborted {
            text: String::new(),
            images: Vec::new(),
            model: None,
            reasoning_effort: None,
            cause: crate::engine::thread_events::AbortCause::EngineShutdown,
        },
        mid,
    ))
    .await
    .unwrap();
    assert_eq!(
        state(mid, mid_branch).await,
        LaneThreadState::Unfinished,
        "a shutdown boundary leaves the turn to the thread's own recovery"
    );
    assert_eq!(
        batch_recovery(LaneThreadState::Unfinished),
        BatchRecovery::AwaitLaneThread
    );

    let done = Uuid::new_v4();
    let done_branch = crate::engine::git_ops::lane_branch(Uuid::new_v4());
    start_cc_session(&bus, done, &done_branch, None).await;
    bus.emit(terminal(
        ThreadEvent::ResponseGenerated {
            text: "Resolved.".into(),
            images: Vec::new(),
            model: None,
            reasoning_effort: None,
        },
        done,
    ))
    .await
    .unwrap();
    bus.emit(terminal(
        ThreadEvent::CodingAgentIdled {
            has_changes: true,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
        done,
    ))
    .await
    .unwrap();
    assert_eq!(state(done, done_branch).await, LaneThreadState::Finished);
    assert_eq!(
        batch_recovery(LaneThreadState::Finished),
        BatchRecovery::Land
    );
    teardown_test_db(&db).await;
}

const REFUSED: &str = "API Error: Connection refused (ECONNREFUSED)";

struct LaneTurns {
    pool: sqlx::PgPool,
    bus: EventBus,
    thread: Uuid,
    branch: String,
}

impl LaneTurns {
    async fn open(pool: &sqlx::PgPool) -> Self {
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = Uuid::new_v4();
        let branch = crate::engine::git_ops::lane_branch(Uuid::new_v4());
        start_cc_session(&bus, thread, &branch, None).await;
        Self {
            pool: pool.clone(),
            bus,
            thread,
            branch,
        }
    }

    async fn emit(&self, event: ThreadEvent, request_event_id: Option<Uuid>) -> Uuid {
        let meta = EventMeta {
            channel: Some(EventChannel::CodingAgent),
            request_event_id,
            ..EventMeta::NONE
        };
        let thread_id = self.thread;
        let event = BusEvent::Thread {
            thread_id,
            event,
            meta,
        };
        self.bus.emit(event).await.unwrap().unwrap().event_id
    }

    async fn message(&self, text: &str) -> Uuid {
        self.message_with_images(text, &[]).await
    }

    async fn message_with_images(&self, text: &str, image_hashes: &[&str]) -> Uuid {
        let message = serde_json::json!({
            "type": "MessageReceived", "text": text, "mode": "human",
            "user_image_hashes": image_hashes,
        });
        let event = serde_json::from_value(message).unwrap();
        self.emit(event, None).await
    }

    async fn forward(&self, message: Uuid) {
        let sent = serde_json::json!({
            "type": "CodingAgentPromptSent", "text": "forwarded",
            "input_event_id": message,
        });
        self.emit(serde_json::from_value(sent).unwrap(), None).await;
    }

    async fn ask_to_continue(&self) -> Uuid {
        let reason = "user_clicked_continue".into();
        self.emit(ThreadEvent::ContinuationRequested { reason }, None)
            .await
    }

    async fn fail(&self, error: &str, typed: Option<ProviderError>, request: Option<Uuid>) {
        let event = ThreadEvent::ResponseFailed {
            error: error.into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: typed,
        };
        self.emit(event, request).await;
    }

    async fn state(&self) -> super::recovery::LaneThreadState {
        super::lane_thread::lane_thread_state(&self.pool, self.thread, &self.branch)
            .await
            .unwrap()
    }
}

fn typed(code: &str, status: Option<u16>) -> Option<ProviderError> {
    Some(ProviderError {
        code: code.into(),
        detail: None,
        status,
    })
}

#[tokio::test]
async fn a_restart_waits_only_for_the_latest_run_that_could_not_reach_the_model() {
    use super::recovery::{batch_recovery, BatchRecovery, LaneThreadState};
    let (pool, db) = setup_test_db().await;
    let waiting = LaneThreadState::ModelUnreachable(REFUSED.into());
    assert_eq!(
        batch_recovery(waiting.clone()),
        BatchRecovery::WaitForModel(REFUSED.into())
    );

    let turns = LaneTurns::open(&pool).await;
    let first = turns.message("Merge main.").await;
    turns.fail(REFUSED, None, Some(first)).await;
    assert_eq!(turns.state().await, waiting, "a genuine failure");

    let asked = turns.ask_to_continue().await;
    assert_eq!(
        turns.state().await,
        LaneThreadState::Unfinished,
        "an unclaimed Continue stays with the thread"
    );
    turns.fail(REFUSED, None, Some(asked)).await;
    assert_eq!(turns.state().await, waiting, "the continued run failed too");

    let newer = turns.message("Try once more.").await;
    turns.fail(REFUSED, None, Some(asked)).await;
    assert_eq!(
        turns.state().await,
        LaneThreadState::Unfinished,
        "an old run's late failure says nothing about the newer run"
    );
    turns.fail(REFUSED, None, None).await;
    assert_eq!(
        turns.state().await,
        LaneThreadState::Unfinished,
        "a failure with no request id names no run"
    );
    turns
        .emit(
            ThreadEvent::ResponseAborted {
                text: String::new(),
                images: Vec::new(),
                model: None,
                reasoning_effort: None,
                cause: crate::engine::thread_events::AbortCause::SafetyNet,
            },
            Some(newer),
        )
        .await;
    assert_eq!(
        turns.state().await,
        LaneThreadState::Unfinished,
        "a crash keeps the manual Continue"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_live_end_and_a_restart_read_one_failure_alike() {
    use super::recovery::LaneThreadState;
    let (pool, db) = setup_test_db().await;
    let frames = [
        (REFUSED, None, true),
        (
            "wording nobody has seen",
            typed("connection_failed", None),
            true,
        ),
        (REFUSED, typed("model_not_found", None), false),
        ("x", typed("http_connection_failed", Some(401)), false),
        ("x", typed("http_connection_failed", Some(429)), false),
        ("x", typed("http_connection_failed", Some(502)), true),
        ("The agent returned an empty response.", None, false),
    ];
    for (error, provider_error, unreachable) in frames {
        let live = LaneThreadEnd::of_failure(error, provider_error.as_ref());
        assert_eq!(
            live == LaneThreadEnd::ModelUnreachable(error.into()),
            unreachable,
            "live: {error} {provider_error:?}"
        );
        let turns = LaneTurns::open(&pool).await;
        let run = turns.message("Merge main.").await;
        turns.fail(error, provider_error.clone(), Some(run)).await;
        assert_eq!(
            turns.state().await == LaneThreadState::ModelUnreachable(error.into()),
            unreachable,
            "restart: {error} {provider_error:?}"
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_follow_up_the_failing_run_took_starts_no_newer_run() {
    use super::recovery::LaneThreadState;
    let (pool, db) = setup_test_db().await;
    let turns = LaneTurns::open(&pool).await;
    let run = turns.message("Merge main.").await;
    let follow_up = turns.message("Also run the tests.").await;
    turns.forward(follow_up).await;
    turns.fail(REFUSED, None, Some(run)).await;
    assert_eq!(
        turns.state().await,
        LaneThreadState::ModelUnreachable(REFUSED.into())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_restart_keeps_the_wait_for_a_run_a_finished_child_started() {
    use super::recovery::LaneThreadState;
    let (pool, db) = setup_test_db().await;
    let turns = LaneTurns::open(&pool).await;
    turns.message("Merge main.").await;
    let report = serde_json::json!({
        "type": "ChildThreadCompleted",
        "child_thread_id": Uuid::new_v4(), "status": "success", "summary": "Review done."
    });
    let woke = turns
        .emit(serde_json::from_value(report).unwrap(), None)
        .await;
    turns.fail(REFUSED, None, Some(woke)).await;
    assert_eq!(
        turns.state().await,
        LaneThreadState::ModelUnreachable(REFUSED.into())
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn manual_continue_replays_an_engaged_lane_threads_unread_opening() {
    use lucidos_engine::engine::undelivered_input::resume_input;
    let (pool, db) = setup_test_db().await;
    let turns = LaneTurns::open(&pool).await;
    turns
        .emit(
            ThreadEvent::CodingAgentTextStreamed {
                text: "Merging.".into(),
                parent_tool_use_id: None,
                progress_note: false,
                coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            },
            None,
        )
        .await;
    let opening = turns
        .emit(
            serde_json::from_value(serde_json::json!({
                "type":"MessageReceived", "text":"Catch up with main.", "mode":"engine",
                "origin":{"kind":"engine","reason":{"kind":"merge_conflict"}}
            }))
            .unwrap(),
            None,
        )
        .await;
    use lucidos_engine::engine::{
        failure_terminator::ensure_run_failure_terminator_emitted, start_failure::AgentStartFailure,
    };
    for attempt in 0..101 {
        let request = if attempt == 0 {
            opening
        } else {
            turns.ask_to_continue().await
        };
        let failure =
            AgentStartFailure::startup("The lane worktree could not be prepared: disk full");
        ensure_run_failure_terminator_emitted(
            &turns.bus,
            turns.thread,
            request,
            Some(EventChannel::CodingAgent),
            failure.as_ref(),
        )
        .await;
    }
    turns.ask_to_continue().await;
    let input = resume_input(&pool, turns.thread, Some("user_clicked_continue"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(input.text, "Catch up with main.");
    assert_eq!(input.event_ids, [opening]);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_retry_carries_only_the_input_the_agent_never_took_in() {
    use lucidos_engine::engine::undelivered_input::resume_input;
    let (pool, db) = setup_test_db().await;
    let turns = LaneTurns::open(&pool).await;
    let unread = || resume_input(&pool, turns.thread, Some(LANE_MODEL_RETRY_REASON));
    let first = turns.message("Merge main.").await;
    let input = unread()
        .await
        .unwrap()
        .expect("the first message is unread");
    assert_eq!(
        (input.text.as_str(), input.event_ids),
        ("Merge main.", vec![first])
    );
    turns
        .emit(
            ThreadEvent::CodingAgentTextStreamed {
                text: "Merging.".into(),
                parent_tool_use_id: None,
                progress_note: false,
                coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            },
            None,
        )
        .await;
    assert!(unread().await.unwrap().is_none());

    let forwarded = turns.message("The session has this one.").await;
    turns.forward(forwarded).await;
    let tests = turns.message("Also run the tests.").await;
    let image = turns
        .message_with_images("", &["0123456789abcdef.png"])
        .await;
    let input = unread().await.unwrap().expect("two messages are unread");
    assert_eq!(input.text, "Also run the tests.");
    assert_eq!(input.image_hashes, ["0123456789abcdef.png"]);
    assert_eq!(input.event_ids, [tests, image]);

    let closed = pool.clone();
    closed.close().await;
    let unreadable = resume_input(&closed, turns.thread, Some(LANE_MODEL_RETRY_REASON)).await;
    assert!(unreadable.is_err(), "a failed read is no empty inbox");
    teardown_test_db(&db).await;
}

fn closing_device() -> crate::engine::thread_events::MessageOrigin {
    crate::engine::thread_events::MessageOrigin::Device {
        device_id: "test-device".into(),
    }
}

async fn delete_threads(bus: &EventBus, thread_ids: Vec<Uuid>) {
    emit_system(
        bus,
        SystemEvent::ThreadsDeleted {
            thread_ids,
            event_count: 0,
            memory_count: 0,
            actor: Some(closing_device()),
        },
    )
    .await;
}

#[tokio::test]
async fn main_followed_reaches_the_landing_lane_feed() {
    use super::driver::{forward_lane_events, lane_event_types, LaneMsg};
    use crate::engine::event_bus::{LagReplay, ReplayScope};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (mut rx, mut replay) =
        LagReplay::subscribe(&bus, ReplayScope::Workspace, Some(lane_event_types()));
    bus.emit(BusEvent::System(SystemEvent::MainFollowed {
        repo: "checkout".into(),
        from_sha: "before".into(),
        to_sha: "after".into(),
    }))
    .await
    .unwrap();

    let followed = std::sync::Mutex::new(Vec::new());
    assert!(
        forward_lane_events(rx.recv().await, &mut replay, &pool, |msg| {
            if let LaneMsg::MainFollowed { repo, to_sha } = msg {
                followed.lock().unwrap().push((repo, to_sha));
            }
        })
        .await
    );
    assert_eq!(
        followed.into_inner().unwrap(),
        vec![("checkout".to_string(), "after".to_string())]
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_archived_or_deleted_thread_reaches_the_lane_through_a_lag() {
    use super::driver::{forward_lane_events, LaneMsg};
    use super::lane_thread::LANE_THREAD_CLOSING_EVENT_TYPES;
    use crate::engine::event_bus::{LagReplay, ReplayScope};
    use crate::test_support::{flood_past_bus_capacity, seed_chat_thread, seed_thread_event};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let archived = seed_chat_thread(&bus, "a lane thread").await;
    seed_thread_event(
        &bus,
        archived,
        ThreadEvent::ResponseGenerated {
            text: "resolved".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
    )
    .await;
    let deleted = Uuid::new_v4();
    let (mut rx, mut replay) = LagReplay::subscribe(
        &bus,
        ReplayScope::Workspace,
        Some(LANE_THREAD_CLOSING_EVENT_TYPES.to_vec()),
    );

    bus.emit(BusEvent::Thread {
        thread_id: archived,
        event: ThreadEvent::ThreadArchived,
        meta: EventMeta::with_actor(Some(closing_device())),
    })
    .await
    .expect("archive");
    delete_threads(&bus, vec![deleted]).await;
    flood_past_bus_capacity(&bus);

    let closed = std::sync::Mutex::new(Vec::new());
    assert!(
        forward_lane_events(rx.recv().await, &mut replay, &pool, |msg| {
            if let LaneMsg::ThreadClosed { thread_id, actor } = msg {
                closed.lock().unwrap().push((thread_id, actor));
            }
        })
        .await
    );
    assert_eq!(
        closed.into_inner().unwrap(),
        vec![
            (archived, Some(closing_device())),
            (deleted, Some(closing_device()))
        ]
    );
    teardown_test_db(&db).await;
}

#[test]
fn the_lane_replays_every_event_that_closes_a_thread() {
    use super::lane_thread::{lane_thread_closures, LANE_THREAD_CLOSING_EVENT_TYPES};
    let thread = Uuid::new_v4();
    let closing = [
        BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::ThreadArchived,
            meta: EventMeta::NONE,
        },
        BusEvent::System(SystemEvent::ThreadsDeleted {
            thread_ids: vec![thread],
            event_count: 0,
            memory_count: 0,
            actor: None,
        }),
    ];
    for event in &closing {
        assert_eq!(lane_thread_closures(event), vec![(thread, None)]);
        let event_type = match event {
            BusEvent::Thread { event, .. } => event.event_type(),
            BusEvent::System(event) => event.event_type(),
        };
        assert!(LANE_THREAD_CLOSING_EVENT_TYPES.contains(&event_type));
    }
    assert_eq!(LANE_THREAD_CLOSING_EVENT_TYPES.len(), closing.len());
    let saved = BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::ThreadSaved,
        meta: EventMeta::NONE,
    };
    assert!(lane_thread_closures(&saved).is_empty());
}

#[tokio::test]
async fn a_restart_reads_an_archived_or_deleted_lane_thread_as_closed() {
    use super::recovery::{batch_recovery, BatchRecovery, LaneThreadState};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let state = |thread: Uuid| {
        let pool = pool.clone();
        async move {
            let branch = crate::engine::git_ops::lane_branch(Uuid::new_v4());
            super::lane_thread::lane_thread_state(&pool, thread, &branch)
                .await
                .unwrap()
        }
    };

    let archived = crate::test_support::seed_chat_thread(&bus, "a lane thread").await;
    crate::test_support::seed_thread_event(
        &bus,
        archived,
        ThreadEvent::ResponseGenerated {
            text: "resolved".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
    )
    .await;
    assert_ne!(state(archived).await, LaneThreadState::Closed);
    crate::test_support::seed_thread_event(&bus, archived, ThreadEvent::ThreadArchived).await;
    assert_eq!(state(archived).await, LaneThreadState::Closed);

    let deleted = Uuid::new_v4();
    assert_eq!(state(deleted).await, LaneThreadState::NotOpened);
    delete_threads(&bus, vec![Uuid::new_v4(), deleted]).await;
    assert_eq!(
        state(deleted).await,
        LaneThreadState::Closed,
        "a delete leaves no event on the thread, yet it is not unopened"
    );
    assert_eq!(batch_recovery(LaneThreadState::Closed), BatchRecovery::Fail);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_stale_lane_session_never_gets_ordinary_teardown() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let workspace = tempfile::tempdir().unwrap();
    let ordinary = Uuid::new_v4();
    assert_eq!(
        lane_batch_of_stale_session(&pool, workspace.path(), ordinary, None, false)
            .await
            .unwrap(),
        None
    );
    let thread = Uuid::new_v4();
    let batch = Uuid::new_v4();
    emit_system(&bus, started(batch, thread, vec![])).await;
    assert_eq!(
        lane_batch_of_stale_session(
            &pool,
            workspace.path(),
            thread,
            Some("historical-ordinary-branch"),
            false
        )
        .await
        .unwrap(),
        Some(batch)
    );
    assert_eq!(
        lane_batch_of_stale_session(&pool, workspace.path(), thread, None, true)
            .await
            .unwrap(),
        Some(batch),
        "discard on an open batch still ends its lane duty",
    );
    emit_system(
        &bus,
        SystemEvent::LaneBatchFailed {
            batch_id: batch,
            reason: "Canceled from the landing lane.".into(),
            actor: None,
        },
    )
    .await;
    assert_eq!(
        lane_batch_of_stale_session(
            &pool,
            workspace.path(),
            thread,
            Some(&crate::engine::git_ops::lane_branch(batch)),
            true
        )
        .await
        .unwrap(),
        Some(batch),
        "discard on an integration session stays with the lane",
    );
    start_cc_session(&bus, thread, "historical-ordinary-branch", None).await;
    assert_eq!(
        lane_batch_of_stale_session(
            &pool,
            workspace.path(),
            thread,
            Some("historical-ordinary-branch"),
            false
        )
        .await
        .unwrap(),
        Some(batch)
    );
    assert_eq!(
        lane_batch_of_stale_session(
            &pool,
            workspace.path(),
            thread,
            Some("historical-ordinary-branch"),
            true
        )
        .await
        .unwrap(),
        None,
        "explicit discard still cleans up historical ordinary work",
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_turn_the_lane_sent_never_outlives_its_batch() {
    use crate::engine::thread_events::{ActorMode, MessageOrigin};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let not_a_repo = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let lane_thread = Uuid::new_v4();
    let batch_id = Uuid::new_v4();
    emit_system(&bus, started(batch_id, lane_thread, vec![])).await;
    let mut sent = crate::test_support::message_received("Resolve the batch.");
    if let ThreadEvent::MessageReceived { origin, mode, .. } = &mut sent {
        *origin = Some(MessageOrigin::engine(super::lane_thread::lane_turn_reason()));
        *mode = ActorMode::Engine;
    }
    let lane_turn = bus
        .emit(BusEvent::Thread {
            thread_id: lane_thread,
            event: sent,
            meta: EventMeta {
                channel: Some(EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        })
        .await
        .expect("emit")
        .expect("persisted")
        .event_id;
    let typed_turn = Uuid::new_v4();
    let duty = |request: Uuid| {
        lane_duty_for_run(
            &pool,
            workspace.path(),
            not_a_repo.path(),
            lane_thread,
            request,
        )
    };
    assert_eq!(
        duty(lane_turn).await.unwrap().map(|d| d.batch_id),
        Some(batch_id),
        "the open batch carries the lane's turn"
    );

    emit_system(
        &bus,
        SystemEvent::LaneBatchFailed {
            batch_id,
            reason: "Canceled from the landing lane.".into(),
            actor: None,
        },
    )
    .await;
    let refused = duty(lane_turn).await;
    assert!(
        refused.is_err_and(|e| e.to_string() == super::lane_thread::LANE_TURN_OUTLIVED_BATCH),
        "the lane's turn is refused once its batch ended"
    );
    assert!(
        duty(typed_turn).await.is_err(),
        "typed turns cannot outlive the batch"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_restart_finds_a_member_its_failed_batch_left_queued() {
    use super::recovery::LaneRestore;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let change = Uuid::new_v4();
    start_cc_session(&bus, thread, "work", None).await;
    propose(&bus, thread, change, "work").await;
    emit(&bus, thread, queued_event(change, "snap1")).await;
    let batch_id = Uuid::new_v4();
    let member = LaneMember {
        change_id: change,
        snapshot_sha: "snap1".into(),
        remote: None,
    };
    emit_system(&bus, started(batch_id, Uuid::new_v4(), vec![member])).await;
    emit_system(
        &bus,
        SystemEvent::LaneBatchFailed {
            batch_id,
            reason: "The lane thread was stopped.".into(),
            actor: None,
        },
    )
    .await;

    assert_eq!(queued_changes(&pool, thread).await.unwrap().len(), 1);
    let restore = LaneRestore::of(&load_lane_records(&pool).await.unwrap(), |_| true);
    assert_eq!(restore.stranded, vec![change]);
    assert_eq!(queued_thread(&pool, change).await.unwrap(), Some(thread));
    assert_eq!(queued_thread(&pool, Uuid::new_v4()).await.unwrap(), None);

    emit(
        &bus,
        thread,
        ThreadEvent::ChangeUnqueued {
            change_id: change.to_string(),
            reason: UnqueueReason::BatchFailed,
        },
    )
    .await;
    assert!(queued_changes(&pool, thread).await.unwrap().is_empty());
    let restore = LaneRestore::of(&load_lane_records(&pool).await.unwrap(), |_| true);
    assert!(restore.stranded.is_empty());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn restored_lane_never_reclaims_archived_worktrees_or_queues() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let change = Uuid::new_v4();
    start_cc_session(&bus, thread, "work", None).await;
    propose(&bus, thread, change, "work").await;
    emit(&bus, thread, queued_event(change, "snap1")).await;
    let batch = Uuid::new_v4();
    emit_system(
        &bus,
        started(
            batch,
            Uuid::new_v4(),
            vec![LaneMember {
                change_id: change,
                snapshot_sha: "snap1".into(),
                remote: None,
            }],
        ),
    )
    .await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, 'snapshot', now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).execute(&pool).await.unwrap();
    let restore =
        super::recovery::LaneRestore::of(&load_lane_records(&pool).await.unwrap(), |_| true);
    assert!(
        restore.opened_here.is_empty(),
        "restored history cannot authorize deleting worktrees"
    );
    assert_eq!(restore.lane.place(change), Place::Absent);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn restored_lane_settlement_is_durable_retryable_and_preserves_fresh_apply() {
    use super::settle_restored_lane;
    use crate::test_support::refuse_event_type;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let change = Uuid::new_v4();
    start_cc_session(&bus, thread, "work", None).await;
    propose(&bus, thread, change, "work").await;
    emit(&bus, thread, queued_event(change, "old")).await;
    let batch = Uuid::new_v4();
    emit_system(
        &bus,
        started(
            batch,
            Uuid::new_v4(),
            vec![LaneMember {
                change_id: change,
                snapshot_sha: "old".into(),
                remote: None,
            }],
        ),
    )
    .await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, 'snapshot', now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).execute(&pool).await.unwrap();
    refuse_event_type(&pool, "ChangeUnqueued").await;
    for _ in 0..2 {
        assert!(settle_restored_lane(&pool, &bus).await.is_err());
        assert_eq!(queued_changes(&pool, thread).await.unwrap().len(), 1);
    }
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&pool)
        .await
        .unwrap();
    for _ in 0..2 {
        settle_restored_lane(&pool, &bus).await.unwrap();
        assert!(queued_changes(&pool, thread).await.unwrap().is_empty());
    }
    let counts: (i64, i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE event_type = 'LaneBatchFailed'), count(*) FILTER (WHERE event_type = 'ChangeUnqueued') FROM events")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (1, 1));
    emit(&bus, thread, queued_event(change, "fresh")).await;
    settle_restored_lane(&pool, &bus).await.unwrap();
    let records = load_lane_records(&pool).await.unwrap();
    let restore = super::recovery::LaneRestore::of(&records, |_| true);
    assert!(restore.opened_here.is_empty());
    assert_ne!(restore.lane.place(change), Place::Absent);
    assert_eq!(
        queued_snapshot(&pool, thread, change)
            .await
            .unwrap()
            .as_deref(),
        Some("fresh")
    );
    sqlx::query("ALTER TABLE snapshot_restore_boundary RENAME TO unavailable_restore_boundary")
        .execute(&pool)
        .await
        .unwrap();
    assert!(load_lane_records(&pool).await.is_err());
    assert!(settle_restored_lane(&pool, &bus).await.is_err());
    teardown_test_db(&db).await;
}

#[test]
fn closed_batch_refusal_names_only_the_origins_that_applied_changes() {
    use super::lane_thread::closed_batch_refusal;
    use crate::engine::thread_events::landing_lane::RemoteLaneSource;
    let local = LaneMember {
        change_id: Uuid::new_v4(),
        snapshot_sha: "snapshot".into(),
        remote: None,
    };
    let remote = |gateway: Option<&str>| LaneMember {
        remote: Some(RemoteLaneSource {
            oid: "oid".into(),
            title: "title".into(),
            summary: String::new(),
            branch: "branch".into(),
            gateway: gateway.map(str::to_owned),
        }),
        ..local.clone()
    };
    let named = remote(Some("example-gateway"));
    let unnamed = remote(None);
    for (members, places) in [
        (vec![local.clone()], "in this workspace"),
        (vec![named.clone()], "on Lucidos on example-gateway"),
        (vec![unnamed.clone()], "in the workspace that applied it"),
        (
            vec![local, named.clone(), named, unnamed],
            "in this workspace, on Lucidos on example-gateway, in the workspace that applied it",
        ),
    ] {
        assert_eq!(closed_batch_refusal(Some("Setup failed"), &members), format!("This landing batch failed: Setup failed. Apply its changes again {places} to start a new landing batch."));
        assert!(!closed_batch_refusal(None, &members).contains("Apply"));
    }
}

#[tokio::test]
async fn a_closed_batch_does_not_reopen_a_historical_spend_cap() {
    let (pool, db) = setup_test_db().await;
    let turns = LaneTurns::open(&pool).await;
    let request = turns.message("continue").await;
    let refusal = super::lane_thread::closed_batch_refusal(Some("402 Payment Required"), &[]);
    lucidos_engine::engine::failure_terminator::ensure_failure_terminator_emitted(
        &turns.bus,
        turns.thread,
        request,
        Some(EventChannel::CodingAgent),
        &refusal,
    )
    .await;
    let failure: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id=$1 AND event_type='ResponseFailed'",
    )
    .bind(turns.thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(failure["spend_cap"].is_null(), "{failure}");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_failed_lane_continue_cannot_become_an_ordinary_merge_worker() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let repo = tempfile::tempdir().unwrap();
    let initialized = crate::engine::git_ops::git_cmd(&["init", "-b", "main"], repo.path())
        .await
        .unwrap();
    assert!(initialized.status.success());
    let workspace = tempfile::tempdir().unwrap();
    let thread = Uuid::new_v4();
    let batch = Uuid::new_v4();
    let member = LaneMember {
        change_id: Uuid::new_v4(),
        snapshot_sha: "snapshot".into(),
        remote: None,
    };
    emit_system(&bus, started(batch, thread, vec![member])).await;
    emit_system(
        &bus,
        SystemEvent::LaneBatchFailed {
            batch_id: batch,
            reason: "Canceled from the landing lane.".into(),
            actor: Some(closing_device()),
        },
    )
    .await;
    let request = bus
        .emit(BusEvent::Thread {
            thread_id: thread,
            event: crate::test_support::message_received("continue"),
            meta: EventMeta::NONE,
        })
        .await
        .unwrap()
        .unwrap()
        .event_id;
    let admitted = lane_duty_for_run(&pool, workspace.path(), repo.path(), thread, request).await;
    assert_eq!(admitted.unwrap_err().to_string(), "This landing batch failed: Canceled from the landing lane. Apply its changes again in this workspace to start a new landing batch.");
    teardown_test_db(&db).await;
}

mod guard_tests {
    use super::*;

    #[test]
    fn only_the_lane_and_the_app_path_move_main() {
        use crate::test_support::source_scan::production_sources;
        const PRIMITIVES: &[&str] = &[
            "ff_main_to_locked(",
            "ff_main_to_branch(",
            "catchup_and_ff_to_main(",
            "ff_merge_to_main(",
            "move_local_main(",
            "follow_origin_main(",
            "follow_source_main(",
        ];
        const ALLOWED: &[(&str, &str)] = &[
            ("engine/git_ops/merge.rs", "the primitives themselves"),
            ("engine/landing_lane/landing.rs", "the landing lane"),
            ("engine/landing_lane/integration.rs", "the landing lane"),
            (
                "../../lucidos-engine-boot/src/engine/follow_main.rs",
                "following origin/main, a fast-forward only (ADR 0589)",
            ),
            (
                "../../lucidos-engine-boot/src/follow_main.rs",
                "the source main follower (ADR 0589)",
            ),
            (
                "engine/git_ops/origin.rs",
                "following origin/main where git cannot write every file (ADR 0963)",
            ),
            (
                "engine/change_ops/discard.rs",
                "a revert made in its own checkout, under the repo locks (ADR 0963)",
            ),
            ("engine/change_ops/apply.rs", "the app path's Tiers 1 to 3"),
            (
                "engine/agent_session/apply_now.rs",
                "the app path's live-session Apply Now and Tier-1 recovery",
            ),
            (
                "engine/agent_session/run_session/completion.rs",
                "the app path's Tier-2 and Tier-3 resolution completion",
            ),
        ];
        let callers: Vec<String> = production_sources()
            .into_iter()
            .filter(|(_, source)| PRIMITIVES.iter().any(|p| calls(source, p)))
            .map(|(rel, _)| rel)
            .collect();
        let mut allowed: Vec<String> = ALLOWED.iter().map(|(f, _)| f.to_string()).collect();
        allowed.sort();
        assert_eq!(callers, allowed, "a new caller moves main outside the lane");
    }

    fn production(rel: &str) -> String {
        use crate::test_support::source_scan::{engine_source, read_production_source};
        read_production_source(&engine_source(rel))
    }

    #[test]
    fn a_landing_member_refuses_apply_discard_and_set_aside() {
        use crate::engine::change_ops::apply_claim::{ApplyClaims, APPLY_IN_PROGRESS_MESSAGE};
        for (file, surface, expected_claim) in [
            (
                "engine/change_ops/apply.rs",
                "apply_change_with_attempt",
                "self.apply_claims.try_claim(change_id)",
            ),
            (
                "engine/change_ops/discard.rs",
                "discard_change",
                "self.apply_claims.try_claim_as(change_id,super::apply_claim::ApplyClaimKind::Discard)",
            ),
            (
                "engine/change_ops/discard.rs",
                "discard_change_quietly",
                "self.apply_claims.try_claim_as(change_id,super::apply_claim::ApplyClaimKind::Discard)",
            ),
            (
                "engine/change_ops/set_aside.rs",
                "set_aside_change",
                "self.apply_claims.try_claim_as(change_id,super::apply_claim::ApplyClaimKind::SetAside)",
            ),
        ] {
            let body: String = fn_body(&production(file), surface)
                .split_whitespace()
                .collect();
            let first_act = body
                .find("self.")
                .unwrap_or_else(|| panic!("{surface} does nothing"));
            assert!(
                body[first_act..].starts_with(expected_claim),
                "{surface} takes the claim before anything else"
            );
            assert!(
                body.contains("APPLY_IN_PROGRESS_MESSAGE"),
                "{surface} refuses with the claim's reason"
            );
        }
        assert!(!APPLY_IN_PROGRESS_MESSAGE.is_empty());
        let claims = std::sync::Arc::new(ApplyClaims::default());
        let member = Uuid::new_v4();
        let held_by_lane = claims
            .try_claim(member)
            .expect("the lane claims at batch start");
        assert!(
            claims.try_claim(member).is_none(),
            "every other surface is refused"
        );
        drop(held_by_lane);
        assert!(
            claims.try_claim(member).is_some(),
            "free once the batch lands or fails"
        );
    }

    #[test]
    fn every_apply_surface_queues_lucidos_source_before_any_tier() {
        use crate::test_support::source_scan::production_sources;
        const MAIN_MOVERS: &[&str] = &[
            "catchup_and_ff_to_main(",
            "ff_main_to_branch(",
            "ff_main_to_locked(",
            "ff_merge_to_main(",
        ];
        let routes: [(&str, &str, &str, &[&str]); 2] = [
            (
                "engine/change_ops/apply.rs",
                "apply_change_inner",
                ".queue_in_landing_lane(",
                &[
                    "begin_in_place_merge(",
                    "hold_thread_for_worktree_reset(",
                    "apply_change_tier3(",
                ],
            ),
            (
                "engine/agent_session/apply_now.rs",
                "apply_now_inner",
                ".apply_now_through_lane(",
                &["merge_via_cc_session("],
            ),
        ];
        for (file, surface, queue, tiers) in routes {
            let body = fn_body(&production(file), surface);
            let route = body.find("takes_landing_lane(").unwrap_or_else(|| {
                panic!("{surface} never asks whether the lane takes the change")
            });
            let queued = body
                .find(queue)
                .unwrap_or_else(|| panic!("{surface} never queues"));
            assert!(route < queued, "{surface} queues only behind the check");
            for tier in tiers {
                let at = body
                    .find(tier)
                    .unwrap_or_else(|| panic!("{surface} has no {tier}"));
                assert!(queued < at, "{surface} reaches {tier} before the lane");
            }
            for mover in MAIN_MOVERS {
                assert!(
                    !body[..route].contains(mover),
                    "{surface} moves main with {mover} before the lane check"
                );
            }
        }

        assert!(fn_body(
            &production("engine/agent_session/apply_now.rs"),
            "apply_pending_now"
        )
        .contains(".apply_change("));
        assert!(production("engine/apply_all_driver.rs").contains(".apply_change_for_batch("));
        assert!(fn_body(
            &production("engine/change_ops/apply.rs"),
            "apply_change_for_batch"
        )
        .contains(".apply_change_with_attempt("));

        let files = |matches: &dyn Fn(&str) -> bool| -> Vec<String> {
            production_sources()
                .into_iter()
                .filter(|(_, source)| matches(source))
                .map(|(rel, _)| rel)
                .collect()
        };
        let builds_change_queued = |source: &str| {
            source.lines().any(|line| {
                let code = line.split("//").next().unwrap_or("").trim_end();
                code.ends_with("ThreadEvent::ChangeQueued {")
            })
        };
        assert_eq!(
            files(&builds_change_queued),
            vec!["engine/landing_lane/driver.rs".to_string()],
            "only the lane announces a queued change"
        );
        assert_eq!(
            files(&|source| calls(source, "queue_in_landing_lane(")),
            vec![
                "engine/agent_session/apply_now.rs".to_string(),
                "engine/change_ops/apply.rs".to_string(),
                "engine/ports/landing.rs".to_string(),
                "service.rs".to_string(),
            ],
            "only the two routes above (and the LandingPort facade/impl forwarding them) reach the lane"
        );
    }

    #[test]
    fn every_arrival_gets_a_clean_pass() {
        let arrive = fn_body(&production("engine/landing_lane/driver.rs"), "arrive");
        assert!(
            arrive.contains("self.pass_answer("),
            "the arrival runs a pass"
        );
        assert!(
            !arrive.contains("self.lane.wait("),
            "no arrival waits before its pass"
        );
    }

    #[test]
    fn apply_all_opens_its_press_first_and_always_submits_it() {
        let driver = production("engine/apply_all_driver.rs");
        let seed = fn_body(&driver, "start_apply_all_batch");
        assert!(seed.contains("self.open_lane_press(batch_id)"));
        let run = fn_body(&driver, "run_apply_all");
        let seeded = run.find(".start_apply_all_batch(").expect("seeds");
        let first = run.find(".apply_batch_member(").expect("applies");
        assert!(seeded < first, "the press opens before its first member");
        let filtered = run
            .find(".drop_changes_already_applying(")
            .expect("filters out what the lane holds");
        assert!(filtered < seeded, "the filter runs before the batch seeds");

        let advance = fn_body(&driver, "advance_apply_all_batch");
        let submitted = advance
            .find("batch.is_submitted()")
            .expect("advance asks whether the press is in");
        let told = advance
            .find("self.submit_lane_press(batch_id)")
            .expect("advance tells the lane");
        assert!(submitted < told);

        let cancel = fn_body(&driver, "cancel_apply_all_batches");
        let left = cancel.find(".cancel_lane_members(").expect("cancel");
        let told = cancel
            .find("self.submit_lane_press(")
            .expect("cancel submits the press");
        assert!(
            left < told,
            "its members leave the lane before the queue passes"
        );
    }

    #[test]
    fn recovery_leaves_a_laned_member_to_the_lane() {
        let driver = production("engine/apply_all_driver.rs");
        let recover = fn_body(&driver, "recover_apply_all_batches");
        let asked = recover.find("lane_held_changes(").expect("asks the lane");
        let restored = recover
            .find("progress.restore_laned(")
            .expect("restores a laned member beside the queue");
        let owner = recover.find("self.recovered_owner(").expect("owners");
        let driven = recover.find("self.spawn_batch_member(").expect("drives");
        assert!(asked < restored && restored < owner && owner < driven);
    }

    #[test]
    fn a_queued_answer_tells_apply_all_whoever_queued_the_change() {
        let submit = fn_body(
            &production("engine/landing_lane/driver.rs"),
            "submit_to_landing_lane",
        );
        let queued = submit
            .find("ApplyStatus::Queued")
            .expect("the hand-off reads a Queued answer");
        let laned = submit
            .find("ApplyAllDriveMsg::Laned")
            .expect("the hand-off tells Apply All");
        assert!(queued < laned, "it tells Apply All only of a Queued answer");

        let member = fn_body(
            &production("engine/apply_all_driver.rs"),
            "apply_batch_member",
        );
        assert!(
            !member.contains("ApplyAllDriveMsg::Laned"),
            "the hand-off reports it, once"
        );
    }

    #[test]
    fn the_lane_branch_prefix_is_written_once() {
        use crate::test_support::source_scan::production_sources;
        let respelled: Vec<String> = production_sources()
            .into_iter()
            .filter(|(rel, source)| {
                rel != "engine/git_ops/branch_name.rs"
                    && (source.contains("\"lane/") || source.contains("refs/heads/lane/"))
            })
            .map(|(rel, _)| rel)
            .collect();
        assert!(respelled.is_empty(), "{respelled:?}");
    }

    #[test]
    fn a_failed_batch_unqueues_every_member_before_reading_its_status() {
        let driver = production("engine/landing_lane/driver.rs");
        let body = fn_body(&driver, "unqueue_failed_member");
        let unqueued = body
            .find("self.emit_unqueued(")
            .expect("every member leaves with ChangeUnqueued");
        let gate = body.find("is_pending").expect("a pending gate");
        assert!(unqueued < gate, "the unqueue comes before the pending gate");
        for later in ["notify_apply_all_outcome(", "spawn_settle_source("] {
            let at = body.find(later).unwrap_or_else(|| panic!("no {later}"));
            assert!(gate < at, "{later} waits on a pending row");
        }
        assert!(!body.contains(".ok()"), "a failed read skips no member");
        for caller in ["fail_batch", "restore"] {
            assert!(
                fn_body(&driver, caller).contains("self.unqueue_failed_member("),
                "{caller} unqueues through it"
            );
        }
    }

    #[test]
    fn a_waiting_member_held_elsewhere_is_tried_again_when_its_claim_goes() {
        let driver = production("engine/landing_lane/driver.rs");
        let claim_members = fn_body(&driver, "claim_members");
        assert!(claim_members.contains(".try_claim_for_lane(member.change_id)"));
        assert!(!claim_members.contains(".try_claim(member.change_id)"));
        assert!(fn_body(&driver, "start_landing_lane_driver").contains(".on_lane_wait_release("));
        assert!(fn_body(&driver, "handle").contains("LaneMsg::ClaimReleased"));
        assert!(
            fn_body(&driver, "handle")
                .split_once("LaneMsg::OriginAnswered =>")
                .and_then(|(_, arm)| arm.split_once("LaneMsg::Remove"))
                .is_some_and(|(arm, _)| {
                    arm.contains("self.retry_origin().await")
                        || arm.contains("Box::pin(self.retry_origin()).await")
                }),
            "the follow task's answer from origin retries a landing that waited for it"
        );
        let clocks = |source: &str| source.matches("tokio::time::").count();
        let arms = ["arm_hold_cap", "arm_model_retry"];
        assert_eq!(
            clocks(&driver),
            arms.map(|arm| clocks(&fn_body(&driver, arm)))
                .iter()
                .sum::<usize>(),
            "the lane waits on messages, never on a clock. Only the arrival hold's cap \
             (ADR 0694) and the retry of an unreachable model count time"
        );
    }

    #[test]
    fn recovery_redecides_the_work_past_a_queued_change() {
        let recovery = production("engine/agent_recovery/recovery.rs");
        let start = recovery
            .find("    async fn recover_orphaned_worktrees(")
            .expect("the recovery extension method");
        let body = fn_body(&recovery[start..], "recover_orphaned_worktrees");
        let gate = body
            .find("if !queued {")
            .expect("the withdraw waits on the queue");
        let withdraw = body.find("emit_change_withdrawn(").expect("a withdraw");
        let redecide = body.find("redecide_branch_work(").expect("a re-decide");
        assert!(gate < withdraw, "only the withdraw is gated on the queue");
        let gated = &body[gate..redecide];
        assert_eq!(
            gated.matches('{').count(),
            gated.matches('}').count(),
            "the re-decide sits outside the queue gate"
        );
    }

    #[test]
    fn restored_lane_verifies_exact_sha_hardening_before_running_waiting() {
        let driver = production("engine/landing_lane/driver.rs");
        let restore = fn_body(&driver, "restore");
        let check = restore
            .find("self.unqueue_uncertified_restored_waiting().await")
            .or_else(|| restore.find("Box::pin(self.unqueue_uncertified_restored_waiting()).await"))
            .expect("restore must verify restored waiting snapshots");
        let run = restore
            .find("self.run_waiting().await")
            .or_else(|| restore.find("Box::pin(self.run_waiting()).await"))
            .expect("restore runs waiting members");
        assert!(
            check < run,
            "restored uncertified snapshots must leave before run_waiting publishes them"
        );
    }
}
