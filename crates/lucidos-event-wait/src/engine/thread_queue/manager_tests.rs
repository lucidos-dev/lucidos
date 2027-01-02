use super::*;
use crate::test_support::{setup_test_db, start_cc_session, teardown_test_db};
use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

async fn persisted_saved_draft(f: &Fixture, admitted: bool, recorded: bool) -> (Uuid, Uuid) {
    use crate::core::draft_submission::{DraftSubmissionAuthority, DraftSubmissionReceipt};
    use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta};
    let thread = Uuid::new_v4();
    emit_message_received(&f.bus, thread).await;
    let (revision,epoch): (i64,i64) = sqlx::query_as(
        "UPDATE thread_summaries SET compose_text='saved work',status='idle' WHERE thread_id=$1 RETURNING summary_version,compose_epoch",
    ).bind(thread).fetch_one(&f.pool).await.unwrap();
    let receipt = DraftSubmissionReceipt {
        thread_id: thread,
        revision,
        epoch,
        retry_key: Uuid::new_v4(),
        event_id: Uuid::new_v4(),
        queue_entry_id: Uuid::new_v4(),
    };
    let message = Uuid::new_v4();
    let origin = MessageOrigin::SavedDraft {
        submission_event_id: receipt.event_id,
        submitted_by_thread_id: Uuid::new_v4(),
    };
    let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
        "type":"agent-chat","message":"saved work","thread_id":thread,"event_id":message,
        "mode":"human","origin":origin,
    }))
    .unwrap();
    f.bus
        .emit_system_once(
            receipt.event_id,
            SystemEvent::DraftSubmissionAccepted {
                receipt: receipt.clone(),
                snapshot: crate::core::store::ComposeReport {
                    summary_version: revision,
                    compose_epoch: epoch,
                    restorations: vec![],
                    text: "saved work".into(),
                    image_hashes: vec![],
                    mode: None,
                    selection: None,
                },
                request: Box::new(request),
                authority: DraftSubmissionAuthority::StandingInstruction {
                    instruction_event_id: Uuid::new_v4(),
                },
                actor: None,
            },
        )
        .await
        .unwrap();
    if recorded {
        f.bus
            .emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::MessageReceived {
                    provider: None,
                    reaction_event_id: None,
                    voice_session_id: None,
                    wake_mode: None,
                    text: "saved work".into(),
                    user_image_hashes: vec![],
                    device_id: None,
                    image_description: None,
                    parent_thread_id: None,
                    spawning_event_id: None,
                    mode: ActorMode::Human,
                    model: None,
                    reasoning_effort: None,
                    origin: Some(origin),
                },
                meta: EventMeta {
                    event_id: Some(message),
                    channel: Some(EventChannel::Chat),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
    }
    if admitted {
        f.bus
            .emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
                entry_id: receipt.queue_entry_id,
                thread_id: Some(thread),
                actor: None,
            }))
            .await
            .unwrap();
    }
    (receipt.queue_entry_id, thread)
}

#[tokio::test]
async fn routing_an_input_wakes_its_queued_successor_without_another_event() {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta};

    let f = fixture(5).await;
    let thread = Uuid::new_v4();
    emit_message_received(&f.bus, thread).await;
    let mut entries = Vec::new();
    for text in ["first", "second"] {
        let message = Uuid::new_v4();
        let actor = MessageOrigin::Device {
            device_id: "test-device".into(),
        };
        let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
            "type": "agent-chat", "thread_id": thread, "event_id": message,
            "message": text, "mode": "human", "origin": actor,
        }))
        .unwrap();
        let intent = OrdinarySubmissionIntent::new(thread, message, &request).unwrap();
        let accepted = f
            .bus
            .accept_ordinary_submission(request, actor, &f.bus.input_order, None, None, intent)
            .await
            .unwrap();
        entries.push((accepted.receipt.entry_id, message));
    }
    let (queue, executor) = gated_queue(
        &f.pool,
        &f.bus,
        &f.trigger_configs,
        f.workspace.path(),
        5,
        Arc::default(),
    );
    queue.start_draining();
    let (first, message) = entries[0];
    let second = entries[1].0;
    wait_for_executed(&executor, vec![first]).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(executor.executed_ids(), vec![first]);
    assert!(f.bus.accepted_input_has_predecessor(second));
    drop(f.bus.take_accepted_input_turn(first).unwrap());
    assert!(
        f.bus.accepted_input_has_predecessor(second),
        "recording still blocks B"
    );
    f.bus
        .emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "first".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: ActorMode::Human,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta {
                event_id: Some(message),
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        wait_for_executed(&executor, vec![first, second]),
    )
    .await
    .expect("routing A must wake B without waiting for the 60s timer");
    executor.gate.add_permits(2);
    wait_until(|| async { queue.state.lock().await.user_reservations.is_empty() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn saved_draft_image_failure_records_message_and_anchored_terminal_atomically() {
    let f = fixture(4).await;
    let (entry_id, thread) = persisted_saved_draft(&f, true, false).await;
    let raw: serde_json::Value = sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
        .bind(entry_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let mut request: ThreadQueueRequest = serde_json::from_value(raw).unwrap();
    let ThreadQueueRequest::AgentChat {
        image_hashes,
        event_id,
        ..
    } = &mut request
    else {
        panic!("expected saved chat");
    };
    *image_hashes = vec!["a".repeat(64), "b".repeat(64), "a".repeat(64)];
    let message_id = Uuid::parse_str(event_id.as_deref().unwrap()).unwrap();
    let events =
        super::saved_drafts::image_failure_events(&request, "image missing".into()).unwrap();
    let result = f
        .bus
        .emit_atomically_as_trigger(thread, events, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].event_id, message_id);
    let (payload, anchor): (serde_json::Value, Option<Uuid>) = sqlx::query_as(
        "SELECT payload,(payload->>'request_event_id')::uuid FROM events WHERE id=$1",
    )
    .bind(result[1].event_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(anchor, Some(message_id));
    assert!(payload.to_string().contains("image missing"));
    let payload: serde_json::Value = sqlx::query_scalar("SELECT payload FROM events WHERE id=$1")
        .bind(message_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(payload["text"], "saved work");
    assert_eq!(
        payload["user_image_hashes"],
        serde_json::json!(["a".repeat(64), "b".repeat(64), "a".repeat(64)])
    );
    assert_eq!(payload["origin"]["kind"], "saved_draft");
    assert!(f
        .queue
        .queued_chat_message_recorded(&request)
        .await
        .unwrap()
        .unwrap());
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn accepted_saved_draft_is_adopted_once_by_concurrent_drains() {
    let f = fixture(5).await;
    let (entry, _) = persisted_saved_draft(&f, false, false).await;
    tokio::join!(f.queue.drain(), f.queue.drain());
    wait_for_executed(&f.executor, vec![entry]).await;
    assert_eq!(
        row_status(&f.pool, entry).await.as_deref(),
        Some("admitted")
    );
    f.executor.release_one();
    wait_until(|| async { row_status(&f.pool, entry).await.is_none() }).await;
    f.queue.drain().await;
    assert_eq!(f.executor.executed_ids(), vec![entry]);
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_ordinary_chat_uses_message_identity_on_existing_threads() {
    for recorded in [false, true] {
        let f = fixture(5).await;
        let thread = Uuid::new_v4();
        emit_message_received(&f.bus, thread).await;
        let message_id = if recorded {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM events WHERE aggregate_id=$1 AND event_type='MessageReceived'",
            )
            .bind(thread.to_string())
            .fetch_one(&f.pool)
            .await
            .unwrap()
        } else {
            Uuid::new_v4()
        };
        let entry_id = Uuid::new_v4();
        let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
            "type":"agent-chat", "message":"ordinary follow-up", "thread_id":thread,
            "event_id":message_id, "mode":"human",
        }))
        .unwrap();
        f.bus
            .emit(BusEvent::System(SystemEvent::ThreadQueued {
                entry_id,
                kind: request.kind(),
                trigger_id: None,
                trigger_name: None,
                thread_id: Some(thread),
                summary: "ordinary follow-up".into(),
                request: serde_json::to_value(request).unwrap(),
                requeued: false,
                actor: None,
            }))
            .await
            .unwrap();
        f.bus
            .emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
                entry_id,
                thread_id: Some(thread),
                actor: None,
            }))
            .await
            .unwrap();
        let (queue, executor) = restarted_queue(&f, 5);
        queue.recover_persisted_entries().await;
        if recorded {
            assert_eq!(row_status(&f.pool, entry_id).await, None);
            assert!(executor.executed_ids().is_empty());
        } else {
            assert_eq!(
                row_status(&f.pool, entry_id).await.as_deref(),
                Some("queued")
            );
            queue.drain().await;
            wait_for_executed(&executor, vec![entry_id]).await;
            executor.release_one();
            wait_until(|| async { row_status(&f.pool, entry_id).await.is_none() }).await;
        }
        f.pool.close().await;
        teardown_test_db(&f.db).await;
    }
}

#[tokio::test]
async fn changed_ordinary_projection_is_retained_without_dispatch_live_and_after_restart() {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    for restart in [false, true] {
        let f = fixture(1).await;
        let thread = Uuid::new_v4();
        emit_message_received(&f.bus, thread).await;
        let id = Uuid::new_v4();
        let actor = MessageOrigin::Device {
            device_id: "test-device".into(),
        };
        let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
            "type":"agent-chat", "thread_id":thread, "event_id":id,
            "message":"immutable accepted content", "mode":"human", "origin":actor,
        }))
        .unwrap();
        let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
        let accepted = f
            .bus
            .accept_ordinary_submission(request, actor, &f.bus.input_order, None, None, intent)
            .await
            .unwrap();
        let entry = accepted.receipt.entry_id;
        sqlx::query("UPDATE thread_queue SET request=jsonb_set(request,'{message}','\"changed projection\"'::jsonb) WHERE id=$1")
            .bind(entry).execute(&f.pool).await.unwrap();
        let bus = if restart {
            EventBus::new(f.pool.clone()).0
        } else {
            f.bus.clone()
        };
        let (queue, executor) = gated_queue(
            &f.pool,
            &bus,
            &f.trigger_configs,
            f.workspace.path(),
            1,
            Arc::default(),
        );
        if restart {
            queue.begin_boot_recovery();
            queue.recover_persisted_entries().await;
        }
        queue.drain().await;
        assert!(executor.executed_ids().is_empty());
        assert_eq!(row_status(&f.pool, entry).await.as_deref(), Some("queued"));
        let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type='NotificationCreated' AND payload->'data'->>'thread_id'=$1")
            .bind(thread.to_string()).fetch_one(&f.pool).await.unwrap();
        assert_eq!(
            notices, 1,
            "invalid durable work is retained with a visible recovery notice"
        );
        f.pool.close().await;
        teardown_test_db(&f.db).await;
    }
}

#[tokio::test]
async fn live_ordinary_acceptance_reconciles_without_restart_or_background_capacity() {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    let f = fixture(1).await;
    let thread = Uuid::new_v4();
    emit_message_received(&f.bus, thread).await;
    let id = Uuid::new_v4();
    let actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };
    let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
        "type":"agent-chat", "thread_id":thread, "event_id":id,
        "message":"ordinary follow-up", "mode":"human", "origin":actor,
    }))
    .unwrap();
    let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
    let accepted = f
        .bus
        .accept_ordinary_submission(request, actor, &f.bus.input_order, None, None, intent)
        .await
        .unwrap();
    let entry = accepted.receipt.entry_id;
    f.queue.state.lock().await.policy.max_concurrent_sub_thread = 0;
    f.queue.drain().await;
    wait_for_executed(&f.executor, vec![entry]).await;
    assert!(f.queue.state.lock().await.active.is_empty());
    assert_eq!(f.queue.state.lock().await.user_reservations.len(), 1);
    let view = f.queue.snapshot().await.unwrap();
    let rows: Vec<_> = view
        .entries
        .iter()
        .filter(|row| row.thread_id == Some(thread))
        .collect();
    assert_eq!(
        rows.iter().filter(|row| row.id == entry).count(),
        1,
        "durable membership and its user gate render once"
    );
    assert_eq!(
        rows.len(),
        2,
        "the existing running turn remains visible beside its unrecorded follow-up"
    );
    assert!(rows.iter().all(|row| row.kind == "user-chat"));
    f.queue.drain().await;
    assert_eq!(f.executor.executed_ids(), vec![entry]);
    f.executor.release_one();
    wait_until(|| async { row_status(&f.pool, entry).await.is_none() }).await;
    wait_until(|| async { f.queue.state.lock().await.user_reservations.is_empty() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recovered_ordinary_input_uses_user_gate_without_background_reservation() {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    let f = fixture(1).await;
    let thread = Uuid::new_v4();
    emit_message_received(&f.bus, thread).await;
    let id = Uuid::new_v4();
    let actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };
    let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
        "type":"agent-chat", "thread_id":thread, "event_id":id,
        "message":"ordinary follow-up", "mode":"human", "origin":actor,
    }))
    .unwrap();
    let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
    let accepted = f
        .bus
        .accept_ordinary_submission(request, actor, &f.bus.input_order, None, None, intent)
        .await
        .unwrap();
    let entry = accepted.receipt.entry_id;
    drop(accepted);
    let bus = EventBus::new(f.pool.clone()).0;
    let (queue, executor) = gated_queue(
        &f.pool,
        &bus,
        &f.trigger_configs,
        f.workspace.path(),
        1,
        Arc::default(),
    );
    queue.state.lock().await.policy.max_concurrent_sub_thread = 0;
    queue.begin_boot_recovery();
    queue.recover_persisted_entries().await;
    queue.drain().await;
    wait_for_executed(&executor, vec![entry]).await;
    {
        let state = queue.state.lock().await;
        assert!(
            state.active.is_empty(),
            "durable membership is not a background reservation"
        );
        assert_eq!(state.user_reservations.len(), 1);
    }
    queue.recover_persisted_entries().await;
    queue.drain().await;
    assert_eq!(
        executor.executed_ids(),
        vec![entry],
        "recovery cannot double-dispatch"
    );
    sqlx::raw_sql("CREATE FUNCTION refuse_user_completion() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic completion failure'; END $$; CREATE TRIGGER refuse_user_completion BEFORE DELETE ON thread_queue FOR EACH ROW EXECUTE FUNCTION refuse_user_completion();")
        .execute(&f.pool).await.unwrap();
    executor.release_one();
    wait_until(|| async { queue.state.lock().await.user_reservations.is_empty() }).await;
    assert_eq!(
        row_status(&f.pool, entry).await.as_deref(),
        Some("admitted")
    );
    queue.recover_persisted_entries().await;
    queue.drain().await;
    assert_eq!(executor.executed_ids(), vec![entry]);
    sqlx::raw_sql("DROP TRIGGER refuse_user_completion ON thread_queue; DROP FUNCTION refuse_user_completion();")
        .execute(&f.pool).await.unwrap();
    let fresh_bus = EventBus::new(f.pool.clone()).0;
    let (fresh, fresh_executor) = gated_queue(
        &f.pool,
        &fresh_bus,
        &f.trigger_configs,
        f.workspace.path(),
        1,
        Arc::default(),
    );
    fresh.begin_boot_recovery();
    fresh.recover_persisted_entries().await;
    fresh.drain().await;
    wait_for_executed(&fresh_executor, vec![entry]).await;
    fresh_executor.release_one();
    wait_until(|| async { row_status(&f.pool, entry).await.is_none() }).await;
    wait_until(|| async { fresh.state.lock().await.user_reservations.is_empty() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn held_input_frees_its_slot_then_a_late_failure_settles_its_receipt() {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    let f = fixture(1).await;
    let thread = Uuid::new_v4();
    start_cc_session(&f.bus, thread, "claude-code/held", None).await;
    let id = Uuid::new_v4();
    let actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };
    let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
        "type":"agent-chat", "thread_id":thread, "event_id":id,
        "message":"held follow-up", "mode":"human", "origin":actor,
    }))
    .unwrap();
    let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
    let accepted = f
        .bus
        .accept_ordinary_submission(request, actor, &f.bus.input_order, None, None, intent)
        .await
        .unwrap();
    let entry = accepted.receipt.entry_id;
    drop(accepted);
    sqlx::query(
        "INSERT INTO events (id, thread_id, event_type, payload, aggregate, aggregate_id) \
         VALUES ($1, $2, 'MessageReceived', $3, 'thread', $2::text)",
    )
    .bind(id)
    .bind(thread)
    .bind(serde_json::json!({"text": "held follow-up", "mode": "human", "queued_for_permission": true}))
    .execute(&f.pool)
    .await
    .unwrap();
    let bus = EventBus::new(f.pool.clone()).0;
    let (queue, executor) = gated_queue(
        &f.pool,
        &bus,
        &f.trigger_configs,
        f.workspace.path(),
        1,
        Arc::default(),
    );
    queue.begin_boot_recovery();
    queue.recover_persisted_entries().await;
    queue.drain().await;
    wait_for_executed(&executor, vec![entry]).await;
    assert_eq!(queue.state.lock().await.user_reservations.len(), 1);
    executor.release_one();
    wait_until(|| async { queue.state.lock().await.user_reservations.is_empty() }).await;
    assert_eq!(
        row_status(&f.pool, entry).await.as_deref(),
        Some("admitted"),
        "the row waits for the receipt after the slot is free"
    );
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: crate::engine::thread_events::ThreadEvent::SupersededRunFailed {
            error: "the agent did not start".into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        },
        meta: crate::engine::thread_events::EventMeta {
            request_event_id: Some(id),
            ..crate::engine::thread_events::EventMeta::NONE
        },
    })
    .await
    .unwrap();
    wait_until(|| async { row_status(&f.pool, entry).await.is_none() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

async fn raise_engine_permission_card(pool: &sqlx::PgPool, thread: Uuid) -> String {
    let tool_use_id = format!("permission-request:{}", Uuid::new_v4());
    crate::test_support::seed_open_card(
        pool,
        thread,
        "UserQuestionAsked",
        serde_json::json!({
            "tool_use_id": tool_use_id,
            "question": "Wake the agent to read what arrived?",
            "options": [],
            "permission_request": {"action": "read-waiting-reports", "choices": {}},
        }),
    )
    .await;
    tool_use_id
}

async fn accept_typed_message(f: &Fixture, thread: Uuid) -> Uuid {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    let id = Uuid::new_v4();
    let actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };
    let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
        "type":"agent-chat", "thread_id":thread, "event_id":id,
        "message":"are we paused?", "mode":"human", "origin":actor,
    }))
    .unwrap();
    let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
    f.bus
        .accept_ordinary_submission(request, actor, &f.bus.input_order, None, None, intent)
        .await
        .unwrap()
        .receipt
        .entry_id
}

#[tokio::test]
async fn a_live_engine_card_holds_a_typed_message_until_its_answer() {
    let f = fixture(1).await;
    let thread = Uuid::new_v4();
    emit_message_received(&f.bus, thread).await;
    let card = raise_engine_permission_card(&f.pool, thread).await;
    let entry = accept_typed_message(&f, thread).await;
    let bus = EventBus::new(f.pool.clone()).0;
    let (queue, executor) = gated_queue(
        &f.pool,
        &bus,
        &f.trigger_configs,
        f.workspace.path(),
        1,
        Arc::default(),
    );
    queue.begin_boot_recovery();
    queue.recover_persisted_entries().await;
    queue.drain().await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(executor.executed_ids().is_empty());
    assert_eq!(row_status(&f.pool, entry).await.as_deref(), Some("queued"));
    emit_on(
        &bus,
        thread,
        crate::engine::thread_events::ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: card,
            answer: crate::engine::thread_events::AnswerKind::Selected {
                option_id: "Allow".into(),
            },
            quiet: false,
        },
    )
    .await;
    queue.drain().await;
    wait_for_executed(&executor, vec![entry]).await;
    executor.release_one();
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recovery_rebuilds_saved_and_ordinary_recording_order_before_capacity_admission() {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    let f = fixture(5).await;
    let (saved_entry, thread) = persisted_saved_draft(&f, false, false).await;
    let id = Uuid::new_v4();
    let actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };
    let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
        "type":"agent-chat", "thread_id":thread, "event_id":id,
        "message":"ordinary follow-up", "mode":"human", "origin":actor,
    }))
    .unwrap();
    let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
    let epoch: i64 =
        sqlx::query_scalar("SELECT compose_epoch FROM thread_summaries WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        f.bus
            .accept_ordinary_submission(
                request.clone(),
                actor.clone(),
                &f.bus.input_order,
                None,
                None,
                intent.clone(),
            )
            .await
            .err()
            .unwrap()
            .to_string(),
        "compose_fence_required"
    );
    let accepted = f
        .bus
        .accept_ordinary_submission(
            request,
            actor,
            &f.bus.input_order,
            None,
            Some(epoch),
            intent,
        )
        .await
        .unwrap();
    let ordinary_entry = accepted.receipt.entry_id;
    drop(accepted);
    let bus = EventBus::new(f.pool.clone()).0;
    let (queue, _executor) = gated_queue(
        &f.pool,
        &bus,
        &f.trigger_configs,
        f.workspace.path(),
        5,
        Arc::default(),
    );
    queue.begin_boot_recovery();
    queue.recover_persisted_entries().await;
    assert!(!bus.accepted_input_has_predecessor(saved_entry));
    assert!(bus.accepted_input_has_predecessor(ordinary_entry));
    {
        let mut state = queue.state.lock().await;
        let mut admitted = Vec::new();
        let mut dropped = Vec::new();
        queue.drain_background_into(
            &mut state,
            &HashMap::new(),
            usize::MAX,
            &mut admitted,
            &mut dropped,
        );
        assert_eq!(
            admitted.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![saved_entry]
        );
        assert!(dropped.is_empty());
        assert_eq!(
            state.active.len(),
            1,
            "waiting successor reserves no capacity"
        );
    }
    let saved = bus.take_accepted_input_turn(saved_entry).unwrap();
    let mut ordinary = bus.take_accepted_input_turn(ordinary_entry).unwrap();
    assert!(ordinary.has_input_ahead());
    drop(saved);
    assert!(
        ordinary.has_input_ahead(),
        "unrecorded failure retains the barrier"
    );
    bus.emit(BusEvent::System(SystemEvent::ThreadQueueDropped {
        entry_id: saved_entry,
        reason: "synthetic cancellation".into(),
        actor: None,
    }))
    .await
    .unwrap();
    ordinary.wait_for_predecessor().await;
    assert!(!ordinary.has_input_ahead());
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_saved_draft_requeues_unrecorded_message_on_existing_thread() {
    let f = fixture(5).await;
    let (entry, _) = persisted_saved_draft(&f, true, false).await;
    let (queue, executor) = restarted_queue(&f, 5);
    queue.recover_persisted_entries().await;
    assert_eq!(row_status(&f.pool, entry).await.as_deref(), Some("queued"));
    queue.drain().await;
    wait_for_executed(&executor, vec![entry]).await;
    executor.release_one();
    wait_until(|| async { row_status(&f.pool, entry).await.is_none() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_saved_draft_hands_recorded_message_to_thread_recovery() {
    for admitted in [false, true] {
        let f = fixture(5).await;
        let (entry, _) = persisted_saved_draft(&f, admitted, true).await;
        let (queue, executor) = restarted_queue(&f, 5);
        queue.recover_persisted_entries().await;
        assert_eq!(row_status(&f.pool, entry).await, None);
        assert!(executor.executed_ids().is_empty());
        f.pool.close().await;
        teardown_test_db(&f.db).await;
    }
}

#[tokio::test]
async fn boot_recovery_after_an_early_saved_draft_load_queues_it_once() {
    let f = fixture(5).await;
    let (entry, _) = persisted_saved_draft(&f, false, false).await;
    let (queue, _executor) = restarted_queue(&f, 5);
    queue.load_accepted_inputs().await.unwrap();
    queue.recover_persisted_entries().await;
    let copies = queue
        .state
        .lock()
        .await
        .queued
        .iter()
        .filter(|queued| queued.id == entry)
        .count();
    assert_eq!(copies, 1);
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn malformed_saved_request_does_not_block_later_accepted_work() {
    let f = fixture(5).await;
    let (invalid, thread) = persisted_saved_draft(&f, false, false).await;
    sqlx::query("UPDATE thread_queue SET request='{}'::jsonb WHERE id=$1")
        .bind(invalid)
        .execute(&f.pool)
        .await
        .unwrap();
    let (mismatch, mismatch_thread) = persisted_saved_draft(&f, true, false).await;
    sqlx::query("UPDATE thread_queue SET request=jsonb_set(request, '{message}', '\"changed text\"'::jsonb) WHERE id=$1")
        .bind(mismatch).execute(&f.pool).await.unwrap();
    let (valid, _) = persisted_saved_draft(&f, false, false).await;
    let (queue, executor) = restarted_queue(&f, 5);
    queue.recover_persisted_entries().await;
    queue.drain().await;
    wait_for_executed(&executor, vec![valid]).await;
    assert_eq!(
        row_status(&f.pool, invalid).await.as_deref(),
        Some("queued")
    );
    assert_eq!(
        row_status(&f.pool, mismatch).await.as_deref(),
        Some("admitted")
    );
    queue.drain().await;
    let notices: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type='NotificationCreated' AND payload->'data'->>'thread_id'=$1",
    ).bind(thread.to_string()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(
        notices, 1,
        "malformed work must produce one durable recovery notice"
    );
    let mismatch_notices: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type='NotificationCreated' AND payload->'data'->>'thread_id'=$1",
    ).bind(mismatch_thread.to_string()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(mismatch_notices, 1);
    executor.release_one();
    wait_until(|| async { row_status(&f.pool, valid).await.is_none() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn saved_draft_with_recorded_message_is_not_readmitted_by_reconciliation() {
    let f = fixture(5).await;
    let (entry, _) = persisted_saved_draft(&f, false, true).await;
    f.queue.drain().await;
    assert_eq!(row_status(&f.pool, entry).await, None);
    assert!(f.executor.executed_ids().is_empty());
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

struct GatedExecutor {
    gate: Arc<tokio::sync::Semaphore>,
    executed: Arc<std::sync::Mutex<Vec<Uuid>>>,
    prepared: Arc<AtomicUsize>,
}

impl GatedExecutor {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            gate: Arc::new(tokio::sync::Semaphore::new(0)),
            executed: Arc::new(std::sync::Mutex::new(Vec::new())),
            prepared: Arc::new(AtomicUsize::new(0)),
        })
    }

    fn release_one(&self) {
        self.gate.add_permits(1);
    }

    fn executed_ids(&self) -> Vec<Uuid> {
        self.executed.lock().unwrap().clone()
    }
}

#[async_trait]
impl ThreadQueueExecutor for GatedExecutor {
    async fn prepare(&self, _request: &mut ThreadQueueRequest) {
        self.prepared.fetch_add(1, Ordering::SeqCst);
    }

    async fn execute(
        &self,
        entry: ExecutableEntry,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.executed.lock().unwrap().push(entry.id);
        let permit = self
            .gate
            .acquire()
            .await
            .expect("gate semaphore closed mid-test");
        permit.forget();
        Ok(())
    }
}

struct DepthProbeExecutor {
    gate: Arc<tokio::sync::Semaphore>,
    prepared: Arc<std::sync::Mutex<Vec<u32>>>,
    executed: Arc<std::sync::Mutex<Vec<u32>>>,
    entered: tokio::sync::mpsc::UnboundedSender<u32>,
}

impl DepthProbeExecutor {
    fn new() -> (Arc<Self>, tokio::sync::mpsc::UnboundedReceiver<u32>) {
        let (entered, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Arc::new(Self {
                gate: Arc::new(tokio::sync::Semaphore::new(0)),
                prepared: Arc::new(std::sync::Mutex::new(Vec::new())),
                executed: Arc::new(std::sync::Mutex::new(Vec::new())),
                entered,
            }),
            rx,
        )
    }

    fn release_one(&self) {
        self.gate.add_permits(1);
    }

    fn prepared_depths(&self) -> Vec<u32> {
        self.prepared.lock().unwrap().clone()
    }

    fn executed_depths(&self) -> Vec<u32> {
        self.executed.lock().unwrap().clone()
    }
}

#[async_trait]
impl ThreadQueueExecutor for DepthProbeExecutor {
    async fn prepare(&self, _request: &mut ThreadQueueRequest) {
        self.prepared
            .lock()
            .unwrap()
            .push(crate::scheduler::user_tasks::current_event_trigger_depth());
    }

    async fn execute(
        &self,
        _entry: ExecutableEntry,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let depth = crate::scheduler::user_tasks::current_event_trigger_depth();
        self.executed.lock().unwrap().push(depth);
        let _ = self.entered.send(depth);
        let permit = self
            .gate
            .acquire()
            .await
            .expect("gate semaphore closed mid-test");
        permit.forget();
        Ok(())
    }
}

fn test_policy(max_total: usize) -> CapacityPolicy {
    CapacityPolicy {
        max_concurrent_total: max_total,
        max_concurrent_event_trigger: max_total,
        max_concurrent_cron: max_total,
        max_concurrent_sub_thread: max_total,
        max_concurrent_coding_agent: max_total,
        max_concurrent_per_trigger: 1,
        max_queued_per_trigger: 2,
        reserved_background: 0,
        overflow: OverflowPolicy::DropOldest,
        max_event_trigger_depth: DEFAULT_MAX_EVENT_TRIGGER_DEPTH,
        max_concurrent_children_per_thread: DEFAULT_MAX_CONCURRENT_CHILDREN_PER_THREAD,
    }
}

fn spawn_user_slot(queue: Arc<ThreadQueue>, thread_id: Uuid) -> oneshot::Sender<()> {
    let (release_tx, release_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _guard = queue
            .acquire_user_slot(thread_id, "user message".to_string())
            .await;
        let _ = release_rx.await;
    });
    release_tx
}

async fn user_status(queue: &ThreadQueue, thread_id: Uuid) -> Option<&'static str> {
    queue
        .user_entries()
        .await
        .into_iter()
        .find(|e| e.thread_id == thread_id)
        .map(|e| e.status)
}

fn test_trigger_config(id: &str) -> crate::triggers::TriggerConfig {
    crate::triggers::TriggerConfig {
        provider: None,
        id: id.to_string(),
        name: format!("Trigger {id}"),
        slug: id.to_string(),
        schedule: vec![],
        timezone: "UTC".to_string(),
        run: crate::triggers::TriggerRun::Intent {
            intent: "test intent".to_string(),
        },
        on: vec![],
        paused: false,
        last_run: None,
        last_run_status: None,
        app_id: None,
        go_to_review: false,
        group_id: None,
        side_effect_grant: vec![],
        program_grants: vec![],
        folder_grants: vec![],
        program_denies: vec![],
        folder_denies: vec![],
        coding_agent_grant: false,
        context_ceiling: None,
        mcp_servers: vec![],
        plugin_id: None,
        model: None,
        reasoning_effort: None,
        continue_key: None,
        actor: None,
    }
}

fn event_trigger_request(trigger_id: &str) -> ThreadQueueRequest {
    ThreadQueueRequest::EventTrigger {
        retry_of: None,
        trigger_id: trigger_id.to_string(),
        event_type: "TestEvent".to_string(),
        event_payload: serde_json::json!({"n": 1}),
        depth: 1,
        origin_thread_id: None,
        source_event_id: None,
    }
}

fn sub_thread_request(child_thread_id: Uuid) -> ThreadQueueRequest {
    ThreadQueueRequest::SubThread {
        hook_args: Default::default(),
        depth: 0,
        prompt: "do the thing".to_string(),
        child_thread_id,
        parent_thread_id: None,
        spawning_event_id: None,
        wake_mode: None,
        title: None,
        model: None,
        reasoning_effort: None,
        provider: None,
        pre_emitted_origin: None,
        origin: Some(MessageOrigin::ThreadLink {
            thread_id: Uuid::new_v4(),
            title: None,
            spawning_event_id: None,
            mode: crate::engine::thread_events::ActorMode::Agent,
            direction: crate::engine::thread_events::ThreadDirection::Parent,
        }),
    }
}

fn cron_request(trigger_id: &str) -> ThreadQueueRequest {
    ThreadQueueRequest::Cron {
        retry_of: None,
        trigger_id: trigger_id.to_string(),
    }
}

struct Fixture {
    pool: sqlx::PgPool,
    db: String,
    bus: EventBus,
    queue: Arc<ThreadQueue>,
    executor: Arc<GatedExecutor>,
    trigger_configs: Arc<std::sync::RwLock<HashMap<String, crate::triggers::TriggerConfig>>>,
    shutting_down: Arc<AtomicBool>,
    workspace: tempfile::TempDir,
}

async fn fixture(max_total: usize) -> Fixture {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let trigger_configs: Arc<std::sync::RwLock<HashMap<String, crate::triggers::TriggerConfig>>> =
        Arc::new(std::sync::RwLock::new(HashMap::new()));
    let workspace = tempfile::tempdir().expect("temp workspace");
    let shutting_down = Arc::new(AtomicBool::new(false));
    let (queue, executor) = gated_queue(
        &pool,
        &bus,
        &trigger_configs,
        workspace.path(),
        max_total,
        shutting_down.clone(),
    );
    Fixture {
        pool,
        db,
        bus,
        queue,
        executor,
        trigger_configs,
        shutting_down,
        workspace,
    }
}

async fn row_status(pool: &sqlx::PgPool, entry_id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT status FROM thread_queue WHERE id = $1")
        .bind(entry_id)
        .fetch_optional(pool)
        .await
        .expect("thread_queue query")
}

async fn row_thread_id(pool: &sqlx::PgPool, entry_id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT thread_id FROM thread_queue WHERE id = $1")
        .bind(entry_id)
        .fetch_one(pool)
        .await
        .expect("thread_queue query")
}

async fn row_stamps(pool: &sqlx::PgPool, entry_id: Uuid) -> (DateTime<Utc>, Option<DateTime<Utc>>) {
    sqlx::query_as("SELECT queued_at, admitted_at FROM thread_queue WHERE id = $1")
        .bind(entry_id)
        .fetch_one(pool)
        .await
        .expect("thread_queue stamps query")
}

async fn entry_event_count(pool: &sqlx::PgPool, entry_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1 AND aggregate_id = $2")
        .bind(event_type)
        .bind(entry_id.to_string())
        .fetch_one(pool)
        .await
        .expect("events count query")
}

async fn materialize_trigger_thread(bus: &EventBus, thread_id: Uuid, trigger_id: &str) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: crate::engine::thread_events::ThreadEvent::TriggerStarted {
            retry_of: None,
            provider: None,
            trigger_id: trigger_id.to_string(),
            trigger_name: Some(format!("Trigger {trigger_id}")),
            prompt: Some("run it".to_string()),
            invocation: Some(crate::engine::thread_events::TriggerInvocation::Schedule),
            origin: None,
            go_to_review: false,
            model: None,
            reasoning_effort: None,
            continue_key: None,
        },
        meta: crate::engine::thread_events::EventMeta {
            channel: Some(crate::engine::thread_events::EventChannel::Trigger),
            ..crate::engine::thread_events::EventMeta::NONE
        },
    })
    .await
    .expect("TriggerStarted emit");
}

async fn entry_frame_markers(
    rx: &mut tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
    entry_id: Uuid,
) -> Vec<(&'static str, Option<String>)> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut seen: Vec<(&'static str, Option<String>)> = Vec::new();
        while seen.len() < 3 {
            let emitted = rx.recv().await.expect("bus channel stays open");
            let name = match &emitted.typed {
                BusEvent::System(SystemEvent::ThreadQueued { entry_id: id, .. })
                    if *id == entry_id =>
                {
                    "ThreadQueued"
                }
                BusEvent::System(SystemEvent::ThreadQueueAdmitted { entry_id: id, .. })
                    if *id == entry_id =>
                {
                    "ThreadQueueAdmitted"
                }
                BusEvent::System(SystemEvent::ThreadQueueCompleted { entry_id: id })
                    if *id == entry_id =>
                {
                    "ThreadQueueCompleted"
                }
                _ => continue,
            };
            seen.push((name, emitted.emitting_trigger_id.clone()));
        }
        seen
    })
    .await
    .expect("all three lifecycle frames arrive")
}

fn gated_queue(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    trigger_configs: &Arc<std::sync::RwLock<HashMap<String, crate::triggers::TriggerConfig>>>,
    workspace: &std::path::Path,
    max_total: usize,
    shutting_down: Arc<AtomicBool>,
) -> (Arc<ThreadQueue>, Arc<GatedExecutor>) {
    let executor = GatedExecutor::new();
    let queue = queue_with_executor(
        pool,
        bus,
        trigger_configs,
        workspace,
        max_total,
        executor.clone(),
        shutting_down,
    );
    (queue, executor)
}

fn queue_with_executor(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    trigger_configs: &Arc<std::sync::RwLock<HashMap<String, crate::triggers::TriggerConfig>>>,
    workspace: &std::path::Path,
    max_total: usize,
    executor: Arc<dyn ThreadQueueExecutor>,
    shutting_down: Arc<AtomicBool>,
) -> Arc<ThreadQueue> {
    let queue = Arc::new(ThreadQueue::new(
        pool.clone(),
        bus.clone(),
        trigger_configs.clone(),
        workspace.to_path_buf(),
        Arc::new(tokio::sync::Mutex::new(())),
        test_policy(max_total),
        shutting_down,
    ));
    queue.set_executor(executor);
    queue
}

fn restarted_queue(f: &Fixture, max_total: usize) -> (Arc<ThreadQueue>, Arc<GatedExecutor>) {
    gated_queue(
        &f.pool,
        &f.bus,
        &f.trigger_configs,
        f.workspace.path(),
        max_total,
        Arc::default(),
    )
}

async fn cron_row_count(pool: &sqlx::PgPool, trigger_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM thread_queue WHERE trigger_id = $1")
        .bind(trigger_id)
        .fetch_one(pool)
        .await
        .expect("thread_queue count query")
}

async fn emit_cron_queued(bus: &EventBus, trigger_id: &str, admitted: bool) -> Uuid {
    let entry_id = Uuid::new_v4();
    let request = serde_json::to_value(cron_request(trigger_id)).expect("serialize cron request");
    bus.emit(BusEvent::System(SystemEvent::ThreadQueued {
        entry_id,
        kind: ThreadQueueKind::Cron,
        trigger_id: Some(trigger_id.to_string()),
        trigger_name: Some(format!("Trigger {trigger_id}")),
        thread_id: None,
        summary: format!("{trigger_id} (scheduled)"),
        request,
        requeued: false,
        actor: None,
    }))
    .await
    .expect("ThreadQueued emit");
    if admitted {
        bus.emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
            entry_id,
            thread_id: None,
            actor: None,
        }))
        .await
        .expect("ThreadQueueAdmitted emit");
    }
    entry_id
}

async fn wait_until<F, Fut>(mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if cond().await {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("condition not reached within 10s");
}

async fn wait_for_executed(executor: &Arc<GatedExecutor>, expected: Vec<Uuid>) {
    wait_until(|| {
        let executor = executor.clone();
        let expected = expected.clone();
        async move { executor.executed_ids() == expected }
    })
    .await;
}

#[tokio::test]
async fn submit_within_capacity_admits_executes_and_completes() {
    let f = fixture(2).await;

    let outcome = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(outcome.admitted, "first submit must admit under capacity");
    assert_eq!(outcome.position, 0);
    wait_for_executed(&f.executor, vec![outcome.entry_id]).await;
    assert_eq!(
        row_status(&f.pool, outcome.entry_id).await.as_deref(),
        Some("admitted")
    );
    assert_eq!(f.executor.prepared.load(Ordering::SeqCst), 1);

    f.executor.release_one();
    outcome
        .completion
        .await
        .expect("completion channel must resolve");
    let pool = f.pool.clone();
    let id = outcome.entry_id;
    wait_until(|| {
        let pool = pool.clone();
        async move { row_status(&pool, id).await.is_none() }
    })
    .await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn submit_over_capacity_queues_then_drains_in_fifo_order() {
    let f = fixture(1).await;

    let a = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let b = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let c = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(a.admitted);
    assert!(!b.admitted, "over capacity → queued, not spawned");
    assert!(!c.admitted);
    assert_eq!(b.position, 1);
    assert_eq!(c.position, 2);
    assert_eq!(
        row_status(&f.pool, b.entry_id).await.as_deref(),
        Some("queued")
    );

    f.executor.release_one();
    wait_for_executed(&f.executor, vec![a.entry_id, b.entry_id]).await;
    assert_eq!(
        row_status(&f.pool, b.entry_id).await.as_deref(),
        Some("admitted")
    );
    assert_eq!(
        row_status(&f.pool, c.entry_id).await.as_deref(),
        Some("queued"),
        "C must wait its turn"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn drop_entry_deletes_row_and_resolves_completion() {
    let f = fixture(1).await;

    let a = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let b = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(!b.admitted);

    f.queue
        .drop_entry(b.entry_id, "test drop", None)
        .await
        .expect("queued entry must be droppable");
    b.completion
        .await
        .expect("drop must resolve the completion channel");
    assert_eq!(row_status(&f.pool, b.entry_id).await, None);

    let err = f
        .queue
        .drop_entry(a.entry_id, "test drop", None)
        .await
        .expect_err("running entries are not droppable");
    assert!(err.contains("not queued"), "got: {err}");

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_withheld_entry_starts_only_if_its_row_survives() {
    let f = fixture(1).await;
    let running = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let removed = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let kept = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(running.admitted && !removed.admitted && !kept.admitted);

    let hold = f.queue.withhold(&[removed.entry_id, kept.entry_id]);
    sqlx::query("DELETE FROM thread_queue WHERE id = $1")
        .bind(removed.entry_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.queue.complete(running.entry_id).await;
    f.queue.drain().await;
    assert!(f.queue.run_now(removed.entry_id, None).await.is_err());
    for entry in [removed.entry_id, kept.entry_id] {
        assert_eq!(
            entry_event_count(&f.pool, entry, "ThreadQueueAdmitted").await,
            0,
            "a withheld entry started in a free slot"
        );
    }

    drop(hold);
    removed
        .completion
        .await
        .expect("a discarded entry answers its waiter");
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while entry_event_count(&f.pool, kept.entry_id, "ThreadQueueAdmitted").await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("releasing the hold starts what still has its row");
    for (event_type, expected) in [("ThreadQueueAdmitted", 0), ("ThreadQueueDropped", 1)] {
        assert_eq!(
            entry_event_count(&f.pool, removed.entry_id, event_type).await,
            expected,
            "{event_type}"
        );
    }

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

fn queued_review(thread: Uuid, parent: Uuid) -> ThreadQueueRequest {
    serde_json::from_value(serde_json::json!({
        "type": "agent-chat", "message": "Review the slice", "thread_id": thread,
        "parent_thread_id": parent, "mode": "agent", "wake_mode": "wake-when-all-done",
        "title": "Pi review, round 1", "use_coding_agent": true, "coding_agent": "pi",
        "review": {"base_sha": "base", "head_sha": "head", "cycle": "harden", "round": 1}
    }))
    .unwrap()
}

#[tokio::test]
async fn dropping_queued_review_requests_settles_the_batch_and_replays_the_last_wake() {
    let f = fixture(1).await;
    let running = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(running.admitted);
    let parent = crate::test_support::seed_idle_coding_thread(&f.bus, None).await;
    let (first, last) = (Uuid::new_v4(), Uuid::new_v4());
    let mut entries = Vec::new();
    for thread in [first, last] {
        let queued = f.queue.submit(queued_review(thread, parent), None).await;
        assert!(!queued.admitted);
        entries.push(queued.entry_id);
    }
    for refused in ["ChildReportFiled", "ThreadQueueDropped"] {
        crate::test_support::refuse_event_type(&f.pool, refused).await;
        assert!(f
            .queue
            .drop_entry(entries[0], "canceled by the user", None)
            .await
            .is_err());
        assert_eq!(
            row_status(&f.pool, entries[0]).await.as_deref(),
            Some("queued")
        );
        assert_eq!(
            entry_event_count(&f.pool, entries[0], "ThreadQueueDropped").await,
            0
        );
        sqlx::raw_sql("DROP TRIGGER refuse_event ON events; DROP FUNCTION refuse_event();")
            .execute(&f.pool)
            .await
            .unwrap();
    }
    for entry in entries {
        f.queue
            .drop_entry(entry, "canceled by the user", None)
            .await
            .unwrap();
        assert_eq!(row_status(&f.pool, entry).await, None);
    }
    let reports: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT event_type, payload FROM events WHERE thread_id = $1 \
           AND event_type IN ('ChildReportFiled','ChildThreadCompleted') ORDER BY sequence",
    )
    .bind(parent)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(reports.len(), 2);
    for ((kind, payload), (expected_kind, child)) in reports
        .iter()
        .zip([("ChildReportFiled", first), ("ChildThreadCompleted", last)])
    {
        assert_eq!(kind, expected_kind);
        assert_eq!(payload["child_thread_id"], child.to_string());
        assert_eq!(payload["never_started"], true);
        assert_eq!(payload["status"], "canceled");
    }
    let (rebooted, mut callbacks) = EventBus::new(f.pool.clone());
    assert_eq!(rebooted.refire_unprocessed_child_completions().await, 1);
    assert_eq!(callbacks.try_recv().unwrap().child_thread_id, last);
    assert!(callbacks.try_recv().is_err());
    f.executor.release_one();
    running.completion.await.unwrap();
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_queued_drop_racing_a_batch_finish_persists_one_final_wake() {
    let f = fixture(1).await;
    let running = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let parent = crate::test_support::seed_idle_coding_thread(&f.bus, None).await;
    let started = crate::test_support::seed_coding_thread(&f.bus, Some(parent)).await;
    sqlx::query(
        "UPDATE thread_summaries SET wake_mode = 'wake-when-all-done' WHERE thread_id = $1",
    )
    .bind(started)
    .execute(&f.pool)
    .await
    .unwrap();
    let queued = f
        .queue
        .submit(queued_review(Uuid::new_v4(), parent), None)
        .await;
    assert!(running.admitted && !queued.admitted);
    let (drop, ()) = tokio::join!(
        f.queue
            .drop_entry(queued.entry_id, "canceled by the user", None),
        crate::test_support::end_coding_turn(&f.bus, started),
    );
    drop.unwrap();
    let reports: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM events WHERE thread_id = $1 \
         AND event_type IN ('ChildReportFiled', 'ChildThreadCompleted') ORDER BY sequence",
    )
    .bind(parent)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(reports, ["ChildReportFiled", "ChildThreadCompleted"]);
    let (rebooted, mut callbacks) = EventBus::new(f.pool.clone());
    assert_eq!(rebooted.refire_unprocessed_child_completions().await, 1);
    assert_eq!(callbacks.try_recv().unwrap().parent_thread_id, parent);
    assert!(callbacks.try_recv().is_err());
    f.executor.release_one();
    running.completion.await.unwrap();
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn run_now_force_admits_ignoring_caps() {
    let f = fixture(1).await;

    let a = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let b = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(a.admitted);
    assert!(!b.admitted);

    f.queue
        .run_now(b.entry_id, None)
        .await
        .expect("queued entry must be runnable now");
    wait_for_executed(&f.executor, vec![a.entry_id, b.entry_id]).await;
    assert_eq!(
        row_status(&f.pool, b.entry_id).await.as_deref(),
        Some("admitted"),
        "run-now bypasses the capacity check"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn per_trigger_fifo_and_drop_oldest_overflow() {
    let f = fixture(10).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let a = f.queue.submit(event_trigger_request("trig-a"), None).await;
    let b = f.queue.submit(event_trigger_request("trig-a"), None).await;
    let c = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(a.admitted);
    assert!(!b.admitted, "per-trigger cap of 1 → second fire queues");
    assert!(!c.admitted);

    let d = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(!d.admitted);
    let pool = f.pool.clone();
    let b_id = b.entry_id;
    wait_until(|| {
        let pool = pool.clone();
        async move { row_status(&pool, b_id).await.is_none() }
    })
    .await;
    b.completion
        .await
        .expect("dropped entry must resolve its completion channel");
    assert_eq!(
        row_status(&f.pool, c.entry_id).await.as_deref(),
        Some("queued")
    );
    assert_eq!(
        row_status(&f.pool, d.entry_id).await.as_deref(),
        Some("queued")
    );

    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-b".to_string(), test_trigger_config("trig-b"));
    let other = f.queue.submit(event_trigger_request("trig-b"), None).await;
    assert!(other.admitted, "other triggers admit independently");

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn cron_coalesces_redundant_fires_on_submit() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let a = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(a.admitted, "first cron fire admits");
    assert_eq!(
        row_status(&f.pool, a.entry_id).await.as_deref(),
        Some("admitted")
    );

    let b = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(!b.admitted, "redundant cron fire must not admit");
    assert_eq!(b.position, 0);
    assert_eq!(
        row_status(&f.pool, b.entry_id).await,
        None,
        "a coalesced fire creates no thread_queue row"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), b.completion)
        .await
        .expect("coalesced completion must resolve immediately")
        .expect("completion channel ok");

    let c = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(!c.admitted);
    assert_eq!(row_status(&f.pool, c.entry_id).await, None);

    assert_eq!(f.executor.executed_ids(), vec![a.entry_id]);
    assert_eq!(cron_row_count(&f.pool, "trig-a").await, 1);

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn cron_coalesces_against_a_queued_fire() {
    let f = fixture(1).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let blocker = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(blocker.admitted);

    let a = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(!a.admitted);
    assert_eq!(
        row_status(&f.pool, a.entry_id).await.as_deref(),
        Some("queued")
    );

    let b = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(!b.admitted);
    assert_eq!(row_status(&f.pool, b.entry_id).await, None);
    assert_eq!(
        cron_row_count(&f.pool, "trig-a").await,
        1,
        "the queued cron backlog never deepens past one"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_collapses_duplicate_cron_rows_to_one() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let admitted_id = emit_cron_queued(&f.bus, "trig-a", true).await;
    let queued1 = emit_cron_queued(&f.bus, "trig-a", false).await;
    let queued2 = emit_cron_queued(&f.bus, "trig-a", false).await;
    assert_eq!(cron_row_count(&f.pool, "trig-a").await, 3);

    let (queue2, executor2) = restarted_queue(&f, 5);
    queue2.recover_persisted_entries().await;

    assert_eq!(
        cron_row_count(&f.pool, "trig-a").await,
        1,
        "recovery collapses duplicate cron fires to a single entry"
    );
    assert!(
        row_status(&f.pool, queued1).await.is_none()
            && row_status(&f.pool, queued2).await.is_none(),
        "the later duplicate cron rows are dropped"
    );
    assert_eq!(
        row_status(&f.pool, admitted_id).await.as_deref(),
        Some("queued"),
        "the oldest cron fire is kept and re-queued"
    );
    queue2.drain().await;
    wait_for_executed(&executor2, vec![admitted_id]).await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn drain_skips_paused_triggers_and_drops_deleted_ones() {
    let f = fixture(1).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let blocker = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let fire = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(blocker.admitted);
    assert!(!fire.admitted);

    f.trigger_configs
        .write()
        .unwrap()
        .get_mut("trig-a")
        .unwrap()
        .paused = true;
    f.executor.release_one();
    blocker.completion.await.expect("blocker completes");
    assert_eq!(
        row_status(&f.pool, fire.entry_id).await.as_deref(),
        Some("queued")
    );

    f.trigger_configs
        .write()
        .unwrap()
        .get_mut("trig-a")
        .unwrap()
        .paused = false;
    f.queue.drain().await;
    let pool = f.pool.clone();
    let fire_id = fire.entry_id;
    wait_until(|| {
        let pool = pool.clone();
        async move { row_status(&pool, fire_id).await.as_deref() == Some("admitted") }
    })
    .await;

    let orphan = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(
        !orphan.admitted,
        "per-trigger cap holds while the fire runs"
    );
    f.trigger_configs.write().unwrap().remove("trig-a");
    f.queue.drain().await;
    assert_eq!(row_status(&f.pool, orphan.entry_id).await, None);

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_requeues_admitted_trigger_entries_after_restart() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let a = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(a.admitted);
    assert_eq!(
        row_status(&f.pool, a.entry_id).await.as_deref(),
        Some("admitted")
    );

    let (queue2, executor2) = restarted_queue(&f, 5);
    queue2.recover_persisted_entries().await;

    assert_eq!(
        row_status(&f.pool, a.entry_id).await.as_deref(),
        Some("queued")
    );
    queue2.drain().await;
    wait_for_executed(&executor2, vec![a.entry_id]).await;
    assert_eq!(
        row_status(&f.pool, a.entry_id).await.as_deref(),
        Some("admitted")
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_hands_off_spawn_entries_whose_thread_materialized() {
    let f = fixture(5).await;
    let child = Uuid::new_v4();

    let a = f.queue.submit(sub_thread_request(child), None).await;
    assert!(a.admitted);

    emit_message_received(&f.bus, child).await;

    let (queue2, _executor2) = restarted_queue(&f, 5);
    queue2.recover_persisted_entries().await;

    assert_eq!(row_status(&f.pool, a.entry_id).await, None);

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_hands_off_a_cron_fire_whose_thread_started() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let entry_id = emit_cron_queued(&f.bus, "trig-a", true).await;
    let fired_thread = Uuid::new_v4();
    f.queue.record_entry_thread(entry_id, fired_thread).await;
    materialize_trigger_thread(&f.bus, fired_thread, "trig-a").await;

    let (queue2, executor2) = restarted_queue(&f, 5);
    queue2.recover_persisted_entries().await;

    assert_eq!(
        row_status(&f.pool, entry_id).await,
        None,
        "a fire that already started completes instead of re-queuing"
    );
    queue2.drain().await;
    assert_eq!(
        executor2.prepared.load(Ordering::SeqCst),
        0,
        "the parked thread is thread-level recovery's to own, not the queue's"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_handed_off_cron_fire_leaves_its_queued_sibling_alone() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let started = emit_cron_queued(&f.bus, "trig-a", true).await;
    let waiting = emit_cron_queued(&f.bus, "trig-a", false).await;
    let fired_thread = Uuid::new_v4();
    f.queue.record_entry_thread(started, fired_thread).await;
    materialize_trigger_thread(&f.bus, fired_thread, "trig-a").await;

    let (queue2, executor2) = restarted_queue(&f, 5);
    queue2.recover_persisted_entries().await;

    assert_eq!(
        row_status(&f.pool, started).await,
        None,
        "the fire that already ran hands off"
    );
    assert_eq!(
        row_status(&f.pool, waiting).await.as_deref(),
        Some("queued"),
        "the sibling that never ran survives the handoff"
    );
    queue2.drain().await;
    wait_for_executed(&executor2, vec![waiting]).await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_requeues_an_admitted_cron_fire_whose_thread_never_existed() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let entry_id = emit_cron_queued(&f.bus, "trig-a", true).await;
    f.queue.record_entry_thread(entry_id, Uuid::new_v4()).await;

    let (queue2, executor2) = restarted_queue(&f, 5);
    queue2.recover_persisted_entries().await;

    assert_eq!(
        row_status(&f.pool, entry_id).await.as_deref(),
        Some("queued"),
        "no thread materialized, so the fire is re-queued"
    );
    queue2.drain().await;
    wait_for_executed(&executor2, vec![entry_id]).await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recover_loads_a_queued_row_silently_with_its_original_queued_at() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let entry_id = emit_cron_queued(&f.bus, "trig-a", false).await;
    let (queued_at, admitted_at) = row_stamps(&f.pool, entry_id).await;
    assert_eq!(admitted_at, None, "a queued row was never admitted");

    let (queue2, _executor2) = restarted_queue(&f, 5);
    queue2.recover_persisted_entries().await;

    assert_eq!(
        row_status(&f.pool, entry_id).await.as_deref(),
        Some("queued")
    );
    assert_eq!(
        row_stamps(&f.pool, entry_id).await.0,
        queued_at,
        "reloading a queued row must not restart its wait"
    );
    assert_eq!(
        entry_event_count(&f.pool, entry_id, "ThreadQueued").await,
        1,
        "a row that never ran is not re-queued, so it emits no second ThreadQueued"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn admitting_a_cron_entry_records_its_thread_id() {
    let f = fixture(5).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let a = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(a.admitted);
    assert_eq!(
        row_thread_id(&f.pool, a.entry_id).await,
        None,
        "a trigger fire creates its thread at execution, not at admission"
    );
    let admitted_at = row_stamps(&f.pool, a.entry_id).await.1;
    assert!(admitted_at.is_some());

    let fired_thread = Uuid::new_v4();
    f.queue.record_entry_thread(a.entry_id, fired_thread).await;

    assert_eq!(
        row_thread_id(&f.pool, a.entry_id).await,
        Some(fired_thread),
        "the fire's thread lands on its queue row"
    );
    assert_eq!(
        row_status(&f.pool, a.entry_id).await.as_deref(),
        Some("admitted"),
        "recording the thread does not move the entry out of Running"
    );
    assert_eq!(
        row_stamps(&f.pool, a.entry_id).await.1,
        admitted_at,
        "the panel's Running age counts from the first admission"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn set_policy_persists_and_reloads() {
    let f = fixture(5).await;

    let mut policy = test_policy(9);
    policy.overflow = OverflowPolicy::PauseTrigger;
    f.queue
        .set_policy(policy.clone(), None)
        .await
        .expect("set_policy emits CapacityPolicyChanged");

    assert_eq!(f.queue.policy().await, policy);
    assert_eq!(ThreadQueue::load_policy(&f.pool).await, policy);

    for cap in [20, DEFAULT_MAX_CONCURRENT_CHILDREN_PER_THREAD] {
        policy.max_concurrent_children_per_thread = cap;
        f.queue
            .set_policy(policy.clone(), None)
            .await
            .expect("set_policy stores the child cap");
        assert_eq!(f.queue.policy().await, policy);
        assert_eq!(ThreadQueue::load_policy(&f.pool).await, policy);
    }

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_trigger_fires_queue_frames_name_the_trigger_that_owns_them() {
    let f = fixture(10).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let mut rx = f.bus.subscribe();
    let a = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(a.admitted);
    f.executor.release_one();

    for (name, marker) in entry_frame_markers(&mut rx, a.entry_id).await {
        assert_eq!(marker.as_deref(), Some("trig-a"), "{name} lost its owner");
    }

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_sub_thread_a_fire_submits_does_not_inherit_the_fires_marker() {
    let f = fixture(10).await;
    let mut rx = f.bus.subscribe();
    let queue = f.queue.clone();
    let sub = crate::scheduler::user_tasks::ACTIVE_TRIGGER_ID
        .scope("trig-a".to_string(), async move {
            queue.submit(sub_thread_request(Uuid::new_v4()), None).await
        })
        .await;
    assert!(sub.admitted);
    f.executor.release_one();

    for (name, marker) in entry_frame_markers(&mut rx, sub.entry_id).await {
        assert_eq!(marker, None, "{name} inherited the parent fire's marker");
    }

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_spawn_from_a_script_fire_names_the_fire_without_marking_its_frames() {
    let f = fixture(10).await;
    let mut rx = f.bus.subscribe();
    let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
        "type": "agent-chat",
        "message": "summarise the inbox",
        "thread_id": Uuid::new_v4(),
        "mode": "agent",
        "parent_thread_id": Uuid::new_v4(),
        "spawning_trigger_id": "trig-a",
    }))
    .expect("an agent-chat request");
    let spawn = f.queue.submit(request, None).await;
    assert!(spawn.admitted);
    f.executor.release_one();

    for (name, marker) in entry_frame_markers(&mut rx, spawn.entry_id).await {
        assert_eq!(marker, None, "{name} carries the fire's marker");
    }
    let named: Option<String> = sqlx::query_scalar(
        "SELECT payload->'data'->'request'->>'spawning_trigger_id' FROM events \
         WHERE event_type = 'ThreadQueued' AND payload->'data'->>'entry_id' = $1",
    )
    .bind(spawn.entry_id.to_string())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(named.as_deref(), Some("trig-a"));

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn pause_trigger_overflow_pauses_via_bus_event() {
    let f = fixture(10).await;
    let mut policy = test_policy(10);
    policy.overflow = OverflowPolicy::PauseTrigger;
    f.queue.set_policy(policy, None).await.expect("set_policy");
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let mut rx = f.bus.subscribe();
    let _a = f.queue.submit(event_trigger_request("trig-a"), None).await;
    let _b = f.queue.submit(event_trigger_request("trig-a"), None).await;
    let _c = f.queue.submit(event_trigger_request("trig-a"), None).await;
    let d = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(!d.admitted);
    assert_eq!(
        row_status(&f.pool, d.entry_id).await.as_deref(),
        Some("queued")
    );

    let disabled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(emitted) = rx.recv().await {
                if let BusEvent::System(SystemEvent::TriggerDisabled { trigger_id, .. }) =
                    &emitted.typed
                {
                    return trigger_id.clone();
                }
            }
        }
    })
    .await
    .expect("TriggerDisabled must be emitted on pause-trigger overflow");
    assert_eq!(disabled, "trig-a");

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn user_slot_admits_under_capacity_and_counts_against_the_pool() {
    let f = fixture(2).await;
    let tid = Uuid::new_v4();
    let _release = spawn_user_slot(f.queue.clone(), tid);

    let q = f.queue.clone();
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, tid).await == Some("admitted") }
    })
    .await;

    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(bg.admitted, "one slot left after the user slot");
    let bg2 = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(
        !bg2.admitted,
        "user slot + 1 background fill the pool — background queues"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn user_slot_queues_at_true_pool_max_then_admits_on_release() {
    let f = fixture(1).await;
    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(bg.admitted);

    let tid = Uuid::new_v4();
    let _release = spawn_user_slot(f.queue.clone(), tid);
    let q = f.queue.clone();
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, tid).await == Some("queued") }
    })
    .await;

    f.executor.release_one();
    bg.completion.await.ok();
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, tid).await == Some("admitted") }
    })
    .await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_cancelled_waiter_releases_its_reserved_slot() {
    let f = fixture(1).await;
    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(bg.admitted);

    let tid = Uuid::new_v4();
    let acquiring = f.queue.clone();
    let waiter = tokio::spawn(async move {
        let _guard = acquiring
            .acquire_user_slot(tid, "user message".to_string())
            .await;
        std::future::pending::<()>().await;
    });

    let q = f.queue.clone();
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, tid).await == Some("queued") }
    })
    .await;

    waiter.abort();
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, tid).await.is_none() }
    })
    .await;

    f.executor.release_one();
    bg.completion.await.ok();
    let next_tid = Uuid::new_v4();
    let _release = spawn_user_slot(f.queue.clone(), next_tid);
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, next_tid).await == Some("admitted") }
    })
    .await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn reserved_background_floor_reclaims_ahead_of_waiting_user() {
    let f = fixture(2).await;
    let mut policy = test_policy(2);
    policy.reserved_background = 1;
    f.queue.set_policy(policy, None).await.expect("set_policy");

    let u1 = Uuid::new_v4();
    let u2 = Uuid::new_v4();
    let r1 = spawn_user_slot(f.queue.clone(), u1);
    let _r2 = spawn_user_slot(f.queue.clone(), u2);
    let q = f.queue.clone();
    wait_until(|| {
        let q = q.clone();
        async move {
            user_status(&q, u1).await == Some("admitted")
                && user_status(&q, u2).await == Some("admitted")
        }
    })
    .await;

    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(!bg.admitted);
    let u3 = Uuid::new_v4();
    let _r3 = spawn_user_slot(f.queue.clone(), u3);
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, u3).await == Some("queued") }
    })
    .await;

    drop(r1);
    let pool = f.pool.clone();
    let bg_id = bg.entry_id;
    wait_until(|| {
        let pool = pool.clone();
        async move { row_status(&pool, bg_id).await.as_deref() == Some("admitted") }
    })
    .await;
    assert_eq!(
        user_status(&f.queue, u3).await,
        Some("queued"),
        "the user waiter yields the reclaim slot to background below the floor"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn user_waiter_preempts_background_above_the_floor() {
    let f = fixture(1).await;
    let mut policy = test_policy(1);
    policy.reserved_background = 0;
    f.queue.set_policy(policy, None).await.expect("set_policy");

    let bg1 = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(bg1.admitted);
    let bg2 = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(!bg2.admitted);
    let tid = Uuid::new_v4();
    let _release = spawn_user_slot(f.queue.clone(), tid);
    let q = f.queue.clone();
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, tid).await == Some("queued") }
    })
    .await;

    f.executor.release_one();
    bg1.completion.await.ok();
    wait_until(|| {
        let q = q.clone();
        async move { user_status(&q, tid).await == Some("admitted") }
    })
    .await;
    assert_eq!(
        row_status(&f.pool, bg2.entry_id).await.as_deref(),
        Some("queued"),
        "background yields the free slot to the prioritized user"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

async fn next_queue_change(
    rx: &mut tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Ok(e)
                    if matches!(
                        e.typed,
                        BusEvent::System(SystemEvent::ThreadQueueChanged {})
                    ) =>
                {
                    return;
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("bus closed: {e}"),
            }
        }
    })
    .await
    .expect("no ThreadQueueChanged");
}

#[tokio::test]
async fn admission_counts_a_running_user_thread_no_subscriber_saw() {
    let f = fixture(1).await;
    let resumed = Uuid::new_v4();
    emit_message_received(&f.bus, resumed).await;
    for event in [user_question_asked(), user_question_answered()] {
        f.bus
            .emit(BusEvent::Thread {
                thread_id: resumed,
                event,
                meta: crate::engine::thread_events::EventMeta::NONE,
            })
            .await
            .expect("park/resume emit");
    }

    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(
        !bg.admitted,
        "the resumed user thread fills the pool of 1, so background queues"
    );

    let mut changes = f.bus.subscribe();
    let other = Uuid::new_v4();
    let _release = spawn_user_slot(f.queue.clone(), other);
    next_queue_change(&mut changes).await;
    assert_eq!(
        user_status(&f.queue, other).await,
        Some("queued"),
        "a new user message waits behind the resumed thread"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

fn cc_idled() -> crate::engine::thread_events::ThreadEvent {
    crate::engine::thread_events::ThreadEvent::CodingAgentIdled {
        has_changes: false,
        is_external_repo: false,
        requires_restart: false,
        cc_session_id: None,
        coding_agent: crate::runtime::CodingAgent::ClaudeCode,
        reason: None,
        worktree_path: None,
        worktree_head_sha: None,
        bg_bash_pending: false,
        turn_end: None,
    }
}

fn user_question_asked() -> crate::engine::thread_events::ThreadEvent {
    crate::engine::thread_events::ThreadEvent::UserQuestionAsked {
        tool_use_id: "tu-1".to_string(),
        batch: None,
        cc_session_id: "sess-1".to_string(),
        question: "Pick one".to_string(),
        options: vec![],
        worktree_path: None,
        multi_select: false,
        owner_approval: None,
        permission_request: None,
        prepared_card: None,
        hook_input: None,
    }
}

fn user_question_answered() -> crate::engine::thread_events::ThreadEvent {
    crate::engine::thread_events::ThreadEvent::UserQuestionAnswered {
        compose: None,
        tool_use_id: "tu-1".to_string(),
        quiet: false,
        answer: crate::engine::thread_events::AnswerKind::FreeText {
            text: "go".to_string(),
            image_hashes: vec![],
        },
    }
}

fn response_generated() -> crate::engine::thread_events::ThreadEvent {
    crate::engine::thread_events::ThreadEvent::ResponseGenerated {
        text: String::new(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    }
}

async fn emit_message_received(bus: &EventBus, thread_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: crate::engine::thread_events::ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "hello".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode: crate::engine::thread_events::ActorMode::Human,
            model: None,
            reasoning_effort: None,
            origin: None,
        },
        meta: crate::engine::thread_events::EventMeta {
            channel: Some(crate::engine::thread_events::EventChannel::Chat),
            ..crate::engine::thread_events::EventMeta::NONE
        },
    })
    .await
    .expect("MessageReceived emit");
}

async fn emit_on(
    bus: &EventBus,
    thread_id: Uuid,
    event: crate::engine::thread_events::ThreadEvent,
) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: crate::engine::thread_events::EventMeta::NONE,
    })
    .await
    .expect("thread event emit");
}

fn spawn_admitted_user_slot(
    queue: Arc<ThreadQueue>,
    thread_id: Uuid,
) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (admitted_tx, admitted_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _guard = queue
            .acquire_user_slot(thread_id, "user message".to_string())
            .await;
        let _ = admitted_tx.send(());
        let _ = release_rx.await;
    });
    (admitted_rx, release_tx)
}

async fn admitted(rx: oneshot::Receiver<()>) {
    tokio::time::timeout(std::time::Duration::from_secs(10), rx)
        .await
        .expect("the gate did not admit")
        .expect("the gate task died");
}

#[tokio::test]
async fn a_user_thread_that_leaves_running_stops_counting() {
    for leave in [
        response_generated(),
        crate::engine::thread_events::ThreadEvent::ResponseFailed {
            error: "boom".to_string(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        },
        user_question_asked(),
    ] {
        let f = fixture(2).await;
        let tid = Uuid::new_v4();
        emit_message_received(&f.bus, tid).await;
        let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), tid);
        admitted(admitted_rx).await;
        assert_eq!(user_status(&f.queue, tid).await, Some("admitted"));

        emit_on(&f.bus, tid, leave).await;
        assert_eq!(user_status(&f.queue, tid).await, None);

        f.pool.close().await;
        teardown_test_db(&f.db).await;
    }
}

#[tokio::test]
async fn a_resumed_user_thread_counts_again() {
    let f = fixture(2).await;
    let tid = Uuid::new_v4();
    emit_message_received(&f.bus, tid).await;
    let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), tid);
    admitted(admitted_rx).await;

    emit_on(&f.bus, tid, user_question_asked()).await;
    assert_eq!(user_status(&f.queue, tid).await, None);
    emit_on(&f.bus, tid, user_question_answered()).await;
    assert_eq!(user_status(&f.queue, tid).await, Some("admitted"));

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_thread_that_starts_and_parks_unobserved_holds_no_slot() {
    let f = fixture(1).await;
    let tid = Uuid::new_v4();
    let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), tid);
    admitted(admitted_rx).await;
    assert_eq!(
        user_status(&f.queue, tid).await,
        Some("admitted"),
        "the reservation holds the slot until the thread starts"
    );

    emit_message_received(&f.bus, tid).await;
    emit_on(&f.bus, tid, user_question_asked()).await;

    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(
        bg.admitted,
        "the parked thread holds no slot, so background takes the only one"
    );
    assert_eq!(user_status(&f.queue, tid).await, None);

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_follow_up_on_a_running_thread_does_not_wait_for_its_own_slot() {
    let f = fixture(1).await;
    let tid = Uuid::new_v4();
    emit_message_received(&f.bus, tid).await;

    let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), tid);
    admitted(admitted_rx).await;
    let own = f
        .queue
        .user_entries()
        .await
        .into_iter()
        .filter(|e| e.thread_id == tid)
        .count();
    assert_eq!(own, 1, "the thread counts once, not once per request");

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_drain_admits_into_a_slot_a_user_thread_freed() {
    let f = fixture(1).await;
    let tid = Uuid::new_v4();
    emit_message_received(&f.bus, tid).await;
    let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), tid);
    admitted(admitted_rx).await;

    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(!bg.admitted, "pool of 1 is saturated by the user thread");

    emit_on(&f.bus, tid, response_generated()).await;
    f.queue.drain().await;
    assert_eq!(
        row_status(&f.pool, bg.entry_id).await.as_deref(),
        Some("admitted")
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_lagged_drain_hint_still_drains() {
    use crate::engine::event_bus::BUS_CAPACITY;

    let f = fixture(1).await;
    let busy = Uuid::new_v4();
    emit_message_received(&f.bus, busy).await;

    let waiting = Uuid::new_v4();
    let mut changes = f.bus.subscribe();
    let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), waiting);
    next_queue_change(&mut changes).await;
    assert_eq!(user_status(&f.queue, waiting).await, Some("queued"));

    emit_on(&f.bus, busy, response_generated()).await;
    let lagging = f.bus.subscribe();
    for _ in 0..=BUS_CAPACITY {
        f.bus
            .broadcast_transient_system(SystemEvent::ThreadQueueChanged {});
    }
    tokio::spawn(f.queue.clone().run_drain_hints(lagging));
    admitted(admitted_rx).await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_follow_up_into_an_agent_started_thread_counts_while_it_runs() {
    use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};

    let message = |mode| ThreadEvent::MessageReceived {
        provider: None,
        reaction_event_id: None,
        voice_session_id: None,
        wake_mode: None,
        text: "hi".into(),
        user_image_hashes: vec![],
        device_id: None,
        image_description: None,
        parent_thread_id: None,
        spawning_event_id: None,
        mode,
        model: None,
        reasoning_effort: None,
        origin: None,
    };
    let chat = || EventMeta {
        channel: Some(EventChannel::Chat),
        ..EventMeta::NONE
    };

    let f = fixture(1).await;
    let tid = Uuid::new_v4();
    f.bus
        .emit(BusEvent::Thread {
            thread_id: tid,
            event: message(ActorMode::Agent),
            meta: chat(),
        })
        .await
        .expect("agent message");
    emit_on(&f.bus, tid, response_generated()).await;

    let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), tid);
    admitted(admitted_rx).await;
    f.bus
        .emit(BusEvent::Thread {
            thread_id: tid,
            event: message(ActorMode::Human),
            meta: chat(),
        })
        .await
        .expect("user follow-up");

    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(
        !bg.admitted,
        "the resumed agent thread fills the pool while the user's turn runs"
    );

    emit_on(&f.bus, tid, response_generated()).await;
    f.queue.drain().await;
    assert_eq!(
        row_status(&f.pool, bg.entry_id).await.as_deref(),
        Some("admitted"),
        "once the turn settles, the thread holds nothing"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn occupancy_follows_thread_status() {
    let f = fixture(2).await;
    let tid = Uuid::new_v4();
    assert_eq!(user_status(&f.queue, tid).await, None, "no row, no slot");

    emit_message_received(&f.bus, tid).await;
    assert_eq!(user_status(&f.queue, tid).await, Some("admitted"));

    emit_on(&f.bus, tid, response_generated()).await;
    assert_eq!(user_status(&f.queue, tid).await, None);

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_late_run_failure_keeps_the_newer_runs_slot() {
    use crate::engine::event_bus::late_failure::FailedRun;
    use crate::engine::thread_events::ThreadEvent;
    let f = fixture(2).await;
    let tid = crate::test_support::seed_coding_thread(&f.bus, None).await;
    let continued = || ThreadEvent::ContinuationRequested {
        reason: "user clicked continue".into(),
    };
    emit_on(&f.bus, tid, continued()).await;
    let old: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'ContinuationRequested'",
    )
    .bind(tid)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    emit_on(&f.bus, tid, continued()).await;
    let failed = || ThreadEvent::ResponseFailed {
        error: "the old run failed".into(),
        spend_cap: None,
        agent_exit: None,
        provider_error: None,
    };
    f.bus
        .emit_run_failure(
            tid,
            failed(),
            crate::engine::thread_events::EventMeta::NONE,
            FailedRun::answering(old),
        )
        .await
        .unwrap();
    assert_eq!(user_status(&f.queue, tid).await, Some("admitted"));

    emit_on(&f.bus, tid, failed()).await;
    assert_eq!(user_status(&f.queue, tid).await, None);
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn occupancy_ignores_a_background_thread() {
    let f = fixture(2).await;
    let tid = Uuid::new_v4();
    f.bus
        .emit(BusEvent::Thread {
            thread_id: tid,
            event: crate::engine::thread_events::ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "spawned".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: crate::engine::thread_events::ActorMode::Agent,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: crate::engine::thread_events::EventMeta {
                channel: Some(crate::engine::thread_events::EventChannel::Chat),
                ..crate::engine::thread_events::EventMeta::NONE
            },
        })
        .await
        .expect("agent MessageReceived emit");

    assert_eq!(
        user_status(&f.queue, tid).await,
        None,
        "a background (initiator='system') thread must not occupy a user slot"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn snapshot_merges_background_rows_and_user_entries() {
    let f = fixture(5).await;
    let bg = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(bg.admitted);
    let tid = Uuid::new_v4();
    let (admitted_rx, _release) = spawn_admitted_user_slot(f.queue.clone(), tid);
    admitted(admitted_rx).await;

    let snap = f.queue.snapshot().await.expect("snapshot");
    let bg_entry = snap
        .entries
        .iter()
        .find(|e| e.id == bg.entry_id)
        .expect("background entry present in snapshot");
    assert_eq!(bg_entry.kind, "sub-thread");
    assert_eq!(bg_entry.status, "admitted");
    let user_entry = snap
        .entries
        .iter()
        .find(|e| e.thread_id == Some(tid))
        .expect("user-chat entry merged into snapshot");
    assert_eq!(user_entry.kind, "user-chat");
    assert_eq!(user_entry.status, "admitted");

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[test]
fn moves_user_occupancy_selects_status_transitions() {
    use crate::engine::thread_events::ThreadEvent;
    use crate::runtime::CodingAgent;

    assert!(moves_user_occupancy(&user_question_asked()));
    assert!(moves_user_occupancy(&user_question_answered()));
    assert!(moves_user_occupancy(&cc_idled()));
    assert!(moves_user_occupancy(&response_generated()));
    assert!(moves_user_occupancy(&ThreadEvent::ResponseFailed {
        error: "x".into(),
        spend_cap: None,
        agent_exit: None,
        provider_error: None,
    }));
    assert!(moves_user_occupancy(&ThreadEvent::ContinuationRequested {
        reason: String::new()
    }));
    assert!(moves_user_occupancy(&ThreadEvent::MessageReceived {
        provider: None,
        reaction_event_id: None,
        voice_session_id: None,
        wake_mode: None,
        text: "hi".into(),
        user_image_hashes: vec![],
        device_id: None,
        image_description: None,
        parent_thread_id: None,
        spawning_event_id: None,
        mode: crate::engine::thread_events::ActorMode::Human,
        model: None,
        reasoning_effort: None,
        origin: None,
    }));

    assert!(!moves_user_occupancy(&ThreadEvent::TextStreamed {
        text: "hi".into()
    }));
    assert!(!moves_user_occupancy(&ThreadEvent::CodingAgentToolCalled {
        name: "Bash".into(),
        args: serde_json::json!({}),
        description: String::new(),
        coding_agent: CodingAgent::ClaudeCode,
        tool_use_id: String::new(),
        parent_tool_use_id: None,
        api_call_id: None,
    }));
    assert!(!moves_user_occupancy(&ThreadEvent::ThreadSaved));

    let read = |started_turn| ThreadEvent::CodingAgentInputRead {
        input_event_id: Uuid::new_v4(),
        started_turn,
        verbatim: false,
    };
    assert!(moves_user_occupancy(&read(true)));
    assert!(!moves_user_occupancy(&read(false)));
}

#[tokio::test]
async fn a_fires_spawned_work_runs_at_the_fires_own_depth() {
    use crate::scheduler::user_tasks::EVENT_TRIGGER_DEPTH;

    const FIRE_DEPTH: u32 = 2;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let configs = Arc::new(std::sync::RwLock::new(HashMap::new()));
    let workspace = tempfile::tempdir().expect("temp workspace");
    let (probe, mut entered) = DepthProbeExecutor::new();
    let queue = queue_with_executor(
        &pool,
        &bus,
        &configs,
        workspace.path(),
        4,
        probe.clone(),
        Arc::default(),
    );

    let outcome = EVENT_TRIGGER_DEPTH
        .scope(
            FIRE_DEPTH,
            queue.submit(sub_thread_request(Uuid::new_v4()), None),
        )
        .await;
    assert!(outcome.admitted);
    let executed_depth = entered.recv().await.expect("execute runs");

    assert_eq!(
        probe.prepared_depths(),
        vec![FIRE_DEPTH],
        "the admission hook emits, so it has to run at the fire's depth"
    );
    assert_eq!(
        executed_depth, FIRE_DEPTH,
        "a spawn does not consume a hop: spawned work runs AT the fire's depth"
    );
    assert_eq!(probe.executed_depths(), vec![FIRE_DEPTH]);

    probe.release_one();
    let _ = pool;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_queued_spawn_keeps_its_depth_when_the_drainer_admits_it() {
    use crate::scheduler::user_tasks::EVENT_TRIGGER_DEPTH;

    const FIRE_DEPTH: u32 = 1;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let configs = Arc::new(std::sync::RwLock::new(HashMap::new()));
    let workspace = tempfile::tempdir().expect("temp workspace");
    let (probe, mut entered) = DepthProbeExecutor::new();
    let queue = queue_with_executor(
        &pool,
        &bus,
        &configs,
        workspace.path(),
        1,
        probe.clone(),
        Arc::default(),
    );

    let first = EVENT_TRIGGER_DEPTH
        .scope(
            FIRE_DEPTH,
            queue.submit(sub_thread_request(Uuid::new_v4()), None),
        )
        .await;
    assert!(first.admitted);
    assert_eq!(entered.recv().await, Some(FIRE_DEPTH));

    let second = EVENT_TRIGGER_DEPTH
        .scope(
            FIRE_DEPTH,
            queue.submit(sub_thread_request(Uuid::new_v4()), None),
        )
        .await;
    assert!(!second.admitted, "the pool is full, so this one queues");

    probe.release_one();
    let drained_depth = entered.recv().await.expect("the queued entry drains");

    assert_eq!(
        drained_depth, FIRE_DEPTH,
        "a drained entry runs at the depth it was submitted with, not the drainer's"
    );
    assert_eq!(
        probe.prepared_depths(),
        vec![FIRE_DEPTH, FIRE_DEPTH],
        "both admissions emit at the fire's depth"
    );

    probe.release_one();
    let _ = pool;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_admitted_spawns_thread_carries_the_chain_depth_until_it_completes() {
    use crate::scheduler::user_tasks::{chain_depth_for_thread, EVENT_TRIGGER_DEPTH};

    const FIRE_DEPTH: u32 = 2;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let configs = Arc::new(std::sync::RwLock::new(HashMap::new()));
    let workspace = tempfile::tempdir().expect("temp workspace");
    let (probe, mut entered) = DepthProbeExecutor::new();
    let queue = queue_with_executor(
        &pool,
        &bus,
        &configs,
        workspace.path(),
        4,
        probe.clone(),
        Arc::default(),
    );

    let child = Uuid::new_v4();
    let outcome = EVENT_TRIGGER_DEPTH
        .scope(FIRE_DEPTH, queue.submit(sub_thread_request(child), None))
        .await;
    assert!(outcome.admitted);
    entered.recv().await.expect("execute runs");

    assert_eq!(
        chain_depth_for_thread(child),
        Some(FIRE_DEPTH),
        "every event on this thread belongs to the fire's chain, whichever task emits it"
    );

    queue.complete(outcome.entry_id).await;
    assert_eq!(
        chain_depth_for_thread(child),
        None,
        "the work is over, so a later user Continue starts a fresh chain"
    );

    probe.release_one();
    let _ = pool;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_re_queued_entry_re_fires_at_the_depth_it_was_submitted_with() {
    use crate::scheduler::user_tasks::{
        chain_depth_for_thread, forget_chain_depth, EVENT_TRIGGER_DEPTH,
    };

    const FIRE_DEPTH: u32 = 2;
    let f = fixture(4).await;
    let child = Uuid::new_v4();
    let outcome = EVENT_TRIGGER_DEPTH
        .scope(FIRE_DEPTH, f.queue.submit(sub_thread_request(child), None))
        .await;
    assert!(outcome.admitted);

    forget_chain_depth(child, outcome.entry_id);
    assert_eq!(chain_depth_for_thread(child), None);

    let (probe, mut entered) = DepthProbeExecutor::new();
    let restarted = queue_with_executor(
        &f.pool,
        &f.bus,
        &f.trigger_configs,
        f.workspace.path(),
        4,
        probe.clone(),
        Arc::default(),
    );
    restarted.recover_persisted_entries().await;
    restarted.drain().await;
    let refired_depth = entered.recv().await.expect("the re-queued entry re-fires");

    assert_eq!(
        refired_depth, FIRE_DEPTH,
        "the re-fire reads its depth off the persisted request"
    );
    assert_eq!(
        chain_depth_for_thread(child),
        Some(FIRE_DEPTH),
        "and re-registers the thread, so emits from its own tasks stay on the chain"
    );

    restarted.complete(outcome.entry_id).await;
    f.executor.release_one();
    probe.release_one();
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_handed_off_row_leaves_no_chain_depth_behind() {
    use crate::scheduler::user_tasks::{
        chain_depth_for_thread, forget_chain_depth, EVENT_TRIGGER_DEPTH,
    };

    let f = fixture(4).await;
    let child = Uuid::new_v4();
    let outcome = EVENT_TRIGGER_DEPTH
        .scope(2, f.queue.submit(sub_thread_request(child), None))
        .await;
    assert!(outcome.admitted);
    materialize_trigger_thread(&f.bus, child, "t1").await;
    forget_chain_depth(child, outcome.entry_id);

    let (restarted, _executor) = restarted_queue(&f, 4);
    restarted.recover_persisted_entries().await;

    assert_eq!(
        chain_depth_for_thread(child),
        None,
        "the work is thread recovery's now, and a binding here would never expire"
    );

    f.executor.release_one();
    teardown_test_db(&f.db).await;
}

#[test]
fn one_entry_completing_leaves_a_sibling_entrys_binding_alone() {
    use crate::scheduler::user_tasks::{
        chain_depth_for_thread, forget_chain_depth, register_chain_depth,
    };

    let thread = Uuid::new_v4();
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    register_chain_depth(thread, first, 1);
    register_chain_depth(thread, second, 3);

    assert_eq!(
        chain_depth_for_thread(thread),
        Some(3),
        "the deepest live binding wins, matching how EventBus ranks the carriers"
    );

    forget_chain_depth(thread, second);
    assert_eq!(
        chain_depth_for_thread(thread),
        Some(1),
        "the sibling's work is still on its own chain"
    );

    forget_chain_depth(thread, first);
    assert_eq!(chain_depth_for_thread(thread), None);
}

#[test]
fn re_registering_the_same_entry_does_not_stack_a_second_binding() {
    use crate::scheduler::user_tasks::{
        chain_depth_for_thread, forget_chain_depth, register_chain_depth,
    };

    let thread = Uuid::new_v4();
    let entry = Uuid::new_v4();
    register_chain_depth(thread, entry, 2);
    register_chain_depth(thread, entry, 2);
    forget_chain_depth(thread, entry);

    assert_eq!(
        chain_depth_for_thread(thread),
        None,
        "one forget clears what one owner registered"
    );
}

#[tokio::test]
async fn the_frame_closing_a_fire_carries_the_fires_depth() {
    use crate::scheduler::user_tasks::EVENT_TRIGGER_DEPTH;

    const FIRE_DEPTH: u32 = 2;
    let f = fixture(4).await;
    let mut rx = f.bus.subscribe();
    let outcome = EVENT_TRIGGER_DEPTH
        .scope(
            FIRE_DEPTH,
            f.queue.submit(sub_thread_request(Uuid::new_v4()), None),
        )
        .await;
    assert!(outcome.admitted);
    f.queue.complete(outcome.entry_id).await;

    let mut completed_depth = None;
    while let Ok(emitted) = rx.try_recv() {
        if let BusEvent::System(SystemEvent::ThreadQueueCompleted { entry_id }) = &emitted.typed {
            if *entry_id == outcome.entry_id {
                completed_depth = Some(emitted.depth);
            }
        }
    }
    assert_eq!(
        completed_depth,
        Some(FIRE_DEPTH),
        "the closing frame belongs to the fire's chain, not to the joining task"
    );

    f.executor.release_one();
    teardown_test_db(&f.db).await;
}

fn delay_titles(
    rx: &mut tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
) -> Vec<String> {
    let mut titles = Vec::new();
    while let Ok(emitted) = rx.try_recv() {
        if let BusEvent::System(SystemEvent::NotificationCreated { title, .. }) = &emitted.typed {
            if title.contains("significantly delayed") {
                titles.push(title.clone());
            }
        }
    }
    titles
}

#[tokio::test]
async fn a_deep_burst_that_drains_fast_never_reports_a_delay() {
    const BURST: usize = 23;
    let f = fixture(10).await;
    f.queue
        .set_policy(
            CapacityPolicy {
                max_queued_per_trigger: 50,
                ..test_policy(10)
            },
            None,
        )
        .await
        .expect("set_policy");
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));
    let mut rx = f.bus.subscribe();

    for _ in 0..BURST {
        f.queue.submit(event_trigger_request("trig-a"), None).await;
    }
    let depth = f.queue.state.lock().await.queued.len();
    assert_eq!(depth, BURST - 1, "per-trigger cap of 1 queues all but one");
    let due = {
        let mut state = f.queue.state.lock().await;
        f.queue.delay_notifications_due(&mut state, Utc::now())
    };
    assert!(
        due.is_empty(),
        "a deep but fresh backlog is not a delay: {due:?}"
    );

    for _ in 0..BURST {
        f.executor.release_one();
    }
    let executor = f.executor.clone();
    wait_until(|| {
        let executor = executor.clone();
        async move { executor.executed_ids().len() == BURST }
    })
    .await;
    assert!(
        delay_titles(&mut rx).is_empty(),
        "no delay notification for a burst that drained"
    );

    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_fire_stalled_past_the_wait_threshold_reports_a_delay_once() {
    let f = fixture(10).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));
    let running = f.queue.submit(event_trigger_request("trig-a"), None).await;
    let stalled = f.queue.submit(event_trigger_request("trig-a"), None).await;
    assert!(running.admitted);
    assert!(!stalled.admitted, "the second fire waits behind the first");

    let now = Utc::now();
    let check = |after: chrono::Duration| {
        let queue = f.queue.clone();
        async move {
            let mut state = queue.state.lock().await;
            queue.delay_notifications_due(&mut state, now + after)
        }
    };
    assert!(
        check(chrono::Duration::minutes(4)).await.is_empty(),
        "under the threshold stays quiet"
    );
    let due = check(chrono::Duration::minutes(6)).await;
    assert_eq!(due.len(), 1, "one alert for the stalled trigger: {due:?}");
    let (title, message) = &due[0];
    assert_eq!(title, "Trigger trig-a is significantly delayed");
    assert!(
        message.contains("has waited 6 min") && message.contains("(1 waiting)"),
        "the message states the wait and the count: {message}"
    );
    assert!(
        check(chrono::Duration::minutes(8)).await.is_empty(),
        "the per-trigger cooldown suppresses a repeat"
    );

    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-p".to_string(), test_trigger_config("trig-p"));
    for _ in 0..2 {
        f.queue.submit(event_trigger_request("trig-p"), None).await;
    }
    let set_paused = |paused: bool| {
        f.trigger_configs
            .write()
            .unwrap()
            .get_mut("trig-p")
            .expect("trig-p registered")
            .paused = paused;
    };
    set_paused(true);
    assert!(
        check(chrono::Duration::minutes(30)).await.is_empty(),
        "a paused trigger never reports a delay"
    );
    set_paused(false);
    let due = check(chrono::Duration::minutes(30)).await;
    assert_eq!(
        due.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
        vec!["Trigger trig-p is significantly delayed"],
        "once resumed, its stalled fire alerts"
    );

    for _ in 0..4 {
        f.executor.release_one();
    }
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn drop_write_failure_retains_queued_work_and_its_completion_waiter() {
    let f = fixture(1).await;
    let running = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let waiting = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(!waiting.admitted);
    sqlx::raw_sql("CREATE FUNCTION refuse_drop() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic drop failure'; END $$; CREATE TRIGGER refuse_drop BEFORE DELETE ON thread_queue FOR EACH ROW EXECUTE FUNCTION refuse_drop();")
        .execute(&f.pool).await.unwrap();
    assert!(f
        .queue
        .drop_entry(waiting.entry_id, "synthetic cancellation", None)
        .await
        .is_err());
    assert_eq!(
        row_status(&f.pool, waiting.entry_id).await.as_deref(),
        Some("queued")
    );
    assert!(f
        .queue
        .state
        .lock()
        .await
        .queued
        .iter()
        .any(|entry| entry.id == waiting.entry_id));
    let mut completion = waiting.completion;
    assert!(matches!(
        completion.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    sqlx::raw_sql("DROP TRIGGER refuse_drop ON thread_queue; DROP FUNCTION refuse_drop();")
        .execute(&f.pool)
        .await
        .unwrap();
    f.queue
        .drop_entry(waiting.entry_id, "synthetic cancellation", None)
        .await
        .unwrap();
    completion.await.unwrap();
    wait_for_executed(&f.executor, vec![running.entry_id]).await;
    f.executor.release_one();
    running.completion.await.unwrap();
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn completion_write_failure_keeps_background_slot_and_waiter_until_confirmed() {
    let f = fixture(1).await;
    let entry = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    wait_for_executed(&f.executor, vec![entry.entry_id]).await;
    sqlx::raw_sql("CREATE FUNCTION refuse_completion() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic completion failure'; END $$; CREATE TRIGGER refuse_completion BEFORE DELETE ON thread_queue FOR EACH ROW EXECUTE FUNCTION refuse_completion();")
        .execute(&f.pool).await.unwrap();
    f.executor.release_one();
    assert!(awake_hold_released(entry.entry_id).await);
    assert_eq!(
        row_status(&f.pool, entry.entry_id).await.as_deref(),
        Some("admitted")
    );
    assert!(f
        .queue
        .state
        .lock()
        .await
        .active
        .contains_key(&entry.entry_id));
    let mut completion = entry.completion;
    assert!(matches!(
        completion.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    sqlx::raw_sql(
        "DROP TRIGGER refuse_completion ON thread_queue; DROP FUNCTION refuse_completion();",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    f.queue.complete(entry.entry_id).await;
    completion.await.unwrap();
    assert!(row_status(&f.pool, entry.entry_id).await.is_none());
    assert!(f.queue.state.lock().await.active.is_empty());
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

struct PanickingExecutor;

struct FailedWriteExecutor;

#[async_trait]
impl ThreadQueueExecutor for FailedWriteExecutor {
    async fn execute(
        &self,
        _entry: ExecutableEntry,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Err("synthetic terminal write failure".into())
    }
}

#[tokio::test]
async fn failed_chat_releases_capacity_only_after_its_durable_outcome() {
    use crate::engine::thread_events::{EventChannel, EventMeta};
    for (recorded, terminated, panicked) in [
        (true, true, false),
        (true, false, false),
        (false, true, false),
        (true, true, true),
        (true, false, true),
        (false, true, true),
    ] {
        let f = fixture(1).await;
        let thread = Uuid::new_v4();
        emit_message_received(&f.bus, thread).await;
        let message_id = if recorded {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM events WHERE thread_id=$1 AND event_type='MessageReceived'",
            )
            .bind(thread)
            .fetch_one(&f.pool)
            .await
            .unwrap()
        } else {
            Uuid::new_v4()
        };
        if terminated {
            f.bus
                .emit(BusEvent::Thread {
                    thread_id: thread,
                    event: ThreadEvent::ResponseFailed {
                        error: "provider failed".into(),
                        agent_exit: None,
                        provider_error: None,
                        spend_cap: None,
                    },
                    meta: EventMeta {
                        request_event_id: Some(message_id),
                        channel: Some(EventChannel::Chat),
                        ..EventMeta::NONE
                    },
                })
                .await
                .unwrap();
        }
        sqlx::query("UPDATE thread_summaries SET status='idle' WHERE thread_id=$1")
            .bind(thread)
            .execute(&f.pool)
            .await
            .unwrap();
        let executor: Arc<dyn ThreadQueueExecutor> = if panicked {
            Arc::new(PanickingExecutor)
        } else {
            Arc::new(FailedWriteExecutor)
        };
        let queue = queue_with_executor(
            &f.pool,
            &f.bus,
            &f.trigger_configs,
            f.workspace.path(),
            1,
            executor,
            Arc::default(),
        );
        let request = serde_json::from_value(serde_json::json!({
            "type":"agent-chat", "message":"ordinary input", "mode":"human",
            "thread_id":thread, "event_id":message_id,
            "origin":{"kind":"device", "device_id":"synthetic-device"},
        }))
        .unwrap();
        let entry = queue.submit(request, None).await;
        assert!(awake_hold_released(entry.entry_id).await);
        if recorded && terminated {
            assert_eq!(row_status(&f.pool, entry.entry_id).await, None);
            assert!(!queue
                .state
                .lock()
                .await
                .active
                .contains_key(&entry.entry_id));
            let next = queue.submit(sub_thread_request(Uuid::new_v4()), None).await;
            assert!(
                next.admitted,
                "settled failure stranded the only capacity slot"
            );
        } else {
            assert_eq!(
                row_status(&f.pool, entry.entry_id).await.as_deref(),
                Some("admitted")
            );
            assert!(queue
                .state
                .lock()
                .await
                .active
                .contains_key(&entry.entry_id));
        }
        f.pool.close().await;
        teardown_test_db(&f.db).await;
    }
}

#[tokio::test]
async fn executor_write_failure_retains_durable_work_without_completing_it() {
    let f = fixture(4).await;
    let queue = queue_with_executor(
        &f.pool,
        &f.bus,
        &f.trigger_configs,
        f.workspace.path(),
        4,
        Arc::new(FailedWriteExecutor),
        Arc::default(),
    );
    let entry = queue.submit(sub_thread_request(Uuid::new_v4()), None).await;
    assert!(entry.admitted);
    assert!(
        awake_hold_released(entry.entry_id).await,
        "executor joiner did not finish"
    );
    assert_eq!(
        row_status(&f.pool, entry.entry_id).await.as_deref(),
        Some("admitted")
    );
    let completions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type='ThreadQueueCompleted' AND payload->'data'->>'entry_id'=$1",
    ).bind(entry.entry_id.to_string()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(completions, 0);
    let mut completion = entry.completion;
    assert!(
        matches!(
            completion.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "failed work resolved as completed"
    );
    let (recovered, executor) = restarted_queue(&f, 4);
    recovered.recover_persisted_entries().await;
    assert_eq!(
        row_status(&f.pool, entry.entry_id).await.as_deref(),
        Some("queued")
    );
    recovered.drain().await;
    wait_for_executed(&executor, vec![entry.entry_id]).await;
    executor.release_one();
    wait_until(|| async { row_status(&f.pool, entry.entry_id).await.is_none() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

struct ParkedStartExecutor;

#[async_trait]
impl ThreadQueueExecutor for ParkedStartExecutor {
    async fn execute(
        &self,
        _entry: ExecutableEntry,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Err(Box::new(crate::engine::start_failure::StartAwaitsOwner))
    }
}

#[tokio::test]
async fn start_parked_on_the_owner_card_completes_without_a_recovery_notice() {
    let f = fixture(1).await;
    let queue = queue_with_executor(
        &f.pool,
        &f.bus,
        &f.trigger_configs,
        f.workspace.path(),
        1,
        Arc::new(ParkedStartExecutor),
        Arc::default(),
    );
    let entry = queue.submit(sub_thread_request(Uuid::new_v4()), None).await;
    assert!(awake_hold_released(entry.entry_id).await);
    assert_eq!(row_status(&f.pool, entry.entry_id).await, None);
    let next = queue.submit(sub_thread_request(Uuid::new_v4()), None).await;
    assert!(next.admitted, "a parked start held the only capacity slot");
    let notices: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type='NotificationCreated'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(notices, 0, "a parked start is waiting, not failed");
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[async_trait]
impl ThreadQueueExecutor for PanickingExecutor {
    async fn execute(
        &self,
        _entry: ExecutableEntry,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        panic!("the work failed");
    }
}

#[tokio::test]
async fn ordinary_chat_panic_retains_unrecorded_followup_for_restart() {
    let f = fixture(4).await;
    let thread = Uuid::new_v4();
    emit_message_received(&f.bus, thread).await;
    let queue = queue_with_executor(
        &f.pool,
        &f.bus,
        &f.trigger_configs,
        f.workspace.path(),
        4,
        Arc::new(PanickingExecutor),
        Arc::default(),
    );
    let request = serde_json::from_value(serde_json::json!({
        "type":"agent-chat", "message":"ordinary follow-up", "mode":"human",
        "thread_id":thread, "event_id":Uuid::new_v4(),
        "origin": {"kind":"device", "device_id":"synthetic-device"},
    }))
    .unwrap();
    let entry = queue.submit(request, None).await;
    assert!(entry.admitted);
    assert!(awake_hold_released(entry.entry_id).await);
    assert_eq!(
        row_status(&f.pool, entry.entry_id).await.as_deref(),
        Some("admitted")
    );
    let (recovered, executor) = restarted_queue(&f, 4);
    recovered.recover_persisted_entries().await;
    assert_eq!(
        row_status(&f.pool, entry.entry_id).await.as_deref(),
        Some("queued")
    );
    recovered.drain().await;
    wait_for_executed(&executor, vec![entry.entry_id]).await;
    executor.release_one();
    wait_until(|| async { row_status(&f.pool, entry.entry_id).await.is_none() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

struct FailedTurnExecutor {
    bus: EventBus,
    records_outcome: bool,
}

#[async_trait]
impl ThreadQueueExecutor for FailedTurnExecutor {
    async fn execute(
        &self,
        entry: ExecutableEntry,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::engine::thread_events::{EventChannel, EventMeta};
        let ThreadQueueRequest::AgentChat {
            thread_id,
            event_id: Some(message_id),
            ..
        } = &entry.request
        else {
            panic!("expected an ordinary chat request");
        };
        let message_id = Uuid::parse_str(message_id).unwrap();
        if !self.records_outcome {
            return Err("provider refused the request".into());
        }
        let turn = [
            (
                ThreadEvent::MessageReceived {
                    provider: None,
                    reaction_event_id: None,
                    voice_session_id: None,
                    wake_mode: None,
                    text: "ordinary follow-up".into(),
                    user_image_hashes: vec![],
                    device_id: None,
                    image_description: None,
                    parent_thread_id: None,
                    spawning_event_id: None,
                    mode: crate::engine::thread_events::ActorMode::Human,
                    model: None,
                    reasoning_effort: None,
                    origin: None,
                },
                EventMeta {
                    event_id: Some(message_id),
                    channel: Some(EventChannel::Chat),
                    ..EventMeta::NONE
                },
            ),
            (
                ThreadEvent::ResponseFailed {
                    error: "provider refused the request".into(),
                    agent_exit: None,
                    provider_error: None,
                    spend_cap: None,
                },
                EventMeta {
                    request_event_id: Some(message_id),
                    channel: Some(EventChannel::Chat),
                    ..EventMeta::NONE
                },
            ),
        ];
        for (event, meta) in turn {
            self.bus
                .emit(BusEvent::Thread {
                    thread_id: *thread_id,
                    event,
                    meta,
                })
                .await
                .expect("chat turn emit");
        }
        Err("provider refused the request".into())
    }
}

#[tokio::test]
async fn ordinary_input_with_a_recorded_failure_completes_without_a_recovery_notice() {
    use crate::engine::event_bus::OrdinarySubmissionIntent;
    for records_outcome in [true, false] {
        let f = fixture(1).await;
        let thread = Uuid::new_v4();
        emit_message_received(&f.bus, thread).await;
        let id = Uuid::new_v4();
        let actor = MessageOrigin::Device {
            device_id: "test-device".into(),
        };
        let request: ThreadQueueRequest = serde_json::from_value(serde_json::json!({
            "type":"agent-chat", "thread_id":thread, "event_id":id,
            "message":"ordinary follow-up", "mode":"human", "origin":actor,
        }))
        .unwrap();
        let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
        let accepted = f
            .bus
            .accept_ordinary_submission(request, actor, &f.bus.input_order, None, None, intent)
            .await
            .unwrap();
        let entry = accepted.receipt.entry_id;
        let queue = queue_with_executor(
            &f.pool,
            &f.bus,
            &f.trigger_configs,
            f.workspace.path(),
            1,
            Arc::new(FailedTurnExecutor {
                bus: f.bus.clone(),
                records_outcome,
            }),
            Arc::default(),
        );
        queue.drain().await;
        wait_until(|| async { queue.state.lock().await.user_reservations.is_empty() }).await;
        let notices: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type='NotificationCreated' \
             AND payload->'data'->>'title'='Accepted input needs recovery'",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        let retained = queue
            .state
            .lock()
            .await
            .accepted_user_inputs
            .contains(&entry);
        if records_outcome {
            assert_eq!(notices, 0, "a recorded failure is not lost input");
            assert_eq!(row_status(&f.pool, entry).await, None);
            assert!(!retained);
        } else {
            assert_eq!(notices, 1, "unrecorded input still asks for recovery");
            assert!(row_status(&f.pool, entry).await.is_some());
            assert!(retained);
        }
        f.pool.close().await;
        teardown_test_db(&f.db).await;
    }
}

#[tokio::test]
async fn saved_draft_panic_before_message_recording_retains_work_for_restart() {
    let f = fixture(4).await;
    let (entry_id, _) = persisted_saved_draft(&f, false, false).await;
    let queue = queue_with_executor(
        &f.pool,
        &f.bus,
        &f.trigger_configs,
        f.workspace.path(),
        4,
        Arc::new(PanickingExecutor),
        Arc::default(),
    );
    queue.drain().await;
    assert!(awake_hold_released(entry_id).await);
    assert_eq!(
        row_status(&f.pool, entry_id).await.as_deref(),
        Some("admitted")
    );
    let (recovered, executor) = restarted_queue(&f, 4);
    recovered.recover_persisted_entries().await;
    assert_eq!(
        row_status(&f.pool, entry_id).await.as_deref(),
        Some("queued")
    );
    recovered.drain().await;
    wait_for_executed(&executor, vec![entry_id]).await;
    executor.release_one();
    wait_until(|| async { row_status(&f.pool, entry_id).await.is_none() }).await;
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

async fn awake_hold_released(entry_id: Uuid) -> bool {
    for _ in 0..100 {
        if !crate::core::keep_awake::is_held(&entry_id.to_string()) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn an_entry_keeps_the_computer_awake_until_its_work_ends() {
    let f = fixture(4).await;
    let entry = f.queue.submit(cron_request("trig-awake"), None).await;
    assert!(entry.admitted);
    assert!(crate::core::keep_awake::is_held(
        &entry.entry_id.to_string()
    ));

    f.executor.release_one();
    assert!(
        awake_hold_released(entry.entry_id).await,
        "the hold outlived the work"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn an_entry_whose_work_panics_releases_its_hold() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let trigger_configs = Arc::new(std::sync::RwLock::new(HashMap::new()));
    let workspace = tempfile::tempdir().expect("temp workspace");
    let queue = queue_with_executor(
        &pool,
        &bus,
        &trigger_configs,
        workspace.path(),
        4,
        Arc::new(PanickingExecutor),
        Arc::default(),
    );
    let entry = queue.submit(cron_request("trig-panic"), None).await;
    assert!(entry.admitted);
    assert!(
        awake_hold_released(entry.entry_id).await,
        "a panic leaked the hold"
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_trigger_fire_queued_before_shutdown_waits_for_the_next_engine() {
    let f = fixture(1).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));

    let blocker = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let fire = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(blocker.admitted);
    assert!(!fire.admitted, "the pool is full, so the fire queues");

    f.shutting_down.store(true, Ordering::SeqCst);
    f.executor.release_one();
    blocker.completion.await.expect("blocker completes");
    f.queue.drain().await;
    let pool = f.pool.clone();
    let blocker_id = blocker.entry_id;
    wait_until(|| {
        let pool = pool.clone();
        async move { row_status(&pool, blocker_id).await.is_none() }
    })
    .await;

    assert_eq!(
        f.executor.executed_ids(),
        vec![blocker.entry_id],
        "a trigger fire must not start on an engine that is shutting down"
    );
    assert_eq!(
        row_status(&f.pool, fire.entry_id).await.as_deref(),
        Some("queued"),
        "the fire stays queued for the next engine"
    );

    let (next, next_executor) = restarted_queue(&f, 1);
    next.recover_persisted_entries().await;
    next.drain().await;
    wait_for_executed(&next_executor, vec![fire.entry_id]).await;

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_trigger_fire_submitted_during_shutdown_is_queued_not_started() {
    let f = fixture(4).await;
    for id in ["trig-cron", "trig-event"] {
        f.trigger_configs
            .write()
            .unwrap()
            .insert(id.to_string(), test_trigger_config(id));
    }
    f.shutting_down.store(true, Ordering::SeqCst);

    let cron = f.queue.submit(cron_request("trig-cron"), None).await;
    let event = f
        .queue
        .submit(event_trigger_request("trig-event"), None)
        .await;

    for (kind, outcome) in [("cron", &cron), ("event-trigger", &event)] {
        assert!(!outcome.admitted, "a {kind} fire must not admit");
        assert_eq!(
            row_status(&f.pool, outcome.entry_id).await.as_deref(),
            Some("queued"),
            "the {kind} fire is kept for the next engine"
        );
    }
    assert!(f.executor.executed_ids().is_empty());

    let again = f.queue.submit(cron_request("trig-cron"), None).await;
    assert!(again.coalesced);
    assert_eq!(cron_row_count(&f.pool, "trig-cron").await, 1);

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn a_spawn_still_admits_during_shutdown() {
    let f = fixture(4).await;
    f.shutting_down.store(true, Ordering::SeqCst);

    let spawn = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    assert!(
        spawn.admitted,
        "only trigger fires are held; spawn kinds keep their own rules"
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn run_now_does_not_start_a_held_trigger_fire() {
    let f = fixture(1).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".to_string(), test_trigger_config("trig-a"));
    let blocker = f
        .queue
        .submit(sub_thread_request(Uuid::new_v4()), None)
        .await;
    let fire = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(blocker.admitted);
    assert!(!fire.admitted);

    f.shutting_down.store(true, Ordering::SeqCst);
    assert!(
        f.queue.run_now(fire.entry_id, None).await.is_err(),
        "Run now must not start a trigger fire on an engine that is leaving"
    );
    assert_eq!(f.executor.executed_ids(), vec![blocker.entry_id]);
    assert_eq!(
        row_status(&f.pool, fire.entry_id).await.as_deref(),
        Some("queued")
    );

    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn boot_holds_trigger_admission_across_submit_drain_hints_and_run_now() {
    let f = fixture(1).await;
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".into(), test_trigger_config("trig-a"));
    f.queue.begin_boot_recovery();
    let fire = f.queue.submit(cron_request("trig-a"), None).await;
    assert!(!fire.admitted);
    f.queue.occupancy_moved().await;
    f.queue.drain().await;
    assert!(f.queue.run_now(fire.entry_id, None).await.is_err());
    assert!(f.executor.executed_ids().is_empty());
    assert_eq!(
        row_status(&f.pool, fire.entry_id).await.as_deref(),
        Some("queued")
    );
    f.queue.start_draining();
    wait_until(|| {
        let executor = f.executor.clone();
        async move { !executor.executed_ids().is_empty() }
    })
    .await;
    assert_eq!(f.executor.executed_ids(), vec![fire.entry_id]);
    f.executor.release_one();
    fire.completion.await.unwrap();
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn boot_retry_persistence_failure_never_publishes_an_in_memory_entry() {
    let f = fixture(1).await;
    f.pool.close().await;
    assert!(f
        .queue
        .submit_boot_retry(cron_request("trig-a"))
        .await
        .is_err());
    assert!(f.queue.state.lock().await.queued.is_empty());
    assert!(f.executor.executed_ids().is_empty());
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn boot_retry_respects_the_existing_event_backlog_overflow_policy() {
    let f = fixture(1).await;
    f.queue.begin_boot_recovery();
    let mut policy = f.queue.policy().await;
    policy.max_queued_per_trigger = 1;
    policy.overflow = OverflowPolicy::DropOldest;
    f.queue.set_policy(policy, None).await.unwrap();
    let oldest = f
        .queue
        .submit_boot_retry(event_trigger_request("trig-a"))
        .await
        .unwrap()
        .unwrap();
    let retry = f
        .queue
        .submit_boot_retry(event_trigger_request("trig-a"))
        .await
        .unwrap()
        .unwrap();
    assert!(row_status(&f.pool, oldest).await.is_none());
    assert_eq!(row_status(&f.pool, retry).await.as_deref(), Some("queued"));
    assert!(f.executor.executed_ids().is_empty());
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn expired_retry_is_dropped_once_and_opens_the_cut_thread() {
    let f = fixture(1).await;
    f.queue.begin_boot_recovery();
    let cut_thread = Uuid::new_v4();
    for seconds in [-60, 0, 60] {
        let deadline = sqlx::query_scalar("SELECT now() + make_interval(secs => $1)")
            .bind(seconds as f64)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        let request = ThreadQueueRequest::Cron {
            trigger_id: format!("trig-{seconds}"),
            retry_of: Some(crate::engine::thread_events::RetryOf {
                thread_id: cut_thread,
                deadline,
            }),
        };
        let entry = f
            .queue
            .submit_boot_retry(request.clone())
            .await
            .unwrap()
            .unwrap();
        let expired = f
            .queue
            .drop_retry_if_expired(entry, &request)
            .await
            .unwrap();
        assert_eq!(expired, seconds <= 0, "at the deadline is already expired");
        if expired {
            assert_eq!(
                dropped_reason(&f.pool, entry).await.as_deref(),
                Some("retry-deadline-passed")
            );
            f.queue
                .drop_retry_if_expired(entry, &request)
                .await
                .unwrap();
        } else {
            f.queue.emit_dropped(entry, "test cleanup", None).await;
        }
    }
    let notices: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = 'NotificationCreated'",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(notices.len(), 2, "one notification for each expired entry");
    for notice in notices {
        assert_eq!(notice["thread_id"], cut_thread.to_string());
        assert_eq!(notice["tap"]["to"]["id"], cut_thread.to_string());
        assert_eq!(notice["tap"]["to"]["target"], "thread");
    }
    assert!(f.executor.executed_ids().is_empty());
    let started: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'TriggerStarted'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(started, 0);
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn queued_retry_reloads_with_provenance_unchanged() {
    let f = fixture(1).await;
    f.queue.begin_boot_recovery();
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".into(), test_trigger_config("trig-a"));
    let mut request = event_trigger_request("trig-a");
    if let ThreadQueueRequest::EventTrigger { retry_of, .. } = &mut request {
        *retry_of = Some(crate::engine::thread_events::RetryOf {
            thread_id: Uuid::new_v4(),
            deadline: Utc::now()
                + chrono::Duration::seconds(crate::scheduler::cut_fires::FIRE_RETRY_WINDOW_SECS),
        });
    }
    let id = f
        .queue
        .submit_boot_retry(request.clone())
        .await
        .unwrap()
        .unwrap();
    let (restarted, executor) = restarted_queue(&f, 1);
    restarted.begin_boot_recovery();
    restarted.recover_persisted_entries().await;
    let state = restarted.state.lock().await;
    assert_eq!(state.queued.len(), 1);
    assert_eq!(state.queued[0].id, id);
    assert_eq!(
        serde_json::to_value(&state.queued[0].request).unwrap(),
        serde_json::to_value(request).unwrap()
    );
    assert_eq!(entry_event_count(&f.pool, id, "ThreadQueued").await, 1);
    drop(state);
    restarted.start_draining();
    wait_for_executed(&executor, vec![id]).await;
    executor.release_one();
    wait_until(|| async { row_status(&f.pool, id).await.is_none() }).await;
    assert_eq!(
        entry_event_count(&f.pool, id, "ThreadQueueCompleted").await,
        1
    );
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn admitted_script_requeues_once_then_drops_and_notifies_once() {
    let f = fixture(1).await;
    let id = emit_cron_queued(&f.bus, "trig-a", true).await;
    let (second, _) = restarted_queue(&f, 1);
    second.recover_persisted_entries().await;
    assert_eq!(row_status(&f.pool, id).await.as_deref(), Some("queued"));
    assert_eq!(entry_event_count(&f.pool, id, "ThreadQueued").await, 2);
    let (third, _) = restarted_queue(&f, 1);
    third.recover_persisted_entries().await;
    assert_eq!(entry_event_count(&f.pool, id, "ThreadQueued").await, 2);
    f.bus
        .emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
            entry_id: id,
            thread_id: None,
            actor: None,
        }))
        .await
        .unwrap();
    for _ in 0..2 {
        let (next, _) = restarted_queue(&f, 1);
        next.recover_persisted_entries().await;
        assert!(next.state.lock().await.queued.is_empty());
    }
    assert_eq!(
        dropped_reason(&f.pool, id).await.as_deref(),
        Some("requeue-cut-again")
    );
    assert_eq!(
        entry_event_count(&f.pool, id, "ThreadQueueDropped").await,
        1
    );
    assert_eq!(entry_event_count(&f.pool, id, "ThreadQueued").await, 2);
    let notices: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'NotificationCreated'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(notices, 1);
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

async fn dropped_reason(pool: &sqlx::PgPool, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT payload->'data'->>'reason' FROM events WHERE event_type = 'ThreadQueueDropped' AND payload->'data'->>'entry_id' = $1 ORDER BY sequence DESC LIMIT 1")
        .bind(id.to_string()).fetch_optional(pool).await.unwrap()
}

#[tokio::test]
async fn expired_retry_is_never_dispatched_after_reload() {
    let f = fixture(1).await;
    f.queue.begin_boot_recovery();
    f.trigger_configs
        .write()
        .unwrap()
        .insert("trig-a".into(), test_trigger_config("trig-a"));
    let request = ThreadQueueRequest::Cron {
        trigger_id: "trig-a".into(),
        retry_of: Some(crate::engine::thread_events::RetryOf {
            thread_id: Uuid::new_v4(),
            deadline: sqlx::query_scalar("SELECT now()")
                .fetch_one(&f.pool)
                .await
                .unwrap(),
        }),
    };
    let id = f.queue.submit_boot_retry(request).await.unwrap().unwrap();
    let (next, executor) = restarted_queue(&f, 1);
    next.begin_boot_recovery();
    next.recover_persisted_entries().await;
    next.start_draining();
    wait_until(|| async { row_status(&f.pool, id).await.is_none() }).await;
    assert_eq!(
        dropped_reason(&f.pool, id).await.as_deref(),
        Some("retry-deadline-passed")
    );
    assert!(executor.executed_ids().is_empty());
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn recovery_finishes_an_expired_requeued_retry_after_notification_before_drop_crash() {
    let f = fixture(1).await;
    let id = Uuid::new_v4();
    let request = ThreadQueueRequest::Cron {
        trigger_id: "trig-a".into(),
        retry_of: Some(crate::engine::thread_events::RetryOf {
            thread_id: Uuid::new_v4(),
            deadline: sqlx::query_scalar("SELECT now()")
                .fetch_one(&f.pool)
                .await
                .unwrap(),
        }),
    };
    f.bus
        .emit(BusEvent::System(SystemEvent::ThreadQueued {
            entry_id: id,
            kind: ThreadQueueKind::Cron,
            trigger_id: Some("trig-a".into()),
            trigger_name: Some("Report".into()),
            thread_id: None,
            summary: "Report".into(),
            request: serde_json::to_value(&request).unwrap(),
            requeued: true,
            actor: None,
        }))
        .await
        .unwrap();
    f.bus
        .emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
            entry_id: id,
            thread_id: None,
            actor: None,
        }))
        .await
        .unwrap();
    sqlx::raw_sql("CREATE FUNCTION fail_retry_drop_for_test() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.event_type = 'ThreadQueueDropped' THEN RAISE EXCEPTION 'simulated crash before drop';
        END IF; RETURN NEW; END $$;
        CREATE TRIGGER fail_retry_drop_for_test BEFORE INSERT ON events
        FOR EACH ROW EXECUTE FUNCTION fail_retry_drop_for_test();")
        .execute(&f.pool).await.unwrap();
    assert!(f.queue.drop_retry_if_expired(id, &request).await.is_err());
    assert_eq!(row_status(&f.pool, id).await.as_deref(), Some("admitted"));
    sqlx::raw_sql("DROP TRIGGER fail_retry_drop_for_test ON events; DROP FUNCTION fail_retry_drop_for_test();")
        .execute(&f.pool).await.unwrap();
    for _ in 0..2 {
        let (next, _) = restarted_queue(&f, 1);
        next.recover_persisted_entries().await;
        assert!(next.state.lock().await.queued.is_empty());
    }
    assert_eq!(
        dropped_reason(&f.pool, id).await.as_deref(),
        Some("retry-deadline-passed")
    );
    assert_eq!(
        entry_event_count(&f.pool, id, "ThreadQueueDropped").await,
        1
    );
    let notices: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = 'NotificationCreated'",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["title"], "Report: run interrupted");
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn restored_queue_drops_archived_entries_and_preserves_new_work_on_every_boot() {
    let f = fixture(1).await;
    let old = emit_cron_queued(&f.bus, "trig-old", false).await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, $2, now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).bind("20261031T120000Z-0123456789abcdef")
        .execute(&f.pool).await.unwrap();
    let new = emit_cron_queued(&f.bus, "trig-new", false).await;
    sqlx::query("UPDATE thread_queue SET sequence = sequence + 1000000")
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 0..2 {
        let (next, _) = restarted_queue(&f, 1);
        next.recover_persisted_entries().await;
        assert_eq!(row_status(&f.pool, old).await, None);
        let state = next.state.lock().await;
        assert_eq!(state.queued.len(), 1);
        assert_eq!(state.queued[0].id, new);
    }
    assert_eq!(
        dropped_reason(&f.pool, old).await.as_deref(),
        Some("snapshot-restored")
    );
    assert_eq!(
        entry_event_count(&f.pool, old, "ThreadQueueDropped").await,
        1
    );
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn restored_queue_refuses_missing_provenance_and_late_requeues() {
    let f = fixture(1).await;
    let old = emit_cron_queued(&f.bus, "trig-old", true).await;
    let missing = emit_cron_queued(&f.bus, "trig-missing", false).await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, $2, now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).bind(crate::core::snapshot::handle::Handle::generate().as_str())
        .execute(&f.pool).await.unwrap();
    let archived: serde_json::Value = sqlx::query_scalar("SELECT payload FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->>'entry_id' = $1")
        .bind(old.to_string()).fetch_one(&f.pool).await.unwrap();
    let mut event: SystemEvent = serde_json::from_value(archived).unwrap();
    if let SystemEvent::ThreadQueued { requeued, .. } = &mut event {
        *requeued = true;
    }
    f.bus.emit(BusEvent::System(event)).await.unwrap();
    sqlx::query("DELETE FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->>'entry_id' = $1")
        .bind(missing.to_string()).execute(&f.pool).await.unwrap();
    let (next, _) = restarted_queue(&f, 1);
    next.recover_persisted_entries().await;
    assert!(next.state.lock().await.queued.is_empty());
    for id in [old, missing] {
        assert_eq!(row_status(&f.pool, id).await, None);
        assert_eq!(
            dropped_reason(&f.pool, id).await.as_deref(),
            Some("snapshot-restored")
        );
    }
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn restored_queue_cancellation_failure_never_admits_archived_work() {
    let f = fixture(1).await;
    let old = emit_cron_queued(&f.bus, "trig-old", true).await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, $2, now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).bind(crate::core::snapshot::handle::Handle::generate().as_str())
        .execute(&f.pool).await.unwrap();
    crate::test_support::refuse_event_type(&f.pool, "ThreadQueueDropped").await;
    for _ in 0..2 {
        let (next, _) = restarted_queue(&f, 1);
        next.recover_persisted_entries().await;
        assert!(next.state.lock().await.queued.is_empty());
        assert_eq!(row_status(&f.pool, old).await.as_deref(), Some("admitted"));
    }
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&f.pool)
        .await
        .unwrap();
    let (next, _) = restarted_queue(&f, 1);
    next.recover_persisted_entries().await;
    assert!(next.state.lock().await.queued.is_empty());
    assert_eq!(row_status(&f.pool, old).await, None);
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}

#[tokio::test]
async fn queue_recovery_batches_history_without_changing_rows() {
    let f = fixture(1).await;
    let archived = emit_cron_queued(&f.bus, "trig-old", true).await;
    let missing = emit_cron_queued(&f.bus, "trig-missing", false).await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, $2, now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4())
        .bind(crate::core::snapshot::handle::Handle::generate().as_str())
        .execute(&f.pool)
        .await
        .unwrap();
    let fresh = emit_cron_queued(&f.bus, "trig-new", false).await;
    let draft = emit_cron_queued(&f.bus, "trig-draft", false).await;
    sqlx::raw_sql("DELETE FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->>'entry_id' IN (SELECT id::text FROM thread_queue WHERE trigger_id IN ('trig-draft', 'trig-missing'))")
        .execute(&f.pool).await.unwrap();
    let requeued_event = SystemEvent::ThreadQueued {
        entry_id: archived,
        kind: ThreadQueueKind::Cron,
        trigger_id: Some("trig-old".to_string()),
        trigger_name: Some("Trigger trig-old".to_string()),
        thread_id: None,
        summary: "trig-old (requeued)".to_string(),
        request: serde_json::to_value(cron_request("trig-old")).expect("serialize cron request"),
        requeued: true,
        actor: None,
    };
    assert_eq!(requeued_event.aggregate(), "thread_queue");
    assert_eq!(requeued_event.aggregate_id(), archived.to_string());
    f.bus
        .emit(BusEvent::System(requeued_event))
        .await
        .expect("requeued ThreadQueued emit");
    let mut accepted = Uuid::nil();
    for (kind, data) in [
        (
            "OrdinarySubmissionAccepted",
            serde_json::json!({"entry_id": fresh, "request": {"first": true}}),
        ),
        (
            "OrdinarySubmissionAccepted",
            serde_json::json!({"entry_id": fresh, "request": {"first": false}}),
        ),
        (
            "DraftSubmissionAccepted",
            serde_json::json!({"receipt": {"queue_entry_id": draft}, "request": {"draft": true}}),
        ),
    ] {
        accepted = sqlx::query_scalar("INSERT INTO events (id, aggregate, aggregate_id, event_type, payload) VALUES (gen_random_uuid(), 'system', 'fixture', $1, jsonb_build_object('data', $2::jsonb)) RETURNING id")
            .bind(kind).bind(data).fetch_one(&f.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO draft_submissions (retry_key, thread_id, revision, epoch, event_id, queue_entry_id) VALUES (gen_random_uuid(), gen_random_uuid(), 0, 0, $1, $2)")
        .bind(accepted).bind(draft).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload)
         SELECT gen_random_uuid(), 'thread_queue', entry_id::text, 'ThreadQueued',
                jsonb_build_object('data', jsonb_build_object('entry_id', entry_id))
         FROM (SELECT gen_random_uuid() AS entry_id FROM generate_series(1, 2000)) s",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::raw_sql("ANALYZE events; ANALYZE thread_queue;")
        .execute(&f.pool)
        .await
        .unwrap();

    let load = |sql| format!("SELECT to_jsonb(r) FROM ({sql}) r");
    let legacy: Vec<serde_json::Value> = sqlx::query_scalar(&load(LEGACY_QUEUE_RECOVERY_SQL))
        .fetch_all(&f.pool)
        .await
        .unwrap();
    let actual: Vec<serde_json::Value> = sqlx::query_scalar(&load(QUEUE_RECOVERY_SQL))
        .fetch_all(&f.pool)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {QUEUE_RECOVERY_SQL}"))
        .fetch_all(&f.pool)
        .await
        .unwrap();
    f.pool.close().await;
    teardown_test_db(&f.db).await;

    assert_eq!(actual, legacy);
    assert_eq!(actual.len(), 4);
    for (row, id) in actual.iter().zip([archived, missing, fresh, draft]) {
        assert_eq!(row["id"], serde_json::json!(id));
    }
    assert_eq!(actual[0]["requeued"], true);
    assert_eq!(actual[0]["archived"], true);
    assert_eq!(actual[1]["archived"], true);
    assert_eq!(actual[2]["archived"], false);
    assert_eq!(actual[2]["ordinary_request"]["first"], true);
    assert_eq!(actual[3]["archived"], false);
    assert_eq!(actual[3]["saved_request"]["draft"], true);
    assert!(
        !plan.iter().any(|line| line.contains("SubPlan")),
        "{plan:#?}"
    );
    assert!(
        plan.iter().any(|line| {
            line.contains("idx_events_aggregate_aggregate_id_seq")
                || line.contains("idx_events_aggregate_id")
        }),
        "expected ThreadQueued branch to probe events by aggregate_id index: {plan:#?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("Seq Scan on events")),
        "unexpected Seq Scan on events: {plan:#?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.contains("Index Cond:") && line.contains("ThreadQueued")),
        "ThreadQueued should not be scanned via event_type index: {plan:#?}"
    );
}

const LEGACY_QUEUE_RECOVERY_SQL: &str = "
    SELECT q.id, q.kind, q.trigger_id, q.trigger_name, q.thread_id, q.summary,
           q.request, q.status, q.queued_at, COALESCE((SELECT
             (e.payload->'data'->>'requeued')::boolean FROM events e
             WHERE e.event_type = 'ThreadQueued' AND e.payload->'data'->>'entry_id' = q.id::text
             ORDER BY e.sequence DESC LIMIT 1), false) AS requeued,
           EXISTS (SELECT 1 FROM snapshot_restore_boundary b WHERE b.singleton AND
             NOT EXISTS (SELECT 1 FROM events origin WHERE origin.event_type IN ('ThreadQueued','DraftSubmissionAccepted','OrdinarySubmissionAccepted')
               AND COALESCE(origin.payload->'data'->>'entry_id',
                   origin.payload->'data'->'receipt'->>'queue_entry_id') = q.id::text
               GROUP BY COALESCE(origin.payload->'data'->>'entry_id',
                   origin.payload->'data'->'receipt'->>'queue_entry_id')
               HAVING MIN(origin.sequence) > b.event_sequence)) AS archived,
           d.event_id AS saved_event_id, d.thread_id AS saved_thread_id,
           accepted.payload->'data'->'request' AS saved_request,
           (d.event_id IS NOT NULL OR EXISTS (SELECT 1 FROM events ordinary
             WHERE ordinary.event_type='OrdinarySubmissionAccepted'
             AND ordinary.payload->'data'->>'entry_id'=q.id::text)) AS accepted_input,
           EXISTS (SELECT 1 FROM events ordinary WHERE ordinary.event_type='OrdinarySubmissionAccepted'
             AND ordinary.payload->'data'->>'entry_id'=q.id::text) AS ordinary_input,
           (SELECT ordinary.payload->'data'->'request' FROM events ordinary
             WHERE ordinary.event_type='OrdinarySubmissionAccepted' AND ordinary.payload->'data'->>'entry_id'=q.id::text
             ORDER BY ordinary.sequence LIMIT 1) AS ordinary_request
    FROM thread_queue q LEFT JOIN draft_submissions d ON d.queue_entry_id=q.id
    LEFT JOIN events accepted ON accepted.id=d.event_id ORDER BY q.sequence";

#[tokio::test]
async fn queue_recovery_refuses_an_unreadable_restore_boundary() {
    let f = fixture(1).await;
    let id = emit_cron_queued(&f.bus, "trig-a", false).await;
    sqlx::query("ALTER TABLE snapshot_restore_boundary RENAME TO unavailable_restore_boundary")
        .execute(&f.pool)
        .await
        .unwrap();
    let (next, _) = restarted_queue(&f, 1);
    next.recover_persisted_entries().await;
    assert!(next.state.lock().await.queued.is_empty());
    assert_eq!(row_status(&f.pool, id).await.as_deref(), Some("queued"));
    sqlx::query("ALTER TABLE unavailable_restore_boundary RENAME TO snapshot_restore_boundary")
        .execute(&f.pool)
        .await
        .unwrap();
    next.recover_persisted_entries().await;
    assert_eq!(next.state.lock().await.queued[0].id, id);
    f.pool.close().await;
    teardown_test_db(&f.db).await;
}
