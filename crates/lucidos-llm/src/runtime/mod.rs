use std::sync::Arc;

pub use lucidos_events::core::coding_agent::AgentId;
use lucidos_events::core::coding_agent::CodingAgent;
use lucidos_events::llm::coding_agent_models::CcMenuOption;
use lucidos_store::core::preference_catalog::PrefSpec;
use sqlx::PgPool;

pub mod chat_ladder;
mod chat_ladder_policy;
pub mod intelligence_ladder;
mod intelligence_ladder_policy;
pub mod review_roster;

/// Read-only view over the registered coding-agent drivers that intelligence
/// ladders, chat-ladder mutations, and review-roster resolution need.
/// Implemented by `lucidos_engine::runtime::AgentRegistry`.
#[async_trait::async_trait]
pub trait AgentLadderCatalog: Send + Sync {
    fn legacy_default_id(&self) -> &AgentId;
    fn agent_ids(&self) -> Vec<AgentId>;
    fn has_agent(&self, id: &AgentId) -> bool;
    fn agent_id_for(&self, agent: CodingAgent) -> Option<AgentId>;
    fn display_name(&self, id: &AgentId) -> Option<&str>;
    fn surface_display_name(&self, surface: &intelligence_ladder::LadderSurface) -> String;
    fn model_options(&self, id: &AgentId) -> Arc<[CcMenuOption]>;
    fn effort_vocabulary(&self, id: &AgentId) -> &'static [&'static str];
    fn validate_model_id(&self, id: &AgentId, value: &str) -> Result<(), String>;
    fn validate_effort(
        &self,
        id: &AgentId,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String>;
    fn clamp_default_effort(&self, _id: &AgentId, _model: &str, effort: &str) -> Option<String> {
        Some(effort.to_string())
    }
    fn is_model_refused(&self, id: &AgentId, model: &str) -> bool;
    fn uses_workspace_provider_routes(&self, id: &AgentId) -> bool;
    fn ladder_pref_key(&self, id: &AgentId) -> Option<&'static str>;
    fn default_model_pref_key(&self, id: &AgentId) -> Option<&'static str>;
    fn default_effort_pref_key(&self, id: &AgentId) -> Option<&'static str>;
    fn merged_pref_specs(&self) -> &[&'static PrefSpec];
    fn default_model_family(&self, id: &AgentId) -> Option<&str>;
    fn review_unavailable_reason(&self, id: &AgentId) -> Option<&str>;
    fn review_thread_title(&self, id: &AgentId) -> Option<String>;
    async fn installed_coding_agent_ids(
        &self,
        pool: &PgPool,
        routes: &intelligence_ladder::ModelRoutes,
    ) -> Vec<AgentId>;
    async fn installed_and_usable(
        &self,
        id: &AgentId,
        pool: &PgPool,
        routes: &intelligence_ladder::ModelRoutes,
    ) -> bool;
}
