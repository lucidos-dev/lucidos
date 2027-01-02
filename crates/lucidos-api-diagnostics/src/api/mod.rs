pub use lucidos_engine::api_shared::{
    actor, gateway_stamp, internal_faults, local_auth, thread_reach, ApiError, AppState,
};

mod diagnostic_bundles;
mod diagnostic_snapshot;
mod disk_usage;

pub fn diagnostic_routes() -> axum::Router<AppState> {
    axum::Router::new()
        .merge(diagnostic_bundles::router())
        .merge(diagnostic_snapshot::router())
        .merge(disk_usage::router())
}
