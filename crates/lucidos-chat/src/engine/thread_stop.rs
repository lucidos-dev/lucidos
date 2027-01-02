#![cfg(any(test, feature = "test-support"))]

pub use lucidos_engine::engine::thread_stop::*;
use uuid::Uuid;

#[cfg(test)]
#[path = "thread_stop_tests.rs"]
pub mod tests;

#[cfg(feature = "test-support")]
pub async fn engine_reentries_never_start_a_turn_on_either_stopped_lane_case(
    engine: std::sync::Arc<crate::engine::LucidosEngine>,
) {
    use crate::engine::chat::process::{ChatProcessExt, OrphanLane};
    use crate::engine::chat::rerun::RerunExt;
    use crate::engine::event_bus::EventBus;
    use crate::engine::thread_events::{
        ActorMode, CancelCause, EventMeta, MessageOrigin, ThreadEvent,
    };
    use crate::engine::PreEmittedOrigin;
    use lucidos_engine::test_support::{
        message_received, seed_chat_thread, seed_coding_thread, seed_thread_event,
    };

    async fn stop(bus: &EventBus, thread_id: Uuid) {
        crate::engine::thread_events::emit_response_canceled(
            bus,
            bus.pool(),
            thread_id,
            CancelCause::UserStop,
            String::new(),
            vec![],
            None,
            None,
            EventMeta::with_actor(Some(MessageOrigin::Device {
                device_id: "test-device".into(),
            })),
            "[ThreadStopTest] Stop",
        )
        .await;
    }

    let pool = engine.pool().clone();
    let bus = &engine.event_bus;
    for tid in [
        seed_chat_thread(bus, "hello").await,
        seed_coding_thread(bus, None).await,
    ] {
        stop(bus, tid).await;
        let fence: i64 =
            sqlx::query_scalar("SELECT max(sequence) FROM events WHERE thread_id = $1")
                .bind(tid)
                .fetch_one(&pool)
                .await
                .unwrap();
        for origin in [
            PreEmittedOrigin::WaitReentry(Uuid::new_v4()),
            PreEmittedOrigin::EngineReentry(Uuid::new_v4()),
            PreEmittedOrigin::KeepAlive(Uuid::new_v4()),
        ] {
            engine
                .process_orphan(
                    "engine wake",
                    None,
                    tid,
                    None,
                    ActorMode::Engine,
                    Some(origin),
                    OrphanLane::LucidosAgent(None),
                )
                .await
                .unwrap();
        }
        let starts: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE thread_id = $1 AND sequence > $2 AND event_type IN ('CodingAgentPromptSent','CodingAgentInputRead','ResponseGenerated')")
            .bind(tid).bind(fence).fetch_one(&pool).await.unwrap();
        assert_eq!(starts, 0);
        assert!(thread_is_stopped(&pool, tid).await);
    }
    let tid = seed_chat_thread(bus, "hello").await;
    stop(bus, tid).await;
    let mut message = message_received("parent follow-up");
    if let ThreadEvent::MessageReceived { mode, .. } = &mut message {
        *mode = ActorMode::Agent;
    }
    let anchor = seed_thread_event(bus, tid, message).await;
    engine
        .process_orphan(
            "parent follow-up",
            None,
            tid,
            None,
            ActorMode::Agent,
            Some(PreEmittedOrigin::Message(anchor)),
            OrphanLane::LucidosAgent(None),
        )
        .await
        .unwrap();
    let answers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ResponseGenerated'",
    )
    .bind(tid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(answers > 0, "the parent's follow-up must start a turn");
    assert!(
        thread_is_stopped(&pool, tid).await,
        "an agent message does not lift Stop"
    );
    let mut message = message_received("parent follow-up again");
    if let ThreadEvent::MessageReceived { mode, .. } = &mut message {
        *mode = ActorMode::Agent;
    }
    let start = seed_thread_event(bus, tid, message).await;
    crate::engine::thread_events::emit_response_aborted(
        bus,
        tid,
        crate::engine::thread_events::AbortCause::EngineShutdown,
        String::new(),
        vec![],
        None,
        None,
        EventMeta {
            request_event_id: Some(start),
            actor: Some(MessageOrigin::Device {
                device_id: "test-device".into(),
            }),
            ..EventMeta::NONE
        },
        "[ThreadStopTest] switch",
    )
    .await;
    engine
        .continue_chat(tid, None, Default::default())
        .await
        .unwrap();
    let resumed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ContinuationStarted'",
    )
    .bind(tid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(resumed, 0, "boot recovery cannot resume a stopped thread");
    let tid = seed_coding_thread(bus, None).await;
    let report = seed_thread_event(
        bus,
        tid,
        ThreadEvent::ChildThreadCompleted {
            never_started: false,
            child_terminal_event_id: None,
            child_thread_id: Uuid::new_v4(),
            child_thread_title: Some("Build".into()),
            status: crate::engine::thread_events::ChildCompletionStatus::Success,
            summary: "The child finished".into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        },
    )
    .await;
    stop(bus, tid).await;
    assert!(held_inputs(&pool, tid).await.unwrap().is_empty());
    let mut message = message_received("resume");
    if let ThreadEvent::MessageReceived { origin, .. } = &mut message {
        *origin = Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        });
    }
    let human = seed_thread_event(bus, tid, message).await;
    let mut claim = engine
        .claim_thread_for_spawn(tid, None)
        .await
        .unwrap()
        .unwrap();
    {
        let mut sessions = engine.agent_sessions.lock().await;
        let session = sessions.get_mut(&tid).unwrap();
        session
            .msg_tx
            .send(crate::engine::AgentUserInput {
                text: "resume".into(),
                images: None,
                origin_event_id: Some(human),
                kind: crate::engine::AgentInputKind::User,
                completion: None,
            })
            .unwrap();
        queue_held_inputs(session, held_inputs(&pool, tid).await.unwrap(), |_| false);
        queue_held_inputs(session, held_inputs(&pool, tid).await.unwrap(), |_| false);
    }
    assert_eq!(
        claim.entry.msg_rx.try_recv().unwrap().origin_event_id,
        Some(human)
    );
    let card = claim.entry.msg_rx.try_recv().unwrap();
    assert_eq!(card.origin_event_id, Some(report));
    assert!(card.text.contains("The child finished"));
    assert!(
        claim.entry.msg_rx.try_recv().is_err(),
        "each report queues once"
    );
    seed_thread_event(
        bus,
        tid,
        ThreadEvent::CodingAgentInputRead {
            input_event_id: report,
            started_turn: false,
            verbatim: false,
        },
    )
    .await;
    assert!(held_inputs(&pool, tid).await.unwrap().is_empty());
    drop(claim);
}
