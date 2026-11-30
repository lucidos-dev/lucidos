use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::core::preference_catalog::PrefSpec;
use crate::engine::managed_binary::InstallSpec;
use crate::engine::types::{CcCommandsInfo, ChatImage};
use crate::llm::coding_agent_models::{self, CcMenuOption};
use crate::llm::intelligence_rungs::{LadderSurface, SurfacePair};
use crate::llm::model_registry::ProviderKind;
use crate::managed;
use crate::pi::PiRuntime;
use crate::pi_session_keys::{self, PiSessionKeys, PiWireFamily};
use crate::runtime::agent_driver::{AgentRouteContext, CanonicalTool};
use crate::runtime::intelligence_ladder::ModelRoutes;
use crate::runtime::{
    AgentBinaryStatus, AgentCapabilities, AgentId, AgentRuntime, CodingAgent, CodingAgentContext,
    CodingAgentDriver, LegacyCodingAgentDriver as Legacy, RunningAgent, SessionCopyReply,
    SpawnArgs,
};

const AGENT: CodingAgent = CodingAgent::Pi;

pub struct PiDriver {
    id: AgentId,
    keys: PiSessionKeys,
    context: OnceLock<CodingAgentContext>,
}

impl Default for PiDriver {
    fn default() -> Self {
        Self {
            id: AGENT.agent_id(),
            keys: PiSessionKeys::default(),
            context: OnceLock::new(),
        }
    }
}

impl PiDriver {
    pub fn new() -> Self {
        Self::default()
    }

    fn context(&self) -> Result<&CodingAgentContext, &'static str> {
        self.context
            .get()
            .ok_or("Pi driver is not attached to a workspace")
    }
}

#[async_trait]
impl CodingAgentDriver for PiDriver {
    fn attach_workspace(&self, context: &CodingAgentContext) {
        assert!(
            self.context.set(context.clone()).is_ok(),
            "Pi driver already attached"
        );
    }

    fn id(&self) -> &AgentId {
        &self.id
    }

    fn display_name(&self) -> &str {
        AGENT.display_name()
    }

    fn binary_name(&self) -> &str {
        crate::install_pin::BINARY_NAME
    }

    fn capabilities(&self) -> AgentCapabilities {
        Legacy::legacy_capabilities(AGENT)
    }

    fn protected_path_markers(&self) -> &'static [&'static str] {
        Legacy::legacy_protected_path_markers_for(AGENT)
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        Legacy::legacy_pref_specs_for(AGENT)
    }

    fn binary_path_pref_key(&self) -> &'static str {
        Legacy::legacy_binary_path_pref_key(AGENT)
    }

    fn default_model_pref_key(&self) -> &'static str {
        Legacy::legacy_default_model_pref_key(AGENT)
    }

    fn default_effort_pref_key(&self) -> &'static str {
        Legacy::legacy_default_effort_pref_key(AGENT)
    }

    fn ladder_pref_key(&self) -> &'static str {
        Legacy::legacy_ladder_pref_key(AGENT)
    }

    fn managed_install_spec(&self) -> Option<&'static InstallSpec> {
        Some(managed::spec())
    }

    async fn managed_install_usable(&self, root: &Path, routes: &ModelRoutes) -> bool {
        managed::settings_provider_available(root, routes).await
    }

    fn extra_routes(&self, context: AgentRouteContext) -> Router {
        crate::pi_model_route::router(context.clone(), self.keys.clone())
            .merge(crate::pi_install::router(context))
    }

    fn mutating_gate_exempt_routes(&self) -> &'static [&'static str] {
        &pi_session_keys::ALL_CALL_ROUTES
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        let context = self.context()?;
        PiRuntime::new(
            context.event_bus.clone(),
            self.keys.clone(),
            context.model_registry.clone(),
            context.llm.clone(),
        )
        .spawn(args, cancel)
        .await
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        detect_binary(override_path).await
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        Arc::clone(coding_agent_models::pi_model_options())
    }

    fn effort_options(&self) -> &'static [CcMenuOption] {
        coding_agent_models::coding_agent_reasoning_effort_options(AGENT)
    }

    fn command_definitions(&self) -> serde_json::Value {
        crate::runtime::agent_commands::pi_command_definitions()
    }

    fn validate_model_id(&self, value: &str) -> Result<(), String> {
        coding_agent_models::validate_coding_agent_model_id(AGENT, value)
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        coding_agent_models::validate_coding_agent_effort(AGENT, model, effort)
    }

    fn discover_repo_commands(&self, root: &Path) -> Option<CcCommandsInfo> {
        Some(CcCommandsInfo {
            builtin_commands: crate::runtime::agent_commands::scan_repo_commands(root),
            skill_commands: Vec::new(),
        })
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        coding_agent_models::pi_effort_vocabulary()
    }

    fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
        LadderSurface::try_from(AGENT)
            .expect("Pi has a ladder")
            .shipped_pairs()
    }

    fn uses_workspace_provider_routes(&self) -> bool {
        true
    }

    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        Legacy::legacy_canonicalize_tool_name_for(AGENT, raw_tool)
    }

    fn allows_broad_grant(&self, tool: &str) -> bool {
        Legacy::legacy_allows_broad_grant_for(AGENT, tool)
    }

    async fn billing_attribution(
        &self,
        pool: &PgPool,
        routes: &ModelRoutes,
        model: Option<&str>,
    ) -> crate::engine::thread_events::billing_provider::BillingAttribution {
        crate::billing::attribution(pool, routes, model).await
    }

    fn extra_prompt_rules(&self) -> Option<crate::runtime::agent_driver::AgentPromptRules> {
        Some(crate::prompt::RULES)
    }

    async fn ask_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        let context = self.context()?;
        let configured = context
            .llm
            .read()
            .ok()
            .and_then(|provider| provider.configured_providers())
            .unwrap_or_else(|| ProviderKind::ALL.to_vec());
        let wire_family = args
            .model
            .map(|model| {
                pi_session_keys::resolve_pi_wire_family(&context.model_registry, &configured, model)
            })
            .unwrap_or(PiWireFamily::Vertex);
        crate::pi_side_question::ask_side_question(
            args,
            &self.keys,
            wire_family,
            question,
            images,
            deadline,
        )
        .await
    }
}

pub async fn detect_binary(override_path: Option<&str>) -> AgentBinaryStatus {
    let spec = managed::spec();
    let source = if override_path.is_some() {
        "override"
    } else {
        "managed"
    };
    match spec
        .root()
        .and_then(|root| spec.resolve(&root, override_path))
    {
        Ok(Some(binary)) => {
            let version =
                crate::runtime::probe_agent_version(AGENT, &binary.path, Duration::from_secs(5))
                    .await;
            AgentBinaryStatus {
                valid: true,
                path: Some(binary.path.display().to_string()),
                source,
                version,
                error: None,
            }
        }
        Ok(None) => AgentBinaryStatus {
            valid: false,
            path: None,
            source,
            version: None,
            error: None,
        },
        Err(error) => AgentBinaryStatus {
            valid: false,
            path: override_path.map(str::to_owned),
            source,
            version: None,
            error: Some(spec.error_message(&error)),
        },
    }
}
