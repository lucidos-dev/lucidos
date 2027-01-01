//! Tier-4 port for `lucidos-chat` (Wave D).
//!
//! Registered once at boot by `lucidos-engine-bin/src/wiring/chat.rs`.
//! Implemented by `lucidos-chat`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::api_shared::thread_reach::FollowUpReach;
use crate::core::blobs::{compute_hash, read_blob_as_base64, resolve_blob};
use crate::core::event_hooks::HookArgs;
use crate::core::events::{image_handle, ImageRef};
use crate::core::ResolvedModelSelection;
use crate::engine::archive_family::{rejection_text, ArchiveOutcome, ArchiveRejection};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::handoff_state::{handoff_brief, predecessor_of, BriefCause};
use crate::engine::pending_handoff::successor_first_message;
use crate::engine::prompt_footprint::WorkspacePromptFootprint;
use crate::engine::resume_anchor::{ChatResumeAnchor, ChatResumeFuture, ContinueChatOutcome};
use crate::engine::thread_events::{
    agent_thread_actor, ActorMode, ChildCompletionStatus, EventChannel, EventMeta, MessageOrigin,
    ThreadEvent, TriggerInvocation, WakeMode,
};
use crate::engine::thread_lifecycle::ThreadStatus;
use crate::engine::triage_facts::TriageRow;
use crate::engine::types::{AppContext, ChatImage, ProcessResult, UrlContext};
use crate::engine::{
    AgentUserInput, FollowUpUrgency, InputTurn, LucidosEngine, PreAdmission, PreEmittedOrigin,
};
use crate::llm::tools::WAKE_ARG;
use crate::runtime::CodingAgent;
use crate::scheduler::user_tasks::TriggerRunGrants;
use crate::triggers::continue_key::FireTarget;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const PLUGIN_SETUP_RULE: &str = "SETTING UP A NEW OR UPDATED PLUGIN, LOAD KNOWHOW FIRST:\n\
     When asked to set up a newly installed or updated plugin, FIRST \
     load_knowhow('system-knowhow/plugin-setup') and follow it: it owns reusing \
     an earlier run, the author's instructions, and doing the steps with the \
     user. Skip the load if you already loaded it in this thread.";

pub const TURN_RUNNING_MESSAGE: &str =
    "The model and effort stay fixed while a turn runs. Pick again when it ends.";

pub const RESTART_INTERRUPTED_TEXT: &str = "This response was interrupted by an engine restart.";

pub const SPAWN_PLACEHOLDER_CHARS: usize = 60;

pub use crate::engine::context_curation::context_mode::ContextMode;

#[derive(Debug, Clone)]
pub struct FollowUpSummary {
    pub child_title: String,
    pub delivery_description: String,
    pub reach: FollowUpReach,
}

#[derive(Debug, Clone)]
pub enum FollowUpToolError {
    NotYourChild(String),
    UnknownChild(String),
    ChildDiscarded(String),
    SelfTarget(String),
    Other(String),
}

#[derive(Debug, Clone)]
pub enum DetachToolError {
    NotYourChildOrUnknown(String),
    Other(String),
}

pub enum AgentArchivePortAck {
    Archived(ArchiveOutcome),
    Requested { thread_id: Uuid },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatSettingsOutcome {
    Recorded,
    OffLadder(String),
}

pub enum OrphanLane {
    LucidosAgent(Option<PreAdmission>),
    CodingAgent(Vec<AgentUserInput>),
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HeldMessageSummary {
    pub held_message_id: Uuid,
    pub thread_id: String,
    pub title: String,
    pub channel: String,
    pub section: String,
    pub status: ThreadStatus,
    pub preview: String,
    pub length: usize,
    pub image_count: usize,
    pub held_at: chrono::DateTime<chrono::Utc>,
    pub link: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetachCaller {
    User,
    Agent(Option<Uuid>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildDetachError {
    UnknownThread(Uuid),
    NotAChild(Uuid),
    NotYourChild(Uuid),
    Discarded(Uuid),
    Integrated(crate::engine::event_bus::IntegratedChildMoveRefused),
    SelfTarget(Uuid),
    NoCaller,
    Internal(String),
}

impl ChildDetachError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::UnknownThread(_) => 404,
            Self::NotAChild(_) | Self::Discarded(_) | Self::Integrated(_) => 409,
            Self::NotYourChild(_) | Self::NoCaller => 403,
            Self::SelfTarget(_) => 400,
            Self::Internal(_) => 500,
        }
    }
}

impl std::fmt::Display for ChildDetachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownThread(id) => write!(f, "No thread {id} exists in this workspace."),
            Self::NotAChild(id) => write!(f, "Thread {id} is already at top level."),
            Self::NotYourChild(id) => write!(
                f,
                "Thread {id} is not one of your child threads. A thread can only move \
                 its own direct children to top level."
            ),
            Self::Discarded(id) => write!(f, "Thread {id} was discarded, so it cannot be moved."),
            Self::Integrated(refusal) => refusal.fmt(f),
            Self::SelfTarget(_) => write!(
                f,
                "A thread cannot move itself to top level. Address one of its child threads."
            ),
            Self::NoCaller => write!(
                f,
                "Moving a child to top level needs a caller thread, and this request has none."
            ),
            Self::Internal(msg) => write!(f, "Moving the thread to top level failed: {msg}"),
        }
    }
}

impl std::error::Error for ChildDetachError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachAck {
    pub child_thread_id: Uuid,
    pub child_title: String,
    pub former_parent_id: Uuid,
}

#[derive(Debug)]
pub enum AgentArchiveError {
    UnknownThread(Uuid),
    Discarded(Uuid),
    Refused(ArchiveRejection),
    Internal(String),
}

impl AgentArchiveError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::UnknownThread(_) => 404,
            Self::Discarded(_) => 409,
            Self::Refused((status, _)) => status.as_u16(),
            Self::Internal(_) => 500,
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::UnknownThread(_) => "thread_not_found",
            Self::Discarded(_) => "thread_discarded",
            Self::Refused((_, body)) => body
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("archive_refused"),
            Self::Internal(_) => "internal_error",
        }
    }
}

impl std::fmt::Display for AgentArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownThread(id) => write!(f, "No thread {id} exists in this workspace."),
            Self::Discarded(id) => {
                write!(f, "Thread {id} was discarded, so it cannot be archived.")
            }
            Self::Refused(rejection) => write!(f, "{}", rejection_text(rejection)),
            Self::Internal(msg) => write!(f, "Archiving the thread failed: {msg}"),
        }
    }
}

impl std::error::Error for AgentArchiveError {}

pub enum AgentArchiveAck {
    Archived(ArchiveOutcome),
    Requested { thread_id: Uuid },
}

pub async fn record_archive_request(bus: &EventBus, thread_id: Uuid) -> Result<(), BoxError> {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ThreadArchiveRequested,
        meta: EventMeta::with_actor(Some(agent_thread_actor(thread_id))),
    })
    .await?;
    crate::log_legacy!(
        "[AgentArchive] {} asked to be archived when it settles",
        thread_id
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowUpCaller {
    Thread(Option<Uuid>),
    OwningAgent {
        workspace_id: String,
        thread_id: Uuid,
    },
}

impl From<Option<Uuid>> for FollowUpCaller {
    fn from(thread: Option<Uuid>) -> Self {
        Self::Thread(thread)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildFollowUpError {
    UnknownChild(Uuid),
    NotYourChild(Uuid),
    ChildDiscarded(Uuid),
    ChildIsDraft(Uuid),
    SelfTarget(Uuid),
    NoCaller,
    CrossWorkspaceUnsupported,
    Internal(String),
}

impl ChildFollowUpError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::UnknownChild(_) => 404,
            Self::NotYourChild(_) => 403,
            Self::ChildDiscarded(_) | Self::ChildIsDraft(_) => 409,
            Self::SelfTarget(_) => 400,
            Self::NoCaller => 403,
            Self::CrossWorkspaceUnsupported => 400,
            Self::Internal(_) => 500,
        }
    }
}

impl std::fmt::Display for ChildFollowUpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownChild(id) => write!(f, "No thread {id} exists in this workspace."),
            Self::NotYourChild(id) => write!(
                f,
                "Thread {id} is not one of your child threads. A thread can only \
                 follow up on children it spawned itself."
            ),
            Self::ChildDiscarded(id) => {
                write!(f, "Child thread {id} was discarded and cannot be reached.")
            }
            Self::ChildIsDraft(id) => write!(
                f,
                "Thread {id} is an unsent draft the user is still writing, so it cannot \
                 be followed up."
            ),
            Self::SelfTarget(_) => write!(
                f,
                "A thread cannot follow up on itself. Address one of its child threads."
            ),
            Self::NoCaller => write!(
                f,
                "A child follow-up needs a caller thread, and this request has none."
            ),
            Self::CrossWorkspaceUnsupported => write!(
                f,
                "Cross-workspace follow-up is not supported: a cross-workspace \
                 thread is always top-level, so it has no children to follow up on."
            ),
            Self::Internal(msg) => write!(f, "Child follow-up failed: {msg}"),
        }
    }
}

impl std::error::Error for ChildFollowUpError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUpDelivery {
    Running,
    Interrupted,
    WaitingForUserAnswer,
    Held,
    Revived,
}

impl FollowUpDelivery {
    pub fn from_status(status: ThreadStatus, urgency: FollowUpUrgency) -> Self {
        match status {
            ThreadStatus::Running if urgency.is_urgent() => Self::Interrupted,
            ThreadStatus::Running => Self::Running,
            ThreadStatus::WaitingForUserAnswer => Self::WaitingForUserAnswer,
            _ => Self::Revived,
        }
    }

    pub fn wants_pre_emit(&self) -> bool {
        matches!(self, Self::Revived)
    }

    pub fn effective_urgency(&self) -> FollowUpUrgency {
        match self {
            Self::Interrupted => FollowUpUrgency::Urgent,
            Self::Running | Self::WaitingForUserAnswer | Self::Held | Self::Revived => {
                FollowUpUrgency::Normal
            }
        }
    }

    pub fn describe(&self) -> &'static str {
        match self {
            Self::Running => {
                "The child was mid-turn, so this queues behind its current work or steers it."
            }
            Self::Interrupted => {
                "The child was mid-turn and this was urgent, so its current turn is being \
                 stopped and it will act on this next."
            }
            Self::WaitingForUserAnswer => {
                "The child is parked on a question or a permission card. It will not read \
                 this until a human answers."
            }
            Self::Held => {
                "The child is waiting on a human, so this is held. It is delivered once a human \
                 replies."
            }
            Self::Revived => "The child was not working, so a fresh turn starts now.",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FollowUpAck {
    pub child_thread_id: Uuid,
    pub reach: FollowUpReach,
    pub child_title: String,
    pub delivered_to: FollowUpDelivery,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SafeThread {
    pub thread_id: Uuid,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArchiveAllPreflight {
    pub safe: Vec<SafeThread>,
    pub safe_thread_count: usize,
    pub kept: BTreeMap<&'static str, usize>,
    pub kept_thread_count: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KeptThread {
    pub thread_id: Uuid,
    pub reason: String,
    pub slug: &'static str,
    pub thread_count: usize,
}

#[derive(Clone, Copy)]
pub struct ChatRound<'a> {
    pub text: &'a str,
    pub progress_notes: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionCardRefusal {
    pub text: String,
    pub debug: String,
}

impl QuestionCardRefusal {
    pub fn text(self) -> String {
        self.text
    }
}

macro_rules! must_see {
    () => {
        "a failure, a gap the user must know about, or something only the user can do or \
         decide, such as a payment, a sign-in or an approval. "
    };
}

macro_rules! open_card_is_no_read {
    () => {
        "On its own, a decision that an open card in this workspace already asks is a no. Blocked \
         lists the thread that holds that question or permission card. "
    };
}

macro_rules! users_turn_is_answered {
    () => {
        "A turn the user opens in this thread is answered as usual."
    };
}

macro_rules! parent_carries_the_read {
    () => {
        concat!(
            "Your report goes to your parent agent, which acts on it, and the user reads your \
             parent. A routine result (a pass, nothing found, already fixed, a ready change, a \
             status, a review verdict) is a no, because your parent carries the read. That \
             replaces the yes for an answer and no change. Your parent asks the user for any \
             approval. Say yes only for ",
            must_see!(),
            open_card_is_no_read!(),
            users_turn_is_answered!(),
        )
    };
}

pub const PARENT_ACTS_READ_RULE: &str = concat!(
    "SUB-THREAD READ DECISION: ",
    parent_carries_the_read!(),
    " Your no also clears an earlier yes the user has not read yet, so say yes again while \
     that earlier item still needs the user."
);

pub const PARENT_MAY_ACT_READ_RULE: &str = concat!(
    "SUB-THREAD READ DECISION, only when you wake your parent: ",
    parent_carries_the_read!(),
);

pub const BRIEF_NAMES_READER_READ_RULE: &str = concat!(
    "SUB-THREAD READ DECISION: Your report is filed for your parent agent, which reads it on its \
     next turn. It wakes nobody. Your brief says who reads the result, and your parent's latest \
     message on that wins. When the result is for your parent, or for a batch your parent \
     reports on, a routine result (a pass, nothing found, nothing useful, already fixed, a \
     ready change, a status, a review verdict) is a no. That replaces the yes for an answer and no change. When \
     the user waits for this answer or reads this thread, or no reader is named, decide as \
     usual. Whoever reads it, say yes for ",
    must_see!(),
    "A check that could not run is a failure. ",
    open_card_is_no_read!(),
    users_turn_is_answered!(),
);

pub const WAKE_THRESHOLD: f64 = 0.3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeDecision {
    Requested,
    NotRequested,
}

impl WakeDecision {
    pub fn from_probability(must_act: Option<f64>) -> Self {
        match must_act {
            Some(p) if p < WAKE_THRESHOLD => Self::NotRequested,
            _ => Self::Requested,
        }
    }

    pub fn from_wake(wake: bool) -> Self {
        if wake {
            Self::Requested
        } else {
            Self::NotRequested
        }
    }

    pub fn wake(self) -> bool {
        self == Self::Requested
    }

    pub fn from_tool_args(args: &serde_json::Value) -> Result<Self, String> {
        args[WAKE_ARG]
            .as_bool()
            .map(Self::from_wake)
            .ok_or_else(|| {
                format!(
                    "Error: wake_parent needs `{WAKE_ARG}`: true when your parent must act on this \
                     turn's report now, false when it can read it on its next turn."
                )
            })
    }

    pub fn event(self) -> ThreadEvent {
        match self {
            Self::Requested => ThreadEvent::ParentWakeRequested { decision: false },
            Self::NotRequested => ThreadEvent::ParentWakeNotRequested,
        }
    }

    pub fn ack(self) -> &'static str {
        match self {
            Self::Requested => {
                "Recorded. When this turn ends, your report wakes your parent thread. A \
                 follow-up that reaches you first reopens the decision."
            }
            Self::NotRequested => {
                "Recorded. When this turn ends cleanly, your report is filed on your parent \
                 thread, which reads it on its next turn. A failure still wakes it, and a \
                 follow-up that reaches you first reopens the decision."
            }
        }
    }

    pub fn declared_ack(mode: WakeMode) -> String {
        let effect = match mode {
            WakeMode::Wake => "Your clean report wakes it.",
            WakeMode::WakeWhenAllDone => {
                "Your clean report wakes it once no other child of its batch is still working."
            }
            WakeMode::NoWake => {
                "Every report you send is filed, a failure too, and it reads them on its next \
                 turn. If you need the user, ask on your own card."
            }
        };
        let failure = match mode {
            WakeMode::NoWake => "",
            WakeMode::Wake | WakeMode::WakeWhenAllDone => " A failure still wakes it.",
        };
        format!(
            "Nothing recorded. Your parent declared your wake mode, `{}`, when it spawned you, \
             so this turn's report follows it and this call changes nothing. {effect}{failure}",
            mode.as_str()
        )
    }
}

pub async fn record_wake_decision(
    bus: &EventBus,
    thread_id: Uuid,
    decision: WakeDecision,
    actor: Option<MessageOrigin>,
) -> Result<(), BoxError> {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: decision.event(),
        meta: EventMeta::with_actor(actor),
    })
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeDuty {
    NoParent,
    Declared(WakeMode),
    Decide,
}

impl WakeDuty {
    pub async fn of_thread(pool: &PgPool, thread_id: Uuid) -> Self {
        let row = sqlx::query_as::<_, (Option<Uuid>, Option<String>)>(&format!(
            "SELECT CASE WHEN successor_thread_id IS NULL AND NOT {} THEN parent_thread_id END, \
                    wake_mode \
             FROM thread_summaries WHERE thread_id = $1",
            crate::engine::handoff_sql::unprompted_handoff_sql("$1")
        ))
        .bind(thread_id)
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|e| {
            crate::log_legacy!("[TurnEnd] Parent of {} unreadable: {}", thread_id, e);
            None
        });
        match row {
            Some((Some(_), Some(mode))) => {
                WakeMode::parse(&mode).map_or(Self::Decide, Self::Declared)
            }
            Some((Some(_), None)) => Self::Decide,
            _ => Self::NoParent,
        }
    }

    pub fn read_rule(self) -> &'static str {
        match self {
            Self::NoParent => "",
            Self::Decide => PARENT_MAY_ACT_READ_RULE,
            Self::Declared(WakeMode::NoWake) => BRIEF_NAMES_READER_READ_RULE,
            Self::Declared(WakeMode::Wake | WakeMode::WakeWhenAllDone) => PARENT_ACTS_READ_RULE,
        }
    }

    pub fn parent_acts(self) -> bool {
        matches!(
            self,
            Self::Declared(WakeMode::Wake | WakeMode::WakeWhenAllDone)
        )
    }

    pub async fn owes_a_decision(pool: &PgPool, thread_id: Uuid) -> bool {
        Self::of_thread(pool, thread_id).await == Self::Decide
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadCarry {
    None,
    ParentReport,
    Integrated,
}

impl ReadCarry {
    pub fn is_carried(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn is_integrated(self) -> bool {
        matches!(self, Self::Integrated)
    }
}

pub async fn trigger_process_result(
    pool: &PgPool,
    result: ProcessResult,
) -> Result<ProcessResult, BoxError> {
    let terminal: Option<String> = sqlx::query_scalar(
        "SELECT event_type FROM events \
         WHERE aggregate = 'thread' AND aggregate_id = $1 \
           AND event_type = ANY($2::text[]) \
           AND sequence > (SELECT MAX(sequence) FROM events \
                           WHERE aggregate = 'thread' AND aggregate_id = $1 \
                             AND event_type = 'TriggerStarted') \
         ORDER BY sequence ASC LIMIT 1",
    )
    .bind(result.thread_id.to_string())
    .bind(ThreadEvent::TERMINATOR_EVENT_TYPES)
    .fetch_optional(pool)
    .await?;
    if terminal.as_deref() == Some("ResponseAborted") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "The trigger run was interrupted before it completed",
        )
        .into());
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnFinish {
    Finished(ChildCompletionStatus),
    CutShort,
}

pub async fn thread_awaits_children(pool: &PgPool, thread_id: Uuid) -> bool {
    use crate::core::store::awaits_children_sql;

    sqlx::query_scalar::<_, bool>(&format!(
        "SELECT {} FROM (SELECT 1) AS _ LEFT JOIN thread_summaries t ON t.thread_id = $1",
        awaits_children_sql("t", "$1", "$2")
    ))
    .bind(thread_id)
    .bind(WakeMode::NoWake.as_str())
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[TurnEnd] Could not read awaited children for {}: {}",
            thread_id,
            e
        );
        false
    })
}

pub struct SpawnNaming {
    pub caller_title: Option<String>,
    pub placeholder: String,
}

pub fn spawn_naming(caller_title: Option<&str>, prompt: &str) -> SpawnNaming {
    let caller_title = caller_title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let placeholder = caller_title.clone().unwrap_or_else(|| {
        prompt
            .trim()
            .chars()
            .take(SPAWN_PLACEHOLDER_CHARS)
            .collect()
    });
    SpawnNaming {
        caller_title,
        placeholder,
    }
}

pub fn images_for_row(workspace: &Path, payload: &serde_json::Value) -> Option<Vec<ChatImage>> {
    let images: Vec<ChatImage> = payload
        .get("user_image_hashes")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .filter_map(|hash| read_blob_as_base64(workspace, hash))
        .map(|(base64, mime_type)| ChatImage { base64, mime_type })
        .collect();
    (!images.is_empty()).then_some(images)
}

pub fn current_image_handles(workspace: &Path, images: &[ChatImage]) -> Vec<Option<String>> {
    images
        .iter()
        .map(|img| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&img.base64)
                .ok()?;
            let hash = compute_hash(&bytes);
            resolve_blob(workspace, &hash)?;
            Some(image_handle(ImageRef::BlobHash(&hash)))
        })
        .collect()
}

pub fn handles_note(handles: &[String]) -> String {
    if handles.is_empty() {
        String::new()
    } else {
        format!(" ({})", handles.join(" "))
    }
}

pub fn provider_blocked_input(thread_id: Uuid, policy: &'static str, message: &str) -> String {
    let brief = handoff_brief(
        thread_id,
        BriefCause::ProviderBlocked { policy },
        true,
        None,
    );
    successor_first_message(&brief, Some(message), message)
}

pub async fn carry_plan_marker(
    pool: &PgPool,
    repo_root: &Path,
    successor_thread_id: Uuid,
    successor_branch: &str,
) {
    let old_branch = match predecessor_of(pool, successor_thread_id).await {
        Ok(Some(old)) => {
            crate::engine::session_queries::lookup_session_branch_for_thread(pool, old).await
        }
        Ok(None) => None,
        Err(e) => {
            crate::log_legacy!("[Successor] predecessor of {}: {}", successor_thread_id, e);
            None
        }
    };
    let Some(old_branch) = old_branch else {
        return;
    };
    if let Err(e) =
        crate::engine::git_ops::carry_planned(pool, repo_root, &old_branch, successor_branch).await
    {
        crate::log_legacy!(
            "[Successor] could not carry the plan marker from {} to {}: {}",
            old_branch,
            successor_branch,
            e
        );
    }
}

pub fn start_channel(stamped: Option<&str>, start_type: Option<&str>) -> Option<EventChannel> {
    stamped
        .and_then(EventChannel::from_wire)
        .or(match start_type {
            Some("TriggerStarted") => Some(EventChannel::Trigger),
            Some("MessageReceived") => Some(EventChannel::Chat),
            _ => None,
        })
}

pub async fn emit_restart_abort(
    bus: &EventBus,
    thread_id: Uuid,
    text: String,
    start_id: Option<Uuid>,
    channel: Option<EventChannel>,
) -> Result<(), BoxError> {
    use crate::engine::thread_events::AbortCause;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ResponseAborted {
            text,
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: AbortCause::RecoveryAfterRestart,
        },
        meta: EventMeta {
            channel,
            request_event_id: start_id,
            actor: Some(MessageOrigin::system()),
            ..EventMeta::NONE
        },
    })
    .await?;
    Ok(())
}

pub struct ProcessMessageRequest<'a> {
    pub user_message: &'a str,
    pub model_override: Option<&'a str>,
    pub app_context: Option<AppContext>,
    pub file_context: Option<String>,
    pub reasoning_effort: Option<&'a str>,
    pub provider_override: Option<&'a str>,
    pub images: Option<&'a [ChatImage]>,
    pub device_id: Option<&'a str>,
    pub use_coding_agent: Option<bool>,
    pub event_id: Option<&'a str>,
    pub thread_id: Option<Uuid>,
    pub conflict_change_id: Option<Uuid>,
    pub repo_id: Option<&'a str>,
    pub url_context: Option<UrlContext>,
    pub parent_thread_id: Option<Uuid>,
    pub spawning_event_id: Option<Uuid>,
    pub wake_mode: Option<WakeMode>,
    pub mode: ActorMode,
    pub cc_model: Option<&'a str>,
    pub coding_agent: Option<CodingAgent>,
    pub pre_emitted_origin: Option<PreEmittedOrigin>,
    pub title: Option<&'a str>,
    pub origin: Option<MessageOrigin>,
    pub voice_session_id: Option<Uuid>,
    pub urgency: FollowUpUrgency,
    pub input_turn: Option<InputTurn>,
    pub hook_args: Option<&'a HookArgs>,
}

pub struct ProcessTriggerRequest<'a> {
    pub trigger_id: &'a str,
    pub trigger_name: &'a str,
    pub slug: &'a str,
    pub prompt: &'a str,
    pub invocation: TriggerInvocation,
    pub go_to_review: bool,
    pub mcp_servers: Vec<String>,
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub queue_entry_id: Uuid,
    pub retry_of: Option<crate::engine::thread_events::RetryOf>,
    pub target: FireTarget,
    pub actor_email: Option<String>,
}

#[async_trait]
pub trait ChatPort: Send + Sync {
    async fn follow_up_child_thread_for_tool(
        &self,
        engine: &Arc<LucidosEngine>,
        caller_thread_id: Uuid,
        child_thread_id: Uuid,
        message: &str,
        urgency: FollowUpUrgency,
    ) -> Result<FollowUpSummary, FollowUpToolError>;

    async fn detach_child_thread_for_tool(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        child_thread_id: Uuid,
    ) -> Result<String, DetachToolError>;

    async fn archive_as_agent_for_tool(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Uuid,
        target_thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentArchivePortAck, String>;

    async fn execute_wake_parent_tool(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, String>;

    async fn execute_triage_threads(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Result<String, String>;

    async fn execute_apply_thread_triage(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, String>;

    async fn list_held_messages_json(
        &self,
        engine: &LucidosEngine,
        limit: i64,
    ) -> Result<String, String>;

    // --- Expanded by lucidos-chat ---

    async fn process_message_with_steps(
        &self,
        engine: &LucidosEngine,
        request: ProcessMessageRequest<'_>,
    ) -> Result<ProcessResult, BoxError>;

    async fn process_trigger(
        &self,
        engine: &LucidosEngine,
        request: ProcessTriggerRequest<'_>,
    ) -> Result<ProcessResult, BoxError>;

    #[allow(clippy::too_many_arguments)]
    async fn process_orphan(
        &self,
        engine: &LucidosEngine,
        text: &str,
        images: Option<&[ChatImage]>,
        thread_id: Uuid,
        spawning_event_id: Option<Uuid>,
        mode: ActorMode,
        origin: Option<PreEmittedOrigin>,
        lane: OrphanLane,
    ) -> Result<ProcessResult, BoxError>;

    fn clean_response(&self, engine: &LucidosEngine, content: &str) -> String;

    fn describe_tool(&self, engine: &LucidosEngine, name: &str, args: &serde_json::Value)
        -> String;

    #[allow(clippy::too_many_arguments)]
    fn spawn_thread(
        &self,
        engine: &LucidosEngine,
        prompt: &str,
        parent_thread_id: Option<Uuid>,
        spawning_event_id: Option<Uuid>,
        wake_mode: Option<WakeMode>,
        child_thread_id: Uuid,
        pre_emitted_origin: Option<Uuid>,
        caller_title: Option<&str>,
        route: ResolvedModelSelection,
        origin: Option<MessageOrigin>,
        hook_args: HookArgs,
    ) -> Result<(Uuid, tokio::task::JoinHandle<()>), BoxError>;

    async fn continue_chat(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
        grants: TriggerRunGrants,
    ) -> Result<ContinueChatOutcome, BoxError>;

    #[allow(clippy::too_many_arguments)]
    fn spawn_chat_resume(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        engine_note: String,
        channel: EventChannel,
        actor: Option<MessageOrigin>,
        anchor: ChatResumeAnchor,
    ) -> ChatResumeFuture;

    fn spawn_held_message_release(&self, engine: &Arc<LucidosEngine>, thread_id: Uuid);

    async fn list_held_messages(
        &self,
        engine: &LucidosEngine,
        limit: i64,
    ) -> Result<Vec<HeldMessageSummary>, sqlx::Error>;

    async fn detach_child_thread(
        &self,
        engine: &LucidosEngine,
        caller: DetachCaller,
        child_thread_id: Uuid,
        meta: EventMeta,
    ) -> Result<DetachAck, ChildDetachError>;

    #[allow(clippy::too_many_arguments)]
    async fn follow_up_child_thread(
        &self,
        engine: &Arc<LucidosEngine>,
        caller: FollowUpCaller,
        child_thread_id: Uuid,
        message: &str,
        images: Option<Vec<ChatImage>>,
        event_id: Option<Uuid>,
        caller_workspace: Option<&str>,
        urgency: FollowUpUrgency,
    ) -> Result<FollowUpAck, ChildFollowUpError>;

    async fn archive_as_agent(
        &self,
        engine: &LucidosEngine,
        caller_thread_id: Option<Uuid>,
        target_thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentArchiveAck, AgentArchiveError>;

    async fn spawn_title_generation(&self, engine: &LucidosEngine, thread_id: &str);

    async fn generate_title_for_summary(
        &self,
        engine: &LucidosEngine,
        thread_id: Option<Uuid>,
        summary: &str,
    ) -> Result<String, BoxError>;

    async fn record_chat_settings(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        pick: ResolvedModelSelection,
        actor: Option<MessageOrigin>,
        require_ladder_pick: bool,
    ) -> Result<ChatSettingsOutcome, BoxError>;

    async fn mid_turn_override_differs(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        overrides: ResolvedModelSelection,
    ) -> Result<bool, sqlx::Error>;

    async fn resolve_available_route_overrides(
        &self,
        pool: &PgPool,
        routes: &crate::runtime::intelligence_ladder::ModelRoutes,
        use_coding_agent: Option<bool>,
        thread_id: Option<Uuid>,
        exclude_event_id: Option<Uuid>,
        overrides: ResolvedModelSelection,
    ) -> ResolvedModelSelection;

    async fn workspace_prompt_footprint(
        &self,
        engine: &LucidosEngine,
    ) -> Result<WorkspacePromptFootprint, BoxError>;

    async fn answer_lucidos_side_question(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<String, String>;

    async fn start_hook_knowhow(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
    ) -> String;

    async fn decide_chat_agent_read(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
        args: &serde_json::Value,
    ) -> Result<(bool, &'static str), String>;

    async fn judge_prose_handoff(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        reply: &str,
    ) -> bool;

    async fn gate_chat_turn_end(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
        read_decided: bool,
        reply: &str,
        finish: TurnFinish,
    );

    async fn gate_coding_agent_turn_end(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        has_changes: bool,
        session_start: Option<i64>,
    );

    async fn parent_carries_read_for_coding_agent(
        &self,
        pool: &PgPool,
        thread_id: Uuid,
        decision: crate::engine::read_request::ReadDecision,
    ) -> ReadCarry;

    async fn re_estimate_expected_wake(&self, engine: &LucidosEngine, thread_id: Uuid);

    async fn refuse_card(
        &self,
        pool: &PgPool,
        thread_id: Uuid,
        tool_use_id: &str,
        card: crate::engine::permission::prepare::ResolvedCard<'_>,
        message: Option<&str>,
        round: Option<ChatRound<'_>>,
    ) -> Option<QuestionCardRefusal>;

    fn archive_all_preflight(&self, rows: &[TriageRow]) -> ArchiveAllPreflight;

    fn archive_all_completed_preflight(&self, rows: &[TriageRow]) -> ArchiveAllPreflight;

    fn archive_all_refusal_kept_slug(&self, body: &serde_json::Value) -> &'static str;

    fn archive_all_still_safe(
        &self,
        rows: &[TriageRow],
        confirmed: &[Uuid],
    ) -> (Vec<Uuid>, Vec<KeptThread>);

    fn start_successor_session(&self, engine: &Arc<LucidosEngine>, thread_id: Uuid);

    async fn resume_failed_input(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        message: &str,
    ) -> String;

    fn spawn_parked_hook_start_answer(&self, engine: Arc<LucidosEngine>, thread_id: Uuid);
}

impl LucidosEngine {
    pub fn register_chat_port(&self, port: Arc<dyn ChatPort>) {
        let _ = self.chat_port.set(port);
    }

    pub fn chat_port(&self) -> Option<&Arc<dyn ChatPort>> {
        self.chat_port.get()
    }
}
