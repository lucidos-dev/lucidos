use std::time::Duration;

use sqlx::PgPool;

use crate::llm::model_registry::{
    reaches, resolve_generation, resolve_route, GenerationRule, ModelRegistry, ProviderKind,
    ResolvedGeneration, RouteEntry,
};
use crate::llm::not_served::{NotServedLedger, NOT_SERVED_WINDOW};
use crate::llm::LlmProvider;

pub(crate) const NOT_SERVED_EVENT: &str = "ModelNotServedObserved";

pub async fn seed_not_served(pool: &PgPool, ledger: &NotServedLedger) {
    let rows: Result<Vec<(String, String, i64)>, _> = sqlx::query_as(
        "SELECT payload->'data'->>'provider', payload->'data'->>'model', \
         EXTRACT(EPOCH FROM now() - max(created))::bigint FROM events \
         WHERE event_type = $1 AND created >= now() - make_interval(secs => $2) \
         AND payload->'data'->>'provider' IS NOT NULL AND payload->'data'->>'model' IS NOT NULL \
         GROUP BY 1, 2",
    )
    .bind(NOT_SERVED_EVENT)
    .bind(NOT_SERVED_WINDOW.as_secs() as f64)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => {
            for (provider, model, age) in rows {
                if let Some(provider) = ProviderKind::from_name(&provider) {
                    let age = Duration::from_secs(age.max(0) as u64);
                    ledger.seed(provider, &model, age);
                }
            }
        }
        Err(e) => crate::log_legacy!("[AuxPurpose] could not read not-served models: {}", e),
    }
}

#[derive(Clone, Debug)]
pub struct Reach {
    configured: Vec<ProviderKind>,
    not_served: NotServedLedger,
}

impl Reach {
    pub fn new(configured: Vec<ProviderKind>, not_served: NotServedLedger) -> Self {
        Self {
            configured,
            not_served,
        }
    }

    pub async fn of(pool: &PgPool, router: &dyn LlmProvider) -> Self {
        let configured = router
            .configured_providers()
            .unwrap_or_else(|| ProviderKind::ALL.to_vec());
        let not_served = match router.not_served_ledger() {
            Some(ledger) => ledger,
            None => {
                let ledger = NotServedLedger::default();
                seed_not_served(pool, &ledger).await;
                ledger
            }
        };
        Self::new(configured, not_served)
    }

    /// INVARIANT: Static reach: the configured providers only, with no memory of past
    /// refusals, so one failure never moves the next selection.
    pub fn configured_on(router: &dyn LlmProvider) -> Self {
        let configured = router
            .configured_providers()
            .unwrap_or_else(|| ProviderKind::ALL.to_vec());
        Self::new(configured, NotServedLedger::default())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn configured(kinds: &[ProviderKind]) -> Self {
        Self::new(kinds.to_vec(), NotServedLedger::default())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn refusing(kinds: &[ProviderKind], refused: &[(ProviderKind, &str)]) -> Self {
        let ledger = NotServedLedger::default();
        for (provider, model) in refused {
            ledger.mark(*provider, model);
        }
        Self::new(kinds.to_vec(), ledger)
    }

    pub(crate) fn is_configured(&self, kind: ProviderKind) -> bool {
        self.configured.contains(&kind)
    }

    pub fn route(&self, registry: &ModelRegistry, model: &str) -> Option<RouteEntry> {
        resolve_route(registry, model, None, |kind| self.is_configured(kind)).ok()
    }

    pub(crate) fn answered_not_found(&self, registry: &ModelRegistry, model: &str) -> bool {
        self.route(registry, model)
            .is_some_and(|route| self.not_served.refused(route.provider, model))
    }

    fn reaches(&self, registry: &ModelRegistry, model: &str) -> bool {
        reaches(
            registry,
            model,
            None,
            |kind| self.is_configured(kind),
            |provider, model| self.not_served.refused(provider, model),
        )
    }

    pub(crate) fn resolve(
        &self,
        registry: &ModelRegistry,
        model: &str,
        rule: GenerationRule,
    ) -> ResolvedGeneration {
        resolve_generation(registry, model, rule, |m| self.reaches(registry, m))
    }

    pub(crate) fn serves(
        &self,
        registry: &ModelRegistry,
        model: &str,
        rule: GenerationRule,
    ) -> bool {
        self.reaches(registry, &self.resolve(registry, model, rule).model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use serde_json::json;

    async fn observe(pool: &PgPool, provider: Option<&str>, model: &str, age_secs: i64) {
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate, aggregate_id, created) \
             VALUES ($1, $2, $3, 'ops', 'global', now() - make_interval(secs => $4))",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(NOT_SERVED_EVENT)
        .bind(json!({ "type": NOT_SERVED_EVENT, "data": { "provider": provider, "model": model } }))
        .bind(age_secs as f64)
        .execute(pool)
        .await
        .expect("insert an observation");
    }

    #[tokio::test]
    async fn only_supported_observations_inside_the_window_seed_the_ledger() {
        let (pool, db_name) = setup_test_db().await;
        let window = NOT_SERVED_WINDOW.as_secs() as i64;
        observe(&pool, Some("vertex"), "claude-haiku-5-5", 3600).await;
        observe(&pool, Some("anthropic"), "claude-haiku-4-5", window + 60).await;
        observe(&pool, Some("retired-provider"), "example-model", 3600).await;
        observe(&pool, None, "example-model", 3600).await;
        let ledger = NotServedLedger::default();
        seed_not_served(&pool, &ledger).await;
        assert_eq!(
            ledger.snapshot(),
            vec![(ProviderKind::Vertex, "claude-haiku-5-5".to_string())]
        );
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[test]
    fn only_the_refusing_route_is_not_served() {
        let registry = crate::llm::model_registry::empty();
        let refused = [(ProviderKind::Vertex, "claude-haiku-4-5")];
        let vertex = Reach::refusing(&[ProviderKind::Vertex], &refused);
        let anthropic = Reach::refusing(&[ProviderKind::Anthropic], &refused);
        let any = GenerationRule::AnyGeneration;
        assert!(!vertex.serves(&registry, "claude-haiku-4-5", any));
        assert!(vertex.answered_not_found(&registry, "claude-haiku-4-5"));
        assert!(vertex.serves(&registry, "gemini-3-flash-preview", any));
        assert!(!anthropic.answered_not_found(&registry, "claude-haiku-4-5"));
    }

    #[test]
    fn reach_follows_the_lineage_by_its_rule() {
        use crate::llm::model_registry::Generation;
        let registry = crate::llm::routing::lineage_stub::lineage_registry();
        let reach = Reach::refusing(&[ProviderKind::Local], &[(ProviderKind::Local, "new")]);
        let (any, named) = (GenerationRule::AnyGeneration, GenerationRule::NamedOrNewer);
        assert_eq!(
            reach.resolve(&registry, "old", named).generation,
            Generation::Held {
                successor: "new".to_string()
            }
        );
        let stepped = reach.resolve(&registry, "new", any);
        assert_eq!(
            (stepped.model.as_str(), stepped.generation),
            ("old", Generation::Predecessor)
        );
        assert!(reach.serves(&registry, "new", any));
        assert!(!reach.serves(&registry, "new", named));
    }
}
