use crate::core::prefs;
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::provider_config_trigger;
use crate::engine::provider_events::ClaudeGatewaySignOutReason;

fn pref(key: &str) -> BusEvent {
    BusEvent::System(SystemEvent::PreferencesChanged {
        key: key.to_string(),
        value: Some("true".to_string()),
        actor: None,
    })
}

fn credential(service: &str) -> BusEvent {
    BusEvent::System(SystemEvent::CredentialUpdated {
        service_name: service.to_string(),
        actor: None,
    })
}

#[test]
fn a_provider_credential_triggers_a_rebuild() {
    for service in crate::llm::PROVIDER_CREDENTIAL_SERVICES {
        let trigger = provider_config_trigger(&credential(service));
        assert!(trigger.is_some(), "{service}");
        assert!(trigger.unwrap().contains(service));
    }
}

#[test]
fn an_inferred_provider_scope_triggers_a_rebuild() {
    let inferred = BusEvent::System(SystemEvent::CredentialScopeInferred {
        service_name: "local".to_string(),
        base_url: "http://localhost:11434/v1".to_string(),
        actor: None,
    });
    let trigger = provider_config_trigger(&inferred);
    assert!(trigger.is_some_and(|t| t.contains("local")));
}

#[test]
fn a_provider_preference_triggers_a_rebuild() {
    for key in [
        prefs::OPENCODE_FREE_ENABLED.key(),
        prefs::LOCAL_BASE_URL.key(),
    ] {
        let trigger = provider_config_trigger(&pref(key));
        assert!(trigger.is_some(), "{key}");
        assert!(trigger.unwrap().contains(key));
    }
}

#[test]
fn a_claude_gateway_sign_in_or_out_triggers_a_rebuild() {
    let issuer = "https://gateway.example".to_string();
    for event in [
        SystemEvent::ClaudeGatewaySignedIn {
            issuer: issuer.clone(),
            email: None,
            actor: None,
        },
        SystemEvent::ClaudeGatewaySignedOut {
            issuer: issuer.clone(),
            reason: ClaudeGatewaySignOutReason::Rejected,
            actor: None,
        },
    ] {
        let trigger = provider_config_trigger(&BusEvent::System(event));
        assert!(trigger.is_some_and(|t| t.contains("Claude gateway")));
    }
    assert!(provider_config_trigger(&pref(prefs::CLAUDE_GATEWAY_URL.key())).is_some());
}

#[test]
fn a_chatgpt_plan_sign_in_or_out_triggers_a_rebuild() {
    for event in [
        SystemEvent::ChatGptPlanSignedIn {
            email: None,
            actor: None,
        },
        SystemEvent::ChatGptPlanSignedOut {
            reason: crate::engine::provider_events::ChatGptPlanSignOutReason::Rejected,
            actor: None,
        },
    ] {
        let trigger = provider_config_trigger(&BusEvent::System(event));
        assert!(trigger.is_some_and(|t| t.contains("ChatGPT plan")));
    }
    let paused = SystemEvent::ChatGptPlanLimitReached {
        paused_until: chrono::Utc::now(),
    };
    assert!(provider_config_trigger(&BusEvent::System(paused)).is_none());
}

#[test]
fn an_unrelated_preference_does_not_trigger_a_rebuild() {
    for key in [
        prefs::THEME_MODE.key(),
        prefs::TIMEZONE.key(),
        prefs::CHAT_MODEL.key(),
        prefs::TRIGGER_MODEL.key(),
        prefs::UI_SCALE.key(),
    ] {
        assert!(provider_config_trigger(&pref(key)).is_none(), "{key}");
    }
}

#[test]
fn a_non_provider_credential_does_not_trigger_a_rebuild() {
    for service in ["github", "google", "slack"] {
        assert!(
            provider_config_trigger(&credential(service)).is_none(),
            "{service}"
        );
    }
}
