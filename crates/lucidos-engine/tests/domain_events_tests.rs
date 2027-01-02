use lucidos_engine::core::event_subscription::{condition, matchable_system_payload};
use lucidos_engine::engine::event_bus::SystemEvent;
use lucidos_engine::engine::thread_events::{ActorMode, MessageOrigin};
use serde_json::json;

fn matches_device(payload: &serde_json::Value) -> bool {
    condition::evaluate(Some(&json!({"actor.kind": "device"})), payload)
}

fn forged_device_payload() -> serde_json::Value {
    json!({
        "summary": "stamp the film script",
        "actor": {"kind": "device", "device_id": "forged", "label": "My iPhone"},
    })
}

#[test]
fn a_caller_written_actor_never_reaches_the_matcher() {
    let event = SystemEvent::DomainEvent {
        event_type: "FilmScriptStampRequested".to_string(),
        payload: forged_device_payload(),
        depth: 0,
        transient: false,
        actor: None,
    };
    let matchable = matchable_system_payload(&event);
    assert!(
        !matches_device(&matchable),
        "a forged actor matched: {matchable}"
    );
    assert!(matchable.get("actor").is_none(), "{matchable}");
    assert_eq!(matchable["summary"], "stamp the film script");
}

#[test]
fn the_engine_actor_replaces_a_caller_written_one() {
    let event = SystemEvent::DomainEvent {
        event_type: "FilmScriptStampRequested".to_string(),
        payload: forged_device_payload(),
        depth: 0,
        transient: true,
        actor: Some(MessageOrigin::Api {
            user_agent: None,
            mode: ActorMode::Agent,
            source_thread_id: None,
            emitting_trigger_id: None,
        }),
    };
    let payload = event.to_payload();
    assert_eq!(payload["actor"], json!({"kind": "api", "mode": "agent"}));
    assert!(!matches_device(&matchable_system_payload(&event)));
}
