use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServer {
    pub id: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, McpEnvValue>,
    pub auto_approve: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub tools: Vec<crate::engine::thread_events::McpTool>,
    /// INVARIANT: When [`Self::tools`] was last read off a live server. `None` means never
    /// observed, which is NOT the same as observed-and-empty: one is unknown
    /// and the other is genuinely free.
    pub tools_observed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub switches: McpToolSwitches,
}

/// INVARIANT: Which of a server's tools the owner switched off, keyed on each
/// tool's own MCP name. A wire name is no key: it changes when a sibling with a
/// colliding name appears or goes (ADR 0980).
///
/// `legacy_disabled_wire_names` holds the wire names stored before the switch
/// was keyed on names. Nothing writes it after the migration. Each entry keeps
/// every tool it could have named off, unless the owner switched that tool back
/// on, which lands its name in `legacy_reenabled_tools`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolSwitches {
    pub disabled_tools: Vec<String>,
    pub legacy_disabled_wire_names: Vec<String>,
    pub legacy_reenabled_tools: Vec<String>,
}

impl McpToolSwitches {
    pub fn tool_disabled(&self, server_id: &str, tool_name: &str) -> bool {
        self.disabled_tools.iter().any(|n| n == tool_name)
            || (self.legacy_matches(server_id, tool_name)
                && !self.legacy_reenabled_tools.iter().any(|n| n == tool_name))
    }

    /// INVARIANT: Fails closed. An entry matches either wire name the tool can
    /// ever carry, tagged or not. A sibling that comes or goes never reopens it,
    /// since the match reads the tool's own name alone.
    fn legacy_matches(&self, server_id: &str, tool_name: &str) -> bool {
        let forms = [
            candidate_wire_tool_name(server_id, tool_name, false),
            candidate_wire_tool_name(server_id, tool_name, true),
        ];
        self.legacy_disabled_wire_names
            .iter()
            .any(|entry| forms.iter().flatten().any(|form| form == entry))
    }

    /// INVARIANT: The switches after the owner set `tool_name` to `disabled`, or
    /// `None` when the tool already has that state. A real toggle moves one name
    /// in one list, so Undo can read the toggle back off the event.
    pub fn toggled(&self, server_id: &str, tool_name: &str, disabled: bool) -> Option<Self> {
        if self.tool_disabled(server_id, tool_name) == disabled {
            return None;
        }
        let mut next = self.clone();
        let legacy = self.legacy_matches(server_id, tool_name);
        match (disabled, legacy) {
            (true, true) => next.legacy_reenabled_tools.retain(|n| n != tool_name),
            (true, false) => next.disabled_tools.push(tool_name.to_string()),
            (false, _) => {
                next.disabled_tools.retain(|n| n != tool_name);
                if next.tool_disabled(server_id, tool_name) {
                    next.legacy_reenabled_tools.push(tool_name.to_string());
                }
            }
        }
        next.disabled_tools = sorted_set(next.disabled_tools);
        next.legacy_reenabled_tools = sorted_set(next.legacy_reenabled_tools);
        Some(next)
    }
}

/// INVARIANT: Which name a `McpServerDisabledToolsChanged` row keys on. A row
/// written before ADR 0980 has none and reads as `WireName`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpToolKey {
    #[default]
    WireName,
    ToolName,
}

fn sorted_set(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names.dedup();
    names
}

/// INVARIANT: FNV-1a over the name, as eight hex digits. Deliberately not `DefaultHasher`,
/// whose output is unspecified across Rust releases: a wire name has to mean
/// the same tool after an upgrade.
pub fn stable_tag(name: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{:08x}", hash)
}

/// INVARIANT: The wire name `tool_name` gets on server `server_id`, untagged or
/// tagged. Only the tool half is rewritten and budgeted, so truncation never
/// cuts the `__` separator. `None` when the budget leaves no room for the tool.
pub fn candidate_wire_tool_name(server_id: &str, tool_name: &str, tagged: bool) -> Option<String> {
    let prefix = format!("mcp__{}__", server_id);
    let budget = crate::llm::validate::MAX_TOOL_NAME_LEN.saturating_sub(prefix.len());
    let base = crate::llm::validate::wire_safe_tool_name(tool_name);
    let suffix = if tagged {
        format!("_{}", stable_tag(tool_name))
    } else {
        String::new()
    };
    let keep = budget.saturating_sub(suffix.len());
    (keep > 0).then(|| {
        format!(
            "{}{}{}",
            prefix,
            &base[..base.floor_char_boundary(keep)],
            suffix
        )
    })
}

impl McpServer {
    pub fn launch_spec(&self) -> LaunchSpec<'_> {
        LaunchSpec {
            command: &self.command,
            args: &self.args,
            env: &self.env,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpEnvValue {
    Plain(String),
    Credential { credential: String },
}

// INVARIANT: Manual `Debug`, so a plain value, often an API key, never reaches a log.
impl std::fmt::Debug for McpEnvValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plain(_) => f.write_str("Plain(<redacted>)"),
            Self::Credential { credential } => write!(f, "Credential({credential})"),
        }
    }
}

#[derive(Clone, Copy)]
pub struct LaunchSpec<'a> {
    pub command: &'a str,
    pub args: &'a [String],
    pub env: &'a HashMap<String, McpEnvValue>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchLineMode {
    /// INVARIANT: The value verbatim. Only the fingerprint reads a stored row this way,
    /// since a stored plain value is sealed at rest.
    Real,
    Masked,
}

impl LaunchSpec<'_> {
    /// INVARIANT: The shell line this launch amounts to, for the command guard to read
    /// as a `run_bash` command.
    ///
    /// The spawn runs the command with its arguments and environment, through
    /// no shell, in `spawn_cwd`. The line states each part: a `VAR=` preamble
    /// for the environment, and a `cd` when the spawn does not run in `root`,
    /// where a bash command runs.
    pub fn command_line(
        &self,
        spawn_cwd: &std::path::Path,
        root: &std::path::Path,
        mode: LaunchLineMode,
    ) -> String {
        let mut words = Vec::new();
        if !same_directory(spawn_cwd, root) {
            words.extend(["cd".to_string(), shell_word(&spawn_cwd.to_string_lossy())]);
            words.push("&&".to_string());
        }
        let mut env: Vec<_> = self.env.iter().collect();
        env.sort_by_key(|(name, _)| name.as_str());
        for (name, value) in env {
            let value = match (value, mode) {
                (McpEnvValue::Plain(v), LaunchLineMode::Real) => shell_word(v),
                (McpEnvValue::Plain(_), LaunchLineMode::Masked) => shell_word("<stored value>"),
                (McpEnvValue::Credential { credential }, _) => {
                    shell_word(&format!("<credential {credential}>"))
                }
            };
            words.push(format!("{name}={value}"));
        }
        words.push(shell_word(self.command));
        words.extend(self.args.iter().map(|a| shell_word(a)));
        words.join(" ")
    }
}

/// INVARIANT: A server's launch line in the two forms the list needs.
///
/// Only the shown form can be sent or logged: its secret arguments are masked.
/// The full form is for the safety verdict, which must read the whole command.
#[derive(Clone, PartialEq, Eq)]
pub struct McpLaunchLine {
    shown: String,
    full: String,
}

impl McpLaunchLine {
    pub fn new(shown: String, full: String) -> Self {
        Self { shown, full }
    }

    pub fn shown(&self) -> &str {
        &self.shown
    }

    /// For classifying, never for output.
    pub fn full(&self) -> &str {
        &self.full
    }
}

impl std::fmt::Debug for McpLaunchLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.shown.fmt(f)
    }
}

impl Serialize for McpLaunchLine {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.shown)
    }
}

fn same_directory(a: &std::path::Path, b: &std::path::Path) -> bool {
    let resolve =
        |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    resolve(a) == resolve(b)
}

pub fn shell_word(s: &str) -> String {
    let inert = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !s.is_empty() && s.chars().all(inert) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy(entries: &[&str]) -> McpToolSwitches {
        McpToolSwitches {
            legacy_disabled_wire_names: entries.iter().map(|e| e.to_string()).collect(),
            ..McpToolSwitches::default()
        }
    }

    fn tagged(tool: &str) -> String {
        candidate_wire_tool_name("srv", tool, true).unwrap()
    }

    #[test]
    fn a_name_keyed_switch_ignores_the_tool_s_siblings() {
        let off = McpToolSwitches::default()
            .toggled("srv", "a_b", true)
            .expect("a real toggle");
        assert_eq!(off.disabled_tools, vec!["a_b".to_string()]);
        assert!(off.tool_disabled("srv", "a_b"));
        assert!(!off.tool_disabled("srv", "a.b"));
    }

    #[test]
    fn a_legacy_entry_keeps_its_tool_off_tagged_or_not() {
        let bare = legacy(&["mcp__srv__a_b"]);
        assert!(bare.tool_disabled("srv", "a_b"), "still alone");
        assert!(
            bare.tool_disabled("srv", "a.b"),
            "fails closed on a collision"
        );
        assert!(!bare.tool_disabled("srv", "c"));

        let was_tagged = legacy(&[&tagged("a_b")]);
        assert!(was_tagged.tool_disabled("srv", "a_b"), "the sibling went");
        assert!(
            !was_tagged.tool_disabled("srv", "a.b"),
            "a tag names one tool"
        );
    }

    #[test]
    fn a_legacy_entry_survives_a_substitute_and_holds_the_returning_tool() {
        let switches = legacy(&["mcp__srv__a_b"]);
        let reenabled = switches
            .toggled("srv", "a.b", false)
            .expect("a.b was off through the entry");
        assert_eq!(reenabled.legacy_reenabled_tools, vec!["a.b".to_string()]);
        assert_eq!(
            reenabled.legacy_disabled_wire_names, switches.legacy_disabled_wire_names,
            "nothing deletes a legacy entry"
        );
        assert!(!reenabled.tool_disabled("srv", "a.b"));
        assert!(
            reenabled.tool_disabled("srv", "a_b"),
            "the original stays off"
        );
    }

    #[test]
    fn a_toggle_to_the_current_state_changes_nothing() {
        let switches = legacy(&["mcp__srv__a_b"]);
        assert_eq!(switches.toggled("srv", "a_b", true), None);
        assert_eq!(
            McpToolSwitches::default().toggled("srv", "a_b", false),
            None
        );
    }

    #[test]
    fn every_real_toggle_moves_one_name_in_one_list() {
        let start = legacy(&["mcp__srv__a_b"]);
        let on = start.toggled("srv", "a_b", false).unwrap();
        assert_eq!(on.disabled_tools, start.disabled_tools);
        assert_eq!(on.legacy_reenabled_tools, vec!["a_b".to_string()]);

        let off = on.toggled("srv", "a_b", true).unwrap();
        assert_eq!(off, start, "switching it off again drops the re-enable");

        let plain = McpToolSwitches::default()
            .toggled("srv", "c", true)
            .unwrap();
        assert!(plain.legacy_reenabled_tools.is_empty());
        let back = plain.toggled("srv", "c", false).unwrap();
        assert_eq!(back, McpToolSwitches::default());
    }
}
