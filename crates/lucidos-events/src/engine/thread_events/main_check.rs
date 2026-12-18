use serde::{Deserialize, Serialize};

pub const FACTORY_PROJECTION_EVENTS: [&str; 8] = [
    "FactoryMainCheckStarted",
    "FactoryMainCheckRunLinked",
    "FactoryMainCheckPassed",
    "FactoryMainCheckFailed",
    "FactoryMainCheckAbandoned",
    "FactoryMainCheckSuperseded",
    "FactoryMainCheckRedClosed",
    "FactoryMainCheckRepairStarted",
];

pub fn is_factory_main_check_fact(name: &str) -> bool {
    FACTORY_PROJECTION_EVENTS.contains(&name)
        || matches!(
            name,
            "FactoryMainCheckBranchDeleted" | "FactoryMainCheckStandingApplyResolved"
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MainRepairStartedBy {
    Auto,
    FixNow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedCloseReason {
    FixLanded,
    Closed,
    PassedOnNewerMain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedTest {
    pub suite: String,
    pub name: String,
    #[serde(default)]
    pub detail: String,
}
