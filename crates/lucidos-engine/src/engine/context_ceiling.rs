use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::handoff_estimate::OFFER_DECLINE_HOLD_TOKENS;
use super::turn_requirements::CeilingFacts;
use crate::engine::handoff_state::SessionReading;

pub use crate::engine::thread_events::{CeilingCrossing, CeilingSource, ContextCeiling};

pub const RAISE_NEEDS_A_PERSON: &str = "ceiling-raise-needs-a-person";

const MAX_ANCESTRY_HOPS: i32 = 16;

/// INVARIANT: The thread's own ceiling, else the one its parent held when it spawned the
/// thread, and so on up the chain. `None` means the thread follows the
/// workspace preference. A parent's later change never reaches a child,
/// because each hop reads only events before the child's first.
pub async fn thread_ceiling(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<ContextCeiling>, sqlx::Error> {
    let raw: Option<String> = sqlx::query_scalar(
        "WITH RECURSIVE chain(thread_id, before, depth) AS ( \
           SELECT $1::uuid, NULL::bigint, 0 \
           UNION ALL \
           SELECT ts.parent_thread_id, \
                  (SELECT MIN(sequence) FROM events WHERE thread_id = chain.thread_id), \
                  chain.depth + 1 \
             FROM chain JOIN thread_summaries ts ON ts.thread_id = chain.thread_id \
            WHERE ts.parent_thread_id IS NOT NULL AND chain.depth < $2 \
         ) \
         SELECT set.ceiling FROM chain CROSS JOIN LATERAL ( \
           SELECT payload->>'ceiling' AS ceiling FROM events \
            WHERE thread_id = chain.thread_id AND event_type = 'ContextCeilingSet' \
              AND (chain.before IS NULL OR sequence < chain.before) \
            ORDER BY sequence DESC LIMIT 1 \
         ) set \
         ORDER BY chain.depth LIMIT 1",
    )
    .bind(thread_id)
    .bind(MAX_ANCESTRY_HOPS)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok(raw.and_then(|r| ContextCeiling::parse(&r).ok()))
}

pub async fn workspace_ceiling(pool: &PgPool) -> ContextCeiling {
    let raw = crate::core::prefs::CODING_AGENT_CONTEXT_CEILING
        .read(pool)
        .await;
    ContextCeiling::parse(&raw).expect("the catalog validates every value it resolves to")
}

pub async fn ceiling_of(pool: &PgPool, thread_id: Uuid) -> Result<ContextCeiling, sqlx::Error> {
    Ok(match thread_ceiling(pool, thread_id).await? {
        Some(ceiling) => ceiling,
        None => workspace_ceiling(pool).await,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CeilingSetter {
    Person,
    Agent(Option<Uuid>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CeilingRefusal {
    pub reason: &'static str,
    pub message: String,
}

pub const OUT_OF_REACH: &str = "ceiling-thread-out-of-reach";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CeilingSet {
    Set,
    Refused(CeilingRefusal),
    NoThread,
}

fn raise_refusal(ceiling: ContextCeiling, over: ContextCeiling, whose: &str) -> CeilingRefusal {
    CeilingRefusal {
        reason: RAISE_NEEDS_A_PERSON,
        message: format!(
            "Only a person raises a context ceiling or turns it off: {ceiling} is above \
             {whose} {over}. Lower it, or ask the user to raise it."
        ),
    }
}

pub async fn refuse_trigger_ceiling(
    pool: &PgPool,
    setter: CeilingSetter,
    ceiling: ContextCeiling,
) -> Option<CeilingRefusal> {
    if setter == CeilingSetter::Person {
        return None;
    }
    let workspace = workspace_ceiling(pool).await;
    ceiling
        .raises(workspace, None)
        .then(|| raise_refusal(ceiling, workspace, "the workspace's"))
}

pub async fn set_ceiling(
    bus: &super::event_bus::EventBus,
    setter: CeilingSetter,
    thread_id: Uuid,
    ceiling: ContextCeiling,
    meta: super::thread_events::EventMeta,
) -> Result<CeilingSet, Box<dyn std::error::Error + Send + Sync>> {
    let pool = bus.pool();
    let parent: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT parent_thread_id FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(pool)
            .await?;
    let Some(parent) = parent else {
        return Ok(CeilingSet::NoThread);
    };
    if let CeilingSetter::Agent(caller) = setter {
        if let Some(refusal) = refuse_agent(pool, caller, thread_id, parent, ceiling).await? {
            return Ok(CeilingSet::Refused(refusal));
        }
    }
    bus.emit(super::event_bus::BusEvent::Thread {
        thread_id,
        event: super::thread_events::ThreadEvent::ContextCeilingSet {
            ceiling,
            source: CeilingSource::Thread,
        },
        meta,
    })
    .await?;
    Ok(CeilingSet::Set)
}

async fn refuse_agent(
    pool: &PgPool,
    caller: Option<Uuid>,
    thread_id: Uuid,
    parent: Option<Uuid>,
    ceiling: ContextCeiling,
) -> Result<Option<CeilingRefusal>, sqlx::Error> {
    let own = caller == Some(thread_id);
    let child = caller.filter(|c| parent == Some(*c));
    if !own && child.is_none() {
        return Ok(Some(CeilingRefusal {
            reason: OUT_OF_REACH,
            message: "An agent sets the context ceiling of its own thread or a direct child only"
                .to_string(),
        }));
    }
    let window = crate::engine::handoff_state::session_reading(pool, thread_id)
        .await?
        .window;
    let current = ceiling_of(pool, thread_id).await?;
    if ceiling.raises(current, window) {
        return Ok(Some(raise_refusal(ceiling, current, "this thread's")));
    }
    if let Some(caller) = child {
        let mine = ceiling_of(pool, caller).await?;
        if ceiling.raises(mine, window) {
            return Ok(Some(raise_refusal(ceiling, mine, "your own")));
        }
    }
    Ok(None)
}

#[doc(hidden)]
pub async fn ceiling_facts(
    pool: &PgPool,
    thread_id: Uuid,
    unread_input: bool,
) -> Result<CeilingFacts, sqlx::Error> {
    let (card_open, handoff_pending): (bool, bool) = sqlx::query_as(&format!(
        "SELECT EXISTS (SELECT 1 FROM events q \
           WHERE q.thread_id = $1 AND q.event_type IN ('UserQuestionAsked', 'CodingAgentPermissionRequest') \
             AND {scope} \
             AND NOT EXISTS (SELECT 1 FROM events a \
               WHERE a.thread_id = $1 AND ((q.event_type = 'UserQuestionAsked' AND a.event_type = 'UserQuestionAnswered' \
                 AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id') \
                 OR (q.event_type = 'CodingAgentPermissionRequest' AND a.event_type = 'CodingAgentPermissionResolved' \
                 AND a.payload->>'request_id' = q.payload->>'request_id')))), {pending}",
        scope = super::session_scope::in_current_session_sql("$1", "q.sequence"),
        pending = crate::engine::handoff_sql::pending_handoff_sql("$1"),
    ))
    .bind(thread_id)
    .fetch_one(pool)
    .await?;
    let blocked = crate::engine::handoff_state::handoff_block(pool, thread_id)
        .await?
        .is_some();
    Ok(CeilingFacts {
        owed: past_ceiling(pool, thread_id).await?,
        busy: unread_input || card_open || handoff_pending || blocked,
    })
}

/// INVARIANT: Record the first crossing after a main-session capture. Delivery waits separately.
/// The caller serializes captures within the session and excludes restored usage.
pub async fn record_capture_crossing(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let pool = bus.pool();
    let mut tx = crate::engine::session_capture_sql::begin_latest_capture_read(pool).await?;
    let (reached, opening): (bool, Option<serde_json::Value>) = sqlx::query_as(&format!(
        "SELECT EXISTS (SELECT 1 FROM events WHERE thread_id = $1 \
           AND event_type = 'ContextCeilingReached' AND {scope}), \
         (SELECT payload FROM events WHERE thread_id = $1 AND {capture} \
           ORDER BY sequence LIMIT 1)",
        scope = super::session_scope::in_current_session_sql("$1", "sequence"),
        capture = crate::engine::session_capture_sql::current_session_capture_sql("$1"),
    ))
    .bind(thread_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    if reached {
        return Ok(());
    }
    let ceiling = ceiling_of(pool, thread_id).await?;
    let opening = opening
        .map(|p| SessionReading {
            tokens: p["usage"]["input_tokens"].as_u64(),
            window: p["context_window"].as_u64(),
        })
        .unwrap_or_default();
    if ceiling.crossed_by(opening).is_some() {
        return Ok(());
    }
    if let Some(crossing) =
        ceiling.crossed_by(crate::engine::handoff_state::session_reading(pool, thread_id).await?)
    {
        if crate::engine::handoff_state::handoff_block(pool, thread_id)
            .await?
            .is_none()
        {
            record_ceiling_reached(bus, thread_id, crossing).await?;
        }
    }
    Ok(())
}

/// INVARIANT: The crossing `thread_id`'s current session recorded, while the session is
/// still past the ceiling in force now. The size is its newest reading, never
/// below the crossing, so a raise the session has outgrown still binds. Only a
/// person raises a ceiling, so `None` after a recorded crossing means a person
/// raised it above the session's size.
pub async fn past_ceiling(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<CeilingCrossing>, sqlx::Error> {
    let payload: Option<serde_json::Value> = sqlx::query_scalar(&format!(
        "SELECT payload FROM events \
          WHERE thread_id = $1 AND event_type = 'ContextCeilingReached' AND {} \
          ORDER BY sequence DESC LIMIT 1",
        super::session_scope::in_current_session_sql("$1", "sequence")
    ))
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    let Some(reached) = payload.and_then(|p| serde_json::from_value::<CeilingCrossing>(p).ok())
    else {
        return Ok(None);
    };
    let reading = crate::engine::handoff_state::session_reading(pool, thread_id).await?;
    let size = reading
        .tokens
        .map_or(reached.context_tokens, |t| t.max(reached.context_tokens));
    let ceiling = ceiling_of(pool, thread_id)
        .await?
        .effective(reading.window.or(reached.window));
    Ok(ceiling.is_some_and(|c| size > c).then_some(reached))
}

/// INVARIANT: Whether the latest ceiling re-entry reached this session before its turn ended.
/// Missing evidence never authorizes starting a successor without input.
pub async fn reentry_cut_turn_short(pool: &PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "WITH crossing AS ( \
           SELECT sequence FROM events WHERE thread_id = $1 \
             AND event_type = 'ContextCeilingReached' AND {scope} \
           ORDER BY sequence DESC LIMIT 1), \
         anchor AS ( \
           SELECT e.sequence FROM events e, crossing c \
            WHERE e.thread_id = $1 AND e.sequence > c.sequence \
              AND e.event_type = 'PromptInjected' \
              AND e.payload->'origin'->>'kind' = 'engine' \
              AND e.payload->'origin'->'reason'->>'kind' = 'context_ceiling' \
            ORDER BY e.sequence DESC LIMIT 1) \
         SELECT EXISTS (SELECT 1 FROM crossing c, anchor a WHERE NOT EXISTS ( \
           SELECT 1 FROM events e WHERE e.thread_id = $1 \
             AND e.sequence > c.sequence AND e.sequence < a.sequence \
             AND e.event_type = ANY($2)))",
        scope = super::session_scope::in_current_session_sql("$1", "sequence"),
    ))
    .bind(thread_id)
    .bind(super::summary_tree::log::TURN_END_EVENT_TYPES)
    .fetch_one(pool)
    .await
}

pub async fn checkpoint_past_ceiling(pool: &PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    if crate::engine::handoff_state::handoff_block(pool, thread_id)
        .await?
        .is_some()
    {
        return Ok(false);
    }
    if past_ceiling(pool, thread_id).await?.is_some() {
        return Ok(true);
    }
    let reading = crate::engine::handoff_state::session_reading(pool, thread_id).await?;
    Ok(ceiling_of(pool, thread_id)
        .await?
        .crossed_by(reading)
        .is_some())
}

#[doc(hidden)]
pub async fn record_ceiling_brief(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
    implementer: crate::engine::Implementer,
    running: &crate::engine::handoff_state::StillRunning,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    use super::thread_events::{EngineReason, EventMeta, HandoffCause, HandoffOpening};
    use crate::engine::handoff_state::{
        handoff_brief, last_applied_summary, BriefCause, NewHandoff,
    };

    let pool = bus.pool();
    let Some(crossing) = past_ceiling(pool, thread_id).await? else {
        return Ok(false);
    };
    if crate::engine::handoff_state::handoff_block(pool, thread_id)
        .await?
        .is_some()
    {
        return Ok(false);
    }
    // INVARIANT: The next input always follows the brief into the first message.
    let brief = handoff_brief(
        thread_id,
        BriefCause::NoNarrative,
        true,
        last_applied_summary(pool, thread_id).await.as_deref(),
    );
    let handoff = NewHandoff {
        opening: HandoffOpening::Brief,
        message: running.after(brief),
        checkpoint: None,
        progress: None,
        implementer,
        request: None,
        cause: HandoffCause::ContextCeiling,
        starts: super::thread_events::SessionStart::OnNextInput,
        crossing: Some(crossing),
    };
    let origin = super::thread_events::MessageOrigin::engine(EngineReason::ContextCeiling);
    let record = crate::engine::handoff_state::record_handoff(
        bus,
        thread_id,
        handoff,
        EventMeta::with_actor(Some(origin)),
    )
    .await?;
    Ok(record == crate::engine::handoff_state::HandoffRecord::Recorded)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CeilingHandoff {
    pub opening: super::thread_events::HandoffOpening,
    pub crossing: CeilingCrossing,
    #[serde(skip)]
    pub size: u64,
    pub raises_to: Option<u64>,
}

#[doc(hidden)]
pub fn return_ceiling(size: u64, window: Option<u64>) -> Option<u64> {
    let raised = (size + OFFER_DECLINE_HOLD_TOKENS).div_ceil(1_000) * 1_000;
    let effective = ContextCeiling::Tokens(raised).effective(window)? / 1_000 * 1_000;
    (effective > size).then_some(effective)
}

pub async fn pending_ceiling_handoff(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<CeilingHandoff>, sqlx::Error> {
    let Some(handoff) = super::pending_handoff::pending_handoff(pool, thread_id).await? else {
        return Ok(None);
    };
    let Some(crossing) = handoff.crossing.filter(|_| !handoff.starts_unprompted()) else {
        return Ok(None);
    };
    let reading = crate::engine::handoff_state::session_reading(pool, thread_id).await?;
    let size = reading
        .tokens
        .map_or(crossing.context_tokens, |t| t.max(crossing.context_tokens));
    Ok(Some(CeilingHandoff {
        opening: handoff.opening,
        crossing,
        size,
        raises_to: return_ceiling(size, reading.window.or(crossing.window)),
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    Withdrawn(u64),
    NeedsAPerson,
    NoCeilingHandoff,
    CannotRaise,
    Starting,
}

/// INVARIANT: *Return to the old session*: withdraw `thread_id`'s pending ceiling
/// handoff, and raise its ceiling past the session's size first. A person
/// only. The raise lands first, so a failure between the two leaves a handoff
/// that still stands.
///
/// A run claims the thread before it reads the pending handoff under
/// [`crate::engine::handoff_state::lock_handoff`]. So a run that holds the thread here may
/// already be starting the successor, and the withdraw refuses.
pub async fn withdraw_ceiling_handoff(
    bus: &super::event_bus::EventBus,
    sessions: &tokio::sync::Mutex<std::collections::HashMap<Uuid, super::types::AgentSession>>,
    setter: CeilingSetter,
    thread_id: Uuid,
    meta: super::thread_events::EventMeta,
) -> Result<Withdrawal, Box<dyn std::error::Error + Send + Sync>> {
    use super::event_bus::BusEvent;
    use super::thread_events::ThreadEvent;

    if setter != CeilingSetter::Person {
        return Ok(Withdrawal::NeedsAPerson);
    }
    let pool = bus.pool();
    let claim = crate::engine::handoff_state::lock_handoff(pool, thread_id).await?;
    let Some(pending) = pending_ceiling_handoff(pool, thread_id).await? else {
        return Ok(Withdrawal::NoCeilingHandoff);
    };
    let held = sessions
        .lock()
        .await
        .get(&thread_id)
        .is_some_and(crate::engine::session_claim::holds_thread);
    if held {
        return Ok(Withdrawal::Starting);
    }
    let Some(raises_to) = pending.raises_to else {
        return Ok(Withdrawal::CannotRaise);
    };
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ContextCeilingSet {
            ceiling: ContextCeiling::Tokens(raises_to),
            source: CeilingSource::Thread,
        },
        meta: meta.clone(),
    })
    .await?;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SuccessorOfferDeclined {
            input_tokens: pending.size,
        },
        meta: meta.clone(),
    })
    .await?;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionHandoffWithdrawn,
        meta,
    })
    .await?;
    claim.commit().await?;
    Ok(Withdrawal::Withdrawn(raises_to))
}

impl super::LucidosEngine {
    pub async fn settle_owed_ceiling_handoff(&self, thread_id: Uuid) {
        match past_ceiling(self.pool(), thread_id).await {
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(e) => {
                log_legacy!(
                    "[ContextCeiling] Could not read whether {} is past its ceiling: {}",
                    thread_id,
                    e
                );
                return;
            }
        }
        let (model, reasoning_effort) = match self.cc_thread_runs_on(thread_id).await {
            Ok(pair) => pair,
            Err(e) => {
                log_legacy!("[ContextCeiling] Implementer of {}: {}", thread_id, e);
                return;
            }
        };
        let Ok(coding_agent) = self
            .thread_coding_agent(thread_id)
            .await
            .inspect_err(|error| {
                log_legacy!("[ContextCeiling] Backend lookup for {thread_id}: {error}")
            })
        else {
            return;
        };
        let implementer = crate::engine::Implementer {
            coding_agent,
            model,
            reasoning_effort,
        };
        let running = self.still_running(thread_id).await;
        match record_ceiling_brief(&self.event_bus, thread_id, implementer, &running).await {
            Ok(true) => log_legacy!(
                "[ContextCeiling] Thread {} hands off from a brief: its re-entry wrote no narrative",
                thread_id
            ),
            Ok(false) => {}
            Err(e) => log_legacy!(
                "[ContextCeiling] Could not record the brief handoff of {}: {}",
                thread_id,
                e
            ),
        }
    }
}

pub async fn ceiling_crossing(
    pool: &PgPool,
    thread_id: Uuid,
    unread_input: bool,
) -> Option<CeilingCrossing> {
    match ceiling_facts(pool, thread_id, unread_input).await {
        Ok(facts) => facts.crossing(),
        Err(e) => {
            log_legacy!(
                "[ContextCeiling] Could not read the ceiling facts of {}: {}",
                thread_id,
                e
            );
            None
        }
    }
}

pub async fn recheck_ceiling_approval(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
    approved: &mut Option<super::AgentUserInput>,
) {
    if approved.is_some() && super::thread_hold::thread_is_held(bus.pool(), thread_id).await {
        *approved = None;
    }
}

pub async fn ceiling_steer(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
    unread: bool,
    can_steer: bool,
    ledger: &mut super::turn_requirements::ReentryLedger,
    approved: &mut Option<super::AgentUserInput>,
) -> Result<Option<super::AgentUserInput>, Box<dyn std::error::Error + Send + Sync>> {
    recheck_ceiling_approval(bus, thread_id, approved).await;
    if !can_steer {
        return Ok(None);
    }
    let crossing = ceiling_crossing(bus.pool(), thread_id, unread).await;
    let gate = super::turn_requirements::TurnEndState::at_session_idle(
        true,
        false,
        super::turn_requirements::SessionFacts {
            head: None,
            held: None,
            approved_plan_unstarted: false,
        },
        crossing,
    );
    let Some(due) = ledger.take_due(&gate) else {
        return Ok(None);
    };
    if approved.is_none() && !super::thread_hold::may_start_turn(bus.pool(), thread_id).await {
        ledger.forget(due);
        return Ok(None);
    }
    if let Some(input) = approved.take() {
        return Ok(Some(input));
    }
    match record_ceiling_reentry(bus, thread_id, crossing.expect("ceiling-only gate")).await {
        Ok(input) => Ok(Some(input)),
        Err(e) => {
            ledger.forget(due);
            Err(e)
        }
    }
}

pub async fn record_ceiling_reentry(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
    crossing: CeilingCrossing,
) -> Result<super::AgentUserInput, Box<dyn std::error::Error + Send + Sync>> {
    ceiling_reentry_input(bus, thread_id, crossing).await
}

fn ceiling_meta() -> super::thread_events::EventMeta {
    use super::thread_events::{EngineReason, EventChannel, EventMeta, MessageOrigin};
    EventMeta {
        channel: Some(EventChannel::CodingAgent),
        actor: Some(MessageOrigin::engine(EngineReason::ContextCeiling)),
        ..EventMeta::NONE
    }
}

pub async fn record_ceiling_reached(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
    crossing: CeilingCrossing,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use super::event_bus::BusEvent;
    use super::thread_events::ThreadEvent;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ContextCeilingReached {
            context_tokens: crossing.context_tokens,
            ceiling: crossing.ceiling,
            window: crossing.window,
        },
        meta: ceiling_meta(),
    })
    .await?;
    Ok(())
}

#[doc(hidden)]
pub async fn ceiling_reentry_input(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
    crossing: CeilingCrossing,
) -> Result<super::AgentUserInput, Box<dyn std::error::Error + Send + Sync>> {
    use super::event_bus::BusEvent;
    use super::thread_events::{ActorMode, EngineReason, MessageOrigin, ThreadEvent};
    let text = ceiling_reentry_prompt(crossing);
    let anchor = bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::PromptInjected {
                text: text.clone(),
                mode: ActorMode::Engine,
                origin: Some(MessageOrigin::engine(EngineReason::ContextCeiling)),
                injected_message_id: None,
                delivered_event_id: None,
            },
            meta: ceiling_meta(),
        })
        .await?;
    Ok(super::AgentUserInput {
        text,
        images: None,
        origin_event_id: anchor.map(|a| a.event_id),
        kind: super::AgentInputKind::CeilingReentry,
        completion: None,
    })
}

impl super::LucidosEngine {
    pub async fn copy_trigger_ceiling(&self, thread_id: Uuid, trigger_id: &str) {
        let ceiling = self
            .trigger_configs
            .read()
            .ok()
            .and_then(|m| m.get(trigger_id).and_then(|c| c.context_ceiling));
        if let Some(ceiling) = ceiling {
            if let Err(e) = copy_trigger_ceiling(&self.event_bus, thread_id, ceiling).await {
                log_legacy!(
                    "[ContextCeiling] Could not copy {}'s ceiling: {}",
                    trigger_id,
                    e
                );
            }
        }
    }
}

/// INVARIANT: Record a trigger's ceiling on a thread it fired, once. A thread that
/// already holds a `ContextCeilingSet` keeps it, so a continuing fire never
/// undoes a person's raise.
#[doc(hidden)]
pub async fn copy_trigger_ceiling(
    bus: &super::event_bus::EventBus,
    thread_id: Uuid,
    ceiling: ContextCeiling,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events \
          WHERE thread_id = $1 AND event_type = 'ContextCeilingSet')",
    )
    .bind(thread_id)
    .fetch_one(bus.pool())
    .await?;
    if held {
        return Ok(());
    }
    bus.emit(super::event_bus::BusEvent::Thread {
        thread_id,
        event: super::thread_events::ThreadEvent::ContextCeilingSet {
            ceiling,
            source: CeilingSource::Trigger,
        },
        meta: super::thread_events::EventMeta::NONE,
    })
    .await?;
    Ok(())
}

pub fn ceiling_reentry_prompt(crossing: crate::engine::context_ceiling::CeilingCrossing) -> String {
    let thousands = |tokens: u64| tokens.div_ceil(1_000);
    let sections = crate::engine::handoff_state::NARRATIVE_SECTIONS.join(", ");
    format!(
        "CONTEXT CEILING: This session's context holds {}k tokens, past this thread's context \
         ceiling of {}k. Hand off to a fresh session now, and do no more work on the task.\n\n\
         Stop the step you are on at a safe point. Leave running background tasks alone; \
         the successor inherits them.\n\n\
         1. Commit any finished work.\n\
         2. Write the handoff narrative to `.lucidos/handoff.md` in the current worktree.\n\
         Give it these markdown headings: {sections}.\n\
         3. Run `lucidos successor start --narrative .lucidos/handoff.md`, then end your turn.\n\n\
         Ask no question in this turn. The fresh session reads your narrative first.",
        thousands(crossing.context_tokens),
        thousands(crossing.ceiling),
    )
}
