//! Engine-tier ports, zero-state handles, shared pure types, and stateless
//! read helpers for `lucidos-event-wait` (Wave C).

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, oneshot, Notify};
use uuid::Uuid;

use crate::core::event_subscription::{is_subscribable, matchable_payload, EventSubscription};
use crate::core::shell::TaskOutcome;
use crate::core::InheritedSecrets;
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::question_park_sql::{engine_raised_card_sql, CARD_EVENT_TYPES_SQL};
use crate::engine::thread_events::{
    agent_thread_actor, AnswerKind, BackgroundWaitTiming, CacheKeepAliveNotKeptReason,
    CacheKeepAliveStatus, EventChannel, EventMeta, EventWaitCancelCause, MessageOrigin,
    ThreadEvent, WakeBucket, WakeSource,
};
use crate::engine::{InjectedPrompt, InputPosition, LucidosEngine, PreEmittedOrigin};
use crate::llm::prefill::PrefillPair;
use crate::runtime::agent_sandbox::Sandbox;

// Re-exports for `lucidos-event-wait` so it does not require extra Cargo deps.
pub use chrono_tz::Tz;
pub use lucidos_build_slot::ENV_WAIT_SOCKET;

pub use crate::core::event_subscription::limits::MAX_TIMEOUT_SECS;
pub use crate::engine::thread_events::composer_submission;
pub use crate::llm::tools::{
    BASH_OUTPUT_MAX_WAIT_SECS, EXPECT_WAKE_MINUTES_ARG, EXPECT_WAKE_REASON_ARG,
};
pub use lucidos_core::engine::thread_events::queue::{
    truncate_summary, CapacityPolicy, OverflowPolicy, ThreadQueueKind, ThreadQueueRequest,
    DEFAULT_MAX_CONCURRENT_CHILDREN_PER_THREAD, DEFAULT_MAX_EVENT_TRIGGER_DEPTH,
};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const EVENT_WAIT_UNREGISTERED: &str = "Event-wait service is not registered";

pub const MAX_LIVE_WAITS_PER_THREAD: usize = 25;
pub const DEADLINE_SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// INVARIANT: How long teardown waits for ALL killed children to be reaped.
///
/// The watchdog SIGKILLs, awaits the child, and joins drain readers under a 2 s
/// budget. Shutdown is force-killed at 15 s and coding-agent drain uses up to
/// 10 s, so keep this budget tight rather than generous.
pub const REAP_WAIT: Duration = Duration::from_secs(3);

// ---------------------------------------------------------------------------
// question_flushes
// ---------------------------------------------------------------------------

/// INVARIANT: Starts every question id the MCP ask tool mints (`mcp_permission_server.rs`
/// in the CLI). The stream never carries such an id.
pub const MCP_ASK_ID_PREFIX: &str = "codex-q-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardAsk {
    ToolUse(String),
    /// INVARIANT: The session's n-th MCP ask, counting from 1. Each MCP question tool
    /// use makes exactly one ask, so it pairs with the n-th one flushed.
    McpAsk(u64),
}

/// INVARIANT: The question tool uses a coding-agent session loop has handled, each after
/// it persisted the text written before it. A card's gate waits here for its
/// own tool use before checking the gate or emitting `UserQuestionAsked`. One
/// per session, ephemeral: a restart ends the loop and every waiter with it.
#[derive(Debug, Default)]
pub struct QuestionFlushes {
    state: StdMutex<Flushed>,
    changed: Notify,
}

#[derive(Debug, Default)]
struct Flushed {
    hook_tool_uses: HashSet<String>,
    mcp_flushed: u64,
    mcp_asks: std::collections::HashMap<String, u64>,
    loop_ended: bool,
}

/// The question tools whose card request carries the id of its own tool use.
const ASKS_UNDER_ITS_TOOL_USE: [&str; 2] = [
    crate::runtime::CC_NATIVE_ASK_USER_QUESTION_TOOL,
    crate::runtime::AGENT_ASK_USER_QUESTION_TOOL,
];

impl QuestionFlushes {
    pub fn flushed(&self, tool_use_id: &str, name: &str, input: &Value) {
        self.update(|state| {
            if ASKS_UNDER_ITS_TOOL_USE.contains(&name) {
                state.hook_tool_uses.insert(tool_use_id.to_string());
            } else if mcp_ask_is_sent(input) {
                state.mcp_flushed += 1;
            }
        });
    }

    pub fn loop_ended(&self) {
        self.update(|state| state.loop_ended = true);
    }

    fn update(&self, change: impl FnOnce(&mut Flushed)) {
        change(&mut self.lock());
        self.changed.notify_waiters();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Flushed> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// INVARIANT: An MCP ask takes one ordinal per tool use, including its retries.
    pub fn ask(&self, tool_use_id: &str) -> CardAsk {
        if !tool_use_id.starts_with(MCP_ASK_ID_PREFIX) {
            return CardAsk::ToolUse(tool_use_id.to_string());
        }
        let mut state = self.lock();
        let next = state.mcp_asks.len() as u64 + 1;
        CardAsk::McpAsk(
            *state
                .mcp_asks
                .entry(tool_use_id.to_string())
                .or_insert(next),
        )
    }

    pub async fn wait_for(&self, ask: CardAsk) {
        loop {
            // INVARIANT: Registered before the check, so a flush between the two wakes it.
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_flushed(&ask) {
                return;
            }
            changed.await;
        }
    }

    fn is_flushed(&self, ask: &CardAsk) -> bool {
        let state = self.lock();
        state.loop_ended
            || match ask {
                CardAsk::ToolUse(id) => state.hook_tool_uses.contains(id),
                CardAsk::McpAsk(n) => state.mcp_flushed >= *n,
            }
    }
}

/// INVARIANT: Whether the MCP ask tool posts this call to the engine. It
/// refuses one with no question before asking, so that call takes no ordinal.
fn mcp_ask_is_sent(input: &Value) -> bool {
    input
        .get("question")
        .and_then(|q| q.as_str())
        .is_some_and(|q| !q.trim().is_empty())
}

pub struct LoopEndsFlushes(pub Arc<QuestionFlushes>);

impl Drop for LoopEndsFlushes {
    fn drop(&mut self) {
        self.0.loop_ended();
    }
}

// ---------------------------------------------------------------------------
// expected_wake
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ExpectedWake {
    pub at: DateTime<Utc>,
    pub distribution: Vec<WakeBucket>,
    pub source: WakeSource,
    pub reason: String,
}

impl ExpectedWake {
    pub fn stated(in_secs: f64, reason: &str, now: DateTime<Utc>) -> Result<Self, String> {
        if !(in_secs >= 1.0 && in_secs <= MAX_TIMEOUT_SECS as f64) {
            return Err(format!(
                "Error: the expected wake must be 1 second to 24 hours away, got {in_secs} \
                 seconds. Past 24 hours no event wait is still armed."
            ));
        }
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(
                "Error: the expected wake needs a reason: what you wait for, and why it \
                 should come by then (\"the release build, about 20 minutes per run\")."
                    .to_string(),
            );
        }
        Ok(Self {
            at: now + chrono::Duration::milliseconds((in_secs * 1000.0).round() as i64),
            distribution: Vec::new(),
            source: WakeSource::Agent,
            reason: reason.to_string(),
        })
    }

    pub fn from_tool_args(args: &Value, now: DateTime<Utc>) -> Result<Self, String> {
        let minutes = args[EXPECT_WAKE_MINUTES_ARG].as_f64().ok_or_else(|| {
            format!(
                "Error: expect_wake needs `{EXPECT_WAKE_MINUTES_ARG}`: how many minutes from \
                 now you expect this thread to wake."
            )
        })?;
        let reason = args[EXPECT_WAKE_REASON_ARG].as_str().unwrap_or_default();
        Self::stated(minutes * 60.0, reason, now)
    }

    fn event(self) -> ThreadEvent {
        ThreadEvent::WakeExpected {
            at: self.at,
            distribution: self.distribution,
            source: self.source,
            reason: self.reason,
        }
    }

    pub fn ack(&self, now: DateTime<Utc>) -> String {
        format!(
            "Recorded: you expect to wake in {}. While the keep-alive is on, it keeps the \
             prompt cache warm until then when that costs clearly less than one reread. A \
             later statement replaces this one.",
            describe_span((self.at - now).num_seconds() as f64),
        )
    }
}

pub fn describe_span(secs: f64) -> String {
    let minutes = (secs / 60.0).round().max(1.0) as i64;
    if minutes < 60 {
        format!("about {minutes} min")
    } else if minutes % 60 == 0 {
        format!("about {} h", minutes / 60)
    } else {
        format!("about {} h {} min", minutes / 60, minutes % 60)
    }
}

pub async fn record_agent_expected_wake(
    bus: &EventBus,
    thread_id: Uuid,
    wake: ExpectedWake,
) -> Result<(), BoxError> {
    record_expected_wake(bus, thread_id, wake, Some(agent_thread_actor(thread_id))).await
}

pub async fn record_expected_wake(
    bus: &EventBus,
    thread_id: Uuid,
    wake: ExpectedWake,
    actor: Option<MessageOrigin>,
) -> Result<(), BoxError> {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: wake.event(),
        meta: EventMeta::with_actor(actor),
    })
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// held_deliveries
// ---------------------------------------------------------------------------

const CHILD_REPORT: &str = "ChildThreadCompleted";

/// INVARIANT: Whether an incoming chat-lane re-entry must wait for the open
/// question's answer instead of starting a turn.
///
/// Requires a wait re-entry or child-report engine re-entry, no live turn, and
/// an active question. Unreadable anchors or questions read as not held so
/// deliveries are never lost.
pub async fn delivery_is_held(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    pre_emitted_origin: Option<PreEmittedOrigin>,
    has_live_turn: bool,
) -> bool {
    if has_live_turn {
        return false;
    }
    let is_delivery = match pre_emitted_origin {
        Some(PreEmittedOrigin::WaitReentry(_)) => true,
        Some(PreEmittedOrigin::EngineReentry(anchor)) => anchor_is_child_report(pool, anchor).await,
        Some(PreEmittedOrigin::Message(_) | PreEmittedOrigin::KeepAlive(_)) | None => false,
    };
    is_delivery
        && lookup_active_question_tool_use_id(pool, thread_id)
            .await
            .is_some()
}

pub async fn anchor_is_child_report(pool: &sqlx::PgPool, anchor: Uuid) -> bool {
    match sqlx::query_scalar::<_, String>("SELECT event_type FROM events WHERE id = $1")
        .bind(anchor)
        .fetch_optional(pool)
        .await
    {
        Ok(event_type) => event_type.as_deref() == Some(CHILD_REPORT),
        Err(e) => {
            log_legacy!(
                "[HeldDeliveries] anchor {} unreadable, running the re-entry: {}",
                anchor,
                e
            );
            false
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct HeldDeliveries {
    pub wait_texts: Vec<String>,
    pub child_reports: usize,
}

/// INVARIANT: Deliveries held since the question `$2` was asked on thread
/// `$1`, oldest first.
///
/// A delivery is held when it follows the question with no later turn activity.
/// Only `emit_resolution` writes an agent-mode `PromptInjected` without
/// `injected_message_id`; a live turn's acknowledgement names the injected id.
const HELD_DELIVERIES_SQL: &str = "\
SELECT e.event_type, e.payload->>'text' \
  FROM events e \
 WHERE e.aggregate = 'thread' \
   AND e.aggregate_id = $1 \
   AND e.sequence > ( \
         SELECT q.sequence FROM events q \
          WHERE q.aggregate = 'thread' AND q.aggregate_id = $1 \
            AND q.event_type = 'UserQuestionAsked' \
            AND q.payload->>'tool_use_id' = $2 \
          ORDER BY q.sequence LIMIT 1) \
   AND ( e.event_type = 'ChildThreadCompleted' \
         OR ( e.event_type = 'PromptInjected' \
              AND e.payload->>'mode' = 'agent' \
              AND NOT e.payload ? 'injected_message_id' ) ) \
   AND NOT EXISTS ( \
         SELECT 1 FROM events t \
          WHERE t.aggregate = 'thread' AND t.aggregate_id = $1 \
            AND t.sequence > e.sequence \
            AND t.event_type = ANY($3) ) \
 ORDER BY e.sequence";

/// INVARIANT: Read the deliveries held behind the question the user just
/// answered.
///
/// Call before the resume writes any turn activity, or the answer's own
/// `ToolResult` marks every delivery consumed. An unreadable store yields an
/// empty list so the resume still runs.
pub async fn held_deliveries(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    first_question_tool_use_id: &str,
) -> HeldDeliveries {
    let rows: Vec<(String, Option<String>)> = match sqlx::query_as(HELD_DELIVERIES_SQL)
        .bind(thread_id.to_string())
        .bind(first_question_tool_use_id)
        .bind(ThreadEvent::QUESTION_OVERTAKEN_EVENT_TYPES)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log_legacy!(
                "[HeldDeliveries] read failed for thread {}: {}. The resume carries no \
                 held wait delivery",
                thread_id,
                e
            );
            return HeldDeliveries::default();
        }
    };
    let mut held = HeldDeliveries::default();
    for (event_type, text) in rows {
        if event_type == CHILD_REPORT {
            held.child_reports += 1;
        } else {
            held.wait_texts.push(text.unwrap_or_default());
        }
    }
    held
}

pub fn resume_note_with_held_deliveries(note: &str, held: &HeldDeliveries) -> String {
    let mut parts = vec![note.to_string()];
    if !held.wait_texts.is_empty() || held.child_reports > 0 {
        parts.push(
            "These arrived while the question was open, and waited for the answer. \
             Handle them now."
                .to_string(),
        );
    }
    if held.child_reports > 0 {
        parts.push(format!(
            "Child thread reports waiting: {}. Each is in the history above.",
            held.child_reports
        ));
    }
    parts.extend(held.wait_texts.iter().cloned());
    parts.join("\n\n---\n\n")
}

// ---------------------------------------------------------------------------
// cc_question_wait
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct AnswerPayload {
    pub answers: Value,
}

// ---------------------------------------------------------------------------
// bash_background & bash_background_recovery pure types / helpers
// ---------------------------------------------------------------------------

const COMMAND_PREFIX_BYTES: usize = 200;

/// INVARIANT: Cut a command to what `BackgroundBashCompleted` carries.
///
/// Keep one helper so `bash_background_recovery` cannot panic on a multi-byte
/// UTF-8 boundary with a hand-written byte slice.
pub fn command_prefix(command: &str) -> String {
    command[..command.floor_char_boundary(COMMAND_PREFIX_BYTES)].to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionDelivery {
    EventWait,
    /// INVARIANT: The owner polls with `lucidos background-task wait`, so no
    /// engine wait arms while the owner's turn runs. Once the turn ends
    /// cleanly, nobody polls and the turn tail arms for it.
    Poll,
}

#[derive(Clone, Copy)]
pub enum TaskEnvironment<'a> {
    Live(&'a [(String, String)]),
    BashTool(&'a crate::core::shell::BashToolEnvironment),
}

#[derive(Clone, Copy)]
pub struct TaskCommand<'a> {
    pub command: &'a str,
    pub cwd: &'a Path,
    pub env: TaskEnvironment<'a>,
}

impl<'a> TaskCommand<'a> {
    pub fn live(command: &'a str, cwd: &'a Path, env: &'a [(String, String)]) -> Self {
        Self {
            command,
            cwd,
            env: TaskEnvironment::Live(env),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TaskSpec<'a> {
    pub timeout_secs: u64,
    /// INVARIANT: The agent's name for the work, shown on the wait.
    pub description: Option<&'a str>,
    pub delivery: CompletionDelivery,
    /// INVARIANT: The chat agent's tasks strip the engine's inherited secrets.
    /// A coding agent's tasks keep them, as its own shell does.
    pub inherited: InheritedSecrets<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadResult {
    pub task_id: String,
    pub description: Option<String>,
    /// INVARIANT: Redacted and cut by [`command_prefix`]: safe to show the user.
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningTaskHandle {
    pub task_id: String,
    pub description: Option<String>,
    /// INVARIANT: Redacted and cut by [`command_prefix`]: safe to show the user.
    pub command: String,
    /// INVARIANT: When the watchdog kills the child if it has not exited. A
    /// wait armed past this instant cannot be outlived by the task.
    pub watchdog_deadline: DateTime<Utc>,
    pub queued_for_build_slot: bool,
    /// INVARIANT: A stop was already requested, so the engine must not arm a
    /// wait for it or let its killed completion re-open the stopping thread.
    pub stop_requested: bool,
    /// INVARIANT: The owner polls for this task's result, so no engine wait
    /// arms for it mid-turn.
    pub polled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProgress {
    pub what: String,
    pub running_secs: i64,
    pub latest_output: String,
}

/// INVARIANT: One task teardown must record, as handed over at shutdown.
///
/// Includes tasks an earlier `bash_kill` ended that still need a completion
/// event before exit. Carries only identifiers because no outcome exists yet.
#[derive(Debug, Clone)]
pub struct TeardownTask {
    pub thread_id: Uuid,
    pub task_id: String,
}

/// INVARIANT: Final state of a completed task for `BackgroundBashCompleted`.
///
/// Owned so callers emit without holding the registry lock, and deliberately
/// non-evicting so concurrent drains still read final output. The `*_dropped`
/// counts are lifetime totals, not per-window drain counts.
#[derive(Debug, Clone)]
pub struct CompletionRecord {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub command: String,
    /// INVARIANT: A finished task always has an outcome written in the same
    /// locked block as `finished_at`; unknown statuses render as words, never 0.
    pub outcome: TaskOutcome,
    pub timed_out: bool,
    pub killed: bool,
    /// INVARIANT: The engine's own shutdown ended this task. Derived by the
    /// same ending function persisted rows use so in-memory and DB drains agree.
    pub abandoned: bool,
    pub stdout: String,
    pub stdout_dropped: usize,
    pub stderr: String,
    pub stderr_dropped: usize,
}

#[derive(Debug, Clone)]
pub struct OutputSnapshot {
    pub stdout: String,
    pub stderr: String,
    pub stdout_dropped: usize,
    pub stderr_dropped: usize,
    pub outcome: Option<TaskOutcome>,
    pub finished: bool,
    pub timed_out: bool,
    pub killed: bool,
    pub abandoned: bool,
    pub elapsed_secs: i64,
}

pub fn finalize_drain(text: &str, already_dropped: usize) -> String {
    let sanitized = crate::core::sanitize_for_jsonb(text);
    truncate_output_tail(
        &sanitized,
        crate::core::shell::MAX_OUTPUT_BYTES,
        already_dropped,
    )
}

pub fn truncate_output_tail(s: &str, max: usize, already_dropped: usize) -> String {
    if s.len() <= max && already_dropped == 0 {
        return s.to_string();
    }
    let start = if s.len() > max {
        s.ceil_char_boundary(s.len() - max)
    } else {
        0
    };
    format!(
        "[truncated — {} earlier bytes dropped, showing the most recent {} of {} total]\n...{}",
        already_dropped + start,
        s.len() - start,
        already_dropped + s.len(),
        &s[start..]
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbandonedTask {
    pub thread_id: Uuid,
    pub task_id: String,
    pub command: String,
    pub started_at: DateTime<Utc>,
}

/// INVARIANT: What `stderr` says on a completion the BOOT sweep wrote.
///
/// It does not claim the child is dead. After a crash no destructor ran, so
/// reparented children may still run; telling an agent nothing runs would risk
/// duplicate releases.
pub const ENGINE_CRASHED_NOTE: &str =
    "[the engine stopped while this task was running, so no exit status was ever reaped and \
     the output was lost with the process. The child may or may not have outlived it: check \
     before starting the same work again]";

/// INVARIANT: What `stderr` says on a completion the TEARDOWN wrote.
///
/// Teardown killed the process group and waited for reap, so captured output is
/// complete. It still stops short of claiming nothing runs because detached
/// processes (such as `setsid` or browsers) survive group kills.
pub const ENGINE_STOPPED_NOTE: &str = "[the engine was shutting down, so it killed this task and \
                                   every process in its group. The work did not finish. A \
                                   process that detached into its own session may still be \
                                   running: check before starting the same work again]";

/// INVARIANT: Tasks with `BackgroundBashStarted` and no `BackgroundBashCompleted`.
///
/// Unbounded in time, deliberately: bounding to `timeout_secs` leaves tasks
/// unsettled if the engine is down past their deadline. `s.aggregate = 'thread'`
/// is load-bearing because domain events have non-UUID `aggregate_id` values.
const ABANDONED_TASKS_SQL: &str = "\
    WITH completions AS MATERIALIZED ( \
        SELECT aggregate_id, payload->>'task_id' AS task_id \
        FROM events \
        WHERE aggregate = 'thread' AND event_type = 'BackgroundBashCompleted' \
    ) \
    SELECT s.aggregate_id::uuid, \
           s.payload->>'task_id', \
           COALESCE(s.payload->>'command', ''), \
           s.payload->>'started_at', \
           s.created \
    FROM events s \
    JOIN thread_summaries t ON t.thread_id = s.aggregate_id::uuid \
    WHERE s.aggregate = 'thread' \
      AND s.event_type = 'BackgroundBashStarted' \
      AND s.payload->>'task_id' IS NOT NULL \
      AND t.state IS DISTINCT FROM 'discarded' \
      AND NOT EXISTS ( \
          SELECT 1 FROM completions c \
          WHERE c.aggregate_id = s.aggregate_id \
            AND c.task_id = s.payload->>'task_id' \
      ) \
    ORDER BY s.sequence";

type AbandonedRow = (Uuid, String, String, Option<String>, DateTime<Utc>);

pub async fn abandoned_background_tasks(
    pool: &sqlx::PgPool,
) -> Result<Vec<AbandonedTask>, BoxError> {
    let rows: Vec<AbandonedRow> = sqlx::query_as(ABANDONED_TASKS_SQL).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(
            |(thread_id, task_id, command, started_at, created)| AbandonedTask {
                thread_id,
                task_id,
                command: command_prefix(&command),
                started_at: started_at
                    .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                    .unwrap_or(created),
            },
        )
        .collect())
}

pub async fn task_start_time(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    task_id: &str,
) -> Result<Option<DateTime<Utc>>, BoxError> {
    let row: Option<(Option<String>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT payload->>'started_at', created FROM events \
         WHERE aggregate = 'thread' \
           AND event_type = 'BackgroundBashStarted' \
           AND aggregate_id = $1 \
           AND payload->>'task_id' = $2 \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id.to_string())
    .bind(task_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(started_at, created)| {
        started_at
            .and_then(|s| s.parse::<DateTime<Utc>>().ok())
            .unwrap_or(created)
    }))
}

pub fn with_note(stderr: String, note: &str) -> String {
    if stderr.is_empty() {
        note.to_string()
    } else {
        format!("{stderr}\n{note}")
    }
}

pub fn completion_event(task_id: String, record: CompletionRecord) -> ThreadEvent {
    let stderr = finalize_drain(&record.stderr, record.stderr_dropped);
    let outcome = record.outcome.as_reported(record.abandoned);
    ThreadEvent::BackgroundBashCompleted {
        task_id,
        command: record.command,
        exit_code: outcome.exit_code(),
        signal: outcome.signal(),
        stdout: finalize_drain(&record.stdout, record.stdout_dropped),
        stderr: if record.abandoned {
            with_note(stderr, ENGINE_STOPPED_NOTE)
        } else {
            stderr
        },
        started_at: record.started_at,
        finished_at: record.finished_at,
        timed_out: record.timed_out,
        killed: record.killed,
        abandoned: record.abandoned,
    }
}

// ---------------------------------------------------------------------------
// thread_queue pure types / helpers
// ---------------------------------------------------------------------------

pub struct SubmitOutcome {
    pub entry_id: Uuid,
    pub admitted: bool,
    pub position: usize,
    /// INVARIANT: `true` when admission coalesced the entry away because a cron
    /// fire was already active or queued. Off-schedule callers must check this,
    /// since `admitted: false, position: 0` otherwise looks queued.
    pub coalesced: bool,
    pub completion: oneshot::Receiver<()>,
}

pub struct UserSlotGuard {
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl UserSlotGuard {
    pub fn new(on_drop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_drop: Some(Box::new(on_drop)),
        }
    }

    pub fn noop() -> Self {
        Self { on_drop: None }
    }
}

impl Drop for UserSlotGuard {
    fn drop(&mut self) {
        // INVARIANT: Slot release is async while Drop is sync, so the callback
        // hands cleanup to a detached task. Reservations live only in memory.
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

/// Queue entries that may not start while this lives. Dropping it discards the
/// ones whose `thread_queue` row is gone and lets the rest start.
pub struct WithheldEntries {
    _release: UserSlotGuard,
}

impl WithheldEntries {
    pub fn new(on_release: impl FnOnce() + Send + 'static) -> Self {
        Self {
            _release: UserSlotGuard::new(on_release),
        }
    }

    pub fn none() -> Self {
        Self {
            _release: UserSlotGuard::noop(),
        }
    }
}

pub struct UserQueueEntry {
    pub id: Uuid,
    pub thread_id: Uuid,
    pub summary: String,
    pub status: &'static str,
    pub queued_at: DateTime<Utc>,
    pub admitted_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct ThreadQueueEntryView {
    pub id: Uuid,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Uuid>,
    pub summary: String,
    pub status: String,
    pub queued_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admitted_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct ThreadQueueSnapshot {
    pub entries: Vec<ThreadQueueEntryView>,
    pub policy: CapacityPolicy,
}

pub struct ExecutableEntry {
    pub id: Uuid,
    pub request: ThreadQueueRequest,
}

pub fn resolve_message_images(
    workspace_path: &Path,
    hashes: &[String],
) -> Result<Option<Vec<crate::engine::types::ChatImage>>, BoxError> {
    use crate::core::blobs::{compute_hash, resolve_blob, sniff_image_mime, stored_mime_matches};
    use base64::Engine as _;

    if hashes.is_empty() {
        return Ok(None);
    }
    let images = hashes
        .iter()
        .map(|hash| {
            let blob = resolve_blob(workspace_path, hash)
                .ok_or_else(|| format!("Image {hash} is missing; the message was not sent."))?;
            let bytes = blob.path.read()?;
            let Some(sniffed) = sniff_image_mime(&bytes) else {
                return Err(format!("Image {hash} is invalid; the message was not sent.").into());
            };
            if compute_hash(&bytes) != *hash || !stored_mime_matches(&blob.mime, sniffed) {
                return Err(format!("Image {hash} is invalid; the message was not sent.").into());
            }
            Ok(crate::engine::types::ChatImage {
                base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                mime_type: sniffed.to_string(),
            })
        })
        .collect::<Result<Vec<_>, BoxError>>()?;
    Ok(Some(images))
}

#[cfg(any(test, feature = "test-support"))]
pub fn decode_base64_for_test(input: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(input)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// event_wait pure types / helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LiveWait {
    pub wait_id: Uuid,
    pub thread_id: Uuid,
    pub tool_use_id: String,
    pub on: Vec<EventSubscription>,
    pub reason: String,
    pub armed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub background_timing: Option<BackgroundWaitTiming>,
    pub watermark: i64,
}

impl LiveWait {
    pub fn matched_index(&self, event_type: &str, payload: &Value) -> Option<usize> {
        if event_type == SystemEvent::SUB_THREAD_CARD_OPENED
            && payload
                .get("ancestor_thread_id")
                .and_then(Value::as_str)
                .and_then(|id| Uuid::parse_str(id).ok())
                != Some(self.thread_id)
        {
            return None;
        }
        self.on
            .iter()
            .position(|sub| sub.matches(event_type, payload))
    }

    pub fn matched_index_at(
        &self,
        event_type: &str,
        payload: &Value,
        sequence: Option<i64>,
    ) -> Option<usize> {
        if event_type == SystemEvent::SUB_THREAD_CARD_OPENED
            && sequence.is_none_or(|seq| seq <= self.watermark)
        {
            return None;
        }
        self.matched_index(event_type, payload)
    }

    pub fn watches(&self, event_type: &str) -> bool {
        self.on.iter().any(|sub| sub.matches_type(event_type))
    }
}

/// INVARIANT: Which waits a given event resolves, in registration order.
///
/// Pure so the matching rule is testable without a bus or database. Callers
/// must still win the one-shot `LiveWaits::take` race before acting.
pub fn waits_matching_at(
    waits: &[LiveWait],
    event_type: &str,
    payload: &Value,
    sequence: Option<i64>,
) -> Vec<(Uuid, usize)> {
    waits
        .iter()
        .filter_map(|w| {
            w.matched_index_at(event_type, payload, sequence)
                .map(|i| (w.wait_id, i))
        })
        .collect()
}

pub fn waits_matching_row(waits: &[LiveWait], row: &crate::core::EventRow) -> Vec<(Uuid, usize)> {
    waits_matching_at(
        waits,
        &row.event_type,
        &matchable_payload(&row.event_type, row.payload.clone(), row.thread_id),
        row.sequence,
    )
}

/// INVARIANT: Whether this bus event may reach the wait matcher at all.
///
/// Drops non-subscribable firehose events and the entire `EventWait*` family so
/// a wait can never satisfy itself, including legacy waits predating validation.
pub fn is_awaitable_event(event: &ThreadEvent) -> bool {
    if !is_subscribable(event) {
        return false;
    }
    !crate::core::event_subscription::EVENT_WAIT_EVENT_TYPES.contains(&event.event_type())
}

pub fn live_wait_from_payload(
    thread_id: Uuid,
    payload: &Value,
    sequence: i64,
    created: DateTime<Utc>,
) -> Option<LiveWait> {
    let wait_id = payload.get("wait_id")?.as_str()?.parse().ok()?;
    let tool_use_id = payload.get("tool_use_id")?.as_str()?.to_string();
    let on: Vec<EventSubscription> = serde_json::from_value(payload.get("on")?.clone()).ok()?;
    let reason = payload
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let expires_at = payload
        .get("expires_at")?
        .as_str()?
        .parse::<DateTime<Utc>>()
        .ok()?;
    let armed_at = payload
        .get("armed_at")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .unwrap_or(created);
    let watermark = payload
        .get("watermark")
        .and_then(|v| v.as_i64())
        .unwrap_or(sequence);
    Some(LiveWait {
        wait_id,
        thread_id,
        tool_use_id,
        on,
        reason,
        armed_at,
        expires_at,
        background_timing: payload
            .get("background_timing")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok()),
        watermark,
    })
}

pub async fn emit_cancel(
    bus: &EventBus,
    wait: &LiveWait,
    cause: EventWaitCancelCause,
    actor: Option<MessageOrigin>,
) -> Result<(), BoxError> {
    bus.emit(BusEvent::Thread {
        thread_id: wait.thread_id,
        event: ThreadEvent::EventWaitCanceled {
            wait_id: wait.wait_id,
            cause,
            on: wait.on.clone(),
            reason: wait.reason.clone(),
        },
        meta: EventMeta::with_actor(actor),
    })
    .await?
    .ok_or("[EventWait] EventWaitCanceled was not persisted")?;
    Ok(())
}

/// INVARIANT: Has a wait on `thread_id` already been delivered by one of
/// `event_ids`?
///
/// Persisted half of the child-completion stand-down gate. An unreadable store
/// returns `false` so callers wake the thread instead of risking silence.
pub async fn wait_delivery_names_any(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    event_ids: &[String],
) -> bool {
    match sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS ( \
             SELECT 1 FROM events d \
             WHERE d.aggregate = 'thread' \
               AND d.aggregate_id = $1 \
               AND d.event_type = 'EventWaitDelivered' \
               AND d.payload->>'event_id' = ANY($2) \
         )",
    )
    .bind(thread_id.to_string())
    .bind(event_ids)
    .fetch_one(pool)
    .await
    {
        Ok(delivered) => delivered,
        Err(e) => {
            log_legacy!(
                "[EventWait] Delivery probe failed for thread {}: {}. Answering no, \
                 so the caller wakes the thread",
                thread_id,
                e
            );
            false
        }
    }
}

pub fn expired_waits(waits: &[LiveWait], now: DateTime<Utc>) -> Vec<Uuid> {
    waits
        .iter()
        .filter(|w| w.expires_at <= now)
        .map(|w| w.wait_id)
        .collect()
}

#[derive(Debug, Clone)]
pub struct WaitReentry {
    /// INVARIANT: The already-persisted `PromptInjected` this re-entry anchors
    /// to. Never a fresh `MessageReceived`: nobody said anything.
    pub anchor_event_id: Uuid,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelWaitOutcome {
    Canceled,
    NotLive,
    EmitFailed,
}

#[derive(Debug, Clone)]
pub struct WaitReentryRequest {
    pub thread_id: Uuid,
    pub reentry: WaitReentry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventWaitView {
    pub wait_id: Uuid,
    pub on: Vec<EventSubscription>,
    pub subscription: String,
    pub reason: String,
    pub armed_at: DateTime<Utc>,
    pub armed_ago: String,
    pub expires_at: DateTime<Utc>,
    pub expires_in: String,
}

pub enum CancelEventWaitOutcome {
    Stopped(String),
    Refused(String),
}

#[derive(Debug, Serialize)]
pub struct PendingCardPage {
    pub wait_id: Uuid,
    pub cards: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<i64>,
}

impl PendingCardPage {
    pub fn tool_text(&self) -> String {
        if self.cards.is_empty() {
            return "No matching sub-thread cards are still open in this report.".into();
        }
        let mut text = format!(
            "Matching sub-thread cards that were already open when this wait armed. Read or answer each card in its source thread.\n{}",
            serde_json::to_string(&self.cards).expect("JSON values serialize"),
        );
        if let Some(after) = self.next_after {
            text.push_str(&format!(
                "\nMore cards are available. Call list_event_waits with {{\"wait_id\":\"{}\",\"after\":{after}}} for the next page.",
                self.wait_id
            ));
        }
        text
    }
}

pub enum AwaitEventOutcome {
    Registered(RegisteredEventWait),
    Refused(String),
}

pub struct RegisteredEventWait {
    pub message: String,
    pub pending_cards: Option<PendingCardPage>,
}

impl RegisteredEventWait {
    pub fn tool_text(self) -> String {
        match self.pending_cards {
            Some(page) if !page.cards.is_empty() => {
                format!("{}\n\n{}", self.message, page.tool_text())
            }
            _ => self.message,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WaitAgent {
    CodingAgent,
    Lucidos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingWake {
    pub agent: WaitAgent,
    pub waits: Vec<PendingWait>,
    pub children: Vec<PendingChild>,
    pub tasks: Vec<TaskProgress>,
    pub history: Vec<String>,
    pub misses: Vec<MissedEstimate>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingWait {
    pub reason: String,
    pub watches: String,
    pub armed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingChild {
    pub title: String,
    pub task: String,
    pub awaiting_user: bool,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct MissedEstimate {
    pub stated_at: DateTime<Utc>,
    pub expected_at: DateTime<Utc>,
    pub source: sqlx::types::Json<WakeSource>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerTurn {
    /// INVARIANT: Mid-turn, as at the coding-agent `background-tasks` route.
    /// Polled tasks stay uncovered so one completion is not delivered twice.
    Running,
    Ended,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoppedTask {
    pub task_id: String,
    pub label: String,
    pub ended_with_others: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepAliveSwitch {
    Off,
    On,
}

// ---------------------------------------------------------------------------
// agent_question pure types / stateless read helpers
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum AnswerResult {
    Resumed,
    Conflict(String),
}

#[derive(Debug)]
pub struct QuestionWalkOutcome {
    pub answer_kinds: Vec<Value>,
    pub quiet: bool,
    pub quiet_reply: Option<String>,
}

pub type QuestionWalkError = BoxError;

pub fn card_message(tool_args: &Value) -> Option<&str> {
    tool_args
        .get("message")
        .and_then(|m| m.as_str())
        .filter(|m| !m.trim().is_empty())
}

pub struct CardMessage<'a> {
    pub text: &'a str,
    pub meta: &'a EventMeta,
}

pub struct QuestionAsker {
    pub cc_session_id: String,
    pub channel: EventChannel,
    pub permission_request: Option<crate::engine::permission::PermissionRequest>,
    pub prepared_card: Option<crate::engine::permission::prepare::PreparedQuestion>,
}

fn pending_question_sql(filter: &str) -> String {
    format!(
        "SELECT q.payload->>'tool_use_id' \
         FROM events q \
         LEFT JOIN events a ON a.thread_id = q.thread_id \
              AND a.event_type = 'UserQuestionAnswered' \
              AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id' \
         WHERE q.thread_id = $1 AND q.event_type = 'UserQuestionAsked' AND a.id IS NULL \
         {filter} ORDER BY q.sequence DESC LIMIT 1"
    )
}

pub static PENDING_QUESTION_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| pending_question_sql(""));

pub static SUPERSEDABLE_QUESTION_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| {
        pending_question_sql(&format!("AND NOT {}", engine_raised_card_sql("q")))
    });

pub static ACTIVE_QUESTION_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT q.payload->>'tool_use_id' \
         FROM events q \
         LEFT JOIN events a ON a.thread_id = q.thread_id \
              AND a.event_type = 'UserQuestionAnswered' \
              AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id' \
         WHERE q.thread_id = $1 AND q.event_type = 'UserQuestionAsked' AND a.id IS NULL \
           AND NOT {engine_raised} \
           AND NOT EXISTS ( \
             SELECT 1 FROM events t \
             WHERE t.thread_id = q.thread_id \
               AND t.sequence > q.sequence \
               AND (t.event_type = ANY($2::text[]) OR {own_result}) \
           ) \
         ORDER BY q.sequence DESC LIMIT 1",
        engine_raised = engine_raised_card_sql("q"),
        own_result = ThreadEvent::question_own_result_sql("q", "t"),
    )
});

pub fn unwrap_tool_use_id_row(
    result: Result<Option<(String,)>, sqlx::Error>,
    thread_id: Uuid,
) -> Option<String> {
    match result {
        Ok(row) => row.map(|(t,)| t).filter(|t| !t.is_empty()),
        Err(e) => {
            // INVARIANT: Callers needing fail-closed DB error handling use
            // `try_lookup_pending_question_tool_use_id` so an outage cannot
            // spawn a brand-new turn over an unanswered question.
            log_legacy!(
                "[CCQuestion] DB lookup failed for pending question on {}: {}",
                thread_id,
                e
            );
            None
        }
    }
}

/// INVARIANT: Find the `tool_use_id` of the latest unanswered
/// `UserQuestionAsked` for `thread_id`.
///
/// Counts any question with no `UserQuestionAnswered` row, even after turn
/// teardown, so archive and stop cancel-stamp dangling cards. Use
/// `lookup_active_question_tool_use_id` for in-flight turns only.
pub async fn lookup_pending_question_tool_use_id(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Option<String> {
    let result = sqlx::query_as::<_, (String,)>(&PENDING_QUESTION_SQL)
        .bind(thread_id)
        .fetch_optional(pool)
        .await;
    unwrap_tool_use_id_row(result, thread_id)
}

pub async fn try_lookup_pending_question_tool_use_id(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let row = sqlx::query_as::<_, (String,)>(&PENDING_QUESTION_SQL)
        .bind(thread_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|(t,)| t).filter(|t| !t.is_empty()))
}

/// INVARIANT: Same as `lookup_pending_question_tool_use_id`, excluding
/// questions already overtaken by terminal or progression events.
///
/// Defends the FreeText fast-path after restarts and parallel tool calls so
/// typed follow-ups are not absorbed as answers to dead cards. Only the
/// question's own `CodingAgentToolResult` ends it.
pub async fn lookup_active_question_tool_use_id(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Option<String> {
    let result = sqlx::query_as::<_, (String,)>(&ACTIVE_QUESTION_SQL)
        .bind(thread_id)
        .bind(ThreadEvent::QUESTION_OVERTAKEN_EVENT_TYPES)
        .fetch_optional(pool)
        .await;
    unwrap_tool_use_id_row(result, thread_id)
}

/// None for an ordinary question; Some(true) for a permission that never
/// accepts the cookie-only rollback mode.
pub async fn engine_card_strict_approval(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<bool>>(&format!(
        "SELECT bool_or(COALESCE(q.payload->'permission_request'->'action' = $3, false)) \
           FROM events q WHERE q.aggregate_id = $1 AND q.event_type = 'UserQuestionAsked' \
             AND q.payload->>'tool_use_id' = $2 AND {}",
        crate::engine::permission::engine_card_sql("q"),
    ))
    .bind(thread_id.to_string())
    .bind(tool_use_id)
    .bind(serde_json::json!(
        crate::engine::permission::Action::RepairOAuthHistory
    ))
    .fetch_one(pool)
    .await
}

pub async fn lookup_question_channel(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<Option<EventChannel>, sqlx::Error> {
    let row: Option<(Option<String>,)> = sqlx::query_as(&format!(
        "SELECT payload->>'channel' \
         FROM events \
         WHERE thread_id = $1 AND event_type IN ({CARD_EVENT_TYPES_SQL}) \
           AND payload->>'tool_use_id' = $2 \
         ORDER BY sequence DESC LIMIT 1",
    ))
    .bind(thread_id)
    .bind(tool_use_id)
    .fetch_optional(pool)
    .await?;
    let Some((Some(channel_str),)) = row else {
        return Ok(None);
    };
    match serde_json::from_value::<EventChannel>(Value::String(channel_str.clone())) {
        Ok(channel) => Ok(Some(channel)),
        Err(_) => {
            log_legacy!(
                "[CCQuestion] UserQuestionAsked payload->>'channel' = {:?} did not parse as EventChannel for {}/{}; defaulting to CC resume behaviour",
                channel_str,
                thread_id,
                tool_use_id
            );
            Ok(None)
        }
    }
}

pub fn lookup_option_label(opt_id: &str, cc_questions: &Value, question_index: usize) -> String {
    opt_id
        .strip_prefix("opt-")
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|idx| {
            cc_questions
                .as_array()
                .and_then(|arr| arr.get(question_index))
                .and_then(|q| q.get("options"))
                .and_then(|opts| opts.as_array())
                .and_then(|opts| opts.get(idx))
                .and_then(|opt| opt.get("label"))
                .and_then(|v| v.as_str())
                .map(|s| crate::engine::question_parsing::strip_quiet_label_prefix(s).label)
        })
        .unwrap_or_else(|| opt_id.to_string())
}

/// INVARIANT: What a superseded question returns to the agent that asked it.
///
/// Stops the model from re-asking or treating the replacing follow-up message
/// as an answer to the superseded question.
const SUPERSEDED_HOOK_VALUE: &str = "(superseded) The user did not answer this \
    question. They sent a new message instead, which arrives as your next \
    input. Work from that, and do not ask this question again unless it is \
    still open after reading it.";

pub const TYPED_REPLY_NOTE: &str = "The user typed this instead of picking an \
    option. It may answer your question, or it may ask or say something else. If it \
    leaves your question open, respond to what they said, then ask the question again. \
    Put that response in the card's `message` field if your tool has one.";

#[derive(Clone, Copy)]
pub enum AnswerImages<'a> {
    BlobPaths(&'a Path),
    /// INVARIANT: Lucidos Agent receives images as blocks after the tool result
    /// via [`with_answer_images`]. The text replays on later turns without
    /// images, so it must stay accurate there too.
    AttachedBlocks,
    Unshown,
}

fn answer_image_lines(hashes: &[String], images: AnswerImages<'_>) -> Option<String> {
    if hashes.is_empty() {
        return None;
    }
    Some(match images {
        AnswerImages::BlobPaths(workspace) => hashes
            .iter()
            .map(
                |hash| match crate::core::blobs::resolve_blob(workspace, hash) {
                    Some(blob) => format!(
                        "[The user attached an image to this answer: {}. Open that file to see it.]",
                        blob.path.named().display()
                    ),
                    None => format!(
                        "[The user attached an image to this answer, but its file {hash} is gone.]"
                    ),
                },
            )
            .collect::<Vec<_>>()
            .join("\n"),
        AnswerImages::AttachedBlocks => match hashes.len() {
            1 => "[The user attached an image to this answer. It was shown right after this \
                  result, in this turn only.]"
                .into(),
            n => format!(
                "[The user attached {n} images to this answer. They were shown right after this \
                 result, in this turn only.]"
            ),
        },
        AnswerImages::Unshown => format!(
            "[The user attached {} image(s) to this answer. A restart means they cannot be \
             shown to you. Ask the user to send them again if you need them.]",
            hashes.len()
        ),
    })
}

fn with_image_lines(text: String, image_lines: Option<String>) -> String {
    match image_lines {
        None => text,
        Some(lines) if text.is_empty() => lines,
        Some(lines) => format!("{text}\n\n{lines}"),
    }
}

fn typed_text(answer_kind: &Value) -> &str {
    answer_kind
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
}

fn with_typed_reply_note(value: String, typed_only: bool) -> String {
    match typed_only {
        true => format!("{value}\n\n[{TYPED_REPLY_NOTE}]"),
        false => value,
    }
}

/// INVARIANT: `Canceled` produces `(canceled)` rather than an empty string so
/// models never treat it as unanswered and loop.
///
/// `Superseded` points at the replacing message. `MultiSelected` joins option
/// labels and typed text with `", "`. Typed text picking no option appends
/// [`TYPED_REPLY_NOTE`].
fn answer_kind_to_hook_value(
    answer_kind: &Value,
    cc_questions: &Value,
    question_index: usize,
    images: AnswerImages<'_>,
) -> Value {
    let hashes: Vec<String> = answer_kind
        .get("image_hashes")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let image_lines = answer_image_lines(&hashes, images);
    let kind = answer_kind
        .get("kind")
        .and_then(|k| k.as_str())
        .unwrap_or("");
    match kind {
        "Selected" => {
            let opt_id = answer_kind
                .get("option_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            Value::String(lookup_option_label(opt_id, cc_questions, question_index))
        }
        "MultiSelected" => {
            let mut parts: Vec<String> = answer_kind
                .get("option_ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .map(|id| lookup_option_label(id, cc_questions, question_index))
                        .collect()
                })
                .unwrap_or_default();
            let text = typed_text(answer_kind);
            let typed_only = parts.is_empty() && !text.is_empty();
            if !text.is_empty() {
                parts.push(text.to_string());
            }
            let value = with_image_lines(parts.join(", "), image_lines);
            Value::String(with_typed_reply_note(value, typed_only))
        }
        "FreeText" => {
            let text = typed_text(answer_kind);
            let value = with_image_lines(text.to_string(), image_lines);
            Value::String(with_typed_reply_note(value, !text.is_empty()))
        }
        "Canceled" => Value::String(crate::runtime::USER_QUESTION_CANCELED_ANSWER.to_string()),
        "Superseded" => Value::String(SUPERSEDED_HOOK_VALUE.to_string()),
        _ => Value::String(format!("(unknown answer kind: {})", kind)),
    }
}

/// INVARIANT: SQL behind [`answered_question_recap`]: every `UserQuestionAsked`
/// of one batch joined to its answer in ask order.
///
/// Uses `left(..., length($2)) = $2` rather than `LIKE` because `_` inside a
/// `toolu_vrtx_...` id is a wildcard and would match unrelated batches.
const ANSWERED_BATCH_SQL: &str = "SELECT q.payload->>'question' AS question, \
            COALESCE(q.payload->'options', '[]'::jsonb) AS options, \
            a.payload->'answer' AS answer \
     FROM events q \
     JOIN events a ON a.thread_id = q.thread_id \
          AND a.event_type = 'UserQuestionAnswered' \
          AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id' \
     WHERE q.thread_id = $1 AND q.event_type = 'UserQuestionAsked' \
       AND left(q.payload->>'tool_use_id', length($2)) = $2 \
     ORDER BY q.sequence";

#[derive(Debug, sqlx::FromRow)]
struct AnsweredSubQuestion {
    question: String,
    options: Value,
    answer: Value,
}

/// INVARIANT: How the user produced this answer, phrased so a resumed agent
/// cannot misread it.
///
/// The `FreeText` line is load-bearing: a typed reply is not an option pick
/// and must never be inferred as approval next to a rejected card.
pub fn answer_kind_note(answer_kind: &Value) -> &'static str {
    let has_text = !typed_text(answer_kind).is_empty();
    let picked_any = answer_kind
        .get("option_ids")
        .and_then(|v| v.as_array())
        .is_some_and(|ids| !ids.is_empty());
    match answer_kind.get("kind").and_then(|k| k.as_str()) {
        Some("Selected") => "The user picked that option.",
        Some("MultiSelected") if has_text && picked_any => {
            "The user picked those options and typed the rest themselves."
        }
        Some("MultiSelected") if picked_any => "The user picked those options.",
        Some("FreeText" | "MultiSelected") if has_text => {
            "The user typed that themselves. It is not one of the options you \
             offered, so it picks none of them."
        }
        Some("Canceled") => "The question was canceled.",
        Some("Superseded") => {
            "The user never answered this. They sent a new message instead, \
             which replaced the question."
        }
        _ => "That is the user's answer.",
    }
}

/// INVARIANT: Renders the latest answered question batch on `thread_id` as
/// `Q:` / `A:` pairs for a resumed coding agent.
///
/// Read from `events` rather than memory so restarts preserve it. Delivers
/// answers that cannot return in-band when the subprocess died while the card
/// was on screen.
pub async fn answered_question_recap(
    pool: &sqlx::PgPool,
    workspace: &Path,
    thread_id: Uuid,
) -> Option<String> {
    let excluded_actions = vec![
        crate::engine::permission::action_wire(
            crate::engine::permission::Action::StartTriggerCodingAgent,
        )
        .ok()?,
        crate::engine::permission::action_wire(
            crate::engine::permission::Action::ContinueOnMeteredBilling,
        )
        .ok()?,
    ];
    let newest = sqlx::query_scalar::<_, Option<String>>(&format!(
        "SELECT a.payload->>'tool_use_id' FROM events a
         WHERE a.thread_id = $1 AND a.event_type = 'UserQuestionAnswered'
           AND NOT EXISTS (
               SELECT 1 FROM events q
                WHERE q.thread_id = a.thread_id AND q.event_type IN ({CARD_EVENT_TYPES_SQL})
                  AND q.payload->>'tool_use_id' = a.payload->>'tool_use_id'
                  AND q.payload->'permission_request'->>'action' = ANY($2))
         ORDER BY a.sequence DESC LIMIT 1",
    ))
    .bind(thread_id)
    .bind(&excluded_actions)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        log_legacy!("[CCQuestion] newest-answer lookup failed for {thread_id}: {e}");
        None
    })
    .flatten()
    .filter(|id| !id.is_empty())?;

    let (outer, _) = newest.rsplit_once("#q").unwrap_or((newest.as_str(), ""));
    let prefix = format!("{outer}#q");

    let rows: Vec<AnsweredSubQuestion> = sqlx::query_as(ANSWERED_BATCH_SQL)
        .bind(thread_id)
        .bind(&prefix)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| {
            log_legacy!("[CCQuestion] answered-batch lookup failed for {thread_id}: {e}");
            Vec::new()
        });
    if rows.is_empty() {
        return None;
    }

    let mut out = String::new();
    for row in &rows {
        let one = serde_json::json!([{ "options": row.options }]);
        let rendered =
            answer_kind_to_hook_value(&row.answer, &one, 0, AnswerImages::BlobPaths(workspace));
        let value = rendered.as_str().unwrap_or_default();
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "Q: {}\nA: {}\n   ({})\n",
            row.question,
            value,
            answer_kind_note(&row.answer)
        ));
    }
    Some(out)
}

/// INVARIANT: Build the `{question_text: answer_label}` map sent back to the
/// LLM.
///
/// Missing answers pad to `(canceled)` so models never re-invoke the tool.
/// Duplicate question texts get a `" (#i)"` suffix rather than overwriting.
pub fn build_hook_answers(
    answer_kinds: &[Value],
    cc_questions: &Value,
    images: AnswerImages<'_>,
) -> Value {
    let Some(arr) = cc_questions.as_array() else {
        return Value::Object(serde_json::Map::new());
    };
    let mut map = serde_json::Map::with_capacity(arr.len());
    for (i, q) in arr.iter().enumerate() {
        // INVARIANT: Key on the exact `question` string, untrimmed. Claude Code
        // looks answers up with `Object.hasOwn` on the exact string it sent, so
        // trimming makes it read as unanswered.
        let raw_text = q
            .get("question")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("(unknown question)")
            .to_string();
        let key = if map.contains_key(&raw_text) {
            log_legacy!(
                "[AskUserQuestion] duplicate question text in tool input — disambiguating with suffix: {raw_text:?}"
            );
            format!("{raw_text} (#{})", i + 1)
        } else {
            raw_text
        };
        let value = match answer_kinds.get(i) {
            Some(ans) => answer_kind_to_hook_value(ans, cc_questions, i, images),
            None => Value::String(crate::runtime::USER_QUESTION_CANCELED_ANSWER.to_string()),
        };
        map.insert(key, value);
    }
    Value::Object(map)
}

/// INVARIANT: Marks a Lucidos Agent tool result whose answer carries images as
/// `[ANSWER_IMAGES:<hash>,<hash>]\n<result>` for the agentic loop to strip and
/// attach after the tool result.
const ANSWER_IMAGES_PREFIX: &str = "[ANSWER_IMAGES:";

pub fn with_answer_images(result: String, answer_kinds: &[Value]) -> String {
    let hashes: Vec<String> = answer_kinds
        .iter()
        .filter_map(|answer| answer.get("image_hashes")?.as_array().cloned())
        .flatten()
        .filter_map(|hash| hash.as_str().map(str::to_string))
        .collect();
    if hashes.is_empty() {
        return result;
    }
    format!("{ANSWER_IMAGES_PREFIX}{}]\n{result}", hashes.join(","))
}

pub fn parse_answer_images(result: &str) -> Option<(Vec<String>, &str)> {
    let rest = result.strip_prefix(ANSWER_IMAGES_PREFIX)?;
    let (list, text) = rest.split_once("]\n")?;
    Some((list.split(',').map(str::to_string).collect(), text))
}

pub fn answer_releases_held_messages(answer: &AnswerKind) -> bool {
    !matches!(answer, AnswerKind::Canceled)
}

#[cfg(any(test, feature = "test-support"))]
pub mod aq_test_helpers {
    use super::*;
    use crate::engine::thread_events::QuestionOption;

    pub fn opt(id: &str, label: &str) -> QuestionOption {
        QuestionOption {
            id: id.into(),
            label: label.into(),
            description: None,
            preview: None,
            widget: None,
            quiet: false,
            quiet_reply: None,
            emits: None,
        }
    }

    pub fn cc_meta() -> EventMeta {
        EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        }
    }

    pub async fn count_events_of_type(
        pool: &sqlx::PgPool,
        thread_id: Uuid,
        event_type: &str,
    ) -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM events WHERE aggregate_id = $1 AND event_type = $2",
        )
        .bind(thread_id.to_string())
        .bind(event_type)
        .fetch_one(pool)
        .await
        .expect("count query")
    }

    pub async fn count_response_aborted(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
        count_events_of_type(pool, thread_id, "ResponseAborted").await
    }

    pub async fn seed_cc_thread(bus: &EventBus, thread_id: Uuid) {
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::SessionStarted {
                sandbox: None,
                coding_agent: crate::runtime::CodingAgent::ClaudeCode,
                session_id: "sid-test".into(),
                branch: "claude-code/test".into(),
                repo_id: None,
                coding_agent_kind: Default::default(),
                coding_agent_folder: String::new(),
                app_id: None,
                integrated: false,
                fork_sha: None,
                review: None,
                auto_compact_window: None,
                auto_compact_arm: None,
                continuity: None,
            },
            meta: cc_meta(),
        })
        .await
        .expect("SessionStarted emit")
        .expect("SessionStarted persisted");
    }

    pub async fn seed_chat_thread(bus: &EventBus, thread_id: Uuid, text: &str) -> Uuid {
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: text.into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: crate::engine::thread_events::ActorMode::Human,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .expect("MessageReceived emit")
        .expect("MessageReceived persisted")
        .event_id
    }

    pub async fn emit_user_question(bus: &EventBus, thread_id: Uuid, tool_use_id: &str) {
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAsked {
                tool_use_id: tool_use_id.into(),
                batch: None,
                cc_session_id: "sid-test".into(),
                question: "Pick one".into(),
                options: vec![opt("opt-0", "A")],
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: None,
            },
            meta: cc_meta(),
        })
        .await
        .expect("UserQuestionAsked emit")
        .expect("UserQuestionAsked persisted");
    }
}

// ---------------------------------------------------------------------------
// EventWaitPort trait
// ---------------------------------------------------------------------------

#[async_trait]
pub trait EventWaitPort: Send + Sync {
    // --- QuestionWaitRegistry ---
    async fn question_wait_register(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
    ) -> broadcast::Receiver<AnswerPayload>;
    async fn question_wait_notify(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
        payload: AnswerPayload,
    ) -> bool;
    async fn question_wait_has_waiter(&self, thread_id: Uuid, tool_use_id: &str) -> bool;
    async fn question_wait_forget(&self, thread_id: Uuid, tool_use_id: &str);

    // --- BackgroundBashRegistry ---
    async fn bash_spawn_task_with_extra_secrets(
        &self,
        sandbox: &Sandbox,
        task_cmd: TaskCommand<'_>,
        thread_id: Option<Uuid>,
        spec: TaskSpec<'_>,
        extra_secrets: Vec<String>,
    ) -> Result<(String, oneshot::Receiver<()>), BoxError>;
    async fn bash_read_output_in_memory_wait(
        &self,
        task_id: &str,
        wait: Duration,
    ) -> Option<OutputSnapshot>;
    async fn bash_kill(&self, task_id: &str) -> bool;
    async fn bash_has_running_for_thread(&self, thread_id: Uuid) -> bool;
    async fn bash_running_for_thread(&self, thread_id: Uuid) -> Vec<RunningTaskHandle>;
    async fn bash_progress_for_thread(&self, thread_id: Uuid) -> Vec<TaskProgress>;
    async fn bash_is_running(&self, task_id: &str) -> bool;
    async fn bash_spawned_by(&self, task_id: &str, thread_id: Uuid) -> Option<bool>;
    async fn bash_kill_for_thread(&self, thread_id: Uuid) -> usize;
    fn bash_unread_results_for_thread(&self, thread_id: Uuid) -> Vec<UnreadResult>;
    fn bash_mark_result_read(&self, reader: Uuid, task_id: &str);
    async fn bash_completion_record(&self, task_id: &str) -> Option<CompletionRecord>;
    async fn bash_release_completion_claim(&self, task_id: &str);
    async fn bash_wait_until_finished(&self, task_id: &str, wait: Duration) -> bool;

    // --- ThreadQueue ---
    async fn queue_policy(&self) -> CapacityPolicy;
    async fn queue_set_policy(
        &self,
        policy: CapacityPolicy,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError>;
    fn queue_begin_boot_recovery(&self);
    async fn queue_submit(
        &self,
        request: ThreadQueueRequest,
        actor: Option<MessageOrigin>,
    ) -> SubmitOutcome;
    async fn queue_submit_boot_retry(
        &self,
        request: ThreadQueueRequest,
    ) -> Result<Option<Uuid>, BoxError>;
    async fn queue_drain(&self);
    async fn queue_run_now(
        &self,
        entry_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;
    fn queue_withhold(&self, entry_ids: &[Uuid]) -> WithheldEntries;
    async fn queue_drop_entry(
        &self,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;
    async fn queue_complete(&self, entry_id: Uuid);
    async fn queue_record_entry_thread(&self, entry_id: Uuid, thread_id: Uuid);
    async fn queue_acquire_user_slot(&self, thread_id: Uuid, summary: String) -> UserSlotGuard;
    async fn queue_user_entries(&self) -> Vec<UserQueueEntry>;
    async fn queue_snapshot(&self) -> Result<ThreadQueueSnapshot, sqlx::Error>;
    fn queue_spawn_drain_hint_subscriber(&self);
    async fn queue_recover_persisted_entries(&self);
    fn queue_start_draining(&self);
    async fn execute_thread_queue_entry(&self, entry: ExecutableEntry) -> Result<(), BoxError>;

    // --- LiveWaits & RememberedRequests ---
    async fn live_waits_insert(&self, wait: LiveWait);
    async fn live_waits_take(&self, wait_id: Uuid) -> Option<LiveWait>;
    async fn live_waits_take_on_thread(&self, thread_id: Uuid, wait_id: Uuid) -> Option<LiveWait>;
    async fn live_waits_for_thread(&self, thread_id: Uuid) -> Vec<LiveWait>;
    async fn live_waits_snapshot(&self) -> Vec<LiveWait>;
    async fn live_waits_is_empty(&self) -> bool;
    fn remembered_requests_remember(
        &self,
        thread_id: Uuid,
        pair: Option<PrefillPair>,
        now: Instant,
    );

    // --- EventWait service operations ---
    fn start_event_wait_dispatcher(&self);
    fn start_wait_reentry_consumer(&self);
    async fn run_wait_reentry(&self, thread_id: Uuid, reentry: WaitReentry, is_coding_agent: bool);
    async fn rebuild_event_waits(&self) -> usize;
    async fn refire_unresolved_wait_reentries(&self) -> usize;
    async fn cancel_event_wait(
        &self,
        thread_id: Uuid,
        wait_id: Uuid,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> CancelWaitOutcome;
    async fn cancel_event_waits_for_thread(
        &self,
        thread_id: Uuid,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> usize;
    async fn drop_waits_for_thread(&self, thread_id: Uuid) -> usize;
    async fn cancel_event_waits_watching(
        &self,
        thread_id: Uuid,
        event_type: &str,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> usize;
    async fn list_event_waits_for_thread(&self, thread_id: Uuid) -> Vec<EventWaitView>;
    async fn list_event_waits_text(&self, thread_id: Uuid) -> String;
    async fn list_event_waits_tool(&self, thread_id: Uuid, args: &Value) -> Result<String, String>;
    async fn cancel_event_waits_for_agent(
        &self,
        thread_id: Uuid,
        wait_id: Option<Uuid>,
        on: Option<&str>,
        all: bool,
    ) -> CancelEventWaitOutcome;
    async fn register_event_wait(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
        args: &Value,
    ) -> AwaitEventOutcome;
    async fn pending_event_wait_cards(
        &self,
        thread_id: Uuid,
        wait_id: Uuid,
        after: i64,
    ) -> Result<Option<PendingCardPage>, sqlx::Error>;
    async fn pending_wake(&self, thread_id: Uuid) -> Option<PendingWake>;
    async fn arm_wait_for_running_background_tasks(
        &self,
        thread_id: Uuid,
        turn: OwnerTurn,
    ) -> Vec<String>;
    async fn stop_background_task_as(&self, issuer: Uuid, task_id: &str) -> Option<StoppedTask>;
    async fn stop_background_tasks_of(&self, thread_id: Uuid) -> Vec<StoppedTask>;
    async fn settle_abandoned_background_tasks(
        &self,
        boot_stages: &mut crate::boot_report::BootStageTimer,
    ) -> usize;
    async fn settle_running_background_tasks_at_teardown(&self) -> usize;
    async fn switch_cache_keep_alive(
        &self,
        thread_id: Uuid,
        switch: KeepAliveSwitch,
        meta: EventMeta,
    ) -> Result<(), BoxError>;
    async fn warm_line_keep_alive(
        &self,
        thread_id: Uuid,
    ) -> Result<CacheKeepAliveStatus, sqlx::Error>;

    // --- Agent questions ---
    async fn walk_question_batch(
        &self,
        thread_id: Uuid,
        outer_tool_use_id: &str,
        questions: &Value,
        message: Option<CardMessage<'_>>,
        asker: QuestionAsker,
    ) -> Result<QuestionWalkOutcome, QuestionWalkError>;
    async fn resolve_pending_question_as_canceled(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> bool;
    async fn resolve_pending_question_as_superseded(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> bool;
    async fn emit_superseding_follow_up(
        &self,
        thread_id: Uuid,
        event: crate::engine::thread_events::ThreadEvent,
        meta: crate::engine::thread_events::EventMeta,
    ) -> Result<Option<crate::engine::event_bus::EmitResult>, BoxError>;
    #[allow(clippy::too_many_arguments)]
    async fn answer_pending_question_placed(
        &self,
        thread_id: Uuid,
        tool_use_id: String,
        answer: AnswerKind,
        actor: Option<MessageOrigin>,
        event_id: Option<Uuid>,
        placement: Option<(Option<InputPosition>, Option<i64>)>,
        picked_by: crate::engine::permission::PickedBy,
    ) -> AnswerResult;
}

// ---------------------------------------------------------------------------
// Zero-state handles on LucidosEngine
// ---------------------------------------------------------------------------

type PortSlot = Arc<OnceLock<Arc<dyn EventWaitPort>>>;

#[derive(Clone, Default)]
pub struct QuestionWaitHandle {
    slot: PortSlot,
}

impl QuestionWaitHandle {
    pub(crate) fn new(slot: PortSlot) -> Self {
        Self { slot }
    }

    fn port(&self) -> Option<&Arc<dyn EventWaitPort>> {
        self.slot.get()
    }

    pub async fn register(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
    ) -> broadcast::Receiver<AnswerPayload> {
        self.port()
            .expect(EVENT_WAIT_UNREGISTERED)
            .question_wait_register(thread_id, tool_use_id)
            .await
    }

    pub async fn notify(&self, thread_id: Uuid, tool_use_id: &str, payload: AnswerPayload) -> bool {
        match self.port() {
            Some(p) => {
                p.question_wait_notify(thread_id, tool_use_id, payload)
                    .await
            }
            None => false,
        }
    }

    pub async fn has_waiter(&self, thread_id: Uuid, tool_use_id: &str) -> bool {
        match self.port() {
            Some(p) => p.question_wait_has_waiter(thread_id, tool_use_id).await,
            None => false,
        }
    }

    pub async fn forget(&self, thread_id: Uuid, tool_use_id: &str) {
        if let Some(p) = self.port() {
            p.question_wait_forget(thread_id, tool_use_id).await;
        }
    }
}

#[derive(Clone)]
pub struct BackgroundBashHandle {
    slot: PortSlot,
}

impl BackgroundBashHandle {
    #[doc(hidden)]
    pub fn new(slot: PortSlot) -> Self {
        Self { slot }
    }

    fn port(&self) -> Option<&Arc<dyn EventWaitPort>> {
        self.slot.get()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn spawn(
        &self,
        command: &str,
        timeout_secs: u64,
        cwd: &Path,
        env: &[(String, String)],
        thread_id: Option<Uuid>,
        description: Option<&str>,
    ) -> Result<(String, oneshot::Receiver<()>), BoxError> {
        let spec = TaskSpec {
            timeout_secs,
            description,
            delivery: CompletionDelivery::EventWait,
            inherited: InheritedSecrets::Keep,
        };
        self.spawn_task(&Sandbox::unsandboxed(), command, cwd, env, thread_id, spec)
            .await
    }

    pub async fn spawn_task(
        &self,
        sandbox: &Sandbox,
        command: &str,
        cwd: &Path,
        env: &[(String, String)],
        thread_id: Option<Uuid>,
        spec: TaskSpec<'_>,
    ) -> Result<(String, oneshot::Receiver<()>), BoxError> {
        self.spawn_task_with_extra_secrets(
            sandbox,
            TaskCommand::live(command, cwd, env),
            thread_id,
            spec,
            Vec::new(),
        )
        .await
    }

    pub async fn spawn_task_with_extra_secrets(
        &self,
        sandbox: &Sandbox,
        task_cmd: TaskCommand<'_>,
        thread_id: Option<Uuid>,
        spec: TaskSpec<'_>,
        extra_secrets: Vec<String>,
    ) -> Result<(String, oneshot::Receiver<()>), BoxError> {
        let Some(p) = self.port() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        p.bash_spawn_task_with_extra_secrets(sandbox, task_cmd, thread_id, spec, extra_secrets)
            .await
    }

    pub async fn read_output_in_memory_wait(
        &self,
        task_id: &str,
        wait: Duration,
    ) -> Option<OutputSnapshot> {
        let p = self.port()?;
        p.bash_read_output_in_memory_wait(task_id, wait).await
    }

    pub async fn kill(&self, task_id: &str) -> bool {
        match self.port() {
            Some(p) => p.bash_kill(task_id).await,
            None => false,
        }
    }

    pub async fn has_running_for_thread(&self, thread_id: Uuid) -> bool {
        match self.port() {
            Some(p) => p.bash_has_running_for_thread(thread_id).await,
            None => false,
        }
    }

    pub async fn running_for_thread(&self, thread_id: Uuid) -> Vec<RunningTaskHandle> {
        match self.port() {
            Some(p) => p.bash_running_for_thread(thread_id).await,
            None => Vec::new(),
        }
    }

    pub async fn progress_for_thread(&self, thread_id: Uuid) -> Vec<TaskProgress> {
        match self.port() {
            Some(p) => p.bash_progress_for_thread(thread_id).await,
            None => Vec::new(),
        }
    }

    pub async fn is_running(&self, task_id: &str) -> bool {
        match self.port() {
            Some(p) => p.bash_is_running(task_id).await,
            None => false,
        }
    }

    pub async fn spawned_by(&self, task_id: &str, thread_id: Uuid) -> Option<bool> {
        self.port()?.bash_spawned_by(task_id, thread_id).await
    }

    pub async fn kill_for_thread(&self, thread_id: Uuid) -> usize {
        match self.port() {
            Some(p) => p.bash_kill_for_thread(thread_id).await,
            None => 0,
        }
    }

    pub fn unread_results_for_thread(&self, thread_id: Uuid) -> Vec<UnreadResult> {
        match self.port() {
            Some(p) => p.bash_unread_results_for_thread(thread_id),
            None => Vec::new(),
        }
    }

    pub fn mark_result_read(&self, reader: Uuid, task_id: &str) {
        if let Some(p) = self.port() {
            p.bash_mark_result_read(reader, task_id);
        }
    }

    pub async fn completion_record(&self, task_id: &str) -> Option<CompletionRecord> {
        self.port()?.bash_completion_record(task_id).await
    }

    pub async fn release_completion_claim(&self, task_id: &str) {
        if let Some(p) = self.port() {
            p.bash_release_completion_claim(task_id).await;
        }
    }

    pub async fn wait_until_finished(&self, task_id: &str, wait: Duration) -> bool {
        match self.port() {
            Some(p) => p.bash_wait_until_finished(task_id, wait).await,
            None => false,
        }
    }
}

#[derive(Clone, Default)]
pub struct ThreadQueueHandle {
    slot: PortSlot,
}

impl ThreadQueueHandle {
    pub(crate) fn new(slot: PortSlot) -> Self {
        Self { slot }
    }

    fn port(&self) -> Option<&Arc<dyn EventWaitPort>> {
        self.slot.get()
    }

    pub async fn policy(&self) -> CapacityPolicy {
        match self.port() {
            Some(p) => p.queue_policy().await,
            None => CapacityPolicy::default(),
        }
    }

    pub async fn set_policy(
        &self,
        policy: CapacityPolicy,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        let Some(p) = self.port() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        p.queue_set_policy(policy, actor).await
    }

    pub fn begin_boot_recovery(&self) {
        if let Some(p) = self.port() {
            p.queue_begin_boot_recovery();
        }
    }

    pub async fn submit(
        &self,
        request: ThreadQueueRequest,
        actor: Option<MessageOrigin>,
    ) -> SubmitOutcome {
        self.port()
            .expect(EVENT_WAIT_UNREGISTERED)
            .queue_submit(request, actor)
            .await
    }

    pub async fn submit_boot_retry(
        &self,
        request: ThreadQueueRequest,
    ) -> Result<Option<Uuid>, BoxError> {
        let Some(p) = self.port() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        p.queue_submit_boot_retry(request).await
    }

    pub async fn drain(&self) {
        if let Some(p) = self.port() {
            p.queue_drain().await;
        }
    }

    pub async fn run_now(
        &self,
        entry_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        let Some(p) = self.port() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        p.queue_run_now(entry_id, actor).await
    }

    /// Keep these entries from starting until the returned value is dropped.
    pub fn withhold(&self, entry_ids: &[Uuid]) -> WithheldEntries {
        match self.port() {
            Some(p) => p.queue_withhold(entry_ids),
            None => WithheldEntries::none(),
        }
    }

    pub async fn drop_entry(
        &self,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        let Some(p) = self.port() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        p.queue_drop_entry(entry_id, reason, actor).await
    }

    pub async fn complete(&self, entry_id: Uuid) {
        if let Some(p) = self.port() {
            p.queue_complete(entry_id).await;
        }
    }

    pub async fn record_entry_thread(&self, entry_id: Uuid, thread_id: Uuid) {
        if let Some(p) = self.port() {
            p.queue_record_entry_thread(entry_id, thread_id).await;
        }
    }

    pub async fn acquire_user_slot(&self, thread_id: Uuid, summary: String) -> UserSlotGuard {
        match self.port() {
            Some(p) => p.queue_acquire_user_slot(thread_id, summary).await,
            None => UserSlotGuard::noop(),
        }
    }

    pub async fn user_entries(&self) -> Vec<UserQueueEntry> {
        match self.port() {
            Some(p) => p.queue_user_entries().await,
            None => Vec::new(),
        }
    }

    pub async fn snapshot(&self) -> Result<ThreadQueueSnapshot, sqlx::Error> {
        match self.port() {
            Some(p) => p.queue_snapshot().await,
            None => Ok(ThreadQueueSnapshot {
                entries: Vec::new(),
                policy: CapacityPolicy::default(),
            }),
        }
    }

    pub fn spawn_drain_hint_subscriber(&self) {
        if let Some(p) = self.port() {
            p.queue_spawn_drain_hint_subscriber();
        }
    }

    pub async fn recover_persisted_entries(&self) {
        if let Some(p) = self.port() {
            p.queue_recover_persisted_entries().await;
        }
    }

    pub fn start_draining(&self) {
        if let Some(p) = self.port() {
            p.queue_start_draining();
        }
    }
}

#[derive(Clone)]
pub struct LiveWaitsHandle {
    slot: PortSlot,
}

impl LiveWaitsHandle {
    pub(crate) fn new(slot: PortSlot) -> Self {
        Self { slot }
    }

    fn port(&self) -> Option<&Arc<dyn EventWaitPort>> {
        self.slot.get()
    }

    pub async fn insert(&self, wait: LiveWait) {
        self.port()
            .expect(EVENT_WAIT_UNREGISTERED)
            .live_waits_insert(wait)
            .await;
    }

    pub async fn take(&self, wait_id: Uuid) -> Option<LiveWait> {
        self.port()?.live_waits_take(wait_id).await
    }

    pub async fn take_on_thread(&self, thread_id: Uuid, wait_id: Uuid) -> Option<LiveWait> {
        self.port()?
            .live_waits_take_on_thread(thread_id, wait_id)
            .await
    }

    pub async fn for_thread(&self, thread_id: Uuid) -> Vec<LiveWait> {
        match self.port() {
            Some(p) => p.live_waits_for_thread(thread_id).await,
            None => Vec::new(),
        }
    }

    pub async fn snapshot(&self) -> Vec<LiveWait> {
        match self.port() {
            Some(p) => p.live_waits_snapshot().await,
            None => Vec::new(),
        }
    }

    pub async fn is_empty(&self) -> bool {
        match self.port() {
            Some(p) => p.live_waits_is_empty().await,
            None => true,
        }
    }
}

#[derive(Clone)]
pub struct RememberedRequestsHandle {
    slot: PortSlot,
}

impl RememberedRequestsHandle {
    pub(crate) fn new(slot: PortSlot) -> Self {
        Self { slot }
    }

    pub fn remember(&self, thread_id: Uuid, pair: Option<PrefillPair>, now: Instant) {
        if let Some(p) = self.slot.get() {
            p.remembered_requests_remember(thread_id, pair, now);
        }
    }
}

// ---------------------------------------------------------------------------
// Delegating free functions for agent_question
// ---------------------------------------------------------------------------

pub async fn resolve_pending_question_as_canceled(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) -> bool {
    match engine.event_wait_service() {
        Some(s) => {
            s.resolve_pending_question_as_canceled(thread_id, actor)
                .await
        }
        None => false,
    }
}

/// INVARIANT: Resolve any pending `UserQuestionAsked` for `thread_id` as
/// `Superseded` when a replacing follow-up arrives (ADR 0082).
///
/// Uses the broad pending lookup because a parallel-tool-call question still
/// parks the agent's call. Engine-raised permission requests stay open since no
/// agent call is parked on them.
pub async fn resolve_pending_question_as_superseded(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) -> bool {
    match engine.event_wait_service() {
        Some(s) => {
            s.resolve_pending_question_as_superseded(thread_id, actor)
                .await
        }
        None => false,
    }
}

/// Close any question that raced the router before the driver receives the follow-up.
pub async fn emit_superseding_follow_up(
    engine: &LucidosEngine,
    thread_id: Uuid,
    event: crate::engine::thread_events::ThreadEvent,
    meta: crate::engine::thread_events::EventMeta,
) -> Result<Option<crate::engine::event_bus::EmitResult>, BoxError> {
    match engine.event_wait_service() {
        Some(s) => s.emit_superseding_follow_up(thread_id, event, meta).await,
        None => {
            let Some(retirement) = engine
                .event_bus
                .emit_retiring_agent_questions(thread_id, event, meta)
                .await?
            else {
                return Ok(None);
            };
            Ok(Some(retirement.boundary))
        }
    }
}

/// Both watchdogs end the dead session's questions and request exactly one resume.
pub async fn emit_watchdog_continuation(
    bus: &crate::engine::event_bus::EventBus,
    waiters: &QuestionWaitHandle,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
    log_tag: &str,
) {
    let event = crate::engine::thread_events::ThreadEvent::ContinuationRequested {
        reason: crate::engine::continuation_reason::AUTO_RECOVERY_AFTER_HANG_REASON.into(),
    };
    let meta = crate::engine::thread_events::EventMeta {
        channel: Some(crate::engine::thread_events::EventChannel::CODING_AGENT),
        actor,
        ..crate::engine::thread_events::EventMeta::NONE
    };
    match bus
        .emit_retiring_agent_questions(thread_id, event, meta)
        .await
    {
        Ok(Some(retirement)) => {
            let payload = AnswerPayload {
                answers: serde_json::to_value(&retirement.answer).unwrap_or(Value::Null),
            };
            for id in retirement.tool_use_ids {
                waiters.notify(thread_id, &id, payload.clone()).await;
                waiters.forget(thread_id, &id).await;
            }
        }
        Ok(None) => log_legacy!(
            "[EventBus] {} not persisted (rejected by lifecycle)",
            log_tag
        ),
        Err(e) => log_legacy!("[EventBus] {} emit failed: {}", log_tag, e),
    }
}

pub async fn answer_pending_question(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    tool_use_id: String,
    answer: AnswerKind,
    actor: Option<MessageOrigin>,
) -> AnswerResult {
    answer_pending_question_with_event_id(engine, thread_id, tool_use_id, answer, actor, None).await
}

pub async fn answer_pending_question_with_event_id(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    tool_use_id: String,
    answer: AnswerKind,
    actor: Option<MessageOrigin>,
    event_id: Option<Uuid>,
) -> AnswerResult {
    answer_pending_question_placed(
        engine,
        thread_id,
        tool_use_id,
        answer,
        actor,
        event_id,
        None,
        crate::engine::permission::PickedBy::Tap,
    )
    .await
}

pub async fn answer_pending_question_picked_by(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    tool_use_id: String,
    answer: AnswerKind,
    actor: Option<MessageOrigin>,
    event_id: Option<Uuid>,
    picked_by: crate::engine::permission::PickedBy,
) -> AnswerResult {
    answer_pending_question_placed(
        engine,
        thread_id,
        tool_use_id,
        answer,
        actor,
        event_id,
        None,
        picked_by,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn answer_pending_question_placed(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    tool_use_id: String,
    answer: AnswerKind,
    actor: Option<MessageOrigin>,
    event_id: Option<Uuid>,
    placement: Option<(Option<InputPosition>, Option<i64>)>,
    picked_by: crate::engine::permission::PickedBy,
) -> AnswerResult {
    match engine.event_wait_service() {
        Some(s) => {
            s.answer_pending_question_placed(
                thread_id,
                tool_use_id,
                answer,
                actor,
                event_id,
                placement,
                picked_by,
            )
            .await
        }
        None => AnswerResult::Conflict(EVENT_WAIT_UNREGISTERED.into()),
    }
}

// ---------------------------------------------------------------------------
// Delegating methods on LucidosEngine
// ---------------------------------------------------------------------------

impl LucidosEngine {
    pub fn register_event_wait_service(&self, service: Arc<dyn EventWaitPort>) {
        if self.event_wait_service.set(service).is_err() {
            log_legacy!("[Engine] register_event_wait_service called twice: keeping the first");
        }
    }

    pub fn event_wait_service(&self) -> Option<&Arc<dyn EventWaitPort>> {
        self.event_wait_service.get()
    }

    pub fn resubmit_orphans_of_failed_turn(&self, thread_id: Uuid, orphans: Vec<InjectedPrompt>) {
        self.resubmit_orphans_after_unforwarded_withdraws(thread_id, orphans, Default::default());
    }

    pub fn resubmit_orphans_after_unforwarded_withdraws(
        &self,
        thread_id: Uuid,
        orphans: Vec<InjectedPrompt>,
        unforwarded_withdraws: std::sync::Arc<crate::engine::types::UnforwardedWithdraws>,
    ) {
        if orphans.is_empty() {
            return;
        }
        let Some(engine) = self.try_clone_arc() else {
            log_legacy!(
                "[Chat] Dropped {} follow-up(s) on thread {}: no engine handle to re-submit them",
                orphans.len(),
                thread_id
            );
            return;
        };
        tokio::spawn(async move {
            let orphans = unforwarded_withdraws.filter_orphans(orphans).await;
            if orphans.is_empty() {
                return;
            }
            engine
                .agent_host()
                .process_orphan_chain(&engine, thread_id, orphans)
                .await;
        });
    }

    pub async fn queued_image_hashes(
        &self,
        images: Option<&[crate::engine::types::ChatImage]>,
    ) -> Vec<String> {
        crate::engine::message_events::store_images(self.workspace_path(), images).await
    }

    /// INVARIANT: Resolve every image or refuse execution; an accepted attachment must
    /// never silently disappear from a queued or recovered turn.
    pub fn resolve_message_image_hashes(
        &self,
        hashes: &[String],
    ) -> Result<Option<Vec<crate::engine::types::ChatImage>>, BoxError> {
        resolve_message_images(self.workspace_path(), hashes)
    }

    pub fn start_event_wait_dispatcher(self: &Arc<Self>) {
        if let Some(s) = self.event_wait_service() {
            s.start_event_wait_dispatcher();
        }
    }

    pub fn start_wait_reentry_consumer(self: &Arc<Self>) {
        if let Some(s) = self.event_wait_service() {
            s.start_wait_reentry_consumer();
        }
    }

    pub async fn run_wait_reentry(
        &self,
        thread_id: Uuid,
        reentry: WaitReentry,
        is_coding_agent: bool,
    ) {
        if let Some(s) = self.event_wait_service() {
            s.run_wait_reentry(thread_id, reentry, is_coding_agent)
                .await;
        }
    }

    pub async fn rebuild_event_waits(&self) -> usize {
        match self.event_wait_service() {
            Some(s) => s.rebuild_event_waits().await,
            None => 0,
        }
    }

    pub async fn refire_unresolved_wait_reentries(&self) -> usize {
        match self.event_wait_service() {
            Some(s) => s.refire_unresolved_wait_reentries().await,
            None => 0,
        }
    }

    pub async fn cancel_event_wait(
        &self,
        thread_id: Uuid,
        wait_id: Uuid,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> CancelWaitOutcome {
        match self.event_wait_service() {
            Some(s) => s.cancel_event_wait(thread_id, wait_id, cause, actor).await,
            None => CancelWaitOutcome::NotLive,
        }
    }

    pub async fn cancel_event_waits_for_thread(
        &self,
        thread_id: Uuid,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> usize {
        match self.event_wait_service() {
            Some(s) => {
                s.cancel_event_waits_for_thread(thread_id, cause, actor)
                    .await
            }
            None => 0,
        }
    }

    pub async fn drop_waits_for_thread(&self, thread_id: Uuid) -> usize {
        match self.event_wait_service() {
            Some(s) => s.drop_waits_for_thread(thread_id).await,
            None => 0,
        }
    }

    pub async fn cancel_event_waits_watching(
        &self,
        thread_id: Uuid,
        event_type: &str,
        cause: EventWaitCancelCause,
        actor: Option<MessageOrigin>,
    ) -> usize {
        match self.event_wait_service() {
            Some(s) => {
                s.cancel_event_waits_watching(thread_id, event_type, cause, actor)
                    .await
            }
            None => 0,
        }
    }

    pub async fn list_event_waits_for_thread(&self, thread_id: Uuid) -> Vec<EventWaitView> {
        match self.event_wait_service() {
            Some(s) => s.list_event_waits_for_thread(thread_id).await,
            None => Vec::new(),
        }
    }

    pub async fn list_event_waits_text(&self, thread_id: Uuid) -> String {
        match self.event_wait_service() {
            Some(s) => s.list_event_waits_text(thread_id).await,
            None => "No event waits are currently active on this thread.".into(),
        }
    }

    pub async fn list_event_waits_tool(
        &self,
        thread_id: Uuid,
        args: &Value,
    ) -> Result<String, String> {
        let Some(s) = self.event_wait_service() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        s.list_event_waits_tool(thread_id, args).await
    }

    pub async fn cancel_event_waits_for_agent(
        &self,
        thread_id: Uuid,
        wait_id: Option<Uuid>,
        on: Option<&str>,
        all: bool,
    ) -> CancelEventWaitOutcome {
        match self.event_wait_service() {
            Some(s) => {
                s.cancel_event_waits_for_agent(thread_id, wait_id, on, all)
                    .await
            }
            None => CancelEventWaitOutcome::Refused(EVENT_WAIT_UNREGISTERED.into()),
        }
    }

    pub async fn register_event_wait(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
        args: &Value,
    ) -> AwaitEventOutcome {
        match self.event_wait_service() {
            Some(s) => s.register_event_wait(thread_id, tool_use_id, args).await,
            None => AwaitEventOutcome::Refused(EVENT_WAIT_UNREGISTERED.into()),
        }
    }

    pub async fn pending_event_wait_cards(
        &self,
        thread_id: Uuid,
        wait_id: Uuid,
        after: i64,
    ) -> Result<Option<PendingCardPage>, sqlx::Error> {
        let Some(s) = self.event_wait_service() else {
            return Ok(None);
        };
        s.pending_event_wait_cards(thread_id, wait_id, after).await
    }

    pub async fn pending_wake(&self, thread_id: Uuid) -> Option<PendingWake> {
        self.event_wait_service()?.pending_wake(thread_id).await
    }

    pub async fn arm_wait_for_running_background_tasks(
        &self,
        thread_id: Uuid,
        turn: OwnerTurn,
    ) -> Vec<String> {
        match self.event_wait_service() {
            Some(s) => {
                s.arm_wait_for_running_background_tasks(thread_id, turn)
                    .await
            }
            None => Vec::new(),
        }
    }

    pub async fn stop_background_task_as(
        &self,
        issuer: Uuid,
        task_id: &str,
    ) -> Option<StoppedTask> {
        self.event_wait_service()?
            .stop_background_task_as(issuer, task_id)
            .await
    }

    pub async fn stop_background_tasks_of(&self, thread_id: Uuid) -> Vec<StoppedTask> {
        match self.event_wait_service() {
            Some(s) => s.stop_background_tasks_of(thread_id).await,
            None => Vec::new(),
        }
    }

    pub async fn settle_abandoned_background_tasks(
        &self,
        boot_stages: &mut crate::boot_report::BootStageTimer,
    ) -> usize {
        match self.event_wait_service() {
            Some(s) => s.settle_abandoned_background_tasks(boot_stages).await,
            None => 0,
        }
    }

    pub async fn settle_running_background_tasks_at_teardown(&self) -> usize {
        match self.event_wait_service() {
            Some(s) => s.settle_running_background_tasks_at_teardown().await,
            None => 0,
        }
    }

    pub async fn switch_cache_keep_alive(
        &self,
        thread_id: Uuid,
        switch: KeepAliveSwitch,
        meta: EventMeta,
    ) -> Result<(), BoxError> {
        let Some(s) = self.event_wait_service() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        s.switch_cache_keep_alive(thread_id, switch, meta).await
    }

    pub async fn warm_line_keep_alive(
        &self,
        thread_id: Uuid,
    ) -> Result<CacheKeepAliveStatus, sqlx::Error> {
        match self.event_wait_service() {
            Some(s) => s.warm_line_keep_alive(thread_id).await,
            None => Ok(CacheKeepAliveStatus::not_kept(
                CacheKeepAliveNotKeptReason::NothingPending,
            )),
        }
    }

    pub async fn walk_question_batch(
        &self,
        thread_id: Uuid,
        outer_tool_use_id: &str,
        questions: &Value,
        message: Option<CardMessage<'_>>,
        asker: QuestionAsker,
    ) -> Result<QuestionWalkOutcome, QuestionWalkError> {
        let Some(s) = self.event_wait_service() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        s.walk_question_batch(thread_id, outer_tool_use_id, questions, message, asker)
            .await
    }

    pub async fn execute_thread_queue_entry(
        self: Arc<Self>,
        entry: ExecutableEntry,
    ) -> Result<(), BoxError> {
        let Some(s) = self.event_wait_service() else {
            return Err(EVENT_WAIT_UNREGISTERED.into());
        };
        s.execute_thread_queue_entry(entry).await
    }
}
