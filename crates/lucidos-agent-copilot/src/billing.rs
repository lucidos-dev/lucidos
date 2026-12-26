use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider, UnresolvedBillingReason,
};
use crate::llm::ProviderKind;
use crate::runtime::intelligence_ladder::ModelRoutes;
use sqlx::PgPool;

pub async fn attribution(
    pool: &PgPool,
    routes: &ModelRoutes,
    _model: Option<&str>,
) -> BillingAttribution {
    if routes.configured.contains(&ProviderKind::GitHubCopilot) {
        return BillingAttribution::known(
            BillingProvider::GithubCopilot,
            BillingEvidenceSource::CopilotAccount,
        );
    }
    let has_account: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM github_copilot_accounts)")
            .fetch_one(pool)
            .await
            .unwrap_or(false);
    if has_account {
        BillingAttribution::known(
            BillingProvider::GithubCopilot,
            BillingEvidenceSource::CopilotAccount,
        )
    } else {
        BillingAttribution::unresolved(
            UnresolvedBillingReason::MissingEvidence,
            BillingEvidenceSource::CopilotAccount,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn configured_github_copilot_routes_bill_as_github_copilot() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let configured = ModelRoutes {
            registry: Default::default(),
            configured: vec![ProviderKind::GitHubCopilot],
            provider: None,
        };
        assert_eq!(
            attribution(&pool, &configured, Some("fusion")).await,
            BillingAttribution::known(
                BillingProvider::GithubCopilot,
                BillingEvidenceSource::CopilotAccount,
            )
        );
        let unconfigured = ModelRoutes {
            registry: Default::default(),
            configured: vec![],
            provider: None,
        };
        assert_eq!(
            attribution(&pool, &unconfigured, Some("fusion")).await,
            BillingAttribution::unresolved(
                UnresolvedBillingReason::MissingEvidence,
                BillingEvidenceSource::CopilotAccount,
            )
        );
    }
}
