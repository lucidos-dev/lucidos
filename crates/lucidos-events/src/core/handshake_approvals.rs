use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSource {
    /// INVARIANT: Only historical events recorded before ADR 0698 carry this
    /// variant; agent writes no longer approve handshake scripts.
    Authored,
    Approved,
    Seeded,
}
