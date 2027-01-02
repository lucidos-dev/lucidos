use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefusalCause {
    Disabled,
    Verification,
}

impl RefusalCause {
    pub const ALL: [RefusalCause; 2] = [Self::Disabled, Self::Verification];

    /// INVARIANT: How `webhooks.refusal_run_cause` stores this, and how the wire spells
    /// it. One value, so the column and the payload cannot drift apart.
    pub fn key(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Verification => "verification",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cause| cause.key() == key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Resolution {
    Accepted,
    Reconfigured,
    Quiet,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Declared {
    pub cause: RefusalCause,
    /// INVARIANT: When the declared run started. Compared only against `last_accepted_at`,
    /// which the same database clock wrote, so no host clock is involved.
    pub since: chrono::DateTime<chrono::Utc>,
}
