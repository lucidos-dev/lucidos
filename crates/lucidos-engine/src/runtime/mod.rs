pub mod agent_backend;
pub mod agent_commands;
pub mod agent_driver;
pub mod agent_notes;
pub mod agent_registry;
pub mod agent_run_marker;
pub mod agent_runtime;
pub mod agent_sign_in;
pub use crate::core::agent_sandbox;
pub use crate::engine::thread_events::billing_provider;
pub mod browser_state;
pub use crate::llm::cc_model_discovery;
pub mod chat_ladder;
mod chat_ladder_policy;
pub use lucidos_core::runtime::claude_code_notes;
pub(crate) mod compile_mode;
pub mod intelligence_ladder;
mod intelligence_ladder_policy;
pub mod lucidos_cli;
pub mod pi_session_keys;
pub mod pty;
pub mod spawn_env;
#[cfg(any(test, feature = "test-support"))]
pub mod stub_executable;
pub(crate) use crate::core::temp_dirs;

#[cfg(test)]
use crate::llm::coding_agent_models::{
    cc_reasoning_effort_options, curated_coding_agent_model_options, effort_within_row_tiers,
    offered_cc_model_options, offered_row, validate_model_against, CcMenuOption,
};
#[cfg(test)]
use crate::llm::intelligence_rungs::strip_version_pin;

#[cfg(any(test, feature = "test-support"))]
pub use agent_backend::StubAgentBackend;
pub use agent_backend::{AgentBackend, BrowserBackend, CodingAgentContext, PythonBackend};
pub use agent_commands::{
    cc_command_definitions, codex_command_definitions, normalize_cc_model_id,
    pi_command_definitions, reconcile_cc_model, resolve_pi_wire_family, substituted_cc_model,
    CcSettingsScope,
};
#[cfg(any(test, feature = "test-support"))]
pub use agent_driver::StubAgentDriver;
pub use agent_driver::{CodingAgentDriver, LegacyCodingAgentDriver};
pub use agent_registry::AgentRegistry;
pub use agent_runtime::{
    AccountPin, AgentBinaryStatus, AgentEvent, AgentExitFacts, AgentInput, AgentPermissionRequest,
    AgentRuntime, CodingAgent, ControlRequest, InputWithdrawal, RunningAgent, SessionContextBlock,
    SessionCopyAsk, SessionCopyReply, SpawnArgs, WithdrawRequest, CC_MCP_ASK_USER_QUESTION_TOOL,
    CC_NATIVE_ASK_USER_QUESTION_TOOL, CC_PERMISSION_PROMPT_TOOL, CODEX_ASK_USER_QUESTION_TOOL,
    UNREQUESTED_INTERRUPT_ERROR,
};
pub use browser_state::{BrowserLogins, HeadlessBlocklist};
pub use lucidos_core::runtime::GROUP_TEARDOWN_GRACE;
pub use lucidos_core::runtime::{
    AgentCapabilities, AgentId, McpSignInTrigger, PermissionModel, SignInKind,
};

pub mod claude_code {
    pub use super::agent_commands::cc_command_definitions;
}

pub mod codex {
    pub use crate::llm::coding_agent_models::codex_model_options;
}

pub fn resolve_claude_binary(
    home: Option<&std::path::Path>,
    override_path: Option<&std::path::Path>,
) -> std::ffi::OsString {
    if let Some(p) = override_path {
        return p.as_os_str().to_os_string();
    }
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".local/bin/claude"));
        candidates.push(home.join(".claude/local/claude"));
    }
    candidates.push(std::path::PathBuf::from("/opt/homebrew/bin/claude"));
    candidates.push(std::path::PathBuf::from("/usr/local/bin/claude"));
    for c in candidates {
        if c.exists() {
            return c.into_os_string();
        }
    }
    std::ffi::OsString::from("claude")
}

pub fn resolve_codex_binary(
    home: Option<&std::path::Path>,
    override_path: Option<&std::path::Path>,
) -> std::ffi::OsString {
    if let Some(p) = override_path {
        return p.as_os_str().to_os_string();
    }
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".local/bin/codex"));
    }
    candidates.push(std::path::PathBuf::from("/opt/homebrew/bin/codex"));
    candidates.push(std::path::PathBuf::from("/usr/local/bin/codex"));
    for c in candidates {
        if c.exists() {
            return c.into_os_string();
        }
    }
    std::ffi::OsString::from("codex")
}

pub use crate::llm::coding_agent_models::{
    coding_agent_context_window, coding_agent_model_options, coding_agent_reasoning_effort_options,
    validate_coding_agent_effort, validate_coding_agent_model, validate_coding_agent_model_id,
};

/// INVARIANT: True for every wire tool name that raises a Lucidos QuestionCard.
///
/// ONE list, because two separate gates key on it and a name missing from
/// either produces a different broken flow:
///
/// - `api::internal::permission_prompt` auto-allows these, so the user is not
///   asked to approve the question before being shown it.
/// - `agent_session::run_session` suppresses their `CodingAgentToolCalled`, so
///   the `UserQuestionAsked` card is the only thing on the timeline instead of
///   a tool-call step stacked above it.
///
/// THREE names for two backends, which is the trap this function exists for.
/// Claude Code has its own built-in tool AND can reach the MCP one, because the
/// permission server it already mounts advertises `ask_user_question` alongside
/// `approve`; Codex mounts that same server under a different name. Both gates
/// knew only CC's native name and Codex's, so a CC session calling the MCP tool
/// got a permission card first and then a stray pending step above the question
/// for as long as the user took to answer (observed 2026-08-09).
///
/// Codex's name is accepted at the permission gate too. Nothing routes a Codex
/// call through `--permission-prompt-tool` (that flag is CC's), so it is inert
/// there; splitting the list per gate to express that would be two lists to
/// keep in step, which is the failure above.
///
/// SUPPRESSION IS THE EMIT ONLY. The `ToolUse` still increments
/// `tools_in_flight` at the run-loop call site, BEFORE this branch, because the
/// user may take ten minutes to answer and the watchdog must stay disarmed for
/// all of it. Folding that increment into the else arm on the reading that a
/// question tool_use is a no-op would euthanize the session mid-question.
pub fn is_user_question_tool(name: &str) -> bool {
    USER_QUESTION_TOOLS.contains(&name)
}

pub const USER_QUESTION_TOOLS: [&str; 4] = [
    CC_NATIVE_ASK_USER_QUESTION_TOOL,
    CC_MCP_ASK_USER_QUESTION_TOOL,
    CODEX_ASK_USER_QUESTION_TOOL,
    crate::core::pi_tools::QUESTION_TOOL,
];

/// INVARIANT: Whether the engine is running inside a packaged build (the macOS `.app` /
/// headless tarball / `install.sh` service all set `LUCIDOS_PACKAGED=1` — see
/// `desktop.rs::spawn_gateway` and `service.sh::service_runtime_env_pairs`).
/// Dev / e2e leave it unset. Used to fail fast on a missing bundled runtime
/// dependency in packaged while keeping dev's tolerant degrade-with-log path.
pub fn is_packaged() -> bool {
    std::env::var_os("LUCIDOS_PACKAGED").is_some_and(|v| v == "1")
}

/// INVARIANT: Effective resolution of a coding agent's CLI binary — the payload of
/// `GET /api/v1/coding-agents/binaries` (Settings → Coding Agents). Live
/// detection, recomputed per request: only an explicit user override is ever
/// persisted (the `coding_agent_*_path` preference), so a Homebrew upgrade or
/// installer move self-heals instead of leaving a stale stored path.
pub async fn installed_coding_agents(
    pool: &sqlx::PgPool,
    routes: &intelligence_ladder::ModelRoutes,
) -> Vec<CodingAgent> {
    let mut installed = Vec::new();
    for agent in CodingAgent::ALL {
        if coding_agent_is_installed_and_usable(pool, agent, routes).await {
            installed.push(agent);
        }
    }
    installed
}

pub async fn coding_agent_is_installed_and_usable(
    pool: &sqlx::PgPool,
    agent: CodingAgent,
    routes: &intelligence_ladder::ModelRoutes,
) -> bool {
    let path = match agent {
        CodingAgent::ClaudeCode => {
            crate::core::prefs::CODING_AGENT_CLAUDE_PATH
                .read(pool)
                .await
        }
        CodingAgent::Codex => crate::core::prefs::CODING_AGENT_CODEX_PATH.read(pool).await,
        CodingAgent::Pi => {
            let Ok(path) = crate::core::prefs::CODING_AGENT_PI_PATH
                .try_read(pool)
                .await
            else {
                return false;
            };
            return match crate::engine::pi_install::managed::root() {
                Ok(root) => {
                    crate::engine::pi_install::managed::usable(&root, path.as_deref(), routes).await
                }
                Err(_) => false,
            };
        }
    };
    detect_agent_binary(agent, path.as_deref()).valid
}

pub fn detect_agent_binary(agent: CodingAgent, override_path: Option<&str>) -> AgentBinaryStatus {
    if agent == CodingAgent::Pi {
        use crate::engine::pi_install::managed;
        return match managed::root().and_then(|root| managed::resolve(&root, override_path)) {
            Ok(binary) => AgentBinaryStatus {
                valid: binary.is_some(),
                path: binary.as_ref().map(|b| b.path.display().to_string()),
                source: if override_path.is_some() {
                    "override"
                } else {
                    "managed"
                },
                version: binary.and_then(|b| b.version),
                error: None,
            },
            Err(error) => AgentBinaryStatus {
                path: override_path.map(str::to_owned),
                source: if override_path.is_some() {
                    "override"
                } else {
                    "managed"
                },
                valid: false,
                version: None,
                error: Some(error.to_string()),
            },
        };
    }
    if let Some(raw) = override_path {
        let (label, pref_key) = match agent {
            CodingAgent::ClaudeCode => (
                "Claude Code (`claude`)",
                crate::core::prefs::CODING_AGENT_CLAUDE_PATH.key(),
            ),
            CodingAgent::Codex => (
                "Codex (`codex`)",
                crate::core::prefs::CODING_AGENT_CODEX_PATH.key(),
            ),
            CodingAgent::Pi => unreachable!("Pi resolved above"),
        };
        return match spawn_env::resolve_binary_override(raw, label, pref_key) {
            Ok(p) => AgentBinaryStatus {
                path: Some(p.display().to_string()),
                source: "override",
                valid: true,
                error: None,
                version: None,
            },
            Err(e) => AgentBinaryStatus {
                path: Some(raw.to_string()),
                source: "override",
                valid: false,
                error: Some(e.to_string()),
                version: None,
            },
        };
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let resolved = match agent {
        CodingAgent::ClaudeCode => resolve_claude_binary(home.as_deref(), None),
        CodingAgent::Codex => resolve_codex_binary(home.as_deref(), None),
        CodingAgent::Pi => unreachable!("Pi resolved above"),
    };
    if std::path::Path::new(&resolved).is_absolute() {
        return AgentBinaryStatus {
            path: Some(resolved.to_string_lossy().into_owned()),
            source: "detected",
            valid: true,
            error: None,
            version: None,
        };
    }
    let path_hit = spawn_env::find_on_path(&resolved, std::env::var_os("PATH").as_deref());
    match path_hit {
        Some(found) => AgentBinaryStatus {
            path: Some(found.display().to_string()),
            source: "path",
            valid: true,
            error: None,
            version: None,
        },
        None => AgentBinaryStatus {
            path: None,
            source: "not-found",
            valid: false,
            error: None,
            version: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_the_backend_offers_is_accepted_unchanged() {
        assert_eq!(
            validate_coding_agent_model(CodingAgent::ClaudeCode, Some("claude-sonnet-5")),
            Ok(Some("claude-sonnet-5".to_string()))
        );
        assert_eq!(
            validate_coding_agent_model(CodingAgent::Codex, Some("gpt-5.6-luna")),
            Ok(Some("gpt-5.6-luna".to_string()))
        );
    }

    #[test]
    fn validate_coding_agent_model_resolves_pi_shorthand() {
        assert_eq!(
            validate_coding_agent_model(CodingAgent::Pi, Some("neon")),
            Ok(Some("gemini-4-neon".to_string())),
        );
    }

    #[test]
    fn an_absent_or_blank_model_inherits_the_backend_default() {
        for input in [None, Some(""), Some("   ")] {
            assert_eq!(
                validate_coding_agent_model(CodingAgent::ClaudeCode, input),
                Ok(None),
                "{input:?} means 'unpinned', which is not an error"
            );
        }
    }

    #[test]
    fn an_unknown_model_is_refused_and_never_swapped_for_the_default() {
        let err = validate_coding_agent_model(CodingAgent::ClaudeCode, Some("claude-sonnet-9"))
            .expect_err("an id the backend does not offer must fail the spawn");
        assert!(
            err.contains("claude-sonnet-9"),
            "name the rejected id: {err}"
        );
        assert!(
            err.contains("claude-opus-5-5[1m]"),
            "list what IS offered, so the caller can fix it in one step: {err}"
        );
    }

    #[test]
    fn a_near_miss_id_names_the_likely_intended_one_before_the_list() {
        let err = validate_coding_agent_model(
            CodingAgent::ClaudeCode,
            Some("claude-opus-5-5@default[1m]"),
        )
        .expect_err("an id no backend offers must fail the spawn");
        assert!(
            err.contains("which spells that model 'claude-opus-5-5[1m]'"),
            "name the near miss before the full list: {err}"
        );
        assert!(
            err.contains("Choose one of:"),
            "the full list must still follow the hint: {err}"
        );
    }

    #[test]
    fn an_id_with_no_near_match_gets_the_plain_list() {
        let err = validate_coding_agent_model(CodingAgent::ClaudeCode, Some("claude-sonnet-9"))
            .expect_err("an id the backend does not offer must fail the spawn");
        assert!(
            !err.contains("which spells that model"),
            "no candidate is close, so no hint must be guessed: {err}"
        );
    }

    #[test]
    fn a_model_from_the_other_backend_is_refused() {
        assert!(validate_coding_agent_model(CodingAgent::Codex, Some("claude-sonnet-5")).is_err());
        assert!(
            validate_coding_agent_model(CodingAgent::ClaudeCode, Some("gpt-5.6-luna")).is_err()
        );
    }

    fn discovered_picker() -> Vec<CcMenuOption> {
        let row = |value: &str, runs: &str| {
            serde_json::json!({
                "value": value,
                "resolvedModel": runs,
                "displayName": value,
                "supportsEffort": true,
                "supportedEffortLevels": ["low", "high"],
            })
        };
        let reply = serde_json::json!({ "models": [
            row("default", "claude-opus-5-5[1m]"),
            row("sonnet", "claude-sonnet-5[1m]"),
            row("claude-fable-5-1", "claude-fable-5-1"),
            row("opus", "claude-opus-5-5[1m]"),
            { "value": "haiku", "resolvedModel": "claude-haiku-4-5", "displayName": "Haiku 4.5" },
            row("claude-opus-5-5[1m]", "claude-opus-5-5[1m]"),
        ]});
        cc_model_discovery::menu_options(
            &cc_model_discovery::parse_initialize_models(&reply).expect("recorded reply parses"),
        )
    }

    #[test]
    fn the_model_a_picker_row_runs_is_accepted() {
        let picker = discovered_picker();
        assert_eq!(
            validate_model_against(
                CodingAgent::ClaudeCode,
                Some("claude-sonnet-5[1m]"),
                &picker
            ),
            Ok(Some("claude-sonnet-5[1m]".to_string()))
        );
    }

    #[test]
    fn every_discovered_picker_row_is_accepted_both_ways() {
        let picker = discovered_picker();
        let (served, _) =
            agent_commands::model_and_effort_options(&picker, cc_reasoning_effort_options());
        assert_eq!(served.len(), picker.len());
        for (wire, row) in served.iter().zip(&picker) {
            let value = wire["value"].as_str().expect("a served row has a value");
            let runs = row
                .resolved_model
                .as_deref()
                .expect("a discovered row runs a model");
            for id in [value, runs] {
                assert_eq!(
                    validate_model_against(CodingAgent::ClaudeCode, Some(id), &picker),
                    Ok(Some(id.to_string())),
                    "the picker offers {value}, which runs {runs}"
                );
            }
        }
    }

    #[test]
    fn a_row_the_picker_folds_is_still_accepted() {
        let picker = discovered_picker();
        let shown = agent_commands::cc_picker_rows(&picker);
        assert!(!shown.iter().any(|r| r.value == "claude-opus-5-5[1m]"));
        for id in ["opus", "claude-opus-5-5[1m]"] {
            assert_eq!(
                validate_model_against(CodingAgent::ClaudeCode, Some(id), &picker),
                Ok(Some(id.to_string()))
            );
        }
    }

    #[test]
    fn every_model_the_picker_endpoint_serves_is_accepted() {
        let definitions = cc_command_definitions();
        let set_model = definitions
            .as_array()
            .and_then(|all| all.iter().find(|c| c["subtype"] == "set_model"))
            .expect("the picker serves set_model");
        let served = set_model["params"][0]["options"]
            .as_array()
            .expect("set_model has options");
        assert!(!served.is_empty());
        for row in served {
            let value = row["value"].as_str().expect("a served row has a value");
            assert_eq!(
                validate_coding_agent_model(CodingAgent::ClaudeCode, Some(value)),
                Ok(Some(value.to_string()))
            );
        }
    }

    #[test]
    fn a_refusal_names_the_model_each_row_runs() {
        let err = validate_model_against(
            CodingAgent::ClaudeCode,
            Some("claude-sonnet-9"),
            &discovered_picker(),
        )
        .expect_err("no row offers or runs it");
        assert!(
            err.ends_with(
                "Choose one of: default (runs claude-opus-5-5[1m]), \
                 sonnet (runs claude-sonnet-5[1m]), claude-fable-5-1, \
                 opus (runs claude-opus-5-5[1m]), haiku (runs claude-haiku-4-5), \
                 claude-opus-5-5[1m]"
            ),
            "got {err}"
        );
    }

    #[test]
    fn the_model_a_row_runs_finds_that_row() {
        let picker = discovered_picker();
        let haiku = offered_row(&picker, "claude-haiku-4-5").expect("haiku runs it");
        assert_eq!(haiku.value, "haiku");
        assert_eq!(haiku.reasoning_efforts.as_deref(), Some(&[][..]));
        let sonnet = offered_row(&picker, "claude-sonnet-5[1m]").expect("sonnet runs it");
        assert_eq!(sonnet.value, "sonnet");
    }

    #[test]
    fn effort_validation_mirrors_the_model_rules() {
        assert_eq!(
            validate_coding_agent_effort(CodingAgent::ClaudeCode, None, Some("low")),
            Ok(Some("low".to_string()))
        );
        assert_eq!(
            validate_coding_agent_effort(CodingAgent::Codex, None, None),
            Ok(None)
        );
        let err = validate_coding_agent_effort(CodingAgent::ClaudeCode, None, Some("xxhigh"))
            .expect_err("an unknown tier must fail rather than silently drop");
        assert!(err.contains("xxhigh"), "{err}");
    }

    #[test]
    fn a_chat_only_effort_tier_is_not_accepted_for_a_coding_agent() {
        for agent in [CodingAgent::ClaudeCode, CodingAgent::Codex] {
            assert!(
                validate_coding_agent_effort(agent, None, Some("none")).is_err(),
                "{} does not offer 'none'",
                agent.as_str()
            );
        }
    }

    #[test]
    fn a_model_restricted_tier_is_refused_for_a_model_that_lacks_it() {
        let err = validate_coding_agent_effort(CodingAgent::Codex, Some("gpt-5.5"), Some("max"))
            .expect_err("gpt-5.5 does not offer max");
        assert!(
            err.contains("gpt-5.6-sol"),
            "names a model that fits: {err}"
        );
        assert_eq!(
            validate_coding_agent_effort(CodingAgent::Codex, Some("gpt-5.6-sol"), Some("max")),
            Ok(Some("max".to_string()))
        );
    }

    #[test]
    fn a_model_restricted_tier_needs_the_model_named() {
        for model in [None, Some(""), Some("default")] {
            let err = validate_coding_agent_effort(CodingAgent::Codex, model, Some("max"))
                .expect_err("codex max always drops without a named model");
            assert!(err.contains("model"), "must say what to pass: {model:?}");
        }
        assert_eq!(
            validate_coding_agent_effort(CodingAgent::Codex, None, Some("xhigh")),
            Ok(Some("xhigh".to_string()))
        );
        assert_eq!(
            validate_coding_agent_effort(CodingAgent::ClaudeCode, None, Some("max")),
            Ok(Some("max".to_string()))
        );
    }

    fn incident_picker() -> Vec<CcMenuOption> {
        let row = |value: &str, runs: &str| serde_json::json!({ "value": value, "resolvedModel": runs, "displayName": value });
        let reply = serde_json::json!({ "models": [
            row("default", "claude-opus-5-5[1m]"),
            row("opus", "claude-opus-5-5[1m]"),
            row("claude-sonnet-5-5", "claude-sonnet-5-5"),
            row("claude-sonnet-5", "claude-sonnet-5"),
            row("claude-sonnet-4-6", "claude-sonnet-4-6"),
            row("claude-sonnet-4-6[1m]", "claude-sonnet-4-6[1m]"),
            row("haiku", "claude-haiku-4-5"),
        ]});
        cc_model_discovery::menu_options(
            &cc_model_discovery::parse_initialize_models(&reply).expect("recorded reply parses"),
        )
    }

    fn picker_listing_withdrawn_models() -> Vec<CcMenuOption> {
        let mut rows = incident_picker();
        let template = rows[0].clone();
        for value in ["claude-fable-5-1", "claude-opus-5[1m]"] {
            rows.push(CcMenuOption {
                value: value.to_string(),
                resolved_model: Some(value.to_string()),
                label: value.to_string(),
                ..template.clone()
            });
        }
        rows
    }

    fn both_list_states() -> [std::sync::Arc<[CcMenuOption]>; 3] {
        [
            offered_cc_model_options(None),
            offered_cc_model_options(Some(&incident_picker())),
            offered_cc_model_options(Some(&picker_listing_withdrawn_models())),
        ]
    }

    #[test]
    fn a_model_claude_code_accepts_but_did_not_list_is_still_offered() {
        for options in both_list_states() {
            for id in [
                "claude-opus-5-5",
                "claude-opus-5-5[1m]",
                "claude-sonnet-5-5",
                "claude-fable-5-2",
            ] {
                assert_eq!(
                    validate_model_against(CodingAgent::ClaudeCode, Some(id), &options),
                    Ok(Some(id.to_string())),
                    "{id} must pass whatever Claude Code listed"
                );
            }
        }
    }

    #[test]
    fn an_overlay_only_model_is_never_listed_or_accepted() {
        let banned = [
            "claude-opus-5",
            "claude-opus-5@default",
            "claude-opus-5[1m]",
            "claude-fable-5",
            "claude-fable-5[1m]",
            "claude-fable-5-1",
            "claude-fable-5-1[1m]",
        ];
        for options in both_list_states() {
            for id in banned {
                assert!(
                    offered_row(&options, id).is_none(),
                    "{id} is overlay only and must not be offered"
                );
                assert!(
                    validate_model_against(CodingAgent::ClaudeCode, Some(id), &options).is_err(),
                    "{id} must be refused"
                );
            }
            let listed: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
            for id in banned {
                assert!(!listed.contains(&id), "{id} is in the list: {listed:?}");
            }
        }
    }

    #[test]
    fn a_discovered_row_wins_over_a_curated_row_with_its_value() {
        let options = offered_cc_model_options(Some(&incident_picker()));
        let rows: Vec<_> = options
            .iter()
            .filter(|o| o.value == "claude-sonnet-5-5")
            .collect();
        assert_eq!(rows.len(), 1, "the value is listed once");
        assert_eq!(rows[0].label, "claude-sonnet-5-5");
        assert_eq!(rows[0].resolved_model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(options[0].value, "default", "discovered rows lead");
    }

    #[test]
    fn a_curated_row_names_no_model_it_runs() {
        for agent in [CodingAgent::ClaudeCode, CodingAgent::Codex] {
            for option in curated_coding_agent_model_options(agent) {
                assert_eq!(
                    option.resolved_model, None,
                    "{} hardcodes what it runs",
                    option.value
                );
            }
        }
    }

    #[test]
    fn an_overlay_only_row_still_declares_its_window() {
        for id in ["claude-fable-5-1", "claude-fable-5", "claude-opus-5"] {
            assert_eq!(
                coding_agent_context_window(CodingAgent::ClaudeCode, id),
                Some(1_000_000),
                "{id}"
            );
        }
    }

    #[test]
    fn a_declared_window_answers_for_the_backend() {
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-sonnet-5"),
            Some(1_000_000)
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-fable-5"),
            Some(1_000_000)
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-fable-5-1"),
            Some(1_000_000)
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-opus-5-5"),
            Some(1_000_000)
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-sonnet-5-5"),
            Some(1_000_000)
        );
    }

    #[test]
    fn the_echoed_id_matches_a_row_spelled_with_a_version_pin() {
        for echoed in ["claude-opus-5", "claude-opus-4-8"] {
            assert_eq!(
                coding_agent_context_window(CodingAgent::ClaudeCode, echoed),
                Some(1_000_000),
                "{echoed} must match its '@default' row"
            );
        }
    }

    #[test]
    fn a_1m_row_does_not_inherit_from_its_bare_sibling() {
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-opus-4-8[1m]"),
            None
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-fable-5[1m]"),
            None
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-fable-5-1[1m]"),
            None
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-opus-5-5[1m]"),
            None
        );
        assert_eq!(
            coding_agent_context_window(CodingAgent::ClaudeCode, "claude-sonnet-5-5[1m]"),
            None
        );
    }

    #[test]
    fn a_row_with_its_own_tiers_refuses_the_rest() {
        let tiers = ["low".to_string(), "high".to_string()];
        assert_eq!(
            effort_within_row_tiers(CodingAgent::ClaudeCode, "opus", "high", &tiers),
            Ok(Some("high".to_string()))
        );
        let err = effort_within_row_tiers(CodingAgent::ClaudeCode, "opus", "max", &tiers)
            .expect_err("max is not offered");
        assert!(err.contains("It offers: low, high"), "got {err}");
        let err = effort_within_row_tiers(CodingAgent::ClaudeCode, "haiku", "high", &[])
            .expect_err("no tiers");
        assert!(err.contains("It offers: none"), "got {err}");
    }

    #[test]
    fn an_undeclared_model_leaves_the_registry_to_answer() {
        for model in ["haiku", "claude-opus-4-1", "default", "not-a-model"] {
            assert_eq!(
                coding_agent_context_window(CodingAgent::ClaudeCode, model),
                None,
                "{model} must not declare a window"
            );
        }
        assert_eq!(
            coding_agent_context_window(CodingAgent::Codex, "gpt-5.6-sol"),
            None
        );
    }

    #[test]
    fn no_alias_row_declares_a_window() {
        for agent in [CodingAgent::ClaudeCode, CodingAgent::Codex] {
            for alias in ["default", "sonnet", "opus", "opus[1m]", "haiku"] {
                assert_eq!(
                    coding_agent_context_window(agent, alias),
                    None,
                    "{alias} moves between models and must stay undeclared"
                );
            }
        }
    }

    #[test]
    fn no_two_rows_collapse_to_the_same_lookup_key() {
        for agent in [CodingAgent::ClaudeCode, CodingAgent::Codex] {
            let mut seen = std::collections::HashSet::new();
            for option in curated_coding_agent_model_options(agent) {
                let key = strip_version_pin(&option.value);
                assert!(
                    seen.insert(key.clone()),
                    "{} strips to '{key}', which another row already claims",
                    option.value
                );
            }
        }
    }

    #[test]
    fn a_declared_window_is_a_plausible_token_count() {
        for agent in [CodingAgent::ClaudeCode, CodingAgent::Codex] {
            for option in curated_coding_agent_model_options(agent) {
                if let Some(window) = option.context_window {
                    assert!(
                        window >= 200_000,
                        "{} declares an implausible {window}-token window",
                        option.value
                    );
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod agent_sandbox_boundary_tests;
