use std::sync::{Arc, LazyLock};

use super::{model_registry::ProviderKind, reasoning::supported_efforts};

use crate::core::coding_agent::CodingAgent;

use super::intelligence_rungs::strip_version_pin;

/// INVARIANT: The Claude Code profile a thread is bound to: its *account pin*.
///
/// Claude Code treats an unset `CLAUDE_CONFIG_DIR` as a different profile from
/// one set to its default path. The two read different keychain entries and
/// different `.claude.json` files, so only one of them holds the user's login.
/// A pinned spawn therefore replays exactly what turn 1 ran with.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum AccountPin {
    DefaultConfigDir { dir: String },
    ExplicitConfigDir { dir: String },
}

impl AccountPin {
    pub fn for_first_session(live: Option<String>, default_dir: Option<String>) -> Option<Self> {
        match live {
            Some(dir) => Some(Self::ExplicitConfigDir { dir }),
            None => default_dir.map(|dir| Self::DefaultConfigDir { dir }),
        }
    }

    /// INVARIANT: Resolve a recorded pin.
    ///
    /// `explicit` is `None` on rows written before the engine recorded it.
    /// Those rows stored `default_dir` for an unset variable too, so that one
    /// path is ambiguous. It counts as explicit only while the live env still
    /// sets exactly that path. Any other path can only have come from the
    /// variable.
    pub fn from_recorded(
        dir: String,
        explicit: Option<bool>,
        live: Option<&str>,
        default_dir: Option<&str>,
    ) -> Self {
        let explicit = explicit
            .unwrap_or_else(|| Some(dir.as_str()) != default_dir || live == Some(dir.as_str()));
        if explicit {
            Self::ExplicitConfigDir { dir }
        } else {
            Self::DefaultConfigDir { dir }
        }
    }

    pub fn dir(&self) -> &str {
        match self {
            Self::DefaultConfigDir { dir } | Self::ExplicitConfigDir { dir } => dir,
        }
    }

    pub fn is_explicit(&self) -> bool {
        matches!(self, Self::ExplicitConfigDir { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct CcMenuOption {
    pub value: String,
    #[serde(default)]
    pub resolved_model: Option<String>,
    pub label: String,
    pub description: String,
    #[serde(default)]
    pub supported_models: Option<Vec<String>>,
    /// INVARIANT: The window a session on this model actually runs under, in tokens.
    ///
    /// Absent on almost every row, because it is an OVERRIDE of what
    /// `llm::model_registry::context_window_for` infers from the id. Declare it
    /// only where the backend's window differs, and read it through
    /// [`coding_agent_context_window`].
    ///
    /// The two answers differ because they describe different requests. The
    /// registry describes the one LUCIDOS makes, where 1M mode is gated on our
    /// own `[1m]` suffix. A coding agent makes its own request and picks its
    /// own context mode, so nothing here bounds a prompt the engine packs.
    #[serde(default)]
    pub context_window: Option<usize>,
    #[serde(default)]
    pub reasoning_efforts: Option<Vec<String>>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default = "offered_by_default")]
    pub offered: bool,
}

fn offered_by_default() -> bool {
    true
}

#[derive(Debug, serde::Deserialize)]
struct CcMenuOptionsFile {
    models: Vec<CcMenuOption>,
    reasoning_efforts: Vec<CcMenuOption>,
}

const CC_MENU_OPTIONS_JSON: &str = include_str!("cc_menu_options.json");

static CC_MENU_OPTIONS: std::sync::LazyLock<CcMenuOptionsFile> = std::sync::LazyLock::new(|| {
    serde_json::from_str(CC_MENU_OPTIONS_JSON)
        .expect("cc_menu_options.json is malformed — see llm/cc_menu_options.json")
});

pub fn curated_cc_model_options() -> &'static [CcMenuOption] {
    &CC_MENU_OPTIONS.models
}

static OFFERED_CURATED_CC_MODEL_OPTIONS: std::sync::LazyLock<std::sync::Arc<[CcMenuOption]>> =
    std::sync::LazyLock::new(|| offered_cc_model_options(None));

type DiscoveredOptionsProvider = fn() -> Option<std::sync::Arc<[CcMenuOption]>>;
type RefusedModelChecker = fn(&str) -> bool;

static DISCOVERED_CC_OPTIONS_PROVIDER: std::sync::RwLock<Option<DiscoveredOptionsProvider>> =
    std::sync::RwLock::new(None);
static CC_MODEL_REFUSED_CHECKER: std::sync::RwLock<Option<RefusedModelChecker>> =
    std::sync::RwLock::new(None);

/// Register the runtime discovery provider for Claude Code models.
pub fn register_discovered_cc_options_provider(provider: DiscoveredOptionsProvider) {
    let mut guard = DISCOVERED_CC_OPTIONS_PROVIDER
        .write()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(provider);
}

/// Register the predicate that reports whether a Claude Code model was
/// recently refused by the CLI.
pub fn register_cc_model_refused_checker(checker: RefusedModelChecker) {
    let mut guard = CC_MODEL_REFUSED_CHECKER
        .write()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(checker);
}

/// Whether `model` was recently refused by Claude Code.
pub fn is_cc_model_refused(model: &str) -> bool {
    let checker = *CC_MODEL_REFUSED_CHECKER
        .read()
        .unwrap_or_else(|e| e.into_inner());
    checker.is_some_and(|f| f(model))
}

pub fn cc_model_options() -> std::sync::Arc<[CcMenuOption]> {
    let provider = *DISCOVERED_CC_OPTIONS_PROVIDER
        .read()
        .unwrap_or_else(|e| e.into_inner());
    provider
        .and_then(|f| f())
        .unwrap_or_else(|| OFFERED_CURATED_CC_MODEL_OPTIONS.clone())
}

/// INVARIANT: Claude Code's own rows first, then the offered curated rows it did not list.
///
/// A model Claude Code accepts through `--model` can be absent from its list, so
/// the curated rows fill that gap. A discovered row wins on its value, which
/// keeps Claude Code's label and the `resolvedModel` it reported. A discovered
/// row whose value a curated `offered: false` row withdraws is dropped, because
/// a withdrawn model stays withdrawn whatever Claude Code lists.
///
/// A model Claude Code substituted stays offered: the owner decides whether
/// it leaves the ladder (`is_cc_model_refused`, backed by `lucidos-agent-claude-code`).
pub fn offered_cc_model_options(
    discovered: Option<&[CcMenuOption]>,
) -> std::sync::Arc<[CcMenuOption]> {
    let discovered = discovered.unwrap_or_default();
    let is_withdrawn = |value: &str| {
        curated_cc_model_options()
            .iter()
            .any(|c| !c.offered && c.value == value)
    };
    let kept = discovered.iter().filter(|d| !is_withdrawn(&d.value));
    let unlisted = curated_cc_model_options()
        .iter()
        .filter(|c| c.offered && !discovered.iter().any(|d| d.value == c.value));
    kept.chain(unlisted).cloned().collect()
}

pub fn cc_model_base(id: &str) -> &str {
    id.split(['[', '@']).next().unwrap_or(id)
}

pub fn cc_reasoning_effort_options() -> &'static [CcMenuOption] {
    &CC_MENU_OPTIONS.reasoning_efforts
}

#[derive(Debug, serde::Deserialize)]
struct CodexMenuOptionsFile {
    models: Vec<CcMenuOption>,
    reasoning_efforts: Vec<CcMenuOption>,
}

const CODEX_MENU_OPTIONS_JSON: &str = include_str!("codex_menu_options.json");

static CODEX_MENU_OPTIONS: std::sync::LazyLock<CodexMenuOptionsFile> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str(CODEX_MENU_OPTIONS_JSON)
            .expect("codex_menu_options.json is malformed — see llm/codex_menu_options.json")
    });

pub fn codex_model_options() -> &'static [CcMenuOption] {
    &CODEX_MENU_OPTIONS.models
}

pub fn codex_reasoning_effort_options() -> &'static [CcMenuOption] {
    &CODEX_MENU_OPTIONS.reasoning_efforts
}

/// The canonical provider family used to determine a Pi model's reasoning
/// effort vocabulary when computing the static menu options.
pub fn pi_model_effort_provider(model: &str) -> ProviderKind {
    if model.starts_with("claude-") {
        ProviderKind::Anthropic
    } else if model.starts_with("gpt-") {
        ProviderKind::OpenAi
    } else if model.starts_with("grok-") {
        ProviderKind::XAi
    } else if model.starts_with("gemini-") {
        ProviderKind::Vertex
    } else if model.ends_with("-free") {
        ProviderKind::OpenCodeFree
    } else {
        ProviderKind::OpenRouter
    }
}

/// Thinking levels `pi --thinking` accepts (ADR 0831). Models whose native
/// effort ladder includes `none` or `max` are filtered to this set for Pi.
const PI_ACCEPTED_EFFORTS: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];

static PI_MODEL_OPTIONS: LazyLock<Arc<[CcMenuOption]>> = LazyLock::new(|| {
    let rows: Vec<CcMenuOption> = serde_json::from_str(include_str!("pi_menu_options.json"))
        .expect("pi_menu_options.json is malformed");
    rows.into_iter()
        .map(|mut row| {
            let provider = pi_model_effort_provider(&row.value);
            row.reasoning_efforts = Some(
                supported_efforts(provider, &row.value)
                    .iter()
                    .filter(|tier| PI_ACCEPTED_EFFORTS.contains(tier))
                    .map(|tier| tier.to_string())
                    .collect(),
            );
            row
        })
        .collect()
});

pub fn pi_model_options() -> &'static Arc<[CcMenuOption]> {
    &PI_MODEL_OPTIONS
}

pub fn pi_effort_vocabulary() -> &'static [&'static str] {
    static EFFORTS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        super::EFFORT_LADDER
            .iter()
            .copied()
            .filter(|tier| PI_ACCEPTED_EFFORTS.contains(tier))
            .filter(|tier| {
                pi_model_options().iter().any(|row| {
                    row.reasoning_efforts
                        .as_deref()
                        .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                })
            })
            .collect()
    });
    &EFFORTS
}

static PI_EFFORT_OPTIONS: LazyLock<Vec<CcMenuOption>> = LazyLock::new(|| {
    pi_effort_vocabulary()
        .iter()
        .map(|tier| {
            let supported_models = pi_model_options()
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
                context_window: None,
                reasoning_efforts: None,
                default_effort: None,
                offered: true,
            }
        })
        .collect()
});

pub fn efforts_for_model(model: &str, efforts: &[CcMenuOption]) -> Vec<String> {
    efforts
        .iter()
        .filter(|e| {
            e.supported_models
                .as_ref()
                .is_none_or(|allowed| allowed.iter().any(|m| m == model))
        })
        .map(|e| e.value.clone())
        .collect()
}

pub fn coding_agent_model_options(agent: CodingAgent) -> Arc<[CcMenuOption]> {
    match agent {
        CodingAgent::ClaudeCode => cc_model_options(),
        CodingAgent::Codex => CODEX_MODEL_OPTIONS.clone(),
        CodingAgent::Pi => pi_model_options().clone(),
    }
}

static CODEX_MODEL_OPTIONS: std::sync::LazyLock<Arc<[CcMenuOption]>> =
    std::sync::LazyLock::new(|| codex_model_options().into());

pub fn curated_coding_agent_model_options(agent: CodingAgent) -> &'static [CcMenuOption] {
    match agent {
        CodingAgent::ClaudeCode => curated_cc_model_options(),
        CodingAgent::Codex => codex_model_options(),
        CodingAgent::Pi => pi_model_options(),
    }
}

/// INVARIANT: The context window a coding-agent session runs `model` under, when the
/// backend's own window differs from what the model registry infers.
///
/// `None` means nothing is declared, and the caller falls back to
/// `context_window_for`. That fallback is right for the engine's own calls and
/// wrong for these: it answers 200k for most bare `claude-` ids, because LUCIDOS
/// gates 1M mode on its own `[1m]` suffix. Claude Code does not. A Sonnet 5
/// session runs 1M whatever we spell, so a capture rendered a real 240k prompt
/// as "203k / 200k (100%)" before this existed.
///
/// The windows are declared on the curated rows, which stay the overlay after
/// discovery. An alias is never followed to the model it runs: a legacy id
/// folds onto its alias (`normalize_cc_model_id`), so the alias's current model
/// says nothing about the session that reported it.
///
/// The lookup ignores a `@default` version pin. The curated file writes it on two
/// rows (`claude-opus-5@default`), and the agent strips it when it echoes the
/// model back. It deliberately does NOT ignore `[1m]`, which keeps a 1M row
/// distinct from its bare sibling. [`likely_intended_model`] documents the same
/// rule.
pub fn coding_agent_context_window(agent: CodingAgent, model: &str) -> Option<usize> {
    let target = strip_version_pin(model);
    curated_coding_agent_model_options(agent)
        .iter()
        .find(|o| strip_version_pin(&o.value) == target)
        .and_then(|o| o.context_window)
}

pub fn coding_agent_reasoning_effort_options(agent: CodingAgent) -> &'static [CcMenuOption] {
    match agent {
        CodingAgent::ClaudeCode => cc_reasoning_effort_options(),
        CodingAgent::Codex => codex_reasoning_effort_options(),
        CodingAgent::Pi => &PI_EFFORT_OPTIONS,
    }
}

pub fn validate_coding_agent_model(
    agent: CodingAgent,
    model: Option<&str>,
) -> Result<Option<String>, String> {
    validate_model_against(agent, model, &coding_agent_model_options(agent))
}

/// Validate input whose caller will keep the ID as supplied.
pub fn validate_coding_agent_model_id(agent: CodingAgent, model: &str) -> Result<(), String> {
    let model = model.trim();
    let options = coding_agent_model_options(agent);
    if model.is_empty() || offered_row(&options, model).is_some() {
        Ok(())
    } else {
        Err(model_not_offered(agent, model, &options))
    }
}

pub fn validate_model_against(
    agent: CodingAgent,
    model: Option<&str>,
    options: &[CcMenuOption],
) -> Result<Option<String>, String> {
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if offered_row(options, model).is_some() {
        return Ok(Some(model.to_string()));
    }
    let mut exact = options.iter().filter(|row| {
        row.value.eq_ignore_ascii_case(model) || row.label.eq_ignore_ascii_case(model)
    });
    if let Some(row) = exact.next() {
        return if exact.next().is_none() {
            Ok(Some(row.value.clone()))
        } else {
            Err(model_not_offered(agent, model, options))
        };
    }
    if model.len() > 1
        && model.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && model.bytes().any(|byte| byte.is_ascii_alphabetic())
    {
        let mut matches = options.iter().filter(|row| {
            [row.value.as_str(), row.label.as_str()]
                .into_iter()
                .flat_map(|text| text.split(|c: char| !c.is_ascii_alphanumeric()))
                .any(|token| token.eq_ignore_ascii_case(model))
        });
        if let Some(row) = matches.next().filter(|_| matches.next().is_none()) {
            return Ok(Some(row.value.clone()));
        }
    }
    Err(model_not_offered(agent, model, options))
}

fn model_not_offered(agent: CodingAgent, model: &str, options: &[CcMenuOption]) -> String {
    let offered = options
        .iter()
        .map(describe_row)
        .collect::<Vec<_>>()
        .join(", ");
    let hint = likely_intended_model(model, options)
        .map(|likely| format!(", which spells that model '{likely}'"))
        .unwrap_or_default();
    format!(
        "model '{model}' is not offered by {}{hint}. Choose one of: {offered}",
        agent.as_str(),
    )
}

pub fn offered_row<'a>(options: &'a [CcMenuOption], model: &str) -> Option<&'a CcMenuOption> {
    options.iter().find(|o| o.value == model).or_else(|| {
        options
            .iter()
            .find(|o| o.resolved_model.as_deref() == Some(model))
    })
}

fn describe_row(option: &CcMenuOption) -> String {
    match option.resolved_model.as_deref() {
        Some(runs) if runs != option.value => format!("{} (runs {runs})", option.value),
        _ => option.value.clone(),
    }
}

/// INVARIANT: The single offered id that is a close misspelling of a rejected `model`,
/// or `None` when no exactly-one candidate is close enough to name.
///
/// Checked two ways, one at a time. First with a `@default` version pin
/// removed, the LUCIDOS CHAT picker's own decoration. Then with a trailing
/// `[1m]` context-window suffix removed.
///
/// Never both at once. Claude Code's own list pins `@default` on one row,
/// `claude-opus-5@default`. It pins `[1m]` on a different row for the same
/// model, `claude-opus-5[1m]`. Stripping both would collapse those two ids
/// into one stem and turn a clean match into a guess.
fn likely_intended_model<'a>(model: &str, options: &'a [CcMenuOption]) -> Option<&'a str> {
    unique_match_after(model, options, strip_version_pin).or_else(|| {
        unique_match_after(model, options, |id| {
            id.strip_suffix("[1m]").unwrap_or(id).to_string()
        })
    })
}

fn unique_match_after<'a>(
    model: &str,
    options: &'a [CcMenuOption],
    strip: impl Fn(&str) -> String,
) -> Option<&'a str> {
    let target = strip(model);
    let mut matches = options.iter().filter(|o| strip(&o.value) == target);
    let first = matches.next()?;
    matches.next().is_none().then_some(first.value.as_str())
}

/// INVARIANT: Validate a caller-supplied reasoning effort against the backend AND the
/// model that will run it. Refuses an out-of-vocabulary tier for the same
/// reason [`validate_coding_agent_model`] refuses an unknown model.
///
/// The model half exists because Codex declares some tiers per model, and its
/// driver DROPS a tier the model does not offer rather than failing: an
/// unsupported value kills the turn outright. The session still records the
/// tier that was asked for, so the picker would show one the turn never ran at.
/// Refusing the caller here is what keeps the two honest.
///
/// **An absent model is refused for such a tier, not waved through.** The
/// driver tests the restriction against the model in the request. So a
/// restricted tier with no model is dropped before the backend is consulted,
/// whatever its own config would have picked.
///
/// `validate_codex_effort` stays as the driver's last-resort guard. A
/// mid-session `set_reasoning_effort` and a resumed thread both reach it
/// without passing here.
pub fn validate_coding_agent_effort(
    agent: CodingAgent,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(effort) = effort.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    let options = coding_agent_reasoning_effort_options(agent);
    let model = model.map(str::trim).unwrap_or("");
    if agent == CodingAgent::Pi && model.is_empty() && pi_effort_vocabulary().contains(&effort) {
        return Ok(Some(effort.to_string()));
    }
    // INVARIANT: A discovered row names its own tiers, and the picker offers exactly
    // those. Refusing anything else keeps the spawn and the picker in step.
    let row_tiers = offered_row(&coding_agent_model_options(agent), model)
        .and_then(|o| o.reasoning_efforts.clone());
    if let Some(tiers) = row_tiers {
        return effort_within_row_tiers(agent, model, effort, &tiers);
    }
    if agent == CodingAgent::Pi && !model.is_empty() {
        return Err(format!("Pi does not offer model '{model}'"));
    }
    if efforts_for_model(model, options)
        .iter()
        .any(|o| o == effort)
    {
        return Ok(Some(effort.to_string()));
    }
    let Some(row) = options.iter().find(|o| o.value == effort) else {
        let offered = options
            .iter()
            .map(|o| o.value.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "reasoning_effort '{}' is not offered by {}. Choose one of: {}",
            effort,
            agent.as_str(),
            offered
        ));
    };
    let Some(runs_on) = row.supported_models.as_ref() else {
        return Ok(Some(effort.to_string()));
    };
    Err(format!(
        "reasoning_effort '{}' runs only on these {} models: {}. Pass one as `model`; \
         on any other the backend drops the tier and runs at its own default.",
        effort,
        agent.as_str(),
        runs_on.join(", ")
    ))
}

pub fn effort_within_row_tiers(
    agent: CodingAgent,
    model: &str,
    effort: &str,
    tiers: &[String],
) -> Result<Option<String>, String> {
    if tiers.iter().any(|t| t == effort) {
        return Ok(Some(effort.to_string()));
    }
    let offered = if tiers.is_empty() {
        "none".to_string()
    } else {
        tiers.join(", ")
    };
    Err(format!(
        "reasoning_effort '{effort}' is not offered for model '{model}' by {}. \
         It offers: {offered}",
        agent.as_str()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callers_that_keep_the_input_require_a_model_id() {
        assert!(validate_coding_agent_model_id(CodingAgent::Pi, "neon").is_err());
        assert!(validate_coding_agent_model_id(CodingAgent::Pi, "gemini-4-neon").is_ok());
    }

    #[test]
    fn shorthand_resolves_to_one_canonical_picker_value() {
        let options = curated_coding_agent_model_options(CodingAgent::Pi);
        for (shorthand, expected) in [
            (" neon ", "gemini-4-neon"),
            ("Gemini 4 NEON", "gemini-4-neon"),
            ("CARBON", "gemini-4-carbon"),
        ] {
            assert_eq!(
                validate_model_against(CodingAgent::Pi, Some(shorthand), options),
                Ok(Some(expected.to_string())),
            );
        }
        for rejected in ["gemini", "gemini-4", "claude-sonnet-9", "x", "7"] {
            let error = validate_model_against(CodingAgent::Pi, Some(rejected), options)
                .expect_err("ambiguous and unknown names must fail");
            assert!(error.contains(&format!("model '{rejected}' is not offered by pi")));
        }
    }

    #[test]
    fn exact_picker_matches_take_precedence_over_tokens() {
        let options = OFFERED_CURATED_CC_MODEL_OPTIONS.as_ref();
        assert_eq!(
            validate_model_against(CodingAgent::ClaudeCode, Some("Opus"), options),
            Ok(Some("opus".into())),
        );
        let aliased_picker = [
            CcMenuOption {
                label: "Flagship".into(),
                ..offered_row(options, "claude-opus-5-5").unwrap().clone()
            },
            CcMenuOption {
                label: "Flagship (1M)".into(),
                ..offered_row(options, "claude-opus-5-5[1m]").unwrap().clone()
            },
        ];
        assert_eq!(
            validate_model_against(CodingAgent::ClaudeCode, Some("FLAGSHIP"), &aliased_picker),
            Ok(Some("claude-opus-5-5".into())),
        );
    }
}
