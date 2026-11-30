//! Below-the-leaf coding-agent command menus, model reconciliation, CC settings
//! scope, and Pi wire-family resolution.
//!
//! Shared by the engine orchestration and HTTP API layers without pulling in
//! the concrete coding-agent process drivers.

use std::collections::BTreeSet;
use std::path::Path;

use crate::engine::types::CcCommandsInfo;
use crate::llm::coding_agent_models::{
    cc_model_base, cc_model_options, cc_reasoning_effort_options, codex_model_options,
    codex_reasoning_effort_options, coding_agent_reasoning_effort_options, efforts_for_model,
    pi_model_options, CcMenuOption,
};
use lucidos_core::runtime::AgentId;

use super::agent_runtime::CodingAgent;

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

const REPO_COMMAND_DIRS: [&str; 2] = [".agents/commands", ".claude/commands"];
const REPO_SKILL_DIRS: [&str; 2] = [".agents/skills", ".claude/skills"];
const CACHE_KEY_SEP: &str = "::";

/// Build the per-agent command cache key for `(repo_path, agent_id)`.
///
/// `AgentId` is validated kebab-case and can never contain `"::"`, so the
/// composite key is unambiguous and human-readable on disk.
pub fn commands_cache_key(repo_path: &str, agent_id: &AgentId) -> String {
    format!("{}{CACHE_KEY_SEP}{repo_path}", agent_id.as_str())
}

/// Normalize a persisted cache key when loading `.lucidos/cc-commands.json`.
///
/// Legacy entries stored only the bare repo path. Prefix them with
/// `legacy_default` so existing workspaces keep their cached menu across
/// upgrade.
pub fn normalize_commands_cache_key(raw_key: &str, legacy_default: &AgentId) -> String {
    if raw_key
        .split_once(CACHE_KEY_SEP)
        .is_some_and(|(prefix, _)| AgentId::new(prefix).is_ok())
    {
        raw_key.to_string()
    } else {
        commands_cache_key(raw_key, legacy_default)
    }
}

/// Scan `.agents/commands` then `.claude/commands` under `repo_root` for
/// markdown playbook files (`<name>.md`). Resolves symlinks and lists each
/// command name once, sorted alphabetically.
pub fn scan_repo_commands(repo_root: &Path) -> Vec<String> {
    let mut names = BTreeSet::new();
    for rel in REPO_COMMAND_DIRS {
        let dir = repo_root.join(rel);
        let Ok(resolved_dir) = std::fs::canonicalize(&dir) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&resolved_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file_name.starts_with('.') {
                continue;
            }
            if let Some(stem) = file_name.strip_suffix(".md") {
                if !stem.is_empty() {
                    names.insert(stem.to_string());
                }
            }
        }
    }
    names.into_iter().collect()
}

/// Scan `.agents/skills` then `.claude/skills` under `repo_root` for skill
/// folders containing `SKILL.md`. Resolves symlinks and lists each skill name
/// once, sorted alphabetically.
pub fn scan_repo_skills(repo_root: &Path) -> Vec<String> {
    let mut names = BTreeSet::new();
    for rel in REPO_SKILL_DIRS {
        let dir = repo_root.join(rel);
        let Ok(resolved_dir) = std::fs::canonicalize(&dir) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&resolved_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if dir_name.starts_with('.') {
                continue;
            }
            if std::fs::metadata(path.join("SKILL.md")).is_ok_and(|meta| meta.is_file()) {
                names.insert(dir_name.to_string());
            }
        }
    }
    names.into_iter().collect()
}

/// Scan both commands and skills under `repo_root`.
pub fn scan_repo_commands_and_skills(repo_root: &Path) -> CcCommandsInfo {
    CcCommandsInfo {
        builtin_commands: scan_repo_commands(repo_root),
        skill_commands: scan_repo_skills(repo_root),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn scans_repo_with_only_agents_folder() {
        let dir = tempfile::tempdir().unwrap();
        write_file(&dir.path().join(".agents/commands/harden.md"), "# harden");
        write_file(&dir.path().join(".agents/commands/cpa.md"), "# cpa");
        write_file(&dir.path().join(".agents/commands/.hidden.md"), "# hidden");
        write_file(&dir.path().join(".agents/commands/notes.txt"), "not md");
        write_file(
            &dir.path().join(".agents/skills/bugfix/SKILL.md"),
            "# bugfix",
        );
        write_file(&dir.path().join(".agents/skills/grill/SKILL.md"), "# grill");
        std::fs::create_dir_all(dir.path().join(".agents/skills/not-a-skill")).unwrap();

        let info = scan_repo_commands_and_skills(dir.path());
        assert_eq!(info.builtin_commands, vec!["cpa", "harden"]);
        assert_eq!(info.skill_commands, vec!["bugfix", "grill"]);
    }

    #[test]
    fn scans_repo_with_only_claude_folder() {
        let dir = tempfile::tempdir().unwrap();
        write_file(&dir.path().join(".claude/commands/harden.md"), "# harden");
        write_file(
            &dir.path().join(".claude/skills/clean-build/SKILL.md"),
            "# clean-build",
        );

        let info = scan_repo_commands_and_skills(dir.path());
        assert_eq!(info.builtin_commands, vec!["harden"]);
        assert_eq!(info.skill_commands, vec!["clean-build"]);
    }

    #[cfg(unix)]
    #[test]
    fn resolves_symlinked_claude_folders_and_lists_each_name_once() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        write_file(&dir.path().join(".agents/commands/harden.md"), "# harden");
        write_file(
            &dir.path().join(".agents/skills/bugfix/SKILL.md"),
            "# bugfix",
        );
        write_file(&dir.path().join(".agents/skills/grill/SKILL.md"), "# grill");

        std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
        symlink("../.agents/skills", dir.path().join(".claude/skills")).unwrap();
        symlink("../.agents/commands", dir.path().join(".claude/commands")).unwrap();

        let info = scan_repo_commands_and_skills(dir.path());
        assert_eq!(info.builtin_commands, vec!["harden"]);
        assert_eq!(info.skill_commands, vec!["bugfix", "grill"]);
    }

    #[test]
    fn merges_and_deduplicates_across_both_folders() {
        let dir = tempfile::tempdir().unwrap();
        write_file(&dir.path().join(".agents/commands/harden.md"), "# harden");
        write_file(&dir.path().join(".claude/commands/harden.md"), "# harden");
        write_file(&dir.path().join(".claude/commands/cpa.md"), "# cpa");
        write_file(
            &dir.path().join(".agents/skills/bugfix/SKILL.md"),
            "# bugfix",
        );
        write_file(
            &dir.path().join(".claude/skills/bugfix/SKILL.md"),
            "# bugfix",
        );
        write_file(&dir.path().join(".claude/skills/grill/SKILL.md"), "# grill");

        let info = scan_repo_commands_and_skills(dir.path());
        assert_eq!(info.builtin_commands, vec!["cpa", "harden"]);
        assert_eq!(info.skill_commands, vec!["bugfix", "grill"]);
    }

    #[test]
    fn cache_key_separates_agents_for_same_repo_and_migrates_legacy_keys() {
        let cc = AgentId::new("claude-code").unwrap();
        let pi = AgentId::new("pi").unwrap();
        assert_ne!(
            commands_cache_key("/repo/a", &cc),
            commands_cache_key("/repo/a", &pi)
        );
        assert_eq!(
            normalize_commands_cache_key("/repo/a", &cc),
            commands_cache_key("/repo/a", &cc)
        );
        assert_eq!(
            normalize_commands_cache_key("/repo/a::b", &cc),
            commands_cache_key("/repo/a::b", &cc)
        );
        assert_eq!(
            normalize_commands_cache_key(&commands_cache_key("/repo/a", &pi), &cc),
            commands_cache_key("/repo/a", &pi)
        );
    }
}
