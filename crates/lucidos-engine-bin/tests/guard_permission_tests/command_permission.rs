//! `lucidos_guard::engine::command_permission`, through its public items only.

use lucidos_guard::engine::command_guard::{
    self, CommandSite, JudgeInput, RiskLane, SideEffectCategory,
};
use lucidos_guard::engine::command_permission::*;
use lucidos_guard::engine::thread_events::{EventChannel, ThreadEvent};
use lucidos_guard::llm::tool_names as tn;

#[test]
fn grant_head_is_optional_on_the_wire() {
    let old = serde_json::json!({
        "type": "CommandPermissionRequested",
        "request_id": "r", "tool_use_id": "t", "tool_name": "run_bash",
        "command": "ls", "summary": "s",
    });
    let event: ThreadEvent = serde_json::from_value(old.clone()).unwrap();
    assert!(matches!(
        event,
        ThreadEvent::CommandPermissionRequested {
            grant_head: None,
            grant_offer: None,
            ..
        }
    ));
    assert_eq!(serde_json::to_value(&event).unwrap(), old);
}

#[test]
fn action_safe_proceeds_reversible_checkpoints_on_every_channel() {
    for ch in [None, Some(EventChannel::Chat), Some(EventChannel::Trigger)] {
        assert_eq!(
            action_for_lane(RiskLane::Safe, ch, None),
            GuardAction::Proceed
        );
        assert_eq!(
            action_for_lane(RiskLane::ReversibleDanger, ch, None),
            GuardAction::Checkpoint
        );
    }
}

#[test]
fn action_catastrophic_refuses_on_every_channel() {
    for ch in [None, Some(EventChannel::Chat), Some(EventChannel::Trigger)] {
        assert_eq!(
            action_for_lane(RiskLane::Catastrophic, ch, None),
            GuardAction::Refuse
        );
    }
}

#[test]
fn action_irreversible_asks_on_chat() {
    for channel in [None, Some(EventChannel::Chat)] {
        assert_eq!(
            action_for_lane(
                RiskLane::IrreversibleDanger,
                channel,
                Some(SideEffectCategory::Email)
            ),
            GuardAction::Ask
        );
    }
}

#[test]
fn action_irreversible_on_trigger_requires_a_program_grant() {
    let channel = Some(EventChannel::Trigger);
    for category in SideEffectCategory::GRANTABLE
        .into_iter()
        .chain([SideEffectCategory::SecretRead])
    {
        assert_eq!(
            action_for_lane(RiskLane::IrreversibleDanger, channel, Some(category)),
            GuardAction::FailTrigger(category)
        );
    }
    assert_eq!(
        action_for_lane(RiskLane::IrreversibleDanger, channel, None),
        GuardAction::FailTrigger(SideEffectCategory::Other)
    );
}

#[test]
fn code_fence_grows_past_the_longest_backtick_run() {
    assert_eq!(
        lucidos_guard::engine::thread_events::permission::request::code_fence("plain command"),
        "```"
    );
    assert_eq!(
        lucidos_guard::engine::thread_events::permission::request::code_fence("echo `date`"),
        "```"
    );
    assert_eq!(
        lucidos_guard::engine::thread_events::permission::request::code_fence("echo '```'"),
        "````"
    );
    assert_eq!(
        lucidos_guard::engine::thread_events::permission::request::code_fence("`````"),
        "``````"
    );
}

#[test]
fn judge_off_path_uses_static_fallback_classifier() {
    let ji = JudgeInput {
        tool_name: tn::RUN_BASH.to_string(),
        command: "curl -X POST https://api/charge".to_string(),
        out_of_workspace: false,
        fast_path_refused: false,
        script_sources: vec![],
    };
    let c = command_guard::fallback_classify(&ji, CommandSite::TextOnly { root: None });
    assert_eq!(c.lane, RiskLane::IrreversibleDanger);
    assert_eq!(c.category, Some(SideEffectCategory::ExternalApi));
}
