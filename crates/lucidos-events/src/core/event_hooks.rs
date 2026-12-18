use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const HOOK_AGGREGATE: &str = "event_hook";
pub const REFUSAL_AGGREGATE: &str = "event_hook_refusal";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookAction {
    pub label: String,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalHookRefusal {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<HookAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookChoice {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub create: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookInputCard {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_id: Option<Uuid>,
    pub hook: String,
    pub argument: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_label: Option<String>,
    pub choices_timeout_secs: u64,
    pub choices: Vec<HookChoice>,
}

pub const HOOK_CANCEL_OPTION: &str = "hook-cancel";
pub const HOOK_CREATE_OPTION: &str = "hook-create";
pub const HOOK_CHOICE_LIMIT: usize = 40;
pub const HOOK_CHOICE_QUERY_LIMIT: usize = 256;
pub const HOOK_CREATION_VALUE_LIMIT: usize = 256;

impl HookInputCard {
    pub fn choice_for_option(&self, id: &str) -> Option<&HookChoice> {
        let index = id.strip_prefix("hook-choice-")?.parse::<usize>().ok()?;
        self.choices.get(index).filter(|choice| {
            !choice.value.trim().is_empty()
                && !choice.value.contains('\0')
                && (!choice.create || choice.value.len() <= HOOK_CREATION_VALUE_LIMIT)
        })
    }

    pub fn question_options(&self) -> Vec<crate::engine::thread_events::QuestionOption> {
        use crate::engine::thread_events::QuestionOption;

        self.choices
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                (
                    format!("hook-choice-{index}"),
                    choice.label.clone(),
                    choice.description.clone(),
                )
            })
            .chain(
                self.create_label
                    .iter()
                    .map(|label| (HOOK_CREATE_OPTION.into(), label.clone(), None)),
            )
            .chain(std::iter::once((
                HOOK_CANCEL_OPTION.into(),
                "Cancel".into(),
                None,
            )))
            .map(|(id, label, description)| QuestionOption {
                id,
                label,
                description,
                preview: None,
                widget: None,
                quiet: false,
                quiet_reply: None,
                emits: None,
            })
            .collect()
    }
}

pub type HookArgs = BTreeMap<String, String>;

pub fn hook_creation_key(slug: &str, argument: &str) -> String {
    format!("new:{slug}:{argument}")
}

pub fn hook_card_creation_key(slug: &str, argument: &str) -> String {
    format!("create:{slug}:{argument}")
}

pub fn hook_reply_key(slug: &str, argument: &str) -> String {
    format!("reply:{slug}:{argument}")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookArmMode {
    #[default]
    Enforcing,
    Observing,
}

impl HookArmMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enforcing => "enforcing",
            Self::Observing => "observing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObservationOutcome {
    Allowed,
    Refused,
    NeedsInput,
    TimedOut,
    Crashed,
    InvalidAnswer,
    Changed,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefusalCause {
    Refused,
    Crashed,
    TimedOut,
    InvalidAnswer,
    Changed,
    MissingInput,
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::{HookArmMode, ObservationOutcome, RefusalCause};

    #[test]
    fn refusal_cause_serializes_in_kebab_case() {
        assert_eq!(
            serde_json::to_string(&RefusalCause::TimedOut).unwrap(),
            "\"timed-out\""
        );
        assert_eq!(
            serde_json::to_string(&RefusalCause::InvalidAnswer).unwrap(),
            "\"invalid-answer\""
        );
        assert_eq!(
            serde_json::to_string(&RefusalCause::MissingInput).unwrap(),
            "\"missing-input\""
        );
    }

    #[test]
    fn hook_arm_mode_defaults_to_enforcing_and_serializes_in_kebab_case() {
        assert_eq!(HookArmMode::default(), HookArmMode::Enforcing);
        assert_eq!(
            serde_json::to_string(&HookArmMode::Enforcing).unwrap(),
            "\"enforcing\""
        );
        assert_eq!(
            serde_json::to_string(&HookArmMode::Observing).unwrap(),
            "\"observing\""
        );
        assert_eq!(HookArmMode::Enforcing.as_str(), "enforcing");
        assert_eq!(HookArmMode::Observing.as_str(), "observing");
    }

    #[test]
    fn observation_outcome_serializes_in_kebab_case() {
        let cases = [
            (ObservationOutcome::Allowed, "\"allowed\""),
            (ObservationOutcome::Refused, "\"refused\""),
            (ObservationOutcome::NeedsInput, "\"needs-input\""),
            (ObservationOutcome::TimedOut, "\"timed-out\""),
            (ObservationOutcome::Crashed, "\"crashed\""),
            (ObservationOutcome::InvalidAnswer, "\"invalid-answer\""),
            (ObservationOutcome::Changed, "\"changed\""),
            (ObservationOutcome::Unavailable, "\"unavailable\""),
        ];
        for (outcome, expected) in cases {
            assert_eq!(serde_json::to_string(&outcome).unwrap(), expected);
        }
    }
}
