use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::core::event_subscription::EventSubscription;
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::thread_events::{BackgroundWaitTiming, CacheKeepAliveStatus};
use crate::engine::thread_lifecycle::{CodingAgentChangeState, ThreadStatus};
use crate::engine::thread_state::ThreadState;

pub type ComposeReportRow = (
    i64,
    i64,
    String,
    JsonValue,
    Option<String>,
    Option<JsonValue>,
    JsonValue,
);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComposeRestoration {
    pub epoch: i64,
    pub text: String,
    pub image_hashes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComposeReport {
    pub summary_version: i64,
    pub compose_epoch: i64,
    #[serde(default)]
    pub restorations: Vec<ComposeRestoration>,
    pub text: String,
    pub image_hashes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<JsonValue>,
}

impl From<ComposeReportRow> for ComposeReport {
    fn from(
        (summary_version, compose_epoch, text, images, mode, selection, restorations): ComposeReportRow,
    ) -> Self {
        let image_hashes = images
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            summary_version,
            compose_epoch,
            restorations: serde_json::from_value(restorations)
                .expect("stored compose restorations"),
            text,
            image_hashes,
            mode,
            selection,
        }
    }
}

impl ComposeReport {
    pub fn broadcast(self, thread_id: Uuid, origin_device_id: Option<String>) -> BusEvent {
        BusEvent::System(SystemEvent::ThreadComposeChanged {
            id: thread_id,
            text: self.text,
            image_hashes: self.image_hashes,
            mode: self.mode,
            selection: self.selection,
            compose_epoch: self.compose_epoch,
            restorations: self.restorations,
            summary_version: self.summary_version,
            origin_device_id,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LegacyInitiator {
    User,
    System,
}

impl LegacyInitiator {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
        }
    }

    pub fn from_db_str(s: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        match s {
            "user" => Ok(Self::User),
            "system" => Ok(Self::System),
            other => Err(format!(
                "thread_summaries.initiator has unexpected value '{}' (expected 'user' or 'system')",
                other
            )
            .into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventWaitSummary {
    pub wait_id: Uuid,
    pub on: Vec<EventSubscription>,
    pub reason: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_timing: Option<BackgroundWaitTiming>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuccessorLink {
    pub thread_id: String,
    pub title: Option<String>,
}

impl SuccessorLink {
    pub fn from_columns(thread_id: Option<String>, title: Option<String>) -> Option<Self> {
        thread_id.map(|thread_id| Self { thread_id, title })
    }
}

pub mod thread_hold {
    use uuid::Uuid;

    use crate::engine::thread_events::MessageOrigin;

    #[derive(Debug, Clone, PartialEq)]
    pub struct ThreadHold {
        pub reason: String,
        pub hold_id: Uuid,
        pub root_thread_id: Uuid,
        pub placed_sequence: i64,
        pub placed_by: Option<MessageOrigin>,
    }

    pub const HOLD_EVENT_TYPES: [&str; 4] = [
        "ThreadHoldPlaced",
        "ThreadHoldLifted",
        "AutomationPaused",
        "AutomationUnpaused",
    ];

    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    pub struct ThreadHoldSummary {
        pub reason: String,
        pub root_thread_id: String,
        pub placed_at: chrono::DateTime<chrono::Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub placed_by: Option<MessageOrigin>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum TurnHold {
        Stop,
        OpenCard { card_id: String },
        Hold(Box<ThreadHold>),
    }
}

/// INVARIANT: Per-event projection snapshot carried on persisted thread events
/// (via `EmittedEvent.aggregate`) and on `fetchThreadEvents` HTTP responses
/// (via `currentAggregate`). Frontend overlays this onto `thread.meta` so
/// it never has to derive thread state from event-type lookups.
///
/// Excludes compose fields (`compose_text`, `compose_images`, `compose_mode`):
/// those have their own broadcast cadence (compose events) and including them
/// here would clobber the user's local draft on every event broadcast.
/// Those fields stay on `ThreadSummary` for the `/api/v1/threads` initial fetch
/// where they represent the authoritative server-side compose snapshot.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAggregate {
    pub thread_id: String,
    pub title: String,
    pub channel: String,
    pub initiator: LegacyInitiator,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_activity: chrono::DateTime<chrono::Utc>,
    pub last_user_action: chrono::DateTime<chrono::Utc>,
    pub last_agent_action: chrono::DateTime<chrono::Utc>,
    pub message_count: i64,
    pub section: String,
    pub status: ThreadStatus,
    pub summary_version: i64,
    pub active_children_count: i64,
    pub awaited_children_count: i64,
    pub awaited_by_parent: bool,
    pub total_children_count: i64,
    pub blocking_descendant_count: i64,
    pub attention_descendant_count: i64,
    pub archivable_sub_thread_count: i64,
    pub is_stopped_child: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold: Option<thread_hold::ThreadHoldSummary>,
    pub read_requested: bool,
    pub reply_seen_devices: Vec<String>,
    pub read_request_generation: i64,
    pub apply_in_flight: bool,
    pub live_event_wait_count: i64,
    pub live_event_waits: Vec<EventWaitSummary>,
    pub cache_keep_alive_status: Option<CacheKeepAliveStatus>,
    pub coding_agent_change_state: CodingAgentChangeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_hook_refusal: Option<crate::core::event_hooks::ProposalHookRefusal>,
    pub coding_agent_is_external_repo: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coding_agent_integrated: bool,
    pub is_saved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_folder: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub home: bool,
    pub has_response: bool,
    pub last_revived_at: Option<chrono::DateTime<chrono::Utc>>,
    pub parent_thread_id: Option<String>,
    pub parent_thread_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor: Option<SuccessorLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor_of: Option<SuccessorLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cc_repo_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cc_repo_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coding_agent_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coding_agent_folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<String>,
    pub coding_agents: Vec<String>,
    pub state: ThreadState,
}
