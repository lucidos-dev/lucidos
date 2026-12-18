use super::super::*;
use super::*;
use crate::engine::thread_events::{EngineReason, EventWaitOutcome, HoldLiftCause};

async fn emit_question(bus: &EventBus, thread_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: "tu-1".into(),
            batch: None,
            cc_session_id: String::new(),
            question: "How should I handle the proxy timeout?".into(),
            options: vec![],
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

async fn emit_delivery_anchor(bus: &EventBus, thread_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::PromptInjected {
            text: "An event you subscribed to has arrived".into(),
            mode: ActorMode::Agent,
            origin: None,
            injected_message_id: None,
            delivered_event_id: Some(Uuid::new_v4()),
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

async fn read_status(pool: &PgPool, thread_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_delivery_keeps_a_thread_waiting_for_its_answer() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    emit_thread_message(&bus, thread_id, None, "run the loop").await;
    emit_question(&bus, thread_id).await;
    emit_delivery_anchor(&bus, thread_id).await;

    assert_eq!(
        read_status(&pool, thread_id).await,
        "waiting_for_user_answer",
        "the delivery waits behind the answer, so the question still needs \
         the user: `running` would put out its needs-attention badge"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_delivery_wakes_an_idle_thread() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    emit_thread_message(&bus, thread_id, None, "run the loop").await;
    sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();
    emit_delivery_anchor(&bus, thread_id).await;

    assert_eq!(read_status(&pool, thread_id).await, "running");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn emit_event_wait_delivery_anchor(bus: &EventBus, thread_id: Uuid) -> Uuid {
    let anchor_id = Uuid::new_v4();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::PromptInjected {
            text: "An event you subscribed to has arrived".into(),
            mode: ActorMode::Agent,
            origin: Some(MessageOrigin::Engine {
                reason: EngineReason::EventWait {
                    outcome: EventWaitOutcome::Delivered,
                    wait_reason: "tests to finish".into(),
                    watched: vec!["BackgroundBashCompleted".into()],
                },
            }),
            injected_message_id: None,
            delivered_event_id: Some(Uuid::new_v4()),
        },
        meta: EventMeta {
            event_id: Some(anchor_id),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    anchor_id
}

#[tokio::test]
async fn a_delivery_keeps_a_stopped_thread_idle() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    emit_thread_message(&bus, thread_id, None, "run the loop").await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ResponseCanceled {
            cause: CancelCause::UserStop,
            text: String::new(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
        meta: EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })),
    })
    .await
    .unwrap();
    assert_eq!(read_status(&pool, thread_id).await, "idle");

    emit_event_wait_delivery_anchor(&bus, thread_id).await;

    assert_eq!(
        read_status(&pool, thread_id).await,
        "idle",
        "reenter_from_wait holds event-wait deliveries on a stopped thread, \
         so the projection must not flip status to running"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_delivery_keeps_a_held_thread_idle_and_chat_resume_flips_running() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let hold_id = Uuid::new_v4();

    emit_thread_message(&bus, thread_id, None, "run the loop").await;
    sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ThreadHoldPlaced {
            reason: "paused for later".into(),
            hold_id,
            root_thread_id: thread_id,
        },
        meta: EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })),
    })
    .await
    .unwrap();

    let anchor_id = emit_event_wait_delivery_anchor(&bus, thread_id).await;
    assert_eq!(
        read_status(&pool, thread_id).await,
        "idle",
        "reenter_from_wait holds event-wait deliveries on a held thread"
    );

    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ThreadHoldLifted {
            hold_id,
            cause: HoldLiftCause::Resume,
        },
        meta: EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })),
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ChatTurnSettingsResolved {
            model: "test-model".into(),
            reasoning_effort: None,
            provider: None,
        },
        meta: EventMeta {
            request_event_id: Some(anchor_id),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();

    assert_eq!(
        read_status(&pool, thread_id).await,
        "running",
        "when Resume later starts the held event-wait turn on a chat thread, \
         ChatTurnSettingsResolved moves status to running"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn resumed_held_event_wait_on_fresh_coding_agent_session_flips_status_to_running() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let hold_id = Uuid::new_v4();

    emit_thread_message(&bus, thread_id, None, "run the loop").await;
    sqlx::query(
        "UPDATE thread_summaries SET status = 'idle', is_coding_agent = TRUE, source = 'claude_code' WHERE thread_id = $1",
    )
    .bind(thread_id)
    .execute(&pool)
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ThreadHoldPlaced {
            reason: "paused by owner".into(),
            hold_id,
            root_thread_id: thread_id,
        },
        meta: EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })),
    })
    .await
    .unwrap();

    let anchor_id = emit_event_wait_delivery_anchor(&bus, thread_id).await;
    assert_eq!(read_status(&pool, thread_id).await, "idle");

    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ThreadHoldLifted {
            hold_id,
            cause: HoldLiftCause::Resume,
        },
        meta: EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })),
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::CodingAgentInputRead {
            input_event_id: anchor_id,
            started_turn: false,
            verbatim: false,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();

    assert_eq!(
        read_status(&pool, thread_id).await,
        "running",
        "when Resume spawns a fresh coding-agent session for a held event-wait, \
         CodingAgentInputRead(started_turn=false) moves status to running"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}
