use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider,
};
use crate::runtime::intelligence_ladder::ModelRoutes;
use sqlx::PgPool;

pub async fn attribution(
    pool: &PgPool,
    routes: &ModelRoutes,
    model: Option<&str>,
) -> BillingAttribution {
    let configured = &routes.configured;
    let resolved_provider = model
        .and_then(|model| {
            crate::llm::model_registry::resolve_route(&routes.registry, model, None, |p| {
                configured.contains(&p)
            })
            .ok()
        })
        .map(|route| route.provider);
    match resolved_provider {
        Some(crate::llm::ProviderKind::GitHubCopilot) => BillingAttribution::Known {
            provider: BillingProvider::GithubCopilot,
            source: BillingEvidenceSource::PiModelRoute,
        },
        Some(crate::llm::ProviderKind::Anthropic) => {
            let is_subscription = crate::core::CredentialStore::get(pool, "anthropic")
                .await
                .ok()
                .flatten()
                .is_some_and(|c| c.auth_type == crate::core::AuthType::Bearer);
            BillingAttribution::Known {
                provider: if is_subscription {
                    BillingProvider::AnthropicSubscription
                } else {
                    BillingProvider::Anthropic
                },
                source: BillingEvidenceSource::PiModelRoute,
            }
        }
        Some(crate::llm::ProviderKind::ClaudeGateway) => BillingAttribution::Known {
            provider: BillingProvider::ClaudeGateway,
            source: BillingEvidenceSource::PiModelRoute,
        },
        Some(crate::llm::ProviderKind::OpenAi) => BillingAttribution::Known {
            provider: BillingProvider::Openai,
            source: BillingEvidenceSource::PiModelRoute,
        },
        Some(crate::llm::ProviderKind::ChatGptPlan) => BillingAttribution::Known {
            provider: BillingProvider::ChatgptPlan,
            source: BillingEvidenceSource::PiModelRoute,
        },
        Some(crate::llm::ProviderKind::Vertex) | None => BillingAttribution::Known {
            provider: BillingProvider::Vertex,
            source: BillingEvidenceSource::PiModelRoute,
        },
        Some(_) => BillingAttribution::default(),
    }
}
