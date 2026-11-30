use crate::engine::command_guard::TrustedHeads;
use crate::engine::thread_events::AllowScope;
use crate::runtime::agent_driver::{CanonicalTool, LegacyCodingAgentDriver};
use crate::runtime::agent_registry::AgentRegistry;

/// INVARIANT: Universal directories no head grant may write under, only a bare
/// command grant: git metadata, whose hooks and config run on later git calls.
/// Agent-specific protected directories (such as `.claude/` or `.pi/`) are
/// contributed by each [`crate::runtime::agent_driver::CodingAgentDriver`] via
/// `protected_path_markers()`.
pub const UNIVERSAL_PROTECTED_PATH_MARKERS: &[&str] = &[".git/"];

const SESSION_PATH_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];

pub fn derive_allow_pattern_for_tool(
    tool_name: &str,
    canonical: CanonicalTool,
    allows_broad: bool,
    protected_path_markers: &[&str],
    input: &serde_json::Value,
    scope: AllowScope,
    trusted: &TrustedHeads,
) -> Option<String> {
    let persisted_tool = match canonical {
        CanonicalTool::Command { persisted_name, .. } => persisted_name,
        _ => tool_name,
    };
    match scope {
        AllowScope::Broad | AllowScope::Narrow
            if matches!(canonical, CanonicalTool::MultiFilePatch) =>
        {
            None
        }
        AllowScope::Narrow | AllowScope::Session
            if input_touches_protected_path_for_tool(canonical, input, protected_path_markers) =>
        {
            None
        }
        AllowScope::Broad if !allows_broad => None,
        AllowScope::Broad => Some(persisted_tool.to_string()),
        AllowScope::Narrow => narrow_subscope(persisted_tool, canonical, input, trusted),
        AllowScope::Session => {
            if SESSION_PATH_TOOLS.contains(&tool_name) {
                let path_key = if tool_name == "NotebookEdit" {
                    "notebook_path"
                } else {
                    "file_path"
                };
                let path = input.get(path_key).and_then(|v| v.as_str())?;
                if path.is_empty() {
                    return None;
                }
                return Some(format!("{}({})", tool_name, path));
            }
            // INVARIANT: A multi-file patch approval covers a patch outside the
            // agent's sandbox. Each approval gets its own card. A patch can
            // span several files, and a bare-name fallback would approve every
            // later out-of-sandbox patch.
            if matches!(canonical, CanonicalTool::MultiFilePatch) {
                return None;
            }
            // INVARIANT: A command whose head does not resolve gets NO session pattern.
            // The bare-name fallback below would read one click on an
            // unreadable command as a grant for every command in the thread.
            if canonical.is_command() {
                return narrow_subscope(tool_name, canonical, input, trusted);
            }
            if let Some(narrow) = narrow_subscope(tool_name, canonical, input, trusted) {
                return Some(narrow);
            }
            Some(tool_name.to_string())
        }
    }
}

pub fn derive_allow_pattern_with_registry(
    registry: &AgentRegistry,
    tool_name: &str,
    input: &serde_json::Value,
    scope: AllowScope,
    trusted: &TrustedHeads,
) -> Option<String> {
    let canonical = registry.canonicalize_tool_name(tool_name);
    let allows_broad = registry.allows_broad_grant(tool_name);
    let markers = registry.protected_path_markers();
    derive_allow_pattern_for_tool(
        tool_name,
        canonical,
        allows_broad,
        &markers,
        input,
        scope,
        trusted,
    )
}

/// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
/// ("CodingAgent enum-to-AgentRegistry migration bridge").
/// Prefer [`derive_allow_pattern_with_registry`] when an [`AgentRegistry`] is in scope.
pub fn derive_allow_pattern(
    tool_name: &str,
    input: &serde_json::Value,
    scope: AllowScope,
    trusted: &TrustedHeads,
) -> Option<String> {
    let canonical = LegacyCodingAgentDriver::legacy_canonicalize_tool_name(tool_name);
    let allows_broad = LegacyCodingAgentDriver::legacy_allows_broad_grant(tool_name);
    let markers = LegacyCodingAgentDriver::legacy_protected_path_markers();
    derive_allow_pattern_for_tool(
        tool_name,
        canonical,
        allows_broad,
        &markers,
        input,
        scope,
        trusted,
    )
}

pub fn input_touches_protected_path_for_tool(
    canonical: CanonicalTool,
    input: &serde_json::Value,
    protected_path_markers: &[&str],
) -> bool {
    if !canonical.is_command() {
        return false;
    }
    input
        .get("command")
        .and_then(|v| v.as_str())
        .is_some_and(|command| {
            crate::engine::command_guard::command_may_write_under(command, protected_path_markers)
        })
}

pub fn input_touches_protected_path_with_registry(
    registry: &AgentRegistry,
    tool_name: &str,
    input: &serde_json::Value,
) -> bool {
    let canonical = registry.canonicalize_tool_name(tool_name);
    let markers = registry.protected_path_markers();
    input_touches_protected_path_for_tool(canonical, input, &markers)
}

/// INVARIANT: Temporary migration bridge tracked in `docs/temporary-measures.md`
/// ("CodingAgent enum-to-AgentRegistry migration bridge").
/// Prefer [`input_touches_protected_path_with_registry`] when an [`AgentRegistry`] is in scope.
pub fn input_touches_protected_path(tool_name: &str, input: &serde_json::Value) -> bool {
    let canonical = LegacyCodingAgentDriver::legacy_canonicalize_tool_name(tool_name);
    let markers = LegacyCodingAgentDriver::legacy_protected_path_markers();
    input_touches_protected_path_for_tool(canonical, input, &markers)
}

fn narrow_subscope(
    tool_name: &str,
    canonical: CanonicalTool,
    input: &serde_json::Value,
    trusted: &TrustedHeads,
) -> Option<String> {
    match canonical {
        CanonicalTool::Skill => {
            let skill = input.get("skill").and_then(|v| v.as_str())?;
            let plugin = skill.split_once(':').map(|(p, _)| p).unwrap_or(skill);
            if plugin.is_empty() {
                return None;
            }
            Some(format!("{}({}:*)", tool_name, plugin))
        }
        // INVARIANT: Shell command approvals carry a `command` field and get
        // head scoping: a grant on `git push` covers `git …` but NOT a later
        // `rm -rf …`. The head comes from the command guard, not the first
        // token. Wrappers like `/bin/zsh -lc '<script>'` scope to the inner
        // command head, not the shell binary.
        CanonicalTool::Command { .. } => {
            let head = command_grant_head(input, trusted)?;
            Some(format!("{}({}:*)", tool_name, head))
        }
        _ => None,
    }
}

/// INVARIANT: The head a command grant stores, through [`command_guard::grant_head`]. A
/// trusted repo script in `trusted` is named by its worktree-relative path.
/// Read as text, as the session and persisted coverage checks read it.
///
/// [`command_guard::grant_head`]: crate::engine::command_guard::grant_head
pub fn command_grant_head(input: &serde_json::Value, trusted: &TrustedHeads) -> Option<String> {
    use crate::engine::command_guard::{grant_head, CommandSite};
    let command = input.get("command").and_then(|v| v.as_str())?;
    grant_head(command, CommandSite::TextOnly { root: None }, trusted)
}
