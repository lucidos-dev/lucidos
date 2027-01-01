use super::event_bus::EventBus;
use super::provider_host::{
    ChatGptPlanStatus, ClaudeGatewaySignInState, ClaudeGatewayStatus, GatewayProxyAccess,
    GitHubCopilotSignInState, GitHubCopilotStatus, StartedSignIn, WorkspaceProviders,
};
use super::thread_events::MessageOrigin;
use crate::core::oauth_callback::CallbackRoute;
use crate::llm::provider_factory::{
    GatewayOrigin, ImageProvider, ProviderBuildContext, ProviderBuildOutcome, ProviderFactory,
    SignOutOutcome,
};
use crate::llm::vertex_auth::TokenCache;
use crate::llm::vertex_defaults::LocationHandle;
use crate::llm::{
    mock::MockProvider, LlmProvider, ProviderSelection, UnconfiguredProvider, WebSearchChain,
};
use async_trait::async_trait;
use sqlx::PgPool;
use std::sync::Arc;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
pub struct TestProviders {
    pub gateway_issuer: Option<GatewayOrigin>,
    pub image: Option<Arc<dyn ImageProvider>>,
}

#[async_trait]
impl ProviderFactory for TestProviders {
    async fn build_active(
        &self,
        pool: Option<&PgPool>,
        context: &ProviderBuildContext,
    ) -> Result<ProviderBuildOutcome, BoxError> {
        let (llm, selection): (Arc<dyn LlmProvider>, _) = if context.model_is_mock {
            (
                Arc::new(MockProvider::new(context.default_model.clone())),
                ProviderSelection::Mock,
            )
        } else if let Some(pool) = pool {
            if crate::core::prefs::PROVIDER_ENABLED_LOCAL
                .try_read(pool)
                .await?
            {
                (
                    Arc::new(MockProvider::new(context.default_model.clone())),
                    ProviderSelection::Real,
                )
            } else {
                (
                    Arc::new(UnconfiguredProvider::new()),
                    ProviderSelection::Unconfigured,
                )
            }
        } else {
            (
                Arc::new(UnconfiguredProvider::new()),
                ProviderSelection::Unconfigured,
            )
        };
        Ok(ProviderBuildOutcome {
            llm,
            web_search: Arc::new(WebSearchChain::empty()),
            selection,
        })
    }

    async fn build_image(
        &self,
        _: &PgPool,
        _: Option<&str>,
        _: &str,
        _: &LocationHandle,
        _: &Option<TokenCache>,
    ) -> Option<Arc<dyn ImageProvider>> {
        self.image.clone()
    }
}

#[async_trait]
impl WorkspaceProviders for TestProviders {
    fn bind_workspace(&self, _: &PgPool, _: &EventBus, _: &mut ProviderBuildContext) {}

    fn start_gateway_watchers(&self, _: &PgPool, _: &EventBus, _: &ProviderBuildContext) {}

    async fn start_gateway_telemetry(&self, _: &PgPool, _: &EventBus, _: &ProviderBuildContext) {}

    async fn claude_gateway_status(&self, _: &PgPool) -> Result<ClaudeGatewayStatus, sqlx::Error> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn claude_gateway_sign_in(
        &self,
        _: &PgPool,
        _: &EventBus,
        _: GatewayOrigin,
        _: Option<MessageOrigin>,
    ) -> Result<ClaudeGatewaySignInState, BoxError> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn claude_gateway_sign_out(
        &self,
        _: &PgPool,
        _: &EventBus,
        _: Option<MessageOrigin>,
    ) -> Result<bool, sqlx::Error> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn chatgpt_plan_status(
        &self,
        _: &PgPool,
        _: &ProviderBuildContext,
    ) -> Result<ChatGptPlanStatus, sqlx::Error> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn chatgpt_plan_sign_in(
        &self,
        _: &PgPool,
        _: &EventBus,
        _: &str,
        _: CallbackRoute,
        _: Option<MessageOrigin>,
    ) -> Result<StartedSignIn, BoxError> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn chatgpt_plan_sign_out(
        &self,
        _: &PgPool,
        _: &EventBus,
        _: bool,
        _: Option<MessageOrigin>,
    ) -> Result<SignOutOutcome, BoxError> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn github_copilot_status(&self, _: &PgPool) -> Result<GitHubCopilotStatus, BoxError> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn github_copilot_device_start(
        &self,
        _: &PgPool,
        _: &EventBus,
        _: Option<String>,
        _: Option<MessageOrigin>,
    ) -> Result<GitHubCopilotSignInState, BoxError> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn github_copilot_device_poll(
        &self,
        _: &PgPool,
        _: &EventBus,
        _: Option<MessageOrigin>,
    ) -> Result<GitHubCopilotStatus, BoxError> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn github_copilot_sign_out(
        &self,
        _: &PgPool,
        _: &EventBus,
        _: Option<MessageOrigin>,
    ) -> Result<bool, BoxError> {
        unreachable!("this fixture does not handle sign-in")
    }

    async fn gateway_has_matching_account(
        &self,
        _: &PgPool,
        origin: &GatewayOrigin,
    ) -> Result<bool, sqlx::Error> {
        Ok(self.gateway_issuer.as_ref() == Some(origin))
    }

    fn gateway_proxy_access(
        &self,
        _: &ProviderBuildContext,
        _: GatewayOrigin,
    ) -> Arc<dyn GatewayProxyAccess> {
        unreachable!("the test supplies its own proxy access")
    }
}
