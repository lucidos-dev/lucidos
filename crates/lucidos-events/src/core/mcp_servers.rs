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
    pub disabled_tools: Vec<String>,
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
