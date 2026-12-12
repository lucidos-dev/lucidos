pub use lucidos_engine::api_shared::{
    actor, gateway_stamp, internal_faults, local_auth, ApiError, AppState,
};

mod diagnostic_bundles;
mod diagnostic_snapshot;

pub fn diagnostic_routes() -> axum::Router<AppState> {
    axum::Router::new()
        .merge(diagnostic_bundles::router())
        .merge(diagnostic_snapshot::router())
}
