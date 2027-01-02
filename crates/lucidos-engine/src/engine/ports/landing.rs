//! Engine-tier ports, shared types, and read helpers for `lucidos-landing`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::core::changes::{Change, ChangeStatus};
use crate::core::event_hooks::{PendingEvent, PROPOSAL_CHECK_EVENT};
use crate::engine::build_deferral::BuildRequest;
use crate::engine::change_ops::apply_claim::ApplyClaim;
use crate::engine::event_bus::{BusEvent, EventBus, HookRefusal, SystemEvent};
use crate::engine::git_ops::{
    any_iframe_bundled_file_changed, bounded_fix_refusal_for, branch_head_sha, canonical_repo_root,
    lands_plan_files_only, lane_branch, needs_hardening, plan_marker_snapshot, worktrees_dir,
    BoundedFixInputs, HardenCertificate, HardenTier, LandingOrder, PlanMarkerKind,
    PlanMarkerSnapshot, PlanMarkerState, ReviewCoverage,
};
use crate::engine::thread_events::landing_lane::lane_batch_of_thread;
use crate::engine::thread_events::{
    CodingAgentKind, EventChannel, EventMeta, MessageOrigin, ThreadEvent, UnproposedReason,
};
use crate::engine::thread_lifecycle::CodingAgentChangeState;
use crate::engine::types::AgentSession;
use crate::engine::{AgentUserInput, ApplyResult, LucidosEngine};

pub use crate::core::changes::settling_thread_ids;
pub use crate::engine::thread_events::change_hold::{PlanHold, ProposalHold};
pub use crate::engine::thread_events::landing_lane::{
    lane_batch_ended, LaneHoldRelease, LaneMember, LaneSnapshot,
};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type AgentSessions = tokio::sync::Mutex<HashMap<Uuid, AgentSession>>;

pub const APPLIED_IN_BROADCAST: i64 = 15;
pub const CHANGE_APPLIED_ONCE_INDEX: &str = "events_change_applied_once";
pub const SET_ASIDE_APPLY_REFUSAL: &str =
    "This change is set aside. Bring it back before applying it.";
pub const MERGE_OWNED_BY_RESOLVER_MESSAGE: &str =
    "A merge resolution is already in flight for this change. The coding-agent \
     session owns the merge until it finishes; the change applies automatically \
     when it does.";
pub const DISARMED_BY_OWNER: &str = "Canceled.";
pub const LANE_THREAD_CLOSED: &str = "The lane thread was archived, deleted or discarded.";
pub const LANDED_BATCH_REFUSAL: &str =
    "This landing batch landed. Start a new coding-agent thread for follow-up work.";
pub const FAILED_BATCH_REFUSAL_PREFIX: &str = "This landing batch failed: ";

pub const NOTHING_PROPOSED: &str = "The thread settled without proposing a change.";
pub const CHANGE_RESOLVED: &str = "The change was already applied or discarded.";
pub const CHANGE_EMPTY: &str = "The change has no file changes left.";
pub const CHANGE_WITHDRAWN: &str = "The change went back to unfinished work on its branch.";
pub const CHANGE_SET_ASIDE: &str = "The change was set aside.";
pub const THREAD_GONE: &str = "The thread no longer exists.";

const SHORT_BATCH_ID_LEN: usize = 8;

/// Local hostname for landing gateway peer identification.
pub fn local_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes within the supplied buffer.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return None;
    }
    let end = buf.iter().position(|&byte| byte == 0).unwrap_or(buf.len());
    let hostname = String::from_utf8_lossy(&buf[..end]);
    let hostname = hostname.trim();
    (!hostname.is_empty()).then(|| hostname.to_string())
}

/// Whether the process `pid` still responds to signal 0.
pub fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 checks process liveness without delivering a signal.
    unsafe { libc::kill(pid, 0) == 0 }
}

pub struct LiveSessionInfo {
    pub worktree_path: PathBuf,
    pub msg_tx: tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    pub last_event_at: Arc<std::sync::atomic::AtomicI64>,
}

pub struct ProposeChangeInput<'a> {
    pub thread_id: Uuid,
    pub branch_name: &'a str,
    pub repo_root: &'a str,
    pub description: &'a str,
    pub files: &'a [String],
    pub requires_restart: bool,
    pub channel: EventChannel,
    pub head_sha: Option<&'a str>,
    pub origin: Option<MessageOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMerge {
    pub pre: String,
    pub post: String,
    pub landing: Option<String>,
}

impl AppliedMerge {
    pub fn new(pre: &str, post: &str) -> Self {
        Self {
            pre: pre.to_string(),
            post: post.to_string(),
            landing: None,
        }
    }

    pub fn landing(first_parent: &str, merge: &str) -> Self {
        Self {
            landing: Some(merge.to_string()),
            ..Self::new(first_parent, merge)
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ApplyKindContext {
    pub kind: CodingAgentKind,
    pub app_id: Option<String>,
}

impl ApplyKindContext {
    pub fn is_app(&self) -> bool {
        matches!(self.kind, CodingAgentKind::App)
    }

    pub fn is_lucidos_source(&self) -> bool {
        matches!(self.kind, CodingAgentKind::Lucidos)
    }
}

pub async fn load_apply_kind_context(
    pool: &sqlx::PgPool,
    thread_id: Option<Uuid>,
) -> ApplyKindContext {
    let Some(tid) = thread_id else {
        return ApplyKindContext::default();
    };
    let row = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT coding_agent_kind, coding_agent_folder \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(tid)
    .fetch_optional(pool)
    .await;
    let (kind_str, folder) = match row {
        Ok(Some((k, f))) => (k, f),
        _ => return ApplyKindContext::default(),
    };
    let kind = match kind_str.as_deref() {
        Some(s) => CodingAgentKind::parse(s),
        None => CodingAgentKind::Lucidos,
    };
    let app_id = if matches!(kind, CodingAgentKind::App) {
        folder
            .as_deref()
            .and_then(|f| f.trim_end_matches('/').rsplit('/').next())
            .map(str::to_string)
    } else {
        None
    };
    ApplyKindContext { kind, app_id }
}

pub fn now_epoch_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Debug, PartialEq, Eq)]
pub enum MergeOwnership {
    ResolverOwnsIt,
    CallerMayMerge,
}

pub fn decide_merge_ownership(
    pairing_open: Option<bool>,
    resolver_present: bool,
) -> MergeOwnership {
    if resolver_present && pairing_open != Some(false) {
        MergeOwnership::ResolverOwnsIt
    } else {
        MergeOwnership::CallerMayMerge
    }
}

pub fn bind_in_place_conflict_resolution(
    sessions: &mut HashMap<Uuid, AgentSession>,
    thread_id: Uuid,
    change_id: Uuid,
) {
    if let Some(s) = sessions.get_mut(&thread_id) {
        s.conflict = Some(crate::engine::types::ConflictBinding::InPlace { change_id });
    }
}

pub async fn thread_is_external_repo(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT coding_agent_is_external_repo FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .map(|opt| opt.unwrap_or(false))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanFloor {
    Exempt,
    Clear(PlanMarkerKind),
    Held(PlanHold),
}

impl PlanFloor {
    pub fn decide(kind: &ApplyKindContext, state: PlanMarkerState) -> Self {
        if !kind.is_lucidos_source() {
            return PlanFloor::Exempt;
        }
        match state {
            PlanMarkerState::Present(PlanMarkerKind::PlanOnly) => {
                PlanFloor::Held(PlanHold::PlanOnlyCode)
            }
            PlanMarkerState::Present(k) if k.satisfies_gate() => PlanFloor::Clear(k),
            PlanMarkerState::Present(_) => PlanFloor::Held(PlanHold::AwaitingApproval),
            PlanMarkerState::Changed => PlanFloor::Held(PlanHold::Changed),
            PlanMarkerState::Missing => PlanFloor::Held(PlanHold::Missing),
            PlanMarkerState::Unreadable => PlanFloor::Held(PlanHold::Unreadable),
        }
    }

    pub fn with_landing(self, landing: &[String]) -> Self {
        match self {
            PlanFloor::Held(PlanHold::PlanOnlyCode)
            | PlanFloor::Clear(PlanMarkerKind::PlanOnly) => {
                if lands_plan_files_only(landing) {
                    PlanFloor::Clear(PlanMarkerKind::PlanOnly)
                } else {
                    PlanFloor::Held(PlanHold::PlanOnlyCode)
                }
            }
            PlanFloor::Held(PlanHold::AwaitingApproval) if lands_plan_files_only(landing) => {
                PlanFloor::Held(PlanHold::PlanOnlyAwaitingApproval)
            }
            floor => floor,
        }
    }
}

pub fn apply_must_harden(
    kind: &ApplyKindContext,
    hardened: bool,
    landing: Option<&[String]>,
) -> bool {
    !kind.is_app() && needs_hardening(hardened, landing.unwrap_or_default())
}

pub fn change_plan_context(
    kind: CodingAgentKind,
    marker: &PlanMarkerSnapshot,
    landing: Option<&[String]>,
) -> Value {
    let (state, marker_kind) = match marker.state {
        PlanMarkerState::Present(kind) => ("present", Some(kind.as_db())),
        PlanMarkerState::Missing => ("missing", None),
        PlanMarkerState::Changed => ("changed", None),
        PlanMarkerState::Unreadable => ("unreadable", None),
    };
    json!({
        "coding_agent_kind": kind.as_str(),
        "landing_files": landing,
        "plan_marker": {
            "state": state,
            "kind": marker_kind,
            "file_bound": marker.file_bound,
        },
    })
}

async fn observe_plan(
    bus: &EventBus,
    thread_id: Uuid,
    event_type: &str,
    context: Value,
    refused: bool,
) {
    bus.observe_change_hooks(
        &PendingEvent {
            event_type: event_type.to_string(),
            payload: json!({ "thread_id": thread_id, "change_context": context }),
        },
        thread_id,
        refused,
    )
    .await;
}

pub async fn read_proposal_floor(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    repo_root: &Path,
    branch_name: &str,
    files: &[String],
    bus: Option<&EventBus>,
) -> PlanFloor {
    let context = load_apply_kind_context(pool, Some(thread_id)).await;
    let marker = if context.is_lucidos_source() {
        plan_marker_snapshot(pool, repo_root, branch_name).await
    } else {
        PlanMarkerSnapshot {
            state: PlanMarkerState::Missing,
            file_bound: None,
            verified_plan_path: None,
        }
    };
    let floor = PlanFloor::decide(&context, marker.state).with_landing(files);
    let floor = if matches!(floor, PlanFloor::Clear(kind) if kind.is_file_bounded())
        && bounded_fix_refusal_for(BoundedFixInputs {
            bound: Ok(marker.file_bound.clone().unwrap_or_default()),
            committed: Ok(files.to_vec()),
            dirty: Ok(Vec::new()),
        })
        .is_some()
    {
        PlanFloor::Held(PlanHold::OutsideBound)
    } else {
        floor
    };
    if let Some(bus) = bus {
        observe_plan(
            bus,
            thread_id,
            PROPOSAL_CHECK_EVENT,
            change_plan_context(context.kind, &marker, Some(files)),
            matches!(floor, PlanFloor::Held(_)),
        )
        .await;
    }
    floor
}

pub async fn read_proposal_hold(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    thread_id: Uuid,
    repo_root: &Path,
    branch_name: &str,
    files: &[String],
) -> Option<ProposalHold> {
    let head = branch_head_sha(repo_root, branch_name).await;
    read_proposal_readiness(
        pool,
        bus,
        thread_id,
        repo_root,
        branch_name,
        files,
        head.as_deref(),
    )
    .await
    .err()
}

pub async fn read_proposal_readiness(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    thread_id: Uuid,
    repo_root: &Path,
    branch_name: &str,
    files: &[String],
    head_sha: Option<&str>,
) -> Result<bool, ProposalHold> {
    if crate::engine::handoff_state::handed_off(pool, thread_id).await {
        return Err(ProposalHold::CarriedBySuccessor);
    }
    match read_proposal_floor(pool, thread_id, repo_root, branch_name, files, Some(bus)).await {
        PlanFloor::Held(hold) => Err(ProposalHold::Plan(hold)),
        PlanFloor::Exempt => Ok(false),
        PlanFloor::Clear(_) => {
            let certificate = HardenCertificate::load(pool, repo_root, branch_name).await;
            let covers = |tier| {
                head_sha
                    .is_some_and(|sha| certificate.as_ref().is_some_and(|c| c.covers(sha, tier)))
            };
            if crate::engine::integrated::thread_is_integrated(pool, thread_id).await
                && crate::engine::integrated::expected_harden_tier(pool, branch_name).await
                    == HardenTier::Fast
                && !lands_plan_files_only(files)
            {
                let ready = match head_sha {
                    Some(head) => {
                        crate::core::store::integrated::integration_attempt(pool, thread_id, None)
                            .await
                            .unwrap_or_else(|e| {
                                crate::log_legacy!(
                                    "[Integrated] Could not read attempt for {thread_id}: {e}"
                                );
                                None
                            })
                            .is_some_and(|a| {
                                a.current
                                    && a.branch_name == branch_name
                                    && a.ready_head.as_deref() == Some(head)
                            })
                    }
                    None => false,
                };
                return Err(if ready || covers(HardenTier::Fast) {
                    ProposalHold::IntegratedIntoParent
                } else {
                    ProposalHold::HardeningMissing
                });
            }
            let hardened = covers(HardenTier::Full);
            if needs_hardening(hardened, files) {
                Err(ProposalHold::HardeningMissing)
            } else {
                Ok(hardened)
            }
        }
    }
}

pub async fn held_plan(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<PlanHold> {
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'reason' FROM events \
         WHERE thread_id = $1 AND event_type = 'ProposalWithheld' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!("[Changes] Could not read the plan hold of {thread_id}: {e}");
        None
    })
    .flatten();
    match reason.as_deref().and_then(UnproposedReason::parse)? {
        UnproposedReason::PlanChanged => Some(PlanHold::Changed),
        UnproposedReason::PlanMissing => Some(PlanHold::Missing),
        UnproposedReason::PlanUnreadable => Some(PlanHold::Unreadable),
        UnproposedReason::PlanAwaitingApproval => Some(PlanHold::AwaitingApproval),
        UnproposedReason::OutsideBound => Some(PlanHold::OutsideBound),
        UnproposedReason::PlanOnlyCode => Some(PlanHold::PlanOnlyCode),
        _ => None,
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct HoldReentry {
    pub plan: bool,
    pub hardening: bool,
}

impl HoldReentry {
    pub fn contains(self, hold: ProposalHold) -> bool {
        match hold {
            ProposalHold::Plan(PlanHold::PlanOnlyAwaitingApproval)
            | ProposalHold::IntegratedIntoParent
            | ProposalHold::CarriedBySuccessor => false,
            ProposalHold::Plan(_) => self.plan,
            ProposalHold::HardeningMissing => self.hardening,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProposeOutcome {
    Proposed(Uuid),
    Held(ProposalHold),
    Unfinished,
    AwaitingLanding(Uuid),
    Refused(HookRefusal),
}

pub async fn emit_change_withdrawn(
    bus: &EventBus,
    thread_id: Uuid,
    change_id: Uuid,
    actor: Option<MessageOrigin>,
) -> Result<(), BoxError> {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ChangeWithdrawn {
            change_id: change_id.to_string(),
        },
        meta: EventMeta::with_actor(actor),
    })
    .await
    .map_err(|e| format!("could not withdraw change {change_id}: {e}"))?;
    Ok(())
}

pub async fn emit_proposal_withheld(
    bus: &EventBus,
    thread_id: Uuid,
    branch_name: &str,
    files: &[String],
    reason: UnproposedReason,
    agent_returns: bool,
) {
    emit_proposal_withheld_at_head(
        bus,
        thread_id,
        branch_name,
        files,
        reason,
        agent_returns,
        None,
    )
    .await;
}

pub async fn emit_proposal_withheld_at_head(
    bus: &EventBus,
    thread_id: Uuid,
    branch_name: &str,
    files: &[String],
    reason: UnproposedReason,
    agent_returns: bool,
    head_sha: Option<&str>,
) {
    emit_held_proposal(
        bus,
        thread_id,
        ThreadEvent::ProposalWithheld {
            branch_name: branch_name.to_owned(),
            files: files.to_vec(),
            reason,
            agent_returns,
            head_sha: head_sha.map(str::to_owned),
            hook_refusal: None,
        },
    )
    .await;
}

pub async fn emit_refused_proposal(
    bus: &EventBus,
    thread_id: Uuid,
    branch_name: &str,
    files: &[String],
    refusal: &HookRefusal,
) {
    emit_held_proposal(
        bus,
        thread_id,
        ThreadEvent::ProposalWithheld {
            branch_name: branch_name.to_owned(),
            files: files.to_vec(),
            reason: UnproposedReason::HookRefused,
            agent_returns: false,
            head_sha: None,
            hook_refusal: Some(refusal.proposal_refusal()),
        },
    )
    .await;
}

async fn emit_held_proposal(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    bus.emit_or_log(
        BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        },
        "[Changes] ProposalWithheld",
    )
    .await;
}

pub async fn branch_moved_since_last_idle(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    repo_root: &Path,
    branch_name: &str,
) -> bool {
    let current = branch_head_sha(repo_root, branch_name).await;
    head_differs_from_last_idle(pool, thread_id, current.as_deref()).await
}

pub async fn head_differs_from_last_idle(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    current: Option<&str>,
) -> bool {
    let recorded: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'worktree_head_sha' FROM events \
         WHERE thread_id = $1 AND event_type = ANY($2) \
           AND COALESCE(payload->>'worktree_head_sha', '') <> '' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .bind(ThreadEvent::CODING_AGENT_IDLED_EVENT_TYPES)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        log_legacy!("[Changes] last idle head for {}: {}", thread_id, e);
        None
    })
    .flatten();
    match (recorded, current) {
        (Some(recorded), Some(current)) => recorded != current,
        _ => true,
    }
}

pub async fn withhold_handed_off_work(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    thread_id: Uuid,
    repo_root: &Path,
    branch_name: &str,
) -> Result<bool, BoxError> {
    let open = bus
        .changes_projection()
        .get_open_by_branch(branch_name)
        .await
        .map_err(|e| format!("get_open_by_branch({branch_name}): {e}"))?;
    let Some(open) = open.filter(|change| {
        change.thread_id == Some(thread_id)
            && canonical_repo_root(Path::new(&change.repo_root)) == canonical_repo_root(repo_root)
    }) else {
        return Ok(false);
    };
    let queued = queued_snapshot(pool, thread_id, open.id)
        .await
        .map_err(|e| format!("could not read the landing lane for this thread: {e}"))?;
    if queued.is_some() {
        return Ok(false);
    }
    if open.status() == ChangeStatus::SetAside
        && !branch_moved_since_last_idle(pool, thread_id, repo_root, branch_name).await
    {
        return Ok(false);
    }
    emit_change_withdrawn(bus, thread_id, open.id, None).await?;
    Ok(true)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApplyAllBatchSnapshot {
    pub change_ids: Vec<Uuid>,
    pub resolved_change_ids: Vec<Uuid>,
    pub applying_change_ids: Vec<Uuid>,
    pub resolving_change_ids: Vec<Uuid>,
}

pub enum ApplyAllOutcome {
    Started {
        batch_id: Uuid,
        batch_size: usize,
        armed: usize,
        first_branch: String,
        first_result: Result<ApplyResult, String>,
    },
    NothingToApply {
        total_pending: usize,
        not_ready: usize,
        already_applying: usize,
        armed: usize,
    },
}

#[derive(Debug, Clone)]
pub struct StandingApply {
    pub thread_id: Uuid,
    pub change_id: Option<Uuid>,
    pub batch_id: Option<Uuid>,
    pub actor: Option<MessageOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArmedChange {
    Ready(Uuid),
    Gone(&'static str),
    Unproposed,
}

#[derive(Debug, Clone)]
pub struct SettleFacts {
    pub status: String,
    pub is_coding_agent: bool,
    pub parked_on_question: bool,
    pub live_event_waits: bool,
    pub change_state: CodingAgentChangeState,
    pub armed_change: ArmedChange,
    pub turn_settle: TurnSettle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnSettle {
    Settled,
    InFlight,
    CutOff,
}

pub fn classify_turn_settle(terminal_is_newest: bool, session_live: bool) -> TurnSettle {
    match (terminal_is_newest, session_live) {
        (false, _) => TurnSettle::Settled,
        (true, true) => TurnSettle::InFlight,
        (true, false) => TurnSettle::CutOff,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleProbe {
    Settled,
    Pending,
    Busy,
}

pub const HARDEN_TURN_SETTLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

pub const SETTLE_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// INVARIANT: Hardening spans every turn, event wait, question card and review
/// it starts. The thread is busy until none of them runs, waits on the owner or
/// owes the parent a report. Other sub-threads never hold Apply (ADR 0249).
async fn hardening_busy(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    hardening_holds(pool, thread_id, true, true).await
}

/// Parked on the owner or an event wait. With no live turn, an owed review
/// report parks the thread too. A live turn that went silent is not parked.
pub async fn hardening_parked(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    turn_live: bool,
) -> Result<bool, sqlx::Error> {
    hardening_holds(pool, thread_id, false, !turn_live).await
}

async fn hardening_holds(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    count_turn: bool,
    count_owed: bool,
) -> Result<bool, sqlx::Error> {
    use crate::engine::thread_lifecycle::ThreadStatus;
    sqlx::query_scalar::<_, bool>(&format!(
        "SELECT EXISTS (SELECT 1 FROM thread_summaries t WHERE t.thread_id = $1 \
           AND (($2 AND {settling}) OR t.status = {asking} \
             OR (t.live_event_wait_count > 0 AND t.status <> {failed}) OR ($3 AND {owed})))",
        settling = &*crate::core::changes::SETTLING_THREAD_SQL,
        asking = ThreadStatus::WaitingForUserAnswer.sql_literal(),
        failed = ThreadStatus::Failed.sql_literal(),
        owed = crate::engine::event_bus::parent_callback::awaits_review_report_sql("t"),
    ))
    .bind(thread_id)
    .bind(count_turn)
    .bind(count_owed)
    .fetch_one(pool)
    .await
}

pub async fn read_hardening_settle(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    sessions: &AgentSessions,
) -> SettleProbe {
    match hardening_busy(pool, thread_id).await {
        Ok(true) => SettleProbe::Busy,
        Ok(false) => match read_turn_settle(pool, thread_id, sessions).await {
            Some(TurnSettle::Settled | TurnSettle::CutOff) => SettleProbe::Settled,
            Some(TurnSettle::InFlight) | None => SettleProbe::Pending,
        },
        Err(e) => {
            log_legacy!("[Hardening] activity read for {thread_id} failed: {e}");
            SettleProbe::Pending
        }
    }
}

/// INVARIANT: The limit counts only time the thread is neither busy nor settled.
pub async fn wait_until_settled<T, F, Fut>(
    mut probe: F,
    wakes: &mut tokio::sync::broadcast::Receiver<T>,
    is_wake: impl Fn(&T) -> bool,
    limit: std::time::Duration,
) -> bool
where
    T: Clone,
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = SettleProbe>,
{
    let mut deadline = tokio::time::Instant::now() + limit;
    loop {
        match probe().await {
            SettleProbe::Settled => return true,
            SettleProbe::Busy => deadline = tokio::time::Instant::now() + limit,
            SettleProbe::Pending => {}
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        let next_wake = async {
            loop {
                match wakes.recv().await {
                    Ok(event) if is_wake(&event) => return,
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => return,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        std::future::pending::<()>().await
                    }
                }
            }
        };
        let _ = tokio::time::timeout(left.min(SETTLE_RECHECK), next_wake).await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StandingVerdict {
    Wait,
    Fire(Uuid),
    Drop(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisarmScope {
    Sweep,
    All,
}

impl DisarmScope {
    pub fn predicate(self) -> &'static str {
        match self {
            DisarmScope::Sweep => "WHERE batch_id IS NOT NULL",
            DisarmScope::All => "",
        }
    }
}

pub fn withheld(reason: UnproposedReason) -> &'static str {
    match reason {
        UnproposedReason::PlanChanged => {
            "The plan changed after approval. Ask the agent to restore the approved text."
        }
        UnproposedReason::PlanMissing => "The work is not ready: it needs an implementation plan.",
        UnproposedReason::PlanUnreadable => {
            "Lucidos could not verify the implementation plan. Try again."
        }
        UnproposedReason::PlanAwaitingApproval => {
            "The work is not ready: its implementation plan awaits approval."
        }
        UnproposedReason::PlanOnlyCode => {
            "The plan was approved for later, but the branch also changes code."
        }
        UnproposedReason::OutsideBound => {
            "The work is not ready: it reaches past the files its security fix named."
        }
        UnproposedReason::HardeningMissing => {
            "The work is not ready: its latest commit has not been hardened."
        }
        UnproposedReason::TurnIncomplete => "The work is not ready: its turn did not finish.",
        UnproposedReason::AwaitingLanding => {
            "The work is not ready: the thread's change is still waiting in the landing lane."
        }
        UnproposedReason::IntegratedIntoParent => {
            "The work never becomes a change: the thread is integrated into its parent, whose \
             change carries it."
        }
        UnproposedReason::CarriedBySuccessor => {
            "The work never becomes a change here: the thread continued in a legacy successor \
             thread, whose change carries it."
        }
        UnproposedReason::HookRefused => {
            "The work is not ready: an event hook refused its proposal."
        }
    }
}

pub fn standing_verdict(facts: &SettleFacts) -> StandingVerdict {
    let hold = match facts.change_state {
        CodingAgentChangeState::Unproposed { reason } => reason,
        _ => None,
    };
    match (&facts.armed_change, hold) {
        (ArmedChange::Gone(reason), _) => StandingVerdict::Drop(reason),
        (
            _,
            Some(
                reason @ (UnproposedReason::IntegratedIntoParent
                | UnproposedReason::CarriedBySuccessor),
            ),
        ) => StandingVerdict::Drop(withheld(reason)),
        (ArmedChange::Unproposed, _) if !facts.is_coding_agent => {
            StandingVerdict::Drop(NOTHING_PROPOSED)
        }
        (ArmedChange::Ready(change_id), None)
            if facts.status == "idle"
                && !facts.parked_on_question
                && !facts.live_event_waits
                && facts.turn_settle == TurnSettle::Settled =>
        {
            StandingVerdict::Fire(*change_id)
        }
        _ => StandingVerdict::Wait,
    }
}

pub fn thread_to_resolve(event: &BusEvent) -> Option<Uuid> {
    match event {
        BusEvent::Thread {
            event: ThreadEvent::EventWaitDelivered { .. } | ThreadEvent::EventWaitExpired { .. },
            ..
        } => None,
        BusEvent::Thread { thread_id, .. } => Some(*thread_id),
        BusEvent::System(_) => None,
    }
}

const AGENT_TURN_CLOSER_SQL: &str = "(event_type = 'CodingAgentIdled' \
     OR (event_type IN ('ResponseGenerated', 'ResponseCanceled', 'ResponseFailed', 'ResponseAborted') \
         AND payload->>'channel' = 'claude_code'))";

pub async fn read_turn_settle(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    sessions: &AgentSessions,
) -> Option<TurnSettle> {
    let newest: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(&format!(
        "SELECT event_type FROM events \
          WHERE thread_id = $1 AND {AGENT_TURN_CLOSER_SQL} \
          ORDER BY sequence DESC LIMIT 1"
    ))
    .bind(thread_id)
    .fetch_optional(pool)
    .await;
    let terminal_is_newest = match newest {
        Ok(event_type) => event_type.is_some_and(|t| t != "CodingAgentIdled"),
        Err(e) => {
            log_legacy!(
                "[StandingApply] turn closer lookup for {} failed: {}",
                thread_id,
                e
            );
            return None;
        }
    };
    let session_live = terminal_is_newest
        && sessions
            .lock()
            .await
            .get(&thread_id)
            .is_some_and(|s| s.is_live());
    Some(classify_turn_settle(terminal_is_newest, session_live))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneWorktree {
    pub path: PathBuf,
    pub branch: String,
}

impl LaneWorktree {
    pub fn of(workspace: &Path, batch_id: Uuid) -> Self {
        let short: String = batch_id
            .as_simple()
            .to_string()
            .chars()
            .take(SHORT_BATCH_ID_LEN)
            .collect();
        Self {
            path: worktrees_dir(workspace).join(format!("lane-{short}")),
            branch: lane_branch(batch_id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneDuty {
    pub batch_id: Uuid,
    pub worktree: LaneWorktree,
    pub base_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneThreadEnd {
    Completed,
    Stopped,
    /// INVARIANT: Carries the agent's own error. The batch stays open and retries.
    ModelUnreachable(String),
    Failed(String),
}

impl LaneThreadEnd {
    /// INVARIANT: Only an unreachable model warrants an automatic retry.
    pub fn of_failure(
        error: &str,
        provider_error: Option<&crate::engine::thread_events::ProviderError>,
    ) -> Self {
        if crate::engine::model_reachability::model_is_unreachable(error, provider_error) {
            Self::ModelUnreachable(error.to_string())
        } else {
            Self::Stopped
        }
    }

    pub fn of_unstarted_turn(error: &str) -> Self {
        match Self::of_failure(error, None) {
            Self::Stopped => {
                Self::Failed(format!("The lane thread's turn could not start: {error}"))
            }
            end => end,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneRemoval {
    HeldByLander,
    Unavailable,
    InBatch,
    NotWaiting,
}

pub fn takes_landing_lane(
    kind: &ApplyKindContext,
    change_repo_root: &Path,
    lane_repo_root: &Path,
) -> bool {
    kind.is_lucidos_source()
        && canonical_repo_root(change_repo_root) == canonical_repo_root(lane_repo_root)
}

pub async fn queued_changes(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Vec<LaneMember>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT c.id, q.snapshot_sha FROM ( \
             SELECT DISTINCT ON (payload->>'change_id') \
                    payload->>'change_id' AS change_id, event_type, \
                    payload->>'snapshot_sha' AS snapshot_sha \
             FROM events \
             WHERE thread_id = $1 AND event_type IN ('ChangeQueued', 'ChangeUnqueued') \
             ORDER BY payload->>'change_id', sequence DESC \
         ) q \
         JOIN changes c ON c.id::text = q.change_id AND c.status = 'pending' \
         WHERE q.event_type = 'ChangeQueued'",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(change_id, snapshot_sha)| LaneMember {
            change_id,
            snapshot_sha,
            remote: None,
        })
        .collect())
}

pub async fn handoff_started(pool: &sqlx::PgPool, id: Uuid) -> Result<bool, sqlx::Error> {
    let latest: Option<String> = sqlx::query_scalar(
        "SELECT event_type FROM events
         WHERE event_type IN ('ChangeHandoffStarted', 'ChangeUnqueued', 'ChangeApplied')
           AND payload->>'change_id' = $1
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await?;
    Ok(latest.as_deref() == Some("ChangeHandoffStarted"))
}

/// INVARIANT: Whether any of `change_ids` still waits for another host to land it.
/// The landing setting does not decide this: a hand-off outlives a switch to Here.
pub async fn any_handed_off(pool: &sqlx::PgPool, change_ids: &[Uuid]) -> Result<bool, sqlx::Error> {
    for id in change_ids {
        if handoff_started(pool, *id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub async fn queued_snapshot(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    change_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    Ok(queued_changes(pool, thread_id)
        .await?
        .into_iter()
        .find(|m| m.change_id == change_id)
        .map(|m| m.snapshot_sha))
}

pub fn unanswered_run_end(outcome: Result<(), &str>, shutting_down: bool) -> Option<LaneThreadEnd> {
    if shutting_down {
        return None;
    }
    match outcome {
        Ok(()) => Some(LaneThreadEnd::Stopped),
        Err(e) if e == crate::engine::continuation_reason::STALE_RESUME_ERROR => None,
        Err(e) => Some(LaneThreadEnd::of_failure(e, None)),
    }
}

pub async fn lane_batch_of_stale_session(
    pool: &sqlx::PgPool,
    workspace: &Path,
    thread_id: Uuid,
    session_branch: Option<&str>,
    discard: bool,
) -> Result<Option<Uuid>, sqlx::Error> {
    let Some((batch, _base_sha, ended)) = lane_batch_of_thread(pool, thread_id).await? else {
        return Ok(None);
    };
    let Ok(batch_id) = Uuid::parse_str(&batch) else {
        return Ok(None);
    };
    if !ended {
        return Ok(Some(batch_id));
    }
    let worktree = LaneWorktree::of(workspace, batch_id);
    Ok((!discard || session_branch == Some(worktree.branch.as_str())).then_some(batch_id))
}

pub async fn repair_build_class(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<lucidos_build_slot::SlotClass, sqlx::Error> {
    let automatic: bool = sqlx::query_scalar(
        "WITH RECURSIVE lineage AS (
            SELECT requested.thread_id, stored.parent_thread_id, stored.successor_of, 0 AS depth
            FROM (VALUES ($1::uuid)) AS requested(thread_id)
            LEFT JOIN thread_summaries stored USING (thread_id)
            UNION ALL
            SELECT t.thread_id, t.parent_thread_id, t.successor_of, l.depth + 1
            FROM thread_summaries t JOIN lineage l
            ON t.thread_id = l.parent_thread_id OR t.thread_id = l.successor_of
            WHERE l.depth < 16
        )
        SELECT COALESCE((SELECT started_by = 'auto' FROM (
            SELECT e.sequence, e.payload->'data'->>'started_by' AS started_by
            FROM events e JOIN lineage l ON e.payload->'data'->>'fix_thread_id' = l.thread_id::text
            WHERE e.event_type = 'MainCheckRepairStarted'
            UNION ALL
            SELECT e.sequence, e.payload->>'started_by' AS started_by
            FROM events e JOIN lineage l ON e.payload->>'fix_thread_id' = l.thread_id::text
            WHERE e.event_type = 'FactoryMainCheckRepairStarted'
        ) repairs ORDER BY sequence DESC LIMIT 1), FALSE)",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await?;
    Ok(if automatic {
        lucidos_build_slot::SlotClass::Background
    } else {
        lucidos_build_slot::SlotClass::Ordinary
    })
}

/// Service port implemented by `lucidos-landing` and registered at root boot.
#[async_trait]
pub trait LandingPort: Send + Sync {
    async fn broadcast_changes_updated(&self);
    async fn emit_merge_resolution_cleared(&self, thread_id: Uuid, change_id: Uuid, log_tag: &str);
    async fn emit_apply_failed_unhardened(
        &self,
        thread_id: Uuid,
        change_id: &str,
        actor: Option<MessageOrigin>,
        log_tag: &str,
        batch_id: Option<Uuid>,
    );
    async fn emit_change_hardened(&self, thread_id: Uuid, change_id: Uuid, log_tag: &str);
    #[allow(clippy::too_many_arguments)]
    async fn emit_change_applied(
        &self,
        claim: &ApplyClaim,
        thread_id: Uuid,
        requires_restart: bool,
        client_update: bool,
        commits: Vec<String>,
        thread_title: Option<String>,
        actor: Option<MessageOrigin>,
        merge: Option<AppliedMerge>,
    ) -> Result<BuildRequest, String>;
    async fn emit_entity_events_for_change_apply(
        &self,
        repo_root: &std::path::Path,
        files: &[String],
        pre_merge_sha: Option<&str>,
        post_merge_sha: Option<&str>,
        actor: Option<MessageOrigin>,
        writer_thread_id: Option<Uuid>,
    );
    async fn emit_apply_failed(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        error: &str,
        actor: Option<MessageOrigin>,
        batch_id: Option<Uuid>,
    );
    #[allow(clippy::too_many_arguments)]
    async fn start_merge_and_get_prompt(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        files: Vec<String>,
        target_branch: &str,
        body_intro: Option<&str>,
        description: Option<&str>,
        batch_id: Option<Uuid>,
    ) -> String;
    async fn apply_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<ApplyResult, BoxError>;
    async fn apply_change_for_batch(
        &self,
        batch_id: Uuid,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<ApplyResult, BoxError>;
    async fn queue_in_landing_lane(
        &self,
        change: Change,
        claim: ApplyClaim,
        actor: Option<MessageOrigin>,
        snapshot_sha: String,
    ) -> Result<ApplyResult, BoxError>;
    async fn retry_queued_in_landing_lane(
        &self,
        change: Change,
        claim: ApplyClaim,
        actor: Option<MessageOrigin>,
        snapshot_sha: String,
    ) -> Result<ApplyResult, BoxError>;
    async fn bounded_fix_refusal_for_resolution(
        &self,
        repo_root: &Path,
        worktree_path: &Path,
        branch_name: &str,
        log_label: &str,
    ) -> Option<String>;
    async fn bounded_plan_candidate(
        &self,
        repo_root: &Path,
        branch_name: &str,
        file_bound: Option<&[String]>,
        dirty: Result<Vec<String>, String>,
    ) -> (Option<Vec<String>>, Option<String>);
    async fn landing_files(&self, repo_root: &Path, branch_name: &str) -> Option<Vec<String>>;
    async fn plan_floor(
        &self,
        kind: &ApplyKindContext,
        repo_root: &Path,
        branch_name: &str,
    ) -> (PlanFloor, PlanMarkerSnapshot);
    async fn observe_apply_plan(
        &self,
        thread_id: Uuid,
        kind: CodingAgentKind,
        marker: &PlanMarkerSnapshot,
        landing: Option<&[String]>,
        refused: bool,
    );
    async fn is_external_repo_thread(&self, thread_id: Uuid) -> Result<bool, sqlx::Error>;
    async fn discard_open_changes_for_thread(&self, thread_id: Uuid, actor: Option<MessageOrigin>);
    async fn discard_orphaned_pending_siblings(
        &self,
        thread_id: Uuid,
        applied_change_id: Uuid,
        actor: Option<MessageOrigin>,
    );
    async fn discard_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError>;
    async fn revert_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<String, BoxError>;
    async fn set_aside_change(
        &self,
        change_id: Uuid,
        hold_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError>;
    async fn bring_back_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError>;
    async fn propose_turn_work(
        &self,
        input: ProposeChangeInput<'_>,
        finished: bool,
        reentry: HoldReentry,
    ) -> Result<ProposeOutcome, BoxError>;
    async fn propose_change(
        &self,
        input: ProposeChangeInput<'_>,
        reentry: HoldReentry,
    ) -> Result<ProposeOutcome, BoxError>;
    async fn branch_has_open_change(&self, branch_name: &str) -> bool;
    async fn reconcile_emptied_pending_change(
        &self,
        thread_id: Uuid,
        repo_root: &Path,
        branch_name: &str,
    );
    async fn request_hardening_in_session(
        &self,
        thread_id: Uuid,
        msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<tokio::sync::oneshot::Receiver<crate::engine::InputAnswered>, BoxError>;
    async fn harden_held_work(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError>;
    async fn nudge_held_proposal_in_session(
        &self,
        thread_id: Uuid,
        hold: ProposalHold,
        msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<(), BoxError>;
    async fn apply_all_batch_snapshot(&self) -> Option<ApplyAllBatchSnapshot>;
    async fn run_apply_all(
        &self,
        actor: Option<MessageOrigin>,
        keep_going: bool,
    ) -> Result<ApplyAllOutcome, sqlx::Error>;
    async fn cancel_apply_all_batches(&self, actor: Option<MessageOrigin>) -> usize;
    fn armed_standing_apply_threads(&self) -> Vec<Uuid>;
    async fn arm_standing_apply(&self, arm: StandingApply) -> Result<(), BoxError>;
    async fn drop_standing_apply(
        &self,
        thread_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, sqlx::Error>;
    async fn drop_standing_applies(
        &self,
        scope: DisarmScope,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<usize, sqlx::Error>;
    fn landing_lane_snapshot(&self) -> LaneSnapshot;
    fn report_lane_run_started(&self, batch_id: Uuid, thread_id: Uuid);
    fn report_lane_thread_end(&self, batch_id: Uuid, thread_id: Uuid, end: LaneThreadEnd);
    async fn cancel_lane_batch(
        &self,
        batch_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;
    async fn remove_from_landing_lane(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<Result<(), LaneRemoval>, String>;
    fn notify_origin_answered(&self);
    async fn lane_duty_for_run(
        &self,
        repo_root: &Path,
        thread_id: Uuid,
        request_event_id: Uuid,
    ) -> Result<Option<LaneDuty>, BoxError>;
    async fn ensure_lane_worktree(&self, duty: &LaneDuty, repo_root: &Path) -> Result<(), String>;
    async fn landing_setting(
        &self,
    ) -> Result<crate::engine::thread_events::landing_lane::LandingSetting, String>;
    async fn landing_order(&self) -> LandingOrder;
    /// Settle the source store of this engine's own checkout.
    async fn settle_source_main(&self);
    fn origin_guide(
        &self,
        main: &str,
        address: &str,
    ) -> Option<lucidos_core::engine::boot_types::OriginGuide>;
    async fn save_origin_access(
        &self,
        address: &str,
        value: &str,
        actor: MessageOrigin,
    ) -> Result<bool, String>;
    /// Trust `commit` as `main` of that checkout. Only the owner may ask.
    async fn confirm_source_main(&self, commit: &str) -> Result<(), String>;
    fn landing_setting_gate(&self) -> Arc<tokio::sync::Mutex<()>>;
    async fn apply_estimates(
        &self,
    ) -> sqlx::Result<crate::engine::thread_events::apply::ApplyEstimates>;
    async fn reviewed_heads(
        &self,
        repo_root: &Path,
        branch_name: &str,
    ) -> Result<Vec<String>, sqlx::Error>;
    async fn review_coverage(
        &self,
        repo_root: &Path,
        branch_name: &str,
        head: &str,
        cycle: Option<&str>,
        fast_fork: Option<&str>,
    ) -> ReviewCoverage;
    async fn send_approved_plan_reentry(
        &self,
        thread_id: Uuid,
        msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<(), BoxError>;
}

const LANDING_UNREGISTERED: &str = "landing service is not registered";

impl LucidosEngine {
    pub fn register_landing_service(&self, service: Arc<dyn LandingPort>) {
        if self.landing_service.set(service).is_err() {
            log_legacy!("[Engine] register_landing_service called twice: keeping the first");
        }
    }

    pub fn landing_service(&self) -> Option<&Arc<dyn LandingPort>> {
        self.landing_service.get()
    }

    pub async fn lock_landing_setting_gate(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        match self.landing_service() {
            Some(s) => Some(s.landing_setting_gate().lock_owned().await),
            None => None,
        }
    }

    pub async fn live_session_info(&self, thread_id: Uuid) -> Option<LiveSessionInfo> {
        let guard = self.agent_sessions.lock().await;
        guard.get(&thread_id).and_then(|s| {
            if !s.is_live() {
                return None;
            }
            Some(LiveSessionInfo {
                worktree_path: s.worktree_path.clone()?,
                msg_tx: s.msg_tx.clone(),
                last_event_at: s.last_event_at.clone(),
            })
        })
    }

    pub async fn maybe_emit_app_ui_refresh(
        &self,
        ctx: &ApplyKindContext,
        files: &[String],
        actor: Option<&MessageOrigin>,
    ) {
        if !ctx.is_app() {
            return;
        }
        let Some(app_id) = ctx.app_id.as_ref() else {
            return;
        };
        if !any_iframe_bundled_file_changed(files, app_id) {
            return;
        }
        self.event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::AppUiRefreshRequested {
                    app_id: app_id.clone(),
                    actor: actor.cloned(),
                }),
                "[Changes] AppUiRefreshRequested",
            )
            .await;
    }

    pub async fn merge_ownership_for_change(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
    ) -> MergeOwnership {
        let resolver_present = self.live_resolver_change(thread_id).await == Some(change_id);
        if !resolver_present {
            return MergeOwnership::CallerMayMerge;
        }
        decide_merge_ownership(
            self.conflict_pairing_open_or_unknown(thread_id, change_id)
                .await,
            true,
        )
    }

    pub async fn merge_ownership_for_thread(&self, thread_id: Uuid) -> MergeOwnership {
        let Some(change_id) = self.live_resolver_change(thread_id).await else {
            return MergeOwnership::CallerMayMerge;
        };
        decide_merge_ownership(
            self.conflict_pairing_open_or_unknown(thread_id, change_id)
                .await,
            true,
        )
    }

    pub async fn conflict_pairing_open_or_unknown(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
    ) -> Option<bool> {
        match self
            .changes()
            .conflict_pairing_open(thread_id, change_id)
            .await
        {
            Ok(open) => Some(open),
            Err(e) => {
                log_legacy!(
                    "[Changes] conflict_pairing_open({}, {}) failed: {}. Treating the resolution as in flight",
                    thread_id,
                    change_id,
                    e
                );
                None
            }
        }
    }

    async fn live_resolver_change(&self, thread_id: Uuid) -> Option<Uuid> {
        let guard = self.agent_sessions.lock().await;
        guard
            .get(&thread_id)
            .filter(|s| s.is_live())
            .and_then(|s| s.conflict)
            .and_then(crate::engine::types::ConflictBinding::change_id)
    }

    pub async fn bind_session_to_conflict_resolution(&self, thread_id: Uuid, change_id: Uuid) {
        bind_in_place_conflict_resolution(
            &mut *self.agent_sessions.lock().await,
            thread_id,
            change_id,
        );
    }

    pub async fn broadcast_changes_updated(&self) {
        if let Some(s) = self.landing_service() {
            s.broadcast_changes_updated().await;
        }
    }

    pub async fn emit_merge_resolution_cleared(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        log_tag: &str,
    ) {
        if let Some(s) = self.landing_service() {
            s.emit_merge_resolution_cleared(thread_id, change_id, log_tag)
                .await;
        }
    }

    pub async fn emit_apply_failed_unhardened(
        &self,
        thread_id: Uuid,
        change_id: &str,
        actor: Option<MessageOrigin>,
        log_tag: &str,
        batch_id: Option<Uuid>,
    ) {
        if let Some(s) = self.landing_service() {
            s.emit_apply_failed_unhardened(thread_id, change_id, actor, log_tag, batch_id)
                .await;
        }
    }

    pub async fn emit_change_hardened(&self, thread_id: Uuid, change_id: Uuid, log_tag: &str) {
        if let Some(s) = self.landing_service() {
            s.emit_change_hardened(thread_id, change_id, log_tag).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn emit_change_applied(
        &self,
        claim: &ApplyClaim,
        thread_id: Uuid,
        requires_restart: bool,
        client_update: bool,
        commits: Vec<String>,
        thread_title: Option<String>,
        actor: Option<MessageOrigin>,
        merge: Option<AppliedMerge>,
    ) -> Result<BuildRequest, String> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.emit_change_applied(
            claim,
            thread_id,
            requires_restart,
            client_update,
            commits,
            thread_title,
            actor,
            merge,
        )
        .await
    }

    pub async fn emit_entity_events_for_change_apply(
        &self,
        repo_root: &std::path::Path,
        files: &[String],
        pre_merge_sha: Option<&str>,
        post_merge_sha: Option<&str>,
        actor: Option<MessageOrigin>,
        writer_thread_id: Option<Uuid>,
    ) {
        if let Some(s) = self.landing_service() {
            s.emit_entity_events_for_change_apply(
                repo_root,
                files,
                pre_merge_sha,
                post_merge_sha,
                actor,
                writer_thread_id,
            )
            .await;
        }
    }

    pub async fn emit_apply_failed(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        error: &str,
        actor: Option<MessageOrigin>,
        batch_id: Option<Uuid>,
    ) {
        if let Some(s) = self.landing_service() {
            s.emit_apply_failed(thread_id, change_id, error, actor, batch_id)
                .await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start_merge_and_get_prompt(
        &self,
        thread_id: Uuid,
        change_id: Uuid,
        files: Vec<String>,
        target_branch: &str,
        body_intro: Option<&str>,
        description: Option<&str>,
        batch_id: Option<Uuid>,
    ) -> String {
        let Some(s) = self.landing_service() else {
            return String::new();
        };
        s.start_merge_and_get_prompt(
            thread_id,
            change_id,
            files,
            target_branch,
            body_intro,
            description,
            batch_id,
        )
        .await
    }

    pub async fn apply_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<ApplyResult, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.apply_change(change_id, actor).await
    }

    pub async fn apply_change_for_batch(
        &self,
        batch_id: Uuid,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<ApplyResult, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.apply_change_for_batch(batch_id, change_id, actor).await
    }

    pub async fn queue_in_landing_lane(
        &self,
        change: Change,
        claim: ApplyClaim,
        actor: Option<MessageOrigin>,
        snapshot_sha: String,
    ) -> Result<ApplyResult, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.queue_in_landing_lane(change, claim, actor, snapshot_sha)
            .await
    }

    pub async fn retry_queued_in_landing_lane(
        &self,
        change: Change,
        claim: ApplyClaim,
        actor: Option<MessageOrigin>,
        snapshot_sha: String,
    ) -> Result<ApplyResult, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.retry_queued_in_landing_lane(change, claim, actor, snapshot_sha)
            .await
    }

    pub async fn bounded_fix_refusal_for_resolution(
        &self,
        repo_root: &Path,
        worktree_path: &Path,
        branch_name: &str,
        log_label: &str,
    ) -> Option<String> {
        let s = self.landing_service()?;
        s.bounded_fix_refusal_for_resolution(repo_root, worktree_path, branch_name, log_label)
            .await
    }

    pub async fn bounded_plan_candidate(
        &self,
        repo_root: &Path,
        branch_name: &str,
        file_bound: Option<&[String]>,
        dirty: Result<Vec<String>, String>,
    ) -> (Option<Vec<String>>, Option<String>) {
        match self.landing_service() {
            Some(s) => {
                s.bounded_plan_candidate(repo_root, branch_name, file_bound, dirty)
                    .await
            }
            None => (None, Some(LANDING_UNREGISTERED.into())),
        }
    }

    pub async fn landing_files(&self, repo_root: &Path, branch_name: &str) -> Option<Vec<String>> {
        let s = self.landing_service()?;
        s.landing_files(repo_root, branch_name).await
    }

    pub async fn plan_floor(
        &self,
        kind: &ApplyKindContext,
        repo_root: &Path,
        branch_name: &str,
    ) -> (PlanFloor, PlanMarkerSnapshot) {
        match self.landing_service() {
            Some(s) => s.plan_floor(kind, repo_root, branch_name).await,
            None => (
                PlanFloor::Held(PlanHold::Unreadable),
                PlanMarkerSnapshot {
                    state: PlanMarkerState::Unreadable,
                    file_bound: None,
                    verified_plan_path: None,
                },
            ),
        }
    }

    pub async fn observe_apply_plan(
        &self,
        thread_id: Uuid,
        kind: CodingAgentKind,
        marker: &PlanMarkerSnapshot,
        landing: Option<&[String]>,
        refused: bool,
    ) {
        if let Some(s) = self.landing_service() {
            s.observe_apply_plan(thread_id, kind, marker, landing, refused)
                .await;
        }
    }

    pub async fn is_external_repo_thread(&self, thread_id: Uuid) -> Result<bool, sqlx::Error> {
        match self.landing_service() {
            Some(s) => s.is_external_repo_thread(thread_id).await,
            None => thread_is_external_repo(&self.pool, thread_id).await,
        }
    }

    pub async fn discard_open_changes_for_thread(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        if let Some(s) = self.landing_service() {
            s.discard_open_changes_for_thread(thread_id, actor).await;
        }
    }

    pub async fn discard_orphaned_pending_siblings(
        &self,
        thread_id: Uuid,
        applied_change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        if let Some(s) = self.landing_service() {
            s.discard_orphaned_pending_siblings(thread_id, applied_change_id, actor)
                .await;
        }
    }

    pub async fn discard_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.discard_change(change_id, actor).await
    }

    pub async fn revert_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<String, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.revert_change(change_id, actor).await
    }

    pub async fn set_aside_change(
        &self,
        change_id: Uuid,
        hold_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.set_aside_change(change_id, hold_id, actor).await
    }

    pub async fn bring_back_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.bring_back_change(change_id, actor).await
    }

    pub async fn propose_turn_work(
        &self,
        input: ProposeChangeInput<'_>,
        finished: bool,
        reentry: HoldReentry,
    ) -> Result<ProposeOutcome, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.propose_turn_work(input, finished, reentry).await
    }

    pub async fn propose_change(
        &self,
        input: ProposeChangeInput<'_>,
        reentry: HoldReentry,
    ) -> Result<ProposeOutcome, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.propose_change(input, reentry).await
    }

    pub async fn branch_has_open_change(&self, branch_name: &str) -> bool {
        match self.landing_service() {
            Some(s) => s.branch_has_open_change(branch_name).await,
            None => false,
        }
    }

    pub async fn reconcile_emptied_pending_change(
        &self,
        thread_id: Uuid,
        repo_root: &Path,
        branch_name: &str,
    ) {
        if let Some(s) = self.landing_service() {
            s.reconcile_emptied_pending_change(thread_id, repo_root, branch_name)
                .await;
        }
    }

    pub async fn request_hardening_in_session(
        &self,
        thread_id: Uuid,
        msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<tokio::sync::oneshot::Receiver<crate::engine::InputAnswered>, BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.request_hardening_in_session(thread_id, msg_tx).await
    }

    pub async fn harden_held_work(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.harden_held_work(thread_id, actor).await
    }

    pub async fn nudge_held_proposal_in_session(
        &self,
        thread_id: Uuid,
        hold: ProposalHold,
        msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<(), BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.nudge_held_proposal_in_session(thread_id, hold, msg_tx)
            .await
    }

    pub async fn apply_all_batch_snapshot(&self) -> Option<ApplyAllBatchSnapshot> {
        self.landing_service()?.apply_all_batch_snapshot().await
    }

    pub async fn run_apply_all(
        &self,
        actor: Option<MessageOrigin>,
        keep_going: bool,
    ) -> Result<ApplyAllOutcome, sqlx::Error> {
        let Some(s) = self.landing_service() else {
            return Err(sqlx::Error::Protocol(LANDING_UNREGISTERED.into()));
        };
        s.run_apply_all(actor, keep_going).await
    }

    pub async fn cancel_apply_all_batches(&self, actor: Option<MessageOrigin>) -> usize {
        match self.landing_service() {
            Some(s) => s.cancel_apply_all_batches(actor).await,
            None => 0,
        }
    }

    pub fn armed_standing_apply_threads(&self) -> Vec<Uuid> {
        match self.landing_service() {
            Some(s) => s.armed_standing_apply_threads(),
            None => Vec::new(),
        }
    }

    pub async fn arm_standing_apply(&self, arm: StandingApply) -> Result<(), BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.arm_standing_apply(arm).await
    }

    pub async fn drop_standing_apply(
        &self,
        thread_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, sqlx::Error> {
        let Some(s) = self.landing_service() else {
            return Err(sqlx::Error::Protocol(LANDING_UNREGISTERED.into()));
        };
        s.drop_standing_apply(thread_id, reason, actor).await
    }

    pub async fn drop_standing_applies(
        &self,
        scope: DisarmScope,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<usize, sqlx::Error> {
        let Some(s) = self.landing_service() else {
            return Err(sqlx::Error::Protocol(LANDING_UNREGISTERED.into()));
        };
        s.drop_standing_applies(scope, reason, actor).await
    }

    pub fn landing_lane_snapshot(&self) -> LaneSnapshot {
        match self.landing_service() {
            Some(s) => s.landing_lane_snapshot(),
            None => LaneSnapshot::default(),
        }
    }

    /// INVARIANT: The run itself calls this before it can end, on the channel its end
    /// takes. So the lane driver never reads the two out of order.
    pub fn report_lane_run_started(&self, batch_id: Uuid, thread_id: Uuid) {
        if let Some(s) = self.landing_service() {
            s.report_lane_run_started(batch_id, thread_id);
        }
    }

    pub fn report_lane_thread_end(&self, batch_id: Uuid, thread_id: Uuid, end: LaneThreadEnd) {
        if let Some(s) = self.landing_service() {
            s.report_lane_thread_end(batch_id, thread_id, end);
        }
    }

    pub async fn cancel_lane_batch(
        &self,
        batch_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.cancel_lane_batch(batch_id, actor).await
    }

    pub async fn remove_from_landing_lane(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<Result<(), LaneRemoval>, String> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.remove_from_landing_lane(change_id, actor).await
    }

    pub fn notify_origin_answered(&self) {
        if let Some(s) = self.landing_service() {
            s.notify_origin_answered();
        }
    }

    pub async fn lane_duty_for_run(
        &self,
        repo_root: &Path,
        thread_id: Uuid,
        request_event_id: Uuid,
    ) -> Result<Option<LaneDuty>, BoxError> {
        let Some(s) = self.landing_service() else {
            return Ok(None);
        };
        s.lane_duty_for_run(repo_root, thread_id, request_event_id)
            .await
    }

    pub async fn ensure_lane_worktree(
        &self,
        duty: &LaneDuty,
        repo_root: &Path,
    ) -> Result<(), String> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.ensure_lane_worktree(duty, repo_root).await
    }

    pub async fn landing_setting(
        &self,
    ) -> Result<crate::engine::thread_events::landing_lane::LandingSetting, String> {
        match self.landing_service() {
            Some(s) => s.landing_setting().await,
            None => {
                let stored = crate::core::prefs::LANDING_SETTING
                    .try_read(self.pool())
                    .await
                    .map_err(|error| format!("Could not read the landing setting: {error}"));
                crate::engine::thread_events::landing_lane::LandingSetting::effective(
                    self.machine_made_workspace,
                    stored,
                )
            }
        }
    }

    pub async fn settle_source_main(&self) {
        if let Some(s) = self.landing_service() {
            s.settle_source_main().await;
        }
    }

    pub async fn confirm_source_main(&self, commit: &str) -> Result<(), String> {
        match self.landing_service() {
            Some(s) => s.confirm_source_main(commit).await,
            None => Err("LandingPort is not registered".into()),
        }
    }

    pub async fn landing_order(&self) -> LandingOrder {
        match self.landing_service() {
            Some(s) => s.landing_order().await,
            None => LandingOrder::LocalFirst,
        }
    }

    pub async fn apply_estimates(
        &self,
    ) -> sqlx::Result<crate::engine::thread_events::apply::ApplyEstimates> {
        match self.landing_service() {
            Some(s) => s.apply_estimates().await,
            None => Ok(crate::engine::thread_events::apply::ApplyEstimates::default()),
        }
    }

    pub async fn reviewed_heads(
        &self,
        repo_root: &Path,
        branch_name: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        match self.landing_service() {
            Some(s) => s.reviewed_heads(repo_root, branch_name).await,
            None => Ok(Vec::new()),
        }
    }

    pub async fn review_coverage(
        &self,
        repo_root: &Path,
        branch_name: &str,
        head: &str,
        cycle: Option<&str>,
        fast_fork: Option<&str>,
    ) -> ReviewCoverage {
        match self.landing_service() {
            Some(s) => {
                s.review_coverage(repo_root, branch_name, head, cycle, fast_fork)
                    .await
            }
            None => ReviewCoverage::unknown(head, "Landing is not running"),
        }
    }

    pub async fn send_approved_plan_reentry(
        &self,
        thread_id: Uuid,
        msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    ) -> Result<(), BoxError> {
        let Some(s) = self.landing_service() else {
            return Err(LANDING_UNREGISTERED.into());
        };
        s.send_approved_plan_reentry(thread_id, msg_tx).await
    }

    pub async fn claim_pending_change(
        &self,
        change_id: Uuid,
    ) -> Result<Option<ApplyClaim>, BoxError> {
        let Some(claim) = self.apply_claims.try_claim(change_id) else {
            return Ok(None);
        };
        Ok(self
            .changes()
            .get_by_id(change_id)
            .await?
            .filter(|change| change.is_pending())
            .map(|_| claim))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
    use crate::engine::thread_events::{main_check::MainRepairStartedBy, ActorMode};
    use crate::test_support::{setup_test_db, start_cc_session, teardown_test_db};
    use lucidos_build_slot::SlotClass;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn probe(settled: bool) -> SettleProbe {
        if settled {
            SettleProbe::Settled
        } else {
            SettleProbe::Pending
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_thread_holds_the_settle_wait_past_its_limit() {
        let (_tx, mut wakes) = tokio::sync::broadcast::channel::<u32>(8);
        let limit = Duration::from_secs(60);
        let started = tokio::time::Instant::now();
        let review = limit * 10;
        let settled = wait_until_settled(
            || async move {
                match started.elapsed() {
                    e if e < review => SettleProbe::Busy,
                    e if e < review + limit / 2 => SettleProbe::Pending,
                    _ => SettleProbe::Settled,
                }
            },
            &mut wakes,
            |_| false,
            limit,
        )
        .await;
        assert!(settled, "a long review is not an unsettled thread");
        let (_tx, mut wakes) = tokio::sync::broadcast::channel::<u32>(8);
        let started = tokio::time::Instant::now();
        let settled = wait_until_settled(
            || async move {
                if started.elapsed() < review {
                    SettleProbe::Busy
                } else {
                    SettleProbe::Pending
                }
            },
            &mut wakes,
            |_| false,
            limit,
        )
        .await;
        assert!(!settled);
        assert!(started.elapsed() >= review + limit - SETTLE_RECHECK);
        assert!(started.elapsed() < review + limit + SETTLE_RECHECK);
    }

    #[tokio::test]
    async fn hardening_stays_busy_until_no_child_owes_a_report() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let sessions = AgentSessions::default();
        let parent = Uuid::new_v4();
        start_cc_session(&bus, parent, "claude-code/harden-settle", None).await;
        sqlx::query("UPDATE thread_summaries SET status = 'running' WHERE thread_id = $1")
            .bind(parent)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Busy
        );
        sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
            .bind(parent)
            .execute(&pool)
            .await
            .unwrap();
        let queue = |id: Uuid, request: Value| {
            sqlx::query(
                "INSERT INTO thread_queue (id, kind, request) VALUES ($1, 'coding-agent', $2)",
            )
            .bind(id)
            .bind(request)
            .execute(&pool)
        };
        let waking = json!({"parent_thread_id": parent, "wake_mode": "wake-when-all-done"});
        queue(Uuid::new_v4(), waking.clone()).await.unwrap();
        let child = Uuid::new_v4();
        start_cc_session(&bus, child, "claude-code/harden-settle-helper", None).await;
        sqlx::query(
            "UPDATE thread_summaries SET parent_thread_id = $1, awaited_by_parent = TRUE \
             WHERE thread_id = $2",
        )
        .bind(parent)
        .bind(child)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Settled,
            "a sub-thread outside the review never holds Apply (ADR 0249)"
        );
        let reviewer = Uuid::new_v4();
        let mut review = waking;
        review["review"] = json!({"base_sha": "a".repeat(40)});
        queue(reviewer, review).await.unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Busy,
            "a parent idle on its queued review has not finished hardening"
        );
        sqlx::query("DELETE FROM thread_queue WHERE id = $1")
            .bind(reviewer)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE thread_summaries SET coding_agent_review = TRUE, \
               review_base_sha = $2, review_head_sha = $2 WHERE thread_id = $1",
        )
        .bind(child)
        .bind("a".repeat(40))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Busy,
            "a parent idle on its running review has not finished hardening"
        );
        sqlx::query("UPDATE thread_summaries SET awaited_by_parent = FALSE WHERE thread_id = $1")
            .bind(child)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Settled,
            "a detached reviewer leaves nothing to wait for"
        );
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_filed_review_report_keeps_hardening_busy_until_a_turn_reads_it() {
        use crate::engine::thread_events::{ChildCompletionStatus, EventMeta, ThreadEvent};
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let sessions = AgentSessions::default();
        let parent = Uuid::new_v4();
        let reviewer = Uuid::new_v4();
        start_cc_session(&bus, parent, "claude-code/harden-filed", None).await;
        start_cc_session(&bus, reviewer, "claude-code/harden-filed-review", None).await;
        sqlx::query(
            "UPDATE thread_summaries SET parent_thread_id = $1, coding_agent_review = TRUE, \
               review_base_sha = $3, review_head_sha = $3 WHERE thread_id = $2",
        )
        .bind(parent)
        .bind(reviewer)
        .bind("a".repeat(40))
        .execute(&pool)
        .await
        .unwrap();
        let idle = || {
            sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
                .bind(parent)
                .execute(&pool)
        };
        let working_siblings = |count: i32| {
            sqlx::query(
                "UPDATE thread_summaries SET awaited_children_count = $2 WHERE thread_id = $1",
            )
            .bind(parent)
            .bind(count)
            .execute(&pool)
        };
        let emit = |event: ThreadEvent| {
            bus.emit(BusEvent::Thread {
                thread_id: parent,
                event,
                meta: EventMeta::NONE,
            })
        };
        emit(ThreadEvent::ChildReportFiled {
            never_started: false,
            child_thread_id: reviewer,
            child_thread_title: Some("Harden review".into()),
            status: ChildCompletionStatus::Success,
            summary: "One blocking finding.".into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        })
        .await
        .unwrap();
        idle().await.unwrap();
        working_siblings(1).await.unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Busy,
            "a review filed behind a working sibling has not reached the parent yet"
        );
        working_siblings(0).await.unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Settled,
            "with no sibling left to wake the parent, a filed review holds nothing"
        );
        working_siblings(1).await.unwrap();
        emit(ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "the sibling's wake".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode: ActorMode::Agent,
            model: None,
            reasoning_effort: None,
            origin: None,
        })
        .await
        .unwrap();
        idle().await.unwrap();
        working_siblings(1).await.unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Settled,
            "the next turn carried the filed review"
        );
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_question_card_keeps_hardening_busy_until_the_owner_answers() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let sessions = AgentSessions::default();
        let parent = Uuid::new_v4();
        start_cc_session(&bus, parent, "claude-code/harden-card", None).await;
        sqlx::query(
            "UPDATE thread_summaries SET status = 'waiting_for_user_answer' WHERE thread_id = $1",
        )
        .bind(parent)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            read_hardening_settle(&pool, parent, &sessions).await,
            SettleProbe::Busy,
            "a budget or permission card on a review wake has not finished hardening"
        );
        teardown_test_db(&db).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_settle_wait_re_asks_on_its_threads_event() {
        let (tx, mut wakes) = tokio::sync::broadcast::channel::<u32>(8);
        let done = Arc::new(AtomicBool::new(false));
        let asked = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let flip = done.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            tx.send(9).unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            flip.store(true, Ordering::SeqCst);
            tx.send(7).unwrap();
            tokio::time::sleep(Duration::from_secs(3600)).await;
        });
        let started = tokio::time::Instant::now();
        let settled = wait_until_settled(
            || {
                let done = done.clone();
                let asked = asked.clone();
                async move {
                    asked.fetch_add(1, Ordering::SeqCst);
                    probe(done.load(Ordering::SeqCst))
                }
            },
            &mut wakes,
            |event| *event == 7,
            Duration::from_secs(600),
        )
        .await;
        assert!(settled);
        assert!(
            started.elapsed() < SETTLE_RECHECK,
            "the event on the thread wakes the wait, not the recheck tick"
        );
        assert_eq!(
            asked.load(Ordering::SeqCst),
            2,
            "another thread's event never re-asks"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_settle_wait_that_never_settles_gives_up_at_its_limit() {
        let (tx, mut wakes) = tokio::sync::broadcast::channel::<u32>(8);
        let limit = Duration::from_secs(60);
        let started = tokio::time::Instant::now();
        let settled = wait_until_settled(
            || async { SettleProbe::Pending },
            &mut wakes,
            |_| true,
            limit,
        )
        .await;
        drop(tx);
        assert!(!settled);
        assert!(started.elapsed() >= limit);
        assert!(started.elapsed() < limit + SETTLE_RECHECK);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_bus_still_re_asks_on_the_tick() {
        let (tx, mut wakes) = tokio::sync::broadcast::channel::<u32>(8);
        drop(tx);
        let asked = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let count = asked.clone();
        let settled = wait_until_settled(
            || {
                let count = count.clone();
                async move { probe(count.fetch_add(1, Ordering::SeqCst) >= 2) }
            },
            &mut wakes,
            |_| true,
            Duration::from_secs(60),
        )
        .await;
        assert!(settled);
        assert_eq!(asked.load(Ordering::SeqCst), 3, "one ask per tick, no spin");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lagged_bus_re_asks_at_once_instead_of_waiting_out_the_tick() {
        let (tx, mut wakes) = tokio::sync::broadcast::channel::<u32>(2);
        let done = Arc::new(AtomicBool::new(false));
        let flip = done.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flip.store(true, Ordering::SeqCst);
            for n in 0..5 {
                tx.send(n).unwrap();
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        });
        let started = tokio::time::Instant::now();
        let settled = wait_until_settled(
            || {
                let done = done.clone();
                async move { probe(done.load(Ordering::SeqCst)) }
            },
            &mut wakes,
            |_| false,
            Duration::from_secs(600),
        )
        .await;
        assert!(settled);
        assert!(
            started.elapsed() < SETTLE_RECHECK,
            "skipped events may hold the settle, so the wait re-asks without the tick"
        );
    }

    #[tokio::test]
    async fn repair_build_class_uses_durable_provenance_before_spawn_and_through_lineage() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        for factory in [false, true] {
            for (started_by, expected) in [
                (MainRepairStartedBy::Auto, SlotClass::Background),
                (MainRepairStartedBy::FixNow, SlotClass::Ordinary),
            ] {
                let root = Uuid::new_v4();
                let check_id = Uuid::new_v4();
                if factory {
                    let trigger_id = "test-trigger".to_string();
                    bus.emit_factory_main_check_event(
                        "FactoryMainCheckRepairStarted",
                        serde_json::json!({
                            "check_id": check_id,
                            "fix_thread_id": root,
                            "started_by": started_by,
                        }),
                        MessageOrigin::Api {
                            user_agent: None,
                            mode: ActorMode::Agent,
                            source_thread_id: None,
                            emitting_trigger_id: Some(trigger_id.clone()),
                        },
                        trigger_id,
                    )
                    .await
                    .unwrap();
                } else {
                    bus.emit(BusEvent::System(SystemEvent::MainCheckRepairStarted {
                        check_id,
                        fix_thread_id: root,
                        started_by,
                        actor: None,
                    }))
                    .await
                    .unwrap();
                }
                assert_eq!(repair_build_class(&pool, root).await.unwrap(), expected);

                let child = Uuid::new_v4();
                let successor = Uuid::new_v4();
                start_cc_session(&bus, root, "lucidos-repair", None).await;
                start_cc_session(&bus, child, "lucidos-child", None).await;
                start_cc_session(&bus, successor, "lucidos-successor", None).await;
                sqlx::query(
                    "UPDATE thread_summaries SET parent_thread_id = $2 WHERE thread_id = $1",
                )
                .bind(child)
                .bind(root)
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query("UPDATE thread_summaries SET successor_of = $2 WHERE thread_id = $1")
                    .bind(successor)
                    .bind(child)
                    .execute(&pool)
                    .await
                    .unwrap();
                for thread in [root, child, successor] {
                    assert_eq!(repair_build_class(&pool, thread).await.unwrap(), expected);
                }
            }
        }
        assert_eq!(
            repair_build_class(&pool, Uuid::new_v4()).await.unwrap(),
            SlotClass::Ordinary
        );
        teardown_test_db(&db).await;
    }

    #[test]
    fn hardening_hold_names_the_latest_commit() {
        assert_eq!(
            withheld(UnproposedReason::HardeningMissing),
            "The work is not ready: its latest commit has not been hardened."
        );
    }
}
