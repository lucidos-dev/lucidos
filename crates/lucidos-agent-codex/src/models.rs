//! Codex model catalog, reasoning efforts, command menu, binary resolution, and
//! sign-in suggestions.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use lucidos_core::engine::thread_events::AgentSignInTarget;
use lucidos_engine::llm::coding_agent_models::{
    context_window_from_options, validate_effort_against, validate_model_against,
    validate_model_id_against, CcMenuOption, MenuOptionsFile,
};
use lucidos_engine::runtime::agent_commands::model_and_effort_commands;
use lucidos_engine::runtime::agent_sign_in::{
    mcp_login_suggestion, SignInReason, SignInSuggestion,
};
use lucidos_engine::runtime::{detect_cli_binary, AgentBinaryStatus};

const CODEX_MENU_OPTIONS_JSON: &str = include_str!("codex_menu_options.json");

static CODEX_MENU_OPTIONS: LazyLock<MenuOptionsFile> = LazyLock::new(|| {
    serde_json::from_str(CODEX_MENU_OPTIONS_JSON).expect(
        "codex_menu_options.json is malformed: see lucidos-agent-codex/src/codex_menu_options.json",
    )
});

/// Efforts accepted on the Codex intelligence ladder.
pub const CODEX_EFFORTS: &[&str] = lucidos_core::core::preference_catalog::CODING_AGENT_EFFORTS;

pub fn codex_efforts() -> &'static [&'static str] {
    CODEX_EFFORTS
}

pub fn codex_model_options() -> &'static [CcMenuOption] {
    &CODEX_MENU_OPTIONS.models
}

pub fn codex_reasoning_effort_options() -> &'static [CcMenuOption] {
    &CODEX_MENU_OPTIONS.reasoning_efforts
}

pub fn validate_codex_model_id(value: &str) -> Result<(), String> {
    validate_model_id_against("codex", value, codex_model_options())
}

pub fn validate_codex_model(model: Option<&str>) -> Result<Option<String>, String> {
    validate_model_against("codex", model, codex_model_options())
}

pub fn validate_codex_effort(
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Option<String>, String> {
    validate_effort_against(
        "codex",
        model,
        effort,
        codex_model_options(),
        codex_reasoning_effort_options(),
    )
}

pub fn context_window_for_codex_model(model: &str) -> Option<usize> {
    context_window_from_options(codex_model_options(), model)
}

/// The Codex picker's control commands.
pub fn codex_command_definitions() -> serde_json::Value {
    model_and_effort_commands(codex_model_options(), codex_reasoning_effort_options())
}

pub fn resolve_codex_binary(
    home: Option<&Path>,
    override_path: Option<&Path>,
) -> std::io::Result<OsString> {
    if let Some(path) = override_path {
        return Ok(path.as_os_str().to_os_string());
    }
    Ok(crate::managed::SPEC
        .installed_in(home)
        .map_err(std::io::Error::other)?
        .map_or_else(
            || external_codex_binary(home),
            |binary| binary.binary.into_os_string(),
        ))
}

fn external_codex_binary(home: Option<&Path>) -> OsString {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".local/bin/codex"));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/codex"));
    candidates.push(PathBuf::from("/usr/local/bin/codex"));
    for c in candidates {
        if c.exists() {
            return c.into_os_string();
        }
    }
    OsString::from("codex")
}

pub fn detect_codex_binary(override_path: Option<&str>, pref_key: &str) -> AgentBinaryStatus {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if override_path.is_none() {
        if let Some(status) = crate::managed::SPEC.detect_installed(home.as_deref()) {
            return status;
        }
    }
    detect_cli_binary(
        "Codex (`codex`)",
        external_codex_binary(home.as_deref()),
        override_path,
        pref_key,
    )
}

pub fn codex_sign_in_suggestion(
    target: &AgentSignInTarget,
    reason: SignInReason,
    binary_override: Option<&str>,
) -> Option<SignInSuggestion> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let binary = resolve_codex_binary(home.as_deref(), binary_override.map(Path::new)).ok()?;
    match target {
        AgentSignInTarget::McpServer { name } => mcp_login_suggestion(&binary, name, reason),
        AgentSignInTarget::ModelLogin => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_engine::llm::intelligence_rungs::strip_version_pin;

    #[test]
    fn codex_model_and_effort_validation_enforces_menu_and_restricted_tiers() {
        assert_eq!(
            validate_codex_model(Some("gpt-5.6-luna")),
            Ok(Some("gpt-5.6-luna".to_string()))
        );
        assert!(validate_codex_model(Some("claude-sonnet-5")).is_err());
        assert_eq!(validate_codex_effort(None, None), Ok(None));
        assert!(validate_codex_effort(None, Some("none")).is_err());
        assert_eq!(
            validate_codex_effort(None, Some("xhigh")),
            Ok(Some("xhigh".to_string()))
        );
        let err = validate_codex_effort(Some("gpt-5.5"), Some("max"))
            .expect_err("gpt-5.5 does not offer max");
        assert!(err.contains("gpt-5.6-sol"), "{err}");
        assert_eq!(
            validate_codex_effort(Some("gpt-5.6-sol"), Some("max")),
            Ok(Some("max".to_string()))
        );
        for model in [None, Some(""), Some("default")] {
            let err = validate_codex_effort(model, Some("max"))
                .expect_err("codex max always drops without a named model");
            assert!(err.contains("model"), "{model:?}: {err}");
        }
        assert!(CODEX_EFFORTS.contains(&"max"));
    }

    #[test]
    fn curated_codex_rows_have_unique_keys_no_resolved_model_and_plausible_windows() {
        let mut seen = std::collections::HashSet::new();
        for option in codex_model_options() {
            assert_eq!(option.resolved_model, None, "{}", option.value);
            let key = strip_version_pin(&option.value);
            assert!(seen.insert(key.clone()), "duplicate key {key}");
            if let Some(window) = option.context_window {
                assert!(window >= 200_000, "{} window {window}", option.value);
            }
        }
        assert_eq!(context_window_for_codex_model("gpt-5.6-sol"), None);
    }

    #[test]
    fn codex_sign_in_suggestion_supports_mcp_and_omits_model_login() {
        assert!(codex_sign_in_suggestion(
            &AgentSignInTarget::ModelLogin,
            SignInReason::Requested,
            None,
        )
        .is_none());
        let mcp = codex_sign_in_suggestion(
            &AgentSignInTarget::McpServer {
                name: "example".into(),
            },
            SignInReason::Requested,
            Some("/bin/codex"),
        )
        .unwrap();
        assert_eq!(mcp.command, "/bin/codex mcp login example --no-browser");
    }
}
