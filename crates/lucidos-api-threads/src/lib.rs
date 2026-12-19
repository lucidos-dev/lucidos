#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_engine;

pub use lucidos_engine::*;
pub mod api;
pub mod engine;

pub use api::chat::process_orphan_chain;
pub use api::{
    bootstrap_slices, thread_routes, workspace_op_act_routes, workspace_op_receive_routes,
    ChangesListQuery, ChatRequest, EmitEventRequest,
};

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    #[cfg(feature = "test-support")]
    pub use crate::api::threads::submit_draft::tests::verify_submit_draft_transports;
    #[cfg(test)]
    use std::path::PathBuf;
    #[cfg(test)]
    use std::sync::Arc;

    #[cfg(test)]
    pub use lucidos_engine::test_support::*;

    #[cfg(test)]
    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_engine::test_support::setup_test_db().await
    }

    #[cfg(test)]
    struct NoEventHooks;

    #[cfg(test)]
    impl crate::core::event_hooks::EventHooks for NoEventHooks {
        fn list_definitions(
            &self,
            _workspace: &std::path::Path,
        ) -> Result<Vec<crate::core::event_hooks::HookListing>, String> {
            Ok(Vec::new())
        }
    }

    #[cfg(test)]
    pub async fn test_state(
        engine: Arc<crate::engine::LucidosEngine>,
        workspace_path: PathBuf,
    ) -> crate::api_shared::AppState {
        let scheduler = crate::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
        let app_manager = engine.shared_app_manager();
        crate::api_shared::AppState {
            pool: engine.pool().clone(),
            event_store: engine.event_store().clone(),
            embedder: crate::memory::EmbedderSlot::empty(),
            memory_index: None,
            workspace_path,
            app_manager,
            scheduler,
            started_at: chrono::Utc::now(),
            pending_oauth_flows: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            reveal_tokens: crate::api_shared::secret_reveal::RevealTokens::new(),
            socket_tickets: crate::api_shared::socket_ticket::SocketTickets::new(),
            event_hooks: Arc::new(NoEventHooks),
            thread_api_surface: crate::api_shared::ThreadApiSurface::default(),
            engine,
        }
    }
}
