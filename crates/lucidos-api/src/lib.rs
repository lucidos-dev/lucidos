#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_engine;

pub use lucidos_engine::*;
pub mod api;
pub mod engine;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    #[cfg(feature = "test-support")]
    pub use crate::api::assert_restore_slot_busy;
    #[cfg(feature = "test-support")]
    pub use crate::api::bootstrap::tests as bootstrap_scheduler_cases;
    #[cfg(feature = "test-support")]
    pub fn no_event_hooks() -> std::sync::Arc<dyn crate::core::event_hooks::EventHooks> {
        std::sync::Arc::new(crate::api::hooks::NoEventHooks)
    }
    #[cfg(feature = "test-support")]
    pub use crate::api::hooks::tests as hooks_tools_cases;
    #[cfg(feature = "test-support")]
    pub use crate::api::permission_requests::event_wait_cases as permission_requests_cases;
    #[cfg(feature = "test-support")]
    pub use crate::api::permission_requests::test_fixtures::{
        ask_prepared, assert_snapshot_grant_expired, grant, seed_snapshot_grant,
    };
    #[cfg(feature = "test-support")]
    pub use crate::api::permission_requests::{prepare, thread_ask};
    #[cfg(feature = "test-support")]
    pub use crate::api::review::event_wait_cases as review_event_wait_cases;
    #[cfg(feature = "test-support")]
    pub use crate::api::settings::{
        lowers_send_confirmation, preference_write_actor, require_owner_for_human_only_preference,
    };
    #[cfg(feature = "test-support")]
    pub use crate::api::workspace_operations::event_wait_cases as workspace_operations_cases;
    #[cfg(feature = "test-support")]
    pub use lucidos_gateway_stamp;
    #[cfg(feature = "test-support")]
    pub use lucidos_gateway_stamp::HEADER_GATEWAY_STAMP;
    #[cfg(feature = "test-support")]
    pub use lucidos_local_token;

    #[cfg(feature = "test-support")]
    pub async fn verify_submit_draft_transports_for_test(
        engine: std::sync::Arc<crate::engine::LucidosEngine>,
    ) {
        crate::api::threads::verify_submit_draft_transports(engine).await;
    }

    #[cfg(feature = "test-support")]
    pub async fn grant_submit_draft_permission_for_test(
        pool: &sqlx::PgPool,
        bus: &crate::engine::event_bus::EventBus,
        caller: uuid::Uuid,
        target: uuid::Uuid,
    ) -> uuid::Uuid {
        use crate::api::permission_requests::{test_fixtures::grant, thread_ask};
        use crate::engine::permission::menu::ALLOW_ONCE_LABEL;
        let ask = thread_ask(
            pool,
            caller,
            crate::engine::permission::Action::SubmitDraft,
            Some(target),
            "Send it.",
        )
        .await
        .unwrap();
        grant(bus, caller, ask, ALLOW_ONCE_LABEL).await;
        sqlx::query_scalar(
            "SELECT permission_id FROM permissions WHERE action = 'submit-draft' \
             ORDER BY granted_at DESC LIMIT 1",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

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
        boot_mock_engine_with_host(
            db,
            std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
        )
        .await
    }
}

#[cfg(test)]
mod guard_tests;

#[cfg(test)]
mod value_pins_tests;
