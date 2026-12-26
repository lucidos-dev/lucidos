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
    pub use crate::engine::chat::process::{
        process_message_hello_for_test, resolve_route_overrides, system_prompt_tools_cases,
    };
    #[cfg(feature = "test-support")]
    pub use crate::engine::chat::process_helpers::arm_followup_redirect;
    #[cfg(feature = "test-support")]
    pub use crate::engine::chat::recovery::{
        emit_restart_abort, orphan_threads_sql, recover_orphaned_threads, switch_resume_candidates,
        switch_resume_candidates_sql,
    };
    #[cfg(feature = "test-support")]
    pub use crate::engine::chat::rung::{
        queued_turns_read_pending_picks_and_keep_explicit_overrides_case,
        turn_open as chat_turn_open,
    };
    #[cfg(feature = "test-support")]
    pub use crate::engine::chat::spawn_child_chat_turn_for_test;
    #[cfg(feature = "test-support")]
    pub use crate::engine::thread_stop::engine_reentries_never_start_a_turn_on_either_stopped_lane_case;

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
        crate::service::ChatServiceImpl::register(&engine);
        (engine, workspace)
    }
}
