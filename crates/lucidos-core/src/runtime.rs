//! Core runtime contracts shared across the engine, runtime drivers, and
//! orchestration crates.

pub mod capabilities;
pub mod notes_visibility;

pub use crate::core::coding_agent::AgentId;
pub use crate::engine::thread_events::CodingAgent;
pub use crate::engine::thread_events::CodingAgentMcpServerStatus as McpServerStatus;
pub use capabilities::{
    AgentCapabilities, AgentCatalogEntry, McpSignInTrigger, PermissionModel, SignInKind,
    SkillInvocation,
};
pub use notes_visibility::NotesVisibility;

/// Grace a cancelled coding-agent process group gets to tear itself down
/// (SIGTERM) before the engine force-kills it (SIGKILL). Sized for a Playwright
/// runner to close the browsers it tracks: those `setsid`-escape the group, so
/// only the runner's own teardown reaps them and a bare SIGKILL leaves them
/// orphaned. Runs in the detached `driver_task`, off the cancel UX path, so the
/// wait costs no interactive latency.
///
/// Shared across Claude Code, Codex, Pi, the background-task registry, terminal
/// shutdown, and MCP server shutdown. An MCP Stop waits this grace out in the
/// foreground. Tuning this upward is the documented answer to a fresh pile-up,
/// and a caller holding its own literal would sit out that fix.
pub const GROUP_TEARDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// A Codex usage notification that is not proven to describe this turn's work.
/// Counts use the same uncached-input convention as `AgentEvent::Usage`.
#[derive(Debug, Clone)]
pub struct CodexUsageSnapshot {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_read_tokens: u32,
    pub cache_creation_tokens: u32,
}

/// Canonical event emitted by a coding agent. Implementors translate their
/// CLI's output format into this enum before sending it over `events_rx`.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// Still recorded as usage, but never billed from this process's account.
    UsageRestored {
        snapshot: CodexUsageSnapshot,
    },
    /// Neither restored identity nor a current turn is proven. Keep the counts.
    UsageUnscoped {
        snapshot: CodexUsageSnapshot,
    },
    /// Allowlisted evidence from this process, never the engine's own router.
    BillingObserved {
        attribution: crate::engine::thread_events::billing_provider::BillingAttribution,
    },
    /// Initial handshake — session id, model, available commands.
    Init {
        session_id: String,
        model: Option<String>,
        slash_commands: Vec<String>,
        skills: Vec<String>,
        mcp_servers: Option<Vec<McpServerStatus>>,
        /// The agent CLI's own version, when its handshake names one.
        agent_version: Option<String>,
        /// This process can accept ordinary follow-ups during an active turn.
        can_steer: bool,
    },
    McpServerStatuses(Vec<McpServerStatus>),
    /// Streamed assistant text fragment. `opens_block` is true when this text
    /// starts a new content block rather than continuing the open one. The
    /// consumer starts a new paragraph there, so two blocks never run together.
    Message {
        role: String,
        text: String,
        opens_block: bool,
    },
    /// A whole block of prose a Claude Code sub-agent wrote, named by the
    /// `Agent` call that spawned it. Kept apart from `Message` because it is
    /// the sub-agent's narration, never the session's reply.
    SubAgentMessage {
        text: String,
        parent_tool_use_id: String,
    },
    /// A *progress note* the session wrote: the provider's summary of text the
    /// agent wrote before a tool call. Kept apart from `Message` because the
    /// user read only this, while the agent read its whole text.
    ProgressNote {
        text: String,
    },
    /// Streamed reasoning/thinking fragment — human-readable extended-thinking
    /// text emitted before or between visible output. CC sends it as
    /// `stream_event` → `content_block_delta` with `delta.type:
    /// "thinking_delta"`. Codex sends `item/reasoning/{textDelta,
    /// summaryTextDelta}` (app-server) or a `reasoning` item (exec). Surfaced
    /// apart from `Message` so the consumer emits `CodingAgentThoughtStreamed`
    /// and renders a live "Thinking" step. The persisted CC JSONL stores only
    /// the encrypted signature, so capture this plaintext live or lose it.
    Thought {
        text: String,
    },
    /// Liveness ping — an intermediate streaming delta (CC's `stream_event`
    /// wrapper) carrying no content to persist; full text and tool calls arrive
    /// as `Message` / `ToolUse`. It proves the subprocess is alive so the
    /// watchdog clock (`AgentSession::last_event_at`) separates active
    /// generation from a hung process. Without it the clock only ticks at step
    /// boundaries (a completed message or tool
    /// result), and a single step longer than `WATCHDOG_INACTIVITY_LIMIT_MS` is
    /// killed mid-work. Consumers persist nothing for this variant. Backends
    /// whose deltas already arrive as `Message` events (Codex) never emit it.
    StreamActivity,
    /// Tool invocation. `id` is the agent's tool-use identifier — persisted on
    /// `UserQuestionAsked` so a reply can be matched back to its question.
    ToolUse {
        name: String,
        input: serde_json::Value,
        id: String,
        /// The `Agent` call whose sub-agent this came from. `None` for the
        /// session's own work, and always `None` from Codex.
        parent_tool_use_id: Option<String>,
        /// The API call that produced this tool call, matching its `Usage`.
        /// Always `None` from Codex, which reports usage per turn.
        api_call_id: Option<String>,
    },
    /// Tool result returned to the agent. `id` matches the originating
    /// `ToolUse.id` so the engine can pair calls and results across event
    /// boundaries (e.g. a permission prompt that lands between them).
    /// Empty when the underlying CLI omits the id (legacy tool_result frames).
    ToolResult {
        output: String,
        status: String,
        id: String,
        /// The `Agent` call whose sub-agent this came from. `None` for the
        /// session's own work, and always `None` from Codex.
        parent_tool_use_id: Option<String>,
    },
    /// The agent took the forwarded input whose [`AgentInput::uuid`] is `input`.
    ///
    /// Claude Code reports it by replaying the input under that uuid
    /// (`--replay-user-messages`): mid-turn when it folds the input in at a tool
    /// result, and at the next turn's start otherwise. A local command such as
    /// `/cost` replays too. Codex reports it when the driver starts the turn
    /// that carries the input or accepts its mid-turn steer.
    InputRead {
        input: uuid::Uuid,
    },
    /// The agent will never take the forwarded input `input`: Codex rejected or
    /// failed the turn that carried it. The turn's `Result` carries the error.
    InputRejected {
        input: uuid::Uuid,
    },
    /// A steer failed. The input remains queued; the driver interrupts the
    /// current turn only when it cannot safely leave the input for its end.
    SteerFallback {
        can_steer: bool,
        interrupting: bool,
    },
    /// Turn-complete marker. The agent is now idle.
    /// `error` is `Some` when the agent reported turn failure (e.g. CC's
    /// `is_error: true`). The consumer then emits `ResponseFailed` instead of
    /// `ResponseGenerated` so partial output renders as failed.
    ///
    /// `provider_error` is the structured code the provider attached to the
    /// failure, when it sent one (Codex's `codexErrorInfo`).
    ///
    /// `turn_end` is how the turn ended, stored on the idle that follows.
    /// Claude Code sends `None`.
    Result {
        text: String,
        duration_ms: u64,
        error: Option<String>,
        provider_error: Option<crate::engine::thread_events::ProviderError>,
        turn_end: Option<crate::engine::thread_events::TurnEndFacts>,
    },
    /// Token usage of one API call the agent made, exactly once per call. The
    /// consumer records it as a `ContextCaptured`, the same event the main-LLM
    /// agentic loop emits, with the coding agent as producer. Claude Code's
    /// counts come from the call's `message_delta`, which holds the final
    /// output count. Cache fields are Anthropic-only and stay zero elsewhere.
    Usage {
        model: Option<String>,
        input_tokens: u32,
        output_tokens: u32,
        cache_read_tokens: u32,
        cache_creation_tokens: u32,
        /// The 1-hour part of `cache_creation_tokens`. `None` when the usage
        /// block did not split the write by lifetime, and always from Codex.
        cache_creation_1h_tokens: Option<u32>,
        /// The `Agent` call whose sub-agent this came from. `None` for the
        /// session's own work, and always `None` from Codex.
        parent_tool_use_id: Option<String>,
        /// Which API call this was: Claude Code's `message.id`. `None` from
        /// Codex, and for a Claude Code frame that carries no id.
        api_call_id: Option<String>,
        /// How long the call streamed, from its `message_start`. The capture
        /// lands when the call ends, so this dates when it began. `None` from
        /// Codex and for a sub-agent's call.
        duration_ms: Option<u64>,
        /// The effort Codex's driver sent with this call's turn. `None` when
        /// it sent none, and always from Claude Code, which takes effort only
        /// at spawn.
        reasoning_effort: Option<String>,
    },
    /// Claude Code compacted the session's context (its `compact_boundary`
    /// message). `trigger` is Claude Code's own word, `auto` or `manual`.
    /// Codex never sends it.
    Compacted {
        trigger: String,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
    },
    /// Claude Code's driver read the last output line and flushed any call
    /// left open. Only `Exited` can follow, once the process group is torn
    /// down. A consumer that stopped the agent reads up to here to record a
    /// cut-off call's usage without waiting out the teardown. Codex reports
    /// usage per finished turn and holds no open call, so it never sends this.
    OutputEnded,
    /// Process exited. Always the last event before `events_rx` closes. The
    /// facts say how it ended; see [`AgentExitFacts`].
    Exited {
        exit: AgentExitFacts,
    },
}

/// How a coding agent's process ended, as the driver observed it. Drivers
/// report facts and never judge them: whether this was a start failure, a crash
/// or a clean close is decided once, in `agent_session::lifecycle`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentExitFacts {
    /// True when the agent process died from a signal the engine did NOT
    /// initiate: a stray `SIGTERM`/`SIGKILL` (the `exit=143` Node-caught-SIGTERM
    /// case), observed as the process's *natural* exit status, before any
    /// engine-side teardown kill. A clean exit, an EOF close, or an
    /// engine-initiated cancel all report `false`.
    pub killed_by_signal: bool,
    /// The exit code of the process's natural exit. `None` when a signal ended
    /// it or the engine tore it down. Also `None` for a driver with no single
    /// process (Codex exec runs one child per turn).
    pub code: Option<i32>,
    /// The last 4 KB of the process's stderr, masked and trimmed. Empty when it
    /// wrote nothing.
    pub stderr_tail: String,
}

/// User input sent to a running agent.
#[derive(Debug, Clone)]
pub struct AgentInput {
    /// Keep this input queued until idle if steering fails; never interrupt for it.
    pub defer_on_steer_failure: bool,
    pub text: String,
    pub images: Vec<crate::engine::chat_image::ChatImage>,
    /// The name the agent knows this write by, which a withdraw uses. Fresh
    /// for every write: Claude Code skips a user message whose uuid it has
    /// already seen, so reusing an event id would drop a resent message.
    pub uuid: uuid::Uuid,
}

/// A request to take back a user input the agent has not read yet.
#[derive(Debug)]
pub struct WithdrawRequest {
    /// [`AgentInput::uuid`] of the input to take back.
    pub input_uuid: uuid::Uuid,
    /// A dropped `reply` means the process ended before it answered.
    pub reply: tokio::sync::oneshot::Sender<InputWithdrawal>,
}

/// How a withdraw ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputWithdrawal {
    /// The agent dropped the input. It will never run.
    Withdrawn,
    /// The agent read the input into a turn, so it can no longer be taken back.
    AlreadyRead,
    /// The withdraw could not be made. The text tells the user why.
    Refused(String),
}

/// Runtime control request. Implementors translate it to their CLI's protocol.
/// A model or effort never travels here: the rung is fixed for a session's
/// life, and the next spawn reads a pick (ADR 0542).
#[derive(Debug, Clone)]
pub enum ControlRequest {
    /// Stop the turn in flight. The session stays resumable.
    Interrupt,
}

/// The *session context block* (ADR 0491): the text a fresh session reads
/// ahead of its first input, and the images of earlier messages it attaches.
#[derive(Debug, Clone, Default)]
pub struct SessionContextBlock {
    pub text: String,
    pub images: Vec<crate::engine::chat_image::ChatImage>,
}

impl SessionContextBlock {
    /// `input` behind the block: the block's text and images come first.
    pub fn lead(&self, mut input: AgentInput) -> AgentInput {
        input.text = if input.text.is_empty() {
            self.text.clone()
        } else {
            format!("{}\n\n{}", self.text, input.text)
        };
        input.images.splice(0..0, self.images.iter().cloned());
        input
    }
}

impl From<&str> for SessionContextBlock {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_string(),
            images: Vec::new(),
        }
    }
}

/// An in-band permission request raised by the agent's own protocol (Codex
/// app-server's `requestApproval` JSON-RPC calls). The engine's run loop reads
/// these from `RunningAgent::permission_rx` and drives the same
/// `CodingAgentPermissionRequest` → PermissionCard flow as CC's MCP HTTP path.
/// It answers via `respond` (`true` = accept, `false` = decline), and the
/// driver replies to the JSON-RPC request.
///
/// Claude Code does NOT use this channel — its permission prompts arrive
/// out-of-band over HTTP (`lucidos mcp-permission-server` →
/// `/api/v1/internal/permission-prompt`), so its `RunningAgent` carries
/// `permission_rx: None`.
#[derive(Debug)]
pub struct AgentPermissionRequest {
    /// The agent's identifier for the tool call being approved (the Codex
    /// item id). Becomes `CodingAgentPermissionRequest.tool_use_id`.
    pub id: String,
    /// Backend-shaped tool name (`command_execution` / `file_change`) —
    /// same vocabulary the backend's `CodingAgentToolCalled` events use.
    pub tool_name: String,
    /// Tool input for the card's summary line + dedup key (e.g.
    /// `{"command": "...", "cwd": "..."}`).
    pub input: serde_json::Value,
    /// One-shot answer channel. Dropping the receiver (driver death) tells
    /// the engine-side waiter to abandon the prompt.
    pub respond: tokio::sync::oneshot::Sender<bool>,
}

/// Whether the engine forwards `text` exactly as typed, with no note or device
/// block in front. Claude Code runs a slash command only when the input starts
/// with `/`, so anything in front turns the command into a model prompt.
pub fn forwards_verbatim(text: &str) -> bool {
    text.starts_with('/')
}
