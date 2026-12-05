use std::path::Path;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use axum::Router;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::core::preference_catalog::PrefSpec;
use crate::engine::managed_binary::InstallSpec;
use crate::engine::types::{CcCommandsInfo, ChatImage};
use crate::llm::coding_agent_models::CcMenuOption;
use crate::llm::intelligence_rungs::{LadderSurface, SurfacePair};
use crate::llm::model_registry::ProviderKind;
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
}

impl Default for PiDriver {
    fn default() -> Self {
        Self {
            id: lucidos_core::runtime::CodingAgent::Pi.agent_id(),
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
        "Pi"
    }

    fn binary_name(&self) -> &str {
        crate::install_pin::BINARY_NAME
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

    fn managed_install_spec(&self) -> Option<&'static InstallSpec> {
        Some(managed::spec())
    }

    fn pinned_install_event(
        &self,
        event: &crate::engine::managed_binary::InstallEvent,
        actor: Option<crate::engine::thread_events::MessageOrigin>,
    ) -> Option<crate::engine::event_bus::SystemEvent> {
        Some(managed::pinned_install_event(event, actor))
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
        detect_binary(override_path)
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        Arc::clone(models::pi_model_options())
    }

    fn effort_options(&self) -> &'static [CcMenuOption] {
        models::pi_reasoning_effort_options()
    }

    fn command_definitions(&self) -> serde_json::Value {
        models::pi_command_definitions()
    }

    fn validate_model_id(&self, value: &str) -> Result<(), String> {
        models::validate_pi_model_id(value)
    }

    fn validate_effort(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<String>, String> {
        models::validate_pi_effort(model, effort)
    }

    fn context_window(&self, model: &str) -> Option<usize> {
        models::context_window_for_pi_model(model)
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

fn detect_binary(override_path: Option<&str>) -> AgentBinaryStatus {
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
        Ok(Some(binary)) => AgentBinaryStatus {
            valid: true,
            path: Some(binary.path.display().to_string()),
            source,
            version: binary.version,
            error: None,
        },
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
