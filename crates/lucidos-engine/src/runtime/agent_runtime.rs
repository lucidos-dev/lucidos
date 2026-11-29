//! Pluggable coding-agent runtime layer.
//!
//! `AgentRuntime` wraps a CLI coding agent (Claude Code, Codex, …) behind a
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

pub use lucidos_core::runtime::{
    forwards_verbatim, AgentEvent, AgentExitFacts, AgentInput, AgentPermissionRequest,
    CodexUsageSnapshot, CodingAgent, ControlRequest, InputWithdrawal, McpServerStatus,
    SessionContextBlock, WithdrawRequest,
};

pub use crate::llm::coding_agent_models::AccountPin;

pub const CC_PERMISSION_PROMPT_TOOL: &str = "mcp__lucidos_perm__approve";
pub const CC_MCP_ASK_USER_QUESTION_TOOL: &str = "mcp__lucidos_perm__ask_user_question";
pub const CC_NATIVE_ASK_USER_QUESTION_TOOL: &str = "AskUserQuestion";
pub const CODEX_ASK_USER_QUESTION_TOOL: &str = "mcp__lucidos__ask_user_question";
pub const UNREQUESTED_INTERRUPT_ERROR: &str =
    "Codex interrupted this turn. Lucidos did not ask for it. The work is incomplete.";

/// Parameters for spawning an agent. Borrowed for the duration of `spawn`.
#[derive(Clone)]
pub struct SpawnArgs<'a> {
    pub worktree_path: &'a Path,
    /// Which repo the session edits. Decides who owns the lucidos-cli skill
    /// file (see `lucidos_cli::place_lucidos_cli_skill`). Codex ignores it.
    pub coding_agent_kind: crate::engine::thread_events::CodingAgentKind,
    /// Forwarded as `LUCIDOS_WORKSPACE` so subprocess tooling (e.g. the
    /// `lucidos` CLI) can resolve back to the right engine.
    pub workspace_path: &'a Path,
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
    /// `"example-repo"`, `"Lucidos"`). Forwarded as `LUCIDOS_REPO` so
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
    /// `EnvironmentVariableStore::env_pairs`). Applied FIRST in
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
    /// leaves the env untouched and so establishes the pin. Codex ignores it.
    /// See `lookup_pinned_cc_config_dir`.
    pub account_pin: Option<&'a AccountPin>,
    /// User-configured absolute path to this agent's CLI binary — the
    /// `coding_agent_claude_path` / `coding_agent_codex_path` preference for
    /// the backend being spawned, resolved by the spawn orchestration.
    ///
    /// `Some` wins over every probe/PATH lookup, and a path that doesn't
    /// resolve to an executable file FAILS the spawn with an error naming the
    /// preference — a typo must surface, never silently fall back (see
    /// `spawn_env::resolve_binary_override`). `None` (unset — every install
    /// before the preference existed) keeps the probe → PATH auto-detection.
    pub binary_override: Option<&'a str>,
    /// The `coding_agent_claude_permission_mode` preference, verbatim, resolved
    /// by `claude_code::resolve_permission_mode` at the point of use.
    ///
    /// Claude Code only. Its CLI `--permission-mode` outranks every settings
    /// file, so a user cannot pick a mode any other way. `None`, and anything
    /// the resolver does not recognise, means `acceptEdits`: the mode every
    /// session ran before the preference existed. Codex has no equivalent and
    /// ignores this field, as it ignores `account_pin`.
    pub permission_mode: Option<&'a str>,
    /// Directories the repo's own Claude Code settings grant outside the repo,
    /// resolved against the main checkout by
    /// `engine::repo_directory_grants::resolve`. Each becomes one
    /// `--add-dir`. Claude Code only: Codex does not read those settings.
    pub additional_directories: &'a [PathBuf],
    /// The auto-compact trial's setting for this spawn, from
    /// `engine::auto_compact_trial::resolve`. `None` when the trial is off.
    /// Claude Code only: Codex compacts on its own terms and ignores it.
    pub auto_compact: Option<crate::engine::auto_compact_trial::AutoCompactSetting>,
    /// True when the first input is a cache keep-alive nudge, which the
    /// runtime sends verbatim. Codex ignores it.
    pub keep_alive: bool,
    /// The agent run marker the spawn stamps, and what the driver's end does
    /// with the processes carrying it (ADR 0391, 0478).
    pub agent_run: super::agent_run_marker::AgentRun,
    /// The OS sandbox the agent process runs in, resolved by the spawn
    /// orchestration, which holds the pool (ADR 0645).
    pub sandbox: super::agent_sandbox::Sandbox,
}

impl SpawnArgs<'_> {
    /// The session context this spawn owes its first input.
    pub fn owed_session_context(&self) -> SessionContextDue {
        SessionContextDue::for_spawn(self.resume_session_id, self.session_context)
    }
}

impl SpawnArgs<'_> {
    /// The notes reminder this spawn owes its first input, if any.
    pub fn owed_notes_reminder(&self) -> NotesReminderDue {
        let mut due = NotesReminderDue::for_spawn(self.resume_session_id, self.model);
        if self.keep_alive {
            due.skip_first_input();
        }
        due
    }
}

/// What a driver still owes its agent about whether its notes reach the user.
/// A resumed session on a model that starts hidden owes a reset, because its
/// transcript may hold an earlier promotion. The first note that arrives owes
/// a promotion in its place. Like [`SessionContextDue`], it leads the next
/// input that takes a prefix.
#[derive(Debug, Default)]
pub struct NotesReminderDue {
    owed: Option<&'static str>,
    /// The input that carried the last reminder, until the agent reads it.
    carried: Option<(uuid::Uuid, &'static str)>,
    skip_first_input: bool,
}

impl NotesReminderDue {
    pub fn for_spawn(resume_session_id: Option<&str>, model: Option<&str>) -> Self {
        use super::claude_code_notes::{notes_visibility, NotesVisibility};
        match (resume_session_id, notes_visibility(model)) {
            (Some(_), NotesVisibility::Hidden) => Self {
                owed: Some(crate::runtime::agent_notes::NOTES_HIDDEN_AGAIN_REMINDER),
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    /// The first input goes verbatim, as a keep-alive nudge must.
    pub fn skip_first_input(&mut self) {
        self.skip_first_input = true;
    }

    /// The first note arrived. A reset owed now is stale, so this replaces it.
    pub fn promoted(&mut self) {
        self.owed = Some(crate::runtime::agent_notes::NOTES_NOW_SHOWN_REMINDER);
        self.carried = None;
    }

    /// The agent dropped `input_uuid`. Its reminder is owed again, unless a
    /// newer one is owed already.
    pub fn withdrawn(&mut self, input_uuid: uuid::Uuid) {
        if let Some((uuid, reminder)) = self.carried {
            if uuid == input_uuid {
                self.carried = None;
                self.owed.get_or_insert(reminder);
            }
        }
    }

    /// `input` behind the reminder when one is owed and `input` takes a
    /// prefix. A verbatim input, such as a slash command, passes it on.
    pub fn lead(&mut self, mut input: AgentInput) -> AgentInput {
        if std::mem::take(&mut self.skip_first_input) || forwards_verbatim(&input.text) {
            return input;
        }
        if let Some(reminder) = self.owed.take() {
            input.text = if input.text.is_empty() {
                reminder.to_string()
            } else {
                format!("{reminder}\n\n{}", input.text)
            };
            self.carried = Some((input.uuid, reminder));
        }
        input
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
    /// The copy's usage, summed over its turns. `None` when it reported none.
    pub usage: Option<crate::engine::ApiUsage>,
    /// The model the copy's init line named.
    pub model: Option<String>,
    /// Billing evidence from this copy's process, independent of its model.
    pub billing: super::billing_provider::BillingAttribution,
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
    /// for backends whose permissions flow out-of-band (Claude Code's MCP
    /// HTTP path, the Codex exec driver's sandbox-only model).
    pub permission_rx: Option<mpsc::UnboundedReceiver<AgentPermissionRequest>>,
    /// Withdraws (see [`WithdrawRequest`]).
    pub withdraw_tx: mpsc::UnboundedSender<WithdrawRequest>,
}

#[async_trait]
pub trait AgentRuntime: Send + Sync {
    fn kind(&self) -> CodingAgent;

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>>;
}

#[cfg(test)]
mod tests {
    use super::{
        AccountPin, AgentInput, CodingAgent, NotesReminderDue, SessionContextBlock,
        SessionContextDue,
    };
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

    /// A resumed session on a model that starts hidden owes a reset. A fresh
    /// one, or one on a model that starts shown, owes nothing.
    #[test]
    fn only_a_resumed_hidden_session_owes_a_notes_reset() {
        let hidden = Some("claude-opus-5-5");
        let mut fresh = NotesReminderDue::for_spawn(None, hidden);
        assert_eq!(fresh.lead(input("go")).text, "go");
        let mut shown = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5"));
        assert_eq!(shown.lead(input("go")).text, "go");
        let mut resumed = NotesReminderDue::for_spawn(Some("sid"), hidden);
        let led = resumed.lead(input("go")).text;
        assert!(
            led.starts_with("<system-reminder>") && led.ends_with("\n\ngo"),
            "{led}"
        );
        assert_eq!(resumed.lead(input("next")).text, "next");
    }

    /// The reminder never rides a verbatim input, and a note that arrives
    /// replaces a reset that is still owed.
    #[test]
    fn a_promotion_replaces_the_reset_and_skips_verbatim_inputs() {
        let mut due = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5-5"));
        due.promoted();
        assert_eq!(due.lead(input("/cost")).text, "/cost");
        let led = due.lead(input("go")).text;
        assert!(led.contains("now reach the user"), "{led}");
        assert!(!led.contains("hidden again"), "{led}");
        assert_eq!(due.lead(input("next")).text, "next");
    }

    /// A keep-alive nudge goes verbatim, so the reset waits for the next input.
    #[test]
    fn a_keep_alive_spawn_passes_the_reset_on() {
        let mut due = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5-5"));
        due.skip_first_input();
        assert_eq!(due.lead(input("keep warm")).text, "keep warm");
        let led = due.lead(input("go")).text;
        assert!(led.contains("hidden again"), "{led}");
    }

    /// An input the agent dropped gives its reminder back, and only that one.
    #[test]
    fn a_withdrawn_input_gives_its_reminder_back() {
        let mut due = NotesReminderDue::default();
        due.promoted();
        let carrier = due.lead(input("go"));
        due.withdrawn(uuid::Uuid::new_v4());
        assert_eq!(due.lead(input("other")).text, "other");
        due.withdrawn(carrier.uuid);
        let led = due.lead(input("again")).text;
        assert!(led.contains("now reach the user"), "{led}");
    }

    /// A promotion owed since the withdrawn input stays owed, and wins.
    #[test]
    fn a_withdraw_never_brings_back_a_superseded_reset() {
        let mut due = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5-5"));
        let carrier = due.lead(input("go"));
        due.promoted();
        due.withdrawn(carrier.uuid);
        let led = due.lead(input("again")).text;
        assert!(led.contains("now reach the user"), "{led}");
        assert_eq!(due.lead(input("next")).text, "next");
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
