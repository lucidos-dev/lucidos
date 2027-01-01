use super::*;
use crate::engine::event_bus::BusEvent;
use crate::engine::permission::menu::{
    ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL, DONT_ALLOW_LABEL,
};
use crate::engine::permission::{Action, Holder, Lifetime};
use crate::engine::start_failure::awaits_owner;
use crate::engine::thread_events::SpawnVerdict;
use crate::engine::thread_events::ThreadEvent;
use crate::test_support::{
    boot_mock_engine, run_on_engine_runtime, setup_test_db, teardown_test_db,
};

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

async fn count(engine: &LucidosEngine, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(engine.pool())
        .await
        .unwrap()
}

#[test]
fn the_card_offers_both_remember_choices_and_names_the_pairing() {
    let thread_id = Uuid::new_v4();
    let pairing = RemoteStartAsk {
        pairing_id: "pairing-1".into(),
        pairing_label: "Laptop".into(),
    };
    let card = card(thread_id, &pairing);
    assert_eq!(card.action, Action::StartRemoteThread);
    assert!(card.question.contains("\u{201c}Laptop\u{201d}"));
    let choices: Vec<_> = card
        .options
        .iter()
        .map(|o| (o.label.as_str(), o.choice.clone()))
        .collect();
    assert_eq!(
        choices,
        vec![
            (
                ALLOW_ONCE_LABEL,
                PermissionChoice::grant(Lifetime::Once, Holder::Thread { thread_id })
            ),
            (
                ALWAYS_ALLOW_LABEL,
                PermissionChoice::grant(Lifetime::Standing, Holder::Workspace)
            ),
            (ALWAYS_DENY_LABEL, PermissionChoice::RefuseStanding),
            (DONT_ALLOW_LABEL, PermissionChoice::Refuse),
        ]
    );
}

#[tokio::test]
async fn an_unreadable_start_state_holds_the_spend() {
    let (pool, db) = setup_test_db().await;
    pool.close().await;
    assert!(spend_is_held(&pool, Uuid::new_v4(), None).await);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unrecorded_first_message_holds_the_spend_only_when_its_origin_asks() {
    let (pool, db) = setup_test_db().await;
    let thread_id = Uuid::new_v4();
    let device = MessageOrigin::Device {
        device_id: "d1".into(),
    };
    assert!(spend_is_held(&pool, thread_id, Some(&ask_origin())).await);
    assert!(!spend_is_held(&pool, thread_id, Some(&device)).await);
    assert!(!spend_is_held(&pool, thread_id, None).await);

    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id) \
         VALUES ($1, 'thread', $2, 'MessageReceived', $3, NOW(), $2::uuid)",
    )
    .bind(Uuid::new_v4())
    .bind(thread_id.to_string())
    .bind(serde_json::json!({ "origin": device }))
    .execute(&pool)
    .await
    .expect("record a first message that is no Ask start");
    assert!(!spend_is_held(&pool, thread_id, Some(&ask_origin())).await);
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn an_ask_start_parks_a_coding_agent_run_at_the_spawn_gate() {
    use crate::engine::agent_session::spawn_gate::SpawnGateExt;

    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();
    let mut message = crate::test_support::message_received(MESSAGE);
    if let ThreadEvent::MessageReceived { origin, .. } = &mut message {
        *origin = Some(ask_origin());
    }
    let origin_id = engine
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
        .expect("the start message is recorded")
        .event_id;

    let error = engine
        .gate_coding_agent_spawn(thread_id, origin_id)
        .await
        .expect_err("an Ask start never starts a coding agent before the owner allows it");
    assert!(awaits_owner(error.as_ref()), "{error}");
    assert_eq!(count(&engine, thread_id, "UserQuestionAsked").await, 1);
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[test]
fn an_ask_start_parks_a_coding_agent_run_before_any_process_starts() {
    run_on_engine_runtime(
        "engine::agent_session::spawn_gate::remote_start::tests::an_ask_start_parks_a_coding_agent_run_before_any_process_starts",
        an_ask_start_parks_a_coding_agent_run_at_the_spawn_gate,
    );
}
