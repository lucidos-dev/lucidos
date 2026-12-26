use std::path::Path;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use axum::Router;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::core::preference_catalog::PrefSpec;
use crate::engine::managed_binary::UpstreamSpec;
use crate::engine::types::{CcCommandsInfo, ChatImage};
use crate::llm::coding_agent_models::offered_row;
use crate::llm::coding_agent_models::CcMenuOption;
use crate::llm::intelligence_rungs::{LadderSurface, SurfacePair};
use crate::llm::model_registry::ProviderKind;
use crate::llm::model_registry::{self, ModelRegistry};
use crate::pi::PiRuntime;
use crate::pi_session_keys::{self, PiSessionKeys};
use crate::runtime::agent_driver::{
    canonicalize_standard_file_tool, AgentRouteContext, CanonicalTool, FILE_TOOL_NO_BROAD,
};
use crate::runtime::intelligence_ladder::ModelRoutes;
use crate::runtime::{
    AgentBinaryStatus, AgentCapabilities, AgentId, AgentRuntime, CodingAgentContext,
    CodingAgentDriver, McpSignInTrigger, PermissionModel, RunningAgent, SessionCopyReply,
    SignInKind, SpawnArgs,
};
use crate::{managed, models};
use lucidos_core::runtime::SkillInvocation;

pub struct PiDriver {
    id: AgentId,
    keys: PiSessionKeys,
    context: OnceLock<CodingAgentContext>,
    model_registry: ModelRegistry,
}

impl Default for PiDriver {
    fn default() -> Self {
        Self {
            id: lucidos_core::runtime::CodingAgent::Pi.agent_id(),
            keys: PiSessionKeys::default(),
            context: OnceLock::new(),
            model_registry: model_registry::empty(),
        }
    }
}

impl PiDriver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_model_registry(mut self, registry: ModelRegistry) -> Self {
        self.model_registry = registry;
        self
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn mint_model_route_test_key(
        &self,
        model: &str,
        provider: ProviderKind,
    ) -> pi_session_keys::PiSessionKey {
        let (key, _calls) = self.keys.mint(uuid::Uuid::new_v4());
        key.pin_model(model);
        key.pin_billing_provider(crate::llm::billing_provider::BillingProvider::from(
            provider,
        ));
        key
    }

    fn context(&self) -> Result<&CodingAgentContext, &'static str> {
        self.context
            .get()
            .ok_or("Pi driver is not attached to a workspace")
    }

    fn configured_providers(&self) -> Option<Vec<ProviderKind>> {
        self.context.get()?.llm.read().ok()?.configured_providers()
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
        "Pi"
    }

    fn binary_name(&self) -> &str {
        managed::BINARY_NAME
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            sign_in_kind: SignInKind::None,
            mcp_sign_in_trigger: McpSignInTrigger::None,
            supports_side_questions: true,
            supports_session_copy: false,
            supports_cache_keep_alive: false,
            supports_plan_gate: true,
            supports_account_pin: false,
            supports_model_discovery: false,
            supports_managed_install: true,
            supports_mid_turn_queueing: true,
            permission_model: PermissionModel::GateExtension,
            skill_invocation: SkillInvocation::SkillPrefix,
        }
    }

    fn protected_path_markers(&self) -> &'static [&'static str] {
        &[".pi/"]
    }

    fn pref_specs(&self) -> Vec<&'static PrefSpec> {
        crate::prefs::ALL_SPECS.to_vec()
    }

    fn binary_path_pref_key(&self) -> &'static str {
        crate::prefs::CODING_AGENT_PI_PATH.key()
    }

    fn default_model_pref_key(&self) -> &'static str {
        crate::prefs::MODEL_PI.key()
    }

    fn default_effort_pref_key(&self) -> &'static str {
        crate::prefs::REASONING_PI.key()
    }

    fn ladder_pref_key(&self) -> &'static str {
        crate::prefs::INTELLIGENCE_LADDER_PI.key()
    }

    fn upstream_install_spec(&self) -> Option<&'static UpstreamSpec> {
        Some(&managed::UPSTREAM)
    }

    fn protocol_revision(&self) -> Option<u32> {
        Some(managed::PROTOCOL_REVISION)
    }

    async fn managed_install_usable(&self, root: &Path, routes: &ModelRoutes) -> bool {
        managed::settings_provider_available(root, routes).await
    }

    fn extra_routes(&self, context: AgentRouteContext) -> Router {
        crate::pi_model_route::router(context, self.keys.clone())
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
            self.keys.clone(),
            context.model_registry.clone(),
            context.llm.clone(),
        )
        .spawn(args, cancel)
        .await
    }

    async fn detect_binary(&self, override_path: Option<&str>) -> AgentBinaryStatus {
        managed::UPSTREAM.detect_binary(
            override_path,
            self.display_name(),
            self.binary_path_pref_key(),
        )
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        match self.configured_providers() {
            Some(configured) => models::pi_model_options_for(&self.model_registry, &configured),
            None => models::pi_model_options(&self.model_registry),
        }
    }

    fn effort_options(&self) -> Vec<CcMenuOption> {
        models::pi_effort_options()
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        let configured = self.configured_providers();
        let options = match configured.as_deref() {
            Some(configured) => models::pi_model_options_for(&self.model_registry, configured),
            None => models::pi_model_options(&self.model_registry),
        };
        if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
            if offered_row(&options, model).is_none() {
                let pinned = match configured.as_deref() {
                    Some(configured) => {
                        models::pi_pinned_model_option_for(&self.model_registry, configured, model)
                    }
                    None => models::pi_pinned_model_option(&self.model_registry, model),
                };
                if let Some(pinned) = pinned {
                    return crate::llm::coding_agent_models::validate_effort_against(
                        self.id().as_str(),
                        Some(model),
                        effort,
                        &[pinned],
                        &self.effort_options(),
                    );
                }
                return Err(format!("Pi does not offer model '{model}'"));
            }
        }
        crate::llm::coding_agent_models::validate_effort_against(
            self.id().as_str(),
            model,
            effort,
            &options,
            &self.effort_options(),
        )
    }

    fn clamp_default_effort(&self, model: &str, effort: &str) -> Option<String> {
        let configured = self.configured_providers();
        models::clamp_pi_effort(&self.model_registry, configured.as_deref(), model, effort)
    }

    async fn live_route_fingerprint(
        &self,
        pool: &PgPool,
        routes: &ModelRoutes,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Option<String> {
        let model = model?;
        let wire_family = crate::pi_session_keys::resolve_pi_wire_family(
            &routes.registry,
            &routes.configured,
            model,
        );
        let clamped_effort = effort.and_then(|e| {
            models::clamp_pi_effort(&routes.registry, Some(&routes.configured), model, e)
        });
        let billing_provider = crate::billing::attribution(pool, routes, Some(model))
            .await
            .provider_id();
        Some(format!(
            "{wire_family:?}|{clamped_effort:?}|{billing_provider:?}"
        ))
    }

    fn discover_repo_commands(&self, root: &Path) -> Option<CcCommandsInfo> {
        Some(CcCommandsInfo {
            builtin_commands: crate::runtime::agent_commands::scan_repo_commands(root),
            skill_commands: Vec::new(),
        })
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        models::pi_effort_vocabulary()
    }

    fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
        LadderSurface::from(self.id.clone()).shipped_pairs()
    }

    fn uses_workspace_provider_routes(&self) -> bool {
        true
    }

    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool {
        match raw_tool {
            "command_execution" => CanonicalTool::Command {
                persisted_name: "Bash",
                auto_allow_safe_without_opt_in: true,
            },
            _ => canonicalize_standard_file_tool(raw_tool),
        }
    }

    fn allows_broad_grant(&self, tool: &str) -> bool {
        !FILE_TOOL_NO_BROAD.contains(&tool)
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
        Some(crate::prompt::rules())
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
        crate::pi_side_question::ask_side_question(
            args,
            &self.keys,
            &context.model_registry,
            &configured,
            question,
            images,
            deadline,
        )
        .await
    }
}
