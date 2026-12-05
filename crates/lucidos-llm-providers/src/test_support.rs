use crate::engine::event_bus::EventBus;
pub use lucidos_core::test_support::*;
use sqlx::PgPool;

pub async fn setup_test_db() -> (PgPool, String) {
    crate::core::secret_store::key_store::install_test_key_store();
    lucidos_core::test_support::setup_test_db().await
}

pub async fn seed_claude_gateway_sign_in(pool: &PgPool, issuer: &str) {
    use crate::llm::claude_gateway::{account::ClaudeGatewayAccountStore, GatewayOrigin};
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let issuer = GatewayOrigin::parse(issuer).expect("a gateway origin");
    let tokens = crate::llm::claude_gateway::GrantedTokens {
        access_token: "gw-token".to_string(),
        refresh_token: None,
        token_expiry: None,
        email: None,
    };
    ClaudeGatewayAccountStore::sign_in(pool, &bus, &issuer, &tokens, None)
        .await
        .expect("store the sign-in");
}

pub async fn seed_chatgpt_plan_sign_in(pool: &PgPool, access_token: &str) {
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    crate::llm::chatgpt_plan::ChatGptPlanAccountStore::seed_sign_in(pool, &bus, access_token).await;
}
