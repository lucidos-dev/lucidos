use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider, UnresolvedBillingReason,
};
use crate::llm::{model_registry, ProviderKind};
use crate::pi_model_route::anthropic_auth;
use crate::runtime::intelligence_ladder::ModelRoutes;
use sqlx::PgPool;

pub(super) fn routed(provider: BillingProvider) -> BillingAttribution {
    BillingAttribution::known(provider, BillingEvidenceSource::PiModelRoute)
}

pub(super) fn unresolved(reason: UnresolvedBillingReason) -> BillingAttribution {
    BillingAttribution::unresolved(reason, BillingEvidenceSource::PiModelRoute)
}

pub async fn attribution(
    pool: &PgPool,
    routes: &ModelRoutes,
    model: Option<&str>,
) -> BillingAttribution {
    let Some(route) = model.and_then(|model| {
        let routing = model_registry::routing_for(&routes.registry, model)?;
        model_registry::resolve_registered_route(&routing, None, |provider| {
            routes.configured.contains(&provider)
        })
        .ok()
    }) else {
        return unresolved(UnresolvedBillingReason::MissingEvidence);
    };
    if route.provider == ProviderKind::Anthropic {
        return match anthropic_auth(pool).await {
            Ok(auth) => routed(auth.billing_provider()),
            Err(error) => {
                crate::log_legacy!("[Pi] Could not verify Anthropic billing: {}", error.status);
                unresolved(UnresolvedBillingReason::MissingEvidence)
            }
        };
    }
    routed(route.provider.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_or_unroutable_model_is_not_billed_as_vertex() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let routes = ModelRoutes {
            registry: Default::default(),
            configured: vec![ProviderKind::Vertex],
            provider: None,
        };
        use crate::llm::model_registry::ModelRouting;

        let mut unroutable = ModelRouting::single(ProviderKind::Vertex, "unroutable");
        unroutable.routes.clear();
        routes.registry.write().unwrap().extend([
            ("unroutable".into(), unroutable),
            (
                "registered".into(),
                ModelRouting::single(ProviderKind::Vertex, "registered"),
            ),
        ]);
        assert_eq!(
            attribution(&pool, &routes, Some("registered")).await,
            routed(BillingProvider::Vertex)
        );
        for model in [None, Some("not-a-model"), Some("unroutable")] {
            assert_eq!(
                attribution(&pool, &routes, model).await,
                unresolved(UnresolvedBillingReason::MissingEvidence)
            );
        }
    }
}
