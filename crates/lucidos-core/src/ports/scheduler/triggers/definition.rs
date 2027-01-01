use std::path::Path;

use serde::{Deserialize, Serialize};

use super::config::{TriggerConfig, TriggerRun};
use super::EventSubscription;
use crate::core::agent_sandbox::FileAccessCheck;
use crate::core::contained_path::{pin_contained, pin_data_entry};
use crate::core::data_access::{check_data_write, pin_data_read, pin_data_removal};
use crate::core::DATA_DIR;
use crate::engine::thread_events::permission::side_effect::SideEffectCategory;
use crate::engine::thread_events::ContextCeiling;

const TRIGGER_TOML: &str = "trigger.toml";

pub fn default_timezone() -> String {
    chrono_tz::UTC.name().to_string()
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TriggerDefinition {
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedule: Vec<String>,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub go_to_review: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    /// INVARIANT: Projected so the file shows it. A shipped value is never registered:
    /// only the owner grants a trigger side-effects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub side_effect_grant: Vec<SideEffectCategory>,
    /// INVARIANT: Projected so the file shows it. A shipped value is never registered:
    /// only the owner grants a trigger coding agents.
    #[serde(default, skip_serializing_if = "is_false")]
    pub coding_agent_grant: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_ceiling: Option<ContextCeiling>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<String>,
    /// INVARIANT: The **trigger model** this trigger's intent fires on. Omitted (None) =
    /// the account `trigger_model` preference. Scalar, so it must stay above the
    /// table fields below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_key: Option<super::ContinueKeySpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<super::ActorField>,
    // INVARIANT: Table / array-of-tables fields LAST (TOML ordering constraint):
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<EventSubscription>,
    pub run: TriggerRun,
}

impl TriggerDefinition {
    pub fn from_config(c: &TriggerConfig) -> Self {
        Self {
            name: c.name.clone(),
            slug: c.slug.clone(),
            schedule: c.schedule.clone(),
            timezone: c.timezone.clone(),
            app_id: c.app_id.clone(),
            group_id: c.group_id.clone(),
            go_to_review: c.go_to_review,
            plugin_id: c.plugin_id.clone(),
            side_effect_grant: c.side_effect_grant.clone(),
            coding_agent_grant: c.coding_agent_grant,
            context_ceiling: c.context_ceiling,
            mcp_servers: c.mcp_servers.clone(),
            model: c.model.clone(),
            reasoning_effort: c.reasoning_effort.clone(),
            provider: c.provider.clone(),
            continue_key: c.continue_key.clone(),
            actor: c.actor.clone(),
            on: c.on.clone(),
            run: c.run.clone(),
        }
    }

    /// INVARIANT: The part of a trigger a plugin ships and an update overwrites.
    /// The engine stamps the slug and plugin id. The rest belongs to the user,
    /// and an update keeps it.
    pub fn shipped_part(&self) -> Self {
        Self {
            slug: String::new(),
            plugin_id: None,
            schedule: Vec::new(),
            group_id: None,
            side_effect_grant: Vec::new(),
            coding_agent_grant: false,
            ..self.clone()
        }
    }

    pub fn as_registered(&self, plugin_id: &str) -> Option<Self> {
        Self::from_event_payload(&self.to_trigger_payload("", plugin_id))
    }

    pub fn from_event_payload(payload: &serde_json::Value) -> Option<Self> {
        let config = TriggerConfig::from_created_payload(payload).ok()?;
        Some(Self::from_config(&config))
    }

    pub fn to_plugin_update_payload(&self, trigger_id: &str, plugin_id: &str) -> serde_json::Value {
        let mut payload = self.to_trigger_payload(trigger_id, plugin_id);
        if let Some(fields) = payload.as_object_mut() {
            fields.remove("schedule");
            fields.remove("group_id");
        }
        payload
    }

    pub fn to_trigger_payload(&self, trigger_id: &str, plugin_id: &str) -> serde_json::Value {
        serde_json::json!({
            "trigger_id": trigger_id,
            "name": self.name,
            "slug": self.slug,
            "schedule": serde_json::Value::Array(vec![]),
            "timezone": self.timezone,
            "run": self.run,
            "on": self.on,
            "app_id": self.app_id,
            "go_to_review": self.go_to_review,
            "group_id": self.group_id,
            "context_ceiling": self.context_ceiling,
            "mcp_servers": self.mcp_servers,
            "plugin_id": plugin_id,
            "model": self.model,
            "reasoning_effort": self.reasoning_effort,
            "provider": self.provider,
            "continue_key": self.continue_key,
            super::actor::ACTOR_FIELD_KEY: self.actor,
        })
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }
}

/// Rewrite a plugin trigger's projection when it is missing or unreadable, so
/// an update cannot overlook an edit because its file was gone.
pub fn repair_plugin_trigger_definitions(workspace_path: &Path, configs: &[TriggerConfig]) {
    for config in configs.iter().filter(|c| c.plugin_id.is_some()) {
        if config.slug.is_empty() {
            continue;
        }
        let readable = pin_data_read(workspace_path, &trigger_toml_rel(&config.slug))
            .and_then(|file| file.read_to_string())
            .is_ok_and(|text| TriggerDefinition::from_toml(&text).is_ok());
        if !readable {
            write_trigger_definition(workspace_path, config);
        }
    }
}

fn trigger_toml_rel(slug: &str) -> String {
    format!("triggers/{slug}/{TRIGGER_TOML}")
}

pub fn write_trigger_definition(workspace_path: &Path, config: &TriggerConfig) {
    if config.slug.is_empty() {
        return;
    }
    let toml = match TriggerDefinition::from_config(config).to_toml() {
        Ok(t) => t,
        Err(e) => {
            crate::log_legacy!(
                "[TriggerDefn] serialize trigger.toml for '{}' failed: {}",
                config.slug,
                e
            );
            return;
        }
    };
    // INVARIANT: Agents can write `data/triggers/`, so a linked folder is
    // refused and a linked trigger.toml is replaced, never followed. A reader
    // sees the whole old file or the whole new one.
    let path = trigger_toml_rel(&config.slug);
    let pinned = pin_data_entry(&workspace_path.join(DATA_DIR), &path)
        .ok_or_else(|| std::io::Error::other(format!("'{path}' leaves data/ through a link")))
        .and_then(|file| check_data_write(workspace_path, &file).map(|()| file));
    if let Err(e) = pinned.and_then(|file| file.write_atomic(toml.as_bytes())) {
        crate::log_legacy!("[TriggerDefn] write {path} failed: {e}");
    }
}

pub fn remove_trigger_definition(workspace_path: &Path, slug: &str) {
    if slug.is_empty() {
        return;
    }
    let path = trigger_toml_rel(slug);
    match pin_data_removal(workspace_path, &path).and_then(|file| file.remove_file()) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            crate::log_legacy!("[TriggerDefn] remove {path} failed: {e}");
            return;
        }
    }
    let _ = std::fs::remove_dir(workspace_path.join(DATA_DIR).join("triggers").join(slug));
}

/// INVARIANT: Rebuild the whole projection from the current trigger set: write every
/// trigger's `trigger.toml` and remove orphaned ones (a deleted trigger, or a
/// `<slug>` rename that left a stale file). Called once at boot after the
/// scheduler replays events. Best-effort throughout.
pub fn rebuild_trigger_definitions(workspace_path: &Path, configs: &[TriggerConfig]) {
    use std::collections::HashSet;
    let live_slugs: HashSet<&str> = configs
        .iter()
        .map(|c| c.slug.as_str())
        .filter(|s| !s.is_empty())
        .collect();

    for config in configs {
        write_trigger_definition(workspace_path, config);
    }

    // INVARIANT: Prune orphan trigger.toml files (slug no longer live). Only the
    // trigger.toml is removed — sibling knowhow/scripts stay.
    let triggers_dir = workspace_path.join(DATA_DIR).join("triggers");
    let Ok(entries) = std::fs::read_dir(&triggers_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let slug_dir = entry.path();
        if !slug_dir.is_dir() {
            continue;
        }
        let Some(slug) = slug_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if live_slugs.contains(slug) {
            continue;
        }
        if slug_dir.join(TRIGGER_TOML).exists() {
            remove_trigger_definition(workspace_path, slug);
        }
    }
}

const TRIGGER_TOML_EXCLUDE: &str = "data/triggers/*/trigger.toml";

/// INVARIANT: Ensure the workspace repo ignores the projected `trigger.toml` files via the
/// repo-local `.git/info/exclude` (so the committed `.gitignore` is untouched).
/// Idempotent + best-effort: a non-standard `.git` (worktree file, missing info
/// dir) just degrades to the files showing as untracked — never an error.
///
/// A read that FAILED is not an empty file. A non-UTF-8 byte or any I/O error
/// leaves the file alone, because the write below replaces the whole thing.
pub fn ensure_trigger_toml_gitignored(workspace_path: &Path) {
    let git = workspace_path.join(".git");
    // INVARIANT: Agents can write `.git/`, so a link there is refused. The
    // engine names this file, so the rule against `.git` paths does not apply.
    let access = FileAccessCheck::for_workspace(workspace_path);
    let pinned = pin_contained(&git, "info/exclude")
        .ok_or_else(|| "it links outside .git/".to_string())
        .and_then(|file| access.check_pinned_write(&file).map(|()| file));
    let exclude = match pinned {
        Ok(file) => file,
        Err(e) => {
            crate::log_legacy!("[TriggerDefn] leaving .git/info/exclude untouched: {e}");
            return;
        }
    };
    let existing = match exclude.read_to_string() {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            crate::log_legacy!(
                "[TriggerDefn] read {:?} failed, leaving it untouched: {}",
                exclude.named(),
                e
            );
            return;
        }
    };
    if existing.lines().any(|l| l.trim() == TRIGGER_TOML_EXCLUDE) {
        return;
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str("# Lucidos: derived trigger definition projection (ADR 0019)\n");
    next.push_str(TRIGGER_TOML_EXCLUDE);
    next.push('\n');
    if let Err(e) = exclude.write(next) {
        crate::log_legacy!("[TriggerDefn] write {:?} failed: {}", exclude.named(), e);
    }
}
