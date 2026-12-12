use crate::test_support::test_db_url;

pub async fn boot_mock_engine(
    db: &str,
) -> (
    std::sync::Arc<crate::engine::LucidosEngine>,
    tempfile::TempDir,
) {
    boot_mock_engine_with_host(
        db,
        std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
    )
    .await
}

pub fn test_coding_agent_drivers() -> Vec<std::sync::Arc<dyn crate::runtime::CodingAgentDriver>> {
    use crate::core::preference_catalog::{
        PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefSpec, PrefValue,
        CODING_AGENT_EFFORTS,
    };
    use crate::engine::thread_events::auto_compact::TRIAL_MODES;
    use crate::llm::coding_agent_models::{
        context_window_from_options, validate_effort_against, validate_model_against,
        validate_model_id_against, CcMenuOption, MenuOptionsFile,
    };
    use crate::llm::intelligence_rungs::{LadderSurface, SurfacePair};
    use crate::runtime::agent_commands::{
        model_and_effort_commands, scan_repo_commands, scan_repo_commands_and_skills,
    };
    use crate::runtime::agent_driver::CodingAgentDriver;
    use crate::runtime::agent_sign_in::{mcp_login_suggestion, SignInReason, SignInSuggestion};
    use crate::runtime::binary_probe::detect_cli_binary;
    use crate::runtime::{AgentId, CodingAgent};
    use async_trait::async_trait;
    use std::sync::{Arc, OnceLock};
    use tokio_util::sync::CancellationToken;

    fn cc_menu() -> &'static MenuOptionsFile {
        static FILE: OnceLock<MenuOptionsFile> = OnceLock::new();
        FILE.get_or_init(|| {
            serde_json::from_str(include_str!(
                "../../lucidos-agent-claude-code/src/cc_menu_options.json"
            ))
            .expect("cc_menu_options.json")
        })
    }
    fn cc_offered_models() -> &'static [CcMenuOption] {
        static OFFERED: OnceLock<Vec<CcMenuOption>> = OnceLock::new();
        OFFERED.get_or_init(|| {
            cc_menu()
                .models
                .iter()
                .filter(|m| m.offered)
                .cloned()
                .collect()
        })
    }
    fn codex_menu() -> &'static MenuOptionsFile {
        static FILE: OnceLock<MenuOptionsFile> = OnceLock::new();
        FILE.get_or_init(|| {
            serde_json::from_str(include_str!(
                "../../lucidos-agent-codex/src/codex_menu_options.json"
            ))
            .expect("codex_menu_options.json")
        })
    }
    fn pi_menu() -> &'static MenuOptionsFile {
        static FILE: OnceLock<MenuOptionsFile> = OnceLock::new();
        FILE.get_or_init(|| {
            const PI_ACCEPTED_EFFORTS: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];
            let rows: Vec<CcMenuOption> = serde_json::from_str(include_str!(
                "../../lucidos-agent-pi/src/pi_menu_options.json"
            ))
            .expect("pi_menu_options.json");
            let models: Vec<CcMenuOption> = rows
                .into_iter()
                .map(|mut row| {
                    let provider = if row.value.starts_with("claude-") {
                        crate::llm::ProviderKind::Anthropic
                    } else if row.value.starts_with("gpt-") {
                        crate::llm::ProviderKind::OpenAi
                    } else if row.value.starts_with("grok-") {
                        crate::llm::ProviderKind::XAi
                    } else if row.value.starts_with("gemini-") {
                        crate::llm::ProviderKind::Vertex
                    } else if row.value.ends_with("-free") {
                        crate::llm::ProviderKind::OpenCodeFree
                    } else {
                        crate::llm::ProviderKind::OpenRouter
                    };
                    row.reasoning_efforts = Some(
                        crate::llm::supported_efforts(provider, &row.value)
                            .iter()
                            .filter(|tier| PI_ACCEPTED_EFFORTS.contains(tier))
                            .map(|tier| tier.to_string())
                            .collect(),
                    );
                    row
                })
                .collect();
            let reasoning_efforts = crate::llm::EFFORT_LADDER
                .iter()
                .copied()
                .filter(|tier| PI_ACCEPTED_EFFORTS.contains(tier))
                .filter(|tier| {
                    models.iter().any(|row| {
                        row.reasoning_efforts
                            .as_deref()
                            .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                    })
                })
                .map(|tier| {
                    let supported_models: Vec<String> = models
                        .iter()
                        .filter(|row| {
                            row.reasoning_efforts
                                .as_deref()
                                .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                        })
                        .map(|row| row.value.clone())
                        .collect();
                    CcMenuOption {
                        value: tier.to_string(),
                        label: tier.to_string(),
                        description: String::new(),
                        supported_models: Some(supported_models),
                        resolved_model: None,
                        moving_alias: false,
                        context_window: None,
                        reasoning_efforts: None,
                        default_effort: None,
                        offered: true,
                    }
                })
                .collect();
            MenuOptionsFile {
                models,
                reasoning_efforts,
            }
        })
    }
    fn cc_efforts() -> &'static [&'static str] {
        CODING_AGENT_EFFORTS
    }
    fn codex_efforts() -> &'static [&'static str] {
        CODING_AGENT_EFFORTS
    }
    fn pi_efforts() -> &'static [&'static str] {
        &["low", "medium", "high", "xhigh"]
    }
    fn copilot_menu() -> &'static MenuOptionsFile {
        static FILE: OnceLock<MenuOptionsFile> = OnceLock::new();
        FILE.get_or_init(|| {
            let rows: Vec<CcMenuOption> = serde_json::from_str(include_str!(
                "../../lucidos-agent-copilot/src/copilot_menu_options.json"
            ))
            .expect("copilot_menu_options.json");
            let models: Vec<CcMenuOption> = rows
                .into_iter()
                .map(|mut row| {
                    if row.reasoning_efforts.is_none() {
                        row.reasoning_efforts = Some(
                            crate::llm::supported_efforts(
                                crate::llm::ProviderKind::GitHubCopilot,
                                &row.value,
                            )
                            .iter()
                            .filter(|tier| CODING_AGENT_EFFORTS.contains(tier))
                            .map(|tier| tier.to_string())
                            .collect(),
                        );
                    }
                    row
                })
                .collect();
            let reasoning_efforts = crate::llm::EFFORT_LADDER
                .iter()
                .copied()
                .filter(|tier| CODING_AGENT_EFFORTS.contains(tier))
                .filter(|tier| {
                    models.iter().any(|row| {
                        row.reasoning_efforts
                            .as_deref()
                            .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                    })
                })
                .map(|tier| {
                    let supported_models: Vec<String> = models
                        .iter()
                        .filter(|row| {
                            row.reasoning_efforts
                                .as_deref()
                                .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                        })
                        .map(|row| row.value.clone())
                        .collect();
                    CcMenuOption {
                        value: tier.to_string(),
                        label: tier.to_string(),
                        description: String::new(),
                        supported_models: Some(supported_models),
                        resolved_model: None,
                        moving_alias: false,
                        context_window: None,
                        reasoning_efforts: None,
                        default_effort: None,
                        offered: true,
                    }
                })
                .collect();
            MenuOptionsFile {
                models,
                reasoning_efforts,
            }
        })
    }
    fn copilot_efforts() -> &'static [&'static str] {
        CODING_AGENT_EFFORTS
    }

    fn validate_cc_model(value: &str) -> Result<(), String> {
        validate_model_id_against("claude-code", value, cc_offered_models())
    }
    fn validate_codex_model(value: &str) -> Result<(), String> {
        validate_model_id_against("codex", value, codex_menu().models.as_slice())
    }
    fn validate_pi_model(value: &str) -> Result<(), String> {
        validate_model_id_against("pi", value, pi_menu().models.as_slice())
    }
    fn validate_copilot_model(value: &str) -> Result<(), String> {
        validate_model_id_against("copilot", value, copilot_menu().models.as_slice())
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
            validate: validate_cc_model,
            allowed_hint: "a model id Claude Code offers",
        },
        default: PrefDefault::Value("claude-opus-5-5"),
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
            validate: validate_codex_model,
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
        value: PrefValue::Enum(CODING_AGENT_EFFORTS),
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
            validate: validate_pi_model,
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
            validate: validate_copilot_model,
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
    }

    impl TestDriver {
        fn menu(&self) -> &'static MenuOptionsFile {
            match self.agent {
                CodingAgent::ClaudeCode => cc_menu(),
                CodingAgent::Codex => codex_menu(),
                CodingAgent::Pi => pi_menu(),
                CodingAgent::Copilot => copilot_menu(),
            }
        }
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
            match self.agent {
                CodingAgent::ClaudeCode => Arc::from(cc_offered_models()),
                _ => Arc::from(self.menu().models.as_slice()),
            }
        }
        fn effort_options(&self) -> &'static [CcMenuOption] {
            self.menu().reasoning_efforts.as_slice()
        }
        fn command_definitions(&self) -> serde_json::Value {
            model_and_effort_commands(
                &self.model_options(),
                self.menu().reasoning_efforts.as_slice(),
            )
        }
        fn validate_model_id(&self, value: &str) -> Result<(), String> {
            validate_model_id_against(self.id.as_str(), value, &self.model_options())
        }
        fn validate_model(&self, model: Option<&str>) -> Result<Option<String>, String> {
            validate_model_against(self.id.as_str(), model, &self.model_options())
        }
        fn validate_effort(
            &self,
            model: Option<&str>,
            effort: Option<&str>,
        ) -> Result<Option<String>, String> {
            if self.agent == CodingAgent::Pi {
                let Some(effort) = effort.map(str::trim).filter(|e| !e.is_empty()) else {
                    return Ok(None);
                };
                let model = model.map(str::trim).unwrap_or("");
                if model.is_empty() && pi_efforts().contains(&effort) {
                    return Ok(Some(effort.to_string()));
                }
                if !model.is_empty()
                    && crate::llm::coding_agent_models::offered_row(
                        self.menu().models.as_slice(),
                        model,
                    )
                    .is_none()
                {
                    return Err(format!("Pi does not offer model '{model}'"));
                }
            }
            if self.agent == CodingAgent::Copilot {
                let Some(raw) = effort.map(str::trim).filter(|e| !e.is_empty()) else {
                    return Ok(None);
                };
                let model_trimmed = model.map(str::trim).unwrap_or("");
                let normalized = if raw.eq_ignore_ascii_case("standard")
                    && (model_trimmed.is_empty() || model_trimmed == "fusion")
                {
                    "medium"
                } else {
                    raw
                };
                if model_trimmed.is_empty() && copilot_efforts().contains(&normalized) {
                    return Ok(Some(normalized.to_string()));
                }
                if !model_trimmed.is_empty()
                    && crate::llm::coding_agent_models::offered_row(
                        self.menu().models.as_slice(),
                        model_trimmed,
                    )
                    .is_none()
                {
                    return Err(format!("Copilot does not offer model '{model_trimmed}'"));
                }
                return validate_effort_against(
                    self.id.as_str(),
                    Some(model_trimmed),
                    Some(normalized),
                    &self.model_options(),
                    self.menu().reasoning_efforts.as_slice(),
                );
            }
            validate_effort_against(
                self.id.as_str(),
                model,
                effort,
                &self.model_options(),
                self.menu().reasoning_efforts.as_slice(),
            )
        }
        fn context_window(&self, model: &str) -> Option<usize> {
            context_window_from_options(self.menu().models.as_slice(), model)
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
            _args: crate::runtime::agent_runtime::SpawnArgs<'_>,
            _cancel: CancellationToken,
        ) -> Result<
            crate::runtime::agent_runtime::RunningAgent,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            Err("test driver cannot spawn".into())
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
        }),
    ]
}

pub fn test_coding_agent_registry() -> crate::runtime::AgentRegistry {
    let drivers = test_coding_agent_drivers();
    let default_id = drivers[0].id().clone();
    crate::runtime::AgentRegistry::new(drivers, default_id)
        .expect("test coding-agent registry is valid")
}

pub async fn boot_mock_engine_with_host(
    db: &str,
    agent_host: std::sync::Arc<dyn crate::engine::agent_host::AgentHost>,
) -> (
    std::sync::Arc<crate::engine::LucidosEngine>,
    tempfile::TempDir,
) {
    crate::core::secret_store::key_store::install_test_key_store();
    let workspace = tempfile::tempdir().unwrap();
    let engine = std::sync::Arc::new(
        crate::engine::LucidosEngine::new_with_settlement(
            workspace.path().to_path_buf(),
            &test_db_url(db),
            crate::llm::ProviderBuildContext {
                default_model: "mock".into(),
                model_is_mock: true,
                vertex_project_id: String::new(),
                vertex_location: crate::llm::vertex_defaults::location_handle(String::new()),
                vertex_token_cache: None,
                model_registry: Default::default(),
                not_served: Default::default(),
                claude_gateway_access: None,
                chatgpt_plan_access: None,
                github_copilot_token_cache: None,
            },
            agent_host,
            Box::new(crate::engine::provider_test_support::TestProviders::default()),
            std::sync::Arc::new(crate::runtime::StubAgentBackend),
            test_coding_agent_drivers(),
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
