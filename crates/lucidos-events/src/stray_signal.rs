//! The wire shape of `SystemEvent::StraySignalReceived`'s chain.
//!
//! INVARIANT: Wire shape must match `lucidos_stray_signal::SenderChain` byte
//! for byte (pinned by `the_event_chain_matches_the_recorder_wire` in
//! `lucidos-engine-bin`). This crate cannot depend on the recorder: every
//! crate depends on this one, which the crate guardrail refuses for a new crate.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainOutcome {
    Resolved,
    SenderGone,
    LookupFailed,
}

/// One process in the chain. An allowlist: never argv.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessHop {
    pub pid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderChain {
    pub outcome: ChainOutcome,
    pub hops: Vec<ProcessHop>,
}
