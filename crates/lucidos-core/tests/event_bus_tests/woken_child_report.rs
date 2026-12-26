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

fn reply(text: &str) -> ThreadEvent {
    ThreadEvent::ResponseGenerated {
        text: text.into(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    }
}

fn withheld(reason: UnproposedReason) -> ThreadEvent {
    ThreadEvent::ProposalWithheld {
        head_sha: None,
        hook_refusal: None,
        branch_name: "claude-code/test".into(),
        files: vec!["README.md".into()],
        reason,
        agent_returns: false,
    }
}

fn idled(head: &str) -> ThreadEvent {
    ThreadEvent::CodingAgentIdled {
        has_changes: true,
        is_external_repo: false,
        requires_restart: false,
        cc_session_id: None,
        coding_agent: CodingAgent::ClaudeCode,
        reason: None,
        worktree_path: None,
        worktree_head_sha: Some(head.into()),
        bg_bash_pending: false,
        turn_end: None,
    }
}

async fn reports_on(pool: &PgPool, parent_id: Uuid) -> Vec<(String, serde_json::Value)> {
    sqlx::query_as(
        "SELECT event_type, payload FROM events WHERE aggregate = 'thread' \
           AND aggregate_id = $1 AND event_type IN ('ChildThreadCompleted', 'ChildReportFiled') \
         ORDER BY sequence",
    )
    .bind(parent_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

fn wakes_of(rx: &mut tokio::sync::mpsc::UnboundedReceiver<ParentCallback>, parent: Uuid) -> usize {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|callback| callback.parent_thread_id == parent)
        .count()
}

async fn read_report(bus: &EventBus, thread_id: Uuid, callback: ParentCallback) {
    assert_eq!(callback.parent_thread_id, thread_id);
    emit(
        bus,
        thread_id,
        ThreadEvent::CodingAgentInputRead {
            input_event_id: callback.child_completed_event_id,
            started_turn: true,
            verbatim: false,
        },
    )
    .await;
}

/// The turn a sub-thread's card starts writes no start event of its own. Its
/// clean finish still owes the parent a report, filed or waking per mode.
#[tokio::test]
async fn an_integrated_child_woken_by_its_own_child_reports_its_clean_finish() {
    for (mode, wakes) in [
        (WakeMode::Wake, true),
        (WakeMode::WakeWhenAllDone, true),
        (WakeMode::NoWake, false),
    ] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, mut callback_rx) = EventBus::new(pool.clone());
        let parent_id = crate::test_support::seed_coding_thread(&bus, None).await;
        let child_id = Uuid::new_v4();
        spawn_child_of(
            &bus,
            parent_id,
            child_id,
            EventChannel::CodingAgent,
            Some(mode),
        )
        .await;
        emit_cc_session_started(&bus, child_id).await;
        sqlx::query(
            "UPDATE thread_summaries SET coding_agent_integrated = TRUE WHERE thread_id = $1",
        )
        .bind(child_id)
        .execute(&pool)
        .await
        .unwrap();

        emit(&bus, child_id, reply("Hardening is underway.")).await;
        emit(&bus, child_id, withheld(UnproposedReason::HardeningMissing)).await;
        emit(&bus, child_id, idled("unhardened-head")).await;
        assert_eq!(
            wakes_of(&mut callback_rx, parent_id),
            1,
            "{mode:?}: the hold"
        );

        let reviewer_id = Uuid::new_v4();
        spawn_child_of(&bus, child_id, reviewer_id, EventChannel::Chat, None).await;
        emit(&bus, reviewer_id, reply("Review verdict: no findings.")).await;
        read_report(&bus, child_id, callback_rx.try_recv().unwrap()).await;
        sqlx::query(
            "INSERT INTO hardened_branches (repo_root, branch_name, head_sha) \
             VALUES ('/fixture', 'claude-code/test', 'hardened-head')",
        )
        .execute(&pool)
        .await
        .unwrap();
        emit(&bus, child_id, reply("Hardened and ready to merge.")).await;
        emit(
            &bus,
            child_id,
            withheld(UnproposedReason::IntegratedIntoParent),
        )
        .await;
        emit(&bus, child_id, idled("hardened-head")).await;

        let reports = reports_on(&pool, parent_id).await;
        assert_eq!(reports.len(), 2, "{mode:?}: one hold, one clean report");
        assert_eq!(reports[0].0, "ChildThreadCompleted", "{mode:?}");
        assert_eq!(reports[0].1["status"], "failure", "{mode:?}");
        let (kind, clean) = &reports[1];
        let expected_kind = if wakes {
            "ChildThreadCompleted"
        } else {
            "ChildReportFiled"
        };
        assert_eq!(kind, expected_kind, "{mode:?}");
        assert_eq!(clean["status"], "success", "{mode:?}");
        assert_eq!(
            clean["integrated_branch"]["branch_name"], "claude-code/test",
            "{mode:?}"
        );
        assert_eq!(
            clean["integrated_branch"]["head_sha"], "hardened-head",
            "{mode:?}"
        );
        assert_eq!(
            wakes_of(&mut callback_rx, parent_id),
            usize::from(wakes),
            "{mode:?}: the clean report"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn integrated_wait_keeps_the_outer_batch_open() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let parent = crate::test_support::seed_coding_thread(&bus, None).await;
    let slice = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let reviewer = Uuid::new_v4();
    for (owner, child, channel, mode) in [
        (
            parent,
            slice,
            EventChannel::CODING_AGENT,
            WakeMode::WakeWhenAllDone,
        ),
        (
            parent,
            sibling,
            EventChannel::Chat,
            WakeMode::WakeWhenAllDone,
        ),
        (
            slice,
            reviewer,
            EventChannel::Chat,
            WakeMode::WakeWhenAllDone,
        ),
    ] {
        spawn_child_of(&bus, owner, child, channel, Some(mode)).await;
    }
    emit_cc_session_started(&bus, slice).await;
    sqlx::query("UPDATE thread_summaries SET coding_agent_integrated = TRUE WHERE thread_id = $1")
        .bind(slice)
        .execute(&pool)
        .await
        .unwrap();
    emit(&bus, slice, reply("The review panel will wake me.")).await;
    emit(&bus, slice, withheld(UnproposedReason::HardeningMissing)).await;
    emit(&bus, slice, idled("unchecked")).await;
    assert!(
        reports_on(&pool, parent).await.is_empty(),
        "yield is not a failure"
    );

    emit(&bus, sibling, reply("Sibling is finished.")).await;
    let reports = reports_on(&pool, parent).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].0, "ChildReportFiled",
        "the nested wait keeps the batch open"
    );
    assert_eq!(wakes_of(&mut callback_rx, parent), 0);

    emit(&bus, reviewer, reply("Review complete.")).await;
    read_report(&bus, slice, callback_rx.try_recv().unwrap()).await;
    assert_eq!(reports_on(&pool, parent).await.len(), 1);

    emit(&bus, slice, reply("The required check failed.")).await;
    emit(&bus, slice, withheld(UnproposedReason::HardeningMissing)).await;
    emit(&bus, slice, idled("unchecked")).await;
    let reports = reports_on(&pool, parent).await;
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1].1["status"], "failure");
    assert_eq!(wakes_of(&mut callback_rx, parent), 1);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn waiting_batch(bus: &EventBus) -> (Uuid, Uuid, Uuid, Uuid) {
    let parent = crate::test_support::seed_coding_thread(bus, None).await;
    let (slice, sibling, reviewer) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (owner, child, channel, mode) in [
        (
            parent,
            slice,
            EventChannel::CODING_AGENT,
            Some(WakeMode::WakeWhenAllDone),
        ),
        (
            parent,
            sibling,
            EventChannel::Chat,
            Some(WakeMode::WakeWhenAllDone),
        ),
        (slice, reviewer, EventChannel::Chat, None),
    ] {
        spawn_child_of(bus, owner, child, channel, mode).await;
    }
    emit_cc_session_started(bus, slice).await;
    sqlx::query("UPDATE thread_summaries SET coding_agent_integrated = TRUE WHERE thread_id = $1")
        .bind(slice)
        .execute(bus.pool())
        .await
        .unwrap();
    (parent, slice, sibling, reviewer)
}

#[tokio::test]
async fn a_projected_terminal_without_its_report_still_owes_a_wake() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
    crate::test_support::refuse_event_type(&pool, "ChildThreadCompleted").await;
    emit(
        &bus,
        reviewer,
        reply("The terminal commits but the card cannot."),
    )
    .await;
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&pool)
        .await
        .unwrap();
    assert!(reports_on(&pool, slice).await.is_empty());
    let awaited: i32 = sqlx::query_scalar(
        "SELECT awaited_children_count FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(slice)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        awaited, 0,
        "the terminal already removed the reviewer from the count"
    );

    emit(&bus, slice, reply("About to yield.")).await;
    emit(&bus, slice, withheld(UnproposedReason::HardeningMissing)).await;
    emit(&bus, slice, idled("unchecked")).await;
    assert!(reports_on(&pool, parent).await.is_empty());
    emit(&bus, sibling, reply("Sibling finished.")).await;
    assert_eq!(reports_on(&pool, parent).await[0].0, "ChildReportFiled");
    drop(bus);

    let (rebooted, mut callback_rx) = EventBus::new(pool.clone());
    rebooted.refire_unprocessed_child_completions().await;
    assert_eq!(reports_on(&pool, slice).await[0].0, "ChildThreadCompleted");
    read_report(&rebooted, slice, callback_rx.try_recv().unwrap()).await;
    emit(&rebooted, slice, reply("Checks failed for real.")).await;
    emit(
        &rebooted,
        slice,
        withheld(UnproposedReason::HardeningMissing),
    )
    .await;
    emit(&rebooted, slice, idled("unchecked")).await;
    assert_eq!(reports_on(&pool, parent).await.len(), 2);
    assert_eq!(wakes_of(&mut callback_rx, parent), 1);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

/// An idle child with a pending callback holds its batch open, so the boot
/// sweep must report it under an ordinary parent too.
#[tokio::test]
async fn an_ordinary_report_lost_to_a_restart_is_filed_on_boot_and_the_batch_still_wakes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let parent = crate::test_support::seed_coding_thread(&bus, None).await;
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    for child in [first, second] {
        spawn_child_of(
            &bus,
            parent,
            child,
            EventChannel::Chat,
            Some(WakeMode::WakeWhenAllDone),
        )
        .await;
    }
    crate::test_support::refuse_event_type(&pool, "ChildReportFiled").await;
    emit(
        &bus,
        first,
        reply("The terminal commits but the report cannot."),
    )
    .await;
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&pool)
        .await
        .unwrap();
    assert!(reports_on(&pool, parent).await.is_empty());
    drop(bus);

    let (rebooted, mut callback_rx) = EventBus::new(pool.clone());
    rebooted.refire_unprocessed_child_completions().await;
    let reports = reports_on(&pool, parent).await;
    assert_eq!(reports.len(), 1, "the boot sweep files the lost report");
    assert_eq!(reports[0].0, "ChildReportFiled");
    emit(&rebooted, second, reply("Second finished.")).await;
    assert_eq!(reports_on(&pool, parent).await.len(), 2);
    assert_eq!(wakes_of(&mut callback_rx, parent), 1);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_persisted_but_unread_wake_blocks_the_integrated_idle_and_replays_on_boot() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
    bus.hold_parent_wakes();
    emit(
        &bus,
        reviewer,
        reply("Finished while the slice was ending its turn."),
    )
    .await;
    assert_eq!(reports_on(&pool, slice).await[0].0, "ChildThreadCompleted");

    emit(&bus, slice, reply("About to yield.")).await;
    emit(&bus, slice, withheld(UnproposedReason::HardeningMissing)).await;
    emit(&bus, slice, idled("unchecked")).await;
    emit(&bus, sibling, reply("Sibling finished.")).await;
    let reports = reports_on(&pool, parent).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, "ChildReportFiled");
    drop(bus);

    let (rebooted, mut callback_rx) = EventBus::new(pool.clone());
    assert_eq!(rebooted.refire_unprocessed_child_completions().await, 1);
    read_report(&rebooted, slice, callback_rx.try_recv().unwrap()).await;
    emit(&rebooted, slice, reply("Checks failed for real.")).await;
    emit(
        &rebooted,
        slice,
        withheld(UnproposedReason::HardeningMissing),
    )
    .await;
    emit(&rebooted, slice, idled("unchecked")).await;
    assert_eq!(reports_on(&pool, parent).await.len(), 2);
    assert_eq!(wakes_of(&mut callback_rx, parent), 1);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_descendant_that_will_not_wake_releases_the_integrated_batch_report() {
    for ending in ["file", "stop", "detach", "abort", "boot"] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, mut callback_rx) = EventBus::new(pool.clone());
        let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
        emit(&bus, slice, reply("The reviewer has the next step.")).await;
        emit(
            &bus,
            slice,
            withheld(UnproposedReason::IntegratedIntoParent),
        )
        .await;
        sqlx::query(
            "INSERT INTO hardened_branches (repo_root, branch_name, head_sha) \
             VALUES ('/fixture', 'claude-code/test', 'checked')",
        )
        .execute(&pool)
        .await
        .unwrap();
        emit(&bus, slice, idled("checked")).await;
        assert!(reports_on(&pool, parent).await.is_empty(), "{ending}");

        match ending {
            "file" => {
                emit(&bus, reviewer, ThreadEvent::ParentWakeNotRequested).await;
                emit(&bus, reviewer, reply("Nothing that requires a turn.")).await;
            }
            "stop" => {
                emit_response_canceled_with_cause(&bus, reviewer, CancelCause::UserStop).await;
            }
            "detach" => {
                emit(
                    &bus,
                    slice,
                    ThreadEvent::ChildThreadDetached {
                        child_thread_id: reviewer,
                        child_thread_title: None,
                    },
                )
                .await;
            }
            "abort" => {
                crate::engine::thread_events::emit_response_aborted(
                    &bus,
                    reviewer,
                    AbortCause::SafetyNet,
                    String::new(),
                    vec![],
                    None,
                    None,
                    EventMeta::NONE,
                    "[Test] Review aborted",
                )
                .await;
            }
            "boot" => {
                // The detached projection committed, but the ancestor pass
                // that normally follows it did not run before shutdown.
                sqlx::query(
                    "UPDATE thread_summaries SET parent_thread_id = NULL WHERE thread_id = $1",
                )
                .bind(reviewer)
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query(
                    "UPDATE thread_summaries SET awaited_children_count = 0 WHERE thread_id = $1",
                )
                .bind(slice)
                .execute(&pool)
                .await
                .unwrap();
                bus.refire_unprocessed_child_completions().await;
            }
            _ => unreachable!(),
        }
        let reports = reports_on(&pool, parent).await;
        assert_eq!(reports.len(), 1, "{ending}");
        assert_eq!(reports[0].0, "ChildReportFiled", "{ending}");
        assert_eq!(
            reports[0].1["integrated_branch"]["head_sha"], "checked",
            "{ending}"
        );
        assert_eq!(wakes_of(&mut callback_rx, parent), 0, "{ending}");
        emit(&bus, sibling, reply("Sibling finished.")).await;
        assert_eq!(reports_on(&pool, parent).await.len(), 2, "{ending}");
        assert_eq!(wakes_of(&mut callback_rx, parent), 1, "{ending}");
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

/// The reviewer already reported, so it owes no card of its own. Its child
/// still held the slice's report back, and settling must climb past it.
#[tokio::test]
async fn a_quiet_grandchild_releases_the_integrated_report_past_a_reported_child() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, mut callback_rx) = EventBus::new(pool.clone());
    let (parent, slice, _sibling, reviewer) = waiting_batch(&bus).await;
    let grandchild = Uuid::new_v4();
    spawn_child_of(&bus, reviewer, grandchild, EventChannel::Chat, None).await;
    sqlx::query(
        "INSERT INTO hardened_branches (repo_root, branch_name, head_sha) \
         VALUES ('/fixture', 'claude-code/test', 'checked')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let yield_checked = |text: &'static str| {
        let bus = &bus;
        async move {
            emit(bus, slice, reply(text)).await;
            emit(bus, slice, withheld(UnproposedReason::IntegratedIntoParent)).await;
            emit(bus, slice, idled("checked")).await;
        }
    };
    yield_checked("The reviewer has the next step.").await;
    emit(&bus, reviewer, reply("A grandchild has the rest.")).await;
    let card = std::iter::from_fn(|| callback_rx.try_recv().ok())
        .find(|callback| callback.parent_thread_id == slice)
        .expect("the reviewer's report wakes the slice");
    read_report(&bus, slice, card).await;
    yield_checked("The grandchild has the next step.").await;
    assert!(
        reports_on(&pool, parent).await.is_empty(),
        "the running grandchild holds the slice's report back"
    );

    emit(&bus, grandchild, ThreadEvent::ParentWakeNotRequested).await;
    emit(&bus, grandchild, reply("Nothing that requires a turn.")).await;
    let reports = reports_on(&pool, parent).await;
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].0, "ChildReportFiled");
    assert_eq!(reports[0].1["integrated_branch"]["head_sha"], "checked");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn emit_fact(
    bus: &EventBus,
    thread_id: Uuid,
    kind: &str,
    payload: serde_json::Value,
) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::from_stored(kind, payload).unwrap(),
        meta: EventMeta::NONE,
    })
    .await
    .unwrap()
    .unwrap()
    .event_id
}

#[tokio::test]
async fn integration_awaits_the_equivalent_event_wait_input_not_a_second_card_read() {
    for match_terminal in [false, true] {
        let (pool, db) = setup_test_db().await;
        let (bus, mut rx) = EventBus::new(pool.clone());
        let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
        let terminal = emit_fact(
            &bus,
            reviewer,
            "ResponseGenerated",
            serde_json::json!({"text": "Review done", "images": []}),
        )
        .await;
        let card = rx.try_recv().unwrap();
        let delivered = emit_fact(&bus, slice, "EventWaitDelivered", serde_json::json!({
            "wait_id": Uuid::new_v4(),
            "event_id": if match_terminal { terminal } else { card.child_completed_event_id },
            "event_type": if match_terminal { "ResponseGenerated" } else { "ChildThreadCompleted" },
            "payload": {}, "matched_index": 0
        })).await;
        let anchor = emit_fact(
            &bus,
            slice,
            "PromptInjected",
            serde_json::json!({
                "text": "Review done", "mode": "agent", "delivered_event_id": delivered
            }),
        )
        .await;
        emit(&bus, slice, reply("About to read the review.")).await;
        emit(&bus, slice, idled("unchecked")).await;
        emit(&bus, sibling, reply("Another slice finished.")).await;
        assert_eq!(reports_on(&pool, parent).await.len(), 1);
        assert_eq!(reports_on(&pool, parent).await[0].0, "ChildReportFiled");
        emit(
            &bus,
            slice,
            ThreadEvent::CodingAgentInputRead {
                input_event_id: anchor,
                started_turn: true,
                verbatim: false,
            },
        )
        .await;
        emit(&bus, slice, reply("The event wait delivered the review.")).await;
        emit(&bus, slice, withheld(UnproposedReason::HardeningMissing)).await;
        emit(&bus, slice, idled("unchecked")).await;
        assert_eq!(
            reports_on(&pool, parent).await.len(),
            2,
            "terminal={match_terminal}"
        );
        assert_eq!(wakes_of(&mut rx, parent), 1);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

#[tokio::test]
async fn integration_decision_reports_before_descendants_finish_only_for_the_owning_agent() {
    for (mode, explicit, own_actor, wakes) in [
        (WakeMode::WakeWhenAllDone, true, true, true),
        (WakeMode::Wake, true, true, true),
        (WakeMode::WakeWhenAllDone, false, true, false),
        (WakeMode::WakeWhenAllDone, true, false, false),
        (WakeMode::NoWake, true, true, false),
    ] {
        let (pool, db) = setup_test_db().await;
        let (bus, mut rx) = EventBus::new(pool.clone());
        let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
        sqlx::query("UPDATE thread_summaries SET wake_mode = $2 WHERE thread_id = $1")
            .bind(slice)
            .bind(mode.as_str())
            .execute(&pool)
            .await
            .unwrap();
        let actor = if own_actor { slice } else { parent };
        bus.emit(BusEvent::Thread {
            thread_id: slice,
            event: ThreadEvent::from_stored(
                "ParentWakeRequested",
                serde_json::json!({"decision": explicit}),
            )
            .unwrap(),
            meta: EventMeta::with_actor(Some(crate::engine::thread_events::agent_thread_actor(
                actor,
            ))),
        })
        .await
        .unwrap();
        emit(
            &bus,
            slice,
            reply("Choose between the two plans before I continue."),
        )
        .await;
        emit(&bus, slice, withheld(UnproposedReason::HardeningMissing)).await;
        emit(&bus, slice, idled("unchecked")).await;
        let initial = reports_on(&pool, parent).await;
        assert_eq!(
            initial.len(),
            usize::from(wakes),
            "{mode:?}, {explicit}, {own_actor}"
        );
        if wakes {
            assert_eq!(initial[0].1["status"], "success");
            assert!(initial[0].1["integrated_branch"].is_null());
            assert_eq!(wakes_of(&mut rx, parent), 1);
            emit(&bus, reviewer, reply("The check finished.")).await;
            read_report(&bus, slice, rx.try_recv().unwrap()).await;
            emit(&bus, sibling, reply("The other slice finished.")).await;
            let same_batch = mode == WakeMode::WakeWhenAllDone;
            assert_eq!(
                reports_on(&pool, parent).await[1].0,
                if same_batch {
                    "ChildReportFiled"
                } else {
                    "ChildThreadCompleted"
                },
                "{mode:?}: only a sibling in the same batch holds the final wake"
            );
            assert_eq!(wakes_of(&mut rx, parent), usize::from(!same_batch));
            emit(
                &bus,
                slice,
                reply("The check did not recover a ready commit."),
            )
            .await;
            emit(&bus, slice, withheld(UnproposedReason::HardeningMissing)).await;
            emit(&bus, slice, idled("unchecked")).await;
            let reports = reports_on(&pool, parent).await;
            assert_eq!(reports.len(), 3);
            assert_eq!(reports[2].1["status"], "failure");
            assert_eq!(wakes_of(&mut rx, parent), 1);
        }
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

#[tokio::test]
async fn integration_hand_up_checks_the_idle_snapshot_across_automatic_wakes() {
    for (new_instruction, idle_head, expected_sha) in [
        (false, "checked", Some("checked")),
        (true, "checked", None),
        (false, "auto-committed", None),
    ] {
        let (pool, db) = setup_test_db().await;
        let (bus, mut rx) = EventBus::new(pool.clone());
        let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
        let attempt = emit_fact(
            &bus,
            slice,
            "IntegrationCheckStarted",
            serde_json::json!({"branch_name":"claude-code/test"}),
        )
        .await;
        emit(&bus, slice, reply("Waiting for the check.")).await;
        emit(&bus, slice, idled("checked")).await;
        assert!(reports_on(&pool, parent).await.is_empty());

        emit(&bus, reviewer, reply("Check passed.")).await;
        read_report(&bus, slice, rx.try_recv().unwrap()).await;
        if new_instruction {
            emit(
                &bus,
                slice,
                ThreadEvent::CodingAgentUserMessageSent {
                    text: "Change the slice first.".into(),
                    coding_agent: CodingAgent::ClaudeCode,
                },
            )
            .await;
        }
        emit_fact(
            &bus,
            slice,
            "IntegrationReadyRecorded",
            serde_json::json!({"attempt_id": attempt, "head_sha": "checked"}),
        )
        .await;
        emit(&bus, sibling, reply("Sibling finished.")).await;
        emit(&bus, slice, reply("Checked the slice.")).await;
        emit_fact(
            &bus,
            slice,
            "ProposalWithheld",
            serde_json::json!({
                "branch_name": "claude-code/test", "files": ["README.md"],
                "reason": "integrated_into_parent", "agent_returns": false, "head_sha": "checked"
            }),
        )
        .await;
        emit(&bus, slice, idled(idle_head)).await;
        let reports = reports_on(&pool, parent).await;
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[1].0, "ChildThreadCompleted");
        assert_eq!(
            reports[1].1["integrated_branch"]["head_sha"].as_str(),
            expected_sha
        );
        assert_eq!(wakes_of(&mut rx, parent), 1);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

#[tokio::test]
async fn integration_wait_release_checks_the_original_idle_head() {
    for (released_head, expected) in [("checked", Some("checked")), ("moved", None)] {
        let (pool, db) = setup_test_db().await;
        let (bus, mut rx) = EventBus::new(pool.clone());
        let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
        emit(&bus, reviewer, ThreadEvent::ParentWakeNotRequested).await;
        emit(&bus, reviewer, reply("No extra review needed.")).await;
        let attempt = emit_fact(
            &bus,
            slice,
            "IntegrationCheckStarted",
            serde_json::json!({"branch_name": "claude-code/test"}),
        )
        .await;
        emit_fact(
            &bus,
            slice,
            "IntegrationReadyRecorded",
            serde_json::json!({"attempt_id": attempt, "head_sha": "checked"}),
        )
        .await;
        let wait_id = Uuid::new_v4();
        emit(
            &bus,
            slice,
            crate::test_support::event_wait_started(wait_id),
        )
        .await;
        emit(
            &bus,
            slice,
            reply("The checks passed. Waiting for confirmation."),
        )
        .await;
        emit(&bus, slice, idled("checked")).await;
        emit(&bus, sibling, reply("Sibling finished.")).await;
        assert_eq!(reports_on(&pool, parent).await[0].0, "ChildReportFiled");
        emit_fact(
            &bus,
            slice,
            "EventWaitCanceled",
            serde_json::json!({"wait_id": wait_id, "cause": "agent_stand_down"}),
        )
        .await;
        assert!(bus.held_card_awaits_proposal(slice).await);
        emit_fact(&bus, slice, "ProposalWithheld", serde_json::json!({
            "branch_name": "claude-code/test", "files": ["README.md"],
            "reason": "integrated_into_parent", "agent_returns": false, "head_sha": released_head
        })).await;
        bus.send_held_card_after_proposal(slice).await;
        let reports = reports_on(&pool, parent).await;
        assert_eq!(reports.len(), 2);
        assert_eq!(
            reports[1].1["integrated_branch"]["head_sha"].as_str(),
            expected
        );
        assert_eq!(wakes_of(&mut rx, parent), 1);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

/// The slice hands up a checked commit, so its report is clean and the batch
/// rule alone decides the wake. An unchecked hand-up reports a failure, and a
/// failure wakes the parent whatever the batch state.
#[tokio::test]
async fn last_descendant_settlement_and_sibling_finish_race_to_one_batch_wake() {
    for order in ["slice first", "sibling first", "concurrent"] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, mut callback_rx) = EventBus::new(pool.clone());
        let (parent, slice, sibling, reviewer) = waiting_batch(&bus).await;
        sqlx::query(
            "INSERT INTO hardened_branches (repo_root, branch_name, head_sha) \
             VALUES ('/fixture', 'claude-code/test', 'checked')",
        )
        .execute(&pool)
        .await
        .unwrap();
        emit(&bus, slice, reply("Waiting on the reviewer.")).await;
        emit(
            &bus,
            slice,
            withheld(UnproposedReason::IntegratedIntoParent),
        )
        .await;
        emit(&bus, slice, idled("checked")).await;
        emit(&bus, reviewer, ThreadEvent::ParentWakeNotRequested).await;

        let reviewer_finishes = emit(&bus, reviewer, reply("Reviewer finished."));
        let sibling_finishes = emit(&bus, sibling, reply("Sibling finished."));
        match order {
            "slice first" => {
                reviewer_finishes.await;
                sibling_finishes.await;
            }
            "sibling first" => {
                sibling_finishes.await;
                reviewer_finishes.await;
            }
            _ => {
                tokio::join!(reviewer_finishes, sibling_finishes);
            }
        }
        let reports = reports_on(&pool, parent).await;
        assert_eq!(
            reports
                .iter()
                .map(|(kind, _)| kind.as_str())
                .collect::<Vec<_>>(),
            ["ChildReportFiled", "ChildThreadCompleted"],
            "{order}"
        );
        assert_eq!(wakes_of(&mut callback_rx, parent), 1, "{order}");
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
