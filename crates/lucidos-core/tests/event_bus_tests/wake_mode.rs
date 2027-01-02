use super::super::parent_callback::Delivery;
use super::*;
use crate::engine::thread_events::{
    AbortCause, ChildCompletionStatus, CodingAgent, HandoffCause, HandoffOpening, SessionStart,
};

async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

fn reply(text: &str) -> ThreadEvent {
    ThreadEvent::ResponseGenerated {
        text: text.into(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    }
}

async fn spawn_child(bus: &EventBus, parent_id: Uuid, wake_mode: WakeMode) -> Uuid {
    let child_id = Uuid::new_v4();
    bus.emit(BusEvent::Thread {
        thread_id: child_id,
        event: ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: Some(wake_mode),
            text: "child task".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: Some(parent_id),
            spawning_event_id: None,
            mode: ActorMode::Agent,
            model: None,
            reasoning_effort: None,
            origin: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    child_id
}

async fn count_on(pool: &PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE aggregate = 'thread' AND aggregate_id = $1 \
           AND event_type = $2",
    )
    .bind(thread_id.to_string())
    .bind(event_type)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn parent_row(pool: &PgPool, thread_id: Uuid) -> (String, String) {
    sqlx::query_as("SELECT status, archive_state FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn no_wake_files_everything_and_the_other_modes_decide_a_clean_finish() {
    use ChildCompletionStatus::*;
    for status in [Success, Failure, NoChanges, Canceled, Interrupted] {
        let clean = matches!(status, Success | NoChanges);
        for mode in WakeMode::ALL {
            for batch_still_working in [false, true] {
                for recorded in [None, Some(false), Some(true)] {
                    let files = match mode {
                        WakeMode::NoWake => true,
                        WakeMode::Wake => false,
                        WakeMode::WakeWhenAllDone => {
                            clean && recorded != Some(true) && batch_still_working
                        }
                    };
                    let expected = if files {
                        Delivery::File
                    } else {
                        Delivery::Wake
                    };
                    assert_eq!(
                        Delivery::for_report(status, Some(mode), recorded, batch_still_working),
                        expected,
                        "{status:?} {mode:?} batch={batch_still_working} recorded={recorded:?}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn a_no_wake_report_is_filed_without_a_decision() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::NoWake)).await;
    emit(&bus, parent_id, reply("Started a thread for it.")).await;
    let before = parent_row(&pool, parent_id).await;

    emit(&bus, child_id, reply("Here is the research.")).await;

    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 1);
    assert_eq!(count_on(&pool, parent_id, "ChildThreadCompleted").await, 0);
    assert_eq!(drain_callbacks(&mut callback_rx), 0, "no parent turn");
    assert_eq!(parent_row(&pool, parent_id).await, before);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn newest_filed_status(pool: &PgPool, parent_id: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT payload->>'status' FROM events \
          WHERE aggregate_id = $1 AND event_type = 'ChildReportFiled' \
          ORDER BY sequence DESC LIMIT 1",
    )
    .bind(parent_id.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_failed_no_wake_child_files_its_report() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::NoWake)).await;
    emit(&bus, parent_id, reply("Started a thread for it.")).await;
    let before = parent_row(&pool, parent_id).await;

    emit(
        &bus,
        child_id,
        ThreadEvent::ResponseFailed {
            error: "boom".into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        },
    )
    .await;

    assert_eq!(count_on(&pool, parent_id, "ChildThreadCompleted").await, 0);
    assert_eq!(newest_filed_status(&pool, parent_id).await, "failure");
    assert_eq!(drain_callbacks(&mut callback_rx), 0, "no parent turn");
    assert_eq!(parent_row(&pool, parent_id).await, before);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_engine_recorded_wake_still_files_under_no_wake() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::NoWake)).await;

    emit(
        &bus,
        child_id,
        ThreadEvent::ParentWakeRequested { decision: false },
    )
    .await;
    emit(&bus, child_id, reply("Stopped at the iteration cap.")).await;

    assert_eq!(count_on(&pool, parent_id, "ChildThreadCompleted").await, 0);
    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 1);
    assert_eq!(drain_callbacks(&mut callback_rx), 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_restart_cut_chain_member_does_not_start_its_handed_off_planner() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (planner, member) =
        spawn_parent_child_with_mode(&bus, EventChannel::CodingAgent, Some(WakeMode::NoWake)).await;
    emit_cc_session_started(&bus, planner).await;
    emit_cc_idled(&bus, planner, true, None).await;
    sqlx::query("UPDATE thread_summaries SET successor_thread_id = $2 WHERE thread_id = $1")
        .bind(planner)
        .bind(member)
        .execute(&pool)
        .await
        .unwrap();
    emit_cc_session_started(&bus, member).await;
    let before = parent_row(&pool, planner).await;
    assert_eq!(before.0, "idle");

    emit_cc_recovery_pair(&bus, member).await;

    assert_eq!(count_on(&pool, planner, "ChildThreadCompleted").await, 0);
    assert_eq!(
        count_on(&pool, planner, "ChildReportFiled").await,
        1,
        "the abort files once, and the recovery idle after it adds nothing"
    );
    assert_eq!(newest_filed_status(&pool, planner).await, "interrupted");
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        0,
        "no planner start request"
    );
    assert_eq!(parent_row(&pool, planner).await, before);
    drop(bus);

    let (rebooted, mut reboot_rx) = EventBus::new(pool.clone());
    assert_eq!(rebooted.refire_unprocessed_child_completions().await, 0);
    assert_eq!(drain_callbacks(&mut reboot_rx), 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_restart_cut_wake_child_still_wakes_its_parent() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, child_id) =
        spawn_parent_child_with_mode(&bus, EventChannel::CodingAgent, Some(WakeMode::Wake)).await;
    emit_cc_session_started(&bus, child_id).await;

    emit_cc_recovery_pair(&bus, child_id).await;

    assert_eq!(
        newest_completion_card(&pool, parent_id).await.0,
        "interrupted"
    );
    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 0);
    assert_eq!(drain_callbacks(&mut callback_rx), 1);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn emit_legacy_card(bus: &EventBus, parent_id: Uuid, child_id: Uuid) {
    emit(
        bus,
        parent_id,
        ThreadEvent::ChildThreadCompleted {
            never_started: false,
            child_terminal_event_id: None,
            child_thread_id: child_id,
            child_thread_title: Some("child task".into()),
            status: ChildCompletionStatus::Interrupted,
            summary: "cut".into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        },
    )
    .await;
}

#[tokio::test]
async fn the_boot_sweep_skips_a_legacy_no_wake_card() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (quiet_parent, no_wake_child) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::NoWake)).await;
    let (waking_parent, wake_child) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::Wake)).await;
    emit_legacy_card(&bus, quiet_parent, no_wake_child).await;
    emit_legacy_card(&bus, waking_parent, wake_child).await;
    drop(bus);

    for boot in 1..=2 {
        let (rebooted, mut rx) = EventBus::new(pool.clone());
        assert_eq!(
            rebooted.refire_unprocessed_child_completions().await,
            1,
            "boot {boot}"
        );
        let cb = rx.try_recv().expect("the wake child's card re-fires");
        assert_eq!(cb.parent_thread_id, waking_parent, "boot {boot}");
        assert_eq!(drain_callbacks(&mut rx), 0, "boot {boot}");
    }

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_last_child_of_a_batch_wakes_its_parent() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, first) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::WakeWhenAllDone))
            .await;
    let second = spawn_child(&bus, parent_id, WakeMode::WakeWhenAllDone).await;

    emit(&bus, first, reply("First half.")).await;
    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 1);
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        0,
        "a sibling still works"
    );

    emit(&bus, second, reply("Second half.")).await;
    assert_eq!(count_on(&pool, parent_id, "ChildThreadCompleted").await, 1);
    assert_eq!(drain_callbacks(&mut callback_rx), 1, "the last one wakes");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn batch_completion_distinguishes_next_input_from_unprompted_handoffs() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callbacks) = EventBus::new(pool.clone());
    for (starts, handoff_finishes_first) in [
        (SessionStart::OnNextInput, false),
        (SessionStart::OnNextInput, true),
        (SessionStart::AfterThisTurn, true),
    ] {
        let (parent, child) = spawn_parent_child_with_mode(
            &bus,
            EventChannel::CodingAgent,
            Some(WakeMode::WakeWhenAllDone),
        )
        .await;
        emit_cc_session_started(&bus, child).await;
        let sibling = spawn_child(&bus, parent, WakeMode::WakeWhenAllDone).await;
        if !handoff_finishes_first {
            emit(&bus, sibling, reply("Sibling done.")).await;
            assert_eq!(count_on(&pool, parent, "ChildReportFiled").await, 1);
        }
        emit(&bus, child, reply("Review done.")).await;
        emit(
            &bus,
            child,
            ThreadEvent::SessionHandedOff {
                plan_path: None,
                cause: Some(if starts == SessionStart::OnNextInput {
                    HandoffCause::ContextCeiling
                } else {
                    HandoffCause::User
                }),
                starts,
                crossing: None,
                opening: HandoffOpening::Brief,
                message: "Continue the review thread.".into(),
                checkpoint: None,
                progress: None,
                coding_agent: CodingAgent::ClaudeCode,
                coding_agent_model: None,
                reasoning_effort: None,
                request: None,
            },
        )
        .await;
        emit(
            &bus,
            child,
            ThreadEvent::CodingAgentIdled {
                has_changes: false,
                is_external_repo: false,
                requires_restart: false,
                cc_session_id: None,
                coding_agent: CodingAgent::ClaudeCode,
                reason: None,
                worktree_path: None,
                worktree_head_sha: None,
                bg_bash_pending: false,
                turn_end: None,
            },
        )
        .await;
        let next_input = starts == SessionStart::OnNextInput;
        if handoff_finishes_first {
            assert_eq!(
                count_on(&pool, parent, "ChildReportFiled").await,
                i64::from(next_input),
                "{starts:?}: only the next-input child files before its sibling finishes"
            );
            assert_eq!(drain_callbacks(&mut callbacks), 0);
            emit(&bus, sibling, reply("Sibling done.")).await;
        }
        assert_eq!(count_on(&pool, parent, "ChildReportFiled").await, 1);
        assert_eq!(
            count_on(&pool, parent, "ChildThreadCompleted").await,
            i64::from(next_input),
            "{starts:?}: the batch wakes only when no successor starts unprompted"
        );
        assert_eq!(drain_callbacks(&mut callbacks), usize::from(next_input));
    }

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn two_projected_batch_finishes_share_one_wake() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, first) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::WakeWhenAllDone))
            .await;
    let second = spawn_child(&bus, parent_id, WakeMode::WakeWhenAllDone).await;
    sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();

    emit(&bus, first, reply("First half.")).await;
    emit(&bus, second, reply("Second half.")).await;

    assert_eq!(count_on(&pool, parent_id, "ChildThreadCompleted").await, 1);
    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 1);
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        1,
        "only the last report wakes"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn only_working_batch_siblings_hold_the_batch() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, first) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::WakeWhenAllDone))
            .await;
    spawn_child(&bus, parent_id, WakeMode::Wake).await;
    spawn_child(&bus, parent_id, WakeMode::NoWake).await;

    emit(&bus, first, reply("Done.")).await;
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        1,
        "no batch sibling works"
    );

    let waiting = spawn_child(&bus, parent_id, WakeMode::WakeWhenAllDone).await;
    sqlx::query(
        "UPDATE thread_summaries SET status = 'idle', live_event_wait_count = 1 \
          WHERE thread_id = $1",
    )
    .bind(waiting)
    .execute(&pool)
    .await
    .unwrap();
    let third = spawn_child(&bus, parent_id, WakeMode::WakeWhenAllDone).await;
    emit(&bus, third, reply("Done too.")).await;
    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 1);
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        0,
        "a waiting sibling holds it"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_handed_off_sibling_holds_the_batch_until_its_successor_lands() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, first) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::WakeWhenAllDone))
            .await;
    let handed_off = spawn_child(&bus, parent_id, WakeMode::WakeWhenAllDone).await;
    let successor = Uuid::new_v4();
    sqlx::query(
        "UPDATE thread_summaries SET status = 'idle', successor_thread_id = $2 \
          WHERE thread_id = $1",
    )
    .bind(handed_off)
    .bind(successor)
    .execute(&pool)
    .await
    .unwrap();

    emit(&bus, first, reply("Done.")).await;
    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 1);
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        0,
        "the queued successor holds the batch"
    );

    let landed = spawn_child(&bus, parent_id, WakeMode::WakeWhenAllDone).await;
    sqlx::query("UPDATE thread_summaries SET successor_thread_id = $2 WHERE thread_id = $1")
        .bind(handed_off)
        .bind(landed)
        .execute(&pool)
        .await
        .unwrap();
    emit(&bus, landed, reply("Carried on and done.")).await;
    assert_eq!(drain_callbacks(&mut callback_rx), 1, "the successor wakes");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_card_less_abort_ending_a_batch_still_wakes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, first) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::WakeWhenAllDone))
            .await;
    let second = spawn_child(&bus, parent_id, WakeMode::WakeWhenAllDone).await;
    emit(&bus, first, reply("First half.")).await;
    assert_eq!(drain_callbacks(&mut callback_rx), 0);

    emit(
        &bus,
        second,
        ThreadEvent::ResponseAborted {
            text: String::new(),
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: AbortCause::SafetyNet,
        },
    )
    .await;

    let (status, summary) = newest_completion_card(&pool, parent_id).await;
    assert_eq!(status, "failure");
    assert!(summary.contains("wake-when-all-done"), "{summary}");
    assert_eq!(drain_callbacks(&mut callback_rx), 1);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn queued_batch_sibling_in_thread_queue_holds_batch_open() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent_id, first) =
        spawn_parent_child_with_mode(&bus, EventChannel::Chat, Some(WakeMode::WakeWhenAllDone))
            .await;

    // Sibling 2 is still queued in thread_queue (no thread_summaries row yet).
    let queued_sibling = Uuid::new_v4();
    let queue_entry = Uuid::new_v4();
    let request = serde_json::json!({
        "kind": "agent_chat",
        "thread_id": queued_sibling,
        "parent_thread_id": parent_id,
        "wake_mode": "wake-when-all-done",
    });
    sqlx::query(
        "INSERT INTO thread_queue (id, kind, thread_id, summary, request, status) \
         VALUES ($1, 'coding-agent', $2, 'Review (Codex)', $3, 'queued')",
    )
    .bind(queue_entry)
    .bind(queued_sibling)
    .bind(&request)
    .execute(&pool)
    .await
    .unwrap();

    // First child finishes while sibling 2 is still queued: must file, not wake.
    emit(&bus, first, reply("First review done.")).await;
    assert_eq!(count_on(&pool, parent_id, "ChildReportFiled").await, 1);
    assert_eq!(
        drain_callbacks(&mut callback_rx),
        0,
        "queued sibling in thread_queue must keep the batch open"
    );

    // Once sibling 2 starts (gets a thread_summaries row) and finishes, it wakes the parent.
    bus.emit(BusEvent::Thread {
        thread_id: queued_sibling,
        event: ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: Some(WakeMode::WakeWhenAllDone),
            text: "Review diff".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: Some(parent_id),
            spawning_event_id: None,
            mode: ActorMode::Agent,
            model: None,
            reasoning_effort: None,
            origin: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    emit(&bus, queued_sibling, reply("Second review done.")).await;
    assert_eq!(count_on(&pool, parent_id, "ChildThreadCompleted").await, 1);
    assert_eq!(drain_callbacks(&mut callback_rx), 1, "last sibling wakes");

    pool.close().await;
    teardown_test_db(&db_name).await;
}
