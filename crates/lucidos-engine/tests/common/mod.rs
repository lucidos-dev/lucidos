#![allow(dead_code, unused_imports)]

pub use lucidos_engine::engine::{event_bus, provider_host, thread_events};

#[path = "../../src/test_support/context_ceiling_fixture.rs"]
pub mod context_ceiling_fixture;

#[path = "../../src/engine_test_support.rs"]
pub mod engine_test_support;

#[path = "../../src/engine/provider_test_support.rs"]
pub mod provider_test_support;

pub use engine_test_support::{
    boot_mock_engine, boot_mock_engine_with_host, spawn_self_signed_ok_upstream,
    test_coding_agent_drivers, test_coding_agent_registry,
};
pub use lucidos_content::test_support::{
    seed_oauth_account, seed_oauth_account_with_desired, seed_oauth_connection,
};
pub use lucidos_core::test_support::*;

pub async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_core::test_support::setup_test_db().await
}

pub fn claim_thread_for(
    sessions: &mut std::collections::HashMap<
        uuid::Uuid,
        lucidos_engine::engine::types::AgentSession,
    >,
    thread_id: uuid::Uuid,
    coding_agent: lucidos_engine::runtime::CodingAgent,
    purpose: lucidos_engine::engine::session_claim::ClaimFor,
) -> Result<
    lucidos_engine::engine::session_claim::ClaimedEntry,
    lucidos_engine::engine::session_claim::ClaimRefused,
> {
    let initial_can_steer = lucidos_engine::runtime::AgentRegistry::test_builtin()
        .capabilities(&coding_agent.agent_id())
        .map(|caps| caps.supports_mid_turn_queueing)
        .unwrap_or(false);
    lucidos_engine::engine::session_claim::claim_thread_for_with_steer(
        sessions,
        thread_id,
        coding_agent,
        initial_can_steer,
        purpose,
        lucidos_engine::engine::session_claim::RequestedRung::default(),
    )
}
