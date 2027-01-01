//! Root registration wiring for `lucidos-api-threads` (Wave D).

use axum::Router;
use lucidos_engine::api_shared::{AppState, ThreadApiSurface};

pub fn routes() -> Router<AppState> {
    lucidos_api_threads::thread_routes()
}

pub fn surface() -> ThreadApiSurface {
    ThreadApiSurface {
        bootstrap_slices: lucidos_api_threads::bootstrap_slices(),
        workspace_op_receive_routes: lucidos_api_threads::workspace_op_receive_routes,
        workspace_op_act_routes: lucidos_api_threads::workspace_op_act_routes,
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub fn install_test_support() {
    use lucidos_api::api::create_router_with_api_surface;
    use lucidos_engine::engine::SharedEngine;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;

    fn verify_submit_draft(engine: SharedEngine) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            lucidos_engine_boot::register(&engine);
            let pool = engine.pool().clone();
            let scheduler =
                lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
            let app = create_router_with_api_surface(
                engine.clone(),
                pool,
                engine.event_store().clone(),
                lucidos_engine::memory::EmbedderSlot::empty(),
                None,
                engine.workspace_path().to_path_buf(),
                scheduler,
                chrono::Utc::now(),
                Arc::new(lucidos_event_hooks::WorkspaceHooks),
                routes(),
                surface(),
            );
            lucidos_api_threads::test_support::verify_submit_draft_transports(engine, app).await;
        })
    }

    lucidos_api::api::threads::install_test_support(routes, surface, verify_submit_draft);
}
