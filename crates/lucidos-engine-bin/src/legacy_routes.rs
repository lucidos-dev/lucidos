use axum::routing::{get, post};
use axum::Router;
use lucidos_agents_api::api::coding_agent::{
    coding_agent_apply_now, coding_agent_commands, coding_agent_control, coding_agent_discard,
    coding_agent_interrupt, coding_agent_stop,
};
use lucidos_agents_api::api::AppState;

/// Mount legacy `/claude-code/*` aliases at the binary boundary.
/// Older clients keep the same paths and JSON payloads.
/// Keep literal path strings here so `route_scan::scan_driver_routes` sees them.
pub(crate) fn legacy_coding_agent_alias_routes() -> Router<AppState> {
    Router::new()
        .route("/claude-code/stop", post(coding_agent_stop))
        .route("/claude-code/interrupt", post(coding_agent_interrupt))
        .route("/claude-code/control", post(coding_agent_control))
        .route("/claude-code/commands", get(coding_agent_commands))
        .route("/claude-code/apply-now", post(coding_agent_apply_now))
        .route("/claude-code/discard", post(coding_agent_discard))
}
