#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_engine;

pub use lucidos_engine::*;
pub mod engine;
pub mod service;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    pub use crate::engine::tools::bash::persisted_drain;
    pub use crate::engine::tools::python::{
        build_python_background_command, execute_staged_and_clean_up_on_failure,
    };
    #[cfg(test)]
    pub use lucidos_engine::test_support::*;

    #[cfg(test)]
    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_engine::test_support::setup_test_db().await
    }

    #[cfg(test)]
    pub async fn boot_mock_engine(
        db: &str,
    ) -> (
        std::sync::Arc<crate::engine::LucidosEngine>,
        tempfile::TempDir,
    ) {
        let (engine, workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
            db,
            std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
        )
        .await;
        crate::service::ToolsServiceImpl::register(&engine);
        (engine, workspace)
    }
}
