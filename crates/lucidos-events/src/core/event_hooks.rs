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

pub const HOOK_TRACE_EVIDENCE_LIMIT: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookTrace {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<HookEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<HookFailure>,
}

impl HookTrace {
    pub fn survives_mask(&self, mask: impl Fn(&str) -> String) -> bool {
        self.evidence.iter().all(|evidence| {
            [
                evidence.event_id.hyphenated().to_string(),
                evidence.event_id.simple().to_string(),
            ]
            .iter()
            .all(|id| mask(id) == *id)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookEvidence {
    pub role: EvidenceRole,
    #[serde(deserialize_with = "canonical_uuid")]
    pub event_id: Uuid,
}

/// Accepts only the lowercase hyphenated spelling, so the secret mask
/// checks the exact text the hook wrote.
fn canonical_uuid<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
    let text = String::deserialize(deserializer)?;
    match Uuid::parse_str(&text) {
        Ok(id) if id.hyphenated().to_string() == text => Ok(id),
        _ => Err(serde::de::Error::custom(
            "an evidence event_id is a lowercase hyphenated UUID",
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceRole {
    Proposal,
    Approval,
    Certificate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookFailure {
    Database,
    Git,
    Evidence,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedSubject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<Uuid>,
}

impl ObservedSubject {
    pub fn of_payload(payload: &serde_json::Value) -> Option<Self> {
        let uuid = |key: &str| payload[key].as_str().and_then(|v| v.parse::<Uuid>().ok());
        let object_id = |key: &str| {
            payload[key]
                .as_str()
                .filter(|v| is_git_object_id(v))
                .map(str::to_string)
        };
        let subject = Self {
            change_id: uuid("change_id"),
            attempt: payload["attempt"]
                .as_u64()
                .filter(|n| *n > 0)
                .and_then(|n| u32::try_from(n).ok()),
            snapshot_sha: object_id("snapshot_sha"),
            commit_sha: object_id("commit_sha"),
            batch_id: uuid("batch_id"),
        };
        (subject != Self::default()).then_some(subject)
    }
}

fn is_git_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
    use super::{
        EvidenceRole, HookArmMode, HookEvidence, HookFailure, HookTrace, ObservationOutcome,
        ObservedSubject, RefusalCause,
    };
    use serde_json::json;
    use uuid::Uuid;

    const SHA1: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn an_observed_subject_reads_each_validated_field() {
        let change = Uuid::new_v4();
        let batch = Uuid::new_v4();
        let sha256 = "a".repeat(64);
        let subject = ObservedSubject::of_payload(&json!({
            "change_id": change.to_string(),
            "attempt": 2,
            "snapshot_sha": SHA1,
            "commit_sha": sha256,
            "batch_id": batch.to_string(),
            "files": ["src/lib.rs"],
        }));
        assert_eq!(
            subject,
            Some(ObservedSubject {
                change_id: Some(change),
                attempt: Some(2),
                snapshot_sha: Some(SHA1.into()),
                commit_sha: Some(sha256),
                batch_id: Some(batch),
            })
        );
    }

    #[test]
    fn an_observed_subject_drops_each_invalid_field() {
        let subject = ObservedSubject::of_payload(&json!({
            "change_id": "not-a-change",
            "attempt": 0,
            "snapshot_sha": "deadbeef",
            "commit_sha": SHA1.to_uppercase(),
            "batch_id": 7,
        }));
        assert_eq!(subject, None, "a subject with no valid field is absent");
        for attempt in [
            json!(-1),
            json!("1"),
            json!(1.5),
            json!(u64::from(u32::MAX) + 1),
        ] {
            let subject = ObservedSubject::of_payload(&json!({
                "attempt": attempt,
                "snapshot_sha": SHA1,
            }))
            .expect("the valid snapshot keeps the subject");
            assert_eq!(subject.attempt, None, "{attempt}");
            assert_eq!(subject.snapshot_sha.as_deref(), Some(SHA1));
        }
        assert_eq!(ObservedSubject::of_payload(&json!(null)), None);
    }

    #[test]
    fn a_hook_trace_serializes_in_kebab_case() {
        let id = Uuid::nil();
        let trace = HookTrace {
            evidence: vec![HookEvidence {
                role: EvidenceRole::Certificate,
                event_id: id,
            }],
            failure: Some(HookFailure::Database),
        };
        assert_eq!(
            serde_json::to_value(&trace).unwrap(),
            json!({
                "evidence": [{"role": "certificate", "event_id": id}],
                "failure": "database",
            })
        );
        assert_eq!(
            serde_json::to_value(HookTrace::default()).unwrap(),
            json!({})
        );
    }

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
