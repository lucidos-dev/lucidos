//! EventBus — single emission point for all domain events.
//!
//! Producers call typed methods (`emit_thread`, `emit_notification`, etc.).
//! The bus drives an in-tx pipeline that persists the event, updates projections,
//! and captures a post-projection aggregate snapshot — then commits and broadcasts
//! the snapshot to consumers. Consumers (SSE, memory indexer, etc.) subscribe
//! independently and observe events only after `tx.commit()`.
//!
//! See the [`EventBus`] struct doc-comment for the full two-contract surface:
//! the six-phase in-emit pipeline (Serialize → Validate → Persist → Project →
//! CaptureAggregate → PostCommit) and the post-commit subscriber contract.

/// Transaction-bound command work, executed only on a live accepted append.
type MutationFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'a>>;
type ThreadMutation =
    Box<dyn for<'a> FnOnce(&'a mut sqlx::PgConnection) -> MutationFuture<'a> + Send>;

enum ThreadAppendEffect<'a> {
    Reaction(&'a mut reactions::Change),
    DeliverReaction(Uuid, &'a mut reactions::Delivery),
    RetireAgentQuestions {
        answer: AnswerKind,
        tool_use_ids: &'a mut Vec<String>,
    },
    Mutation(ThreadMutation),
    TriggerWrite(Box<SystemEvent>),
    QueueDrop(Box<SystemEvent>),
    QuestionOptionEvents(Vec<SystemEvent>),
    /// The domain events an allowing *event hook* returned (ADR 0746).
    HookReturned {
        events: Vec<SystemEvent>,
        parked: Option<parked_hook_start::ParkedHookDisposition>,
    },
    ParkHookStart(Box<ParkHookStart>),
    /// Append only while the owner's Stop still stands, read under the append lock.
    WhileStopped,
    DiscardSavedDraft {
        revision: i64,
        epoch: i64,
    },
    /// Settle where a run's failure lands, read under the append lock.
    RunCheck(late_failure::RunCheck),
}

use async_trait::async_trait;
use chrono::Utc;
use sqlx::PgPool;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use crate::engine::thread_events::{AnswerKind, CancelCause, EventChannel, EventMeta, ThreadEvent};
use crate::engine::thread_lifecycle::{
    self, ArchiveState, ChangeStateKind, ThreadStatus, ThreadType,
};
use crate::engine::trigger_context::{current_event_trigger_depth, current_trigger_id};

/// CC session-end status — always `'idle'`. A proposed change is a review
/// artifact, not a parked loop, so it does not block the parent's "is my
/// child still working?" rollup. Pending review surfaces via the `proposed`
/// change state (and `is_blocking` clause 3) instead.
pub(super) const STATUS_FROM_PROPOSED_CHANGE: &str = ThreadStatus::Idle.sql_literal();

/// The `status` values that are a **verdict about how the turn ended**, rather
/// than a resting state the next event may freely overwrite. Both are written by
/// exactly one place each: `'failed'` by `ResponseFailed` and by
/// `AbortCause::status_sql()`'s fall-through arm, `'paused'` by that same
/// function's `promises_auto_resume` arm (the user's own *Switch to new version*
/// interrupted the turn, and the engine is bringing it back).
///
/// They share this list because they share the hazard: each is emitted at the
/// moment a coding-agent turn dies, and each is followed by that turn's trailing
/// events. See [`preserving_verdict`].
///
/// **These two are the whole set, and that is load-bearing.** A third value
/// escaping into an abort's status write is not a widening of the list, it is a
/// hole in it. `status_sql` used to answer `'waiting'` whenever a change was
/// pending, and the drain then overwrote it within milliseconds. Say the verdict
/// here, and let the reader rank it against a pending change.
pub(super) const PRESERVED_STATUS_VERDICTS: &[ThreadStatus] =
    &[ThreadStatus::Failed, ThreadStatus::Paused];

/// [`PRESERVED_STATUS_VERDICTS`] as a SQL `IN (...)` body. Built once: the
/// projection interpolates it on every status write.
pub(super) static PRESERVED_STATUS_VERDICTS_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| {
        PRESERVED_STATUS_VERDICTS
            .iter()
            .map(|v| v.sql_literal())
            .collect::<Vec<_>>()
            .join(",")
    });

/// Wrap a `status` target so a verdict already on the row survives.
///
/// A verdict (see [`PRESERVED_STATUS_VERDICTS`]) is a statement about how the
/// turn ended: it failed, or an engine restart interrupted it. Only a real start
/// event (`MessageReceived`, `CodingAgentUserMessageSent`, `PromptInjected`,
/// `CodingAgentPromptSent`, `ContinuationRequested`, …) may clear one, because
/// only those mean new work was actually requested. Every event that merely
/// *closes out* the ended turn has to leave the verdict alone, or the status dot
/// reverts to idle while the interruption or failure still stands.
///
/// This matters far more for coding agents than for the Lucidos Agent, which
/// is why the two channels visibly disagreed before this was applied
/// uniformly. A chat turn's loop emits nothing after its own terminator, so
/// its verdict is never touched. A coding-agent turn emits four more things:
/// the subprocess's trailing drain output, the `ChangeProposed` it commits on
/// its way out, `CodingAgentIdled`, and `SessionEnded`. Each used to write a
/// status and, between them, they walked an interrupted thread back to
/// `'idle'`. The drain is not suppressed by `external_terminal_emitted`, which
/// covers the duplicate terminal rather than the activity stream.
///
/// Not expressible in the coarse `StatusRule` model that
/// `thread_lifecycle::status_transitions()` publishes, so the contract table
/// stays as-is and this guard lives in the projection SQL — see the note on
/// `CodingAgentIdled` there. The `terminal_events_never_set_running`
/// invariant describes completed work; an eligible automatic successor instead
/// keeps its thread running across these process boundaries.
pub(super) fn preserving_verdict(target: &str) -> String {
    format!(
        "CASE WHEN status IN ({verdicts}) THEN status ELSE {target} END",
        verdicts = &*PRESERVED_STATUS_VERDICTS_SQL,
    )
}

const TURN_END_EVENT_TYPES: &[&str] = &[
    "ResponseGenerated",
    "ResponseFailed",
    "ResponseCanceled",
    "ResponseAborted",
];

const TURN_START_EVENT_TYPES: &[&str] = &[
    "MessageReceived",
    "CodingAgentUserMessageSent",
    "PromptInjected",
    "CodingAgentPromptSent",
    "ContinuationRequested",
];

const PROCESS_TURN_START_EVENT_TYPES: &[&str] = &["SessionStarted", "CodingAgentInputRead"];

fn turn_boundary_event_types() -> impl Iterator<Item = &'static str> {
    TURN_END_EVENT_TYPES
        .iter()
        .chain(TURN_START_EVENT_TYPES)
        .copied()
}

const STARTED_INPUT_SQL: &str =
    "(e.event_type <> 'CodingAgentInputRead' OR e.payload->>'started_turn' = 'true')";

/// INVARIANT: SQL for "event `e` was not taken back". A message taken back
/// before it was read runs no turn, and neither does the prompt that forwarded it.
const NOT_TAKEN_BACK_SQL: &str = "NOT EXISTS (SELECT 1 FROM events taken \
     WHERE taken.thread_id = e.thread_id AND taken.event_type = 'QueuedMessageRemoved' \
       AND taken.payload->>'removed_message_id' IN (e.id::text, e.payload->>'input_event_id'))";

/// SQL scalar for the newest durable turn start, ordered by event sequence.
pub fn newest_turn_start_sequence_sql(thread: &str) -> String {
    newest_turn_start_where_sql(thread, "TRUE")
}

/// [`newest_turn_start_sequence_sql`], skipping messages that were taken back.
fn newest_kept_turn_start_sequence_sql(thread: &str) -> String {
    newest_turn_start_where_sql(thread, NOT_TAKEN_BACK_SQL)
}

fn newest_turn_start_where_sql(thread: &str, condition: &str) -> String {
    let starts = quoted_list(
        TURN_START_EVENT_TYPES
            .iter()
            .chain(PROCESS_TURN_START_EVENT_TYPES)
            .copied()
            .chain([
                "ChildThreadCompleted",
                "TriggerStarted",
                "ContinuationStarted",
                "OrphanRecoveryStarted",
            ]),
    );
    format!(
        "(SELECT e.sequence FROM events e WHERE e.thread_id = {thread} \
          AND e.event_type IN ({starts}) AND {STARTED_INPUT_SQL} AND {condition} \
          ORDER BY e.sequence DESC LIMIT 1)"
    )
}

/// Durable evidence that a process finished its turn, even when a successor
/// keeps the thread running. Startup/input takes ownership of the next turn.
pub fn between_turns_sql(thread: &str) -> String {
    let boundaries = quoted_list(
        turn_boundary_event_types()
            .chain(["CodingAgentIdled", "SessionEnded"])
            .chain(PROCESS_TURN_START_EVENT_TYPES.iter().copied()),
    );
    format!(
        "COALESCE((SELECT e.event_type IN ('ResponseGenerated', 'ResponseFailed', \
          'ResponseCanceled', 'ResponseAborted', 'CodingAgentIdled', 'SessionEnded') \
          FROM events e WHERE e.thread_id = {thread} AND e.event_type IN ({boundaries}) \
          AND NOT (e.event_type = 'SessionEnded' AND e.payload->>'reason' = 'stale_resume') \
          AND {STARTED_INPUT_SQL} \
          ORDER BY e.sequence DESC LIMIT 1), FALSE)"
    )
}

/// SQL boolean: the newest turn boundary of the thread named by `thread_id_text`
/// (a SQL expression of type text) is a redirect cancel. The engine interrupted
/// that turn to carry the work on, and the redirected turn has not started yet.
/// A start event after the cancel is the redirected turn, so the answer turns to
/// FALSE. A thread with no boundary at all is FALSE too.
///
/// One definition for the fan-in (`turn_ended_as_redirect`) and the thread
/// status projection, which keeps a redirected thread `running` between turns.
/// The redirect causes come from [`CancelCause::is_redirect`].
pub(super) fn turn_ended_as_redirect_sql(thread_id_text: &str) -> String {
    let boundaries = quoted_list(turn_boundary_event_types());
    let redirects = quoted_list(
        CancelCause::ALL
            .into_iter()
            .filter(|cause| cause.is_redirect())
            .map(CancelCause::as_str),
    );
    format!(
        "COALESCE((SELECT e.event_type = 'ResponseCanceled' \
                          AND e.payload->>'cause' IN ({redirects}) \
                   FROM events e \
                   WHERE e.aggregate_id = {thread_id_text} \
                     AND e.event_type IN ({boundaries}) \
                   ORDER BY e.sequence DESC LIMIT 1), FALSE)"
    )
}

fn personal_reader_devices(
    reader_devices: &[String],
    actor: Option<&crate::engine::thread_events::MessageOrigin>,
) -> Vec<String> {
    let mut devices = reader_devices.to_vec();
    if let Some(crate::engine::thread_events::MessageOrigin::Device { device_id }) = actor {
        if !devices.contains(device_id) {
            devices.push(device_id.clone());
        }
    }
    devices
}

fn quoted_list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items
        .map(|item| format!("'{item}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Wrap a `status` target so a thread between a redirect's cancel and its
/// resumed turn stays as it is. See [`turn_ended_as_redirect_sql`]. The
/// closing-out events of the interrupted run (`CodingAgentIdled`,
/// `SessionEnded`) use it, so the status does not flicker to `idle` in the gap.
pub(super) fn keeping_status_across_redirect(target: &str) -> String {
    format!(
        "CASE WHEN {redirected} THEN status ELSE {target} END",
        redirected = turn_ended_as_redirect_sql("thread_summaries.thread_id::text"),
    )
}

/// SET fragment for a fact about the branch: the SQL boolean `has_work` says
/// whether it differs from main. A pending change keeps the change state
/// `proposed`, and work that stays `unproposed` keeps its reason (ADR 0400).
/// Postgres evaluates every SET against the old row, so both arms read the
/// state from before this write.
pub fn branch_work_sql(has_work: &str) -> String {
    let proposed = ChangeStateKind::Proposed.as_str();
    let unproposed = ChangeStateKind::Unproposed.as_str();
    let none = ChangeStateKind::None.as_str();
    format!(
        "coding_agent_change_state = CASE WHEN coding_agent_change_state = '{proposed}' \
            THEN '{proposed}' WHEN {has_work} THEN '{unproposed}' ELSE '{none}' END, \
         coding_agent_unproposed_reason = CASE \
            WHEN coding_agent_change_state = '{unproposed}' AND {has_work} \
            THEN coding_agent_unproposed_reason END"
    )
}

/// SET fragment that clears the CC-state columns on `thread_summaries` that
/// events own, used identically by `ChangeApplied`, `ChangeDiscarded`, and
/// `ThreadArchived`. A pending change stays `proposed` here: it follows the
/// `changes` table (`ChangesProjection::sync_thread_proposal`).
pub(super) static CLEAR_CODING_AGENT_FLAGS: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| {
        format!(
            "coding_agent_is_external_repo = FALSE, {}",
            branch_work_sql("FALSE")
        )
    });

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

pub use lucidos_events::engine::event_bus::{
    emit_system_unless_sent, system_trigger_chain_depth, thread_trigger_chain_depth,
    trigger_chain_depth, ArtifactWriter, BusEvent, EmittedEvent, EventBusEmitter, EventEmitter,
    HistoricalReplay, SubThreadCardKind, SystemEvent, THREAD_APPEND_LOCK_CLASS,
};

/// The chain depth an event belongs to, resolved from both carriers.
///
/// A thread event has two: the emitting task's scope, and the registration the
/// Thread Queue made for that thread. They disagree whenever a task is too deep
/// in a spawn tree for the scope to reach it, which is most of a coding-agent
/// session. Take the deeper of the two.
///
/// The direction matters. Under-counting re-opens the loop the cap exists to
/// end, and does it silently. Over-counting suppresses a fire, which the cap
/// notification now names for the user. Prefer the recoverable error.
fn emit_depth(event: &BusEvent) -> u32 {
    match event {
        BusEvent::Thread { thread_id, .. } => thread_emit_depth(*thread_id),
        BusEvent::System(_) => current_event_trigger_depth(),
    }
}

/// The events row one append writes.
struct NewEventRow<'a> {
    id: Uuid,
    aggregate: &'a str,
    aggregate_id: &'a str,
    event_type: &'a str,
    payload: &'a serde_json::Value,
    /// What the broadcast carries to the trigger matcher, so a replay of the
    /// row dispatches the same way: the depth and the emitting trigger.
    trigger_chain_depth: u32,
    emitting_trigger_id: Option<&'a str>,
}

/// A system event whose row has committed and whose broadcast has not gone out.
#[doc(hidden)]
pub struct CommittedSystemEvent {
    event_id: Uuid,
    #[doc(hidden)]
    pub seq: i64,
    event: SystemEvent,
    depth: u32,
    emitting_trigger_id: Option<String>,
    ticket: AppendTicket,
}

/// [`emit_depth`] for a caller that has the thread id but no `BusEvent` yet.
pub(crate) fn thread_emit_depth(thread_id: Uuid) -> u32 {
    let registered =
        crate::engine::trigger_context::chain_depth_for_thread(thread_id).unwrap_or_default();
    current_event_trigger_depth().max(registered)
}

mod auto_resume_hold;
pub(crate) use auto_resume_hold::AutoResumeHolds;

mod parent_wake_hold;
use parent_wake_hold::ParentWakeHold;

#[doc(hidden)]
pub mod parent_callback;
use parent_callback::FanInLocks;
pub use parent_callback::{
    batch_still_working_sql, integrated_awaits_child_report_sql, wait_delivered_report_sql,
    ChildSettle, Delivery,
};

#[doc(hidden)]
pub mod append_horizon;
const CARD_TOPOLOGY_LOCK: i64 = i64::from_be_bytes(*b"cardtree");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntegratedChildMoveRefused;

impl std::fmt::Display for IntegratedChildMoveRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("An integrated sub-thread must stay with its parent.")
    }
}

impl std::error::Error for IntegratedChildMoveRefused {}

pub(crate) mod card_slot;
pub use card_slot::{prompt_resolution_id, CardSlotTaken};
mod diagnostic_bundles;
mod domain_events;
pub use domain_events::validate_question_option_events;
mod draft_submission;
mod hook_gate;
mod parked_hook_start;
pub use hook_gate::{Asked, AskedLaneLanding, HookRefusal};
pub use parked_hook_start::ParkHookStart;
mod internal_faults;
pub mod late_failure;
mod oauth_redaction;
mod ordinary_submission;
pub mod reactions;
pub mod spend_cap;
pub mod turn_state;
pub use append_horizon::committed_event_horizon;
pub use append_horizon::Append;
pub use draft_submission::PreparedDraftSubmission;
pub use ordinary_submission::ordinary_message_id;
pub use ordinary_submission::{
    OrdinaryAcceptance, OrdinarySubmissionIntent, OrdinarySubmissionReceipt,
};

#[doc(hidden)]
pub mod append_ticket;

#[cfg(test)]
mod test_rows;
use append_ticket::{AppendTicket, AppendTickets};

#[doc(hidden)]
pub mod lag_replay;
pub use lag_replay::ReplayWindow;
use lag_replay::UnbroadcastRows;
pub use {lag_replay::LagReplay, lag_replay::ReplayScope};

// ---------------------------------------------------------------------------
// EventBus
// ---------------------------------------------------------------------------

pub use lucidos_events::EmitResult;

pub struct AgentQuestionRetirement {
    pub boundary: EmitResult,
    pub answer: AnswerKind,
    pub tool_use_ids: Vec<String>,
}

/// Whether a failed [`EventBus::emit`] lost at the unique index `index`.
///
/// An index such as `events_permission_spent_unique` is a claim: the emit
/// that loses it is a refused caller, not a broken store.
pub fn violates_unique_index(
    error: &(dyn std::error::Error + Send + Sync + 'static),
    index: &str,
) -> bool {
    error
        .downcast_ref::<sqlx::Error>()
        .and_then(sqlx::Error::as_database_error)
        .and_then(|db| db.constraint())
        == Some(index)
}

/// A thread event that [`EventBus::append_thread_events`] has persisted and
/// projected inside its transaction, waiting for the commit to publish it.
struct StagedThreadEvent {
    event_id: Uuid,
    seq: i64,
    event: ThreadEvent,
    meta: EventMeta,
    aggregate: Option<crate::core::store::ThreadAggregate>,
    ancestor_aggregates: Vec<crate::core::store::ThreadAggregate>,
    side_effects: Vec<BusEvent>,
    /// See [`projection::propagation::ArchiveInputSample`].
    archive_recount_anchors: Vec<Uuid>,
}

async fn public_aggregate<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    thread_id: Uuid,
    masks: &[String],
) -> Option<crate::core::store::ThreadAggregate> {
    match crate::core::store::fetch_public_thread_aggregate(executor, thread_id, masks).await {
        Ok(aggregate) => aggregate,
        Err(error) => {
            crate::log_legacy!(
                "[EventBus] Withholding thread aggregate for {}: {}",
                thread_id,
                error
            );
            None
        }
    }
}

/// Wake-up signal the child→parent fan-in fires when a child thread reaches
/// a terminal event. The typed `ChildThreadCompleted` row on the parent's
/// history holds all semantic content; this struct carries only the
/// identifiers needed to drive the parent's run-loop entry and stamp the
/// resulting response panel's `request_event_id`.
#[derive(Debug)]
pub struct ParentCallback {
    pub parent_thread_id: Uuid,
    pub child_thread_id: Uuid,
    pub child_completed_event_id: Uuid,
    /// The child's own terminal event, the one that drove this fan-in.
    ///
    /// Load-bearing for the stand-down gate in
    /// `notify_parent_of_child_completion`. An OR-wait naming both
    /// `CodingAgentIdled` and `ChildThreadCompleted` for one child resolves on
    /// whichever arm lands first. The delivery therefore routinely names THIS
    /// id rather than the completion card's. `None` on the boot re-fire sweep,
    /// which reads the card and not the terminal behind it. Absent means the
    /// probe abstains, and the wake is sent.
    pub child_terminal_event_id: Option<Uuid>,
    /// Parent's `is_coding_agent` flag — captured here on the existing
    /// `notify_parent_if_child` query (self-join in `thread_summaries`) so
    /// the FanOut consumer doesn't need a second roundtrip just to pick the
    /// CC vs chat routing fork.
    pub parent_is_coding_agent: bool,
}

/// A spawn command the bus sends after commit, on a directed channel the spawn
/// dispatcher drains. A broadcast lag cannot drop it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnRequest {
    /// Re-enter an interrupted coding-agent session with `--resume`, sending
    /// the continuation text in place of a new user message.
    Continue {
        thread_id: Uuid,
        /// The `ContinuationRequested` event id: the idempotency key.
        event_id: Uuid,
    },
}

/// Channel capacity for the event broadcast.
pub const BUS_CAPACITY: usize = 4096;

/// Single entry point for every domain event. Carries two distinct contracts:
///
/// # In-emit pipeline (6 phases, in this order)
///
/// Every persisted-thread `emit()` runs the same 6-phase pipeline. Each phase
/// is marked in source with a `// === Phase: <Name> ===` banner; the
/// `emit_pipeline_has_six_named_phases_in_order` test pins the ordering.
///
/// The transaction opens with [`EventBus::begin_append`], before any phase. Its
/// in-flight append lock is what makes a committed horizon readable (ADR 0364).
///
/// An *atomic emit* ([`EventBus::emit_atomically`]) runs phases 1 to 4 once per
/// event inside one transaction, then PostCommit for all of them.
///
/// 0. **Serialize** — take the thread append lock, the transaction's second
///    lock after the in-flight append lock. A thread's events therefore commit
///    in sequence order, which every `sequence > after` catch-up relies on
///    (ADR 0360).
/// 1. **Validate** — pre-INSERT checks (e.g. `request_event_id` existence) that
///    read the same tx snapshot the upcoming Persist will use. May short-circuit
///    with `Err` before any events row is written, or with `Ok(None)` for an
///    event a guard drops (a stale reply sighting, a moved child's card).
/// 2. **Persist** — INSERT into the `events` table. Assigns the bigserial
///    sequence that drives every downstream consumer's ordering.
/// 3. **Project** — update derived state (`thread_summaries` and friends) in
///    the same tx. Cascades through parent rollup (`propagate_blocking_change`)
///    internally; returns side-effect events to fire in PostCommit and the list
///    of ancestor thread_ids whose `blocking_descendant_count` changed.
/// 4. **CaptureAggregate** — in-tx read-your-write fetches of the emitting
///    thread's aggregate and each affected ancestor's aggregate. Captured here
///    (still inside the tx) so subscribers see snapshots that match exactly
///    this event's post-state — no race with a concurrent emit committing
///    between the projection update and the broadcast.
/// 5. **PostCommit** — commit the tx, then fan out: broadcast on `event_tx` to
///    `subscribe()` consumers, send a `ContinuationRequested` on
///    `spawn_request_tx`, rebroadcast each affected ancestor's aggregate,
///    wake the parent agent session via `parent_callback_tx`, and replay
///    Project's side-effects via recursive `emit()` calls.
///
/// The banners live in `append_thread_events`. New code there declares its
/// phase by sitting under the matching banner. Phases 0 to 4 share one
/// transaction, which validate-reads-projection and the CaptureAggregate
/// read-your-write guarantee both need. `append_system_event` and the
/// transient arms run a subset: no Serialize or Validate for system events,
/// and no CaptureAggregate for transient events.
///
/// # Post-commit subscriber contract
///
/// Two consumer surfaces, each with a different shape:
///
/// - **Broadcast subscribers** — call [`subscribe()`](EventBus::subscribe) to
///   get a [`broadcast::Receiver<EmittedEvent>`]. Every subscriber observes
///   every event after `tx.commit()`. No ordering between subscribers is
///   guaranteed. Channel capacity is [`BUS_CAPACITY`]; slow subscribers receive
///   `RecvError::Lagged`, and a lag must never drop work. A subscriber that
///   mirrors state re-reads it. One that acts per event subscribes through
///   [`LagReplay::subscribe`] and replays the rows it missed, as the scheduler
///   does for trigger fires.
/// - **Parent callbacks** — directed (not broadcast). The child→parent fan-in
///   sent on `parent_callback_tx` wakes the parent agent session's runtime
///   when a child thread reaches a terminal event. The lone consumer is the
///   `ParentCallback` receiver returned from [`EventBus::new`]; the channel is
///   unbounded.
/// - **Spawn requests** — directed, unbounded. Every committed
///   `ContinuationRequested` sends a [`SpawnRequest`] to the one consumer that
///   took [`EventBus::take_spawn_requests`]. The channel exists from `new`, so
///   a request emitted before the consumer starts waits for it.
///
/// The bus does not run projections in subscribers. Projections are part of
/// the write (Phase 3) and must observe read-your-write against the same tx as
/// Validate — moving them to a subscriber would break next-emit validation.
#[derive(Clone)]
pub struct EventBus {
    pub input_order: crate::engine::thread_events::input_order::InputOrder,
    accepted_input_turns:
        std::sync::Arc<std::sync::Mutex<std::collections::HashMap<Uuid, AcceptedInputTurns>>>,
    spend_cap_holds:
        std::sync::Arc<tokio::sync::Mutex<lucidos_events::llm::spend_cap::SpendCapHolds>>,
    pool: PgPool,
    /// Broadcast channel for the post-commit subscriber contract — every
    /// `subscribe()` returns a `Receiver` cloned from here. Sent to once per
    /// emit (plus once per affected ancestor for rebroadcast). See struct
    /// doc-comment § Post-commit subscriber contract.
    event_tx: broadcast::Sender<EmittedEvent>,
    ongoing_pokes: std::sync::Arc<ongoing_pokes::OngoingPokes>,
    /// Directed mpsc for the child→parent fan-in. Distinct from `event_tx` —
    /// broadcast subscribers do NOT see these; the lone consumer is the
    /// `ParentCallback` receiver returned from [`EventBus::new`]. Fired in
    /// PostCommit via `notify_parent_if_child` when a child thread reaches a
    /// terminal event so the parent agent session wakes its run-loop.
    parent_callback_tx: mpsc::UnboundedSender<ParentCallback>,
    spawn_request_tx: mpsc::UnboundedSender<SpawnRequest>,
    /// The receiving end of `spawn_request_tx`, until the spawn dispatcher
    /// takes it. Shared so every clone of the bus hands out the same one.
    spawn_request_rx:
        std::sync::Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<SpawnRequest>>>>,
    /// Rows whose `archivable_sub_thread_count`, and every ancestor's, a
    /// committed event may have moved. Sent after commit. The engine-tier
    /// recount worker that took [`EventBus::take_archive_recounts`] drains it.
    archive_recount_tx: mpsc::UnboundedSender<Uuid>,
    archive_recount_rx: std::sync::Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<Uuid>>>>,
    changes_projection: crate::core::changes_projection::ChangesProjection,
    /// Children the engine is about to auto-resume, so `notify_parent_if_child`
    /// withholds their completion card. See [`AutoResumeHolds`].
    auto_resume_holds: AutoResumeHolds,
    /// Parent wakes queued during boot recovery and teardown. See
    /// [`ParentWakeHold`].
    parent_wake_hold: ParentWakeHold,
    /// Serialize sibling report selection and settlement after terminal projection.
    fan_in_locks: FanInLocks,
    /// Rows written without a broadcast. A [`LagReplay`] skips them, because
    /// no live subscriber saw them and none was meant to.
    unbroadcast: UnbroadcastRows,
    /// Every persisted append in flight. A [`LagReplay`] opens from them.
    append_tickets: AppendTickets,
    /// Threads running a *cache keep-alive* turn, whose output the projection
    /// skips. See [`projection::keep_alive`].
    keep_alive_turns: projection::keep_alive::KeepAliveTurns,
    /// The armed *event hooks* and the runner that asks them. See
    /// [`EventBus::ask_hooks`].
    hook_gate: std::sync::Arc<hook_gate::HookGate>,
    /// Validator supplied by the engine's `AgentRegistry` to check saved-draft
    /// coding selections against registered drivers.
    coding_selection_validator: std::sync::Arc<
        std::sync::RwLock<
            Option<std::sync::Arc<dyn crate::core::draft_submission::CodingSelectionValidator>>,
        >,
    >,
}

/// A provisional runtime turn must exist before its queue row becomes visible.
/// Failed or canceled acceptance removes it; committed work keeps it until dispatch.
struct AcceptedInputTurns {
    thread: Uuid,
    message: Uuid,
    turn: Option<crate::engine::thread_events::input_order::InputTurn>,
    // Joined immediately after `turn`, under the same append lock. Retaining
    // this barrier makes an unrecorded executor failure block successors even
    // after the executor drops its own turn. Recording releases the barrier;
    // its predecessor wait still enforces execution-time routing order.
    recording_barrier: crate::engine::thread_events::input_order::InputTurn,
}

struct AcceptedInputRegistration<'a> {
    bus: &'a EventBus,
    entry: Uuid,
    committed: bool,
}

impl AcceptedInputRegistration<'_> {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for AcceptedInputRegistration<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.bus.release_accepted_input(self.entry);
        }
    }
}

impl EventBus {
    pub fn new(pool: PgPool) -> (Self, mpsc::UnboundedReceiver<ParentCallback>) {
        let (event_tx, _) = broadcast::channel(BUS_CAPACITY);
        let (parent_callback_tx, parent_callback_rx) = mpsc::unbounded_channel();
        let (spawn_request_tx, spawn_request_rx) = mpsc::unbounded_channel();
        let (archive_recount_tx, archive_recount_rx) = mpsc::unbounded_channel();
        let changes_projection =
            crate::core::changes_projection::ChangesProjection::new(pool.clone());
        (
            Self {
                input_order: Default::default(),
                accepted_input_turns: Default::default(),
                spend_cap_holds: Default::default(),
                pool,
                event_tx,
                ongoing_pokes: Default::default(),
                parent_callback_tx,
                spawn_request_tx,
                spawn_request_rx: std::sync::Arc::new(std::sync::Mutex::new(Some(
                    spawn_request_rx,
                ))),
                archive_recount_tx,
                archive_recount_rx: std::sync::Arc::new(std::sync::Mutex::new(Some(
                    archive_recount_rx,
                ))),
                changes_projection,
                auto_resume_holds: AutoResumeHolds::default(),
                parent_wake_hold: ParentWakeHold::default(),
                fan_in_locks: FanInLocks::default(),
                unbroadcast: UnbroadcastRows::default(),
                append_tickets: AppendTickets::default(),
                keep_alive_turns: Default::default(),
                hook_gate: Default::default(),
                coding_selection_validator: Default::default(),
            },
            parent_callback_rx,
        )
    }

    pub fn set_coding_selection_validator(
        &self,
        validator: std::sync::Arc<dyn crate::core::draft_submission::CodingSelectionValidator>,
    ) {
        *self
            .coding_selection_validator
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(validator);
    }

    pub fn coding_selection_validator(
        &self,
    ) -> Option<std::sync::Arc<dyn crate::core::draft_submission::CodingSelectionValidator>> {
        self.coding_selection_validator
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Runtime ownership only: durable membership lives in the queue projection.
    /// Register before committing: even a periodic drain must find the turn.
    fn register_accepted_input_turn(
        &self,
        entry: Uuid,
        thread: Uuid,
        message: Uuid,
        turn: crate::engine::thread_events::input_order::InputTurn,
        order: &crate::engine::thread_events::input_order::InputOrder,
    ) -> AcceptedInputRegistration<'_> {
        let recording_barrier = order.join_recording_barrier(&turn);
        self.accepted_input_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                entry,
                AcceptedInputTurns {
                    thread,
                    message,
                    turn: Some(turn),
                    recording_barrier,
                },
            );
        AcceptedInputRegistration {
            bus: self,
            entry,
            committed: false,
        }
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn accepted_input_turns_empty_for_test(&self) -> bool {
        self.accepted_input_turns.lock().unwrap().is_empty()
    }

    pub fn take_accepted_input_turn(
        &self,
        entry: Uuid,
    ) -> Option<crate::engine::thread_events::input_order::InputTurn> {
        self.accepted_input_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&entry)
            .and_then(|input| input.turn.take())
    }

    fn release_accepted_input(&self, entry: Uuid) {
        self.accepted_input_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entry);
    }

    /// A predecessor wait must not consume a background capacity reservation.
    pub fn accepted_input_has_predecessor(&self, entry: Uuid) -> bool {
        self.accepted_input_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&entry)
            .is_some_and(|input| {
                input
                    .turn
                    .as_mut()
                    .unwrap_or(&mut input.recording_barrier)
                    .has_input_ahead()
            })
    }

    /// Boot calls this in durable acceptance order before dispatch starts.
    pub fn restore_accepted_input_turn(&self, entry: Uuid, thread: Uuid, message: Uuid) {
        self.accepted_input_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(entry)
            .or_insert_with(|| {
                let turn = self.input_order.join(thread);
                let recording_barrier = self.input_order.join_recording_barrier(&turn);
                AcceptedInputTurns {
                    thread,
                    message,
                    turn: Some(turn),
                    recording_barrier,
                }
            });
    }

    /// The database this bus persists to.
    pub fn spend_cap_holds(
        &self,
    ) -> &tokio::sync::Mutex<lucidos_events::llm::spend_cap::SpendCapHolds> {
        &self.spend_cap_holds
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The register the engine takes a hold in before it emits a terminal it
    /// intends to auto-resume past.
    pub fn auto_resume_holds(&self) -> &AutoResumeHolds {
        &self.auto_resume_holds
    }

    /// Queue every parent wake until [`Self::release_held_parent_wakes`]. Boot
    /// calls this before any recovery sweep emits, and teardown before its
    /// aborts.
    pub fn hold_parent_wakes(&self) {
        self.parent_wake_hold.engage();
    }

    /// Send every parent wake queued since [`Self::hold_parent_wakes`],
    /// and send later ones straight away. Returns how many went out.
    pub fn release_held_parent_wakes(&self) -> usize {
        let held = self.parent_wake_hold.release();
        let count = held.len();
        for callback in held {
            let child_thread_id = callback.child_thread_id;
            if let Err(e) = self.parent_callback_tx.send(callback) {
                crate::log_legacy!(
                    "[FanOut] Failed to release the boot-held parent wake for child {}: {}",
                    child_thread_id,
                    e
                );
            }
        }
        count
    }

    /// The receiver every committed `ContinuationRequested` is sent to. `None`
    /// once taken: the spawn dispatcher is its one consumer.
    pub fn take_spawn_requests(&self) -> Option<mpsc::UnboundedReceiver<SpawnRequest>> {
        self.spawn_request_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// The receiver every archivable-count recount request is sent to. `None`
    /// once taken: the recount worker is its one consumer.
    pub fn take_archive_recounts(&self) -> Option<mpsc::UnboundedReceiver<Uuid>> {
        self.archive_recount_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Ask the recount worker to recount `thread_id`'s archivable sub-thread
    /// count and every ancestor's. Call it only after the write it follows
    /// has committed, so the recount reads it.
    pub fn request_archive_recount(&self, thread_id: Uuid) {
        if let Err(e) = self.archive_recount_tx.send(thread_id) {
            crate::log_legacy!("[EventBus] Archive recount has no consumer: {}", e.0);
        }
    }

    fn send_spawn_request(&self, request: SpawnRequest) {
        if let Err(e) = self.spawn_request_tx.send(request) {
            crate::log_legacy!("[EventBus] Spawn request has no consumer: {:?}", e.0);
        }
    }

    pub fn changes_projection(&self) -> &crate::core::changes_projection::ChangesProjection {
        &self.changes_projection
    }

    /// Subscribe to every post-commit event broadcast on the bus. Returns a
    /// fresh [`broadcast::Receiver<EmittedEvent>`] independent of all other
    /// subscribers. See the [`EventBus`] struct doc-comment § Post-commit
    /// subscriber contract for the visibility and ordering guarantees:
    /// post-`tx.commit()`, post-projection (the `EmittedEvent.aggregate`
    /// reflects the just-committed projection state), no inter-subscriber
    /// ordering, [`BUS_CAPACITY`] slots before `RecvError::Lagged`.
    ///
    /// For directed child→parent wake-ups use the `ParentCallback` receiver
    /// returned from [`EventBus::new`] instead — those do NOT flow through
    /// this broadcast.
    pub fn subscribe(&self) -> broadcast::Receiver<EmittedEvent> {
        self.event_tx.subscribe()
    }

    pub async fn subscribe_ongoing_rows(
        &self,
    ) -> Result<
        (
            tokio::sync::watch::Receiver<()>,
            tokio::sync::watch::Receiver<()>,
        ),
        sqlx::Error,
    > {
        self.ongoing_pokes.subscribe(&self.pool).await
    }

    pub fn ongoing_lane_changed(&self) {
        self.ongoing_pokes.changed();
    }

    /// Clone of the underlying [`broadcast::Sender`]. Use when a consumer needs
    /// to inspect channel state (e.g. `receiver_count`, `len`) or hold onto the
    /// sender to keep the channel open across `subscribe()` calls. Same
    /// contract as [`subscribe()`](Self::subscribe).
    pub fn sender(&self) -> broadcast::Sender<EmittedEvent> {
        self.event_tx.clone()
    }

    /// Synchronously broadcast a transient, projection-free system event on the
    /// bus, bypassing the async [`emit`](Self::emit) pipeline.
    ///
    /// Use ONLY for high-frequency transient events emitted from a synchronous
    /// callback where ordering relative to a *subsequent* async `emit` matters.
    /// `BackupProgress` is the canonical case: routing each progress tick
    /// through a detached `tokio::spawn(emit(..))` let a late tick land on the
    /// wire AFTER the terminal `BackupCompleted`/`BackupFailed` that
    /// `run_backup` emits right after — re-setting the frontend's progress
    /// signal the terminal event had just cleared. A direct, in-order
    /// `event_tx.send` keeps progress strictly before the terminal event and
    /// works from both async and `spawn_blocking` contexts (the send is sync).
    ///
    /// Restricted to transient events with NO projection: it skips
    /// [`update_transient_system_projection`](Self::update_transient_system_projection),
    /// so a transient event that maintains projection state (e.g.
    /// `DeviceVisible`/`DeviceHidden`) MUST go through `emit` instead. A send
    /// error (no live subscribers) is ignored, matching `emit`'s transient arm.
    pub fn broadcast_transient_system(&self, event: SystemEvent) {
        debug_assert!(
            !event.is_persisted(),
            "broadcast_transient_system is for transient (non-persisted) system events only"
        );
        self.publish_transient_system_row(
            event,
            current_event_trigger_depth(),
            current_trigger_id(),
        );
    }

    fn publish_transient_system_row(
        &self,
        event: SystemEvent,
        depth: u32,
        emitting_trigger_id: Option<String>,
    ) {
        if matches!(event, SystemEvent::UsersChanged) {
            self.ongoing_pokes.changed();
        }
        let _ = self.event_tx.send(EmittedEvent {
            event_id: Uuid::new_v4(),
            seq: None,
            created: Utc::now(),
            typed: BusEvent::System(event),
            aggregate: None,
            depth,
            emitting_trigger_id,
        });
    }

    /// Reconcile the change state with the branch's live diff, and broadcast
    /// the updated aggregate if the state changed.
    ///
    /// Used by the coding-agent worktree's post-commit hook. This moves only
    /// between `none` and `unproposed`: a proposal (the `changes` row, the
    /// Apply button) stays owned by `ChangeProposed` at coding-agent idle.
    pub async fn refresh_branch_work_and_broadcast(
        &self,
        thread_id: Uuid,
        has_diff: bool,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let masks = crate::core::credentials::stored_oauth_values(&self.pool)
            .await
            .ok();
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(&format!(
            "UPDATE thread_summaries SET {} \
             WHERE thread_id = $1 \
               AND coding_agent_change_state <> '{}' \
               AND (coding_agent_change_state = '{}') IS DISTINCT FROM $2",
            branch_work_sql("$2"),
            ChangeStateKind::Proposed.as_str(),
            ChangeStateKind::Unproposed.as_str(),
        ))
        .bind(thread_id)
        .bind(has_diff)
        .execute(&mut *tx)
        .await?;

        if result.rows_affected() == 0 {
            tx.commit().await?;
            return Ok(false);
        }

        let aggregate = match masks {
            Some(masks) => public_aggregate(&mut *tx, thread_id, &masks).await,
            None => None,
        };
        tx.commit().await?;
        self.request_archive_recount(thread_id);

        if let Some(aggregate) = aggregate {
            let _ = self.event_tx.send(EmittedEvent {
                event_id: Uuid::new_v4(),
                seq: None,
                created: Utc::now(),
                typed: BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::CodingAgentDiffChanged { has_diff },
                    meta: EventMeta::NONE,
                },
                aggregate: Some(aggregate),
                depth: thread_emit_depth(thread_id),
                emitting_trigger_id: current_trigger_id(),
            });
        }

        Ok(true)
    }

    // ---- Shared persistence ----

    /// Take `thread_id`'s *thread append lock*, held until the transaction
    /// ends. Every append of a row carrying a `thread_id` takes it, so a
    /// thread's events commit in sequence order (ADR 0360). *Admission* takes
    /// it too, so an input's place and the thread's appends share one order
    /// (ADR 0449).
    ///
    /// **Only the in-flight append lock may come before it.** A waiter then
    /// holds just its own in-flight key, which only a horizon read waits on, so
    /// it cannot close a deadlock cycle (ADR 0364).
    #[doc(hidden)]
    pub async fn lock_thread_append(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_id: Uuid,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
            .bind(THREAD_APPEND_LOCK_CLASS)
            .bind(thread_id.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Persist an event to the events table. Returns (event_id, sequence).
    ///
    /// `created` is `clock_timestamp()`, not the transaction start: a thread
    /// event's transaction may have waited for its append lock, and its stamp
    /// must not precede the event it queued behind.
    ///
    /// Depth 0 and no emitting trigger are stored as `NULL`, which is how
    /// every older row reads.
    async fn persist(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        ticket: &AppendTicket,
        row: NewEventRow<'_>,
    ) -> Result<i64, sqlx::Error> {
        let seq: i64 = sqlx::query_scalar(
            r#"INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id,
                                   trigger_chain_depth, emitting_trigger_id)
               VALUES ($1, $2, $3, $4, $5, clock_timestamp(),
                       CASE WHEN $2 = 'thread' THEN $3::uuid ELSE NULL END,
                       NULLIF($6, 0), $7)
               RETURNING sequence"#,
        )
        .bind(row.id)
        .bind(row.aggregate)
        .bind(row.aggregate_id)
        .bind(row.event_type)
        .bind(row.payload)
        .bind(i32::try_from(row.trigger_chain_depth).unwrap_or(i32::MAX))
        .bind(row.emitting_trigger_id)
        .fetch_one(&mut **tx)
        .await?;
        ticket.learned(seq);
        turn_state::project(tx, row.id, seq, row.event_type, Some(row.aggregate_id)).await?;

        Ok(seq)
    }

    // ---- Unified emit ----

    /// Insert a backfilled / migrated event directly into the events table and
    /// broadcast it on the bus, **without** running lifecycle projections or the
    /// request_event_id foreign-key check.
    ///
    /// Use ONLY for historical replay (one-shot backfills from legacy schemas,
    /// data migrations) where the row is a derived fact about events that
    /// already happened — the projection update would either be a no-op (no
    /// lifecycle delta) or actively wrong (the historical event happened
    /// long ago, applying it to today's lifecycle state would corrupt it).
    /// The turn-state projection uses stored sequence and creation time.
    /// The deterministic id supplied by the caller plus `ON CONFLICT (id) DO
    /// NOTHING` makes the operation idempotent across retries and restarts.
    ///
    /// Broadcasting on the bus means SSE / memory indexer / any other
    /// subscriber observes the backfilled event the same way they'd observe a
    /// live emit — which is the whole point of routing through this entry
    /// point instead of a raw `sqlx::query("INSERT INTO events ...")` scattered
    /// across modules.
    ///
    /// Returns `Some(seq)` when this call inserted the row, `None` when
    /// `ON CONFLICT (id) DO NOTHING` skipped (the row was already present
    /// from a prior run). Callers that count inserts use the `Option`
    /// shape directly.
    ///
    /// `created` lets the caller stamp the historical wall-clock time of the
    /// original event so projections that group by `created` see a
    /// chronologically-accurate row; `None` stamps the insert time (right for
    /// backfills derived from data that has no original timestamp, like the
    /// `image_description` field where the description was written in place
    /// onto the source `MessageReceived` payload).
    ///
    /// It draws a sequence like any append, so it opens with
    /// [`Self::begin_append`] too (ADR 0364). A row with a `thread_id` then
    /// takes that thread's append lock, like every live append (ADR 0360).
    pub async fn replay_historical_event(
        &self,
        replay: HistoricalReplay<'_>,
    ) -> Result<Option<i64>, sqlx::Error> {
        let HistoricalReplay {
            event_id,
            aggregate,
            aggregate_id,
            event_type,
            payload,
            thread_id,
            created,
            broadcast,
        } = replay;
        let payload = self
            .redact_historical_payload(aggregate, event_type, payload)
            .await?;
        let Append { mut tx, ticket } = self.begin_append().await?;
        let mut keys = Vec::from_iter(thread_id);
        if turn_state::contributes(event_type) {
            keys.extend(aggregate_id.and_then(turn_state::canonical_thread_key));
            keys.sort_unstable();
            keys.dedup();
        }
        for key in keys {
            Self::lock_thread_append(&mut tx, key).await?;
        }
        let seq: Option<i64> = sqlx::query_scalar(
            r#"INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, thread_id, created)
               VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, clock_timestamp()))
               ON CONFLICT (id) DO NOTHING
               RETURNING sequence"#,
        )
        .bind(event_id)
        .bind(aggregate)
        .bind(aggregate_id)
        .bind(event_type)
        .bind(payload.as_ref())
        .bind(thread_id)
        .bind(created)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(seq) = seq {
            ticket.learned(seq);
            turn_state::project(&mut tx, event_id, seq, event_type, aggregate_id).await?;
        }
        tx.commit().await?;

        // Broadcast on the bus so subscribers observe the replay. Only emit
        // when the insert actually happened — re-runs (ON CONFLICT skip) must
        // not double-fire downstream consumers.
        //
        // **A system frame, even for a row that carries a `thread_id`.** That
        // is deliberate: a backfilled historical event is not a thing that just
        // happened on a thread, and broadcasting it as `BusEvent::Thread` would
        // put it through the trigger matcher, the thread projections and the
        // parent-callback fan-in as though it had. It does mean this is the one
        // place where the *matchable payload* differs between the live frame
        // and the row (`core::event_subscription`, ADR 0062): a `thread_id`
        // condition cannot match this broadcast, while the catch-up scan and
        // the arming lookback reading the row it just wrote will inject one.
        // The direction is the safe one, since such a wait resolves from the
        // scan a moment later rather than never, and the scan is what covers
        // this path anyway: a backfill runs at startup, where the wait cache is
        // still being rebuilt.
        if let (Some(seq_val), false) = (seq, broadcast) {
            self.unbroadcast.record(seq_val);
        }
        if let (Some(seq_val), true) = (seq, broadcast) {
            ticket.send(
                &self.event_tx,
                EmittedEvent {
                    event_id,
                    seq: Some(seq_val),
                    created: Utc::now(),
                    typed: BusEvent::System(SystemEvent::DomainEvent {
                        event_type: event_type.to_string(),
                        payload: payload.into_owned(),
                        depth: 0,
                        transient: false,
                        actor: None,
                    }),
                    aggregate: None,
                    // A backfill is not a link in anyone's trigger chain, and the
                    // variant above says the same thing. No trigger owns it either,
                    // so it wakes every subscriber it matches.
                    depth: 0,
                    emitting_trigger_id: None,
                },
            );
        }

        Ok(seq)
    }

    /// Emit an event and return only the persisted event_id, swallowing emit
    /// errors. Use when callers want the id (e.g. to record which `ToolCalled`
    /// triggered a spawn) but don't want to short-circuit on a bus failure.
    pub async fn emit_for_id(&self, event: BusEvent) -> Option<Uuid> {
        self.emit(event).await.ok().flatten().map(|r| r.event_id)
    }

    /// Emit and log on failure. Use when the caller wants observability for
    /// emit failures but cannot meaningfully recover (e.g. background
    /// broadcasts, projection updates after the primary work has succeeded).
    /// `ctx` should identify the call site, e.g. `"[ChangeOps] ChangeApplied"`.
    pub async fn emit_or_log(&self, event: BusEvent, ctx: &str) {
        if let Err(e) = self.emit(event).await {
            log_legacy!("[EventBus] {} emit failed: {}", ctx, e);
        }
    }

    /// [`Self::emit_or_log`] for a caller that states which trigger's fire the
    /// event belongs to, rather than inheriting it. See
    /// [`Self::emit_as_trigger`].
    pub async fn emit_or_log_as_trigger(
        &self,
        event: BusEvent,
        ctx: &str,
        emitting_trigger_id: Option<String>,
    ) {
        if let Err(e) = self.emit_as_trigger(event, emitting_trigger_id).await {
            log_legacy!("[EventBus] {} emit failed: {}", ctx, e);
        }
    }

    /// Single entry point for all events.
    /// Persistence is determined by the event's `is_persisted()` method.
    pub async fn emit(
        &self,
        event: BusEvent,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        // Read before the first `.await`, so the marker is this caller's fire
        // and not one a later hop happens to be running under.
        self.emit_as_trigger(event, current_trigger_id()).await
    }

    /// Emit on behalf of `emitting_trigger_id`'s fire, whatever task this runs
    /// on. [`Self::emit`] passes the ambient marker. Three callers state one
    /// instead: the *Thread Queue*, `emit_domain_event` and
    /// `AuxCapture::record_usage`.
    ///
    /// A queue entry's lifecycle frames go out on tasks the fire does not own.
    /// `ThreadQueued` precedes the fire, and `ThreadQueueCompleted` comes from
    /// the sibling task that joins it. Neither sees the ambient scope, so the
    /// queue states the owner it recorded on the entry.
    ///
    /// A domain event has the opposite problem. An HTTP emit runs on a request
    /// task with no ambient scope, and the fire that caused it may be another
    /// process. Its marker comes off the verified origin token (ADR 0137).
    ///
    /// A captured usage row records on its own spawned task, so the capture
    /// carries the trigger its caller knew.
    ///
    /// `None` states the opposite just as firmly. A sub-thread the fire
    /// submitted is not the fire, and must not inherit its marker. Suppressing
    /// a wake the trigger asked for is the one direction that cannot recover.
    pub async fn emit_as_trigger(
        &self,
        mut event: BusEvent,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        // Read before the first `.await`, so it is this caller's chain depth
        // and not something a later hop happens to be running under. Every
        // branch below stamps the same value onto its broadcast.
        let depth = emit_depth(&event);
        if let BusEvent::System(event) = &mut event {
            if !matches!(
                event,
                SystemEvent::InternalFaultRecorded { .. }
                    | SystemEvent::DiagnosticBundleSent { .. }
            ) {
                self.redact_system_ingress(std::slice::from_mut(event))
                    .await?;
            }
        }
        let event = match event {
            BusEvent::Thread {
                thread_id,
                event: mut te,
                mut meta,
            } => {
                if te.is_persisted() {
                    let appended = self
                        .append_thread_events(
                            thread_id,
                            vec![(te, meta)],
                            depth,
                            emitting_trigger_id,
                        )
                        .await?;
                    return Ok(appended.and_then(|results| results.into_iter().next()));
                }
                self.redact_transient_thread(&mut te, &mut meta).await?;
                BusEvent::Thread {
                    thread_id,
                    event: te,
                    meta,
                }
            }
            BusEvent::System(
                se @ (SystemEvent::InternalFaultRecorded { .. }
                | SystemEvent::DiagnosticBundleSent { .. }),
            ) => {
                return self
                    .append_diagnostic_signal(Uuid::new_v4(), se, depth, emitting_trigger_id)
                    .await;
            }
            BusEvent::System(se) if se.is_persisted() => {
                // Before the transaction: the lookup reads on its own connection.
                let se = self.with_notification_audience(se).await;
                let append = self.begin_append().await?;
                let appended = self
                    .append_system_event(append, Uuid::new_v4(), se, depth, emitting_trigger_id)
                    .await?;
                return Ok(Some(appended));
            }
            event => event,
        };
        match event {
            BusEvent::Thread { .. } => {
                let _ = self.event_tx.send(EmittedEvent {
                    event_id: Uuid::new_v4(),
                    seq: None,
                    created: Utc::now(),
                    typed: event,
                    aggregate: None,
                    depth,
                    emitting_trigger_id,
                });
                Ok(None)
            }
            BusEvent::System(se) => {
                // Transient system events still drive projections (e.g.
                // device_presence). The events table is intentionally
                // skipped — these are high-churn and not interesting to
                // replay. Skip the SSE broadcast when the projection
                // reports no real change (e.g. DeviceVisible heartbeats
                // every 30s from the frontend).
                if self.update_transient_system_projection(&se).await? {
                    self.publish_transient_system_row(se, depth, emitting_trigger_id);
                }
                Ok(None)
            }
        }
    }

    /// Append a webhook delivery's domain event and record the delivery in the
    /// same transaction (ADR 0444). A resend inside its window rolls back and
    /// reports the event the first delivery emitted. No trigger emitted it: a
    /// delivery arrives from outside, so it wakes every subscriber.
    pub(crate) async fn append_webhook_delivery(
        &self,
        mut event: SystemEvent,
        delivery: &crate::core::webhook_deliveries::DeliveryKey,
    ) -> Result<
        crate::core::webhook_deliveries::DeliveryOutcome,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        use crate::core::webhook_deliveries::{DeliveryLedger, DeliveryOutcome};
        // Read before the first `.await`, as `emit` does.
        let depth = current_event_trigger_depth();
        let event_id = Uuid::new_v4();
        self.redact_system_ingress(std::slice::from_mut(&mut event))
            .await?;
        let mut append = self.begin_append().await?;
        if let Some(first) = DeliveryLedger::record(&mut append.tx, delivery, event_id).await? {
            append.tx.rollback().await?;
            return Ok(DeliveryOutcome::Duplicate(first));
        }
        let emitted = self
            .append_system_event(append, event_id, event, depth, None)
            .await?;
        Ok(DeliveryOutcome::Emitted(emitted.event_id))
    }

    /// Append a durable operation's announcement under its stable event id.
    /// A retry returns the committed row without projecting or broadcasting it
    /// again. Conflicting reuse fails closed. This is a new event append, not
    /// historical replay: it uses the ordinary projection and append horizon.
    pub async fn emit_system_once(
        &self,
        event_id: Uuid,
        mut event: SystemEvent,
    ) -> Result<EmitResult, Box<dyn std::error::Error + Send + Sync>> {
        if !event.is_persisted() {
            return Err("durable_announcement_requires_persisted_event".into());
        }
        let depth = current_event_trigger_depth();
        let emitting_trigger_id = current_trigger_id();
        self.redact_system_ingress(std::slice::from_mut(&mut event))
            .await?;
        let mut append = self.begin_append().await?;
        // The horizon lock is already held. Serialize identical identities
        // across buses/processes before inspecting the committed event. Hash
        // collisions only serialize unrelated announcements, never deduplicate.
        sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
            .bind(0x616e_6e63_i32)
            .bind(event_id.to_string())
            .execute(&mut *append.tx)
            .await?;
        let existing: Option<(i64, String, String, String, serde_json::Value)> =
            sqlx::query_as(
                "SELECT sequence, aggregate, aggregate_id, event_type, payload FROM events WHERE id = $1",
            )
            .bind(event_id)
            .fetch_optional(&mut *append.tx)
            .await?;
        if let Some((seq, aggregate, aggregate_id, event_type, payload)) = existing {
            if aggregate != event.aggregate()
                || aggregate_id != event.aggregate_id()
                || event_type != event.stored_event_type()
                || payload != event.to_payload()
            {
                return Err("durable_announcement_identity_conflict".into());
            }
            append.tx.rollback().await?;
            return Ok(EmitResult {
                event_id,
                seq,
                summary_version: None,
            });
        }
        self.append_system_event(append, event_id, event, depth, emitting_trigger_id)
            .await
    }

    /// Commit a conditional mutation together with a durable system event.
    pub async fn emit_system_with_mutation<F>(
        &self,
        mut event: SystemEvent,
        mutation: F,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
    where
        F: for<'a> FnOnce(&'a mut sqlx::PgConnection) -> MutationFuture<'a> + Send,
    {
        if !event.is_persisted() {
            return Err("system mutation requires a persisted event".into());
        }
        self.redact_system_ingress(std::slice::from_mut(&mut event))
            .await?;
        let mut append = self.begin_append().await?;
        mutation(&mut append.tx).await?;
        self.append_system_event(
            append,
            Uuid::new_v4(),
            event,
            current_event_trigger_depth(),
            current_trigger_id(),
        )
        .await?;
        Ok(())
    }

    /// Persist and project a system event on `tx`, commit, then broadcast it.
    async fn append_system_event(
        &self,
        append: Append,
        event_id: Uuid,
        event: SystemEvent,
        depth: u32,
        emitting_trigger_id: Option<String>,
    ) -> Result<EmitResult, Box<dyn std::error::Error + Send + Sync>> {
        let committed = self
            .commit_system_event(append, event_id, event, depth, emitting_trigger_id)
            .await?;
        Ok(self.publish_system_event(committed))
    }

    /// The first half of [`Self::append_system_event`]: persist, project and
    /// commit. A test parks between the halves to open a subscription there.
    #[doc(hidden)]
    pub async fn commit_system_event(
        &self,
        append: Append,
        event_id: Uuid,
        event: SystemEvent,
        depth: u32,
        emitting_trigger_id: Option<String>,
    ) -> Result<CommittedSystemEvent, Box<dyn std::error::Error + Send + Sync>> {
        let Append { mut tx, ticket } = append;
        let seq = self
            .persist_system_event(
                &mut tx,
                &ticket,
                event_id,
                &event,
                depth,
                emitting_trigger_id.as_deref(),
            )
            .await?;
        tx.commit().await?;
        Ok(CommittedSystemEvent {
            event_id,
            seq,
            event,
            depth,
            emitting_trigger_id,
            ticket,
        })
    }

    /// Persist and project a system event inside its caller's append transaction.
    async fn persist_system_event(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        ticket: &AppendTicket,
        event_id: Uuid,
        event: &SystemEvent,
        depth: u32,
        emitting_trigger_id: Option<&str>,
    ) -> Result<i64, Box<dyn std::error::Error + Send + Sync>> {
        let seq = self
            .persist(
                tx,
                ticket,
                NewEventRow {
                    id: event_id,
                    aggregate: event.aggregate(),
                    aggregate_id: &event.aggregate_id(),
                    event_type: event.stored_event_type(),
                    payload: &event.to_payload(),
                    trigger_chain_depth: system_trigger_chain_depth(event, depth),
                    emitting_trigger_id,
                },
            )
            .await?;
        self.update_system_projection(tx, event_id, event).await?;
        Ok(seq)
    }

    /// The second half of [`Self::append_system_event`]: broadcast the row.
    #[doc(hidden)]
    pub fn publish_system_event(&self, committed: CommittedSystemEvent) -> EmitResult {
        let CommittedSystemEvent {
            event_id,
            seq,
            event,
            depth,
            emitting_trigger_id,
            ticket,
        } = committed;
        self.publish_system_row(&ticket, event_id, seq, event, depth, emitting_trigger_id)
    }

    /// Broadcast one committed system row under its append's ticket. One
    /// append may publish several.
    fn publish_system_row(
        &self,
        ticket: &AppendTicket,
        event_id: Uuid,
        seq: i64,
        event: SystemEvent,
        depth: u32,
        emitting_trigger_id: Option<String>,
    ) -> EmitResult {
        if let SystemEvent::ThreadQueueDropped { entry_id, .. }
        | SystemEvent::ThreadQueueCompleted { entry_id } = &event
        {
            self.release_accepted_input(*entry_id);
        }
        if crate::core::event_hooks::ARMING_EVENT_TYPES.contains(&event.event_type()) {
            self.hook_gate.forget_armed_hooks();
        }
        ticket.send(
            &self.event_tx,
            EmittedEvent {
                event_id,
                seq: Some(seq),
                created: Utc::now(),
                typed: BusEvent::System(event),
                aggregate: None,
                depth,
                emitting_trigger_id,
            },
        );
        EmitResult {
            event_id,
            seq,
            summary_version: None,
        }
    }

    /// Commit a live command's durable write with its event. The mutation is
    /// deliberately outside replayable projections: replaying historical
    /// approval must never restore permission consumed by a later Apply.
    pub async fn emit_with_mutation<F>(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        mutation: F,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>
    where
        F: for<'a> FnOnce(&'a mut sqlx::PgConnection) -> MutationFuture<'a> + Send + 'static,
    {
        self.emit_with_meta_and_mutation(thread_id, event, EventMeta::NONE, mutation)
            .await
    }

    /// Commit the mutation with an event that carries audit metadata.
    pub async fn emit_with_meta_and_mutation<F>(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        mutation: F,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>
    where
        F: for<'a> FnOnce(&'a mut sqlx::PgConnection) -> MutationFuture<'a> + Send + 'static,
    {
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::Mutation(Box::new(mutation))),
            )
            .await?
            .is_some())
    }

    pub async fn discard_saved_draft(
        &self,
        thread_id: Uuid,
        revision: i64,
        epoch: i64,
        meta: EventMeta,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        let event = ThreadEvent::ThreadDiscarded {
            actor: meta.actor.clone(),
        };
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::DiscardSavedDraft { revision, epoch }),
            )
            .await?
            .and_then(|mut results| results.pop()))
    }

    /// Emit `event` only while the owner's Stop on `thread_id` still stands.
    /// `Ok(false)` means a device Continue lifted it first, so nothing was written.
    pub async fn emit_while_stopped(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::WhileStopped),
            )
            .await?
            .is_some())
    }

    /// Emit `events` on one thread as one *atomic emit*: one transaction, all
    /// or none, broadcast in order after the commit.
    ///
    /// Use it when one event records that another happened. As two emits, a
    /// failure between them leaves the first standing alone. `Ok(None)` means
    /// a Validate guard suppressed one event, which drops them all.
    pub async fn emit_atomically(
        &self,
        thread_id: Uuid,
        events: Vec<(ThreadEvent, EventMeta)>,
    ) -> Result<Option<Vec<EmitResult>>, Box<dyn std::error::Error + Send + Sync>> {
        // Read before the first `.await`, as `emit` does.
        let emitting_trigger_id = current_trigger_id();
        self.emit_atomically_as_trigger(thread_id, events, emitting_trigger_id)
            .await
    }

    /// Atomic counterpart to `emit_as_trigger`: the caller states whether
    /// this outcome belongs to a trigger rather than inheriting ambient scope.
    pub async fn emit_atomically_as_trigger(
        &self,
        thread_id: Uuid,
        events: Vec<(ThreadEvent, EventMeta)>,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<Vec<EmitResult>>, Box<dyn std::error::Error + Send + Sync>> {
        if let Some((transient, _)) = events.iter().find(|(te, _)| !te.is_persisted()) {
            return Err(format!(
                "{} is transient, so it cannot join an atomic emit",
                transient.event_type()
            )
            .into());
        }
        self.append_thread_events(
            thread_id,
            events,
            thread_emit_depth(thread_id),
            emitting_trigger_id,
        )
        .await
    }

    /// Append persisted `events` to `thread_id` in one transaction, then
    /// publish each. Every persisted thread event runs this pipeline. The
    /// [`EventBus`] doc holds the phase contract.
    async fn append_thread_events(
        &self,
        thread_id: Uuid,
        events: Vec<(ThreadEvent, EventMeta)>,
        depth: u32,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<Vec<EmitResult>>, Box<dyn std::error::Error + Send + Sync>> {
        self.append_thread_events_with_question(
            thread_id,
            events,
            depth,
            emitting_trigger_id,
            None,
            None,
        )
        .await
    }

    /// Composer-bearing answers record urgently, without awaiting predecessors.
    /// Their fence, input placement and consumption share the answer transaction.
    pub async fn emit_question_answer(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        position: Option<crate::engine::thread_events::input_order::InputPosition>,
        expected_epoch: Option<i64>,
    ) -> Result<Option<Vec<EmitResult>>, Box<dyn std::error::Error + Send + Sync>> {
        if !matches!(event, ThreadEvent::UserQuestionAnswered { .. }) {
            return Err("question_answer_required".into());
        }
        self.append_thread_events_with_question(
            thread_id,
            vec![(event, meta)],
            thread_emit_depth(thread_id),
            current_trigger_id(),
            Some((position, expected_epoch)),
            None,
        )
        .await
    }

    /// Persist an answer and the events bound to its concrete picks together.
    pub async fn emit_card_answer(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        placement: Option<(
            Option<crate::engine::thread_events::input_order::InputPosition>,
            Option<i64>,
        )>,
        option_events: Vec<crate::engine::thread_events::OptionDomainEvent>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let ThreadEvent::UserQuestionAnswered { answer, .. } = &event else {
            return Err("question_answer_required".into());
        };
        let depth = thread_emit_depth(thread_id);
        let effect = if option_events.is_empty() {
            None
        } else {
            if !matches!(
                answer,
                AnswerKind::Selected { .. } | AnswerKind::MultiSelected { .. }
            ) {
                return Err("An option event requires a concrete pick.".into());
            }
            let Some(actor @ crate::engine::thread_events::MessageOrigin::Device { .. }) =
                meta.actor.as_ref()
            else {
                return Err(
                    "Only a verified device can pick an option that records an event.".into(),
                );
            };
            let events = option_events
                .into_iter()
                .map(|event| domain_events::option_event(event, actor, depth))
                .collect::<Result<Vec<_>, _>>()?;
            Some(ThreadAppendEffect::QuestionOptionEvents(events))
        };
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                depth,
                current_trigger_id(),
                placement,
                effect,
            )
            .await?
            .is_some())
    }

    /// INVARIANT: Record a re-check that settled a parked command, and resolve its card as a
    /// judge clearance, in one commit. An owner answer that landed first refuses it.
    pub async fn emit_judge_clearance(
        &self,
        thread_id: Uuid,
        rechecked: ThreadEvent,
        answer: ThreadEvent,
        meta: EventMeta,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let cleared = matches!(
            &answer,
            ThreadEvent::UserQuestionAnswered {
                answer: AnswerKind::JudgeCleared { .. },
                ..
            }
        );
        if !cleared || !matches!(rechecked, ThreadEvent::CommandJudgeRechecked { .. }) {
            return Err("a judge clearance requires its re-check and a cleared answer".into());
        }
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(rechecked, meta.clone()), (answer, meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                None,
            )
            .await?
            .is_some())
    }

    pub async fn emit_question_with_permission_grant(
        &self,
        thread_id: Uuid,
        answer: (ThreadEvent, EventMeta),
        placement: Option<(
            Option<crate::engine::thread_events::input_order::InputPosition>,
            Option<i64>,
        )>,
        grant: ThreadEvent,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let (answer, meta) = answer;
        if !matches!(answer, ThreadEvent::UserQuestionAnswered { .. })
            || !matches!(grant, ThreadEvent::PermissionGranted { .. })
        {
            return Err("a permission grant requires a card answer".into());
        }
        let grant_meta = EventMeta::with_actor(meta.actor.clone());
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(answer, meta), (grant, grant_meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                placement,
                None,
            )
            .await?
            .is_some())
    }

    /// Record a trigger write with the card that requests or authorizes it.
    /// Both events use the usual projection and broadcast paths after one commit.
    pub async fn emit_question_with_trigger_write(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        placement: Option<(
            Option<crate::engine::thread_events::input_order::InputPosition>,
            Option<i64>,
        )>,
        write: SystemEvent,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        if !matches!(
            event,
            ThreadEvent::UserQuestionAsked { .. } | ThreadEvent::UserQuestionAnswered { .. }
        ) || !matches!(
            write,
            SystemEvent::TriggerCreated { .. } | SystemEvent::TriggerUpdated { .. }
        ) {
            return Err("a grant card requires a trigger create or update".into());
        }
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                placement,
                Some(ThreadAppendEffect::TriggerWrite(Box::new(write))),
            )
            .await?
            .is_some())
    }

    /// Retire agent cards and record the prompt or watchdog continuation together.
    /// The append lock orders this against concurrent question posts and answers.
    pub async fn emit_retiring_agent_questions(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
    ) -> Result<Option<AgentQuestionRetirement>, Box<dyn std::error::Error + Send + Sync>> {
        let answer = match &event {
            ThreadEvent::CodingAgentPromptSent { .. } => AnswerKind::Superseded,
            ThreadEvent::ContinuationRequested { reason }
                if reason
                    == crate::engine::continuation_reason::AUTO_RECOVERY_AFTER_HANG_REASON =>
            {
                AnswerKind::Canceled
            }
            _ => return Err("agent question retirement requires a follow-up or watchdog".into()),
        };
        let mut tool_use_ids = Vec::new();
        let appended = self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::RetireAgentQuestions {
                    answer: answer.clone(),
                    tool_use_ids: &mut tool_use_ids,
                }),
            )
            .await?;
        Ok(appended
            .and_then(|mut results| results.pop())
            .map(|boundary| AgentQuestionRetirement {
                boundary,
                answer,
                tool_use_ids,
            }))
    }

    async fn append_thread_events_with_question(
        &self,
        thread_id: Uuid,
        mut events: Vec<(ThreadEvent, EventMeta)>,
        depth: u32,
        emitting_trigger_id: Option<String>,
        question: Option<(
            Option<crate::engine::thread_events::input_order::InputPosition>,
            Option<i64>,
        )>,
        mut effect: Option<ThreadAppendEffect<'_>>,
    ) -> Result<Option<Vec<EmitResult>>, Box<dyn std::error::Error + Send + Sync>> {
        let reaction = matches!(
            effect,
            Some(ThreadAppendEffect::Reaction(_) | ThreadAppendEffect::DeliverReaction(..))
        );
        let system_events = match &mut effect {
            Some(
                ThreadAppendEffect::QuestionOptionEvents(events)
                | ThreadAppendEffect::HookReturned { events, .. },
            ) => events.as_mut_slice(),
            Some(
                ThreadAppendEffect::TriggerWrite(event) | ThreadAppendEffect::QueueDrop(event),
            ) => std::slice::from_mut(event.as_mut()),
            _ => &mut [],
        };
        let masks = if reaction {
            Some(lucidos_store::core::credentials::stored_oauth_values(self.pool()).await?)
        } else {
            self.prepare_thread_masks(&events, system_events, question.is_some())
                .await?
        };
        let Append { mut tx, ticket } = self.begin_append().await?;

        // === Phase: Serialize ===
        // Right after the in-flight lock and before any other statement:
        // Validate's row locks must never be held by a transaction waiting here.
        Self::lock_thread_append(&mut tx, thread_id).await?;
        if let Some(ThreadAppendEffect::Reaction(change)) = &mut effect {
            let Some(event) = change.prepare(&mut tx, thread_id).await? else {
                return Ok(Some(Vec::new()));
            };
            events.push(event);
        }
        if let Some(ThreadAppendEffect::DeliverReaction(id, delivery)) = &mut effect {
            let Some(event) = delivery.prepare(&mut tx, thread_id, *id).await? else {
                return Ok(Some(Vec::new()));
            };
            events.push(event);
        }

        if events
            .iter()
            .any(|(event, _)| matches!(event, ThreadEvent::ChildThreadDetached { .. }))
        {
            Self::lock_card_topology_for_removal(&mut tx).await?;
        } else if events
            .iter()
            .any(|(event, _)| card_slot::can_open_card(event))
        {
            sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
                .bind(CARD_TOPOLOGY_LOCK)
                .execute(&mut *tx)
                .await?;
        }

        match &effect {
            Some(ThreadAppendEffect::ParkHookStart(start)) => {
                if !start.save(&mut tx, thread_id).await? {
                    return Ok(None);
                }
            }
            Some(ThreadAppendEffect::HookReturned {
                parked: Some(parked),
                ..
            }) => {
                if !parked.commit(&mut tx, thread_id).await? {
                    return Ok(None);
                }
            }
            Some(ThreadAppendEffect::WhileStopped) => {
                // INVARIANT: A device Continue lifts the Stop under this same lock.
                // Reading here means a settle never lands over the owner's new turn.
                if !crate::core::store::thread_stop::stopped_before(&mut tx, thread_id, i64::MAX)
                    .await?
                {
                    return Ok(None);
                }
            }
            Some(ThreadAppendEffect::DiscardSavedDraft { revision, epoch }) => {
                // INVARIANT: The row lock orders this check against direct compose
                // writes. The append lock above orders it against the thread's send.
                let matched: Option<i32> = sqlx::query_scalar(
                    "SELECT 1 FROM thread_summaries WHERE thread_id = $1 AND state = 'composing' \
                     AND draft_revision = $2 AND compose_epoch = $3 FOR UPDATE",
                )
                .bind(thread_id)
                .bind(revision)
                .bind(epoch)
                .fetch_optional(&mut *tx)
                .await?;
                if matched.is_none() {
                    return Ok(None);
                }
            }
            Some(ThreadAppendEffect::RunCheck(check)) => {
                if !late_failure::admit(&mut tx, thread_id, check, &mut events).await? {
                    return Ok(None);
                }
            }
            _ => {}
        }
        if let Some(owed) = Self::terminal_owed_by_removal(&mut tx, thread_id, &events).await? {
            events.push(owed);
        }

        if let Some(ThreadAppendEffect::RetireAgentQuestions {
            answer,
            tool_use_ids,
        }) = &mut effect
        {
            let actor = events[0].1.actor.clone();
            let cards =
                crate::engine::question_park_sql::retirable_agent_cards(&mut tx, thread_id).await?;
            let answers = cards.into_iter().map(|(tool_use_id, channel)| {
                tool_use_ids.push(tool_use_id.clone());
                (
                    ThreadEvent::UserQuestionAnswered {
                        compose: None,
                        tool_use_id,
                        answer: answer.clone(),
                        quiet: false,
                    },
                    EventMeta {
                        channel: Some(
                            channel
                                .as_deref()
                                .and_then(EventChannel::from_wire)
                                .unwrap_or(EventChannel::CODING_AGENT),
                        ),
                        actor: actor.clone(),
                        ..EventMeta::NONE
                    },
                )
            });
            events.splice(..0, answers);
        }

        // A prompt resolved in the same atomic emit is a record, not a card.
        let resolved_in_batch: Vec<String> = events
            .iter()
            .filter_map(|(te, _)| card_slot::prompt_resolution_id(te).map(str::to_string))
            .collect();
        let mut staged = Vec::with_capacity(events.len());
        let mut card_openings = Vec::new();
        for (mut te, mut meta) in events {
            let event_id = meta.event_id.unwrap_or_else(Uuid::new_v4);

            // === Phase: Validate ===
            // Pre-INSERT checks on the snapshot Persist will use. `Err` refuses
            // the event, and `Ok(None)` drops a recognised duplicate. Either
            // one drops the whole atomic emit.
            // A seeded start (recovery or an agent's draft) creates its
            // destination once, under the append lock, and a retry writes no
            // event. Validate generation even for a duplicate so old retries
            // cannot regain authority after another restore.
            if let ThreadEvent::ThreadStarted {
                recovered_compose,
                agent_draft,
                ..
            } = &te
            {
                if recovered_compose.is_some() && agent_draft.is_some() {
                    return Err("a thread start carries one compose seed, not two".into());
                }
                if let Some(recovered) = recovered_compose {
                    let generation: Option<Uuid> = sqlx::query_scalar(
                        "SELECT restore_id FROM snapshot_restore_boundary WHERE singleton FOR SHARE",
                    )
                    .fetch_optional(&mut *tx)
                    .await?;
                    if generation != Some(recovered.generation) {
                        return Err("snapshot_restore_generation_mismatch".into());
                    }
                }
            }
            if let ThreadEvent::ThreadStarted {
                recovered_compose: Some(_),
                ..
            }
            | ThreadEvent::ThreadStarted {
                agent_draft: Some(_),
                ..
            } = &te
            {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM thread_summaries WHERE thread_id = $1)",
                )
                .bind(thread_id)
                .fetch_one(&mut *tx)
                .await?;
                if exists {
                    tx.rollback().await?;
                    return Ok(None);
                }
            }

            // A `request_event_id` must exist. The frontend cannot group an
            // orphaned reference into an exchange, so log it loudly.
            if let Some(ref req_id) = meta.request_event_id {
                let exists: bool =
                    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE id = $1)")
                        .bind(req_id)
                        .fetch_one(&mut *tx)
                        .await
                        .unwrap_or(false);
                if !exists {
                    crate::log_legacy!(
                        "[EventBus] WARNING: request_event_id {} does not exist in events table \
                         (event_type={}, thread_id={}). This causes orphaned event references.",
                        req_id,
                        te.event_type(),
                        thread_id
                    );
                }
            }

            if meta.queued_for_permission {
                if !matches!(te, ThreadEvent::MessageReceived { .. }) {
                    return Err("only a message can wait for a permission card".into());
                }
                if !crate::engine::question_park_sql::open_permission_card_exists(
                    &mut tx, thread_id,
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok(None);
                }
            }

            // A human message is taken back or consumed, never both.
            crate::engine::consumption_claim::check(&mut tx, thread_id, &te, &meta).await?;
            if matches!(
                te,
                ThreadEvent::MessageReceived { .. } | ThreadEvent::TriggerStarted { .. }
            ) {
                parked_hook_start::check_starter(&mut tx, thread_id, event_id).await?;
            }

            if let ThreadEvent::QueuedMessageRemoved {
                removed_message_id,
                restore_to_compose,
                compose,
            } = &mut te
            {
                if crate::engine::consumption_claim::was_removed(
                    &mut *tx,
                    thread_id,
                    *removed_message_id,
                )
                .await?
                {
                    // A Stop may have restored the input before the hook settled it.
                    if matches!(
                        &effect,
                        Some(ThreadAppendEffect::HookReturned {
                            parked: Some(parked_hook_start::ParkedHookDisposition::Fail(_)),
                            ..
                        })
                    ) {
                        continue;
                    }
                    tx.rollback().await?;
                    return Ok(None);
                }
                if *restore_to_compose {
                    *compose = Some(Box::new(
                        crate::engine::consumption_claim::restore_accepted_input(
                            &mut tx,
                            thread_id,
                            *removed_message_id,
                        )
                        .await?,
                    ));
                }
            }

            // A sighting counts only for the request the client saw
            // (ADR 0409). The thread append lock above orders it against
            // a new `ThreadReadRequested`. So this read drops a duplicate,
            // and a sighting older than a newer request.
            if let ThreadEvent::ThreadReplySeen {
                seen_version,
                read_request_generation,
                personal,
                reader_devices,
            } = &te
            {
                // INVARIANT: The summary_version arm serves clients that send
                // no generation (docs/temporary-measures.md, "Read sightings
                // without a read request generation").
                let pending: Option<bool> = sqlx::query_scalar(
                    "SELECT read_requested \
                       AND CASE WHEN $2::bigint IS NULL THEN summary_version = $3 \
                                ELSE read_request_generation = $2 END \
                       AND NOT (reply_seen_devices && $4::text[]) \
                     FROM thread_summaries WHERE thread_id = $1",
                )
                .bind(thread_id)
                .bind(*read_request_generation)
                .bind(*seen_version)
                .bind(if *personal {
                    personal_reader_devices(reader_devices, meta.actor.as_ref())
                } else {
                    Vec::new()
                })
                .fetch_optional(&mut *tx)
                .await?;
                if pending != Some(true) {
                    tx.rollback().await?;
                    crate::log_legacy!(
                        "[EventBus] ThreadReplySeen dropped for {}: the request it \
                         saw is gone or newer",
                        thread_id
                    );
                    return Ok(None);
                }
            }

            // A thread waiting on the user is never archived, and the
            // home thread is never archived, whoever emits the archive
            // (ADR 0259, ADR 0362).
            if matches!(te, ThreadEvent::ThreadArchived) {
                Self::check_archive_allowed(&mut tx, &thread_id).await?;
            }

            // Nothing titles the home thread automatically, whoever
            // emits the title. A rename by hand is `ThreadTitleRenamed`
            // and lands (ADR 0362).
            if matches!(te, ThreadEvent::ThreadTitleGenerated { .. }) {
                Self::check_title_generated_allowed(&mut tx, &thread_id).await?;
            }

            // A card for a child moved to top level is dropped, not
            // delivered (ADR 0278). The fan-in read the edge before this
            // transaction began, so a detach can land in between. A
            // move whose edge is already gone is dropped the same way,
            // so the former parent records each move once.
            let dropped_child = match &te {
                ThreadEvent::ChildThreadCompleted {
                    child_thread_id, ..
                }
                | ThreadEvent::ChildReportFiled {
                    child_thread_id, ..
                }
                | ThreadEvent::ChildThreadStopped {
                    child_thread_id, ..
                } => Self::child_was_moved_out(&mut tx, thread_id, *child_thread_id)
                    .await?
                    .then_some(*child_thread_id),
                ThreadEvent::ChildThreadDetached {
                    child_thread_id, ..
                } => (!Self::lock_edge_for_detach(&mut tx, thread_id, *child_thread_id).await?)
                    .then_some(*child_thread_id),
                _ => None,
            };
            if let Some(child_thread_id) = dropped_child {
                tx.rollback().await?;
                crate::log_legacy!(
                    "[EventBus] {} suppressed on {}: child {} is not its child",
                    te.event_type(),
                    thread_id,
                    child_thread_id
                );
                return Ok(None);
            }

            // A capture names its *agent session*. The append lock keeps a
            // session from opening between this read and the insert.
            if let ThreadEvent::ContextCaptured { session, .. } = &mut te {
                *session =
                    Some(super::session_scope::current_session_ordinal(&mut tx, thread_id).await?);
            }

            // One open card per thread. A second card queues, a card Lucidos
            // raises mid-turn queues until the turn ends, and a release that
            // cannot post records nothing.
            if let ThreadEvent::UserQuestionAsked {
                tool_use_id,
                options,
                permission_request,
                owner_approval,
                hook_input,
                prepared_card,
                ..
            } = &te
            {
                validate_question_option_events(options)?;
                let emits = options.iter().any(|option| option.emits.is_some());
                if emits
                    && (permission_request.is_some()
                        || owner_approval.is_some()
                        || hook_input.is_some())
                {
                    return Err("Option events require an ordinary question card.".into());
                }
                let waits_for_turn_end = permission_request
                    .as_ref()
                    .is_some_and(|request| request.waits_for_turn_end());
                match card_slot::admit_question(
                    &mut tx,
                    thread_id,
                    tool_use_id,
                    waits_for_turn_end,
                    emits,
                    prepared_card.as_deref(),
                )
                .await?
                {
                    card_slot::CardAdmission::Post => {}
                    card_slot::CardAdmission::Queue(card_slot::QueueReason::TurnRunning) => {
                        te = te.into_queued();
                    }
                    card_slot::CardAdmission::Queue(card_slot::QueueReason::CardOpen) => {
                        if matches!(&effect, Some(ThreadAppendEffect::TriggerWrite(_))) {
                            return Err(
                                "Answer the open card before requesting trigger grants.".into()
                            );
                        }
                        te = te.into_queued();
                    }
                    card_slot::CardAdmission::Drop => {
                        tx.rollback().await?;
                        return Ok(None);
                    }
                }
            }
            // An agent permission prompt blocks a live call, so it never
            // queues: its site waits for a free slot and emits again.
            if let Some(request_id) = card_slot::prompt_request_id(&te) {
                if !resolved_in_batch.iter().any(|r| r == request_id)
                    && crate::engine::question_park_sql::open_card_exists(&mut tx, thread_id)
                        .await?
                {
                    return Err(Box::new(card_slot::CardSlotTaken));
                }
            }
            // The owner never saw a queued card, so only the engine may
            // retire one. A placed answer, Canceled included, came from a client.
            if let ThreadEvent::UserQuestionAnswered {
                tool_use_id,
                answer,
                ..
            } = &te
            {
                if (answer.is_a_reply() || question.is_some())
                    && card_slot::is_queued_unposted(&mut tx, thread_id, tool_use_id).await?
                {
                    return Err("question_queued".into());
                }
                let needs_open =
                    matches!(
                        answer,
                        AnswerKind::JudgeCleared { .. }
                            | AnswerKind::ModelRetried { .. }
                            | AnswerKind::GrantCovered { .. }
                    ) || matches!(&effect, Some(ThreadAppendEffect::QuestionOptionEvents(_)));
                if needs_open
                    && !card_slot::is_open_question(&mut tx, thread_id, tool_use_id).await?
                {
                    return Err("The question changed or is no longer open.".into());
                }
                // The owner answers open cards oldest first.
                if answer.is_a_reply()
                    && crate::engine::question_park_sql::card_waits_behind_older(
                        &mut tx,
                        thread_id,
                        tool_use_id,
                    )
                    .await?
                {
                    return Err("card_waits_behind_older".into());
                }
                if answer.is_a_reply()
                    && crate::engine::question_park_sql::trigger_start_overtaken(
                        &mut tx,
                        thread_id,
                        tool_use_id,
                    )
                    .await?
                {
                    return Err("The coding-agent start has already moved on.".into());
                }
            }

            if let Some((position, expected_epoch)) =
                question.filter(|_| matches!(te, ThreadEvent::UserQuestionAnswered { .. }))
            {
                use crate::engine::thread_events::input_order::InputAdmission;
                let ThreadEvent::UserQuestionAnswered {
                    answer, compose, ..
                } = &mut te
                else {
                    return Err("question_answer_required".into());
                };
                let content = crate::engine::thread_events::composer_submission(answer);
                if let Some((text, images)) = content {
                    if let Some(expected) = expected_epoch {
                        let epoch: Option<i64> = sqlx::query_scalar("SELECT compose_epoch FROM thread_summaries WHERE thread_id=$1 AND state IN ('composing','active') FOR UPDATE").bind(thread_id).fetch_optional(&mut *tx).await?;
                        if epoch != Some(expected) {
                            return Err("compose_snapshot_stale".into());
                        }
                    } else {
                        let saved: bool = sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM draft_submissions WHERE thread_id=$1)",
                        )
                        .bind(thread_id)
                        .fetch_one(&mut *tx)
                        .await?;
                        if saved {
                            return Err("compose_fence_required".into());
                        }
                    }
                    *compose = crate::core::store::consume_compose_slot(
                        &mut *tx, thread_id, &text, &images,
                    )
                    .await?
                    .map(Box::new);
                }
                match self
                    .input_order
                    .admit_in_transaction(&mut tx, thread_id, position, meta.event_id)
                    .await?
                {
                    InputAdmission::Admitted(turn) => drop(turn),
                    InputAdmission::Overtaken => return Err("overtaken".into()),
                }
            }

            // === Phase: Persist ===
            // INSERT into the events table. Assigns the bigserial sequence
            // that drives ordering for every downstream consumer (SSE
            // catch-up, history queries, projection backfills).
            oauth_redaction::redact_thread_event(
                &mut te,
                &mut meta,
                masks.as_deref().unwrap_or_default(),
            )?;
            let seq = self
                .persist(
                    &mut tx,
                    &ticket,
                    NewEventRow {
                        id: event_id,
                        aggregate: "thread",
                        aggregate_id: &thread_id.to_string(),
                        event_type: te.event_type(),
                        payload: &te.to_payload(&meta),
                        trigger_chain_depth: thread_trigger_chain_depth(depth),
                        emitting_trigger_id: emitting_trigger_id.as_deref(),
                    },
                )
                .await?;

            // === Phase: Project ===
            // Update derived state in the same tx, so a later Validate and
            // CaptureAggregate read their own write. Returns the side-effect
            // events for PostCommit, and the ancestors whose
            // `blocking_descendant_count` changed.
            use projection::propagation::{load_archive_input_sample, ArchiveInputSample};
            let streaming = te.is_per_token_streaming();
            let prev_archive = if streaming {
                None
            } else {
                load_archive_input_sample(&mut tx, thread_id).await?
            };
            projection::project_open_cards(
                &mut tx,
                thread_id,
                event_id,
                seq,
                &te,
                &resolved_in_batch,
            )
            .await?;
            let (side_effects, affected_ancestors) = self
                .update_thread_projection(&mut tx, thread_id, &te, &meta)
                .await?;
            let archive_recount_anchors = if streaming {
                Vec::new()
            } else {
                let curr_archive = load_archive_input_sample(&mut tx, thread_id).await?;
                let mut anchors = ArchiveInputSample::recount_anchors(
                    prev_archive.as_ref(),
                    curr_archive.as_ref(),
                    te.moves_archive_input_off_summary(),
                );
                // A detach cuts the edge on the child's row, inside the
                // former parent's event, so this row's own count moves.
                if matches!(te, ThreadEvent::ChildThreadDetached { .. }) {
                    anchors.push(thread_id);
                }
                anchors
            };

            // === Phase: CaptureAggregate ===
            // Snapshot this thread and each affected ancestor inside the tx, so
            // a subscriber sees exactly this event's post-state. A later event
            // in the same atomic emit is not projected yet. A failed fetch
            // logs and broadcasts without the aggregate.
            let mut ancestor_aggregates = Vec::with_capacity(affected_ancestors.len());
            let mut aggregate = None;
            if let Some(masks) = masks.as_deref() {
                aggregate = public_aggregate(&mut *tx, thread_id, masks).await;
                for ancestor_id in affected_ancestors {
                    if let Some(ancestor) = public_aggregate(&mut *tx, ancestor_id, masks).await {
                        ancestor_aggregates.push(ancestor);
                    }
                }
            }
            if let Some(kind) =
                card_slot::first_opening(&mut tx, thread_id, event_id, &te, &resolved_in_batch)
                    .await?
            {
                card_openings.push((event_id, kind));
            }

            staged.push(StagedThreadEvent {
                event_id,
                seq,
                event: te,
                meta,
                aggregate,
                ancestor_aggregates,
                side_effects,
                archive_recount_anchors,
            });
        }

        let mut system_events = Vec::new();
        if !card_openings.is_empty() {
            use crate::engine::question_park_sql::{
                open_posted_card_sql, unresolved_permission_prompt_sql,
            };
            // Read the final state of the atomic batch. This excludes questions
            // answered or overtaken within the batch as well as settled prompts.
            let ancestors =
                projection::propagation::card_ancestor_edges(&mut tx, thread_id).await?;
            if !ancestors.is_empty() {
                let open: Vec<Uuid> = sqlx::query_scalar(&format!(
                    "SELECT c.id FROM events c WHERE c.id = ANY($1)
                     AND ({} OR {})",
                    open_posted_card_sql("c", "c.aggregate_id"),
                    unresolved_permission_prompt_sql("c"),
                ))
                .bind(card_openings.iter().map(|(id, _)| *id).collect::<Vec<_>>())
                .fetch_all(&mut *tx)
                .await?;
                for (source_event_id, card_kind) in card_openings {
                    if open.contains(&source_event_id) {
                        system_events.extend(ancestors.iter().map(
                            |&(ancestor_thread_id, child_thread_id)| {
                                SystemEvent::SubThreadCardOpened {
                                    ancestor_thread_id,
                                    child_thread_id,
                                    source_thread_id: thread_id,
                                    source_event_id,
                                    card_kind,
                                }
                            },
                        ));
                    }
                }
            }
        }
        drop(masks);
        let mutation = match effect {
            Some(ThreadAppendEffect::Reaction(_) | ThreadAppendEffect::DeliverReaction(..)) => None,
            Some(
                ThreadAppendEffect::TriggerWrite(event) | ThreadAppendEffect::QueueDrop(event),
            ) => {
                system_events.push(*event);
                None
            }
            Some(
                ThreadAppendEffect::QuestionOptionEvents(events)
                | ThreadAppendEffect::HookReturned { events, .. },
            ) => {
                system_events.extend(events);
                None
            }
            Some(ThreadAppendEffect::Mutation(mutation)) => Some(mutation),
            Some(
                ThreadAppendEffect::ParkHookStart(_)
                | ThreadAppendEffect::RetireAgentQuestions { .. }
                | ThreadAppendEffect::WhileStopped
                | ThreadAppendEffect::DiscardSavedDraft { .. }
                | ThreadAppendEffect::RunCheck(_),
            )
            | None => None,
        };
        let mut system_rows = Vec::with_capacity(system_events.len());
        for event in system_events {
            let event_id = Uuid::new_v4();
            let seq = self
                .persist_system_event(
                    &mut tx,
                    &ticket,
                    event_id,
                    &event,
                    depth,
                    emitting_trigger_id.as_deref(),
                )
                .await?;
            system_rows.push((event_id, seq, event));
        }
        if let Some(mutation) = mutation {
            mutation(&mut tx).await?;
        }

        // === Phase: PostCommit ===
        // Commit, then fan out. Every broadcast goes first, in sequence order,
        // each followed by its spawn request if it has one. Then each event's ancestor rebroadcasts, parent
        // wake and side effects follow, the side effects in their own
        // transactions. The rows are durable by now, so a panic here loses
        // only the fan-out.
        tx.commit().await?;
        let broadcast_created = Utc::now();
        let results = staged
            .iter()
            .map(|s| EmitResult {
                event_id: s.event_id,
                seq: s.seq,
                summary_version: s.aggregate.as_ref().map(|a| a.summary_version),
            })
            .collect();
        let mut fan_outs = Vec::with_capacity(staged.len());
        for s in staged {
            // This callback runs only after commit. The event's own identity
            // covers messages, question answers and coding/people routing;
            // an acceptance envelope never releases a recording barrier. A
            // removal releases it too: that input will never record.
            let settled_input = match &s.event {
                ThreadEvent::UserQuestionAsked {
                    hook_input: Some(input),
                    ..
                } => input.starter_id,
                ThreadEvent::MessageReceived { .. }
                | ThreadEvent::ReactionWakeFolded { .. }
                | ThreadEvent::UserQuestionAnswered { .. }
                | ThreadEvent::CodingAgentUserMessageSent { .. }
                | ThreadEvent::PromptInjected { .. }
                | ThreadEvent::CodingAgentCommandReceived { .. }
                | ThreadEvent::UserOnlyMessagePosted { .. } => Some(s.event_id),
                ThreadEvent::QueuedMessageRemoved {
                    removed_message_id, ..
                } => Some(*removed_message_id),
                _ => None,
            };
            if let Some(message) = settled_input {
                self.accepted_input_turns
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|_, input| input.thread != thread_id || input.message != message);
            }
            for anchor in &s.archive_recount_anchors {
                self.request_archive_recount(*anchor);
            }
            fan_outs.push((
                s.event_id,
                s.event.clone(),
                s.meta.actor.clone(),
                s.ancestor_aggregates,
                s.side_effects,
            ));
            let continuation = matches!(s.event, ThreadEvent::ContinuationRequested { .. });
            ticket.send(
                &self.event_tx,
                EmittedEvent {
                    event_id: s.event_id,
                    seq: Some(s.seq),
                    created: broadcast_created,
                    typed: BusEvent::Thread {
                        thread_id,
                        event: s.event,
                        meta: s.meta,
                    },
                    aggregate: s.aggregate,
                    depth,
                    emitting_trigger_id: emitting_trigger_id.clone(),
                },
            );
            // After its broadcast, so no subscriber sees the resume's own
            // events ahead of the request that started it.
            if continuation {
                self.send_spawn_request(SpawnRequest::Continue {
                    thread_id,
                    event_id: s.event_id,
                });
            }
        }
        for (event_id, seq, event) in system_rows {
            self.publish_system_row(
                &ticket,
                event_id,
                seq,
                event,
                depth,
                emitting_trigger_id.clone(),
            );
        }
        for (event_id, event, actor, ancestor_aggregates, side_effects) in fan_outs {
            if let ThreadEvent::UserQuestionAnswered {
                compose: Some(report),
                ..
            }
            | ThreadEvent::QueuedMessageRemoved {
                compose: Some(report),
                ..
            } = &event
            {
                let device = match &actor {
                    Some(crate::engine::thread_events::MessageOrigin::Device { device_id }) => {
                        Some(device_id.clone())
                    }
                    _ => None,
                };
                Box::pin(self.emit_or_log(
                    report.as_ref().clone().broadcast(thread_id, device),
                    "[Compose] Thread event",
                ))
                .await;
            }
            // Keeps the frontend's `meta.blockingDescendantCount` live, so the
            // thread menu's blocked Archive updates in real time. It rides the
            // `ChildrenCountChanged` transient with the ancestor's snapshot.
            for ancestor_agg in ancestor_aggregates {
                let ancestor_id = match Uuid::parse_str(&ancestor_agg.thread_id) {
                    Ok(id) => id,
                    Err(e) => {
                        crate::log_legacy!(
                            "[EventBus] Unparseable ancestor thread_id {:?}: {}, skipping rebroadcast",
                            ancestor_agg.thread_id,
                            e
                        );
                        continue;
                    }
                };
                let active = ancestor_agg.active_children_count;
                let total = ancestor_agg.total_children_count;
                self.send_children_count_event(ancestor_id, active, total, Some(ancestor_agg));
            }
            // After the broadcast, so a panic here cannot skip SSE delivery.
            self.notify_parent_if_child(thread_id, Some(event_id), &event, actor.as_ref())
                .await;
            // A new child: tell the parent its updated counts.
            if let ThreadEvent::MessageReceived {
                parent_thread_id: Some(pid),
                ..
            } = &event
            {
                self.broadcast_children_count(*pid).await;
            }
            // The aggregate already carries the section, so section changes
            // are never side effects.
            for effect in side_effects {
                if let Err(e) = Box::pin(self.emit(effect)).await {
                    crate::log_legacy!("[EventBus] Side-effect emit failed: {}", e);
                }
            }
        }
        Ok(Some(results))
    }

    /// Project transient system events that maintain external state (without
    /// being persisted to the events table). Returns `true` when callers
    /// should still broadcast the event to SSE consumers, `false` when the
    /// projection update was a no-op (heartbeat refresh, redundant unfocus).
    /// Variants without a projection always broadcast.
    async fn update_transient_system_projection(
        &self,
        event: &SystemEvent,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        match event {
            SystemEvent::DeviceVisible { device_id } => {
                crate::core::DevicePresenceStore::record_visible(&self.pool, device_id).await
            }
            SystemEvent::DeviceHidden { device_id } => {
                // A failed stamp costs an older "last seen". It must not keep
                // the presence row, which would hold off an OS push.
                if let Err(e) = crate::core::DeviceStore::mark_seen(&self.pool, device_id).await {
                    log_legacy!(
                        "[EventBus] DeviceHidden: last seen stamp failed for {device_id}: {e}"
                    );
                }
                crate::core::DevicePresenceStore::record_hidden(&self.pool, device_id).await
            }
            _ => Ok(true),
        }
    }

    // ---- Contract helpers ----

    /// Get the thread type from thread_summaries.
    pub async fn get_thread_type<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        thread_id: &Uuid,
    ) -> Result<ThreadType, sqlx::Error> {
        let source: Option<String> =
            sqlx::query_scalar("SELECT source FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_optional(executor)
                .await?;
        Ok(ThreadType::from_source(
            source.as_deref().unwrap_or_default(),
        ))
    }

    /// Get the current stored section from thread_summaries.
    async fn get_current_section(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_id: &Uuid,
    ) -> Result<ArchiveState, sqlx::Error> {
        let section: Option<String> =
            sqlx::query_scalar("SELECT archive_state FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_optional(&mut **tx)
                .await?;
        Ok(section
            .map(|s| ArchiveState::parse(&s))
            .unwrap_or(ArchiveState::Archived))
    }

    /// Refuse a `ThreadArchived` on a thread waiting on the user, or on the
    /// home thread.
    ///
    /// `FOR UPDATE` is load-bearing. A concurrent `UserQuestionAsked` holds the
    /// row until it commits, so this read waits and sees the parked status. A
    /// plain read would see the older snapshot and archive over the question.
    async fn check_archive_allowed(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_id: &Uuid,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let row: Option<(String, String, String, bool)> = sqlx::query_as(
            "SELECT source, archive_state, status, is_home FROM thread_summaries \
             WHERE thread_id = $1 FOR UPDATE",
        )
        .bind(thread_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((source, section, status, is_home)) = row else {
            return Ok(());
        };
        thread_lifecycle::check_archive_allowed(
            ThreadType::from_source(&source),
            ArchiveState::parse(&section),
            thread_lifecycle::ThreadStatus::parse(&status),
            is_home,
        )?;
        Ok(())
    }

    /// Refuse a `ThreadTitleGenerated` on the home thread. A missing row is a
    /// thread whose first event this is, and that is never the home thread.
    async fn check_title_generated_allowed(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_id: &Uuid,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let row: Option<(String, String, bool)> = sqlx::query_as(
            "SELECT source, archive_state, is_home FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(thread_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((source, section, is_home)) = row else {
            return Ok(());
        };
        thread_lifecycle::check_title_generated_allowed(
            ThreadType::from_source(&source),
            ArchiveState::parse(&section),
            is_home,
        )?;
        Ok(())
    }

    /// Whether `child_id` still has a row that no longer names `parent_id` as
    /// its parent: it was moved to top level (ADR 0278).
    ///
    /// A missing row is not a move. Deleting a child settles its parent with a
    /// card after the row may be gone (ADR 0252).
    ///
    /// `FOR UPDATE`, because the card's projection writes this row next. A
    /// shared lock would let a card and a detach both hold it, and both
    /// upgrades would then deadlock. Whichever locks first commits first.
    async fn child_was_moved_out(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        parent_id: Uuid,
        child_id: Uuid,
    ) -> Result<bool, sqlx::Error> {
        let row: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT parent_thread_id FROM thread_summaries WHERE thread_id = $1 FOR UPDATE",
        )
        .bind(child_id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row.is_some_and(|parent| parent != Some(parent_id)))
    }

    /// Serialize edge removal with card admission before either path locks
    /// summary rows. Concurrent card openings share the lock.
    pub async fn lock_card_topology_for_removal(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(CARD_TOPOLOGY_LOCK)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Lock the subtree and validate its live move. Projection replay does not
    /// call this guard, so a move accepted by an older engine still replays.
    ///
    /// The detach rebases `depth` over the child's subtree. So the rows are
    /// locked deepest first, the child last: a descendant's own terminal locks
    /// its row and then its parent's, and the same order cannot deadlock.
    async fn lock_edge_for_detach(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        parent_id: Uuid,
        child_id: Uuid,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let locked: Vec<(Uuid, Option<Uuid>, bool)> = sqlx::query_as(
            "WITH RECURSIVE subtree AS ( \
                SELECT $1::uuid AS thread_id \
                UNION \
                SELECT c.thread_id FROM thread_summaries c \
                JOIN subtree s ON c.parent_thread_id = s.thread_id \
             ) \
             SELECT t.thread_id, t.parent_thread_id, t.coding_agent_integrated FROM thread_summaries t \
             WHERE t.thread_id IN (SELECT thread_id FROM subtree) \
             ORDER BY t.depth DESC, t.thread_id \
             FOR UPDATE OF t",
        )
        .bind(child_id)
        .fetch_all(&mut **tx)
        .await?;
        match locked
            .into_iter()
            .find(|(id, parent, _)| *id == child_id && *parent == Some(parent_id))
        {
            Some((_, _, true)) => Err(IntegratedChildMoveRefused.into()),
            Some((_, _, false)) => Ok(true),
            None => Ok(false),
        }
    }

    /// Apply a contract transition result to the database. Only effect is the
    /// section update — the per-event aggregate snapshot then carries the new
    /// state to subscribers, so no follow-up section-changing event is emitted.
    async fn apply_transition(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_id: Uuid,
        result: &thread_lifecycle::TransitionResult,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let Some(new_section) = result.new_section {
            sqlx::query("UPDATE thread_summaries SET archive_state = $1 WHERE thread_id = $2")
                .bind(new_section.as_str())
                .bind(thread_id)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl EventBusEmitter for EventBus {
    async fn emit(
        &self,
        event: BusEvent,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        EventBus::emit(self, event).await
    }

    async fn emit_system_batch(
        &self,
        mut events: Vec<SystemEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if events.len() == 1 {
            self.emit(BusEvent::System(
                events.into_iter().next().expect("one event"),
            ))
            .await?;
            return Ok(());
        }
        if events.iter().any(|event| !event.is_persisted()) {
            return Err("A system event batch requires persisted events.".into());
        }
        let depth = current_event_trigger_depth();
        let trigger = current_trigger_id();
        self.redact_system_ingress(&mut events).await?;
        let mut prepared = Vec::with_capacity(events.len());
        for event in events {
            prepared.push(self.with_notification_audience(event).await);
        }
        let Append { mut tx, ticket } = self.begin_append().await?;
        let mut rows = Vec::with_capacity(prepared.len());
        for event in prepared {
            let id = Uuid::new_v4();
            let seq = self
                .persist_system_event(&mut tx, &ticket, id, &event, depth, trigger.as_deref())
                .await?;
            rows.push((id, seq, event));
        }
        tx.commit().await?;
        for (id, seq, event) in rows {
            self.publish_system_row(&ticket, id, seq, event, depth, trigger.clone());
        }
        Ok(())
    }
}

#[async_trait]
impl EventEmitter for EventBus {
    async fn emit_as_trigger(
        &self,
        event: BusEvent,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        EventBus::emit_as_trigger(self, event, emitting_trigger_id).await
    }

    async fn emit_or_log(&self, event: BusEvent, ctx: &str) {
        EventBus::emit_or_log(self, event, ctx).await
    }

    async fn emit_or_log_as_trigger(
        &self,
        event: BusEvent,
        ctx: &str,
        emitting_trigger_id: Option<String>,
    ) {
        EventBus::emit_or_log_as_trigger(self, event, ctx, emitting_trigger_id).await
    }

    async fn emit_system_once(
        &self,
        event_id: Uuid,
        event: SystemEvent,
    ) -> Result<EmitResult, Box<dyn std::error::Error + Send + Sync>> {
        EventBus::emit_system_once(self, event_id, event).await
    }

    fn broadcast_transient_system(&self, event: SystemEvent) {
        EventBus::broadcast_transient_system(self, event)
    }

    async fn replay_historical_event(
        &self,
        replay: HistoricalReplay<'_>,
    ) -> Result<Option<i64>, sqlx::Error> {
        EventBus::replay_historical_event(self, replay).await
    }
}

impl lucidos_store::engine::PooledEventEmitter for EventBus {
    fn pool(&self) -> &PgPool {
        EventBus::pool(self)
    }
}

#[async_trait]
impl lucidos_store::engine::SystemMutationEmitter for EventBus {
    async fn emit_system_with_boxed_mutation(
        &self,
        event: SystemEvent,
        mutation: lucidos_store::engine::SystemMutation,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        EventBus::emit_system_with_mutation(self, event, mutation).await
    }
}

#[async_trait]
impl lucidos_events::engine::event_bus::ModelCallBus for EventBus {
    async fn ensure_home_thread(&self) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {
        crate::engine::home_thread::ensure_home_thread(self, self.pool()).await
    }
}

/// Test-only mock that records emitted events without touching a database.
#[cfg(any(test, feature = "test-support"))]
pub struct MockEventBus {
    emitted: std::sync::Mutex<Vec<BusEvent>>,
    /// When set, `emit` returns this error instead of `Ok(None)`.
    pub fail_with: std::sync::Mutex<Option<String>>,
}

#[cfg(any(test, feature = "test-support"))]
impl Default for MockEventBus {
    fn default() -> Self {
        Self {
            emitted: std::sync::Mutex::new(Vec::new()),
            fail_with: std::sync::Mutex::new(None),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl MockEventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn emitted_events(&self) -> Vec<BusEvent> {
        self.emitted.lock().unwrap().clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl EventBusEmitter for MockEventBus {
    async fn emit(
        &self,
        event: BusEvent,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        if let Some(msg) = self.fail_with.lock().unwrap().as_ref() {
            return Err(msg.clone().into());
        }
        self.emitted.lock().unwrap().push(event);
        Ok(None)
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl EventEmitter for MockEventBus {
    fn broadcast_transient_system(&self, event: SystemEvent) {
        self.emitted.lock().unwrap().push(BusEvent::System(event));
    }

    async fn replay_historical_event(
        &self,
        _replay: HistoricalReplay<'_>,
    ) -> Result<Option<i64>, sqlx::Error> {
        Ok(None)
    }
}

#[cfg(test)]
mod guarded_discard_tests;
mod ongoing_pokes;

#[path = "../event_bus_projection.rs"]
mod projection;
#[doc(hidden)]
pub use projection::propagation::{
    hold_parent_recount_lock, reconcile_awaited_from, reconcile_parent_active_children_count,
};
#[doc(hidden)]
pub use projection::{project_open_cards, write_thread_title};
