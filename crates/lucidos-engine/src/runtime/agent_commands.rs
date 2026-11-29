//! Below-the-leaf coding-agent command menus, model reconciliation, CC settings
//! scope, and Pi wire-family resolution.
//!
//! Shared by the engine orchestration and HTTP API layers without pulling in
//! the concrete coding-agent process drivers.

use std::path::Path;

use crate::llm::coding_agent_models::{
    cc_model_base, cc_model_options, cc_reasoning_effort_options, codex_model_options,
    codex_reasoning_effort_options, coding_agent_reasoning_effort_options, efforts_for_model,
    pi_model_options, CcMenuOption,
};
use crate::llm::model_registry::{self, ModelRegistry};
use crate::llm::ProviderKind;

use super::agent_runtime::CodingAgent;
use super::pi_session_keys::PiWireFamily;

/// Map a full CC CLI model ID (e.g. `claude-sonnet-4-6`) back to the short
/// alias we originally sent (e.g. `sonnet`). Returns the input unchanged if
/// it already is a known `cc_model_options()` value or doesn't match any alias.
pub fn normalize_cc_model_id(full_id: &str) -> &str {
    if cc_model_options().iter().any(|m| m.value == full_id) {
        return full_id;
    }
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
    let normalized = normalize_cc_model_id(cc_reported);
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

/// Render one backend's `set_model` and `set_reasoning_effort` option lists.
///
/// The JSON files keep the hand-maintained effort-to-models shape, because that
/// is how upstream announces a tier: one line naming the models that accept it.
/// The wire carries the transpose, `reasoning_efforts` per MODEL row, matching
/// what `GET /api/v1/models` serves for the Lucidos Agent. One picker rule then
/// covers both surfaces: ask the model row what it offers.
pub fn model_and_effort_options(
    models: &[CcMenuOption],
    efforts: &[CcMenuOption],
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let model_options = models
        .iter()
        .map(|m| {
            serde_json::json!({
                "value": m.value,
                "resolved_model": m.resolved_model,
                "label": m.label,
                "description": m.description,
                "reasoning_efforts": m
                    .reasoning_efforts
                    .clone()
                    .unwrap_or_else(|| efforts_for_model(&m.value, efforts)),
            })
        })
        .collect();
    // No `supported_models` on the wire: the model rows now carry the same
    // information in the shape the picker reads.
    let effort_options = efforts
        .iter()
        .map(|e| {
            serde_json::json!({
                "value": e.value,
                "label": e.label,
                "description": e.description,
            })
        })
        .collect();
    (model_options, effort_options)
}

/// Model families, strongest first: the order the picker groups them in.
const CC_FAMILIES_STRONGEST_FIRST: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// The model a row runs: the id Claude Code resolved it to, else its own value.
fn model_run_by(option: &CcMenuOption) -> &str {
    option.resolved_model.as_deref().unwrap_or(&option.value)
}

/// A model id's family rank and version, read from its dash-separated parts.
/// `claude-opus-4-8[1m]` is Opus 4.8. A version-free alias such as `opus`
/// has an empty version, so it sorts after every numbered one in its family.
/// A dated id's date part is not a version, so a number stops the read.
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
///
/// Default first, then the strongest family first, newest version first. A
/// row that runs the same model as a row above it is left out, Default
/// excepted. Display only: a spawn validates against the full list, so the
/// id of a row left out here is still accepted.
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

/// The two control commands a backend's picker reads, over its own menus.
pub(crate) fn model_and_effort_commands(
    models: &[CcMenuOption],
    efforts: &[CcMenuOption],
) -> serde_json::Value {
    let (model_options, effort_options) = model_and_effort_options(models, efforts);
    serde_json::json!([
        {
            "subtype": "set_model",
            "label": "Model",
            "params": [{ "key": "model", "label": "Model", "options": model_options }]
        },
        {
            "subtype": "set_reasoning_effort",
            "label": "Reasoning Effort",
            "params": [{ "key": "effort", "label": "Reasoning Effort", "options": effort_options }]
        }
    ])
}

/// The Claude Code picker's control commands.
pub fn cc_command_definitions() -> serde_json::Value {
    model_and_effort_commands(
        &cc_picker_rows(&cc_model_options()),
        cc_reasoning_effort_options(),
    )
}

/// The Codex picker's control commands.
pub fn codex_command_definitions() -> serde_json::Value {
    model_and_effort_commands(codex_model_options(), codex_reasoning_effort_options())
}

/// The Pi picker's control commands.
pub fn pi_command_definitions() -> serde_json::Value {
    model_and_effort_commands(
        pi_model_options(),
        coding_agent_reasoning_effort_options(CodingAgent::Pi),
    )
}

/// Resolve which wire family pi should speak for `model` given the workspace's
/// currently configured providers.
pub fn resolve_pi_wire_family(
    registry: &ModelRegistry,
    configured: &[ProviderKind],
    model: &str,
) -> PiWireFamily {
    match model_registry::resolve_route(registry, model, None, |p| configured.contains(&p)) {
        Ok(route) => PiWireFamily::for_provider_model(route.provider, &route.wire_id),
        Err(_) => PiWireFamily::Vertex,
    }
}

fn is_valid_effort(value: &str) -> bool {
    cc_reasoning_effort_options()
        .iter()
        .any(|m| m.value == value)
}

/// Where one Claude Code session finds its defaults, read fresh per spawn.
///
/// It sees exactly the env the spawned CC sees. The engine's raw process env
/// would not do: it holds the workspace env vars as of engine startup, so a
/// value read there goes stale the moment a variable changes.
pub struct CcSettingsScope<'a> {
    /// The workspace env vars the spawn injects (`SpawnArgs::user_env_vars`).
    pub env: &'a [(String, String)],
    /// What CC inherits for a name `env` does not set. Production passes
    /// `core::inherited_env_var`, and tests pass a stub.
    pub inherited: fn(&str) -> Option<String>,
    /// The `CLAUDE_CONFIG_DIR` the session runs under, holding the user settings.
    pub config_dir: Option<&'a Path>,
    /// The session's cwd, whose `.claude/` holds the project settings.
    pub project_dir: &'a Path,
}

impl CcSettingsScope<'_> {
    /// The effort CC runs at when no caller pinned one.
    pub fn default_effort(&self) -> Option<String> {
        self.resolve("CLAUDE_CODE_EFFORT_LEVEL", "effortLevel", |v| {
            let v = v.to_lowercase();
            is_valid_effort(&v).then_some(v)
        })
    }

    /// The model CC picks when no `--model` is passed. `None` means CC's
    /// built-in default, which only its Init event names.
    pub fn default_model(&self) -> Option<String> {
        self.resolve("ANTHROPIC_MODEL", "model", |v| {
            let v = v.trim();
            (!v.is_empty()).then(|| v.to_string())
        })
    }

    /// CC's own order, highest first: the env var, then the local project,
    /// project and user settings files. The source order is CC's
    /// `userSettings < projectSettings < localSettings < flagSettings`. The
    /// engine's `--settings` file (flagSettings) sets neither key, so it is
    /// skipped here.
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
