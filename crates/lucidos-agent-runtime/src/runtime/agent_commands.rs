//! Generic coding-agent command-menu builders and repository command/skill
//! scanners.
//!
//! Shared by the engine orchestration, HTTP API, and leaf coding-agent driver
//! crates without pulling in concrete coding-agent definitions.

use std::collections::BTreeSet;
use std::path::Path;

use crate::llm::coding_agent_models::{efforts_for_model, CcMenuOption};
use lucidos_events::core::coding_agent::AgentId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CcCommandsInfo {
    pub builtin_commands: Vec<String>,
    pub skill_commands: Vec<String>,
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

/// The two control commands a backend's picker reads, over its own menus.
pub fn model_and_effort_commands(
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
