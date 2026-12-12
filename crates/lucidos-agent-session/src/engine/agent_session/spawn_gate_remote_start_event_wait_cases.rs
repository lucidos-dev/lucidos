#![cfg(any(test, feature = "test-support"))]

use std::sync::Arc;

use uuid::Uuid;

use super::*;
use crate::engine::agent_question::{
    answer_pending_question, resolve_pending_question_as_canceled, AnswerResult,
};
use crate::engine::event_bus::BusEvent;
use crate::engine::permission::menu::{ALLOW_ONCE_LABEL, DONT_ALLOW_LABEL};
use crate::engine::start_failure::awaits_owner;
use crate::engine::thread_events::{AbortCause, AnswerKind, SpawnVerdict, ThreadEvent};

const MESSAGE: &str = "Summarise the open tickets";

fn ask_origin() -> MessageOrigin {
    MessageOrigin::Workspace {
        workspace: "source".into(),
        caller_gateway: Some("source-gateway".into()),
        routing_gateway: Some("routing-gateway".into()),
        thread_id: Some(Uuid::new_v4()),
        event_id: None,
        user_agent: None,
        mode: ActorMode::Agent,
        verdict: Some(SpawnVerdict::Allowed),
        remote_start: Some(Box::new(RemoteStartAsk {
            pairing_id: "pairing-1".into(),
            pairing_label: "Laptop".into(),
        })),
    }
}

async fn start(engine: &LucidosEngine) -> (Uuid, Uuid) {
    let thread_id = Uuid::new_v4();
    let error = engine
        .agent_host()
        .process_message_with_steps(
            engine,
            MESSAGE,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(thread_id),
            None,
            None,
            None,
            None,
            None,
            None,
            ActorMode::Agent,
            None,
            None,
            None,
            None,
            Some(ask_origin()),
            None,
            crate::engine::FollowUpUrgency::Normal,
            None,
            None,
        )
        .await
        .expect_err("an Ask start parks on its card");
    assert!(awaits_owner(error.as_ref()), "{error}");
    let origin_id = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'MessageReceived'",
    )
    .bind(thread_id)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    (thread_id, origin_id)
}

async fn count(engine: &LucidosEngine, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(engine.pool())
        .await
        .unwrap()
}

async fn wait_for(engine: &LucidosEngine, thread_id: Uuid, event_type: &str) -> Uuid {
    for _ in 0..100 {
        let anchor: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT NULLIF(payload->>'request_event_id', '')::uuid FROM events \
              WHERE thread_id = $1 AND event_type = $2 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(thread_id)
        .bind(event_type)
        .fetch_optional(engine.pool())
        .await
        .unwrap();
        if let Some(Some(anchor)) = anchor {
            return anchor;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("no {event_type} landed");
}

async fn card_option(engine: &LucidosEngine, thread_id: Uuid, label: &str) -> (String, String) {
    sqlx::query_as(
        "SELECT payload->>'tool_use_id', o->>'id' FROM events, \
                jsonb_array_elements(payload->'options') o \
          WHERE thread_id = $1 AND event_type = 'UserQuestionAsked' AND o->>'label' = $2",
    )
    .bind(thread_id)
    .bind(label)
    .fetch_one(engine.pool())
    .await
    .unwrap()
}

async fn pick(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    label: &str,
    actor: Option<MessageOrigin>,
) -> AnswerResult {
    let (card_id, option_id) = card_option(engine, thread_id, label).await;
    answer_pending_question(
        engine,
        thread_id,
        card_id,
        AnswerKind::Selected { option_id },
        actor,
    )
    .await
}

fn owner() -> Option<MessageOrigin> {
    Some(MessageOrigin::Device {
        device_id: "test-device".into(),
    })
}

async fn assert_refused(engine: &LucidosEngine, thread_id: Uuid) {
    let later = gate_remote_start(&engine.event_bus, thread_id, EventChannel::Chat)
        .await
        .expect_err("a refused start never runs");
    assert!(!awaits_owner(later.as_ref()), "{later}");
    assert_eq!(later.to_string(), START_REFUSED_ERROR);
}

pub async fn run_allow_once_runs_the_parked_turn_and_nothing_before(engine: Arc<LucidosEngine>) {
    let (thread_id, origin_id) = start(&engine).await;

    for event_type in ["ContextCaptured", "ResponseGenerated", "ResponseFailed"] {
        assert_eq!(
            count(&engine, thread_id, event_type).await,
            0,
            "{event_type}"
        );
    }
    assert_eq!(count(&engine, thread_id, "UserQuestionAsked").await, 1);

    let parked = gate_remote_start(&engine.event_bus, thread_id, EventChannel::Chat).await;
    assert!(parked.is_err_and(|e| awaits_owner(e.as_ref())));
    assert_eq!(count(&engine, thread_id, "UserQuestionAsked").await, 1);

    assert!(matches!(
        pick(&engine, thread_id, ALLOW_ONCE_LABEL, None).await,
        AnswerResult::Conflict(_)
    ));
    assert_eq!(count(&engine, thread_id, "ContextCaptured").await, 0);

    let (card_id, _) = card_option(&engine, thread_id, ALLOW_ONCE_LABEL).await;
    let typed = AnswerKind::FreeText {
        text: "what is this?".into(),
        image_hashes: vec![],
    };
    assert!(matches!(
        answer_pending_question(&engine, thread_id, card_id, typed, owner()).await,
        AnswerResult::Conflict(_)
    ));
    assert_eq!(count(&engine, thread_id, "UserQuestionAnswered").await, 0);

    assert!(matches!(
        pick(&engine, thread_id, ALLOW_ONCE_LABEL, owner()).await,
        AnswerResult::Resumed
    ));
    assert_eq!(
        wait_for(&engine, thread_id, "ResponseGenerated").await,
        origin_id,
        "the reply answers the parked message"
    );
    assert_eq!(count(&engine, thread_id, "ResponseGenerated").await, 1);
    assert!(count(&engine, thread_id, "ContextCaptured").await >= 1);
    assert_eq!(count(&engine, thread_id, "MessageReceived").await, 1);
}

pub async fn run_dont_allow_ends_the_thread_unstarted(engine: Arc<LucidosEngine>) {
    let (thread_id, origin_id) = start(&engine).await;

    assert!(matches!(
        pick(&engine, thread_id, DONT_ALLOW_LABEL, owner()).await,
        AnswerResult::Resumed
    ));
    assert_eq!(
        wait_for(&engine, thread_id, "ResponseCanceled").await,
        origin_id
    );
    let cause: String = sqlx::query_scalar(
        "SELECT payload->>'cause' FROM events WHERE thread_id = $1 \
         AND event_type = 'ResponseCanceled'",
    )
    .bind(thread_id)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    assert_eq!(cause, CancelCause::Refused.as_str());
    assert_refused(&engine, thread_id).await;
    let purposes: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT payload->>'purpose' FROM events WHERE thread_id = $1 \
         AND event_type = 'ContextCaptured' ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(engine.pool())
    .await
    .unwrap();
    assert_eq!(purposes, Vec::<Option<String>>::new());
    assert_eq!(count(&engine, thread_id, "ResponseGenerated").await, 0);
}

pub async fn run_stop_cancels_a_parked_start(engine: Arc<LucidosEngine>) {
    let (thread_id, _) = start(&engine).await;

    assert!(resolve_pending_question_as_canceled(&engine, thread_id, owner()).await);
    let answer: serde_json::Value = sqlx::query_scalar(
        "SELECT payload->'answer' FROM events WHERE thread_id = $1 \
         AND event_type = 'UserQuestionAnswered'",
    )
    .bind(thread_id)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_value::<AnswerKind>(answer).unwrap(),
        AnswerKind::Canceled
    );
    assert_refused(&engine, thread_id).await;
    assert!(spend_is_held(engine.pool(), thread_id, None).await);

    begin_allowed_starts_on_startup(&engine).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(count(&engine, thread_id, "ContextCaptured").await, 0);
    assert_eq!(count(&engine, thread_id, "ResponseGenerated").await, 0);
}

pub async fn run_an_allowed_coding_agent_start_resumes_the_coding_agent(
    engine: Arc<LucidosEngine>,
) {
    let thread_id = Uuid::new_v4();
    let mut message = lucidos_engine::test_support::message_received(MESSAGE);
    if let ThreadEvent::MessageReceived { origin, .. } = &mut message {
        *origin = Some(ask_origin());
    }
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: message,
            meta: EventMeta {
                channel: Some(EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .expect("the start message is recorded");
    let parked = gate_remote_start(&engine.event_bus, thread_id, EventChannel::CodingAgent).await;
    assert!(parked.is_err_and(|e| awaits_owner(e.as_ref())));

    assert!(matches!(
        pick(&engine, thread_id, ALLOW_ONCE_LABEL, owner()).await,
        AnswerResult::Resumed
    ));
    let mut reason: Option<String> = None;
    for _ in 0..100 {
        reason = sqlx::query_scalar(
            "SELECT payload->>'reason' FROM events \
             WHERE thread_id = $1 AND event_type = 'ContinuationRequested'",
        )
        .bind(thread_id)
        .fetch_optional(engine.pool())
        .await
        .unwrap();
        if reason.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        reason.as_deref(),
        Some(crate::engine::continuation_reason::OWNER_ALLOWED_START_REASON)
    );
    let chat_turns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 \
         AND event_type = 'ResponseGenerated' AND payload->>'channel' = 'chat'",
    )
    .bind(thread_id)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    assert_eq!(chat_turns, 0, "the start did not run as a chat turn");
}

pub async fn an_allowed_start_that_never_began_begins_at_boot_once_case(
    engine: Arc<LucidosEngine>,
) {
    let (thread_id, origin_id) = start(&engine).await;
    let (card_id, option_id) = card_option(&engine, thread_id, ALLOW_ONCE_LABEL).await;
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAnswered {
                compose: None,
                tool_use_id: card_id,
                answer: AnswerKind::Selected { option_id },
                quiet: true,
            },
            meta: EventMeta::with_actor(owner()),
        })
        .await
        .unwrap();
    crate::engine::thread_events::emit_response_aborted(
        &engine.event_bus,
        thread_id,
        AbortCause::RecoveryAfterRestart,
        String::new(),
        vec![],
        None,
        None,
        EventMeta {
            request_event_id: Some(origin_id),
            ..EventMeta::NONE
        },
        "[Test] ResponseAborted",
    )
    .await;
    assert_eq!(count(&engine, thread_id, "ContextCaptured").await, 0);

    begin_allowed_starts_on_startup(&engine).await;
    assert_eq!(
        wait_for(&engine, thread_id, "ResponseGenerated").await,
        origin_id,
        "the reply answers the parked message"
    );

    begin_allowed_starts_on_startup(&engine).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(count(&engine, thread_id, "ResponseGenerated").await, 1);
}
