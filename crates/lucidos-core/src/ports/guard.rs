//! Service ports, shared value types, and constants for `lucidos-guard` (Wave C).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::agent_sandbox::Sandbox;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::permission::tool_grants::AnsweredBy;
use crate::engine::permission::{PermissionRequest, PickedBy, Resolution};
use crate::engine::thread_events::permission::batch::{BatchItemOutcome, ClassifiedOrigin};
use crate::engine::thread_events::permission::JudgeFailureInfo;
use crate::engine::thread_events::{
    AllowScope, AnswerKind, EventChannel, EventMeta, GrantOffer, McpEnablementSource,
    MessageOrigin, ThreadEvent,
};
use crate::ports::notifications::Tap;
use crate::ports::scheduler::triggers::TriggerConfig;
use crate::ports::scheduler::{BlockedRunAllow, TriggerCommandBlocked};
use lucidos_events::core::mcp_servers::{McpEnvValue, McpServer};
use lucidos_events::llm::context_tokens::{
    agent_context_char_budget, agent_context_char_budget_for, estimate_tokens_from_chars,
    tool_definitions_chars,
};
use lucidos_events::llm::model_registry::ModelRegistry;
use lucidos_events::llm::provider::ToolDefinition;
use lucidos_events::llm::LlmProvider;

pub use crate::engine::thread_events::permission::side_effect::SideEffectCategory;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Universal directories no head grant may write under.
pub const UNIVERSAL_PROTECTED_PATH_MARKERS: &[&str] = &[".git/"];

/// Shells whose `-c` payload `unwrap_shell_command` descends into.
pub const GUARD_SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "ash"];

/// Benign prefix words skipped when finding a command head.
pub const BENIGN_PREFIX_WORDS: [&str; 8] = [
    "sudo", "env", "command", "time", "nice", "builtin", "exec", "\\",
];

/// Most shell `-c` layers the grant lane reads through.
pub const MAX_SHELL_LAYERS: usize = 4;

/// Shell built-ins that run their arguments as code.
pub const CODE_RUNNING_BUILTINS: [&str; 3] = ["eval", "source", "."];

/// Exec wrappers whose first non-flag argument is the wrapped command.
pub static EXEC_WRAPPER_HEADS: &[&str] = &[
    "arch",
    "nohup",
    "setsid",
    "caffeinate",
    "ionice",
    "stdbuf",
    "unbuffer",
    "eatmydata",
    "doas",
    "pkexec",
    "fakeroot",
    "unshare",
    "nsenter",
    "proot",
    "systemd-run",
    "strace",
    "ltrace",
    "dtruss",
    "watch",
    "parallel",
    "xargs",
    "busybox",
    "toybox",
    "gstdbuf",
    "gnice",
    "gxargs",
    "gionice",
];

/// Exec wrappers whose first operand is not the command.
pub static EXEC_WRAPPER_HEADS_WITH_OPERAND: &[&str] = &[
    "timeout", "gtimeout", "chroot", "setarch", "taskset", "chrt", "su", "runuser", "script",
    "flock",
];

/// Heads that run their arguments as a command, so a name grant covers anything.
pub static GRANTS_NOTHING_HEADS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    GUARD_SHELLS
        .iter()
        .chain(EXEC_WRAPPER_HEADS)
        .chain(EXEC_WRAPPER_HEADS_WITH_OPERAND)
        .chain(&BENIGN_PREFIX_WORDS)
        .chain(&CODE_RUNNING_BUILTINS)
        .copied()
        .collect()
});

pub const SECRET_READ_STEER: &str = "No grant covers Lucidos's private files, and the agent sandbox blocks them when it is on. For this workspace's engine log, use `lucidos diagnostic-log query`. Do not retry with another spelling.";

/// Check whether `name` is a POSIX environment variable name (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn is_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLane {
    Safe,
    Catastrophic,
    ReversibleDanger,
    IrreversibleDanger,
}

#[derive(Debug, Clone, Copy)]
pub enum CommandSite<'a> {
    TextOnly {
        root: Option<&'a Path>,
    },
    Workspace(&'a Path),
    BashTool {
        root: &'a Path,
        directory_resolution: lucidos_events::core::shell::BashDirectoryResolution,
    },
}

impl<'a> CommandSite<'a> {
    pub fn root(self) -> Option<&'a Path> {
        match self {
            Self::TextOnly { root } => root,
            Self::Workspace(root) | Self::BashTool { root, .. } => Some(root),
        }
    }
}

/// A [`CommandSite`] that owns its root, for a check kept past the call.
#[derive(Debug, Clone)]
pub enum OwnedCommandSite {
    TextOnly {
        root: Option<std::path::PathBuf>,
    },
    Workspace(std::path::PathBuf),
    BashTool {
        root: std::path::PathBuf,
        directory_resolution: lucidos_events::core::shell::BashDirectoryResolution,
    },
}

impl OwnedCommandSite {
    pub fn of(site: CommandSite<'_>) -> Self {
        match site {
            CommandSite::TextOnly { root } => Self::TextOnly {
                root: root.map(Path::to_path_buf),
            },
            CommandSite::Workspace(root) => Self::Workspace(root.to_path_buf()),
            CommandSite::BashTool {
                root,
                directory_resolution,
            } => Self::BashTool {
                root: root.to_path_buf(),
                directory_resolution,
            },
        }
    }

    pub fn site(&self) -> CommandSite<'_> {
        match self {
            Self::TextOnly { root } => CommandSite::TextOnly {
                root: root.as_deref(),
            },
            Self::Workspace(root) => CommandSite::Workspace(root),
            Self::BashTool {
                root,
                directory_resolution,
            } => CommandSite::BashTool {
                root,
                directory_resolution: *directory_resolution,
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedHeads(BTreeMap<String, String>);

impl TrustedHeads {
    pub const NONE: TrustedHeads = TrustedHeads(BTreeMap::new());

    pub fn new(heads: impl IntoIterator<Item = (String, String)>) -> Self {
        Self(heads.into_iter().collect())
    }

    pub fn contains(&self, head: &str) -> bool {
        self.0.contains_key(head)
    }

    pub fn get(&self, head: &str) -> Option<&String> {
        self.0.get(head)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ScriptSource {
    pub path: String,
    pub source: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeInput {
    pub tool_name: String,
    pub command: String,
    pub out_of_workspace: bool,
    pub fast_path_refused: bool,
    pub script_sources: Vec<ScriptSource>,
}

impl JudgeInput {
    pub fn cache_key(&self) -> String {
        format!(
            "{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
            self.tool_name,
            self.command,
            self.out_of_workspace,
            self.fast_path_refused,
            serde_json::to_string(&self.script_sources).expect("script evidence serializes")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaticVerdict {
    Settled(RiskLane),
    SettledIrreversible(SideEffectCategory),
    NeedsJudge(JudgeInput),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgedClassification {
    pub lane: RiskLane,
    pub summary: Option<String>,
    pub category: Option<SideEffectCategory>,
    pub judge_reason: Option<String>,
    pub judge_failure: Option<JudgeFailureInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCheckpoint {
    pub checkpoint_id: String,
    pub command: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    Proceed,
    ProceedCheckpointed(PendingCheckpoint),
    Refuse(String),
    FailTrigger(Box<TriggerCommandBlocked>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Catastrophe {
    Proven(&'static str),
    Unproven(&'static str),
}

impl Catastrophe {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Proven(reason) | Self::Unproven(reason) => reason,
        }
    }
}

pub struct CommandGuardCtx<'a> {
    pub enabled: bool,
    pub judge_enabled: bool,
    pub judge_cache: &'a mut HashMap<String, JudgedClassification>,
    pub bash_directory_resolution: Option<lucidos_events::core::shell::BashDirectoryResolution>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandCheckpointOrigin {
    pub thread_id: Uuid,
    pub request_event_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    Shell,
    Python,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalTool {
    Command {
        persisted_name: &'static str,
        auto_allow_safe_without_opt_in: bool,
    },
    FileWrite,
    MultiFilePatch,
    FileRead,
    Skill,
    Other,
}

impl CanonicalTool {
    pub const fn is_command(self) -> bool {
        matches!(self, Self::Command { .. })
    }
}

pub const FILE_TOOL_NO_BROAD: &[&str] = &["Edit", "ExitPlanMode", "NotebookEdit", "Write"];

pub fn canonicalize_standard_file_tool(raw_tool: &str) -> CanonicalTool {
    match raw_tool {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => CanonicalTool::FileWrite,
        "Read" | "Grep" | "Glob" => CanonicalTool::FileRead,
        "Skill" => CanonicalTool::Skill,
        _ => CanonicalTool::Other,
    }
}

/// Narrow read-only view of registered coding-agent tool policies.
pub trait GuardToolRegistry: Send + Sync {
    fn canonicalize_tool_name(&self, raw_tool: &str) -> CanonicalTool;
    fn allows_broad_grant(&self, tool_name: &str) -> bool;
    fn protected_path_markers(&self) -> Vec<&'static str>;
}

pub const DENIAL_REASON: &str = "User denied";

pub const RESTART_INTERRUPT_REASON: &str =
    "Interrupted by an engine restart — not a user decision. Re-attempt the action; \
     the restart did not reject your approach.";

pub const RESTART_CLOSED_REASON: &str = "Interrupted by an engine restart before anyone answered";

pub const SUPERSEDED_REASON: &str = "Superseded by a new message";

pub const CANCELED_REASON: &str = "Canceled by user";

pub const SESSION_ENDED_REASON: &str =
    "Coding agent session ended before answering — request expired";

pub const SESSION_ALLOW_REASON: &str = "Allowed for this thread";

pub const PERSISTED_ALLOW_REASON: &str = "Allowed by this workspace's coding-agent allowlist";

/// A waiting card that another card's standing grant covers.
pub const COVERED_ALLOW_REASON: &str = "Allowed by an Always allow on another card";

/// A waiting card the judge cleared after the owner changed it.
pub fn judge_cleared_reason(judge: &str) -> String {
    format!("Checked by {judge}")
}

pub const WORKTREE_WRITE_ALLOW_REASON: &str =
    "Auto-allowed: file write inside this session's own worktree";

pub const COMMAND_GUARD_ALLOW_REASON: &str = "Auto-allowed: the command guard allowed this command";

pub const MCP_SETUP_SUMMARY: &str = "Sets up an MCP server that runs this command now and each \
                                 time the server starts.";

pub const MCP_START_SUMMARY: &str = "Starts an MCP server whose command nobody has approved \
                                 yet. It runs this command now and each time the server starts. \
                                 `<stored value>` stands for a value kept sealed.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionAnswer {
    Allowed,
    Denied,
    Refused(String),
    Withdrawn(&'static str),
}

impl PermissionAnswer {
    pub fn from_decision(allowed: bool) -> Self {
        if allowed {
            Self::Allowed
        } else {
            Self::Denied
        }
    }
}

pub type DedupKey = (Uuid, String, String);

/// A waiting card's own grant check, captured when it parked. A standing grant
/// on another card runs it again over the card's current grant lines.
pub type GrantRecheck = Arc<
    dyn Fn(&crate::engine::permission::tool_grants::GrantedLines, &dyn GuardToolRegistry) -> bool
        + Send
        + Sync,
>;

/// A waiting card's own judge call, captured when the judge failed on it. A judge
/// change runs it again. It yields the judge that cleared the command, or None
/// when the card stays with the owner.
pub type JudgeRecheck = Arc<
    dyn for<'a> Fn(
            &'a dyn GuardHost,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>,
        > + Send
        + Sync,
>;

pub struct PermissionEntry {
    pub thread_id: Uuid,
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    pub grant_offer: GrantOffer,
    /// None for a card no grant can cover.
    pub recheck: Option<GrantRecheck>,
    pub tx: tokio::sync::broadcast::Sender<PermissionAnswer>,
}

#[derive(Default)]
pub struct PermissionState {
    pub by_dedup_key: HashMap<DedupKey, PermissionEntry>,
    pub by_request_id: HashMap<String, DedupKey>,
    judge_rechecks: HashMap<String, JudgeRecheck>,
}

impl PermissionState {
    pub fn take(&mut self, request_id: &str) -> Option<PermissionEntry> {
        self.judge_rechecks.remove(request_id);
        let key = self.by_request_id.remove(request_id)?;
        self.by_dedup_key.remove(&key)
    }

    /// Keep the judge call of a card the judge failed on, for a judge change.
    pub fn set_judge_recheck(&mut self, request_id: &str, recheck: JudgeRecheck) {
        if self.by_request_id.contains_key(request_id) {
            self.judge_rechecks.insert(request_id.to_string(), recheck);
        }
    }

    /// Each waiting card a new judge may answer: its request id, thread and call.
    pub fn judge_rechecks(&self) -> Vec<(String, Uuid, JudgeRecheck)> {
        self.judge_rechecks
            .iter()
            .filter_map(|(request_id, recheck)| {
                let thread_id = self.thread_of(request_id)?;
                Some((request_id.clone(), thread_id, recheck.clone()))
            })
            .collect()
    }

    pub fn thread_of(&self, request_id: &str) -> Option<Uuid> {
        let key = self.by_request_id.get(request_id)?;
        self.by_dedup_key.get(key).map(|entry| entry.thread_id)
    }

    /// The tool name and input a waiting card asks about.
    pub fn tool_call(&self, request_id: &str) -> Option<(String, Value)> {
        let entry = self.by_dedup_key.get(self.by_request_id.get(request_id)?)?;
        Some((entry.tool_name.clone(), entry.input.clone()))
    }

    /// Each waiting card a grant can cover: its request id, thread and check.
    pub fn rechecks(&self) -> Vec<(String, Uuid, GrantRecheck)> {
        self.by_dedup_key
            .values()
            .filter_map(|entry| {
                let recheck = entry.recheck.clone()?;
                Some((entry.request_id.clone(), entry.thread_id, recheck))
            })
            .collect()
    }

    pub fn register_or_attach(
        &mut self,
        dedup_key: DedupKey,
        thread_id: Uuid,
        tool_name: String,
        input: Value,
        grant_offer: GrantOffer,
        recheck: Option<GrantRecheck>,
    ) -> (
        String,
        tokio::sync::broadcast::Receiver<PermissionAnswer>,
        bool,
    ) {
        self.gc_dead_entries();
        if let Some(entry) = self.by_dedup_key.get(&dedup_key) {
            return (entry.request_id.clone(), entry.tx.subscribe(), false);
        }
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        self.by_dedup_key.insert(
            dedup_key.clone(),
            PermissionEntry {
                thread_id,
                request_id: request_id.clone(),
                tool_name,
                input,
                grant_offer,
                recheck,
                tx,
            },
        );
        self.by_request_id.insert(request_id.clone(), dedup_key);
        (request_id, rx, true)
    }

    pub fn gc_dead_entries(&mut self) {
        let dead: Vec<DedupKey> = self
            .by_dedup_key
            .iter()
            .filter(|(_, entry)| entry.tx.receiver_count() == 0)
            .map(|(k, _)| k.clone())
            .collect();
        for key in dead {
            if let Some(entry) = self.by_dedup_key.remove(&key) {
                self.by_request_id.remove(&entry.request_id);
                self.judge_rechecks.remove(&entry.request_id);
            }
        }
    }
}

pub struct PermissionPromptOutcome {
    pub allowed: bool,
    pub reason: Option<String>,
}

pub struct CodingAgentPermissionInput {
    pub thread_id: Uuid,
    pub tool_use_id: String,
    pub tool_name: String,
    pub input: Value,
}

#[derive(Debug, PartialEq, Eq)]
pub enum McpAsk {
    Proceed,
    Refuse(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum McpGate {
    Proceed,
    Ask,
    Refuse,
}

pub fn mcp_gate(
    auto_approve_flag: bool,
    channel: Option<EventChannel>,
    listed_by_trigger: bool,
) -> McpGate {
    match (auto_approve_flag, channel) {
        (true, _) => McpGate::Proceed,
        (false, Some(EventChannel::Trigger)) if listed_by_trigger => McpGate::Proceed,
        (false, Some(EventChannel::Trigger)) => McpGate::Refuse,
        (false, _) => McpGate::Ask,
    }
}

pub fn unlisted_trigger_refusal(tool: &str, server_id: &str) -> String {
    format!(
        "Error: The MCP tool '{tool}' was NOT run. This trigger does not list MCP server \
         '{server_id}' in its mcp_servers, so its fires may not call that server unattended. \
         Do not call '{server_id}' again in this fire. The user has been notified, and can \
         add the server to the trigger's mcp_servers."
    )
}

pub const CALLABLE_NOW: &str = "Its tools are callable right now, in this same turn: \
     use them instead of asking the user to send another message.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpToolsSource {
    Live,
    Cache,
    NeverObserved,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct McpToolStatus {
    pub name: String,
    pub wire_name: Option<String>,
    pub description: Option<String>,
    pub disabled: bool,
    pub chars: usize,
    pub tokens: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct McpServerStatus {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub auto_approve: bool,
    pub dispatchable: bool,
    pub launch_line: Option<String>,
    pub launch_approved: bool,
    pub tools_source: McpToolsSource,
    pub tools_observed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub tools: Vec<McpToolStatus>,
    pub chars: usize,
    pub tokens: usize,
    pub disabled_chars: usize,
    pub disabled_tokens: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct McpCostTotals {
    pub servers: usize,
    pub running_servers: usize,
    pub tools: usize,
    pub chars: usize,
    pub tokens: usize,
    pub stopped_tools: usize,
    pub stopped_chars: usize,
    pub stopped_tokens: usize,
    pub disabled_tools: usize,
    pub disabled_chars: usize,
    pub disabled_tokens: usize,
}

impl McpCostTotals {
    pub fn of(servers: &[McpServerStatus]) -> Self {
        let mut totals = Self {
            servers: servers.len(),
            ..Self::default()
        };
        for server in servers {
            if !server.running && !server.dispatchable {
                continue;
            }
            let enabled_count = server
                .tools
                .iter()
                .filter(|t| !t.disabled && t.wire_name.is_some())
                .count();
            if server.running {
                totals.running_servers += 1;
                totals.tools += enabled_count;
                totals.chars += server.chars;
            } else {
                totals.stopped_tools += enabled_count;
                totals.stopped_chars += server.chars;
            }
            totals.disabled_tools += server.tools.iter().filter(|t| t.disabled).count();
            totals.disabled_chars += server.disabled_chars;
        }
        totals.tokens = estimate_tokens_from_chars(totals.chars);
        totals.stopped_tokens = estimate_tokens_from_chars(totals.stopped_chars);
        totals.disabled_tokens = estimate_tokens_from_chars(totals.disabled_chars);
        totals
    }
}

pub struct McpToolSurface {
    pub tools: Vec<ToolDefinition>,
    pub generation: u64,
    pub dropped: Vec<McpDroppedTools>,
    pub servers: BTreeSet<String>,
}

impl McpToolSurface {
    pub fn dropped_notice(&self) -> Option<String> {
        dropped_notice(&self.dropped)
    }
}

/// One content block of an MCP `tools/call` result, in the server's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpContentPart {
    Text(String),
    /// Base64 `data` exactly as the server sent it, not yet fitted for a model.
    Image {
        mime_type: String,
        data: String,
    },
    /// A block Lucidos does not pass on, as the placeholder the model reads.
    Other(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpToolOutput {
    pub parts: Vec<McpContentPart>,
}

impl McpToolOutput {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            parts: vec![McpContentPart::Text(text.into())],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct McpDroppedTools {
    pub server_id: String,
    pub tools: Vec<String>,
}

const DROPPED_NAMES_SHOWN: usize = 10;

pub fn describe_dropped_mcp_tools(dropped: &[McpDroppedTools]) -> String {
    dropped
        .iter()
        .map(|d| {
            let shown: Vec<&str> = d
                .tools
                .iter()
                .take(DROPPED_NAMES_SHOWN)
                .map(String::as_str)
                .collect();
            let more = d.tools.len().saturating_sub(DROPPED_NAMES_SHOWN);
            let tail = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            format!(
                "server '{}' ({}: {}{})",
                d.server_id,
                d.tools.len(),
                shown.join(", "),
                tail
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn dropped_notice(dropped: &[McpDroppedTools]) -> Option<String> {
    (!dropped.is_empty()).then(|| {
        format!(
            "[MCP TOOLS NOT SENT] The servers enabled in this thread offer more tools \
             than fit their share of this model's context, so these were left out: {}. \
             Tell the user, and suggest switching tools off in Settings or disabling a \
             server in this thread.",
            describe_dropped_mcp_tools(dropped)
        )
    })
}

pub const MCP_BUDGET_DIVISOR: usize = 4;
const MCP_WARNING_PERCENT: usize = 80;

pub fn mcp_tool_char_ceiling(context_window: usize) -> usize {
    agent_context_char_budget(context_window) / MCP_BUDGET_DIVISOR
}

pub fn mcp_tool_char_ceiling_for(model: &str, context_window: usize) -> usize {
    agent_context_char_budget_for(model, context_window) / MCP_BUDGET_DIVISOR
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct McpBudget {
    pub request_chars: usize,
    pub mcp_ceiling_chars: usize,
    pub sent_tools: usize,
    pub sent_chars: usize,
    pub sent_tokens: usize,
    pub dropped: Vec<McpDroppedTools>,
    pub warning: Option<String>,
}

impl McpBudget {
    pub fn new(
        model: &str,
        context_window: usize,
        sent: &[ToolDefinition],
        dropped: Vec<McpDroppedTools>,
    ) -> Self {
        let sent_chars = tool_definitions_chars(sent);
        let mcp_ceiling_chars = mcp_tool_char_ceiling_for(model, context_window);
        let left_out: usize = dropped.iter().map(|d| d.tools.len()).sum();
        let warning = if left_out > 0 {
            Some(format!(
                "A thread that enables every server leaves {left_out} {} out, because \
                 together they offer more than the MCP share of the context: {}. Switch \
                 tools off, or enable fewer servers in one thread.",
                if left_out == 1 { "tool" } else { "tools" },
                describe_dropped_mcp_tools(&dropped)
            ))
        } else if sent_chars.saturating_mul(100)
            >= mcp_ceiling_chars.saturating_mul(MCP_WARNING_PERCENT)
            && sent_chars > 0
        {
            Some(format!(
                "With every server enabled in one thread, MCP tools fill {}% of their \
                 share of the context. Past it, tools are left out of that thread's \
                 requests.",
                sent_chars.saturating_mul(100) / mcp_ceiling_chars.max(1)
            ))
        } else {
            None
        };
        Self {
            request_chars: agent_context_char_budget_for(model, context_window),
            mcp_ceiling_chars,
            sent_tools: sent.len(),
            sent_chars,
            sent_tokens: estimate_tokens_from_chars(sent_chars),
            dropped,
            warning,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpStartOutcome {
    AlreadyRunning { tool_count: usize },
    Started { tool_count: usize },
}

impl McpStartOutcome {
    pub fn tool_count(self) -> usize {
        match self {
            Self::AlreadyRunning { tool_count } | Self::Started { tool_count } => tool_count,
        }
    }

    pub fn describe(self, id: &str) -> String {
        let state = match self {
            Self::AlreadyRunning { tool_count } => {
                format!("is already running with {tool_count} tools")
            }
            Self::Started { tool_count } => {
                format!("started with {tool_count} tools available")
            }
        };
        format!("MCP server '{id}' {state}, and it is enabled in this thread. {CALLABLE_NOW}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpStartFailure {
    pub server_id: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpStopOutcome {
    Stopped { name: String },
    WasNotRunning,
}

pub fn parse_mcp_tool_name(name: &str) -> Option<(String, String)> {
    lucidos_events::llm::tool_names::parse_mcp_tool_name(name)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BatchItemRequest {
    CardAnswer {
        thread_id: Uuid,
        #[serde(default)]
        tool_use_id: Option<String>,
        option: String,
    },
    TriggerGrant {
        trigger: String,
        #[serde(default)]
        side_effects: Vec<String>,
        #[serde(default)]
        coding_agents: bool,
    },
    WorkspaceClassification {
        workspaces: Vec<String>,
        origin: ClassifiedOrigin,
        evidence: String,
    },
    WorkspaceDeletion {
        workspaces: Vec<String>,
    },
}

#[derive(Debug)]
pub enum BatchError {
    Refused(String),
    Unreadable(String),
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(why) | Self::Unreadable(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for BatchError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardAnswerResult {
    Resumed,
    Conflict(String),
}

#[derive(Debug)]
pub struct WorkspaceClassifyStop {
    pub moved: usize,
    pub reason: String,
}

/// Trait-erased interface to `McpManager` for `lucidos-engine` and `lucidos-api`.
#[async_trait::async_trait]
pub trait McpManagerHandle: Send + Sync {
    fn tool_surface_generation(&self) -> u64;

    async fn setup_server(
        &self,
        thread_id: Uuid,
        id: &str,
        name: &str,
        command: &str,
        args: &[String],
        env: &HashMap<String, McpEnvValue>,
    ) -> Result<String, BoxError>;

    async fn enable_for_thread(
        &self,
        thread_id: Uuid,
        id: &str,
        by: McpEnablementSource,
        meta: EventMeta,
    ) -> Result<McpStartOutcome, BoxError>;

    async fn disable_for_thread(
        &self,
        thread_id: Uuid,
        id: &str,
        by: McpEnablementSource,
        meta: EventMeta,
    ) -> Result<bool, BoxError>;

    async fn enable_listed(&self, thread_id: Uuid, server_ids: &[String]) -> Vec<McpStartFailure>;

    async fn start_enabled_servers(&self, thread_id: Uuid) -> Vec<McpStartFailure>;

    async fn stop_everywhere(
        &self,
        id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<McpStopOutcome>, BoxError>;

    async fn start_server(&self, id: &str) -> Result<McpStartOutcome, BoxError>;

    async fn start_loaded(&self, server: &McpServer) -> Result<McpStartOutcome, BoxError>;

    fn launch_fingerprint(&self, server: &McpServer) -> Result<String, BoxError>;

    async fn approve_launch(
        &self,
        server: &McpServer,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError>;

    async fn is_launch_approved(&self, server: &McpServer) -> Result<bool, sqlx::Error>;

    async fn stop_server(&self, id: &str) -> Result<McpStopOutcome, BoxError>;

    async fn remove_server(&self, id: &str, actor: Option<MessageOrigin>)
        -> Result<bool, BoxError>;

    async fn set_tool_disabled(
        &self,
        id: &str,
        wire_name: &str,
        disabled: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<Vec<String>>, BoxError>;

    async fn list_servers(&self) -> Result<Vec<McpServerStatus>, BoxError>;

    async fn set_auto_approve(
        &self,
        id: &str,
        auto_approve: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<String, BoxError>;

    async fn not_enabled_refusal(
        &self,
        thread_id: Uuid,
        server_id: &str,
        wire_name: &str,
    ) -> Option<String>;

    async fn call_tool(
        &self,
        thread_id: Uuid,
        server_id: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<(McpToolOutput, String, bool), BoxError>;

    async fn tool_surface(&self, thread_id: Uuid, char_ceiling: usize) -> McpToolSurface;

    async fn budget(&self, model: &str, context_window: usize) -> Result<McpBudget, BoxError>;

    async fn server_lines(
        &self,
        enabled: &BTreeSet<String>,
        failures: &[McpStartFailure],
        trigger_listing: Option<&[String]>,
    ) -> Vec<String>;

    async fn enabled_servers(&self, thread_id: Uuid) -> BTreeSet<String>;

    async fn inherit_enabled(&self, parent: Uuid, child: Uuid);
}

/// No-op fallback used by `LucidosEngine` when `lucidos-guard` is not registered.
#[derive(Debug, Default)]
pub struct NoopMcpManager;

#[async_trait::async_trait]
impl McpManagerHandle for NoopMcpManager {
    fn tool_surface_generation(&self) -> u64 {
        0
    }

    async fn setup_server(
        &self,
        _thread_id: Uuid,
        _id: &str,
        _name: &str,
        _command: &str,
        _args: &[String],
        _env: &HashMap<String, McpEnvValue>,
    ) -> Result<String, BoxError> {
        Err("MCP manager is not registered".into())
    }

    async fn enable_for_thread(
        &self,
        _thread_id: Uuid,
        _id: &str,
        _by: McpEnablementSource,
        _meta: EventMeta,
    ) -> Result<McpStartOutcome, BoxError> {
        Err("MCP manager is not registered".into())
    }

    async fn disable_for_thread(
        &self,
        _thread_id: Uuid,
        _id: &str,
        _by: McpEnablementSource,
        _meta: EventMeta,
    ) -> Result<bool, BoxError> {
        Ok(false)
    }

    async fn enable_listed(
        &self,
        _thread_id: Uuid,
        _server_ids: &[String],
    ) -> Vec<McpStartFailure> {
        Vec::new()
    }

    async fn start_enabled_servers(&self, _thread_id: Uuid) -> Vec<McpStartFailure> {
        Vec::new()
    }

    async fn stop_everywhere(
        &self,
        _id: &str,
        _actor: Option<MessageOrigin>,
    ) -> Result<Option<McpStopOutcome>, BoxError> {
        Ok(None)
    }

    async fn start_server(&self, _id: &str) -> Result<McpStartOutcome, BoxError> {
        Err("MCP manager is not registered".into())
    }

    async fn start_loaded(&self, _server: &McpServer) -> Result<McpStartOutcome, BoxError> {
        Err("MCP manager is not registered".into())
    }

    fn launch_fingerprint(&self, _server: &McpServer) -> Result<String, BoxError> {
        Err("MCP manager is not registered".into())
    }

    async fn approve_launch(
        &self,
        _server: &McpServer,
        _actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        Err("MCP manager is not registered".into())
    }

    async fn is_launch_approved(&self, _server: &McpServer) -> Result<bool, sqlx::Error> {
        Ok(false)
    }

    async fn stop_server(&self, _id: &str) -> Result<McpStopOutcome, BoxError> {
        Ok(McpStopOutcome::WasNotRunning)
    }

    async fn remove_server(
        &self,
        _id: &str,
        _actor: Option<MessageOrigin>,
    ) -> Result<bool, BoxError> {
        Ok(false)
    }

    async fn set_tool_disabled(
        &self,
        _id: &str,
        _wire_name: &str,
        _disabled: bool,
        _actor: Option<MessageOrigin>,
    ) -> Result<Option<Vec<String>>, BoxError> {
        Ok(None)
    }

    async fn list_servers(&self) -> Result<Vec<McpServerStatus>, BoxError> {
        Ok(Vec::new())
    }

    async fn set_auto_approve(
        &self,
        _id: &str,
        _auto_approve: bool,
        _actor: Option<MessageOrigin>,
    ) -> Result<String, BoxError> {
        Err("MCP manager is not registered".into())
    }

    async fn not_enabled_refusal(
        &self,
        _thread_id: Uuid,
        _server_id: &str,
        _wire_name: &str,
    ) -> Option<String> {
        None
    }

    async fn call_tool(
        &self,
        _thread_id: Uuid,
        _server_id: &str,
        _tool_name: &str,
        _arguments: Value,
    ) -> Result<(McpToolOutput, String, bool), BoxError> {
        Err("MCP manager is not registered".into())
    }

    async fn tool_surface(&self, _thread_id: Uuid, _char_ceiling: usize) -> McpToolSurface {
        McpToolSurface {
            tools: Vec::new(),
            generation: 0,
            dropped: Vec::new(),
            servers: BTreeSet::new(),
        }
    }

    async fn budget(&self, model: &str, context_window: usize) -> Result<McpBudget, BoxError> {
        Ok(McpBudget::new(model, context_window, &[], Vec::new()))
    }

    async fn server_lines(
        &self,
        _enabled: &BTreeSet<String>,
        _failures: &[McpStartFailure],
        _trigger_listing: Option<&[String]>,
    ) -> Vec<String> {
        Vec::new()
    }

    async fn enabled_servers(&self, _thread_id: Uuid) -> BTreeSet<String> {
        BTreeSet::new()
    }

    async fn inherit_enabled(&self, _parent: Uuid, _child: Uuid) {}
}

/// Host capabilities supplied by `lucidos-engine-bin` to `lucidos-guard`.
#[async_trait::async_trait]
pub trait GuardHost: Send + Sync {
    fn pool(&self) -> &PgPool;
    fn event_bus(&self) -> &EventBus;
    fn model_registry(&self) -> &ModelRegistry;
    fn workspace_path(&self) -> &Path;
    fn current_provider(&self) -> Arc<dyn LlmProvider>;
    fn tool_registry(&self) -> &dyn GuardToolRegistry;
    fn pending_agent_permission(&self) -> &Arc<Mutex<PermissionState>>;
    fn pending_command_permission(&self) -> &Arc<Mutex<PermissionState>>;
    fn pending_mcp_permission(&self) -> &Arc<Mutex<PermissionState>>;
    fn trigger_configs(&self) -> &Arc<std::sync::RwLock<HashMap<String, TriggerConfig>>>;
    fn trigger_write_lock(&self) -> &tokio::sync::Mutex<()>;

    async fn session_execution_sandbox(&self, thread_id: Uuid) -> Option<Sandbox>;

    fn spawn_held_message_release(&self, thread_id: Uuid);

    async fn answer_pending_question_picked_by(
        &self,
        thread_id: Uuid,
        tool_use_id: String,
        answer: AnswerKind,
        actor: Option<MessageOrigin>,
        compose: Option<String>,
        picked_by: PickedBy,
    ) -> GuardAnswerResult;

    async fn create_notification(
        &self,
        title: &str,
        message: &str,
        thread_id: Option<Uuid>,
        tap: Option<Tap>,
    ) -> Result<(), String>;

    async fn allow_blocked_run(
        &self,
        allow: BlockedRunAllow<'_>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;

    async fn fail_parked_run(&self, run_thread_id: Uuid, reason: &str);

    async fn unclassified_workspace_drift(
        &self,
        workspaces: &[String],
    ) -> Result<Option<String>, String>;

    async fn classify_workspaces(
        &self,
        workspaces: &[String],
        origin: ClassifiedOrigin,
    ) -> Result<(), WorkspaceClassifyStop>;

    async fn delete_workspaces(&self, workspaces: &[String], raiser: Uuid) -> BatchItemOutcome;
}

/// Root-registered guard, permission, and MCP service implemented by `lucidos-guard`.
#[async_trait::async_trait]
pub trait GuardService: Send + Sync {
    fn mcp_manager(&self) -> Arc<dyn McpManagerHandle>;

    #[allow(clippy::too_many_arguments)]
    async fn command_guard_decision(
        &self,
        ctx: &mut CommandGuardCtx<'_>,
        tool_name: &str,
        input: &Value,
        thread_id: Uuid,
        tool_use_id: &str,
        meta: &EventMeta,
        cancel_token: &CancellationToken,
        sandbox: Option<&Sandbox>,
    ) -> GuardDecision;

    async fn finalize_command_checkpoint(
        &self,
        pending: PendingCheckpoint,
        thread_id: Uuid,
        meta: &EventMeta,
    );

    async fn undo_command_checkpoint(
        &self,
        checkpoint_id: &str,
        origin: CommandCheckpointOrigin,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;

    async fn command_checkpoint_origin(
        &self,
        checkpoint_id: &str,
    ) -> Result<Option<CommandCheckpointOrigin>, String>;

    #[allow(clippy::too_many_arguments)]
    async fn resolve_command_permission(
        &self,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        always_deny: bool,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> Result<bool, String>;

    async fn resolve_pending_command_permissions_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    );

    #[allow(clippy::too_many_arguments)]
    async fn ask_mcp_permission(
        &self,
        server_id: &str,
        server_name: &str,
        tool: &str,
        namespaced_tool: &str,
        args: &Value,
        arguments_summary: &str,
        thread_id: Uuid,
        tool_use_id: &str,
        meta: &EventMeta,
        cancel_token: &CancellationToken,
    ) -> McpAsk;

    async fn resolve_mcp_permission(
        &self,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> bool;

    async fn resolve_pending_mcp_permissions_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    );

    async fn trigger_of_thread(&self, thread_id: Uuid) -> Option<TriggerConfig>;

    /// Ask the judge again about each parked trigger command whose next attempt is due.
    async fn recheck_parked_commands(&self);

    /// Ask the new judge about every waiting gate it may answer.
    async fn recheck_after_judge_change(&self);

    async fn notify_unlisted_trigger_mcp_call(
        &self,
        thread_id: Uuid,
        trigger: Option<&TriggerConfig>,
        server_name: &str,
    );

    async fn prompt_coding_agent_permission(
        &self,
        worktree_path: Option<&Path>,
        request: CodingAgentPermissionInput,
    ) -> PermissionPromptOutcome;

    #[allow(clippy::too_many_arguments)]
    async fn resolve_coding_agent_permission(
        &self,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        always_deny: bool,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> Result<bool, String>;

    async fn resolve_pending_permissions_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    );

    async fn resolve_pending_permissions_as_session_ended(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    );

    #[allow(clippy::too_many_arguments)]
    async fn emit_coding_agent_permission_resolved(
        &self,
        thread_id: Uuid,
        request_id: String,
        allowed: bool,
        reason: Option<String>,
        persist_scope: Option<AllowScope>,
        standing_deny: Option<String>,
        meta: EventMeta,
        log_context: &str,
    );

    async fn open_question_refusal(&self, thread_id: Uuid) -> Option<&'static str>;

    async fn has_pending_permission_card(&self, thread_id: Uuid) -> Result<bool, sqlx::Error>;

    async fn raise_batch(
        &self,
        raiser: Uuid,
        requests: &[BatchItemRequest],
    ) -> Result<String, BatchError>;

    fn run_batch(
        &self,
        raiser: Uuid,
        request: PermissionRequest,
        resolution: Resolution,
        actor: Option<MessageOrigin>,
    ) -> futures::future::BoxFuture<'static, ()>;

    async fn standing_deny_refusal_for(&self, kind: CommandKind, command: &str) -> Option<String>;

    async fn standing_deny_record(
        &self,
        thread_id: Uuid,
        pattern: String,
        by: AnsweredBy,
    ) -> Result<(), BoxError>;

    fn review_side_effect_refusal(&self, command: &str) -> Option<&'static str>;

    fn catastrophic_reason_for_command_at(
        &self,
        command: &str,
        cwd: Option<&Path>,
    ) -> Option<Catastrophe>;

    /// INVARIANT: A check that cannot run counts as a secret read.
    async fn command_reads_secret(&self, command: &str) -> bool;

    /// INVARIANT: A check that cannot run counts as a secret read.
    async fn tool_reads_secret(
        &self,
        sandbox: Option<&Sandbox>,
        workspace: &Path,
        tool_name: &str,
        args: &Value,
    ) -> bool;

    fn static_classify(
        &self,
        tool_name: &str,
        args: &Value,
        site: CommandSite<'_>,
    ) -> StaticVerdict;

    fn grants_nothing_by_name(&self, head: &str) -> bool;

    fn command_text<'a>(&self, tool_name: &str, args: &'a Value) -> Option<&'a str>;

    fn extract_unsettled_trigger_program_pattern(
        &self,
        tool: &str,
        args: &Value,
        workspace_path: &Path,
    ) -> Option<String>;
}

// ---------------------------------------------------------------------------
// Pure DB / EventBus / PermissionState helpers shared across core, guard,
// engine, and agents-api (zero dependency on guard classification logic).
// ---------------------------------------------------------------------------

pub async fn open_question_refusal(pool: &PgPool, thread_id: Uuid) -> Option<&'static str> {
    use crate::engine::question_park_sql::{agent_question_open, OPEN_QUESTION_TOOL_REFUSAL};
    match agent_question_open(pool, thread_id).await {
        Ok(true) => Some(OPEN_QUESTION_TOOL_REFUSAL),
        Ok(false) => None,
        Err(e) => {
            crate::log_legacy!("[CCPermission] Open question on {thread_id} unreadable: {e}");
            None
        }
    }
}

const UNRESOLVED_PERMISSION_REQUESTS_SQL: &str = "SELECT e.payload->>'request_id' \
     FROM events e \
     WHERE e.event_type = 'CodingAgentPermissionRequest' \
       AND e.thread_id = $1 \
       AND NOT EXISTS ( \
         SELECT 1 FROM events r \
         WHERE r.event_type = 'CodingAgentPermissionResolved' \
           AND r.payload->>'request_id' = e.payload->>'request_id' \
       )";

pub async fn has_pending_permission_card(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS ({UNRESOLVED_PERMISSION_REQUESTS_SQL})"
    ))
    .bind(thread_id)
    .fetch_one(pool)
    .await
}

pub fn coding_agent_permission_resolved(
    request_id: String,
    allowed: bool,
    reason: Option<String>,
    persist_scope: Option<AllowScope>,
    standing_deny: Option<String>,
) -> ThreadEvent {
    ThreadEvent::CodingAgentPermissionResolved {
        request_id,
        allowed,
        reason,
        persist_scope,
        standing_deny,
        covered_by: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn emit_coding_agent_permission_resolved(
    event_bus: &EventBus,
    thread_id: Uuid,
    request_id: String,
    allowed: bool,
    reason: Option<String>,
    persist_scope: Option<AllowScope>,
    standing_deny: Option<String>,
    meta: EventMeta,
    log_context: &str,
) {
    event_bus
        .emit_or_log(
            BusEvent::Thread {
                thread_id,
                event: coding_agent_permission_resolved(
                    request_id,
                    allowed,
                    reason,
                    persist_scope,
                    standing_deny,
                ),
                meta,
            },
            log_context,
        )
        .await;
}

pub async fn resolve_pending_permissions_as_superseded(
    pool: &PgPool,
    event_bus: &EventBus,
    pending: &Mutex<PermissionState>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) {
    resolve_pending_permissions_with_reason(
        pool,
        event_bus,
        pending,
        thread_id,
        actor,
        SUPERSEDED_REASON,
        "[CCPermission] CodingAgentPermissionResolved (superseded)",
    )
    .await;
}

pub async fn resolve_pending_permissions_as_session_ended(
    pool: &PgPool,
    event_bus: &EventBus,
    pending: &Mutex<PermissionState>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) {
    resolve_pending_permissions_with_reason(
        pool,
        event_bus,
        pending,
        thread_id,
        actor,
        SESSION_ENDED_REASON,
        "[CCPermission] CodingAgentPermissionResolved (session ended)",
    )
    .await;
}

async fn resolve_pending_permissions_with_reason(
    pool: &PgPool,
    event_bus: &EventBus,
    pending: &Mutex<PermissionState>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
    reason: &'static str,
    log_label: &str,
) {
    let rows: Vec<(Option<String>,)> = match sqlx::query_as(UNRESOLVED_PERMISSION_REQUESTS_SQL)
        .bind(thread_id)
        .fetch_all(pool)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            crate::log_legacy!(
                "[CCPermission] unresolved-permission query failed for {}: {}",
                thread_id,
                e
            );
            return;
        }
    };

    for (request_id,) in rows {
        let Some(request_id) = request_id.filter(|s| !s.is_empty()) else {
            continue;
        };
        {
            let mut state = pending.lock().unwrap();
            if let Some(entry) = state.take(&request_id) {
                let _ = entry.tx.send(PermissionAnswer::Withdrawn(reason));
            }
        }
        emit_coding_agent_permission_resolved(
            event_bus,
            thread_id,
            request_id,
            false,
            Some(reason.to_string()),
            None,
            None,
            EventMeta::with_actor(actor.clone()),
            log_label,
        )
        .await;
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn emit_command_permission_resolved(
    event_bus: &EventBus,
    thread_id: Uuid,
    request_id: String,
    allowed: bool,
    reason: Option<String>,
    persist_scope: Option<AllowScope>,
    standing_deny: Option<String>,
    meta: EventMeta,
    log_context: &str,
) {
    event_bus
        .emit_or_log(
            BusEvent::Thread {
                thread_id,
                event: ThreadEvent::CommandPermissionResolved {
                    request_id,
                    allowed,
                    reason,
                    persist_scope,
                    standing_deny,
                    covered_by: None,
                },
                meta,
            },
            log_context,
        )
        .await;
}

pub async fn resolve_pending_command_permissions_as_superseded(
    pool: &PgPool,
    event_bus: &EventBus,
    pending: &Mutex<PermissionState>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) {
    let rows: Vec<(Option<String>,)> = match sqlx::query_as(
        "SELECT e.payload->>'request_id' \
         FROM events e \
         WHERE e.event_type = 'CommandPermissionRequested' \
           AND e.thread_id = $1 \
           AND NOT EXISTS ( \
             SELECT 1 FROM events r \
             WHERE r.event_type = 'CommandPermissionResolved' \
               AND r.payload->>'request_id' = e.payload->>'request_id' \
           )",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            crate::log_legacy!(
                "[CommandGuard] unresolved-permission query failed for {}: {}",
                thread_id,
                e
            );
            return;
        }
    };

    for (request_id,) in rows {
        let Some(request_id) = request_id.filter(|s| !s.is_empty()) else {
            continue;
        };
        {
            let mut state = pending.lock().unwrap();
            if let Some(entry) = state.take(&request_id) {
                let _ = entry
                    .tx
                    .send(PermissionAnswer::Withdrawn(SUPERSEDED_REASON));
            }
        }
        emit_command_permission_resolved(
            event_bus,
            thread_id,
            request_id,
            false,
            Some(SUPERSEDED_REASON.to_string()),
            None,
            None,
            EventMeta::with_actor(actor.clone()),
            "[CommandGuard] CommandPermissionResolved (superseded)",
        )
        .await;
    }
}

pub async fn command_checkpoint_origin(
    pool: &PgPool,
    checkpoint_id: &str,
) -> Result<Option<CommandCheckpointOrigin>, String> {
    let row: Option<(Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT thread_id, payload->>'request_event_id' FROM events \
         WHERE event_type = 'CommandCheckpointed' \
           AND payload->>'checkpoint_id' = $1 \
         LIMIT 1",
    )
    .bind(checkpoint_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("checkpoint lookup failed: {e}"))?;
    Ok(match row {
        Some((Some(thread_id), request_event_id)) => Some(CommandCheckpointOrigin {
            thread_id,
            request_event_id: request_event_id.and_then(|s| Uuid::parse_str(&s).ok()),
        }),
        _ => None,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn emit_mcp_permission_resolved(
    event_bus: &EventBus,
    thread_id: Uuid,
    request_id: String,
    allowed: bool,
    reason: Option<String>,
    persist_scope: Option<AllowScope>,
    meta: EventMeta,
    log_context: &str,
) {
    event_bus
        .emit_or_log(
            BusEvent::Thread {
                thread_id,
                event: ThreadEvent::McpPermissionResolved {
                    request_id,
                    allowed,
                    reason,
                    persist_scope,
                },
                meta,
            },
            log_context,
        )
        .await;
}

pub async fn resolve_pending_mcp_permissions_as_superseded(
    pool: &PgPool,
    event_bus: &EventBus,
    pending: &Mutex<PermissionState>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) {
    let rows: Vec<(Option<String>,)> = match sqlx::query_as(
        "SELECT e.payload->>'request_id' \
         FROM events e \
         WHERE e.event_type = 'McpPermissionRequested' \
           AND e.thread_id = $1 \
           AND NOT EXISTS ( \
             SELECT 1 FROM events r \
             WHERE r.event_type = 'McpPermissionResolved' \
               AND r.payload->>'request_id' = e.payload->>'request_id' \
           )",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            crate::log_legacy!(
                "[McpPermission] unresolved-permission query failed for {}: {}",
                thread_id,
                e
            );
            return;
        }
    };

    for (request_id,) in rows {
        let Some(request_id) = request_id.filter(|s| !s.is_empty()) else {
            continue;
        };
        {
            let mut state = pending.lock().unwrap();
            if let Some(entry) = state.take(&request_id) {
                let _ = entry
                    .tx
                    .send(PermissionAnswer::Withdrawn(SUPERSEDED_REASON));
            }
        }
        emit_mcp_permission_resolved(
            event_bus,
            thread_id,
            request_id,
            false,
            Some(SUPERSEDED_REASON.to_string()),
            None,
            EventMeta::with_actor(actor.clone()),
            "[McpPermission] McpPermissionResolved (superseded)",
        )
        .await;
    }
}
