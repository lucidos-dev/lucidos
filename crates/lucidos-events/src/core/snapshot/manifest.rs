use super::{handle::Handle, BoxError};
use crate::engine::thread_events::MessageOrigin;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Manual,
    Recovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ComponentName {
    #[serde(rename = "db.dump")]
    Database,
    #[serde(rename = "files.tar.zst")]
    Files,
    #[serde(rename = "files.index.jsonl.zst")]
    Index,
}

impl ComponentName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Database => "db.dump",
            Self::Files => "files.tar.zst",
            Self::Index => "files.index.jsonl.zst",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub name: ComponentName,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consistency {
    pub db_captured_at: DateTime<Utc>,
    pub files_started_at: DateTime<Utc>,
    pub files_finished_at: DateTime<Utc>,
    pub live: bool,
    pub running_threads: u64,
    pub files_changed_during_read: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Files {
    pub count: u64,
    pub bytes: u64,
    pub tree_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    pub mac: bool,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format_version: u32,
    pub handle: Handle,
    pub kind: Kind,
    pub label: Option<String>,
    pub keep: bool,
    pub workspace_id: String,
    pub workspace_name: String,
    pub created_at: DateTime<Utc>,
    pub captured_by: MessageOrigin,
    pub engine_version: String,
    pub schema_version: i64,
    pub secret_key_ids: BTreeSet<String>,
    pub consistency: Consistency,
    pub components: Vec<Component>,
    pub files: Files,
    pub table_rows: BTreeMap<String, i64>,
    pub verified: Option<Verification>,
    pub restore_id: Option<Uuid>,
}

pub fn sorted_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let entries: BTreeMap<_, _> = map
                .iter()
                .map(|(k, v)| (k.clone(), sorted_json(v)))
                .collect();
            serde_json::Value::Object(entries.into_iter().collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(sorted_json).collect())
        }
        other => other.clone(),
    }
}

pub fn canonical_json(value: &serde_json::Value) -> Result<Vec<u8>, BoxError> {
    Ok(serde_json::to_vec(&sorted_json(value))?)
}
