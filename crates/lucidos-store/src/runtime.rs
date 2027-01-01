//! Core runtime contracts shared across the engine, runtime drivers, and
//! orchestration crates.

pub mod capabilities;
pub mod notes_visibility;
pub use lucidos_events::core::process_group;
#[cfg(any(test, feature = "test-support"))]
pub mod stub_executable;

pub use crate::core::coding_agent::AgentId;
pub use crate::engine::thread_events::CodingAgent;
pub use crate::engine::thread_events::CodingAgentMcpServerStatus as McpServerStatus;
pub use capabilities::{
    AgentCapabilities, AgentCatalogEntry, McpSignInTrigger, PermissionModel, SignInKind,
    SkillInvocation,
};
pub use lucidos_events::core::executable_file;
pub use notes_visibility::NotesVisibility;

/// Grace a cancelled coding-agent process group gets to tear itself down
/// (SIGTERM) before the engine force-kills it (SIGKILL). Sized for a Playwright
/// runner to close the browsers it tracks: those `setsid`-escape the group, so
/// only the runner's own teardown reaps them and a bare SIGKILL leaves them
/// orphaned. Runs in the detached `driver_task`, off the cancel UX path, so the
/// wait costs no interactive latency.
///
/// Shared across every coding agent, the background-task registry, terminal
/// shutdown, and MCP server shutdown. An MCP Stop waits this grace out in the
/// foreground. Tuning this upward is the documented answer to a fresh pile-up,
/// and a caller holding its own literal would sit out that fix.
pub const GROUP_TEARDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// A usage notification not proven to describe this turn's work.
/// Counts use the same uncached-input convention as `AgentEvent::Usage`.
#[derive(Debug, Clone)]
pub struct AgentUsageSnapshot {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_read_tokens: u32,
    pub cache_creation_tokens: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallStatus {
    Success,
    Error,
}

impl ToolCallStatus {
    pub fn from_is_error(is_error: bool) -> Self {
        if is_error {
            Self::Error
        } else {
            Self::Success
        }
    }
}

/// Canonical event emitted by a coding agent. Implementors translate their
/// CLI's output format into this enum before sending it over `events_rx`.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// Still recorded as usage, but never billed from this process's account.
    UsageRestored {
        snapshot: AgentUsageSnapshot,
    },
    /// Neither restored identity nor a current turn is proven. Keep the counts.
    UsageUnscoped {
        snapshot: AgentUsageSnapshot,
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
    /// Streamed reasoning/thinking fragment emitted before or between visible
    /// output. Surfaced apart from `Message` so the consumer emits
    /// `CodingAgentThoughtStreamed` and renders a live "Thinking" step.
    Thought {
        text: String,
    },
    /// Liveness ping carrying no content to persist; full text and tool calls
    /// arrive as `Message` / `ToolUse`. It proves the subprocess is alive so
    /// the watchdog clock separates active generation from a hung process.
    /// Consumers persist nothing for this variant. Backends whose deltas
    /// already arrive as `Message` events never emit it.
    StreamActivity,
    /// Tool invocation. `id` is the agent's tool-use identifier, persisted on
    /// `UserQuestionAsked` so a reply can be matched back to its question.
    ToolUse {
        name: String,
        input: serde_json::Value,
        id: String,
        /// The sub-agent call this came from. `None` for the session's own work.
        parent_tool_use_id: Option<String>,
        /// The API call that produced this tool call, matching its `Usage`.
        /// `None` for backends that report usage per turn.
        api_call_id: Option<String>,
    },
    /// Tool result returned to the agent. `id` matches the originating
    /// `ToolUse.id` so the engine can pair calls and results across event
    /// boundaries. Empty when the underlying CLI omits the id.
    ToolResult {
        output: String,
        status: ToolCallStatus,
        id: String,
        /// The sub-agent call this came from. `None` for the session's own work.
        parent_tool_use_id: Option<String>,
    },
    /// The agent took the forwarded input whose [`AgentInput::uuid`] is `input`.
    /// Drivers emit this when the backend accepts or replays the input.
    InputRead {
        input: uuid::Uuid,
    },
    /// The agent will never take the forwarded input `input`.
    /// The turn's `Result` carries the error.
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
    /// `error` is `Some` when the agent reported turn failure.
    /// `provider_error` is the structured code the provider attached to the
    /// failure, when it sent one.
    /// `turn_end` is how the turn ended, stored on the idle that follows.
    Result {
        text: String,
        duration_ms: u64,
        error: Option<String>,
        provider_error: Option<crate::engine::thread_events::ProviderError>,
        turn_end: Option<crate::engine::thread_events::TurnEndFacts>,
    },
    /// Token usage of one API call the agent made, exactly once per call. The
    /// consumer records it as a `ContextCaptured`, the same event the main-LLM
    /// agentic loop emits, with the coding agent as producer. Cache fields
    /// stay zero on providers that do not report prompt caching.
    Usage {
        model: Option<String>,
        input_tokens: u32,
        output_tokens: u32,
        cache_read_tokens: u32,
        cache_creation_tokens: u32,
        /// The 1-hour part of `cache_creation_tokens`, when split by lifetime.
        cache_creation_1h_tokens: Option<u32>,
        /// The sub-agent call this came from. `None` for the session's own work.
        parent_tool_use_id: Option<String>,
        /// Provider API call identifier. `None` when the backend omits an id.
        api_call_id: Option<String>,
        /// How long the call streamed. `None` when the backend does not report
        /// per-call durations or for a sub-agent's call.
        duration_ms: Option<u64>,
        /// The effort the driver sent with this call's turn. `None` when none
        /// was sent per turn.
        reasoning_effort: Option<String>,
        /// Provider-reported fallback cost in micro-USD when no price card exists.
        reported_cost_micro_usd: Option<u64>,
        /// Backend-reported context window limit; `None` falls back to catalog.
        context_window: Option<usize>,
    },
    /// A completed model call whose provider did not report usage.
    UsageUnknown {
        model: String,
        api_call_id: String,
        duration_ms: u64,
        reasoning_effort: Option<String>,
        /// Backend-reported context window limit; `None` falls back to catalog.
        context_window: Option<usize>,
    },
    /// The backend compacted the session's context.
    /// `trigger` is the backend's word, `auto` or `manual`.
    Compacted {
        trigger: String,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
    },
    /// The driver read the last output line and flushed any open call.
    /// Only `Exited` can follow, once the process group is torn down.
    /// Backends that hold no open call never send this.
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
    /// initiate, observed before any engine-side teardown kill.
    pub killed_by_signal: bool,
    /// The exit code of the process's natural exit. `None` when a signal ended
    /// it, the engine tore it down, or the driver has no single process.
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

/// An in-band permission request raised by the agent's own protocol. The
/// engine's run loop reads these from `RunningAgent::permission_rx` and drives
/// the same `CodingAgentPermissionRequest` flow as out-of-band MCP HTTP prompts.
/// It answers via `respond` (`true` = accept, `false` = decline).
///
/// Backends whose permission prompts arrive out-of-band over HTTP carry
/// `permission_rx: None`.
#[derive(Debug)]
pub struct AgentPermissionRequest {
    /// The agent's identifier for the tool call being approved.
    /// Becomes `CodingAgentPermissionRequest.tool_use_id`.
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
