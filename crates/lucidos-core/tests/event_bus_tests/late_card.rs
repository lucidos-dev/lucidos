use super::*;
use crate::engine::thread_events::{AbortCause, CancelCause, CodingAgent, UnproposedReason};

async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

fn emit_in_background(
    bus: &EventBus,
    thread_id: Uuid,
    event: ThreadEvent,
) -> tokio::task::JoinHandle<()> {
    let bus = bus.clone();
    tokio::spawn(async move { emit(&bus, thread_id, event).await })
}

fn reply(text: &str) -> ThreadEvent {
    ThreadEvent::ResponseGenerated {
        text: text.into(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    }
}

fn failed(error: &str) -> ThreadEvent {
    ThreadEvent::ResponseFailed {
        error: error.into(),
        spend_cap: None,
        agent_exit: None,
        provider_error: None,
    }
}

fn user_stop() -> ThreadEvent {
    ThreadEvent::ResponseCanceled {
        text: String::new(),
        images: vec![],
        model: None,
        reasoning_effort: None,
        cause: CancelCause::UserStop,
    }
}

/// While held, a report for `parent_id` waits with its child's terminal
/// already committed.
async fn hold_reports_to(
    pool: &PgPool,
    parent_id: Uuid,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut held = pool.begin().await.unwrap();
    EventBus::lock_thread_append(&mut held, parent_id)
        .await
        .unwrap();
    held
}

async fn wait_for_event(pool: &PgPool, thread_id: Uuid, event_type: &str) {
    for _ in 0..200 {
        let committed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM events WHERE thread_id = $1 AND event_type = $2)",
        )
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap();
        if committed {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("{event_type} never committed on {thread_id}");
}

/// `(parent_callback_pending, is_stopped_child, parent_wake_requested)`.
async fn owed(pool: &PgPool, child_id: Uuid) -> (bool, bool, Option<bool>) {
    sqlx::query_as(
        "SELECT parent_callback_pending, is_stopped_child, parent_wake_requested \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(child_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn reports(pool: &PgPool, parent_id: Uuid, child_id: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT event_type, payload->>'status' FROM events \
         WHERE thread_id = $1 AND payload->>'child_thread_id' = $2 \
           AND event_type IN ('ChildThreadCompleted', 'ChildReportFiled') ORDER BY sequence",
    )
    .bind(parent_id)
    .bind(child_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

fn report(kind: &str, status: &str) -> (String, String) {
    (kind.into(), status.into())
}

async fn spawn_pair(
    bus: &EventBus,
    channel: EventChannel,
    wake_mode: Option<WakeMode>,
) -> (Uuid, Uuid) {
    let (parent_id, child_id) = spawn_parent_child_with_mode(bus, channel, wake_mode).await;
    if channel == EventChannel::CodingAgent {
        emit_cc_session_started(bus, child_id).await;
    }
    (parent_id, child_id)
}

async fn finish_cleanly(bus: &EventBus, child_id: Uuid, channel: EventChannel) {
    emit(bus, child_id, reply("the follow-up's answer")).await;
    if channel == EventChannel::CodingAgent {
        emit_cc_idle(bus, child_id, false, None).await;
    }
}

#[tokio::test]
async fn a_late_failure_card_leaves_the_follow_ups_report_owed() {
    for channel in [EventChannel::CodingAgent, EventChannel::Chat] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, mut callback_rx) = EventBus::new(pool.clone());
        let (parent_id, child_id) = spawn_pair(&bus, channel, None).await;

        let held = hold_reports_to(&pool, parent_id).await;
        let failure = emit_in_background(&bus, child_id, failed("the first run died"));
        wait_until_blocked_on_locks(&pool, 1).await;
        emit_thread_message(&bus, child_id, None, "try again").await;
        held.commit().await.unwrap();
        failure.await.unwrap();

        assert_eq!(
            reports(&pool, parent_id, child_id).await,
            [report("ChildThreadCompleted", "failure")]
        );
        assert!(
            owed(&pool, child_id).await.0,
            "{channel:?}: the old card must not settle the follow-up's turn"
        );
        assert_eq!(drain_callbacks(&mut callback_rx), 1);

        finish_cleanly(&bus, child_id, channel).await;
        assert_eq!(
            reports(&pool, parent_id, child_id).await.len(),
            2,
            "{channel:?}: the parent hears the follow-up's result"
        );
        assert_eq!(drain_callbacks(&mut callback_rx), 1);
        assert!(!owed(&pool, child_id).await.0, "and is owed nothing more");

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn a_late_filed_report_leaves_the_follow_ups_report_owed() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) =
        spawn_pair(&bus, EventChannel::CodingAgent, Some(WakeMode::NoWake)).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let failure = emit_in_background(&bus, child_id, failed("the first run died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    emit_thread_message(&bus, child_id, None, "try again").await;
    held.commit().await.unwrap();
    failure.await.unwrap();
    assert!(owed(&pool, child_id).await.0);

    finish_cleanly(&bus, child_id, EventChannel::CodingAgent).await;
    assert_eq!(
        reports(&pool, parent_id, child_id).await,
        [
            report("ChildReportFiled", "failure"),
            report("ChildReportFiled", "no_changes")
        ]
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_late_card_does_not_leave_the_batch_parent_asleep() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let batch = Some(WakeMode::WakeWhenAllDone);
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::CodingAgent, batch).await;
    let sibling = Uuid::new_v4();
    spawn_child_of(&bus, parent_id, sibling, EventChannel::Chat, batch).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let failure = emit_in_background(&bus, child_id, failed("the first run died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    emit_thread_message(&bus, child_id, None, "try again").await;
    held.commit().await.unwrap();
    failure.await.unwrap();
    assert_eq!(drain_callbacks(&mut callback_rx), 1, "a failure wakes");

    emit(&bus, sibling, reply("sibling done")).await;
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        0,
        "the retried child still holds the batch open"
    );
    finish_cleanly(&bus, child_id, EventChannel::CodingAgent).await;
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        1,
        "the last child of the batch wakes the parent"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_late_card_keeps_the_stop_of_the_newer_turn() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::CodingAgent, None).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let failure = emit_in_background(&bus, child_id, failed("the first run died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    emit_thread_message(&bus, child_id, None, "try again").await;
    let stop = emit_in_background(&bus, child_id, user_stop());
    wait_for_event(&pool, child_id, "ResponseCanceled").await;
    held.commit().await.unwrap();
    failure.await.unwrap();
    stop.await.unwrap();

    assert_eq!(
        owed(&pool, child_id).await,
        (true, true, None),
        "the child stays a stopped child that owes its next finished turn"
    );
    wait_for_event(&pool, parent_id, "ChildThreadStopped").await;
    assert_eq!(drain_callbacks(&mut callback_rx), 1, "only the failure");

    emit_thread_message(&bus, child_id, None, "carry on").await;
    finish_cleanly(&bus, child_id, EventChannel::CodingAgent).await;
    assert_eq!(reports(&pool, parent_id, child_id).await.len(), 2);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_late_card_keeps_the_wake_decision_of_the_newer_turn() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::Chat, None).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let failure = emit_in_background(&bus, child_id, failed("the first run died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    emit_thread_message(&bus, child_id, None, "try again").await;
    emit(&bus, child_id, ThreadEvent::ParentWakeNotRequested).await;
    held.commit().await.unwrap();
    failure.await.unwrap();
    assert_eq!(owed(&pool, child_id).await, (true, false, Some(false)));
    assert_eq!(drain_callbacks(&mut callback_rx), 1);

    finish_cleanly(&bus, child_id, EventChannel::Chat).await;
    assert_eq!(
        reports(&pool, parent_id, child_id).await,
        [
            report("ChildThreadCompleted", "failure"),
            report("ChildReportFiled", "success")
        ],
        "the newer turn asked not to wake the parent"
    );
    assert_eq!(drain_callbacks(&mut callback_rx), 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_late_report_spends_the_decision_it_was_made_for() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::Chat, None).await;
    let grandchild = Uuid::new_v4();
    spawn_child_of(&bus, child_id, grandchild, EventChannel::Chat, None).await;
    emit(&bus, child_id, ThreadEvent::ParentWakeNotRequested).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let clean = emit_in_background(&bus, child_id, reply("nothing to tell yet"));
    wait_until_blocked_on_locks(&pool, 1).await;
    let grandchild_card = emit_in_background(&bus, grandchild, reply("grandchild done"));
    wait_for_event(&pool, child_id, "ChildThreadCompleted").await;
    held.commit().await.unwrap();
    clean.await.unwrap();
    grandchild_card.await.unwrap();

    assert_eq!(
        owed(&pool, child_id).await,
        (true, false, None),
        "the woken turn owes a report and starts undecided"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_late_cardless_abort_leaves_the_follow_ups_report_owed() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::CodingAgent, None).await;
    let sibling = Uuid::new_v4();
    spawn_child_of(&bus, parent_id, sibling, EventChannel::Chat, None).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let sibling_card = emit_in_background(&bus, sibling, failed("sibling died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    let abort = emit_in_background(
        &bus,
        child_id,
        ThreadEvent::ResponseAborted {
            text: String::new(),
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: AbortCause::SafetyNet,
        },
    );
    wait_for_event(&pool, child_id, "ResponseAborted").await;
    emit_thread_message(&bus, child_id, None, "try again").await;
    held.commit().await.unwrap();
    sibling_card.await.unwrap();
    abort.await.unwrap();

    assert!(owed(&pool, child_id).await.0);
    finish_cleanly(&bus, child_id, EventChannel::CodingAgent).await;
    assert_eq!(reports(&pool, parent_id, child_id).await.len(), 1);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_withheld_failure_announced_late_leaves_the_follow_ups_report_owed() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::CodingAgent, None).await;

    bus.auto_resume_holds().hold(child_id, "API dropped".into());
    emit(&bus, child_id, failed("API dropped")).await;
    let withheld = bus.auto_resume_holds().release(child_id).unwrap();
    emit_thread_message(&bus, child_id, None, "try again").await;
    bus.announce_withheld_completion(child_id, withheld).await;

    assert!(owed(&pool, child_id).await.0);
    finish_cleanly(&bus, child_id, EventChannel::CodingAgent).await;
    assert_eq!(reports(&pool, parent_id, child_id).await.len(), 2);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_failed_runs_closing_events_do_not_spend_the_follow_ups_report() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::CodingAgent, None).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let failure = emit_in_background(&bus, child_id, failed("the first run died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    let follow_up = bus
        .emit(thread_message(child_id, None, "try again"))
        .await
        .unwrap()
        .unwrap()
        .event_id;
    held.commit().await.unwrap();
    failure.await.unwrap();

    emit_cc_idle(&bus, child_id, false, None).await;
    emit(
        &bus,
        child_id,
        ThreadEvent::SessionEnded {
            reason: SessionEndReason::Closed,
        },
    )
    .await;
    assert_eq!(
        reports(&pool, parent_id, child_id).await,
        [report("ChildThreadCompleted", "failure")],
        "closing the reported run is no second result"
    );
    assert!(owed(&pool, child_id).await.0);

    emit(
        &bus,
        child_id,
        ThreadEvent::CodingAgentInputRead {
            input_event_id: follow_up,
            started_turn: true,
            verbatim: false,
        },
    )
    .await;
    emit_cc_idle(&bus, child_id, false, None).await;
    assert_eq!(
        reports(&pool, parent_id, child_id).await.len(),
        2,
        "the follow-up reports even with an empty reply"
    );
    assert_eq!(drain_callbacks(&mut callback_rx), 2);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_follow_up_taken_back_before_the_late_card_owes_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::Chat, None).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let failure = emit_in_background(&bus, child_id, failed("the first run died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    let follow_up = send_follow_up(&bus, child_id, "never mind").await;
    let removal = emit_in_background(&bus, child_id, taken_back(follow_up));
    wait_for_event(&pool, child_id, "QueuedMessageRemoved").await;
    held.commit().await.unwrap();
    failure.await.unwrap();
    removal.await.unwrap();

    assert!(
        !owed(&pool, child_id).await.0,
        "no turn is left to report, so the marker must settle"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn send_follow_up(bus: &EventBus, child_id: Uuid, text: &str) -> Uuid {
    bus.emit(thread_message(child_id, None, text))
        .await
        .unwrap()
        .unwrap()
        .event_id
}

fn taken_back(removed_message_id: Uuid) -> ThreadEvent {
    ThreadEvent::QueuedMessageRemoved {
        removed_message_id,
        restore_to_compose: false,
        compose: None,
    }
}

#[tokio::test]
async fn a_follow_up_taken_back_after_the_late_card_releases_the_batch() {
    for channel in [EventChannel::Chat, EventChannel::CodingAgent] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, mut callback_rx) = EventBus::new(pool.clone());
        let batch = Some(WakeMode::WakeWhenAllDone);
        let (parent_id, child_id) = spawn_pair(&bus, channel, batch).await;
        let sibling = Uuid::new_v4();
        spawn_child_of(&bus, parent_id, sibling, EventChannel::Chat, batch).await;

        let held = hold_reports_to(&pool, parent_id).await;
        let failure = emit_in_background(&bus, child_id, failed("the first run died"));
        wait_until_blocked_on_locks(&pool, 1).await;
        let follow_up = send_follow_up(&bus, child_id, "never mind").await;
        held.commit().await.unwrap();
        failure.await.unwrap();
        assert!(owed(&pool, child_id).await.0, "the follow-up owes a report");

        emit(&bus, child_id, taken_back(follow_up)).await;
        if channel == EventChannel::CodingAgent {
            emit_cc_idle(&bus, child_id, false, None).await;
        }
        assert!(
            !owed(&pool, child_id).await.0,
            "{channel:?}: no turn is left to report, so the marker must settle"
        );
        assert_eq!(reports(&pool, parent_id, child_id).await.len(), 1);

        assert_eq!(drain_callbacks(&mut callback_rx), 1, "a failure wakes");
        emit(&bus, sibling, reply("sibling done")).await;
        assert_eq!(
            drain_callbacks(&mut callback_rx),
            1,
            "{channel:?}: nothing holds the batch open"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn taking_back_the_last_follow_up_wakes_a_parent_whose_batch_all_filed() {
    for channel in [EventChannel::Chat, EventChannel::CodingAgent] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, mut callback_rx) = EventBus::new(pool.clone());
        let batch = Some(WakeMode::WakeWhenAllDone);
        let (parent_id, child_id) = spawn_pair(&bus, channel, batch).await;
        let sibling = Uuid::new_v4();
        spawn_child_of(&bus, parent_id, sibling, EventChannel::Chat, batch).await;

        finish_cleanly(&bus, child_id, channel).await;
        let first = send_follow_up(&bus, child_id, "never mind").await;
        let second = send_follow_up(&bus, child_id, "nor this").await;
        emit(&bus, sibling, reply("sibling done")).await;
        assert_eq!(
            reports(&pool, parent_id, sibling).await,
            [report("ChildReportFiled", "success")]
        );

        emit(&bus, child_id, taken_back(first)).await;
        assert_eq!(drain_callbacks(&mut callback_rx), 0, "one is still queued");
        emit(&bus, child_id, taken_back(second)).await;
        if channel == EventChannel::CodingAgent {
            assert_eq!(drain_callbacks(&mut callback_rx), 0, "the process is open");
            emit_cc_idle(&bus, child_id, false, None).await;
        }
        assert_eq!(
            drain_callbacks(&mut callback_rx),
            1,
            "{channel:?}: the batch is done and the parent never heard"
        );
        assert_eq!(
            reports(&pool, parent_id, child_id).await,
            [
                report(
                    "ChildReportFiled",
                    if channel == EventChannel::Chat {
                        "success"
                    } else {
                        "no_changes"
                    }
                ),
                report("ChildThreadCompleted", "success"),
            ]
        );

        if channel == EventChannel::CodingAgent {
            emit_cc_idle(&bus, child_id, false, None).await;
        }
        assert_eq!(drain_callbacks(&mut callback_rx), 0, "one wake per batch");

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn a_message_the_parent_took_back_has_read_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let batch = Some(WakeMode::WakeWhenAllDone);
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::Chat, batch).await;
    let sibling = Uuid::new_v4();
    spawn_child_of(&bus, parent_id, sibling, EventChannel::Chat, batch).await;

    finish_cleanly(&bus, child_id, EventChannel::Chat).await;
    let follow_up = send_follow_up(&bus, child_id, "never mind").await;
    emit(&bus, sibling, reply("sibling done")).await;
    let question = send_follow_up(&bus, parent_id, "how is it going?").await;
    emit(&bus, parent_id, taken_back(question)).await;
    assert_eq!(drain_callbacks(&mut callback_rx), 0);

    emit(&bus, child_id, taken_back(follow_up)).await;
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        1,
        "no parent turn ran on the filed reports"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn taking_back_a_follow_up_leaves_a_parent_that_heard_its_batch_alone() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let batch = Some(WakeMode::WakeWhenAllDone);
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::Chat, batch).await;
    let sibling = Uuid::new_v4();
    spawn_child_of(&bus, parent_id, sibling, EventChannel::Chat, batch).await;

    emit(&bus, sibling, reply("sibling done")).await;
    finish_cleanly(&bus, child_id, EventChannel::Chat).await;
    assert_eq!(drain_callbacks(&mut callback_rx), 1, "the batch is done");

    let follow_up = send_follow_up(&bus, child_id, "never mind").await;
    emit(&bus, child_id, taken_back(follow_up)).await;
    assert_eq!(drain_callbacks(&mut callback_rx), 0);
    assert_eq!(reports(&pool, parent_id, child_id).await.len(), 1);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn taking_back_a_queued_message_keeps_the_running_turns_report_owed() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_pair(&bus, EventChannel::Chat, None).await;

    let queued = send_follow_up(&bus, child_id, "one more thing").await;
    emit(&bus, child_id, taken_back(queued)).await;
    assert!(
        owed(&pool, child_id).await.0,
        "the first run never reported"
    );
    emit(&bus, child_id, reply("the first answer")).await;

    send_follow_up(&bus, child_id, "try again").await;
    let queued = send_follow_up(&bus, child_id, "one more thing").await;
    emit(&bus, child_id, taken_back(queued)).await;
    assert!(
        owed(&pool, child_id).await.0,
        "the second run is unreported"
    );
    emit(&bus, child_id, reply("the second answer")).await;
    assert_eq!(reports(&pool, parent_id, child_id).await.len(), 2);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

/// An integrated child whose own reviewer is still at work.
async fn spawn_reviewed_slice(bus: &EventBus, pool: &PgPool) -> (Uuid, Uuid) {
    let (parent_id, child_id) =
        spawn_pair(bus, EventChannel::CodingAgent, Some(WakeMode::Wake)).await;
    sqlx::query("UPDATE thread_summaries SET coding_agent_integrated = TRUE WHERE thread_id = $1")
        .bind(child_id)
        .execute(pool)
        .await
        .unwrap();
    let reviewer = Uuid::new_v4();
    spawn_child_of(bus, child_id, reviewer, EventChannel::Chat, None).await;
    (parent_id, child_id)
}

async fn ask_the_parent_to_decide(bus: &EventBus, child_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id: child_id,
        event: ThreadEvent::ParentWakeRequested { decision: true },
        meta: EventMeta::with_actor(Some(MessageOrigin::Api {
            user_agent: None,
            mode: ActorMode::Agent,
            source_thread_id: Some(child_id),
            emitting_trigger_id: None,
        })),
    })
    .await
    .unwrap();
}

async fn end_undecided_turn(bus: &EventBus, child_id: Uuid) {
    emit(bus, child_id, reply("Which of the two?")).await;
    emit(
        bus,
        child_id,
        ThreadEvent::ProposalWithheld {
            head_sha: None,
            hook_refusal: None,
            branch_name: "claude-code/test".into(),
            files: vec!["README.md".into()],
            reason: UnproposedReason::HardeningMissing,
            agent_returns: false,
        },
    )
    .await;
    emit_cc_idled(bus, child_id, true, None).await;
}

#[tokio::test]
async fn a_late_card_keeps_an_integrated_childs_newer_decision_report() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_reviewed_slice(&bus, &pool).await;

    let held = hold_reports_to(&pool, parent_id).await;
    let failure = emit_in_background(&bus, child_id, failed("the first run died"));
    wait_until_blocked_on_locks(&pool, 1).await;
    emit_thread_message(&bus, child_id, None, "try again").await;
    ask_the_parent_to_decide(&bus, child_id).await;
    held.commit().await.unwrap();
    failure.await.unwrap();

    end_undecided_turn(&bus, child_id).await;
    assert_eq!(
        reports(&pool, parent_id, child_id).await,
        [
            report("ChildThreadCompleted", "failure"),
            report("ChildThreadCompleted", "success")
        ],
        "the decision outruns the reviewer still at work"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_message_taken_back_does_not_void_a_decision() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_reviewed_slice(&bus, &pool).await;

    ask_the_parent_to_decide(&bus, child_id).await;
    let queued = send_follow_up(&bus, child_id, "never mind").await;
    emit(&bus, child_id, taken_back(queued)).await;
    end_undecided_turn(&bus, child_id).await;
    assert_eq!(
        reports(&pool, parent_id, child_id).await,
        [report("ChildThreadCompleted", "success")],
        "the turn that decided is still the newest"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_forwarded_message_taken_back_does_not_void_a_decision() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) = spawn_reviewed_slice(&bus, &pool).await;

    ask_the_parent_to_decide(&bus, child_id).await;
    let queued = send_follow_up(&bus, child_id, "never mind").await;
    let forwarded = ThreadEvent::CodingAgentPromptSent {
        text: "never mind".into(),
        coding_agent: CodingAgent::ClaudeCode,
        origin: None,
        input_event_id: Some(queued),
    };
    emit(&bus, child_id, forwarded).await;
    emit(&bus, child_id, taken_back(queued)).await;
    end_undecided_turn(&bus, child_id).await;
    assert_eq!(
        reports(&pool, parent_id, child_id).await,
        [report("ChildThreadCompleted", "success")],
        "the prompt that forwarded the taken-back message starts no turn"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}
