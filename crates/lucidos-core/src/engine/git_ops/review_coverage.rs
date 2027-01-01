use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CoverageState {
    Covered,
    Uncovered,
    Unknown,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ReviewCoverage {
    pub state: CoverageState,
    pub head_sha: String,
    pub covered_head: Option<String>,
    pub reason: String,
    pub links: Vec<CoverageLink>,
}

impl ReviewCoverage {
    pub fn unknown(head: &str, reason: &str) -> Self {
        Self {
            state: CoverageState::Unknown,
            head_sha: head.into(),
            covered_head: None,
            reason: reason.into(),
            links: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CoverageLink {
    pub rule: String,
    pub sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Uuid>,
}
