#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_engine;

pub use lucidos_engine::*;
pub mod engine;
pub mod service;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    #[cfg(feature = "test-support")]
    pub use crate::engine::agent_session::background_task::start_background_task_for_agent_for_test;
    pub use crate::engine::agent_session::background_task::{
        reap_ended_work, WORK_ENDING_EVENT_TYPES,
    };
    #[cfg(feature = "test-support")]
    pub use crate::engine::agent_session::external_watchdog::recover_stuck_for_test;
    pub use crate::engine::agent_session::external_watchdog::EXTERNAL_WATCHDOG_LIMIT_MS;
    pub use crate::engine::agent_session::lifecycle::WATCHDOG_INACTIVITY_LIMIT_MS;
    #[cfg(feature = "test-support")]
    pub use crate::engine::agent_session::prompts::coding_agent_prompt_fixtures;
    #[cfg(feature = "test-support")]
    pub use crate::engine::agent_session::run_session::run::emit_follow_up_prompt_for_test;
    #[cfg(feature = "test-support")]
    pub use crate::engine::agent_session::side_question::answer_driver_side_question_for_test;
    #[cfg(feature = "test-support")]
    pub use crate::engine::agent_session::spawn_gate::remote_start::event_wait_cases as spawn_gate_remote_start_cases;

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
        crate::service::AgentSessionServiceImpl::register(&engine);
        (engine, workspace)
    }
}
