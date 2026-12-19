//! Root registration wiring for `lucidos-api-diagnostics`.

use axum::Router;
use lucidos_engine::api_shared::AppState;

pub fn routes() -> Router<AppState> {
    lucidos_api_diagnostics::diagnostic_routes()
}
