//! Coding-agent sign-in as a terminal suggestion (ADR 0820): shared helpers for
//! building CLI login commands for the user to run in the thread terminal.

use std::ffi::OsStr;

/// Why a sign-in suggestion is posted. The label tells the user (ADR 0823).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInReason {
    /// The agent called a tool on the server.
    ToolCall,
    /// The status report marks the server signed out. Used by backends that
    /// hide a signed-out server's tools, so no tool call can happen.
    Reported,
    /// The user asked, with `/mcp` or `/login`, or a turn failed on login.
    Requested,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SignInSuggestion {
    pub command: String,
    pub label: String,
}

/// Build an MCP OAuth login suggestion for a CLI that supports
/// `<binary> mcp login <name> --no-browser`.
pub fn mcp_login_suggestion(
    binary: &OsStr,
    name: &str,
    reason: SignInReason,
) -> Option<SignInSuggestion> {
    if !valid_server_name(name) {
        return None;
    }
    let binary = shell_quote(binary.to_str()?);
    Some(SignInSuggestion {
        command: format!("{binary} mcp login {} --no-browser", shell_quote(name)),
        label: mcp_label(name, reason),
    })
}

/// A name too long for a suggestion label leaves it out: the command still
/// names the server.
pub fn mcp_label(name: &str, reason: SignInReason) -> String {
    let (named, unnamed) = match reason {
        SignInReason::ToolCall => (
            format!("A tool call needs the {name} MCP server. Sign in to it"),
            "A tool call needs this MCP server. Sign in to it",
        ),
        SignInReason::Reported | SignInReason::Requested => (
            format!("Sign in to the {name} MCP server"),
            "Sign in to this MCP server",
        ),
    };
    if named.chars().count() <= crate::engine::terminal::suggestion::MAX_LABEL_CHARS {
        named
    } else {
        unnamed.to_string()
    }
}

/// Whether `tool` is a call on the MCP server `server`. MCP-capable CLIs name
/// an MCP tool `mcp__<server>__<tool>` and may fold every character outside
/// `[A-Za-z0-9_-]` into `_`, so both names go through that normalisation.
pub fn calls_mcp_server(tool: &str, server: &str) -> bool {
    let normalise = |name: &str| -> String {
        name.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let Some(rest) = tool.strip_prefix("mcp__") else {
        return false;
    };
    let rest = normalise(rest);
    let prefix = format!("{}__", normalise(server));
    rest.len() > prefix.len() && rest.starts_with(&prefix)
}

pub fn valid_server_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.starts_with('-') && !name.chars().any(char::is_control)
}

/// One POSIX shell word. Single quotes also read literally in fish.
pub fn shell_quote(word: &str) -> String {
    let bare = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./:=@%+,".contains(&b));
    if bare {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_login_suggestion_builds_the_no_browser_command() {
        let suggestion = mcp_login_suggestion(
            OsStr::new("/opt/bin/agent"),
            "atlassian",
            SignInReason::Requested,
        )
        .expect("mcp login");
        assert_eq!(
            suggestion.command,
            "/opt/bin/agent mcp login atlassian --no-browser"
        );
        assert_eq!(suggestion.label, "Sign in to the atlassian MCP server");
    }

    #[test]
    fn tool_call_reason_explains_why_the_suggestion_appeared() {
        let suggestion = mcp_login_suggestion(
            OsStr::new("/opt/bin/agent"),
            "atlassian",
            SignInReason::ToolCall,
        )
        .expect("mcp login");
        assert_eq!(
            suggestion.label,
            "A tool call needs the atlassian MCP server. Sign in to it"
        );
    }

    #[test]
    fn a_long_server_name_keeps_the_label_within_the_suggestion_limit() {
        let long = "a".repeat(200);
        let suggestion =
            mcp_login_suggestion(OsStr::new("/opt/bin/agent"), &long, SignInReason::ToolCall)
                .expect("mcp login");
        assert!(
            suggestion.label.chars().count()
                <= crate::engine::terminal::suggestion::MAX_LABEL_CHARS
        );
        assert!(suggestion.command.contains(&long));
    }

    #[test]
    fn a_flag_like_or_control_server_name_is_refused() {
        for bad in ["", "   ", "-x", "--help", "a\nb", "a\0b"] {
            assert_eq!(
                mcp_login_suggestion(OsStr::new("/opt/bin/agent"), bad, SignInReason::Requested),
                None,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn shell_quoting_handles_spaces_and_single_quotes() {
        let suggestion = mcp_login_suggestion(
            OsStr::new("/opt/my tools/agent"),
            "team's jira",
            SignInReason::Requested,
        )
        .expect("mcp login");
        assert_eq!(
            suggestion.command,
            r"'/opt/my tools/agent' mcp login 'team'\''s jira' --no-browser"
        );
    }

    #[test]
    fn calls_mcp_server_matches_normalised_prefixes_only() {
        assert!(calls_mcp_server("mcp__atlassian__search", "atlassian"));
        assert!(calls_mcp_server("mcp__my_jira__search", "my.jira"));
        assert!(!calls_mcp_server("mcp__atlassian__", "atlassian"));
        assert!(!calls_mcp_server(
            "mcp__atlassian_extra__search",
            "atlassian"
        ));
        assert!(!calls_mcp_server("Bash", "atlassian"));
    }
}
