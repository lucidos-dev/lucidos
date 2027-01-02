//! Codex binary resolution and sign-in suggestions.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use lucidos_core::engine::thread_events::AgentSignInTarget;
pub(crate) use lucidos_engine::llm::coding_agent_models::CODEX_EFFORTS;
use lucidos_engine::llm::coding_agent_models::{
    default_model_option, CcMenuOption, ContextWindowSource, CuratedMenuPolicy,
    CODEX_ADDITIONAL_MODEL_EFFORTS, CODEX_PERSISTENT, CODEX_RESTRICTED_EFFORTS,
};
use lucidos_engine::llm::model_registry::{ModelRegistry, ModelRouting, ProviderKind};
use lucidos_engine::llm::reasoning::supported_efforts;
use lucidos_engine::runtime::agent_sign_in::{
    mcp_login_suggestion, SignInReason, SignInSuggestion,
};
use lucidos_engine::runtime::{detect_cli_binary, AgentBinaryStatus};

fn codex_default_option() -> CcMenuOption {
    default_model_option("Use your Codex config's default model")
}

fn codex_route_provider(id: &str, row: &ModelRouting) -> Option<ProviderKind> {
    (id.starts_with("gpt-")
        && row
            .routes
            .iter()
            .any(|r| matches!(r.provider, ProviderKind::ChatGptPlan | ProviderKind::OpenAi)))
    .then_some(ProviderKind::ChatGptPlan)
}

const CODEX_MENU_POLICY: CuratedMenuPolicy = CuratedMenuPolicy {
    leading_option: Some(codex_default_option),
    route_provider: codex_route_provider,
    effort_vocabulary: CODEX_EFFORTS,
    context_window: ContextWindowSource::None,
    companion_row: None,
    trailing_aliases: &[],
    restricted_effort_tiers: CODEX_RESTRICTED_EFFORTS,
    additional_model_efforts: CODEX_ADDITIONAL_MODEL_EFFORTS,
};

pub fn codex_model_options(registry: &ModelRegistry) -> Vec<CcMenuOption> {
    CODEX_MENU_POLICY.curated_options(registry)
}

pub fn codex_effort_options(models: &[CcMenuOption]) -> Vec<CcMenuOption> {
    CODEX_MENU_POLICY.effort_options(models)
}

pub fn codex_effort_vocabulary() -> &'static [&'static str] {
    CODEX_EFFORTS
}

pub fn codex_accepts_effort(model: Option<&str>, effort: &str) -> bool {
    if effort == CODEX_PERSISTENT {
        return model.is_some_and(|id| CODEX_ADDITIONAL_MODEL_EFFORTS.contains(&(id, effort)));
    }
    CODEX_EFFORTS.contains(&effort)
        && match model.filter(|m| m.starts_with("gpt-")) {
            Some(model) => supported_efforts(ProviderKind::ChatGptPlan, model).contains(&effort),
            None => effort != "max",
        }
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
    use lucidos_engine::llm::model_registry;
    #[test]
    fn historical_pin_uses_native_window_fallback() {
        use lucidos_engine::runtime::agent_driver::CodingAgentDriver;
        let registry = lucidos_engine::llm::model_registry_db::migrated_test_registry();
        let id = "gpt-5.4";
        for route in &mut registry.write().unwrap().get_mut(id).unwrap().routes {
            route.context_window = Some(128_000);
        }
        assert_eq!(
            model_registry::context_window_for(&registry, id, Some(ProviderKind::OpenAi), |_| true),
            128_000
        );
        let driver = crate::CodexDriver::new().with_model_registry(registry);
        assert_eq!(driver.context_window(id), Some(400_000));
    }

    #[test]
    fn workspace_override_cannot_redirect_coding() {
        let registry = lucidos_engine::llm::model_registry_db::migrated_test_registry();
        let id = "gpt-6.3-astra";
        registry
            .write()
            .unwrap()
            .get_mut(id)
            .unwrap()
            .routes
            .retain(|r| r.provider == ProviderKind::GitHubCopilot);
        use lucidos_engine::runtime::agent_driver::CodingAgentDriver;
        registry.write().unwrap().get_mut(id).unwrap().routes[0].context_window = Some(128_000);
        let driver = crate::CodexDriver::new().with_model_registry(registry.clone());
        assert_eq!(driver.context_window(id), Some(1_050_000));
        assert_eq!(
            codex_model_options(&registry)
                .iter()
                .filter(|o| o.value == id)
                .count(),
            1
        );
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
