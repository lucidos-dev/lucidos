//! Timing across the gateway-to-engine process boundary.

use serde::{Deserialize, Serialize};

pub const ENGINE_RESTART_SPAN_ENV: &str = "LUCIDOS_ENGINE_RESTART_SPAN";

/// Only gateway-requested restarts carry a span. All times use Unix milliseconds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_span_can_cross_exec_before_signal_and_spawn() {
        let span: GatewayRestartSpan = serde_json::from_value(serde_json::json!({
            "requested_at_ms": 1,
            "accepted_at_ms": 2,
            "exec_attempted_at_ms": 3
        }))
        .unwrap();
        assert_eq!(span.requested_at_ms, 1);
        assert_eq!(span.accepted_at_ms, Some(2));
        assert_eq!(span.exec_attempted_at_ms, Some(3));
        assert_eq!(span.sigusr1_at_ms, None);
        assert_eq!(span.spawn_requested_at_ms, None);
    }
}
