//! Root registration wiring for `lucidos-api-proxy` (Wave D).

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use lucidos_api_proxy::api::{
    load_proxy_config as api_load_proxy_config, proxy_migration, ProxyConfigLoad,
};
use lucidos_api_proxy::ApiProxyPort;
use lucidos_engine::api_shared::AppState;
use lucidos_engine::LucidosEngine;

pub use proxy_migration::MigrationOutcome;

pub fn register(engine: &LucidosEngine) -> Result<(), String> {
    lucidos_api_proxy::engine::init_wasm_state(engine)?;
    engine.register_proxy_port(Arc::new(ApiProxyPort));
    Ok(())
}

pub fn routes() -> Router<AppState> {
    lucidos_api_proxy::api::router()
}

pub fn migrate_apis_json_if_needed(
    held: &lucidos_engine::core::repository_lock::WorkspaceRepoLock,
    workspace_path: &Path,
) -> Result<proxy_migration::MigrationOutcome, String> {
    proxy_migration::migrate_apis_json_if_needed(held, workspace_path)
}

pub fn load_proxy_config(workspace_path: &Path) -> ProxyConfigLoad {
    api_load_proxy_config(workspace_path)
}
