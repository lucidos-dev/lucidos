//! Authority gate for clause-4 thread and workspace verbs.
//!
//! A thread reaches itself and its descendants on its own authority
//! (ADR 0168 clause 3; widened from ADR 0043 for archive cascades).
//! Anything wider needs a standing owner instruction or granted permission
//! (ADR 0664). Saved-draft submission always needs owner authority (ADR 0651).
//!
//! Creating a top thread, detaching a child, and spawning a successor are
//! ungated (ADR 0475). Gating is per verb, never per route.
//!
//! [`follow_up_reach`] and [`hold_reach`] widen messaging and hold reach for
//! the home thread without widening clause-4 owner buttons (ADR 0362).
//! Open residual: see `docs/plans/2026-08-30-a-thread-acts-in-its-own-subtree.md`.
//!
//! Caller identity comes from the HMAC-verified origin token (`api::actor`),
//! relationships are queried from the store, and refusals are typed.

use axum::http::{HeaderMap, StatusCode};
use uuid::Uuid;

use super::spend_live;
use crate::core::subprocess_origin::SubprocessOrigin;
use crate::engine::event_bus::EventBus;
use crate::engine::permission::{Action, PermissionUser};
use crate::engine::standing_instruction::carries_standing_instruction;

/// Why a clause-4 verb was refused. Every branch is a refusal: none falls
/// back to a narrower target, and none reports success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadReachError {
    OutOfReach {
        target: Uuid,
        verb: Action,
    },
    /// A verb aimed at the workspace rather than at a thread, by a caller
    /// carrying no standing instruction. Applying a change that names no
    /// thread is the case: the workspace is nobody's subtree.
    NoStandingInstruction(Action),
    NoCallerThread(Action),
    UnscopedCancel,
    /// The ancestor chain could not be read, so the call fails closed. That
    /// costs the user nothing: only a token-bearing caller runs that query, so
    /// a database hiccup can never reach the Archive or Stop button.
    Unverifiable(String),
    /// A caller with no signed identity, an *unattested caller*, at a verb
    /// only the owner presses (`api::owner_door`).
    Unattested(UnattestedOutcome),
    /// A thread answered a card. Only the owner does, so a thread relays an
    /// answer through a batch the owner confirms (ADR 0664).
    CardAnswerNeedsBatch,
}

/// What became of an unattested caller's owner-only verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnattestedOutcome {
    /// An owner-only act was refused.
    Refused,
    /// It answered a card, which only the owner does.
    CardAnswer,
}

/// What a thread is told about the authority it does not have. Appended to
/// every refusal below, so no site can spell the remedy its own way.
///
/// It names the *workspace owner* and not a parent thread. Most threads in a
/// workspace have none, so the old sentence sent the majority of callers to
/// something with no row (ADR 0168 clause 1).
const OWNERS_TO_PRESS: &str = "Anything wider than your own subtree is the workspace owner's \
     to press. A thread may press it while carrying their standing instruction (a turn \
     they opened, or a trigger firing they authorized), or with a permission they granted \
     for the act. An agent asks for one with `lucidos ask-permission <verb>`. Otherwise \
     report what you found and let the owner decide.";

impl ThreadReachError {
    /// HTTP status, beside the taxonomy so neither handler's mapping can drift
    /// from it.
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::OutOfReach { .. }
            | Self::NoStandingInstruction(_)
            | Self::NoCallerThread(_)
            | Self::UnscopedCancel
            | Self::CardAnswerNeedsBatch
            | Self::Unattested(UnattestedOutcome::Refused | UnattestedOutcome::CardAnswer) => {
                StatusCode::FORBIDDEN
            }
            Self::Unverifiable(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Machine-readable slug for the archive route, whose rejection bodies are
    /// `{reason, ...}` rather than `{error}`.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::OutOfReach { .. } => "out_of_reach",
            Self::NoStandingInstruction(_) => "no_standing_instruction",
            Self::NoCallerThread(_) => "no_caller_thread",
            Self::UnscopedCancel => "unscoped_cancel",
            Self::CardAnswerNeedsBatch => "card_answer_needs_batch",
            Self::Unverifiable(_) => "reach_unverifiable",
            Self::Unattested(_) => "unattested",
        }
    }
}

impl std::fmt::Display for ThreadReachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutOfReach {
                target,
                verb: Action::SubmitDraft,
            } => write!(
                f,
                "Submitting the saved draft on thread {target} requires the workspace \
                 owner's standing instruction or their permission, even within your own \
                 subtree. An agent asks with `lucidos ask-permission submit-draft \
                 --thread {target} --reason \"<why>\"`, or the owner instructs it in their \
                 own turn."
            ),
            Self::OutOfReach { target, verb } => write!(
                f,
                "Thread {target} is out of your reach, so you cannot {} it. On its own \
                 authority a thread can only {} itself and the sub-threads below it. \
                 {OWNERS_TO_PRESS}",
                verb.word(),
                verb.word()
            ),
            Self::NoStandingInstruction(verb) => write!(
                f,
                "This request is {}, aimed at the workspace rather than at a thread. The \
                 workspace is nobody's subtree. {OWNERS_TO_PRESS}",
                verb.act()
            ),
            Self::NoCallerThread(verb) => write!(
                f,
                "This request comes from a Lucidos subprocess with no thread of its \
                 own, so {} has no subtree to stay inside. {OWNERS_TO_PRESS}",
                verb.act()
            ),
            Self::UnscopedCancel => write!(
                f,
                "Cancelling with no thread_id stops every thread in the workspace, \
                 which is the user's own Stop. Name a thread instead: your own id, or \
                 one of the sub-threads below it. {OWNERS_TO_PRESS}"
            ),
            Self::CardAnswerNeedsBatch => f.write_str(
                "Only the workspace owner answers a card, so no thread answers one: not its \
                 own, not a sub-thread's, and not on a turn the owner opened. To answer for \
                 the owner, raise a batch on your own thread with `lucidos permissions batch`, \
                 naming the exact pick. It runs once the owner confirms it.",
            ),
            Self::Unverifiable(msg) => write!(
                f,
                "Could not check whether that thread is within your reach, so the \
                 request was refused: {msg}"
            ),
            Self::Unattested(outcome) => f.write_str(match outcome {
                UnattestedOutcome::Refused => super::actor::NOT_ATTESTED_AS_OWNER,
                UnattestedOutcome::CardAnswer => super::owner_door::UNATTESTED_CARD_ANSWER,
            }),
        }
    }
}

impl std::error::Error for ThreadReachError {}

/// The refusal as the `{"error": msg}` body an `ApiError` handler returns, so a
/// gated route writes `?` rather than re-deriving the status and the text.
///
/// Spelling that mapping per site is one status lookup away from a route
/// answering 500 where its neighbours answer 403. The archive route keeps its
/// own mapping: its rejection bodies are `{reason, ...}`, which is what
/// [`ThreadReachError::reason`] is for.
impl From<ThreadReachError> for super::error::ApiError {
    fn from(e: ThreadReachError) -> Self {
        Self::new(e.status_code(), e.to_string())
    }
}

pub async fn authorize_thread_reach(
    pool: &sqlx::PgPool,
    caller_thread_id: Uuid,
    target_thread_id: Uuid,
) -> Result<bool, ThreadReachError> {
    if caller_thread_id == target_thread_id {
        return Ok(true);
    }

    let reachable =
        crate::core::store::is_thread_ancestor(pool, caller_thread_id, target_thread_id)
            .await
            .map_err(|e| {
                crate::log_legacy!(
                    "[ThreadReach] Could not read the ancestors of {} for caller {}: {}",
                    target_thread_id,
                    caller_thread_id,
                    e
                );
                ThreadReachError::Unverifiable(e.to_string())
            })?;

    Ok(reachable)
}

/// How a follow-up reaches its target, as [`follow_up_reach`] reads it. The
/// wire spells it `own-child` or `home`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FollowUpReach {
    /// The target is one of the caller's own direct children.
    OwnChild,
    /// The caller is the home thread, and the target is not its child. Its
    /// reply goes to its own parent, if any, never back to the home thread.
    Home,
    /// The caller is the owning agent of this machine-made workspace. Its
    /// reply goes to the target's own parent, if any.
    OwningAgent,
}

/// May `caller` follow up on a thread whose parent is `target_parent`? `None`
/// means the target is out of reach.
///
/// A thread reaches its own direct children (ADR 0043). The home thread also
/// reaches every other thread, coding-agent threads included (ADR 0362). No
/// other thread gains anything, so a sibling stays out of reach.
pub async fn follow_up_reach(
    pool: &sqlx::PgPool,
    caller: Uuid,
    target_parent: Option<Uuid>,
) -> Result<Option<FollowUpReach>, sqlx::Error> {
    if target_parent == Some(caller) {
        return Ok(Some(FollowUpReach::OwnChild));
    }
    Ok(crate::engine::home_thread::is_home_thread(pool, caller)
        .await?
        .then_some(FollowUpReach::Home))
}

pub async fn hold_reach(
    pool: &sqlx::PgPool,
    caller: Uuid,
    target: Uuid,
) -> Result<bool, ThreadReachError> {
    if authorize_thread_reach(pool, caller, target).await? {
        return Ok(true);
    }
    crate::engine::home_thread::is_home_thread(pool, caller)
        .await
        .map_err(|e| ThreadReachError::Unverifiable(e.to_string()))
}

/// Refuse anyone but the attested owner pressing either Always-allow grant on
/// a permission card.
///
/// Both widen what every future session may do without asking, so they stay
/// the owner's, pressed on screen (ADR 0362). No standing instruction lifts
/// this, and voice withholds them for the same reason (`voice::decision`).
/// Allow once, this thread's allow and Deny are not affected.
pub fn require_owner_for_always_allow(
    headers: &HeaderMap,
    persist_scope: Option<crate::engine::thread_events::AllowScope>,
) -> Result<(), super::error::ApiError> {
    use crate::engine::thread_events::AllowScope;
    if !matches!(persist_scope, Some(AllowScope::Narrow | AllowScope::Broad)) {
        return Ok(());
    }
    super::actor::require_attested_owner(
        headers,
        "An agent cannot press Always allow. It widens what every future session \
         may do without asking, so only the workspace owner grants it, on screen. \
         Allow once, allow for this thread, or deny instead.",
    )
}

/// Refuse anyone but the attested owner changing a permission grant through
/// Settings: a grant file, or an MCP server's auto-approve flag.
///
/// The same reasoning as [`require_owner_for_always_allow`]. These routes write
/// the very grants that button writes, so a caller refused on the card must not
/// reach them here (ADR 0362).
///
/// The one other caller admitted is the owning agent of a machine-made
/// workspace, which stands in for its owner there. A standing deny stays the
/// owner's alone ([`require_owner_for_standing_deny`]).
pub fn require_owner_for_permission_grant(
    headers: &HeaderMap,
) -> Result<(), super::error::ApiError> {
    if super::owning_agent().is_some() {
        return Ok(());
    }
    super::actor::require_attested_owner(
        headers,
        "An agent cannot change a permission grant. It decides what every future \
         session may do without asking, so only the workspace owner changes it, in \
         Settings.",
    )
}

/// Refuse anyone but the attested owner setting or removing a *standing deny*.
///
/// A deny an agent set would stop the owner's own work, and one it removed
/// would lift the owner's rule. Both are the owner's, on screen.
pub fn require_owner_for_standing_deny(headers: &HeaderMap) -> Result<(), super::error::ApiError> {
    super::actor::require_attested_owner(
        headers,
        "An agent cannot set or remove a standing deny. It is the owner's own command \
         rule, so only the workspace owner changes it, on screen. Deny this one \
         command instead.",
    )
}

/// Refuse an agent answering a permission card it has no authority for.
///
/// Two checks, the widest grants first. No agent presses Always allow; a
/// denial carrying a scope grants nothing, so it is not one. Any other answer
/// is a card answer on the card's thread, which no thread gives on its own
/// authority (ADR 0664). A thread relays one through a batch instead.
///
/// `card_thread` is `None` for a card nothing is waiting on, and the route
/// then answers its own 404.
pub async fn refuse_permission_answer(
    bus: &EventBus,
    headers: &HeaderMap,
    card_thread: Option<Uuid>,
    allowed: bool,
    persist_scope: Option<crate::engine::thread_events::AllowScope>,
) -> Result<(), super::error::ApiError> {
    if allowed {
        require_owner_for_always_allow(headers, persist_scope)?;
    }
    let Some(thread) = card_thread else {
        return Ok(());
    };
    refuse_without_authority(bus, headers, Some(thread), Action::ResolvePermission)
        .await
        .map_err(Into::into)
}

/// Refuse a clause-4 verb this caller has no authority for.
///
/// Inside its own subtree a thread acts on its own authority (clause 3).
/// Wider acts, workspace-wide (`target = None`) acts, and saved-draft
/// submissions (ADR 0651) require a standing instruction or permission.
///
/// Runs before any handler write so refusals leave no partial state.
/// Callers without a thread-bound origin token keep device/local reach;
/// `api::mutating_gate` refuses unattributed callers first (ADR 0169).
pub async fn refuse_without_authority(
    bus: &EventBus,
    headers: &HeaderMap,
    target: Option<Uuid>,
    verb: Action,
) -> Result<(), ThreadReachError> {
    let SubprocessOrigin::Subprocess {
        source_thread_id,
        emitting_trigger_id,
        ..
    } = crate::core::subprocess_origin::subprocess_origin(headers)
    else {
        return refuse_unattested(headers, verb);
    };
    weigh_authority(
        bus,
        source_thread_id,
        emitting_trigger_id.as_deref(),
        target,
        verb,
    )
    .await
}

/// Refuse an unattested caller at an owner-only verb.
fn refuse_unattested(headers: &HeaderMap, verb: Action) -> Result<(), ThreadReachError> {
    use super::actor::{owner_attestation, OwnerAttestation};
    if owner_attestation(headers) != OwnerAttestation::Unattested {
        return Ok(());
    }
    let outcome = match verb {
        Action::Apply | Action::Discard | Action::Revert => UnattestedOutcome::Refused,
        Action::AnswerQuestion | Action::ResolvePermission => UnattestedOutcome::CardAnswer,
        _ => return Ok(()),
    };
    Err(ThreadReachError::Unattested(outcome))
}

/// [`refuse_without_authority`], for a caller that is already IN the thread.
///
/// An LLM tool runs in-process and carries no headers, so it names its own
/// thread instead of presenting a token for one. The rule below is the same
/// one, which is the point: Apply reached by a tool and Apply reached by a
/// route must not answer differently.
///
/// No trigger id, because that field exists to name a fire that has no thread
/// of its own. A tool call always has one, and a trigger thread's own turn
/// carries the firing already.
pub async fn refuse_thread_without_authority(
    bus: &EventBus,
    caller_thread_id: Uuid,
    target: Option<Uuid>,
    verb: Action,
) -> Result<(), ThreadReachError> {
    weigh_authority(bus, Some(caller_thread_id), None, target, verb).await
}

/// Which authority of its own a caller holds for an act, before any
/// *permission* is weighed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldAuthority {
    /// The verb is retired and needs no authority.
    NoneNeeded,
    /// The target is the caller or one of its descendants (clause 3).
    OwnSubtree,
    /// The caller carries the owner's standing instruction (clause 5).
    StandingInstruction,
}

/// Clauses 3 and 5, over the two authenticated facts about the caller.
///
/// Shared by the gate and by the permission request route. That route
/// refuses to ask the owner for an act the caller can already do.
pub async fn authority_held(
    pool: &sqlx::PgPool,
    source_thread_id: Option<Uuid>,
    emitting_trigger_id: Option<&str>,
    target: Option<Uuid>,
    verb: Action,
) -> Result<Option<HeldAuthority>, ThreadReachError> {
    if verb == Action::RestoreSnapshot {
        return Ok(None);
    }
    if !verb.needs_authority() {
        return Ok(Some(HeldAuthority::NoneNeeded));
    }
    // A card answer is the owner's own pick, so neither clause covers it.
    if verb.answers_a_card() {
        return Ok(None);
    }
    // Sending saved owner content always needs the owner's instruction or
    // permission, even when the caller owns the target subtree (ADR 0651).
    // A threadless caller likewise skips straight to the owner's question.
    if let (Some(caller), Some(target)) = (source_thread_id, target) {
        if verb != Action::SubmitDraft && authorize_thread_reach(pool, caller, target).await? {
            return Ok(Some(HeldAuthority::OwnSubtree));
        }
    }
    if carries_standing_instruction(pool, source_thread_id, emitting_trigger_id).await {
        return Ok(Some(HeldAuthority::StandingInstruction));
    }
    Ok(None)
}

/// The rule itself: the caller's own authority first, then a live permission
/// for this act and target, which the check spends when it is once (ADR 0664).
async fn weigh_authority(
    bus: &EventBus,
    source_thread_id: Option<Uuid>,
    emitting_trigger_id: Option<&str>,
    target: Option<Uuid>,
    verb: Action,
) -> Result<(), ThreadReachError> {
    let held = authority_held(
        bus.pool(),
        source_thread_id,
        emitting_trigger_id,
        target,
        verb,
    )
    .await?;
    if let Some(held) = held {
        if held == HeldAuthority::StandingInstruction {
            crate::log_legacy!(
                "[ThreadReach] Allowed on the owner's standing instruction: caller {:?} may {} {:?}",
                source_thread_id,
                verb.word(),
                target
            );
        }
        return Ok(());
    }

    // A thread verb's permission names its target thread, so an unscoped act
    // matches none. Its card promises the act to a thread, so a threadless
    // caller holds none. Saved-draft acceptance spends its grant in its own
    // transaction (ADR 0651).
    if let (Some(caller), Some(target), false) =
        (source_thread_id, target, verb == Action::SubmitDraft)
    {
        let user = PermissionUser {
            thread_id: Some(caller),
            trigger_id: emitting_trigger_id.map(str::to_owned),
        };
        if spend_live(bus, &user, verb, &target.to_string()).await {
            crate::log_legacy!(
                "[ThreadReach] Allowed on a permission: caller {:?} may {} {}",
                source_thread_id,
                verb.word(),
                target
            );
            return Ok(());
        }
    }

    crate::log_legacy!(
        "[ThreadReach] Refused: caller {:?} tried to {} {:?} with no standing instruction",
        source_thread_id,
        verb.word(),
        target
    );
    Err(match (source_thread_id, target, verb) {
        (_, _, verb) if verb.answers_a_card() => ThreadReachError::CardAnswerNeedsBatch,
        (None, _, verb) => ThreadReachError::NoCallerThread(verb),
        (Some(_), Some(target), verb) => ThreadReachError::OutOfReach { target, verb },
        (Some(_), None, Action::Cancel) => ThreadReachError::UnscopedCancel,
        (Some(_), None, verb) => ThreadReachError::NoStandingInstruction(verb),
    })
}
