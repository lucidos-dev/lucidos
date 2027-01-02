//! Claude Code model catalog, reasoning efforts, command menu, model
//! reconciliation, settings scope, binary resolution, and sign-in suggestions.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lucidos_core::engine::thread_events::AgentSignInTarget;
use lucidos_engine::llm::coding_agent_models::{
    current_builtin, default_model_option, CcMenuOption, ContextWindowSource, CuratedMenuPolicy,
};
use lucidos_engine::llm::model_registry::{routing_for, ModelRegistry, ModelRouting, ProviderKind};
use lucidos_engine::runtime::agent_commands::model_and_effort_commands;
use lucidos_engine::runtime::agent_sign_in::{
    mcp_login_suggestion, shell_quote, SignInReason, SignInSuggestion,
};
use lucidos_engine::runtime::{detect_cli_binary, AgentBinaryStatus};

/// Efforts accepted on the Claude Code intelligence ladder.
pub const CC_EFFORTS: &[&str] = lucidos_core::core::preference_catalog::CODING_AGENT_EFFORTS;

const CC_ALIASES: &[(&str, &str)] = &[
    ("opus", "Opus (latest)"),
    ("opus[1m]", "Opus (latest, 1M)"),
    ("sonnet", "Sonnet (latest)"),
    ("haiku", "Haiku (latest)"),
];

pub fn cc_dated_base(id: &str) -> &str {
    let base = id.split(['[', '@']).next().unwrap_or(id);
    base.rsplit_once('-')
        .filter(|(_, date)| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
        .map_or(base, |(base, _)| base)
}

pub fn is_cc_moving_alias(id: &str) -> bool {
    CC_ALIASES.iter().any(|(alias, _)| *alias == id)
}

fn cc_default_option() -> CcMenuOption {
    default_model_option("Use the default model for your plan")
}

fn cc_route_provider(id: &str, _row: &ModelRouting) -> Option<ProviderKind> {
    id.starts_with("claude-").then_some(ProviderKind::Anthropic)
}

fn cc_1m_companion(id: &str, option: &CcMenuOption) -> Option<CcMenuOption> {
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

const CLAUDE_CODE_MENU_POLICY: CuratedMenuPolicy = CuratedMenuPolicy {
    leading_option: Some(cc_default_option),
    route_provider: cc_route_provider,
    effort_vocabulary: CC_EFFORTS,
    context_window: ContextWindowSource::ProviderOrFirstRoute,
    companion_row: Some(cc_1m_companion),
    trailing_aliases: CC_ALIASES,
    restricted_effort_tiers: &[],
    additional_model_efforts: &[],
};

pub fn cc_curated_model_options(registry: &ModelRegistry) -> Vec<CcMenuOption> {
    CLAUDE_CODE_MENU_POLICY.curated_options(registry)
}

pub fn cc_efforts() -> &'static [&'static str] {
    CC_EFFORTS
}

pub fn cc_model_options(registry: &ModelRegistry) -> Arc<[CcMenuOption]> {
    let discovered = crate::model_discovery::discovered_options();
    offered_cc_model_options(registry, discovered.as_deref())
}

fn withdrawn(registry: &ModelRegistry, id: &str) -> bool {
    let base = cc_dated_base(id);
    match routing_for(registry, base).or_else(|| routing_for(registry, cc_model_base(id))) {
        Some(row) if row.is_builtin => !current_builtin(&row),
        Some(_) => false,
        None => base.starts_with("claude-") && !family_and_version(base).1.is_empty(),
    }
}

/// INVARIANT: Discovery supplies live labels and tiers, but cannot revive old pins.
pub fn offered_cc_model_options(
    registry: &ModelRegistry,
    discovered: Option<&[CcMenuOption]>,
) -> Arc<[CcMenuOption]> {
    let curated = cc_curated_model_options(registry);
    let mut offered: Vec<_> = discovered
        .unwrap_or_default()
        .iter()
        .filter(|row| !withdrawn(registry, &row.value))
        .cloned()
        .collect();
    for row in curated {
        if !offered.iter().any(|d| d.value == row.value) {
            offered.push(row);
        }
    }
    offered.into()
}

pub fn cc_model_base(id: &str) -> &str {
    id.split(['[', '@']).next().unwrap_or(id)
}

pub fn cc_reasoning_effort_options() -> Vec<CcMenuOption> {
    CLAUDE_CODE_MENU_POLICY.effort_options(&[])
}

pub fn cc_validation_options(registry: &ModelRegistry) -> Arc<[CcMenuOption]> {
    let mut rows = cc_model_options(registry);
    for row in Arc::make_mut(&mut rows) {
        if row
            .resolved_model
            .as_deref()
            .is_some_and(|id| withdrawn(registry, id))
        {
            row.resolved_model = None;
        }
    }
    rows
}

pub fn context_window_for_cc_model(registry: &ModelRegistry, model: &str) -> Option<usize> {
    if model.contains("[1m]") {
        return None;
    }
    let base = cc_dated_base(model);
    [model, cc_model_base(model), base]
        .into_iter()
        .find_map(|id| {
            CLAUDE_CODE_MENU_POLICY
                .pinned_option(registry, id)?
                .context_window
        })
        .or_else(|| {
            // INVARIANT: Claude Code ran these bare pins at 1M, unlike Lucidos's bare API request.
            matches!(
                base,
                "claude-opus-4-8" | "claude-opus-4-7" | "claude-sonnet-5"
            )
            .then_some(1_000_000)
        })
}

/// Map a full CC CLI model ID (e.g. `claude-sonnet-4-6`) back to the short
/// alias we originally sent (e.g. `sonnet`).
pub fn normalize_cc_model_id(full_id: &str) -> &str {
    if full_id.starts_with("claude-sonnet-4") {
        return "sonnet";
    }
    if full_id == "claude-opus-4-6" || full_id.starts_with("claude-opus-4-6-") {
        return "opus";
    }
    if full_id.starts_with("claude-haiku-4") {
        return "haiku";
    }
    full_id
}

/// Reconcile CC's stream-json model name with the engine-supplied alias.
/// CC strips the `[1m]` suffix when echoing the model in Init and Usage frames.
/// A naive `normalize_cc_model_id` therefore loses the 1M-context signal that
/// `context_window_for` keys on. Re-attach the suffix when the engine pinned
/// `[1m]` and CC reports the same base model.
pub fn reconcile_cc_model(original: Option<&str>, cc_reported: &str) -> String {
    let normalized = if original.is_some_and(|id| cc_model_base(id) == cc_reported) {
        cc_reported
    } else {
        normalize_cc_model_id(cc_reported)
    };
    if let Some(orig_base) = original.and_then(|o| o.strip_suffix("[1m]")) {
        if orig_base == normalized || orig_base == cc_reported {
            return format!("{}[1m]", normalized);
        }
    }
    normalized.to_string()
}

/// The model Claude Code ran in place of the pinned one Lucidos asked for.
///
/// An account that may not run a model gets another one, named only by the
/// Init line. A version-free alias (`default`, `opus`) is never a substitution,
/// since Claude Code resolves it by design. `[1m]`, an `@` pin and a dated
/// echo compare equal to the bare id.
pub fn substituted_cc_model(requested: Option<&str>, reported: &str) -> Option<String> {
    let requested = requested?;
    if family_and_version(requested).1.is_empty() {
        return None;
    }
    let (requested, served) = (cc_model_base(requested), cc_model_base(reported));
    let is_dated_echo = |long: &str, short: &str| {
        long.strip_prefix(short)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|date| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
    };
    let same =
        requested == served || is_dated_echo(served, requested) || is_dated_echo(requested, served);
    (!same).then(|| reported.to_string())
}

/// Model families, strongest first: the order the picker groups them in.
const CC_FAMILIES_STRONGEST_FIRST: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// The model a row runs: the id Claude Code resolved it to, else its own value.
fn model_run_by(option: &CcMenuOption) -> &str {
    option.resolved_model.as_deref().unwrap_or(&option.value)
}

/// A model id's family rank and version, read from its dash-separated parts.
fn family_and_version(id: &str) -> (usize, Vec<u32>) {
    let parts: Vec<&str> = cc_model_base(id).split('-').collect();
    for (rank, family) in CC_FAMILIES_STRONGEST_FIRST.iter().enumerate() {
        if let Some(at) = parts.iter().position(|p| p == family) {
            let version = parts[at + 1..]
                .iter()
                .map_while(|p| p.parse::<u32>().ok().filter(|_| p.len() <= 2))
                .collect();
            return (rank, version);
        }
    }
    (CC_FAMILIES_STRONGEST_FIRST.len(), Vec::new())
}

/// The rows the Claude Code picker shows, in the order it shows them.
pub fn cc_picker_rows(options: &[CcMenuOption]) -> Vec<CcMenuOption> {
    let mut sorted: Vec<&CcMenuOption> = options.iter().collect();
    sorted.sort_by_cached_key(|o| {
        let (family, version) = family_and_version(model_run_by(o));
        (o.value != "default", family, std::cmp::Reverse(version))
    });
    let mut shown_models = std::collections::HashSet::new();
    sorted
        .into_iter()
        .filter(|o| o.value == "default" || shown_models.insert(model_run_by(o)))
        .cloned()
        .collect()
}

/// The Claude Code picker's control commands.
pub fn cc_command_definitions(registry: &ModelRegistry) -> serde_json::Value {
    model_and_effort_commands(
        &cc_picker_rows(&cc_model_options(registry)),
        &cc_reasoning_effort_options(),
    )
}

fn is_valid_effort(value: &str) -> bool {
    CC_EFFORTS.contains(&value)
}

/// Where one Claude Code session finds its defaults, read fresh per spawn.
pub struct CcSettingsScope<'a> {
    pub env: &'a [(String, String)],
    pub inherited: fn(&str) -> Option<String>,
    pub config_dir: Option<&'a Path>,
    pub project_dir: &'a Path,
}

impl CcSettingsScope<'_> {
    pub fn default_effort(&self) -> Option<String> {
        self.resolve("CLAUDE_CODE_EFFORT_LEVEL", "effortLevel", |v| {
            let v = v.to_lowercase();
            is_valid_effort(&v).then_some(v)
        })
    }

    pub fn default_model(&self) -> Option<String> {
        self.resolve("ANTHROPIC_MODEL", "model", |v| {
            let v = v.trim();
            (!v.is_empty()).then(|| v.to_string())
        })
    }

    fn resolve(
        &self,
        env_var: &str,
        settings_key: &str,
        accept: impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let env_value = self
            .env
            .iter()
            .find(|(k, _)| k == env_var)
            .map(|(_, v)| v.clone())
            .or_else(|| (self.inherited)(env_var));
        if let Some(v) = env_value.as_deref().and_then(&accept) {
            return Some(v);
        }
        let claude_dir = self.project_dir.join(".claude");
        [
            Some(claude_dir.join("settings.local.json")),
            Some(claude_dir.join("settings.json")),
            self.config_dir.map(|d| d.join("settings.json")),
        ]
        .into_iter()
        .flatten()
        .find_map(|path| {
            let content = std::fs::read_to_string(path).ok()?;
            let parsed: serde_json::Value = serde_json::from_str(&content).ok()?;
            accept(parsed.get(settings_key)?.as_str()?)
        })
    }
}

pub fn resolve_claude_binary(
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
            || external_claude_binary(home),
            |binary| binary.binary.into_os_string(),
        ))
}

fn external_claude_binary(home: Option<&Path>) -> OsString {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".local/bin/claude"));
        candidates.push(home.join(".claude/local/claude"));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/claude"));
    candidates.push(PathBuf::from("/usr/local/bin/claude"));
    for c in candidates {
        if c.exists() {
            return c.into_os_string();
        }
    }
    OsString::from("claude")
}

pub fn detect_claude_binary(override_path: Option<&str>, pref_key: &str) -> AgentBinaryStatus {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if override_path.is_none() {
        if let Some(status) = crate::managed::SPEC.detect_installed(home.as_deref()) {
            return status;
        }
    }
    detect_cli_binary(
        "Claude Code (`claude`)",
        external_claude_binary(home.as_deref()),
        override_path,
        pref_key,
    )
}

pub fn claude_sign_in_suggestion(
    target: &AgentSignInTarget,
    reason: SignInReason,
    gateway: bool,
    binary_override: Option<&str>,
) -> Option<SignInSuggestion> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let binary = resolve_claude_binary(home.as_deref(), binary_override.map(Path::new)).ok()?;
    let mut suggestion = match target {
        AgentSignInTarget::McpServer { name } => mcp_login_suggestion(&binary, name, reason),
        AgentSignInTarget::ModelLogin if gateway => {
            let quoted = shell_quote(binary.to_str()?);
            Some(SignInSuggestion {
                command: quoted,
                label: "Open Claude Code, then run /login to review and trust the gateway"
                    .to_string(),
            })
        }
        AgentSignInTarget::ModelLogin => {
            let quoted = shell_quote(binary.to_str()?);
            Some(SignInSuggestion {
                command: format!("env BROWSER=false {quoted} auth login"),
                label: "Sign in to Claude Code".to_string(),
            })
        }
    }?;
    if crate::managed::is_managed(home.as_deref(), Path::new(&binary)) {
        suggestion.command = format!(
            "env {}=1 {}",
            crate::managed::DISABLE_UPDATES_ENV,
            suggestion.command
        );
    }
    Some(suggestion)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_engine::llm::coding_agent_models::{
        effort_within_row_tiers, validate_model_against,
    };
    use lucidos_engine::llm::model_registry_db::migrated_test_registry;
    use lucidos_engine::runtime::agent_commands::model_and_effort_options;
    use lucidos_engine::runtime::CodingAgentDriver;

    fn validate(model: Option<&str>) -> Result<Option<String>, String> {
        validate_model_against(
            "claude-code",
            model,
            &cc_validation_options(&migrated_test_registry()),
        )
    }

    #[test]
    fn workspace_override_cannot_redirect_coding() {
        let registry = migrated_test_registry();
        let id = "claude-opus-5-6";
        let window = context_window_for_cc_model(&registry, id).unwrap();
        registry
            .write()
            .unwrap()
            .get_mut(id)
            .unwrap()
            .routes
            .clear();
        assert_eq!(context_window_for_cc_model(&registry, id), Some(window));
    }

    #[test]
    fn a_model_claude_code_offers_is_accepted_unchanged() {
        assert_eq!(
            validate(Some("claude-sonnet-5-5")),
            Ok(Some("claude-sonnet-5-5".to_string()))
        );
    }

    #[test]
    fn an_absent_or_blank_model_inherits_the_backend_default() {
        for input in [None, Some(""), Some("   ")] {
            assert_eq!(
                validate(input),
                Ok(None),
                "{input:?} means 'unpinned', which is not an error"
            );
        }
    }

    #[test]
    fn an_unknown_model_is_refused_and_names_offered_models() {
        let err = validate(Some("claude-sonnet-9"))
            .expect_err("an id the backend does not offer must fail the spawn");
        assert!(err.contains("claude-sonnet-9"), "{err}");
        assert!(err.contains("claude-opus-5-5[1m]"), "{err}");
        assert!(!err.contains("which spells that model"), "{err}");
    }

    #[test]
    fn a_near_miss_id_names_the_likely_intended_one_before_the_list() {
        let err = validate(Some("claude-opus-5-5@default[1m]"))
            .expect_err("an id no backend offers must fail the spawn");
        assert!(
            err.contains("which spells that model 'claude-opus-5-5[1m]'"),
            "{err}"
        );
        assert!(err.contains("Choose one of:"), "{err}");
    }

    fn discovered_picker() -> Vec<CcMenuOption> {
        let row = |value: &str, runs: &str, tiers: &[&str]| CcMenuOption {
            value: value.to_string(),
            label: value.to_string(),
            resolved_model: Some(runs.to_string()),
            moving_alias: value != runs,
            description: String::new(),
            context_window: None,
            supported_models: None,
            reasoning_efforts: Some(tiers.iter().map(|t| (*t).to_string()).collect()),
            default_effort: None,
        };
        vec![
            row("default", "claude-opus-5-5[1m]", &["low", "high"]),
            row("sonnet", "claude-sonnet-5[1m]", &["low", "high"]),
            row("claude-fable-5-1", "claude-fable-5-1", &["low", "high"]),
            row("opus", "claude-opus-5-5[1m]", &["low", "high"]),
            CcMenuOption {
                value: "haiku".to_string(),
                label: "Haiku 4.5".to_string(),
                resolved_model: Some("claude-haiku-4-5".to_string()),
                moving_alias: true,
                description: String::new(),
                context_window: None,
                supported_models: None,
                reasoning_efforts: Some(Vec::new()),
                default_effort: None,
            },
            row(
                "claude-opus-5-5[1m]",
                "claude-opus-5-5[1m]",
                &["low", "high"],
            ),
        ]
    }

    #[test]
    fn every_discovered_picker_row_is_accepted_both_ways_and_when_folded() {
        let picker = discovered_picker();
        let (served, _) = model_and_effort_options(&picker, &cc_reasoning_effort_options());
        assert_eq!(served.len(), picker.len());
        for (wire, row) in served.iter().zip(&picker) {
            let value = wire["value"].as_str().expect("value");
            let runs = row.resolved_model.as_deref().expect("resolved_model");
            for id in [value, runs] {
                assert_eq!(
                    validate_model_against("claude-code", Some(id), &picker),
                    Ok(Some(id.to_string())),
                );
            }
        }
        let shown = cc_picker_rows(&picker);
        assert!(!shown.iter().any(|r| r.value == "claude-opus-5-5[1m]"));
        for id in ["opus", "claude-opus-5-5[1m]"] {
            assert_eq!(
                validate_model_against("claude-code", Some(id), &picker),
                Ok(Some(id.to_string()))
            );
        }
    }

    #[test]
    fn every_model_the_picker_endpoint_serves_is_accepted() {
        let definitions = cc_command_definitions(&migrated_test_registry());
        let set_model = definitions
            .as_array()
            .and_then(|all| all.iter().find(|c| c["subtype"] == "set_model"))
            .expect("the picker serves set_model");
        let served = set_model["params"][0]["options"]
            .as_array()
            .expect("set_model has options");
        assert!(!served.is_empty());
        for row in served {
            let value = row["value"].as_str().expect("value");
            assert_eq!(validate(Some(value)), Ok(Some(value.to_string())));
        }
    }

    #[test]
    fn discovery_cannot_revive_retired_or_unregistered_pins() {
        let registry = migrated_test_registry();
        let mut alias = CcMenuOption::named("opus", "Opus");
        alias.resolved_model = Some("claude-opus-4-8".into());
        let withdrawn_ids = [
            "claude-opus-4-8@default",
            "claude-opus-4-8-20260901[1m]",
            "claude-opus-4-1",
        ];
        let mut discovered = vec![alias.clone()];
        discovered.extend(withdrawn_ids.iter().map(|&id| CcMenuOption::named(id, id)));
        discovered.push(CcMenuOption::named("claude-opus-5-5[1m]", "Live Opus"));
        let rows = offered_cc_model_options(&registry, Some(&discovered));
        assert_eq!(rows[0], alias);
        for id in withdrawn_ids {
            assert!(!rows.iter().any(|r| r.value == id));
        }
        assert_eq!(rows[1].label, "Live Opus");
        assert_eq!(
            context_window_for_cc_model(&registry, "claude-opus-4-8@default"),
            Some(1_000_000)
        );
        assert!(context_window_for_cc_model(&registry, "claude-opus-4-8[1m]").is_none());
    }

    #[test]
    fn cc_effort_validation_accepts_offered_tiers_and_refuses_none() {
        let driver = crate::ClaudeCodeDriver::new();
        assert_eq!(
            driver.validate_effort(None, Some("low")),
            Ok(Some("low".into()))
        );
        assert_eq!(
            driver.validate_effort(None, Some("max")),
            Ok(Some("max".into()))
        );
        assert!(driver.validate_effort(None, Some("none")).is_err());
        assert!(driver.validate_effort(None, Some("xxhigh")).is_err());
        let tiers = ["low".to_string(), "high".to_string()];
        assert_eq!(
            effort_within_row_tiers("claude-code", "opus", "high", &tiers),
            Ok(Some("high".to_string()))
        );
        assert!(effort_within_row_tiers("claude-code", "opus", "max", &tiers).is_err());
        let err = effort_within_row_tiers("claude-code", "haiku", "high", &[]).unwrap_err();
        assert!(err.contains("It offers: none"), "{err}");
    }

    #[test]
    fn claude_sign_in_suggestion_covers_login_gateway_and_mcp() {
        let login = claude_sign_in_suggestion(
            &AgentSignInTarget::ModelLogin,
            SignInReason::Requested,
            false,
            Some("/home/user/.local/bin/claude"),
        )
        .unwrap();
        assert_eq!(
            login.command,
            "env BROWSER=false /home/user/.local/bin/claude auth login"
        );
        let gateway = claude_sign_in_suggestion(
            &AgentSignInTarget::ModelLogin,
            SignInReason::Requested,
            true,
            Some("/home/user/.local/bin/claude"),
        )
        .unwrap();
        assert_eq!(gateway.command, "/home/user/.local/bin/claude");
        let mcp = claude_sign_in_suggestion(
            &AgentSignInTarget::McpServer {
                name: "example".into(),
            },
            SignInReason::ToolCall,
            false,
            Some("/bin/claude"),
        )
        .unwrap();
        assert_eq!(mcp.command, "/bin/claude mcp login example --no-browser");
    }
}
