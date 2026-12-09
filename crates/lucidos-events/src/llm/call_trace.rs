use serde::{Deserialize, Serialize};

/// INVARIANT: How a failed call failed, from what the trace saw. Never the message: a
/// provider's error body can echo request content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallFailure {
    Http,
    Connection,
    Timeout,
    Stream,
    Other,
}
