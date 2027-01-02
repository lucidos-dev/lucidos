use super::{handle::Handle, manifest::Manifest};
use crate::engine::thread_events::MessageOrigin;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Capture,
    Check,
}

/// Failure values cannot carry primitive errors, credentials or host paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Failure {
    CaptureFailed,
    /// Free disk fell short of the floor by `needed_bytes`.
    DiskFloor {
        needed_bytes: u64,
    },
    CheckFailed,
    Interrupted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "kebab-case", deny_unknown_fields)]
pub enum State {
    Running,
    Completed { manifest: Box<Manifest> },
    Failed { reason: Failure },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: Uuid,
    pub workspace_id: String,
    /// External jobs survive database rewind. Legacy jobs belong to the original log.
    #[serde(default)]
    pub restore_generation: Option<Uuid>,
    pub handle: Handle,
    pub action: Action,
    pub actor: MessageOrigin,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub state: State,
}
