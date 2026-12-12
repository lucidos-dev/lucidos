use serde::{Deserialize, Serialize};

pub const ENGINE_RESTART_SPAN_ENV: &str = "LUCIDOS_ENGINE_RESTART_SPAN";

/// Only gateway-requested restarts carry a span. All times use Unix milliseconds.
///
/// INVARIANT: Wire shape must match `lucidos_gateway_stamp::restart_span::GatewayRestartSpan`
/// byte for byte (pinned by `gateway_restart_span_matches_gateway_stamp_wire` in `lucidos-core`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayRestartSpan {
    pub requested_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reload_scheduled_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exec_attempted_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sigusr1_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spawn_requested_at_ms: Option<i64>,
}

impl GatewayRestartSpan {
    pub fn from_launch_env() -> Option<Self> {
        let data = std::env::var(ENGINE_RESTART_SPAN_ENV).ok()?;
        serde_json::from_str(&data).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootStageTiming {
    pub name: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub concurrent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub substages: Vec<BootStageTiming>,
}

/// The previous engine's shutdown steps, recorded as it ran them.
/// A teardown cut off by its deadline lists only the steps that finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeardownReport {
    pub total_ms: u64,
    pub steps: Vec<BootStageTiming>,
    pub recorded_at: chrono::DateTime<chrono::Utc>,
}
