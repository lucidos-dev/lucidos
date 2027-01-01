//! Pluggable coding-agent runtime layer.
//!
//! `AgentRuntime` wraps a CLI coding agent behind a
//! channel-based interface. Each implementor parses its CLI's stdout into the
//! canonical `AgentEvent` enum, accepts user inputs on `AgentInput` and
//! control requests on `ControlRequest`, and watches a `CancellationToken`
//! to know when to kill the process.
//!
//! Engine code that drives a coding-agent session uses only this trait; the
//! agent-specific JSON formats and process management stay inside the
//! `runtime::*` modules.

use async_trait::async_trait;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use lucidos_store::runtime::{
    forwards_verbatim, AgentEvent, AgentExitFacts, AgentInput, AgentPermissionRequest,
    AgentUsageSnapshot, CodingAgent, ControlRequest, InputWithdrawal, McpServerStatus,
    SessionContextBlock, ToolCallStatus, WithdrawRequest,
};

pub use crate::llm::coding_agent_models::AccountPin;

pub const CC_PERMISSION_PROMPT_TOOL: &str = "mcp__lucidos_perm__approve";
pub const CC_MCP_ASK_USER_QUESTION_TOOL: &str = "mcp__lucidos_perm__ask_user_question";
pub const CC_NATIVE_ASK_USER_QUESTION_TOOL: &str = "AskUserQuestion";
pub const MCP_ASK_USER_QUESTION_TOOL: &str = "mcp__lucidos__ask_user_question";
pub const UNREQUESTED_INTERRUPT_ERROR: &str =
    "The coding agent interrupted this turn. Lucidos did not ask for it. The work is incomplete.";

/// Seconds to wait for the user to answer an interactive question card or
/// permission prompt before timing out.
pub const USER_ANSWER_WAIT_SECS: u64 = 86_400;

#[derive(Clone, Copy)]
pub struct RestoreGeneration(Option<Uuid>);

impl RestoreGeneration {
    pub async fn read(pool: &sqlx::PgPool) -> Result<Self, sqlx::Error> {
        let boundary = crate::core::snapshot::boundary::read(pool).await?;
        Ok(Self(boundary.map(|boundary| boundary.restore_id)))
    }

    pub fn wire_value(self) -> String {
        self.0.map_or_else(
            || lucidos_gateway_constants::NO_RESTORE_GENERATION.to_owned(),
            |id| id.to_string(),
        )
    }
}

/// Parameters for spawning an agent. Borrowed for the duration of `spawn`.
#[derive(Clone)]
pub struct SpawnArgs<'a> {
    pub worktree_path: &'a Path,
    /// Which repo the session edits. Decides who owns the lucidos-cli skill
    /// file (see `lucidos_cli::place_lucidos_cli_skill`). Drivers that do not
    /// use repo-local skill files ignore it.
    pub coding_agent_kind: crate::engine::thread_events::CodingAgentKind,
    /// Forwarded as `LUCIDOS_WORKSPACE` so subprocess tooling (e.g. the
    /// `lucidos` CLI) can resolve back to the right engine.
    pub workspace_path: &'a Path,
    /// The durable restore generation captured for this coding-agent run.
    pub restore_generation: Option<RestoreGeneration>,
    pub allowed_tools: Option<&'a str>,
    pub system_prompt: Option<&'a str>,
    /// The *session context block* (ADR 0491). The runtime puts it ahead of
    /// the first input of a session it starts fresh, including a resume that
    /// fell back to a fresh session. A resumed session never sees it.
    pub session_context: Option<&'a SessionContextBlock>,
    pub resume_session_id: Option<&'a str>,
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub thread_id: Uuid,
    /// Event in the *parent* thread that triggered this spawn. Forwarded as
    /// `LUCIDOS_EVENT_ID` so subprocess tooling (e.g. `lucidos spawn-thread`)
    /// can stamp `caller_event_id` on outbound cross-workspace POSTs.
    ///
    /// `None` ⇒ env var unset ⇒ `lucidos spawn-thread` omits `caller_event_id`
    /// from outbound POSTs. Use `None` for recovery, hardening, and other
    /// engine-internal spawns where no parent event exists; pass the
    /// originating event id otherwise.
    pub spawning_event_id: Option<Uuid>,
    /// Name of the repository this Claude Code session is running in (e.g.
    /// `"example-repo"`, `"Lucidos"`), or its id when another repository shares the
    /// name. Forwarded as `LUCIDOS_REPO` so
    /// `lucidos spawn-thread` defaults `--repo` to it — a CC sidequest stays
    /// in the same repo as its caller without the model having to thread the
    /// value through every invocation.
    ///
    /// `None` ⇒ env var unset ⇒ `lucidos spawn-thread` falls back to the
    /// target workspace's default repo. Always pass the resolved repo name
    /// when one is known; only legacy/early-startup callers should pass `None`.
    pub repo_name: Option<&'a str>,
    /// True when the Stop hook can redirect a prose question to an owner card.
    /// False for unattended sessions and integrated sub-threads, whose
    /// ordinary decisions go to the parent. Forwarded as
    /// `LUCIDOS_SESSION_KIND=interactive`.
    pub interactive: bool,
    /// User-managed non-secret environment variables (`(NAME, value)` pairs from
    /// `EnvironmentVariableStore::spawn_pairs`). Applied FIRST in
    /// `runtime::spawn_env::apply_lucidos_env`, before every engine-owned var, so
    /// the engine always wins a collision (e.g. a user `LUCIDOS_REPO` is
    /// overridden by the spawn's repo context). Fetched by the spawn
    /// orchestration (which has the pool); empty for callers that don't inject
    /// (tests, engine-internal spawns with no user env).
    pub user_env_vars: &'a [(String, String)],
    /// Engine-owned scheduling class, resolved from the repair's durable lineage.
    pub build_slot_class: lucidos_build_slot::SlotClass,
    /// The thread's *account pin*, replayed on every spawn after turn 1.
    /// `build_command` applies it AFTER `apply_lucidos_env`. So neither a live
    /// user toggle nor the engine's own env can move the thread to another
    /// profile or strand its transcript. `None` on a thread's first turn, which
    /// leaves the env untouched and so establishes the pin. Drivers without
    /// account pinning ignore it.
    /// See `lookup_pinned_cc_config_dir`.
    pub account_pin: Option<&'a AccountPin>,
    /// User-configured absolute path to this agent's CLI binary, resolved by
    /// the spawn orchestration from the driver's binary-path preference.
    ///
    /// `Some` wins over every probe/PATH lookup, and a path that doesn't
    /// resolve to an executable file FAILS the spawn with an error naming the
    /// preference — a typo must surface, never silently fall back (see
    /// `spawn_env::resolve_binary_override`). `None` (unset — every install
    /// before the preference existed) keeps the probe → PATH auto-detection.
    pub binary_override: Option<&'a str>,
    /// Optional driver-specific permission mode preference, resolved by the
    /// driver at the point of use. `None` lets the driver pick its default
    /// mode. Drivers without a permission-mode flag ignore this field.
    pub permission_mode: Option<&'a str>,
    /// Directories the repo's own settings grant outside the repo,
    /// resolved against the main checkout by the coding-agent driver.
    pub additional_directories: &'a [PathBuf],
    /// The auto-compact trial's setting for this spawn, resolved by the
    /// coding-agent driver. `None` when the trial is off or unsupported.
    pub auto_compact: Option<crate::engine::thread_events::auto_compact::AutoCompactSetting>,
    /// True when the first input is a cache keep-alive nudge, which the
    /// runtime sends verbatim. Drivers without cache keep-alive ignore it.
    pub keep_alive: bool,
    /// The agent run marker the spawn stamps, and what the driver's end does
    /// with the processes carrying it (ADR 0391, 0478).
    pub agent_run: super::agent_run_marker::AgentRun,
    /// The OS sandbox the agent process runs in, resolved by the spawn
    /// orchestration, which holds the pool (ADR 0645).
    pub sandbox: super::agent_sandbox::Sandbox,
    /// True for *review sub-threads*: requires an isolated, non-interactive
    /// review path or a startup refusal.
    pub read_only_review: bool,
    /// Preflight-approved billing provider for Pi loopback routes (ADR 0906).
    /// When set, `PiSessionKey` pins this provider and `pi_model_route` refuses
    /// any call whose resolved billing provider disagrees.
    pub approved_billing_provider:
        Option<crate::engine::thread_events::billing_provider::BillingProvider>,
}

impl SpawnArgs<'_> {
    /// The session context this spawn owes its first input.
    pub fn owed_session_context(&self) -> SessionContextDue {
        SessionContextDue::for_spawn(self.resume_session_id, self.session_context)
    }
}

/// The session context block a driver still owes its session (ADR 0491). It
/// leads the first input that takes a prefix: one that goes verbatim, such as
/// a slash command, passes it on to the next.
#[derive(Debug, Default)]
pub struct SessionContextDue(Option<SessionContextBlock>);

impl SessionContextDue {
    /// A fresh session owes `context`. A resumed one owes nothing: its
    /// transcript already holds the block.
    pub fn for_spawn(
        resume_session_id: Option<&str>,
        context: Option<&SessionContextBlock>,
    ) -> Self {
        match resume_session_id {
            Some(_) => Self::default(),
            None => Self(context.cloned()),
        }
    }

    /// `input` behind the block, when the block is owed and `input` takes a
    /// prefix. The block stays owed until [`Self::delivered`].
    pub fn led(&self, input: AgentInput) -> AgentInput {
        match &self.0 {
            Some(block) if !forwards_verbatim(&input.text) => block.lead(input),
            _ => input,
        }
    }

    /// The agent took `input`, as [`Self::led`] shaped it. A verbatim input
    /// carried no block, so the block stays owed.
    pub fn delivered(&mut self, input: &AgentInput) {
        if !forwards_verbatim(&input.text) {
            self.0 = None;
        }
    }

    /// [`Self::led`], then [`Self::delivered`]: for a driver that hands the
    /// input over as it writes it.
    pub fn lead(&mut self, input: AgentInput) -> AgentInput {
        let input = self.led(input);
        self.delivered(&input);
        input
    }
}

/// What a session copy answered, with what it cost.
#[derive(Debug)]
pub struct SessionCopyReply {
    /// The answer, or why there is none.
    pub answer: Result<String, String>,
    /// The model the CLI named for a copy with aggregate usage.
    pub model: Option<String>,
    pub cost: SessionCopyCost,
}

#[derive(Debug)]
pub enum SessionCopyCost {
    Cli {
        usage: Option<crate::engine::ApiUsage>,
        billing: super::billing_provider::BillingAttribution,
    },
    /// The route records each call as it finishes, not when the copy replies.
    CapturedByRoute,
}

impl SessionCopyCost {
    pub fn cli_usage(&self) -> Option<crate::engine::ApiUsage> {
        match self {
            Self::Cli { usage, .. } => *usage,
            Self::CapturedByRoute => None,
        }
    }
}

/// How long a session copy may run, and what its asker reads when it runs out.
pub struct SessionCopyAsk {
    /// Model turns the copy may take. A refused tool call costs one.
    pub max_turns: usize,
    pub deadline: tokio::time::Instant,
    pub timeout_message: String,
}

/// Detection status of a coding-agent CLI binary.
#[derive(Debug, serde::Serialize)]
pub struct AgentBinaryStatus {
    pub path: Option<String>,
    pub source: &'static str,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// One selectable choice on an in-band [`AgentQuestionRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentQuestionOption {
    pub label: String,
    pub description: Option<String>,
}

/// Resolution returned over [`AgentQuestionRequest::respond`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentQuestionReply {
    /// The user answered by picking an option or typing free text.
    Answered { answer: String, was_freeform: bool },
    /// The question was canceled, superseded, or the session stopped first.
    Canceled,
    /// The engine refused to show the card.
    Refused(String),
}

/// An in-band question raised by the agent's own protocol. The run loop reads
/// these from `RunningAgent::question_rx`, emits canonical `UserQuestionAsked`
/// cards, and replies via `respond`.
#[derive(Debug)]
pub struct AgentQuestionRequest {
    /// Identifier for the request. Becomes `UserQuestionAsked.tool_use_id`.
    pub id: String,
    /// Question prompt shown on the card.
    pub question: String,
    /// Selectable choices. Empty means free-text only.
    pub options: Vec<AgentQuestionOption>,
    /// True when the user may select multiple options.
    pub multi_select: bool,
    /// One-shot answer channel. Dropping the receiver abandons the waiter.
    pub respond: tokio::sync::oneshot::Sender<AgentQuestionReply>,
}

/// A spawned agent. The runtime owns the child process and an internal driver
/// task; the engine consumes from `events_rx` and produces on the senders.
///
/// Lifecycle: cancellation is signalled by the `CancellationToken` passed to
/// `spawn`. When cancelled, the driver kills the child, drains stderr, sends
/// `AgentEvent::Exited`, and closes `events_rx`. EOF on `events_rx` is also
/// the canonical "process gone" signal for natural exits.
pub struct RunningAgent {
    pub kind: CodingAgent,
    pub events_rx: mpsc::UnboundedReceiver<AgentEvent>,
    pub input_tx: mpsc::UnboundedSender<AgentInput>,
    pub control_tx: mpsc::UnboundedSender<ControlRequest>,
    /// In-band permission requests (see [`AgentPermissionRequest`]). `None`
    /// for backends whose permissions flow out-of-band (hook/MCP HTTP path or
    /// sandbox-only mode).
    pub permission_rx: Option<mpsc::UnboundedReceiver<AgentPermissionRequest>>,
    /// In-band user question requests (see [`AgentQuestionRequest`]). `None`
    /// for backends whose questions arrive out-of-band over HTTP.
    pub question_rx: Option<mpsc::UnboundedReceiver<AgentQuestionRequest>>,
    /// Withdraws (see [`WithdrawRequest`]).
    pub withdraw_tx: mpsc::UnboundedSender<WithdrawRequest>,
}

#[async_trait]
pub trait AgentRuntime: Send + Sync {
    fn kind(&self) -> CodingAgent;

    /// Whether this runtime emits `AgentEvent::Usage` per model response.
    /// Runtimes that emit `Usage` only at turn completion return `false`.
    fn emits_per_step_usage(&self) -> bool {
        true
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>>;
}

#[cfg(test)]
mod tests {
    use super::{AccountPin, AgentInput, CodingAgent, SessionContextBlock, SessionContextDue};
    use crate::engine::types::ChatImage;

    fn input(text: &str) -> AgentInput {
        AgentInput {
            defer_on_steer_failure: false,
            text: text.into(),
            images: Vec::new(),
            uuid: uuid::Uuid::new_v4(),
        }
    }

    fn image(name: &str) -> ChatImage {
        ChatImage {
            base64: name.into(),
            mime_type: "image/png".into(),
        }
    }

    /// ADR 0491: a fresh spawn owes the block, a resumed one owes nothing.
    #[test]
    fn only_a_fresh_spawn_owes_the_session_context() {
        let mut fresh = SessionContextDue::for_spawn(None, Some(&"CTX".into()));
        assert_eq!(fresh.lead(input("go")).text, "CTX\n\ngo");
        assert_eq!(fresh.lead(input("next")).text, "next");
        let mut resumed = SessionContextDue::for_spawn(Some("sid"), Some(&"CTX".into()));
        assert_eq!(resumed.lead(input("go")).text, "go");
    }

    /// The block's images reach a fresh session ahead of the input's own,
    /// and only with the input that carries the block.
    #[test]
    fn the_block_images_lead_the_first_input_only() {
        let block = SessionContextBlock {
            text: "CTX".into(),
            images: vec![image("earlier")],
        };
        let mut fresh = SessionContextDue::for_spawn(None, Some(&block));
        let mut first = input("go");
        first.images.push(image("current"));
        let first = fresh.lead(first);
        let names: Vec<&str> = first.images.iter().map(|i| i.base64.as_str()).collect();
        assert_eq!(names, ["earlier", "current"]);
        assert!(fresh.lead(input("next")).images.is_empty());
        let mut resumed = SessionContextDue::for_spawn(Some("sid"), Some(&block));
        assert!(resumed.lead(input("go")).images.is_empty());
    }

    /// A slash command goes verbatim and passes the block to the next input,
    /// and an input the agent never took leaves it owed.
    #[test]
    fn the_block_waits_for_an_input_that_takes_it() {
        let mut due = SessionContextDue::for_spawn(None, Some(&"CTX".into()));
        assert_eq!(due.lead(input("/cost")).text, "/cost");
        let rejected = due.led(input("go"));
        assert_eq!(rejected.text, "CTX\n\ngo");
        let taken = due.led(input("again"));
        assert_eq!(taken.text, "CTX\n\nagain");
        due.delivered(&taken);
        assert_eq!(due.lead(input("later")).text, "later");
    }

    const HOME_CLAUDE: &str = "/home/u/.claude";

    fn default_pin(dir: &str) -> AccountPin {
        AccountPin::DefaultConfigDir {
            dir: dir.to_string(),
        }
    }

    fn explicit_pin(dir: &str) -> AccountPin {
        AccountPin::ExplicitConfigDir {
            dir: dir.to_string(),
        }
    }

    #[test]
    fn a_first_session_pins_what_it_ran_with() {
        assert_eq!(
            AccountPin::for_first_session(None, Some(HOME_CLAUDE.into())),
            Some(default_pin(HOME_CLAUDE)),
            "an unset CLAUDE_CONFIG_DIR is the default profile, not an explicit ~/.claude"
        );
        assert_eq!(
            AccountPin::for_first_session(Some(HOME_CLAUDE.into()), Some(HOME_CLAUDE.into())),
            Some(explicit_pin(HOME_CLAUDE)),
            "a variable set to the default path is still a set variable"
        );
        assert_eq!(AccountPin::for_first_session(None, None), None);
    }

    #[test]
    fn a_recorded_marker_is_final() {
        let live = Some("/home/u/.claude-personal");
        assert_eq!(
            AccountPin::from_recorded(HOME_CLAUDE.into(), Some(false), live, Some(HOME_CLAUDE)),
            default_pin(HOME_CLAUDE)
        );
        assert_eq!(
            AccountPin::from_recorded(HOME_CLAUDE.into(), Some(true), None, Some(HOME_CLAUDE)),
            explicit_pin(HOME_CLAUDE)
        );
    }

    /// Rows written before the marker stored `$HOME/.claude` for an unset
    /// variable. Reading them as explicit is the "Please run /login" bug.
    #[test]
    fn a_legacy_default_path_is_the_default_profile_unless_the_live_env_sets_it() {
        for (live, expected) in [
            (None, default_pin(HOME_CLAUDE)),
            (Some("/home/u/.claude-personal"), default_pin(HOME_CLAUDE)),
            (Some(HOME_CLAUDE), explicit_pin(HOME_CLAUDE)),
        ] {
            assert_eq!(
                AccountPin::from_recorded(HOME_CLAUDE.into(), None, live, Some(HOME_CLAUDE)),
                expected,
                "live CLAUDE_CONFIG_DIR = {live:?}"
            );
        }
    }

    #[test]
    fn a_legacy_non_default_path_was_always_explicit() {
        let dir = "/home/u/.claude-personal";
        assert_eq!(
            AccountPin::from_recorded(dir.into(), None, None, Some(HOME_CLAUDE)),
            explicit_pin(dir)
        );
        assert_eq!(
            AccountPin::from_recorded(dir.into(), None, None, None),
            explicit_pin(dir),
            "with no $HOME there is no default path to confuse it with"
        );
    }

    #[test]
    fn coding_agent_as_str_matches_serde_wire_values() {
        // The DB column, event payloads, and HTTP bodies must share one root —
        // as_str() and serde's kebab-case rename are the same contract.
        for agent in CodingAgent::ALL {
            let wire = serde_json::to_value(agent).unwrap();
            assert_eq!(wire, serde_json::Value::String(agent.as_str().to_string()));
            assert_eq!(CodingAgent::parse(agent.as_str()), Some(agent));
        }
    }
}
