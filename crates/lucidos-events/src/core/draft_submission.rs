use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Stable identity returned only after durable acceptance. Retrying an accepted
/// request returns the original receipt; it does not create another send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftSubmissionReceipt {
    pub thread_id: Uuid,
    pub revision: i64,
    pub epoch: i64,
    pub retry_key: Uuid,
    pub event_id: Uuid,
    pub queue_entry_id: Uuid,
}

/// Evidence rechecked in the acceptance transaction, retained beside
/// the accepted payload so execution and recovery cannot invent a device send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum DraftSubmissionAuthority {
    StandingInstruction {
        instruction_event_id: Uuid,
    },
    /// A once permission to send this draft. The acceptance spends it.
    Permission {
        permission_id: Uuid,
    },
    /// History only: an Allow once card from before permissions. Nothing
    /// builds it now, and acceptance refuses it.
    OwnerApproval {
        tool_use_id: String,
    },
}
