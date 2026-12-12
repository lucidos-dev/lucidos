use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GrantFile {
    #[serde(rename = "agent-allowed-commands")]
    AgentCommands,
    #[serde(rename = "cc-allowed-tools")]
    CodingAgentTools,
    #[serde(rename = "mcp-allowed-tools")]
    McpTools,
    #[serde(rename = "agent-denied-commands")]
    AgentDeniedCommands,
}

impl GrantFile {
    pub const ALL: [GrantFile; 4] = [
        Self::AgentCommands,
        Self::CodingAgentTools,
        Self::McpTools,
        Self::AgentDeniedCommands,
    ];

    pub fn denies(self) -> bool {
        matches!(self, Self::AgentDeniedCommands)
    }

    pub fn file_name(self) -> &'static str {
        match self {
            Self::AgentCommands => "agent-allowed-commands",
            Self::CodingAgentTools => "cc-allowed-tools",
            Self::McpTools => "mcp-allowed-tools",
            Self::AgentDeniedCommands => "agent-denied-commands",
        }
    }

    pub fn header(self) -> &'static str {
        match self {
            Self::AgentCommands => {
                "# Lucidos Agent command allowlist: one pattern per line. Lines starting with '#' are ignored.\n\
                 # Patterns: Bash(<head>:*) e.g. Bash(git:*) · Bash (any bash) · Python (any python).\n\
                 # A chained command (&&, |, ;) auto-allows only when EVERY segment's head is covered.\n\
                 # <head> matches only a BARE command word. Bash(ls:*) covers 'ls' and 'sudo ls',\n\
                 # never './ls' or 'data/bin/ls': a path-qualified command always asks.\n"
            }
            Self::CodingAgentTools => {
                "# One pattern per line. Lines starting with '#' are ignored.\n"
            }
            Self::AgentDeniedCommands => {
                "# Standing denies: one command rule per line. Lines starting with '#' are ignored.\n\
                 # Patterns: Bash(<head>:*) e.g. Bash(curl:*) · Bash (any bash) · Python (any python).\n\
                 # A rule refuses any command that runs <head>, for every agent, before any allow.\n\
                 # It matches the command's name. It protects no file: use a private path for that.\n"
            }
            Self::McpTools => {
                "# Lucidos Agent MCP allowlist: one pattern per line. Lines starting with '#' are ignored.\n\
                 # Patterns: Mcp(<server>:<tool>) e.g. Mcp(slack:channels_list) · Mcp(<server>:*) (any tool on the server).\n\
                 # <server> is the MCP server's registry id. Delete a line to revoke that grant.\n"
            }
        }
    }

    pub fn editor_body(self, patterns: &[String]) -> String {
        let mut body = self.header().to_string();
        for pattern in patterns {
            body.push_str(pattern);
            body.push('\n');
        }
        body
    }

    pub fn path_in(self, dir: &Path) -> PathBuf {
        dir.join(self.file_name())
    }

    pub fn recognizes(self, pattern: &str) -> bool {
        match self {
            Self::AgentCommands | Self::AgentDeniedCommands => {
                pattern == "Bash"
                    || pattern == "Python"
                    || call_argument(pattern, "Bash")
                        .and_then(|arg| arg.strip_suffix(":*"))
                        // INVARIANT: This lane trusts no repo script, so a path head
                        // covers nothing.
                        .is_some_and(|head| is_bare_word(head) && !head.contains('/'))
            }
            Self::McpTools => call_argument(pattern, "Mcp")
                .and_then(|arg| arg.split_once(':'))
                .is_some_and(|(server, tool)| is_bare_word(server) && is_bare_word(tool)),
            Self::CodingAgentTools => {
                let name = pattern.split_once('(').map_or(pattern, |(name, _)| name);
                let well_formed = !pattern.contains('(') || pattern.ends_with(')');
                well_formed
                    && name.starts_with(|c: char| c.is_ascii_alphabetic())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            }
        }
    }
}

fn call_argument<'p>(pattern: &'p str, name: &str) -> Option<&'p str> {
    pattern
        .strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

fn is_bare_word(word: &str) -> bool {
    !word.is_empty()
        && !word
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | ':'))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GrantSource {
    Card,
    #[default]
    Settings,
    LegacyImport,
    FileReview,
    FileEdit,
    Revoke,
}

impl GrantSource {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Card => "card",
            Self::Settings => "settings",
            Self::LegacyImport => "legacy-import",
            Self::FileReview => "file-review",
            Self::FileEdit => "file-edit",
            Self::Revoke => "revoke",
        }
    }
}
