use crate::llm::model_registry_db::migrated_test_registry;
use crate::llm::ModelRegistry;
use crate::runtime::CodingAgentDriver;
use crate::test_support::test_db_url;
use std::sync::Arc;

pub async fn boot_mock_engine(db: &str) -> (Arc<crate::engine::LucidosEngine>, tempfile::TempDir) {
    boot_mock_engine_with_host(
        db,
        Arc::new(crate::engine::agent_host::NoAgentHost::default()),
    )
    .await
}

pub type TestModelSource = Arc<dyn Fn() -> ModelRegistry + Send + Sync>;

pub fn test_coding_agent_drivers(models: TestModelSource) -> Vec<Arc<dyn CodingAgentDriver>> {
    use crate::core::preference_catalog::{
        PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefSpec, PrefValue,
        CODING_AGENT_EFFORTS,
    };
    use crate::engine::thread_events::auto_compact::TRIAL_MODES;
    use crate::llm::coding_agent_models::{
        default_model_option, CcMenuOption, ContextWindowSource, CuratedMenuPolicy,
        CODEX_ADDITIONAL_MODEL_EFFORTS, CODEX_EFFORTS, CODEX_RESTRICTED_EFFORTS,
    };
    use crate::llm::intelligence_rungs::{LadderSurface, SurfacePair};
    use crate::llm::model_registry::{ModelRouting, ProviderKind};
    use crate::runtime::agent_commands::{scan_repo_commands, scan_repo_commands_and_skills};
    use crate::runtime::agent_sign_in::{mcp_login_suggestion, SignInReason, SignInSuggestion};
    use crate::runtime::binary_probe::detect_cli_binary;
    use crate::runtime::{AgentId, CodingAgent};
    use async_trait::async_trait;
    use tokio_util::sync::CancellationToken;

    const PI_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];
    const CC_ALIASES: &[(&str, &str)] = &[
        ("opus", "Opus (latest)"),
        ("opus[1m]", "Opus (latest, 1M)"),
        ("sonnet", "Sonnet (latest)"),
        ("haiku", "Haiku (latest)"),
    ];

    fn cc_dated_base(id: &str) -> &str {
        let base = id.split(['[', '@']).next().unwrap_or(id);
        base.rsplit_once('-')
            .filter(|(_, date)| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
            .map_or(base, |(base, _)| base)
    }
    fn cc_default() -> CcMenuOption {
        default_model_option("Use the default model for your plan")
    }
    fn codex_default() -> CcMenuOption {
        default_model_option("Use your Codex config's default model")
    }
    fn copilot_fusion() -> CcMenuOption {
        let mut row = CcMenuOption::named("fusion", "Copilot Fusion")
            .with_efforts(&["medium", "high", "max"]);
        row.default_effort = Some("medium".into());
        row
    }
    fn cc_companion(id: &str, option: &CcMenuOption) -> Option<CcMenuOption> {
        if option.context_window.is_some_and(|w| w >= 1_000_000)
            && (id.starts_with("claude-opus-") || id.starts_with("claude-sonnet-"))
            && !id.contains("[1m]")
        {
            let mut companion = option.clone();
            companion.value = format!("{}[1m]", cc_dated_base(id));
            companion.label = format!("{} (1M)", option.label);
            Some(companion)
        } else {
            None
        }
    }
    fn pi_provider(id: &str, row: &ModelRouting) -> Option<ProviderKind> {
        let native = if id.starts_with("claude-") {
            ProviderKind::Anthropic
        } else if id.starts_with("gpt-") {
            ProviderKind::OpenAi
        } else if id.starts_with("grok-") {
            ProviderKind::XAi
        } else if id.starts_with("gemini-") {
            ProviderKind::Vertex
        } else if id.ends_with("-free") {
            ProviderKind::OpenCodeFree
        } else {
            ProviderKind::OpenRouter
        };
        row.routes
            .iter()
            .min_by_key(|r| r.provider != native)
            .map(|r| r.provider)
    }
    fn stub_policy(agent: CodingAgent) -> CuratedMenuPolicy {
        match agent {
            CodingAgent::ClaudeCode => CuratedMenuPolicy {
                leading_option: Some(cc_default),
                route_provider: |id, _| {
                    id.starts_with("claude-").then_some(ProviderKind::Anthropic)
                },
                effort_vocabulary: CODING_AGENT_EFFORTS,
                context_window: ContextWindowSource::ProviderOrFirstRoute,
                companion_row: Some(cc_companion),
                trailing_aliases: CC_ALIASES,
                restricted_effort_tiers: &[],
                additional_model_efforts: &[],
            },
            CodingAgent::Codex => CuratedMenuPolicy {
                leading_option: Some(codex_default),
                route_provider: |id, row| {
                    (id.starts_with("gpt-")
                        && row.routes.iter().any(|r| {
                            matches!(r.provider, ProviderKind::ChatGptPlan | ProviderKind::OpenAi)
                        }))
                    .then_some(ProviderKind::ChatGptPlan)
                },
                effort_vocabulary: CODEX_EFFORTS,
                context_window: ContextWindowSource::None,
                companion_row: None,
                trailing_aliases: &[],
                restricted_effort_tiers: CODEX_RESTRICTED_EFFORTS,
                additional_model_efforts: CODEX_ADDITIONAL_MODEL_EFFORTS,
            },
            CodingAgent::Copilot => CuratedMenuPolicy {
                leading_option: Some(copilot_fusion),
                route_provider: |_, row| {
                    row.routes
                        .iter()
                        .any(|r| r.provider == ProviderKind::GitHubCopilot)
                        .then_some(ProviderKind::GitHubCopilot)
                },
                effort_vocabulary: CODING_AGENT_EFFORTS,
                context_window: ContextWindowSource::Provider,
                companion_row: None,
                trailing_aliases: &[],
                restricted_effort_tiers: &[],
                additional_model_efforts: &[],
            },
            CodingAgent::Pi => CuratedMenuPolicy {
                leading_option: None,
                route_provider: pi_provider,
                effort_vocabulary: PI_EFFORTS,
                context_window: ContextWindowSource::None,
                companion_row: None,
                trailing_aliases: &[],
                restricted_effort_tiers: &[],
                additional_model_efforts: &[],
            },
        }
    }

    fn cc_efforts() -> &'static [&'static str] {
        CODING_AGENT_EFFORTS
    }
    fn codex_efforts() -> &'static [&'static str] {
        CODEX_EFFORTS
    }
    fn pi_efforts() -> &'static [&'static str] {
        PI_EFFORTS
    }
    fn copilot_efforts() -> &'static [&'static str] {
        CODING_AGENT_EFFORTS
    }

    static CC_PATH: PrefSpec = PrefSpec {
        key: "coding_agent_claude_path",
        label: "Claude Code binary path",
        access: PrefAccess::Agent,
        scope: PrefScope::Global,
        value: PrefValue::Text,
        default: PrefDefault::Unset("auto-detected"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CC_PERMISSION_MODE: PrefSpec = PrefSpec {
        key: "coding_agent_claude_permission_mode",
        label: "Claude Code permission mode",
        access: PrefAccess::Agent,
        scope: PrefScope::Global,
        value: PrefValue::Enum(&["accept-edits", "auto"]),
        default: PrefDefault::Value("accept-edits"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CC_AUTO_COMPACT_TRIAL: PrefSpec = PrefSpec {
        key: "coding_agent_auto_compact_trial",
        label: "Auto-compact trial",
        access: PrefAccess::Agent,
        scope: PrefScope::Global,
        value: PrefValue::Enum(TRIAL_MODES),
        default: PrefDefault::Value("off"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CC_MODEL: PrefSpec = PrefSpec {
        key: "model_claude_code",
        label: "Claude Code default model",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::AgentModel {
            allowed_hint: "a model id Claude Code offers",
        },
        default: PrefDefault::Value("claude-opus-5-6"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CC_EFFORT: PrefSpec = PrefSpec {
        key: "reasoning_claude_code",
        label: "Claude Code default effort",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::Enum(CODING_AGENT_EFFORTS),
        default: PrefDefault::Value("medium"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CC_LADDER: PrefSpec = PrefSpec {
        key: "intelligence_ladder_claude_code",
        label: "Claude Code intelligence ladder",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::IntelligenceLadder(cc_efforts),
        default: PrefDefault::Unset("test"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CODEX_PATH: PrefSpec = PrefSpec {
        key: "coding_agent_codex_path",
        label: "Codex binary path",
        access: PrefAccess::Agent,
        scope: PrefScope::Global,
        value: PrefValue::Text,
        default: PrefDefault::Unset("auto-detected"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CODEX_MODEL: PrefSpec = PrefSpec {
        key: "model_codex",
        label: "Codex default model",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::AgentModel {
            allowed_hint: "a model id Codex offers",
        },
        default: PrefDefault::Value("gpt-6.2-sol"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CODEX_EFFORT: PrefSpec = PrefSpec {
        key: "reasoning_codex",
        label: "Codex default effort",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::Enum(CODEX_EFFORTS),
        default: PrefDefault::Value("medium"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static CODEX_LADDER: PrefSpec = PrefSpec {
        key: "intelligence_ladder_codex",
        label: "Codex intelligence ladder",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::IntelligenceLadder(codex_efforts),
        default: PrefDefault::Unset("test"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static PI_PATH: PrefSpec = PrefSpec {
        key: "coding_agent_pi_path",
        label: "Pi binary path",
        access: PrefAccess::Agent,
        scope: PrefScope::Global,
        value: PrefValue::Text,
        default: PrefDefault::Unset("managed pi"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static PI_MODEL: PrefSpec = PrefSpec {
        key: "model_pi",
        label: "Pi default model",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::AgentModel {
            allowed_hint: "a model id Pi offers",
        },
        default: PrefDefault::Value("gemini-4-neon"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static PI_EFFORT: PrefSpec = PrefSpec {
        key: "reasoning_pi",
        label: "Pi default effort",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::DynamicEnum(pi_efforts),
        default: PrefDefault::Value("medium"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static PI_LADDER: PrefSpec = PrefSpec {
        key: "intelligence_ladder_pi",
        label: "Pi intelligence ladder",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::IntelligenceLadder(pi_efforts),
        default: PrefDefault::Unset("test"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static COPILOT_PATH: PrefSpec = PrefSpec {
        key: "coding_agent_copilot_path",
        label: "Copilot binary path",
        access: PrefAccess::Agent,
        scope: PrefScope::Global,
        value: PrefValue::Text,
        default: PrefDefault::Unset("managed copilot"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static COPILOT_MODEL: PrefSpec = PrefSpec {
        key: "model_copilot",
        label: "Copilot default model",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::AgentModel {
            allowed_hint: "a model id Copilot offers",
        },
        default: PrefDefault::Value("fusion"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static COPILOT_EFFORT: PrefSpec = PrefSpec {
        key: "reasoning_copilot",
        label: "Copilot default effort",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::DynamicEnum(copilot_efforts),
        default: PrefDefault::Value("medium"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };
    static COPILOT_LADDER: PrefSpec = PrefSpec {
        key: "intelligence_ladder_copilot",
        label: "Copilot intelligence ladder",
        access: PrefAccess::Human { hint: "test" },
        scope: PrefScope::Global,
        value: PrefValue::IntelligenceLadder(copilot_efforts),
        default: PrefDefault::Unset("test"),
        description: "test",
        side_effect: PrefSideEffect::None,
    };

    struct TestDriver {
        agent: CodingAgent,
        id: AgentId,
        specs: Vec<&'static PrefSpec>,
        binary_key: &'static str,
        permission_mode_key: Option<&'static str>,
        model_key: &'static str,
        effort_key: &'static str,
        ladder_key: &'static str,
        models: TestModelSource,
    }

    #[async_trait]
    impl CodingAgentDriver for TestDriver {
        fn id(&self) -> &AgentId {
            &self.id
        }
        fn display_name(&self) -> &str {
            self.agent.display_name()
        }
        fn review_unavailable_reason(&self) -> Option<&'static str> {
            crate::runtime::AgentRegistry::test_builtin()
                .get_agent(self.agent)
                .and_then(|d| d.review_unavailable_reason())
        }
        fn binary_name(&self) -> &str {
            match self.agent {
                CodingAgent::ClaudeCode => "claude",
                CodingAgent::Codex => "codex",
                CodingAgent::Pi => "pi",
                CodingAgent::Copilot => "copilot",
            }
        }
        fn capabilities(&self) -> crate::runtime::AgentCapabilities {
            crate::runtime::AgentRegistry::test_builtin()
                .capabilities(&self.id)
                .unwrap_or_default()
        }
        fn legacy_branch_prefixes(&self) -> &'static [&'static str] {
            crate::runtime::AgentRegistry::test_builtin()
                .get_agent(self.agent)
                .map(|d| d.legacy_branch_prefixes())
                .unwrap_or(&[])
        }
        fn protected_path_markers(&self) -> &'static [&'static str] {
            crate::runtime::AgentRegistry::test_builtin()
                .get_agent(self.agent)
                .map(|d| d.protected_path_markers())
                .unwrap_or(&[])
        }
        fn pref_specs(&self) -> Vec<&'static PrefSpec> {
            self.specs.clone()
        }
        fn binary_path_pref_key(&self) -> &'static str {
            self.binary_key
        }
        fn permission_mode_pref_key(&self) -> Option<&'static str> {
            self.permission_mode_key
        }
        fn default_model_pref_key(&self) -> &'static str {
            self.model_key
        }
        fn default_effort_pref_key(&self) -> &'static str {
            self.effort_key
        }
        fn ladder_pref_key(&self) -> &'static str {
            self.ladder_key
        }
        fn sign_in_suggestion(
            &self,
            target: &crate::engine::thread_events::AgentSignInTarget,
            reason: SignInReason,
            gateway: bool,
            binary_override: Option<&str>,
        ) -> Option<SignInSuggestion> {
            use crate::engine::thread_events::AgentSignInTarget;
            use std::ffi::OsStr;
            match (self.agent, target) {
                (CodingAgent::ClaudeCode, AgentSignInTarget::McpServer { name }) => {
                    mcp_login_suggestion(
                        OsStr::new(binary_override.unwrap_or("claude")),
                        name,
                        reason,
                    )
                }
                (CodingAgent::ClaudeCode, AgentSignInTarget::ModelLogin) => {
                    let quoted = crate::runtime::agent_sign_in::shell_quote(
                        binary_override.unwrap_or("claude"),
                    );
                    if gateway {
                        Some(SignInSuggestion {
                            command: quoted,
                            label:
                                "Open Claude Code, then run /login to review and trust the gateway"
                                    .to_string(),
                        })
                    } else {
                        Some(SignInSuggestion {
                            command: format!("env BROWSER=false {quoted} auth login"),
                            label: "Sign in to Claude Code".to_string(),
                        })
                    }
                }
                (CodingAgent::Codex, AgentSignInTarget::McpServer { name }) => {
                    mcp_login_suggestion(
                        OsStr::new(binary_override.unwrap_or("codex")),
                        name,
                        reason,
                    )
                }
                (CodingAgent::Codex, AgentSignInTarget::ModelLogin) => None,
                (CodingAgent::Pi | CodingAgent::Copilot, _) => None,
            }
        }
        fn model_options(&self) -> Arc<[CcMenuOption]> {
            stub_policy(self.agent)
                .curated_options(&(self.models)())
                .into()
        }
        fn effort_options(&self) -> Vec<CcMenuOption> {
            stub_policy(self.agent).effort_options(&self.model_options())
        }
        fn context_window(&self, model: &str) -> Option<usize> {
            if self.agent == CodingAgent::ClaudeCode && model.contains("[1m]") {
                return None;
            }
            let id = if self.agent == CodingAgent::ClaudeCode {
                cc_dated_base(model)
            } else {
                model
            };
            stub_policy(self.agent)
                .pinned_option(&(self.models)(), id)
                .and_then(|row| row.context_window)
                .or_else(|| {
                    (self.agent == CodingAgent::ClaudeCode
                        && matches!(
                            id,
                            "claude-opus-4-8" | "claude-opus-4-7" | "claude-sonnet-5"
                        ))
                    .then_some(1_000_000)
                })
        }
        fn reconcile_model_id(&self, requested: Option<&str>, reported: &str) -> String {
            if !matches!(self.agent, CodingAgent::ClaudeCode) {
                return reported.to_string();
            }
            let normalized = if self.model_options().iter().any(|m| m.value == reported) {
                reported
            } else if reported.starts_with("claude-sonnet-4") {
                "sonnet"
            } else if reported == "claude-opus-4-6" || reported.starts_with("claude-opus-4-6-") {
                "opus"
            } else if reported.starts_with("claude-haiku-4") {
                "haiku"
            } else {
                reported
            };
            if let Some(orig_base) = requested.and_then(|o| o.strip_suffix("[1m]")) {
                if orig_base == normalized || orig_base == reported {
                    return format!("{normalized}[1m]");
                }
            }
            normalized.to_string()
        }
        fn substituted_model_id(
            &self,
            _requested: Option<&str>,
            _reported: &str,
        ) -> Option<String> {
            None
        }
        fn is_model_refused(&self, _model: &str) -> bool {
            false
        }
        fn discover_repo_commands(
            &self,
            repo_root: &std::path::Path,
        ) -> Option<crate::engine::types::CcCommandsInfo> {
            match self.agent {
                CodingAgent::ClaudeCode => None,
                CodingAgent::Codex => Some(scan_repo_commands_and_skills(repo_root)),
                CodingAgent::Pi | CodingAgent::Copilot => {
                    Some(crate::engine::types::CcCommandsInfo {
                        builtin_commands: scan_repo_commands(repo_root),
                        skill_commands: Vec::new(),
                    })
                }
            }
        }
        fn effort_vocabulary(&self) -> &'static [&'static str] {
            match self.agent {
                CodingAgent::ClaudeCode => cc_efforts(),
                CodingAgent::Codex => codex_efforts(),
                CodingAgent::Pi => pi_efforts(),
                CodingAgent::Copilot => copilot_efforts(),
            }
        }
        fn shipped_ladder_pairs(&self) -> &'static [SurfacePair] {
            LadderSurface::CodingAgent(self.id.clone()).shipped_pairs()
        }
        fn uses_workspace_provider_routes(&self) -> bool {
            self.agent == CodingAgent::Pi
        }
        async fn billing_attribution(
            &self,
            _pool: &sqlx::PgPool,
            routes: &crate::runtime::intelligence_ladder::ModelRoutes,
            model: Option<&str>,
        ) -> crate::engine::thread_events::billing_provider::BillingAttribution {
            use crate::engine::thread_events::billing_provider::{
                BillingAttribution, BillingEvidenceSource, UnresolvedBillingReason,
            };
            if self.agent != CodingAgent::Pi {
                return BillingAttribution::default();
            }
            let Some(route) = model.and_then(|model| {
                let routing = crate::llm::model_registry::routing_for(&routes.registry, model)?;
                crate::llm::model_registry::resolve_registered_route(&routing, None, |provider| {
                    routes.configured.contains(&provider)
                })
                .ok()
            }) else {
                return BillingAttribution::unresolved(
                    UnresolvedBillingReason::MissingEvidence,
                    BillingEvidenceSource::PiModelRoute,
                );
            };
            BillingAttribution::known(route.provider.into(), BillingEvidenceSource::PiModelRoute)
        }
        fn effort_in_force(
            &self,
            spawn_effort: Option<&str>,
            reported_effort: Option<String>,
        ) -> Option<String> {
            if self.agent == CodingAgent::ClaudeCode {
                spawn_effort.map(String::from)
            } else {
                reported_effort
            }
        }
        fn supports_held_blocks(&self) -> bool {
            self.agent == CodingAgent::ClaudeCode
        }
        fn supports_auto_compact(&self) -> bool {
            self.agent == CodingAgent::ClaudeCode
        }
        fn supports_notes_visibility(&self) -> bool {
            self.agent == CodingAgent::ClaudeCode
        }
        fn canonicalize_tool_name(&self, raw: &str) -> crate::runtime::agent_driver::CanonicalTool {
            crate::runtime::AgentRegistry::test_builtin()
                .get_agent(self.agent)
                .map(|d| d.canonicalize_tool_name(raw))
                .unwrap_or(crate::runtime::agent_driver::CanonicalTool::Other)
        }
        fn allows_broad_grant(&self, tool: &str) -> bool {
            crate::runtime::AgentRegistry::test_builtin()
                .get_agent(self.agent)
                .is_none_or(|d| d.allows_broad_grant(tool))
        }
        fn render_allowed_tools(&self, _grants: Vec<String>) -> Option<String> {
            None
        }
        async fn spawn(
            &self,
            args: crate::runtime::agent_runtime::SpawnArgs<'_>,
            _cancel: CancellationToken,
        ) -> Result<
            crate::runtime::agent_runtime::RunningAgent,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            Err(format!("test driver cannot spawn in repo {:?}", args.repo_name).into())
        }
        async fn is_binary_installed(&self, override_path: Option<&str>) -> bool {
            detect_cli_binary(
                self.binary_name(),
                std::ffi::OsString::from(self.binary_name()),
                override_path,
                self.binary_key,
            )
            .valid
        }
        async fn detect_binary(
            &self,
            override_path: Option<&str>,
        ) -> crate::runtime::agent_runtime::AgentBinaryStatus {
            detect_cli_binary(
                self.binary_name(),
                std::ffi::OsString::from(self.binary_name()),
                override_path,
                self.binary_key,
            )
        }
    }

    vec![
        Arc::new(TestDriver {
            agent: CodingAgent::ClaudeCode,
            id: CodingAgent::ClaudeCode.agent_id(),
            specs: vec![
                &CC_PATH,
                &CC_PERMISSION_MODE,
                &CC_AUTO_COMPACT_TRIAL,
                &CC_MODEL,
                &CC_EFFORT,
                &CC_LADDER,
            ],
            binary_key: "coding_agent_claude_path",
            permission_mode_key: Some("coding_agent_claude_permission_mode"),
            model_key: "model_claude_code",
            effort_key: "reasoning_claude_code",
            ladder_key: "intelligence_ladder_claude_code",
            models: models.clone(),
        }),
        Arc::new(TestDriver {
            agent: CodingAgent::Codex,
            id: CodingAgent::Codex.agent_id(),
            specs: vec![&CODEX_PATH, &CODEX_MODEL, &CODEX_EFFORT, &CODEX_LADDER],
            binary_key: "coding_agent_codex_path",
            permission_mode_key: None,
            model_key: "model_codex",
            effort_key: "reasoning_codex",
            ladder_key: "intelligence_ladder_codex",
            models: models.clone(),
        }),
        Arc::new(TestDriver {
            agent: CodingAgent::Pi,
            id: CodingAgent::Pi.agent_id(),
            specs: vec![&PI_PATH, &PI_MODEL, &PI_EFFORT, &PI_LADDER],
            binary_key: "coding_agent_pi_path",
            permission_mode_key: None,
            model_key: "model_pi",
            effort_key: "reasoning_pi",
            ladder_key: "intelligence_ladder_pi",
            models: models.clone(),
        }),
        Arc::new(TestDriver {
            agent: CodingAgent::Copilot,
            id: CodingAgent::Copilot.agent_id(),
            specs: vec![
                &COPILOT_PATH,
                &COPILOT_MODEL,
                &COPILOT_EFFORT,
                &COPILOT_LADDER,
            ],
            binary_key: "coding_agent_copilot_path",
            permission_mode_key: None,
            model_key: "model_copilot",
            effort_key: "reasoning_copilot",
            ladder_key: "intelligence_ladder_copilot",
            models,
        }),
    ]
}

pub fn test_coding_agent_registry() -> crate::runtime::AgentRegistry {
    let drivers = test_coding_agent_drivers(Arc::new(migrated_test_registry));
    let default_id = drivers[0].id().clone();
    crate::runtime::AgentRegistry::new(drivers, default_id)
        .expect("test coding-agent registry is valid")
}

pub async fn boot_mock_engine_with_host(
    db: &str,
    agent_host: Arc<dyn crate::engine::agent_host::AgentHost>,
) -> (Arc<crate::engine::LucidosEngine>, tempfile::TempDir) {
    boot_mock_engine_with_drivers(db, agent_host, default_drivers).await
}

fn default_drivers(registry: ModelRegistry) -> Vec<Arc<dyn CodingAgentDriver>> {
    test_coding_agent_drivers(Arc::new(move || registry.clone()))
}

pub async fn boot_mock_engine_with_context(
    db: &str,
    configure: impl FnOnce(&mut crate::llm::ProviderBuildContext),
) -> (Arc<crate::engine::LucidosEngine>, tempfile::TempDir) {
    boot_mock_engine_configured(
        db,
        Arc::new(crate::engine::agent_host::NoAgentHost::default()),
        default_drivers,
        configure,
    )
    .await
}

pub async fn boot_mock_engine_with_drivers(
    db: &str,
    agent_host: Arc<dyn crate::engine::agent_host::AgentHost>,
    drivers: impl FnOnce(ModelRegistry) -> Vec<Arc<dyn CodingAgentDriver>>,
) -> (Arc<crate::engine::LucidosEngine>, tempfile::TempDir) {
    boot_mock_engine_configured(db, agent_host, drivers, |_| {}).await
}

async fn boot_mock_engine_configured(
    db: &str,
    agent_host: Arc<dyn crate::engine::agent_host::AgentHost>,
    drivers: impl FnOnce(ModelRegistry) -> Vec<Arc<dyn CodingAgentDriver>>,
    configure: impl FnOnce(&mut crate::llm::ProviderBuildContext),
) -> (Arc<crate::engine::LucidosEngine>, tempfile::TempDir) {
    crate::core::secret_store::key_store::install_test_key_store();
    let workspace =
        tempfile::tempdir_in(tempfile::env::temp_dir().canonicalize().unwrap()).unwrap();
    let registry = ModelRegistry::default();
    let mut context = crate::llm::ProviderBuildContext {
        default_model: "mock".into(),
        model_is_mock: true,
        vertex_project_id: String::new(),
        vertex_location: crate::llm::vertex_defaults::location_handle(String::new()),
        vertex_token_cache: None,
        model_registry: registry.clone(),
        not_served: Default::default(),
        claude_gateway_access: None,
        chatgpt_plan_access: None,
        github_copilot_token_cache: None,
    };
    configure(&mut context);
    let engine = Arc::new(
        crate::engine::LucidosEngine::new_with_settlement(
            workspace.path().to_path_buf(),
            &test_db_url(db),
            context,
            agent_host,
            Box::new(crate::engine::provider_test_support::TestProviders::default()),
            Arc::new(crate::runtime::StubAgentBackend),
            drivers(registry),
            None,
            &crate::engine::restore_boot::NormalRestoreSettlement,
        )
        .await
        .unwrap(),
    );
    engine.set_self_arc(&engine);
    (engine, workspace)
}

pub async fn spawn_self_signed_ok_upstream() -> String {
    crate::net_config::install_crypto_provider();
    let (cert_pem, key_pem) = crate::test_support::self_signed_pem();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(cert_pem, key_pem)
        .await
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = axum::Router::new().fallback(|| async { "ok" });
    tokio::spawn(async move {
        let _ = axum_server::from_tcp_rustls(listener, tls)
            .serve(app.into_make_service())
            .await;
    });
    format!("https://127.0.0.1:{port}")
}
