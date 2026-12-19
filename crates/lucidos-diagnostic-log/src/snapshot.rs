use crate::{
    bundle::{Missing, Note, ReportContext},
    writer::Record,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FAILURE_WINDOW_DAYS: i32 = 7;
pub const MAX_FAILURE_EVENTS: i64 = 2000;
pub const MAX_EVENT_PAYLOAD_BYTES: i32 = 2048;
pub const MAX_CURRENT_FAULTS: i64 = 32;
pub const MAX_THREAD_EVENTS: i64 = 500;
pub const MAX_REPORT_REQUEST_BYTES: usize = 64 * 1024;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRequest {
    pub context: Option<ReportContext>,
    pub note: Option<Note>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadTimeline {
    Available(Vec<Record>),
    Missing(Missing),
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub events: Vec<Record>,
    pub faults: Vec<Record>,
    pub versions: BTreeMap<String, String>,
    pub configured: BTreeMap<String, bool>,
    pub healthy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_timeline: Option<ThreadTimeline>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<Note>,
}
