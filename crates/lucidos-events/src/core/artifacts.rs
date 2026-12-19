use chrono::{DateTime, Utc};

#[derive(Debug, Clone)]
pub struct ArtifactChange {
    pub path: String,
    pub commit_hash: String,
    pub timestamp: DateTime<Utc>,
}
