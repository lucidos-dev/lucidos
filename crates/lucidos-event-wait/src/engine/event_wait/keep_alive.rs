//! The *cache keep-alive*: keep a waiting thread's prompt cache warm, for a
//! Claude Code session or the Lucidos Agent.
//!
//! The cache lives 5 minutes, 30 minutes, 1 hour or 12 hours from the start
//! of the last request. A longer wait makes the wake-up re-write the whole context. So
//! the engine beats just before the cache would expire, by one of three
//! routes:
//!
//! - **Resume.** An idle session waiting on a *keep-warm* event wait or a
//!   working child gets a hidden nudge. It answers in a word and idles again.
//! - **Session copy.** A live session parked on a question card or permission
//!   prompt blocks mid-turn, so a copy of it reads the same cached prefix. The
//!   session, its transcript and its card never hear of it.
//! - **Prefill.** A Lucidos Agent thread's last request goes to its provider
//!   again with no output. It is cut at the stable prefix for an event wait,
//!   and whole for the thread's own question card.
//!
//! Rules both routes keep:
//!
//! - **The TTL comes from evidence, never a guess.** It is that of the
//!   thread's latest turn cache write (`CacheTtl::of_write`), for every agent.
//!   An unknown TTL gets no beats and an `unknown_ttl` status.
//! - **Timing comes from persisted events**, so a restart causes no burst. A
//!   copy beat's capture moves the anchor as a turn request does.
//! - **A resume never contends for the thread.** It skips a live, held or busy
//!   thread, and one a person owes an answer.
//! - **A child parked on the user keeps nobody warm.** Its parent wakes only
//!   when a child finishes, long after the answer.
//! - **A `no-wake` child keeps nobody warm.** Its clean finish never wakes the
//!   parent, so nothing would read the warm cache.
//! - **An unattended trigger keeps nobody warm.** A trigger thread no person has
//!   written in has no reader soon. The first human message lifts the rule.
//! - **The beats are invisible; the status is not.** The tick writes one *cache
//!   keep-alive status* per waiting thread, only on a change (`sync_status`),
//!   a parked thread included. A run ends with an `ended` status, pinged or not.
//!   The cache-warm line reads the same status.
//! - **Every run gives up.** With `cache_keep_alive_mode` on (it is off by
//!   default), a run pings until its ping plan ends, never past the reread
//!   cap. A parked wait pings to the cap learned from the cards asked near its
//!   local hour, or half the reread cap without one. Its first status freezes
//!   the cap.
//! - **The user can turn it off for one thread.** The switch holds until the
//!   thread's next real request, and acts on that thread alone.
//!
//! Why a keep-alive and not the 1-hour TTL: ADR 0470. Why the window follows
//! the reported TTL: ADR 0479, and why an unknown one gets none: ADR 0575. Why the budget follows the model's prices:
//! ADR 0489. Why it shows one status: ADR 0529. Why a copy beat: ADR 0547.
//! Why a per-thread switch: ADR 0554. Why prefill beats: ADR 0556. Why one
//! status grammar for every surface: ADR 0563. Why the plan follows the
//! expected wake: ADR 0603. Why a parked wait learns its cap: ADR 0606.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::ping_plan::{plan_wait, Plan, PlanEnd, ReEstimate, WakeEstimate};
use super::remembered_requests::Remembered;
use super::wait_durations::{HourWindow, LearnedCap, WaitDurations};
use super::LiveWait;
use crate::engine::cache_ttl::{CacheLifetime, CacheTtl, WriteSplit};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::session_capture_sql::{
    last_cache_refresh_started_sql, last_real_request_started_sql, last_turn_started_sql,
};
use crate::engine::thread_events::{
    ActorMode, CacheKeepAliveNotKeptReason, CacheKeepAliveStatus, CapOdds, CapSource, EngineReason,
    EventChannel, EventMeta, MessageOrigin, ThreadEvent, WakeMode, CACHE_KEEP_ALIVE_REASON_KIND,
    KEEP_ALIVE_IDLE_REASON,
};
use crate::engine::thread_lifecycle::{ThreadStatus, WAITING_FOR_USER_ANSWER_EVENTS};
use crate::engine::PreEmittedOrigin;
use crate::llm::model_prices::{cache_shares_of, CacheShares};
use crate::llm::prefill::{PrefillBody, PrefillPair};
use crate::runtime::CodingAgent;
use crate::service::EventWaitServiceImpl;

const HELD_CONTEXT_DIVISOR: u64 = 2;

pub(super) fn held_context(read: u64, input: u64) -> bool {
    input > 0 && read >= input.div_ceil(HELD_CONTEXT_DIVISOR)
}

fn held_context_sql(read: &str, input: &str) -> String {
    format!(
        "(COALESCE(({input})::numeric, 0) > 0 AND \
         COALESCE(({read})::numeric, 0) >= \
         CEIL(COALESCE(({input})::numeric, 0) / {HELD_CONTEXT_DIVISOR}))"
    )
}

/// The events whose waits are worth keeping warm, chosen from measured wait
/// lengths: most end within a few beats. Any other kind gets no keep-alive.
pub(crate) const KEEP_WARM_EVENT_TYPES: [&str; 7] = [
    "BackgroundBashCompleted",
    "E2ELockReleased",
    "SuiteLockReleased",
    "ChildThreadCompleted",
    "CodingAgentIdled",
    "ChangeApplied",
    "ChangeProposed",
];

pub(super) use crate::llm::cache_lifetime::BeatStart;

pub use crate::engine::thread_events::keep_alive_status::CacheKeepAliveMode;
#[cfg(test)]
use crate::engine::thread_events::keep_alive_status::CACHE_KEEP_ALIVE_MODES;

/// The kinds a keep-warm wait watches, one bit per [`KEEP_WARM_EVENT_TYPES`]
/// entry. Two waits on the same kinds are the same wait type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) struct KeepWarmKinds(u8);

impl KeepWarmKinds {
    /// The kinds of a wait watching `kinds`. `None` when it watches nothing,
    /// or a kind that is not keep-warm.
    pub(crate) fn of<'a>(kinds: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut bits = 0u8;
        for kind in kinds {
            let index = KEEP_WARM_EVENT_TYPES.iter().position(|k| *k == kind)?;
            bits |= 1 << index;
        }
        (bits != 0).then_some(Self(bits))
    }

    /// What working children wait for.
    pub(super) fn child_finish() -> Self {
        Self::of(["ChildThreadCompleted"]).expect("a keep-warm kind")
    }
}

/// The card a parked session waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ParkedCard {
    Question,
    Permission,
}

impl ParkedCard {
    const ALL: [Self; 2] = [Self::Question, Self::Permission];

    /// The event that parks a Claude Code session on this card.
    pub(crate) const fn event_type(self) -> &'static str {
        match self {
            Self::Question => "UserQuestionAsked",
            Self::Permission => "CodingAgentPermissionRequest",
        }
    }

    /// The card `event_type` parks a session on. `None` for any other event,
    /// including the Lucidos Agent's parkings.
    pub(crate) fn of_event_type(event_type: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|card| card.event_type() == event_type)
    }
}

pub use crate::engine::ports::event_wait::WaitAgent;

/// What a wait waits for. Past waits of one type give a status its odds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum WaitType {
    /// A live session parked on a card.
    Parked(ParkedCard),
    /// An event wait, or working children.
    Events(KeepWarmKinds),
}

/// What decides when a keep-alive run gives up.
#[derive(Debug, Clone, Copy)]
pub(super) enum GiveUpRule {
    /// The *ping plan*: toward the expected wake, priced by the reread cap.
    /// A parked wait gets its [`ParkedCap`].
    PingPlan,
    Off,
}

impl GiveUpRule {
    pub(super) fn of(mode: CacheKeepAliveMode) -> Self {
        match mode {
            CacheKeepAliveMode::On => Self::PingPlan,
            CacheKeepAliveMode::Off => Self::Off,
        }
    }
}

/// How long the run pings, or `None` when it pings at all under no rule.
/// [`decide`] and [`status`] both read it (I3). A parked wait follows its
/// [`ParkedCap`]: no model can estimate when a person answers.
fn plan(c: &Candidate, rule: GiveUpRule) -> Option<Plan> {
    if c.agent.wait_agent().is_none() || matches!(rule, GiveUpRule::Off) {
        return None;
    }
    let lifetime = c.cache_ttl.lifetime()?;
    let reread_cap = lifetime.rewrite_in_beats(c.cache);
    let every = c.beat_every_secs()?;
    if let Some(parked) = parked_wait(c) {
        return Some(match parked.cap {
            ParkedCap::HalfReread => Plan {
                give_up_after_secs: reread_cap / 2.0 * every,
                end: PlanEnd::HalfReread,
            },
            // Beats drift late, so a learned cap counts its pings (I6). The
            // give-up falls a window's width after the last ping is due. With
            // every ping out it is the last refresh, so a ping that lands late
            // never reopens a stopped run (I5).
            ParkedCap::Learned(cap) => {
                let last_refresh = parked.secs - c.secs_since_request.unwrap_or(0.0);
                let left = cap.pings.saturating_sub(parked.pings_sent);
                let tail = if left == 0 {
                    0.0
                } else {
                    let window = lifetime.beat_window(c.agent.beat_start());
                    f64::from(left) * every + (window.end() - window.start())
                };
                Plan {
                    give_up_after_secs: last_refresh.max(0.0) + tail,
                    end: PlanEnd::Learned(cap),
                }
            }
        });
    }
    wait_type(c)?;
    Some(plan_wait(
        reread_cap,
        every,
        c.timeout_secs,
        c.wake.as_ref(),
    ))
}

/// The pings `plan` allows at one per `every` seconds: a learned cap's own
/// count, else the beats that fit before its give-up time.
fn plan_pings(plan: Plan, every: f64) -> u32 {
    match plan.end {
        PlanEnd::Learned(cap) => cap.pings,
        _ => (plan.give_up_after_secs / every).floor() as u32,
    }
}

/// Whether a plan that ran out still waits on its one re-estimate.
fn awaits_re_estimate(c: &Candidate, plan: Plan) -> bool {
    matches!(plan.end, PlanEnd::Estimate(_))
        && c.wake
            .as_ref()
            .is_some_and(|wake| wake.asked_again != ReEstimate::Asked)
}

/// What the agent reads. It must answer without a tool call, or the turn costs
/// more than the cache it saves.
const KEEP_ALIVE_PROMPT: &str = "Cache keep-alive from the Lucidos engine. You are still \
    waiting, and nothing has arrived. Do nothing: run no command, call no tool, and send no \
    read decision. Reply with the single word: waiting.";

/// How long a copy beat may run. A beat fires by the end of its window, so a
/// copy still running a minute later has missed the cache lifetime anyway.
const KEEP_ALIVE_COPY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// A copy beat's model turns. A stray tool call then ends the copy rather than
/// paying for a second read of the whole context.
const KEEP_ALIVE_COPY_MAX_TURNS: usize = 1;

/// The in-memory guard against a second beat while the first one's request is
/// still on its way. Lost on restart, which is harmless: a beat in flight then
/// died with its session.
pub(crate) type KeepAliveBeats = Arc<std::sync::Mutex<HashMap<Uuid, std::time::Instant>>>;

/// Whether anything else has the thread right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThreadClaim {
    Free,
    Busy,
}

/// What the engine knows about one waiting thread at a tick.
#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub agent: Agent,
    pub claim: ThreadClaim,
    /// A person owes the thread an answer, so a turn would supersede the card.
    pub awaiting_user: bool,
    /// The card it waits on, when its latest parking was a question card or
    /// a Claude Code permission prompt.
    pub parked: Option<Parked>,
    /// Seconds since the newest of its live waits that watch keep-warm kinds
    /// only was armed. `None` when it holds no such wait.
    pub keep_warm_wait_secs: Option<f64>,
    /// The kinds that newest wait watches.
    pub keep_warm_kinds: KeepWarmKinds,
    pub children: ActiveChildren,
    /// The newest expected wake, while it covers the wait on events or
    /// children: the turn that stated it ended after the wait began.
    pub wake: Option<WakeEstimate>,
    /// Seconds from the wait start until the earliest keep-warm wait times out.
    pub timeout_secs: Option<f64>,
    /// Seconds since the last turn request started. `None` when it never ran.
    pub secs_since_request: Option<f64>,
    /// Seconds since this engine last beat for the thread, from the cache.
    pub secs_since_beat: Option<f64>,
    /// The TTL of its latest turn cache write.
    pub cache_ttl: CacheTtl,
    /// What the prompt cache of the model that wrote it charges.
    pub cache: CacheShares,
    /// The model that wrote it, which prices a ping and the reread.
    pub cache_model: Option<String>,
    pub cache_effort: Option<String>,
    pub beat_model: Option<String>,
    pub beat_effort: Option<String>,
    /// When the user turned the keep-alive off for this thread, while that
    /// switch holds: no real request has started since.
    pub turned_off_at: Option<DateTime<Utc>>,
    /// A trigger thread no person has written in, so nobody reads a warm cache.
    pub unattended_trigger: bool,
    pub beat_missed: bool,
    /// The odds a parked wait's first status recorded beside its cap, so a
    /// rebuild never recounts them (I8).
    pub frozen_odds: Option<CapOdds>,
}

/// The agent that runs a thread, as the keep-alive weighs it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Agent {
    /// A registered coding agent, classified by its keep-alive capabilities.
    CodingAgent {
        supports_cache_keep_alive: bool,
        supports_session_copy: bool,
    },
    /// The Lucidos Agent, with what the engine remembers of its last request.
    Lucidos(Remembered),
}

impl Agent {
    fn from_stored_backend(
        value: Option<&str>,
        registry: &crate::runtime::AgentRegistry,
    ) -> Result<(Self, lucidos_core::runtime::AgentId), sqlx::Error> {
        let id = registry
            .parse_stored(value)
            .map_err(sqlx::Error::Protocol)?;
        let caps = registry.capabilities(&id).unwrap_or_default();
        Ok((
            Self::CodingAgent {
                supports_cache_keep_alive: caps.supports_cache_keep_alive,
                supports_session_copy: caps.supports_session_copy,
            },
            id,
        ))
    }

    fn beat_start(self) -> BeatStart {
        match self {
            Self::Lucidos(_) => BeatStart::Direct,
            Self::CodingAgent { .. } => BeatStart::Cold,
        }
    }

    fn wait_agent(self) -> Option<WaitAgent> {
        match self {
            Self::CodingAgent {
                supports_cache_keep_alive: true,
                ..
            } => Some(WaitAgent::CodingAgent),
            Self::Lucidos(_) => Some(WaitAgent::Lucidos),
            Self::CodingAgent {
                supports_cache_keep_alive: false,
                ..
            } => None,
        }
    }
}

/// A turn parked on a card. It blocks on the engine's reply, so the beat goes
/// beside it: a copy of a Claude Code session, or a Lucidos Agent prefill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Parked {
    pub card: ParkedCard,
    /// Seconds since the turn request that asked started. The turn never
    /// idles while parked, so the wait's clock starts there.
    pub secs: f64,
    /// The pings this wait has sent: copy or prefill beats since the ask.
    pub pings_sent: u32,
    /// The engine remembers what the session's spawn appended. Without it a
    /// copy misses the session's cached prefix. Only Claude Code reads it.
    pub copy_ready: bool,
    pub cap: ParkedCap,
}

/// What caps a parked wait's pings. It is resolved at the wait's first status
/// and read back from the statuses after, so a history rebuild never moves a
/// running wait (I5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ParkedCap {
    /// Below the learning floor: half the reread cap.
    HalfReread,
    Learned(LearnedCap),
}

/// The `kind` of each cap source a parked plan reports, as a status stores
/// it. [`ParkedCap::of_source`] accepts exactly these.
const PARKED_CAP_KINDS: [&str; 2] = ["half_reread", "learned"];

/// One beat's call: a call may record several capture frames.
const BEAT_CALL: &str = "COALESCE(e.payload->>'api_call_id', e.id::text)";

impl ParkedCap {
    /// The cap a status recorded, or `None` for a source no parked plan has.
    fn of_source(source: CapSource) -> Option<Self> {
        match source {
            CapSource::HalfReread => Some(Self::HalfReread),
            CapSource::Learned {
                pings,
                samples,
                from_hour,
                to_hour,
                utc_offset_mins,
            } => Some(Self::Learned(LearnedCap {
                pings,
                samples,
                hours: HourWindow {
                    from: from_hour,
                    to: to_hour,
                },
                utc_offset_mins,
            })),
            CapSource::RereadCap | CapSource::Timeout | CapSource::Estimate { .. } => None,
        }
    }
}

/// The thread's active child threads, as the keep-alive weighs them. An active
/// child is `running` or `waiting_for_user_answer`, and not `no-wake`. Only a
/// `running` one works.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ActiveChildren {
    None,
    /// Every active child waits on a question, permission or plan approval card.
    AllAwaitingUser,
    /// At least one active child is working. The wait began when the agent
    /// last went idle for real, this many seconds ago.
    Working {
        wait_secs: f64,
    },
    /// Only `no-wake` children work. None of them would wake the thread.
    OnlyNoWake,
}

/// The selection's verdict.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Beat {
    /// Beat now, by this route.
    Send(BeatRoute),
    Skip(SkipReason),
}

/// How a beat reaches the session's cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BeatRoute {
    /// Resume the idle session with the hidden prompt.
    Resume,
    /// Ask a copy of the parked session, which reads the same cached prefix.
    /// The parked session itself never hears of it (ADR 0082).
    SessionCopy,
    /// Send the Lucidos Agent's last request again, with no output.
    Prefill(PrefillCut),
}

/// Which cut of the remembered request a prefill beat sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PrefillCut {
    /// The stable prefix, which the next turn sends again.
    Stable,
    /// The whole request, which the answer to its own card extends.
    Whole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SkipReason {
    UnsupportedAgent,
    /// The `cache_keep_alive_mode` preference is `off`.
    Disabled,
    Busy,
    /// A person owes an answer, and no live session holds the thread.
    AwaitingUser,
    /// Parked, but a copy would miss the cache: no appended prompt is known.
    NoCopyPrompt,
    ChildrenAwaitingUser,
    OnlyNoWakeChildren,
    NothingToWaitFor,
    PastCutOff,
    /// The plan ran out with no wake, and its one re-estimate is due or under
    /// way.
    PlanRanOut,
    /// The expected wake lies past what pings may cost.
    WakePastCap,
    NoRequestYet,
    OutsideWindow,
    BeatInFlight,
    /// The user turned the keep-alive off for this thread.
    TurnedOff,
    /// The provider cannot prefill the thread's last request.
    UncacheableProvider,
    /// A failed ping paused this provider until the engine restarts.
    ProviderPaused,
    /// The provider's recent beats kept missing, so its beats pause.
    PingsPaused,
    /// The remembered request outlived its cache, so a beat would write.
    CacheExpired,
    /// The engine remembers no request for the thread since it restarted.
    Restarted,
    /// A trigger thread no person has written in.
    UnattendedTrigger,
    /// No evidence says how long the thread's cache lives, so no beat can be
    /// timed.
    UnknownTtl,
    ModelChanged,
    BeatMissed,
}

/// Decide one thread's beat. Pure, so every condition and boundary is
/// table-tested (I5).
pub(super) fn decide(c: &Candidate, rule: GiveUpRule) -> Beat {
    use SkipReason::*;
    if c.unattended_trigger && c.agent.wait_agent().is_some() {
        return Beat::Skip(UnattendedTrigger);
    }
    let route = match route(c) {
        Ok(route) => route,
        Err(reason) => return Beat::Skip(reason),
    };
    let waiting_secs = match waiting_secs(c) {
        Ok(secs) => secs,
        Err(reason) => return Beat::Skip(reason),
    };
    if c.turned_off_at.is_some() {
        return Beat::Skip(TurnedOff);
    }
    if c.beat_missed {
        return Beat::Skip(BeatMissed);
    }
    let Some(lifetime) = c.cache_ttl.lifetime() else {
        return Beat::Skip(UnknownTtl);
    };
    let Some(plan) = plan(c, rule) else {
        return Beat::Skip(Disabled);
    };
    if model_changed(c) {
        return Beat::Skip(ModelChanged);
    }
    if matches!(plan.end, PlanEnd::WakePastCap(_)) {
        return Beat::Skip(WakePastCap);
    }
    if waiting_secs > plan.give_up_after_secs {
        return Beat::Skip(if awaits_re_estimate(c, plan) {
            PlanRanOut
        } else {
            PastCutOff
        });
    }
    if let Some(reason) = forgotten(c) {
        return Beat::Skip(reason);
    }
    let Some(secs) = c.secs_since_request else {
        return Beat::Skip(NoRequestYet);
    };
    let window = lifetime.beat_window(c.agent.beat_start());
    if !window.contains(&secs) {
        return Beat::Skip(OutsideWindow);
    }
    if c.secs_since_beat.is_some_and(|s| s < *window.start()) {
        return Beat::Skip(BeatInFlight);
    }
    Beat::Send(route)
}

/// How a beat would reach the thread's cache, or why none can now.
fn route(c: &Candidate) -> Result<BeatRoute, SkipReason> {
    use SkipReason::*;
    let parked_on_question = matches!(
        c.parked,
        Some(Parked {
            card: ParkedCard::Question,
            ..
        })
    );
    match (c.agent, c.claim, c.awaiting_user, c.parked) {
        (
            Agent::CodingAgent {
                supports_cache_keep_alive: false,
                ..
            },
            ..,
        ) => Err(UnsupportedAgent),
        (
            Agent::CodingAgent {
                supports_cache_keep_alive: true,
                supports_session_copy,
            },
            ThreadClaim::Busy,
            true,
            Some(parked),
        ) if !supports_session_copy || !parked.copy_ready => Err(NoCopyPrompt),
        (
            Agent::CodingAgent {
                supports_cache_keep_alive: true,
                supports_session_copy: true,
            },
            ThreadClaim::Busy,
            true,
            Some(_),
        ) => Ok(BeatRoute::SessionCopy),
        (Agent::Lucidos(_), ThreadClaim::Busy, true, _) if parked_on_question => {
            Ok(BeatRoute::Prefill(PrefillCut::Whole))
        }
        (_, ThreadClaim::Busy, _, _) => Err(Busy),
        (_, ThreadClaim::Free, true, _) => Err(AwaitingUser),
        (
            Agent::CodingAgent {
                supports_cache_keep_alive: true,
                ..
            },
            ThreadClaim::Free,
            false,
            _,
        ) => Ok(BeatRoute::Resume),
        (Agent::Lucidos(_), ThreadClaim::Free, false, _) => {
            Ok(BeatRoute::Prefill(PrefillCut::Stable))
        }
    }
}

/// Why a Lucidos Agent thread has no request to beat with.
fn forgotten(c: &Candidate) -> Option<SkipReason> {
    match c.agent {
        Agent::Lucidos(Remembered::Uncacheable) => Some(SkipReason::UncacheableProvider),
        Agent::Lucidos(Remembered::ProviderPaused) => Some(SkipReason::ProviderPaused),
        Agent::Lucidos(Remembered::Paused { .. }) => Some(SkipReason::PingsPaused),
        Agent::Lucidos(Remembered::Missed) => Some(SkipReason::BeatMissed),
        Agent::Lucidos(Remembered::Expired) => Some(SkipReason::CacheExpired),
        Agent::Lucidos(Remembered::GaveUp) => Some(SkipReason::PastCutOff),
        Agent::Lucidos(Remembered::Nothing) => Some(SkipReason::Restarted),
        Agent::Lucidos(Remembered::Pair) | Agent::CodingAgent { .. } => None,
    }
}

/// What [`forgotten`] skips for, as the status says it, and whether the
/// reason covers the whole provider rather than this thread.
fn forgotten_status(remembered: Remembered) -> Option<(CacheKeepAliveStatus, bool)> {
    use CacheKeepAliveNotKeptReason as Reason;
    let not_kept = CacheKeepAliveStatus::not_kept;
    Some(match remembered {
        Remembered::Pair => return None,
        Remembered::Uncacheable => (not_kept(Reason::UncacheableProvider), true),
        Remembered::ProviderPaused => (not_kept(Reason::ProviderPaused), true),
        Remembered::Paused { until } => (CacheKeepAliveStatus::pings_paused(until), true),
        Remembered::Missed => (not_kept(Reason::BeatMissed), false),
        Remembered::Expired => (not_kept(Reason::CacheExpired), false),
        Remembered::GaveUp => (not_kept(Reason::PastGiveUpTime), false),
        Remembered::Nothing => (not_kept(Reason::Restarted), false),
    })
}

fn model_changed(c: &Candidate) -> bool {
    forgotten(c).is_none() && !c.cache_matches(c.beat_model.as_deref(), c.beat_effort.as_deref())
}

impl Candidate {
    fn cache_matches(&self, model: Option<&str>, effort: Option<&str>) -> bool {
        self.cache_model.as_deref() == model && self.cache_effort.as_deref() == effort
    }
}

/// The wait the keep-alive measures: how long it has run and its type, or why
/// the thread waits for nothing worth keeping warm.
fn measured_wait(c: &Candidate) -> Result<(f64, WaitType), SkipReason> {
    if let Some(parked) = parked_wait(c) {
        return Ok((parked.secs, WaitType::Parked(parked.card)));
    }
    // A person owes an answer on a card no session is parked beside. A wait
    // on events or children is not what the thread does now.
    if c.awaiting_user {
        return Err(SkipReason::AwaitingUser);
    }
    let events = WaitType::Events(c.keep_warm_kinds);
    let children = WaitType::Events(KeepWarmKinds::child_finish());
    // The most recent start wins: a fresh wait keeps a thread warm even when
    // its children have run for hours.
    match (c.keep_warm_wait_secs, c.children) {
        (Some(a), ActiveChildren::Working { wait_secs: b }) if b < a => Ok((b, children)),
        (Some(a), _) => Ok((a, events)),
        (None, ActiveChildren::Working { wait_secs }) => Ok((wait_secs, children)),
        (None, ActiveChildren::AllAwaitingUser) => Err(SkipReason::ChildrenAwaitingUser),
        (None, ActiveChildren::OnlyNoWake) => Err(SkipReason::OnlyNoWakeChildren),
        (None, ActiveChildren::None) => Err(SkipReason::NothingToWaitFor),
    }
}

/// The card the thread is parked on, while a person owes it an answer.
fn parked_wait(c: &Candidate) -> Option<Parked> {
    c.parked.filter(|_| c.awaiting_user)
}

fn waiting_secs(c: &Candidate) -> Result<f64, SkipReason> {
    measured_wait(c).map(|(secs, _)| secs)
}

pub(super) fn wait_type(c: &Candidate) -> Option<WaitType> {
    measured_wait(c).ok().map(|(_, wait_type)| wait_type)
}

impl Candidate {
    /// The seconds between two beats. `None` for an unknown TTL.
    fn beat_every_secs(&self) -> Option<f64> {
        let lifetime = self.cache_ttl.lifetime()?;
        Some(lifetime.beat_every_secs(self.agent.beat_start()))
    }
}

/// When the times [`status`] reports began, as the database stamped them. The
/// ages in [`Candidate`] drift by a few milliseconds per tick, so a status built
/// from them would change on every tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Anchors {
    /// When the newest keep-warm wait was armed.
    pub keep_warm_armed_at: Option<DateTime<Utc>>,
    /// When the agent last went idle for real.
    pub idle_at: Option<DateTime<Utc>>,
    /// When the wait on working children began.
    pub children_wait_began_at: Option<DateTime<Utc>>,
    /// When the last turn request started.
    pub request_started_at: Option<DateTime<Utc>>,
    /// When the last turn request started, ignoring copy beats. A parked wait
    /// began there.
    pub turn_started_at: Option<DateTime<Utc>>,
}

/// What the current keep-alive run has spent, read from persisted events, and
/// what its context costs to ping and to reread.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Spent {
    pub beats: u32,
    pub cost_usd: f64,
    /// The context of the session's last turn request.
    pub context_tokens: u64,
    pub ping_usd: Option<f64>,
    pub reread_usd: Option<f64>,
}

impl Spent {
    /// Price the context at `model`, the writer of the last cache entry, on a
    /// cache of `ttl`. An empty context or an unknown model has no price, and
    /// an unknown TTL no reread price.
    fn priced(self, model: Option<&str>, ttl: CacheTtl) -> Self {
        let tokens = Some(self.context_tokens).filter(|tokens| *tokens > 0);
        Self {
            ping_usd: tokens.and_then(|tokens| ping_usd(tokens, model?)),
            reread_usd: tokens.and_then(|tokens| reread_usd(tokens, model?, ttl.lifetime()?)),
            ..self
        }
    }
}

/// The *cache keep-alive status* of one thread, for the tick's card and the
/// cache-warm line alike. Pure, and it reads the same inputs as [`decide`], so
/// the two agree on every candidate (I1). A thread claim changes it only for a
/// parked session, whose beat runs beside its turn: [`sync_status`] leaves
/// every other busy thread's status alone. `history` gives a warming, stopped
/// or turned-off run its [`CapOdds`], whatever the rule.
pub(super) fn status(
    c: &Candidate,
    rule: GiveUpRule,
    history: &WaitDurations,
    at: &Anchors,
    spent: Spent,
) -> CacheKeepAliveStatus {
    use CacheKeepAliveNotKeptReason as Reason;
    let not_kept = CacheKeepAliveStatus::not_kept;
    match c.agent {
        Agent::CodingAgent {
            supports_cache_keep_alive: false,
            ..
        } => return not_kept(Reason::UnsupportedAgent),
        Agent::CodingAgent {
            supports_cache_keep_alive: true,
            ..
        }
        | Agent::Lucidos(_) => {}
    }
    if matches!(rule, GiveUpRule::Off) {
        return not_kept(Reason::Off);
    }
    if c.unattended_trigger {
        return not_kept(Reason::UnattendedTrigger);
    }
    let turned_off = c.turned_off_at.map(|at| {
        let math = run_math(c, rule, history);
        CacheKeepAliveStatus::TurnedOff {
            at,
            beats: spent.beats,
            cost_usd: spent.cost_usd,
            context_tokens: spent.context_tokens,
            ping_usd: spent.ping_usd,
            reread_usd: spent.reread_usd,
            beat_every_secs: math.beat_every_secs,
            odds: math.odds,
            cap_source: math.cap_source,
        }
    });
    let waiting_secs = match waiting_secs(c) {
        Ok(secs) => secs,
        Err(SkipReason::ChildrenAwaitingUser) => return not_kept(Reason::ChildrenAwaitingUser),
        Err(SkipReason::OnlyNoWakeChildren) => return not_kept(Reason::NoWakeChildren),
        Err(_) => return turned_off.unwrap_or(not_kept(Reason::NothingPending)),
    };
    if let Some(turned_off) = turned_off {
        return turned_off;
    }
    if c.beat_missed {
        return not_kept(Reason::BeatMissed);
    }
    let Some(beat_every_secs) = c.beat_every_secs() else {
        return not_kept(Reason::UnknownTtl);
    };
    let (Some(wait_began), Some(since), Some(plan)) =
        (wait_began_at(c, at), run_began_at(c, at), plan(c, rule))
    else {
        return not_kept(Reason::NothingPending);
    };
    if model_changed(c) {
        return not_kept(Reason::ModelChanged);
    }
    let wake_past_cap = matches!(plan.end, PlanEnd::WakePastCap(_));
    let cap_source = plan.end.cap_source();
    // A plan awaiting its re-estimate still warms: the next estimate either
    // extends this run or stops it.
    let past_budget =
        wake_past_cap || (waiting_secs > plan.give_up_after_secs && !awaits_re_estimate(c, plan));
    if parked_wait(c).is_some_and(|parked| !beside_the_turn(c, parked, past_budget)) {
        return not_kept(Reason::Restarted);
    }
    let give_up_at = wait_began + secs_duration(plan.give_up_after_secs);
    if past_budget && spent.beats > 0 {
        let math = run_math(c, rule, history);
        return CacheKeepAliveStatus::Stopped {
            at: give_up_at,
            beats: spent.beats,
            cost_usd: spent.cost_usd,
            context_tokens: spent.context_tokens,
            ping_usd: spent.ping_usd,
            reread_usd: spent.reread_usd,
            beat_every_secs: math.beat_every_secs,
            odds: math.odds,
            cap_source: math.cap_source,
        };
    }
    // A provider-wide reason holds either way. Past a budget under one beat,
    // or a plan of none, no ping was ever due, whatever the thread's own
    // memory says.
    if let Agent::Lucidos(remembered) = c.agent {
        if let Some((status, provider_wide)) = forgotten_status(remembered) {
            if provider_wide
                || !past_budget
                || (!wake_past_cap && plan_pings(plan, beat_every_secs) >= 1)
            {
                return with_cap_source(status, cap_source);
            }
        }
    }
    if wake_past_cap {
        return CacheKeepAliveStatus::past_cap(Reason::WakePastRereadCap, cap_source);
    }
    if past_budget {
        return CacheKeepAliveStatus::past_cap(Reason::PastGiveUpTime, cap_source);
    }
    let window_start = secs_duration(beat_every_secs);
    // The run counts its pings from its own start, and history from the wait's.
    // A learned cap is a count already.
    let run_secs = (give_up_at - since).num_milliseconds().max(0) as f64 / 1000.0;
    let budget_beats = match plan.end {
        PlanEnd::Learned(cap) => cap.pings,
        _ => (run_secs / beat_every_secs).floor() as u32,
    };
    CacheKeepAliveStatus::Warming {
        since,
        beats: spent.beats,
        budget_beats,
        beat_every_secs: beat_every_secs as u32,
        cost_usd: spent.cost_usd,
        context_tokens: spent.context_tokens,
        next_beat_at: at.request_started_at.map(|t| t + window_start),
        give_up_at,
        ping_usd: spent.ping_usd,
        reread_usd: spent.reread_usd,
        odds: cap_odds(c, history, plan),
        expected_wake: c.wake.as_ref().map(|wake| wake.shown),
        cap_source: Some(cap_source),
    }
}

/// `status` with the cap source that set its give-up time, when it is a
/// give-up the plan set. Any other status names no cap.
fn with_cap_source(status: CacheKeepAliveStatus, source: CapSource) -> CacheKeepAliveStatus {
    use CacheKeepAliveNotKeptReason as Reason;
    match status {
        CacheKeepAliveStatus::NotKept {
            reason: reason @ (Reason::PastGiveUpTime | Reason::WakePastRereadCap),
            ..
        } => CacheKeepAliveStatus::past_cap(reason, source),
        status => status,
    }
}

fn secs_duration(secs: f64) -> chrono::Duration {
    chrono::Duration::milliseconds((secs * 1000.0).round() as i64)
}

/// The ping interval, cap odds and cap source a closed run reports, so its
/// math table reads alike from the first ping on.
struct RunMath {
    /// Absent for an unknown TTL.
    beat_every_secs: Option<u32>,
    /// Past waits counted against the plan's pings. Absent for a rule that
    /// sets no plan, or an unknown TTL.
    odds: Option<CapOdds>,
    /// Absent like `odds`.
    cap_source: Option<CapSource>,
}

fn run_math(c: &Candidate, rule: GiveUpRule, history: &WaitDurations) -> RunMath {
    let plan = plan(c, rule);
    RunMath {
        beat_every_secs: c.beat_every_secs().map(|secs| secs as u32),
        odds: plan.and_then(|plan| cap_odds(c, history, plan)),
        cap_source: plan.map(|plan| plan.end.cap_source()),
    }
}

/// The longest cap a status counts odds for. Only a near-free cache read
/// prices a budget past it, and its odds would be one slot per ping.
const MOST_PINGS_WITH_ODDS: u32 = 1000;

/// How past waits like `c`'s ended against the pings `plan` allows. A learned
/// cap counts the hours that set it, so its odds explain it (I8). Once a
/// parked wait's status recorded them, they stay as recorded.
fn cap_odds(c: &Candidate, history: &WaitDurations, plan: Plan) -> Option<CapOdds> {
    if let (PlanEnd::Learned(_) | PlanEnd::HalfReread, Some(odds)) = (plan.end, &c.frozen_odds) {
        return Some(odds.clone());
    }
    let every = c.beat_every_secs()?;
    let cap = plan_pings(plan, every);
    if cap > MOST_PINGS_WITH_ODDS {
        return None;
    }
    let hours = match plan.end {
        PlanEnd::Learned(learned) => Some(learned.hours),
        _ => None,
    };
    history.odds(c.agent.wait_agent()?, wait_type(c)?, every, cap, hours)
}

/// Whether a beat can reach the cache beside a parked turn: Claude Code needs
/// the remembered spawn prompt for its copy, and the Lucidos Agent a remembered
/// request.
fn beside_the_turn(c: &Candidate, parked: Parked, past_budget: bool) -> bool {
    c.claim == ThreadClaim::Busy
        && match c.agent {
            Agent::CodingAgent {
                supports_cache_keep_alive: true,
                supports_session_copy: true,
            } => parked.copy_ready,
            // A restart loses the pair; a stopped run keeps its give-up cause.
            Agent::Lucidos(remembered) => past_budget || remembered != Remembered::Nothing,
            Agent::CodingAgent { .. } => false,
        }
}

/// When the wait [`waiting_secs`] measures began: the later start wins there,
/// so it wins here. A parked wait began with the turn request that asked.
fn wait_began_at(c: &Candidate, at: &Anchors) -> Option<DateTime<Utc>> {
    if parked_wait(c).is_some() {
        return at.turn_started_at;
    }
    match (c.keep_warm_wait_secs, c.children) {
        (Some(_), ActiveChildren::Working { .. }) => {
            at.keep_warm_armed_at.max(at.children_wait_began_at)
        }
        (Some(_), _) => at.keep_warm_armed_at,
        (None, ActiveChildren::Working { .. }) => at.children_wait_began_at,
        (None, _) => None,
    }
}

/// When the keep-alive run began: the wait start, or the agent's last real idle
/// when that came later. It names the run and dates its spend. A real turn
/// mid-wait so opens a new run, while the give-up time stays dated from
/// [`wait_began_at`].
fn run_began_at(c: &Candidate, at: &Anchors) -> Option<DateTime<Utc>> {
    let wait = wait_began_at(c, at)?;
    Some(at.idle_at.map_or(wait, |idle| wait.max(idle)))
}

/// What rewriting `tokens` to a cache of `lifetime` costs at `model`'s list
/// price today. `None` for an unpriced model.
pub(super) fn reread_usd(tokens: u64, model: &str, lifetime: CacheLifetime) -> Option<f64> {
    let tokens = u32::try_from(tokens).unwrap_or(u32::MAX);
    let part = |of: CacheLifetime| (lifetime == of).then_some(tokens);
    list_price(
        crate::engine::ApiUsage {
            input_tokens: tokens,
            cache_creation_tokens: tokens,
            cache_creation_30m_tokens: part(CacheLifetime::ThirtyMinutes),
            cache_creation_1h_tokens: part(CacheLifetime::OneHour),
            cache_creation_12h_tokens: part(CacheLifetime::TwelveHours),
            ..Default::default()
        },
        model,
    )
}

/// What one ping costs at `model`'s list price today: a cache read of
/// `tokens`. `None` for an unpriced model.
pub(super) fn ping_usd(tokens: u64, model: &str) -> Option<f64> {
    let tokens = u32::try_from(tokens).unwrap_or(u32::MAX);
    list_price(
        crate::engine::ApiUsage {
            input_tokens: tokens,
            cache_read_tokens: tokens,
            ..Default::default()
        },
        model,
    )
}

fn list_price(usage: crate::engine::ApiUsage, model: &str) -> Option<f64> {
    usage
        .usd_on(model, chrono::Local::now().date_naive())
        .map(round_usd)
}

/// A thread's live waits that watch keep-warm kinds only, as the keep-alive
/// reads them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct KeepWarmWait {
    /// When the newest was armed.
    pub armed_at: DateTime<Utc>,
    /// What the newest watches.
    pub kinds: KeepWarmKinds,
    /// When the earliest times out, which wakes the thread.
    pub expires_at: DateTime<Utc>,
}

/// The keep-warm waits among `waits`, or `None` when none watches keep-warm
/// kinds only.
pub(super) fn newest_keep_warm_wait<'a>(
    waits: impl IntoIterator<Item = &'a LiveWait>,
) -> Option<KeepWarmWait> {
    let kept: Vec<(&LiveWait, KeepWarmKinds)> = waits
        .into_iter()
        .filter_map(|w| {
            Some((
                w,
                KeepWarmKinds::of(w.on.iter().map(|s| s.event_type.as_str()))?,
            ))
        })
        .collect();
    let (newest, kinds) = kept.iter().max_by_key(|(w, _)| w.armed_at)?;
    Some(KeepWarmWait {
        armed_at: newest.armed_at,
        kinds: *kinds,
        expires_at: kept.iter().map(|(w, _)| w.expires_at).min()?,
    })
}

/// Each thread's keep-warm waits, from a snapshot of the live waits.
fn newest_keep_warm_waits(snapshot: &[LiveWait]) -> HashMap<Uuid, KeepWarmWait> {
    let mut by_thread: HashMap<Uuid, Vec<&LiveWait>> = HashMap::new();
    for wait in snapshot {
        by_thread.entry(wait.thread_id).or_default().push(wait);
    }
    by_thread
        .into_iter()
        .filter_map(|(thread_id, waits)| Some((thread_id, newest_keep_warm_wait(waits)?)))
        .collect()
}

/// One thread's row, as the tick reads it.
#[derive(sqlx::FromRow)]
struct CandidateRow {
    thread_id: Uuid,
    is_coding_agent: bool,
    coding_agent: Option<String>,
    awaiting_user: bool,
    has_active_children: bool,
    has_working_children: bool,
    has_no_wake_working_children: bool,
    /// The event of its latest parking, when it waits on the user, and when
    /// it was written.
    parked_by: Option<String>,
    parked_at: Option<DateTime<Utc>>,
    /// The cap source and odds of the first status written since that
    /// parking which names a parked cap. An `ended` status closed an earlier
    /// run, so it never counts.
    frozen_cap: Option<sqlx::types::Json<CapSource>>,
    frozen_odds: Option<sqlx::types::Json<CapOdds>>,
    /// The beats sent since that parking.
    pings_sent: i64,
    /// Since the last refresh: a turn request or a copy beat.
    secs_since_request: Option<f64>,
    request_started_at: Option<DateTime<Utc>>,
    turn_started_at: Option<DateTime<Utc>>,
    secs_since_turn_request: Option<f64>,
    idle_at: Option<DateTime<Utc>>,
    /// When its wait on working children began, after its last real idle.
    children_wait_began_at: Option<DateTime<Utc>>,
    secs_since_children_wait: Option<f64>,
    /// The usage block of its latest turn cache write.
    last_write_usage: Option<sqlx::types::Json<WriteSplit>>,
    last_write_model: Option<String>,
    last_write_effort: Option<String>,
    missed_beat: Option<sqlx::types::Json<MissedBeat>>,
    stored_status: Option<sqlx::types::Json<CacheKeepAliveStatus>>,
    /// When the user turned the keep-alive off, while that switch holds.
    turned_off_at: Option<DateTime<Utc>>,
    unattended_trigger: bool,
    /// The newest `WakeExpected`: when it was stated, what it says, and when
    /// the turn that stated it ended. `None` while that turn runs.
    wake_stated_at: Option<DateTime<Utc>>,
    wake: Option<sqlx::types::Json<StatedWake>>,
    wake_turn_ended_at: Option<DateTime<Utc>>,
}

/// What a `WakeExpected` says, as the plan reads it.
#[derive(serde::Deserialize)]
struct StatedWake {
    at: DateTime<Utc>,
    #[serde(default)]
    distribution: Vec<crate::engine::thread_events::WakeBucket>,
    source: crate::engine::thread_events::WakeSource,
}

#[derive(serde::Deserialize)]
struct MissedBeat {
    model: Option<String>,
    route: String,
    read: u64,
    input: u64,
}

fn log_missed_beat(thread_id: Uuid, route: &str, model: Option<&str>, read: u64, input: u64) {
    crate::log_legacy!(
        "[KeepAlive] Missed cache: thread={thread_id} route={route} model={} read={read} input={input}",
        model.unwrap_or("unknown")
    );
}

impl CandidateRow {
    fn cache_ttl(&self) -> CacheTtl {
        self.last_write_usage
            .map_or(CacheTtl::Unknown, |usage| CacheTtl::of_write(usage.0))
    }

    /// The prompt cache prices of the model that wrote the latest cache entry.
    /// A session with no write yet, or an unpriced model, gets the standard
    /// shares.
    fn cache(&self) -> CacheShares {
        cache_shares_of(self.last_write_model.as_deref().unwrap_or_default())
    }

    /// The card its session is parked on. `None` when its latest parking was
    /// not a Claude Code one.
    fn parked_card(&self) -> Option<ParkedCard> {
        ParkedCard::of_event_type(self.parked_by.as_deref()?)
    }

    /// The cap of `agent`'s wait on `card`: the one a status of this wait
    /// recorded, else the one `history` learned for the ask's hour, else half
    /// the reread cap.
    fn parked_cap(&self, agent: Agent, card: ParkedCard, history: &WaitDurations) -> ParkedCap {
        if let Some(frozen) = self
            .frozen_cap
            .as_ref()
            .and_then(|source| ParkedCap::of_source(source.0))
        {
            return frozen;
        }
        let learned = || {
            let lifetime = self.cache_ttl().lifetime()?;
            history.learned_cap(
                agent.wait_agent()?,
                card,
                self.parked_at?,
                lifetime.beat_every_secs(agent.beat_start()),
                lifetime.rewrite_in_beats(self.cache()),
            )
        };
        learned().map_or(ParkedCap::HalfReread, ParkedCap::Learned)
    }

    /// The database stamps the status reports its times from.
    fn anchors(&self, wait: Option<KeepWarmWait>) -> Anchors {
        Anchors {
            keep_warm_armed_at: wait.map(|w| w.armed_at),
            idle_at: self.idle_at,
            children_wait_began_at: self.children_wait_began_at,
            request_started_at: self.request_started_at,
            turn_started_at: self.turn_started_at,
        }
    }

    /// The newest expected wake, timed from `wait_began`. One whose turn ended
    /// before the wait began was stated for an earlier wait, so it says
    /// nothing of this one.
    fn wake_estimate(
        &self,
        wait_began: DateTime<Utc>,
        asked_again: ReEstimate,
    ) -> Option<WakeEstimate> {
        let (stated_at, wake) = (self.wake_stated_at?, self.wake.as_ref()?);
        if self
            .wake_turn_ended_at
            .is_some_and(|ended| ended < wait_began)
        {
            return None;
        }
        Some(WakeEstimate::new(
            stated_at,
            wake.at,
            &wake.distribution,
            wake.source,
            wait_began,
            asked_again,
        ))
    }

    fn active_children(&self) -> ActiveChildren {
        match (
            self.has_active_children,
            self.has_working_children,
            self.secs_since_children_wait,
        ) {
            (false, _, _) if self.has_no_wake_working_children => ActiveChildren::OnlyNoWake,
            (false, _, _) => ActiveChildren::None,
            (true, false, _) => ActiveChildren::AllAwaitingUser,
            (true, true, Some(wait_secs)) => ActiveChildren::Working { wait_secs },
            // The agent never went idle for real, so no wait began.
            (true, true, None) => ActiveChildren::None,
        }
    }
}

/// True for a trigger thread no person has written in: the summary aliased
/// `alias` names a trigger, and no human message reached the thread.
pub(super) fn unattended_trigger_sql(alias: &str) -> String {
    format!(
        "({alias}.trigger_id IS NOT NULL \
          AND NOT EXISTS (SELECT 1 FROM events m \
                           WHERE m.thread_id = {alias}.thread_id \
                             AND m.event_type = 'MessageReceived' \
                             AND COALESCE(m.payload->>'mode', 'human') = 'human'))"
    )
}

/// Every thread that holds a live wait or active children, and every
/// cache-eligible thread parked on the user, with what the selection reads. Ages of
/// database rows are computed in SQL (ADR 0053).
///
/// - The latest real idle is the latest `CodingAgentIdled` no keep-alive turn
///   wrote, or for a Lucidos Agent thread its latest `ResponseGenerated`. A
///   prefill beat writes neither. [`read_candidates`] binds the reason.
/// - A wait on children began at the first real idle after the newest working
///   child was spawned. A later real turn moves the run start, never this.
/// - The last refresh is [`last_cache_refresh_started_sql`], the one
///   definition the cache-warm line shares.
/// - Only a real request re-arms the per-thread switch or a missed beat.
/// - The newest expected wake comes with the end of the turn that stated it,
///   the first real idle after it.
/// - A parked wait's frozen cap and odds come from the first status after
///   the parking that names a parked cap, by sequence rather than clock. Its
///   pings are the beats since the parking.
/// - The TTL and the model come from the latest capture of the session's own
///   that wrote to the cache. A cache hit keeps an entry's lifetime, and a
///   sub-agent may run on another TTL or model. A Codex thread never writes
///   one, so it skips the look-up rather than scan its whole history.
fn candidates_sql() -> String {
    let turn_started = last_turn_started_sql("ts.thread_id");
    let refresh_started = last_cache_refresh_started_sql("ts.thread_id");
    let real_request_started = last_real_request_started_sql("ts.thread_id");
    let held = held_context_sql(
        "e.payload->'usage'->>'cache_read_tokens'",
        "e.payload->'usage'->>'input_tokens'",
    );
    let beat_purpose = crate::engine::ContextPurpose::CacheKeepAlive.wire();
    let capture_started = crate::engine::session_capture_sql::CAPTURE_STARTED;
    // A handed-off session is ending, so there is no cache worth keeping. The
    // `handed_off` CTE computes that set once per query.
    let handed_off = crate::engine::handoff_sql::pending_handoff_threads_sql();
    let handoff_pending = "ts.thread_id IN (SELECT thread_id FROM handed_off)";
    let in_session =
        crate::engine::session_scope::in_current_session_sql("ts.thread_id", "e.sequence");
    let unattended_trigger = unattended_trigger_sql("ts");
    let unprompted = crate::engine::handoff_sql::unprompted_handoff_threads_sql();
    let working_child = format!(
        "(c.status = $4 OR (c.status = {} AND c.thread_id IN (SELECT thread_id FROM unprompted)))",
        ThreadStatus::Idle.sql_literal(),
    );
    format!(
        r#"
WITH handed_off AS MATERIALIZED ({handed_off}),
     unprompted AS MATERIALIZED ({unprompted})
SELECT ts.thread_id,
       ts.is_coding_agent,
       ts.coding_agent,
       ts.status = $3 AS awaiting_user,
       p.event_type AS parked_by,
       p.created AS parked_at,
       f.cap_source AS frozen_cap,
       f.odds AS frozen_odds,
       COALESCE(pc.pings, 0) AS pings_sent,
       EXISTS (SELECT 1 FROM thread_summaries c
                WHERE c.parent_thread_id = ts.thread_id
                  AND c.wake_mode IS DISTINCT FROM $6
                  AND (c.status = $3 OR {working_child})) AS has_active_children,
       EXISTS (SELECT 1 FROM thread_summaries c
                WHERE c.parent_thread_id = ts.thread_id
                  AND c.wake_mode IS DISTINCT FROM $6
                  AND {working_child}) AS has_working_children,
       EXISTS (SELECT 1 FROM thread_summaries c
                WHERE c.parent_thread_id = ts.thread_id
                  AND c.wake_mode = $6
                  AND {working_child}) AS has_no_wake_working_children,
       EXTRACT(EPOCH FROM now() - r.refresh_started)::float8 AS secs_since_request,
       r.refresh_started AS request_started_at,
       r.turn_started AS turn_started_at,
       EXTRACT(EPOCH FROM now() - r.turn_started)::float8 AS secs_since_turn_request,
       i.created AS idle_at,
       k.began AS children_wait_began_at,
       EXTRACT(EPOCH FROM now() - k.began)::float8 AS secs_since_children_wait,
       w.usage AS last_write_usage,
       w.model AS last_write_model,
       w.effort AS last_write_effort,
       CASE WHEN b.sequence IS NOT NULL
            THEN jsonb_build_object(
                 'model', b.payload->>'model',
                 'route', CASE WHEN b.payload->>'purpose' = '{beat_purpose}'
                               THEN CASE WHEN ts.is_coding_agent THEN 'session-copy' ELSE 'prefill' END
                               ELSE 'resume' END,
                 'read', COALESCE((b.payload->'usage'->>'cache_read_tokens')::bigint, 0),
                 'input', COALESCE((b.payload->'usage'->>'input_tokens')::bigint, 0))
            END AS missed_beat,
       ts.cache_keep_alive_status AS stored_status,
       CASE WHEN ts.cache_keep_alive_off_at IS NULL THEN NULL
            WHEN ts.cache_keep_alive_off_at
                 > COALESCE(r.real_started, '-infinity'::timestamptz)
            THEN ts.cache_keep_alive_off_at END AS turned_off_at,
       {unattended_trigger} AS unattended_trigger,
       x.created AS wake_stated_at,
       x.payload AS wake,
       x.turn_ended_at AS wake_turn_ended_at
  FROM thread_summaries ts
  LEFT JOIN LATERAL (
       SELECT {turn_started} AS turn_started,
              {refresh_started} AS refresh_started,
              {real_request_started} AS real_started) r ON true
  LEFT JOIN LATERAL (
       SELECT e.event_type, e.created, e.sequence
         FROM events e
        WHERE ts.status = $3
          AND e.thread_id = ts.thread_id
          AND e.event_type = ANY($7)
        ORDER BY e.sequence DESC LIMIT 1) p ON true
  LEFT JOIN LATERAL (
       SELECT e.payload->'status'->'cap_source' AS cap_source,
              e.payload->'status'->'odds' AS odds
         FROM events e
        WHERE e.thread_id = ts.thread_id
          AND e.sequence > p.sequence
          AND e.event_type = 'CacheKeepAliveStatusChanged'
          AND e.payload->'status'->>'state' <> 'ended'
          AND e.payload->'status'->'cap_source'->>'kind' = ANY($8)
        ORDER BY e.sequence LIMIT 1) f ON true
  LEFT JOIN LATERAL (
       SELECT count(DISTINCT {BEAT_CALL}) AS pings
         FROM events e
        WHERE e.thread_id = ts.thread_id
          AND e.sequence > p.sequence
          AND e.event_type = 'ContextCaptured'
          AND e.payload->>'purpose' = '{beat_purpose}'
          AND e.payload->'usage' IS NOT NULL) pc ON true
  LEFT JOIN LATERAL (
       SELECT e.created
         FROM events e
        WHERE e.thread_id = ts.thread_id
          AND e.event_type = CASE WHEN ts.is_coding_agent
                                  THEN 'CodingAgentIdled' ELSE 'ResponseGenerated' END
          AND COALESCE(e.payload->>'reason', '') <> $2
        ORDER BY e.sequence DESC LIMIT 1) i ON true
  LEFT JOIN LATERAL (
       SELECT CASE WHEN s.spawned IS NOT NULL THEN COALESCE(
                (SELECT e.created
                   FROM events e
                  WHERE e.thread_id = ts.thread_id
                    AND e.event_type = CASE WHEN ts.is_coding_agent
                                            THEN 'CodingAgentIdled' ELSE 'ResponseGenerated' END
                    AND COALESCE(e.payload->>'reason', '') <> $2
                    AND e.created >= s.spawned
                  ORDER BY e.sequence LIMIT 1),
                s.spawned) END AS began
         FROM (SELECT max(c.created_at) AS spawned
                 FROM thread_summaries c
                WHERE c.parent_thread_id = ts.thread_id
                  AND c.wake_mode IS DISTINCT FROM $6
                  AND {working_child}) s
        WHERE i.created IS NOT NULL) k ON true
  LEFT JOIN LATERAL (
       SELECT e.created, e.payload,
              (SELECT n.created
                 FROM events n
                WHERE n.thread_id = e.thread_id
                  AND n.sequence > e.sequence
                  AND n.event_type = CASE WHEN ts.is_coding_agent
                                          THEN 'CodingAgentIdled' ELSE 'ResponseGenerated' END
                  AND COALESCE(n.payload->>'reason', '') <> $2
                ORDER BY n.sequence LIMIT 1) AS turn_ended_at
         FROM events e
        WHERE (ts.coding_agent IS NULL OR ts.coding_agent = ANY($5))
          AND e.thread_id = ts.thread_id
          AND e.event_type = 'WakeExpected'
        ORDER BY e.sequence DESC LIMIT 1) x ON true
  LEFT JOIN LATERAL (
       SELECT e.payload->'usage' AS usage,
              e.payload->>'model' AS model,
              e.payload->>'reasoning_effort' AS effort
         FROM events e
        WHERE (ts.coding_agent IS NULL OR ts.coding_agent = ANY($5))
          AND e.thread_id = ts.thread_id
          AND e.event_type = 'ContextCaptured'
          AND COALESCE(e.payload->>'purpose', 'turn') = 'turn'
          AND e.payload->>'parent_tool_use_id' IS NULL
          AND (e.payload->'usage'->>'cache_creation_tokens')::bigint > 0
          AND {in_session}
        ORDER BY e.sequence DESC LIMIT 1) w ON true
  LEFT JOIN LATERAL (
       SELECT e.sequence, e.payload
         FROM events e
        WHERE (ts.coding_agent IS NULL OR ts.coding_agent = ANY($5))
          AND e.thread_id = ts.thread_id
          AND e.event_type = 'ContextCaptured'
          AND e.payload->>'parent_tool_use_id' IS NULL
          AND e.created >= COALESCE(r.real_started, '-infinity'::timestamptz)
          AND NOT {held}
          AND NOT EXISTS (
              SELECT 1 FROM events newer
               WHERE newer.thread_id = e.thread_id
                 AND newer.event_type = 'ContextCaptured'
                 AND newer.sequence > e.sequence
                 AND COALESCE(newer.payload->>'api_call_id', newer.id::text)
                     = {BEAT_CALL})
          AND {capture_started} > COALESCE(r.real_started, '-infinity'::timestamptz)
          AND (e.payload->>'purpose' = '{beat_purpose}'
               OR (COALESCE(e.payload->>'purpose', 'turn') = 'turn'
                   AND EXISTS (SELECT 1 FROM events a
                                WHERE a.id = (e.payload->>'request_event_id')::uuid
                                  AND a.event_type = 'PromptInjected'
                                  AND a.payload->'origin'->'reason'->>'kind' = '{CACHE_KEEP_ALIVE_REASON_KIND}')))
        ORDER BY e.sequence DESC LIMIT 1) b ON true
 WHERE NOT {handoff_pending}
   AND (ts.thread_id = ANY($1)
        OR ts.active_children_count > 0
        OR EXISTS (SELECT 1 FROM thread_summaries c
                    WHERE c.parent_thread_id = ts.thread_id AND {working_child})
        OR (ts.status = $3 AND (ts.coding_agent IS NULL OR ts.coding_agent = ANY($5))))
"#
    )
}

/// What the pings since `$2` spent. A call may record several frames, so each
/// call counts once, at its last frame, priced on the day of that frame. `$2` is the run start, from the engine's clock or the database's.
/// The first ping comes minutes later, so their drift moves no ping across it.
const SPENT_SQL: &str = r#"
WITH anchors AS (
     SELECT e.id::text AS id
       FROM events e
      WHERE e.thread_id = $1
        AND e.event_type = 'PromptInjected'
        AND e.payload->'origin'->'reason'->>'kind' = $3
        AND e.created >= $2)
SELECT (SELECT count(*) FROM anchors) AS beats,
       COALESCE((
         SELECT jsonb_agg(jsonb_build_object('model', c.model, 'usage', c.usage, 'created', c.created))
           FROM (SELECT DISTINCT ON (COALESCE(e.payload->>'api_call_id', e.id::text))
                        e.payload->>'model' AS model, e.payload->'usage' AS usage,
                        e.created
                   FROM events e
                  WHERE e.thread_id = $1
                    AND e.event_type = 'ContextCaptured'
                    AND e.payload->>'request_event_id' IN (SELECT id FROM anchors)
                    AND e.payload->'usage' IS NOT NULL
                  ORDER BY COALESCE(e.payload->>'api_call_id', e.id::text), e.sequence DESC) c
       ), '[]'::jsonb) AS calls
"#;

/// One priced call of a ping turn.
#[derive(serde::Deserialize)]
struct SpentCall {
    model: Option<String>,
    usage: crate::engine::ApiUsage,
    created: DateTime<Utc>,
}

/// Micro-dollars: a summed `f64` and its JSONB round trip then compare equal,
/// so an unchanged status is never rewritten (I4).
fn round_usd(usd: f64) -> f64 {
    (usd * 1e6).round() / 1e6
}

/// What the current run spent. A session copy and a prefill record a capture
/// of their own. A Claude Code resume beat is a turn behind an anchor.
async fn read_run_spent(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    c: &Candidate,
    since: DateTime<Utc>,
) -> Result<Spent, sqlx::Error> {
    match (parked_wait(c), c.agent) {
        (Some(_), _) | (None, Agent::Lucidos(_)) => {
            read_capture_spent(pool, thread_id, since).await
        }
        (None, Agent::CodingAgent { .. }) => read_spent(pool, thread_id, since).await,
    }
}

/// When the thread's newest run closed with an `ended` status.
const LAST_RUN_ENDED_SQL: &str = "SELECT max(created) FROM events \
     WHERE thread_id = $1 \
       AND event_type = 'CacheKeepAliveStatusChanged' \
       AND payload->'status'->>'state' = 'ended'";

/// Where a run that began at `began` starts counting its pings. A run that
/// ended reported its pings there, so a wait that resumes with no real turn
/// counts only the pings sent after that end.
async fn counted_since(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    began: DateTime<Utc>,
) -> Result<DateTime<Utc>, sqlx::Error> {
    let ended: Option<DateTime<Utc>> = sqlx::query_scalar(LAST_RUN_ENDED_SQL)
        .bind(thread_id)
        .fetch_one(pool)
        .await?;
    Ok(ended.map_or(began, |ended| began.max(ended)))
}

/// What the status reports of the run: its pings, and the context a reply
/// after the cache goes cold rereads, which a thread with the switch off but
/// no wait still has. The model that wrote the cache prices it.
async fn read_status_spent(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    c: &Candidate,
    anchors: &Anchors,
) -> Result<Spent, sqlx::Error> {
    let spent = match run_began_at(c, anchors) {
        Some(began) => {
            let since = counted_since(pool, thread_id, began).await?;
            read_run_spent(pool, thread_id, c, since).await?
        }
        None if c.turned_off_at.is_some() => Spent {
            context_tokens: crate::engine::handoff_state::thread_context(pool, thread_id)
                .await?
                .input_tokens
                .unwrap_or(0),
            ..Spent::default()
        },
        None => Spent::default(),
    };
    Ok(spent.priced(c.cache_model.as_deref(), c.cache_ttl))
}

async fn read_spent(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    since: DateTime<Utc>,
) -> Result<Spent, sqlx::Error> {
    let (beats, calls): (i64, sqlx::types::Json<Vec<SpentCall>>) = sqlx::query_as(SPENT_SQL)
        .bind(thread_id)
        .bind(since)
        .bind(CACHE_KEEP_ALIVE_REASON_KIND)
        .fetch_one(pool)
        .await?;
    let context = crate::engine::handoff_state::thread_context(pool, thread_id).await?;
    Ok(Spent {
        beats: u32::try_from(beats).unwrap_or(u32::MAX),
        cost_usd: price_calls(&calls.0),
        context_tokens: context.input_tokens.unwrap_or(0),
        ..Spent::default()
    })
}

/// What `calls` cost, each priced on the day it ran.
fn price_calls(calls: &[SpentCall]) -> f64 {
    round_usd(
        calls
            .iter()
            .filter_map(|call| {
                let day = call.created.with_timezone(&chrono::Local).date_naive();
                call.usage
                    .usd_on(call.model.as_deref().unwrap_or_default(), day)
            })
            .sum(),
    )
}

/// The beats since `$2` that record a capture of their own (a session copy
/// or a prefill): one `cache_keep_alive` call each, with its model, usage and
/// time. A call may record several frames, so each counts once, at its last
/// frame. `$1` is the thread and `$3` the purpose.
const BEAT_CAPTURES_SQL: &str = r#"
SELECT COALESCE(jsonb_agg(jsonb_build_object(
           'model', c.model, 'usage', c.usage, 'created', c.created)
         ORDER BY c.sequence), '[]'::jsonb)
  FROM (SELECT DISTINCT ON (COALESCE(e.payload->>'api_call_id', e.id::text))
               e.payload->>'model' AS model, e.payload->'usage' AS usage,
               e.created, e.sequence
          FROM events e
         WHERE e.thread_id = $1
           AND e.event_type = 'ContextCaptured'
           AND e.payload->>'purpose' = $3
           AND e.payload->'usage' IS NOT NULL
           AND e.created >= $2
         ORDER BY COALESCE(e.payload->>'api_call_id', e.id::text), e.sequence DESC) c
"#;

/// What the captured beats since `since` spent, and the context a reply after
/// the last beat would reread. A copy or a prefill beat writes no anchor, so
/// its spend comes from the captures.
async fn read_capture_spent(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    since: DateTime<Utc>,
) -> Result<Spent, sqlx::Error> {
    let calls: sqlx::types::Json<Vec<SpentCall>> = sqlx::query_scalar(BEAT_CAPTURES_SQL)
        .bind(thread_id)
        .bind(since)
        .bind(crate::engine::ContextPurpose::CacheKeepAlive.wire())
        .fetch_one(pool)
        .await?;
    let context = crate::engine::handoff_state::thread_context(pool, thread_id).await?;
    Ok(Spent {
        beats: u32::try_from(calls.0.len()).unwrap_or(u32::MAX),
        cost_usd: price_calls(&calls.0),
        context_tokens: context.input_tokens.unwrap_or(0),
        ..Spent::default()
    })
}

/// The threads holding an open status that are no longer candidates, and
/// whether each runs. An `ended` status is closed already.
const STALE_STATUS_SQL: &str = "SELECT thread_id, cache_keep_alive_status, status = $2 \
      FROM thread_summaries \
     WHERE cache_keep_alive_status IS NOT NULL \
       AND cache_keep_alive_status->>'state' <> 'ended' \
       AND NOT (thread_id = ANY($1))";

/// Write the thread's *cache keep-alive status* when it changed (I1). A busy
/// thread keeps the one it has: a beat's own turn holds the thread, and every
/// call of a real turn moves the request anchor. A parked session holds the
/// thread too, and its beats run beside the turn, so it syncs.
async fn sync_status(
    bus: &EventBus,
    thread_id: Uuid,
    candidate: &Candidate,
    rule: GiveUpRule,
    history: &WaitDurations,
    anchors: &Anchors,
    stored: Option<CacheKeepAliveStatus>,
) {
    if candidate.claim == ThreadClaim::Busy && !candidate.awaiting_user {
        return;
    }
    let spent = match read_status_spent(bus.pool(), thread_id, candidate, anchors).await {
        Ok(spent) => spent,
        Err(e) => {
            crate::log_legacy!("[KeepAlive] Could not read the pings of thread {thread_id}: {e}");
            return;
        }
    };
    let next = status(candidate, rule, history, anchors, spent).recorded();
    if next == stored
        || (next.is_none() && matches!(stored, Some(CacheKeepAliveStatus::Ended { .. })))
    {
        return;
    }
    // A run ends whenever the engine stops keeping its wait warm,
    // though the thread may never leave the selection: a turn after a parked
    // question, with children still working.
    if let Some(stored) = stored.as_ref().filter(|s| !continues_run(s, next.as_ref())) {
        match ended_status(bus.pool(), thread_id, stored, false).await {
            Ok(RunClose::Ended(ended)) => {
                emit_status(bus, thread_id, Some(ended)).await;
                if next.is_none() {
                    return;
                }
            }
            Ok(RunClose::NotARun | RunClose::WakeInFlight) => {}
            Err(e) => {
                crate::log_legacy!(
                    "[KeepAlive] Could not read how the run of thread {thread_id} ended: {e}"
                );
                return;
            }
        }
    }
    if next.is_some() && candidate.awaiting_user {
        match still_awaits_user(bus.pool(), thread_id).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                crate::log_legacy!("[KeepAlive] Could not re-read thread {thread_id}: {e}");
                return;
            }
        }
    }
    emit_status(bus, thread_id, next).await;
}

/// Whether the thread still waits on the user. The tick reads every candidate
/// before it writes, so a slow tick can reach a card the user has already
/// answered. A run it opened then would sit under the turn that resumed.
async fn still_awaits_user(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT status = $2 FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .bind(ThreadStatus::WaitingForUserAnswer.as_str())
        .fetch_optional(pool)
        .await
        .map(|awaits| awaits.unwrap_or(false))
}

/// Close the status of every thread that stopped being a candidate, so a
/// finished wait or a restart leaves none open (I6). A run ends with its span,
/// and its saving once its wake's capture landed. A run that never pinged ends
/// at once and saved nothing. A status that was never a run is cleared.
async fn close_stale_statuses(bus: &EventBus, candidates: &[Uuid]) {
    let stale: Vec<(Uuid, sqlx::types::Json<CacheKeepAliveStatus>, bool)> =
        match sqlx::query_as(STALE_STATUS_SQL)
            .bind(candidates)
            .bind(ThreadStatus::Running.as_str())
            .fetch_all(bus.pool())
            .await
        {
            Ok(stale) => stale,
            Err(e) => {
                crate::log_legacy!("[KeepAlive] Could not read the stale statuses: {e}");
                return;
            }
        };
    for (thread_id, stored, running) in stale {
        let closing = match ended_status(bus.pool(), thread_id, &stored.0, running).await {
            Ok(RunClose::Ended(ended)) => Some(ended),
            Ok(RunClose::NotARun) => None,
            Ok(RunClose::WakeInFlight) => continue,
            Err(e) => {
                crate::log_legacy!(
                    "[KeepAlive] Could not read how the run of thread {thread_id} ended: {e}"
                );
                continue;
            }
        };
        emit_status(bus, thread_id, closing).await;
    }
}

/// How a run ended: when the next real request began, and what the warm cache
/// saved it.
struct RunEnd {
    /// `None` when no real request followed the run.
    at: Option<DateTime<Utc>>,
    /// Set only when that request began while the cache was still warm (I7).
    /// Zero when the last real request alone would have kept it warm.
    saved_usd: Option<f64>,
}

#[derive(sqlx::FromRow)]
struct RunWake {
    started: DateTime<Utc>,
    gap_secs: Option<f64>,
    real_gap_secs: Option<f64>,
    usage: Option<sqlx::types::Json<crate::engine::ApiUsage>>,
}

/// The run's first ping, then the first real request that began after it.
/// Also the gap between that request and the cache's last refresh before it,
/// the gap to the last real request before it, and what it read from the
/// cache. A resume beat's turn is no real request, and a copy beat or a
/// prefill is no turn. Neither gap counts another frame of the request's own
/// call. `$1` is the thread, `$2` the run's start, `$3` the beat purpose and
/// `$4` the anchor reason kind.
fn run_end_sql() -> String {
    use crate::engine::session_capture_sql::MAIN_SESSION_CAPTURE;
    let started = crate::engine::session_capture_sql::CAPTURE_STARTED;
    let call = BEAT_CALL;
    format!(
        r#"
WITH first_ping AS (
     SELECT min(e.created) AS at
       FROM events e
      WHERE e.thread_id = $1 AND e.created >= $2
        AND ((e.event_type = 'PromptInjected' AND e.payload->'origin'->'reason'->>'kind' = $4)
          OR (e.event_type = 'ContextCaptured' AND e.payload->>'purpose' = $3))),
     real_request AS (
     SELECT e.sequence, {started} AS started, {call} AS call_id
       FROM events e
      WHERE e.thread_id = $1 AND {MAIN_SESSION_CAPTURE}
        AND NOT EXISTS (
            SELECT 1 FROM events a
             WHERE a.id::text = e.payload->>'request_event_id'
               AND a.event_type = 'PromptInjected'
               AND a.payload->'origin'->'reason'->>'kind' = $4)),
     wake AS (
     SELECT s.started, s.call_id
       FROM real_request s
      WHERE s.started > (SELECT at FROM first_ping)
      ORDER BY s.sequence LIMIT 1)
SELECT w.started,
       EXTRACT(EPOCH FROM w.started - (
         SELECT max(r.started)
           FROM (SELECT {started} AS started, {call} AS call_id
                   FROM events e
                  WHERE e.thread_id = $1 AND e.event_type = 'ContextCaptured'
                    AND (({MAIN_SESSION_CAPTURE}) OR e.payload->>'purpose' = $3)) r
           WHERE r.started < w.started AND r.call_id <> w.call_id))::float8 AS gap_secs,
       EXTRACT(EPOCH FROM w.started - (
         SELECT max(r.started) FROM real_request r
          WHERE r.started < w.started AND r.call_id <> w.call_id))::float8 AS real_gap_secs,
       (SELECT e.payload->'usage'
          FROM events e
         WHERE e.thread_id = $1 AND e.event_type = 'ContextCaptured' AND {call} = w.call_id
         ORDER BY e.sequence DESC LIMIT 1) AS usage
  FROM wake w
"#
    )
}

/// Read how a run that began at `since` ended. The saving is the reread price
/// of the run's `context_tokens`. It is claimed only when the next real request
/// began while the cache was warm and read from it: a request that wrote the
/// cache afresh, after a model switch or a new session, saved nothing. A warm
/// wake the cache would have met warm without any ping claims zero.
async fn read_run_end(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    since: DateTime<Utc>,
    context_tokens: u64,
) -> Result<RunEnd, sqlx::Error> {
    let wake: Option<RunWake> = sqlx::query_as(&run_end_sql())
        .bind(thread_id)
        .bind(since)
        .bind(crate::engine::ContextPurpose::CacheKeepAlive.wire())
        .bind(CACHE_KEEP_ALIVE_REASON_KIND)
        .fetch_optional(pool)
        .await?;
    let Some(RunWake {
        started: at,
        gap_secs,
        real_gap_secs,
        usage,
    }) = wake
    else {
        return Ok(RunEnd {
            at: None,
            saved_usd: None,
        });
    };
    let write = crate::engine::switch_estimate::last_cache_write(pool, thread_id).await?;
    // An unknown TTL cannot say the wake found the cache warm, so it claims
    // no saving.
    let saved_usd = write.and_then(|write| {
        let lifetime = write.ttl.lifetime()?;
        let warm = gap_secs.is_some_and(|gap| gap <= lifetime.lifetime_secs())
            && usage.is_some_and(|usage| {
                held_context(
                    u64::from(usage.cache_read_tokens),
                    u64::from(usage.input_tokens),
                )
            });
        if !warm || context_tokens == 0 {
            return None;
        }
        // A wake inside the last real request's lifetime was warm without the
        // pings: it read a warm cache, but they saved it nothing.
        if !real_gap_secs.is_some_and(|gap| gap > lifetime.lifetime_secs()) {
            return Some(0.0);
        }
        reread_usd(context_tokens, write.model.as_deref()?, lifetime)
    });
    Ok(RunEnd {
        at: Some(at),
        saved_usd,
    })
}

/// Whether `next` carries on the run `stored` reports: the same wait warming,
/// or a budget stop or the user's switch. Any other status ends a run.
fn continues_run(stored: &CacheKeepAliveStatus, next: Option<&CacheKeepAliveStatus>) -> bool {
    let CacheKeepAliveStatus::Warming { since: old, .. } = stored else {
        return true;
    };
    match next {
        Some(CacheKeepAliveStatus::Warming { since, .. }) => since == old,
        Some(CacheKeepAliveStatus::Stopped { .. } | CacheKeepAliveStatus::TurnedOff { .. }) => true,
        _ => false,
    }
}

/// What the run since `since` spent, read from its events. A run beats by
/// one route, so the route that counts more beats is the run's.
async fn read_closing_spent(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    since: DateTime<Utc>,
) -> Result<Spent, sqlx::Error> {
    let captured = read_capture_spent(pool, thread_id, since).await?;
    let resumed = read_spent(pool, thread_id, since).await?;
    Ok(if resumed.beats > captured.beats {
        resumed
    } else {
        captured
    })
}

/// What closing a stored status writes.
enum RunClose {
    /// Not an open run: the status clears.
    NotARun,
    /// The thread runs and its wake's capture has not landed, so the close
    /// waits for the next tick.
    WakeInFlight,
    Ended(CacheKeepAliveStatus),
}

/// How a run ended, as the status the thread keeps from then on.
/// `running` says whether the thread runs, so a missing wake is in flight.
async fn ended_status(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    stored: &CacheKeepAliveStatus,
    running: bool,
) -> Result<RunClose, sqlx::Error> {
    let CacheKeepAliveStatus::Warming {
        since,
        beats,
        cost_usd,
        context_tokens,
        ping_usd,
        reread_usd,
        beat_every_secs,
        ref odds,
        cap_source,
        ..
    } = *stored
    else {
        return Ok(RunClose::NotARun);
    };
    // The stored status predates a beat that landed after the last tick,
    // such as the beat whose miss ended the run. A run's count only grows.
    let counted = counted_since(pool, thread_id, since).await?;
    let fresh = read_closing_spent(pool, thread_id, counted).await?;
    let (beats, cost_usd) = if fresh.beats > beats {
        (fresh.beats, fresh.cost_usd)
    } else {
        (beats, cost_usd)
    };
    // The reply read a warm cache with or without a keep-alive, so a run that
    // never pinged claims no saving and waits for no wake.
    let end = if beats == 0 {
        RunEnd {
            at: None,
            saved_usd: None,
        }
    } else {
        read_run_end(pool, thread_id, counted, context_tokens).await?
    };
    if end.at.is_none() && running && beats > 0 {
        return Ok(RunClose::WakeInFlight);
    }
    Ok(RunClose::Ended(CacheKeepAliveStatus::Ended {
        since,
        at: end.at.unwrap_or_else(Utc::now),
        beats,
        cost_usd,
        saved_usd: end.saved_usd,
        context_tokens: Some(context_tokens).filter(|tokens| *tokens > 0),
        ping_usd,
        reread_usd,
        beat_every_secs: Some(beat_every_secs),
        odds: odds.clone(),
        cap_source,
    }))
}

async fn emit_status(bus: &EventBus, thread_id: Uuid, status: Option<CacheKeepAliveStatus>) {
    let event = ThreadEvent::CacheKeepAliveStatusChanged { status };
    if let Err(e) = bus
        .emit(BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta::NONE,
        })
        .await
    {
        crate::log_legacy!("[KeepAlive] Could not write the status of thread {thread_id}: {e}");
    }
}

/// The candidates: `waiting` threads, every parent with active children, and
/// every thread parked on the user. A session past its *context ceiling* owes
/// a handoff, so no beat may resume it, as with a pending handoff. A thread
/// on *hold* gets no beat either: a beat is no work.
async fn read_candidates(
    pool: &sqlx::PgPool,
    waiting: &[Uuid],
    agent_registry: &crate::runtime::AgentRegistry,
) -> Result<Vec<CandidateRow>, sqlx::Error> {
    let keep_alive_agents: Vec<&str> = agent_registry
        .iter()
        .filter(|driver| driver.capabilities().supports_cache_keep_alive)
        .map(|driver| driver.id().as_str())
        .collect();
    let mut tx = crate::engine::session_capture_sql::begin_latest_capture_read(pool).await?;
    let rows: Vec<CandidateRow> = sqlx::query_as(&candidates_sql())
        .bind(waiting)
        .bind(KEEP_ALIVE_IDLE_REASON)
        .bind(ThreadStatus::WaitingForUserAnswer.as_str())
        .bind(ThreadStatus::Running.as_str())
        .bind(keep_alive_agents)
        .bind(WakeMode::NoWake.as_str())
        .bind(WAITING_FOR_USER_ANSWER_EVENTS)
        .bind(PARKED_CAP_KINDS)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut kept = Vec::with_capacity(rows.len());
    for row in rows {
        if crate::engine::thread_stop::thread_is_stopped(pool, row.thread_id).await
            || crate::engine::thread_hold::thread_is_held(pool, row.thread_id).await
        {
            continue;
        }
        if !row.is_coding_agent
            || crate::engine::context_ceiling::past_ceiling(pool, row.thread_id)
                .await?
                .is_none()
        {
            kept.push(row);
        }
    }
    Ok(kept)
}

pub use crate::engine::ports::event_wait::KeepAliveSwitch;

/// Which threads a one-thread read picks. The tick counts a thread as waiting
/// only while it has a live keep-warm wait. The cache-warm line reads any
/// thread that exists.
#[derive(Debug, Clone, Copy)]
enum CandidatePick {
    AsTheTick,
    Always,
}

impl EventWaitServiceImpl {
    /// Turn the keep-alive off or back on for `thread_id` alone. A thread the
    /// tick picks, and that no turn holds, gets its new status before this
    /// returns, so the card answers the click. The next tick reads the
    /// projected column, so pings stop or resume there.
    pub async fn switch_cache_keep_alive(
        &self,
        thread_id: Uuid,
        switch: KeepAliveSwitch,
        meta: EventMeta,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let event = match switch {
            KeepAliveSwitch::Off => ThreadEvent::CacheKeepAliveTurnedOff,
            KeepAliveSwitch::On => ThreadEvent::CacheKeepAliveTurnedOn,
        };
        let _writing = self.state.keep_alive_status_writes.lock().await;
        self.event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event,
                meta,
            })
            .await?;
        // The switch is recorded, so a failed read must not report it failed.
        // The next tick writes the status instead.
        let (row, wait, candidate) = match self
            .keep_alive_candidate(thread_id, CandidatePick::AsTheTick)
            .await
        {
            Ok(Some(picked)) => picked,
            Ok(None) => return Ok(()),
            Err(e) => {
                crate::log_legacy!(
                    "[KeepAlive] Could not read thread {thread_id} after its switch: {e}"
                );
                return Ok(());
            }
        };
        let durations = self.state.keep_alive_durations.current();
        let rule = GiveUpRule::of(self.keep_alive_mode().await);
        let anchors = row.anchors(wait);
        let stored = row.stored_status.map(|s| s.0);
        sync_status(
            &self.event_bus,
            thread_id,
            &candidate,
            rule,
            &durations,
            &anchors,
            stored,
        )
        .await;
        Ok(())
    }

    /// One tick of the keep-alive: beat every thread the selection picks.
    /// Runs on the event-wait deadline sweep.
    pub(super) async fn beat_cache_keep_alives(self: &Arc<Self>) {
        let _writing = self.state.keep_alive_status_writes.lock().await;
        // Host clock against host clock: an engine stamps `armed_at`.
        let now = Utc::now();
        let newest = newest_keep_warm_waits(&self.state.live_waits.snapshot().await);
        let waiting: Vec<Uuid> = newest.keys().copied().collect();
        let mode = self.keep_alive_mode().await;
        if mode != CacheKeepAliveMode::Off {
            self.refresh_wait_durations_when_due().await;
        }
        let durations = self.state.keep_alive_durations.current();
        let rule = GiveUpRule::of(mode);
        let engine = self.engine();
        let rows = match read_candidates(&self.pool, &waiting, engine.agent_registry()).await {
            Ok(rows) => rows,
            Err(e) => {
                crate::log_legacy!("[KeepAlive] Could not read the waiting threads: {e}");
                return;
            }
        };
        let candidates: Vec<Uuid> = rows.iter().map(|row| row.thread_id).collect();
        let waiting_ttls = rows
            .iter()
            .map(|row| (row.thread_id, row.cache_ttl()))
            .collect();
        self.state
            .remembered_requests
            .prune(&waiting_ttls, std::time::Instant::now());
        self.state.keep_alive_re_estimates.retain(&candidates);
        for row in rows {
            let wait = newest.get(&row.thread_id).copied();
            let candidate = match self.candidate_of(&row, wait, now).await {
                Ok(candidate) => candidate,
                Err(error) => {
                    log_legacy!("[KeepAlive] Skipping thread {}: {error}", row.thread_id);
                    continue;
                }
            };
            if let Some(miss) = row.missed_beat.as_ref().filter(|_| {
                !matches!(
                    row.stored_status.as_ref().map(|s| &s.0),
                    Some(CacheKeepAliveStatus::NotKept {
                        reason: CacheKeepAliveNotKeptReason::BeatMissed,
                        ..
                    })
                )
            }) {
                log_missed_beat(
                    row.thread_id,
                    &miss.route,
                    miss.model.as_deref(),
                    miss.read,
                    miss.input,
                );
            }
            match decide(&candidate, rule) {
                // The beat's own turn now holds the thread, so the next idle
                // tick writes the status, with the ping priced.
                Beat::Send(BeatRoute::Resume) => {
                    self.send_keep_alive(row.thread_id, &candidate).await;
                    continue;
                }
                Beat::Send(BeatRoute::SessionCopy) => {
                    self.send_keep_alive_copy(row.thread_id, candidate.clone());
                    continue;
                }
                // A prefill never holds the thread, so the status syncs now.
                Beat::Send(BeatRoute::Prefill(cut)) => {
                    self.send_prefill_beat(row.thread_id, cut, &candidate)
                }
                Beat::Skip(SkipReason::PastCutOff) => {
                    self.state.remembered_requests.give_up(row.thread_id)
                }
                Beat::Skip(SkipReason::PlanRanOut) => {
                    if let Some(wake) = &candidate.wake {
                        self.ask_for_a_new_wake(row.thread_id, wake.stated_at);
                    }
                }
                Beat::Skip(_) => {}
            }
            let anchors = row.anchors(wait);
            let stored = row.stored_status.map(|s| s.0);
            sync_status(
                &self.event_bus,
                row.thread_id,
                &candidate,
                rule,
                &durations,
                &anchors,
                stored,
            )
            .await;
        }
        close_stale_statuses(&self.event_bus, &candidates).await;
    }

    pub(super) async fn keep_alive_mode(&self) -> CacheKeepAliveMode {
        CacheKeepAliveMode::parse(
            &crate::core::prefs::CACHE_KEEP_ALIVE_MODE
                .read(&self.pool)
                .await,
        )
    }

    /// One thread's row as the selection reads it. The tick and the cache-warm
    /// line both build their candidate here, so they never disagree.
    async fn candidate_of(
        &self,
        row: &CandidateRow,
        wait: Option<KeepWarmWait>,
        now: DateTime<Utc>,
    ) -> Result<Candidate, sqlx::Error> {
        let engine = self.engine();
        let (agent, coding_agent_id) = if !row.is_coding_agent {
            (
                Agent::Lucidos(self.state.remembered_requests.state(row.thread_id, now)),
                None,
            )
        } else {
            let (agent, id) =
                Agent::from_stored_backend(row.coding_agent.as_deref(), engine.agent_registry())?;
            (agent, Some(id))
        };
        let (beat_model, beat_effort) = match agent {
            Agent::CodingAgent {
                supports_cache_keep_alive: true,
                ..
            } if row.awaiting_user => engine.cc_applied_settings(row.thread_id).await,
            Agent::CodingAgent {
                supports_cache_keep_alive: true,
                ..
            } => {
                if let Some(coding_agent) = coding_agent_id
                    .as_ref()
                    .and_then(CodingAgent::from_agent_id)
                {
                    engine
                        .coding_agent_rung(row.thread_id, coding_agent, None, None)
                        .await
                } else {
                    engine.cc_thread_settings(row.thread_id).await
                }
            }
            Agent::Lucidos(_) => self
                .state
                .remembered_requests
                .pair(row.thread_id, now)
                .map(|pair| {
                    (
                        Some(pair.stable.model.clone()),
                        pair.stable.reasoning_effort.clone(),
                    )
                })
                .unwrap_or_default(),
            Agent::CodingAgent {
                supports_cache_keep_alive: false,
                ..
            } => (None, None),
        };
        let mut candidate = Candidate {
            agent,
            claim: self.keep_alive_claim(row.thread_id).await,
            awaiting_user: row.awaiting_user,
            parked: self.parked_of(row, agent),
            keep_warm_wait_secs: wait
                .map(|w| (now - w.armed_at).num_milliseconds() as f64 / 1000.0),
            keep_warm_kinds: wait.map(|w| w.kinds).unwrap_or_default(),
            children: row.active_children(),
            wake: None,
            timeout_secs: None,
            secs_since_request: row.secs_since_request,
            secs_since_beat: self.secs_since_keep_alive_beat(row.thread_id),
            cache_ttl: row.cache_ttl(),
            cache: row.cache(),
            cache_model: row.last_write_model.clone(),
            cache_effort: row.last_write_effort.clone(),
            beat_model,
            beat_effort,
            turned_off_at: row.turned_off_at,
            unattended_trigger: row.unattended_trigger,
            beat_missed: row.missed_beat.is_some(),
            frozen_odds: row.frozen_odds.as_ref().map(|odds| odds.0.clone()),
        };
        // The plan's times count from the wait start's database stamp, so
        // every tick reads the same plan. A parked wait plans from no estimate.
        let wait_began = wait_began_at(&candidate, &row.anchors(wait))
            .filter(|_| matches!(wait_type(&candidate), Some(WaitType::Events(_))));
        if let Some(wait_began) = wait_began {
            let asked_again = |stated_at| self.re_estimate_of(row.thread_id, stated_at);
            candidate.wake = row
                .wake_stated_at
                .and_then(|stated_at| row.wake_estimate(wait_began, asked_again(stated_at)));
            candidate.timeout_secs =
                wait.map(|w| (w.expires_at - wait_began).num_milliseconds() as f64 / 1000.0);
        }
        Ok(candidate)
    }

    /// One thread as the tick reads it: its row, its newest keep-warm wait and
    /// its candidate. `None` when `pick` does not pick it.
    async fn keep_alive_candidate(
        &self,
        thread_id: Uuid,
        pick: CandidatePick,
    ) -> Result<Option<(CandidateRow, Option<KeepWarmWait>, Candidate)>, sqlx::Error> {
        let wait =
            newest_keep_warm_waits(&self.state.live_waits.snapshot().await).remove(&thread_id);
        let waiting = match (pick, wait) {
            (CandidatePick::AsTheTick, None) => vec![],
            _ => vec![thread_id],
        };
        let engine = self.engine();
        let Some(row) = read_candidates(&self.pool, &waiting, engine.agent_registry())
            .await?
            .into_iter()
            .find(|row| row.thread_id == thread_id)
        else {
            return Ok(None);
        };
        let candidate = self.candidate_of(&row, wait, Utc::now()).await?;
        Ok(Some((row, wait, candidate)))
    }

    /// What the keep-alive does for `thread_id`: the status the tick would
    /// record, or the reason it records none, for the cache-warm line. Only a
    /// thread that does not exist has no candidate row.
    pub async fn warm_line_keep_alive(
        &self,
        thread_id: Uuid,
    ) -> Result<CacheKeepAliveStatus, sqlx::Error> {
        let Some((row, wait, candidate)) = self
            .keep_alive_candidate(thread_id, CandidatePick::Always)
            .await?
        else {
            return Ok(CacheKeepAliveStatus::not_kept(
                CacheKeepAliveNotKeptReason::NothingPending,
            ));
        };
        let durations = self.state.keep_alive_durations.current();
        let rule = GiveUpRule::of(self.keep_alive_mode().await);
        let anchors = row.anchors(wait);
        let spent = read_status_spent(&self.pool, thread_id, &candidate, &anchors).await?;
        Ok(status(&candidate, rule, &durations, &anchors, spent))
    }

    /// Busy when a session, a hold or a turn has the thread.
    async fn keep_alive_claim(&self, thread_id: Uuid) -> ThreadClaim {
        let engine = self.engine();
        let held = engine
            .agent_sessions
            .lock()
            .await
            .get(&thread_id)
            .is_some_and(crate::engine::session_claim::holds_thread);
        let turning = engine
            .active_threads
            .lock()
            .unwrap()
            .contains_key(&thread_id);
        if held || turning {
            ThreadClaim::Busy
        } else {
            ThreadClaim::Free
        }
    }

    /// The card the row's session is parked on, timed from the turn request
    /// that asked.
    fn parked_of(&self, row: &CandidateRow, agent: Agent) -> Option<Parked> {
        let card = row.parked_card()?;
        Some(Parked {
            card,
            secs: row.secs_since_turn_request?,
            pings_sent: u32::try_from(row.pings_sent).unwrap_or(u32::MAX),
            copy_ready: self.engine().remembers_cc_system_prompt(row.thread_id),
            cap: row.parked_cap(agent, card, &self.state.keep_alive_durations.current()),
        })
    }

    fn re_estimate_of(&self, thread_id: Uuid, stated_at: DateTime<Utc>) -> ReEstimate {
        self.state.keep_alive_re_estimates.of(thread_id, stated_at)
    }

    /// Ask the expected wake decision again, once, for a plan from the
    /// estimate stated at `stated_at` that ran out with no wake. A new
    /// estimate plans forward. Without one the old plan stops.
    fn ask_for_a_new_wake(self: &Arc<Self>, thread_id: Uuid, stated_at: DateTime<Utc>) {
        if !self
            .state
            .keep_alive_re_estimates
            .claim(thread_id, stated_at)
        {
            return;
        }
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let engine = service.engine();
            engine
                .agent_host()
                .re_estimate_expected_wake(&engine, thread_id)
                .await;
            service
                .state
                .keep_alive_re_estimates
                .finish(thread_id, stated_at);
        });
    }

    fn secs_since_keep_alive_beat(&self, thread_id: Uuid) -> Option<f64> {
        self.state
            .keep_alive_beats
            .lock()
            .unwrap()
            .get(&thread_id)
            .map(|at| at.elapsed().as_secs_f64())
    }

    /// Write the hidden anchor, then resume the session through the same route
    /// a wait re-entry takes. A busy thread skips the beat inside that route.
    async fn send_keep_alive(self: &Arc<Self>, thread_id: Uuid, candidate: &Candidate) {
        let model = candidate.beat_model.clone();
        let effort = candidate.beat_effort.clone();
        self.state
            .keep_alive_beats
            .lock()
            .unwrap()
            .insert(thread_id, std::time::Instant::now());
        let anchor = ThreadEvent::PromptInjected {
            text: KEEP_ALIVE_PROMPT.to_string(),
            mode: ActorMode::Engine,
            origin: Some(MessageOrigin::engine(EngineReason::CacheKeepAlive)),
            injected_message_id: None,
            delivered_event_id: None,
        };
        let emitted = self
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: anchor,
                meta: EventMeta {
                    channel: Some(EventChannel::CodingAgent),
                    ..EventMeta::NONE
                },
            })
            .await;
        let anchor_id = match emitted {
            Ok(Some(result)) => result.event_id,
            Ok(None) => return,
            Err(e) => {
                crate::log_legacy!(
                    "[KeepAlive] Could not write the anchor for thread {thread_id}: {e}"
                );
                return;
            }
        };
        crate::log_legacy!("[KeepAlive] Resuming thread {thread_id} to keep its prompt cache warm");
        let service = self.clone();
        tokio::spawn(async move {
            let engine = service.engine();
            if let Err(e) = engine
                .agent_host()
                .process_message_with_steps(
                    &engine,
                    KEEP_ALIVE_PROMPT,
                    None,
                    None,
                    None,
                    effort.as_deref(),
                    None, // provider_override
                    None,
                    None,
                    Some(true),
                    None,
                    Some(thread_id),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    ActorMode::Engine,
                    model.as_deref(),
                    None,
                    Some(PreEmittedOrigin::KeepAlive(anchor_id)),
                    None,
                    None,
                    None,
                    crate::engine::FollowUpUrgency::Normal,
                    None,
                    None,
                )
                .await
            {
                crate::log_legacy!(
                    "[KeepAlive] Keep-alive turn failed for thread {thread_id}: {e}"
                );
            }
        });
    }

    /// Beat a parked session by asking a copy of it, in the background. The
    /// parked session, its transcript and its card never hear of it (I1).
    fn send_keep_alive_copy(self: &Arc<Self>, thread_id: Uuid, candidate: Candidate) {
        self.state
            .keep_alive_beats
            .lock()
            .unwrap()
            .insert(thread_id, std::time::Instant::now());
        crate::log_legacy!(
            "[KeepAlive] Asking a copy of parked thread {thread_id} to keep its prompt cache warm"
        );
        let service = self.clone();
        tokio::spawn(async move { service.ask_keep_alive_copy(thread_id, &candidate).await });
    }

    /// Ask the copy, then record what it cost. The capture's `duration_ms`
    /// dates the copy's launch, which the next beat's timing reads.
    async fn ask_keep_alive_copy(&self, thread_id: Uuid, candidate: &Candidate) {
        let engine = self.engine();
        let copy = match engine.agent_host().session_copy(&engine, thread_id).await {
            Ok(copy) => copy,
            Err(e) => {
                crate::log_legacy!("[KeepAlive] No session copy for thread {thread_id}: {e:?}");
                return;
            }
        };
        // Checked at the tick too. An eviction since then would cost a full
        // rewrite for nothing.
        if !copy.shares_the_prefix() {
            crate::log_legacy!(
                "[KeepAlive] Thread {thread_id} lost its appended prompt; no copy beat"
            );
            return;
        }
        let launched = std::time::Instant::now();
        let ask = crate::runtime::SessionCopyAsk {
            max_turns: KEEP_ALIVE_COPY_MAX_TURNS,
            deadline: tokio::time::Instant::now() + KEEP_ALIVE_COPY_TIMEOUT,
            timeout_message: format!(
                "the copy did not answer within {} seconds",
                KEEP_ALIVE_COPY_TIMEOUT.as_secs()
            ),
        };
        let args = copy.spawn_args(engine.workspace_path(), thread_id);
        if !candidate.cache_matches(args.model, args.reasoning_effort) {
            return;
        }
        let reply = match engine
            .agent_registry()
            .ask_session_copy(
                &crate::runtime::CodingAgent::ClaudeCode.agent_id(),
                args,
                KEEP_ALIVE_PROMPT,
                &[],
                ask,
            )
            .await
        {
            Ok(reply) => reply,
            Err(e) => {
                crate::log_legacy!("[KeepAlive] Copy beat failed for thread {thread_id}: {e}");
                return;
            }
        };
        if let Some(usage) = reply.cost.cli_usage().filter(|usage| {
            !held_context(
                u64::from(usage.cache_read_tokens),
                u64::from(usage.input_tokens),
            )
        }) {
            log_missed_beat(
                thread_id,
                "session-copy",
                Some(&copy.model_of(&reply)),
                u64::from(usage.cache_read_tokens),
                u64::from(usage.input_tokens),
            );
        }
        record_copy_usage(
            &self.event_bus,
            thread_id,
            &copy.model_of(&reply),
            copy.effort(),
            &reply,
            launched.elapsed(),
        )
        .await;
        if let Err(e) = reply.answer {
            crate::log_legacy!(
                "[KeepAlive] Copy beat for thread {thread_id} ended without a word: {e}"
            );
        }
    }

    /// Send a Lucidos Agent thread's remembered request again, in the
    /// background. It claims no thread and writes no event but its capture.
    /// With every beat slot taken, it waits for the next tick.
    fn send_prefill_beat(
        self: &Arc<Self>,
        thread_id: Uuid,
        cut: PrefillCut,
        candidate: &Candidate,
    ) {
        let Some(pair) = self.state.remembered_requests.pair(thread_id, Utc::now()) else {
            return;
        };
        let body = cut_body(&pair, cut);
        if !candidate.cache_matches(Some(&body.model), body.reasoning_effort.as_deref()) {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move {
            let Some(_slot) = service.state.remembered_requests.claim_slot() else {
                return;
            };
            service
                .state
                .keep_alive_beats
                .lock()
                .unwrap()
                .insert(thread_id, std::time::Instant::now());
            let provider = service.engine().current_provider();
            let store = &service.state.remembered_requests;
            beat_once(
                &service.event_bus,
                store,
                provider.as_ref(),
                thread_id,
                &pair,
                cut,
            )
            .await;
        });
    }
}

fn cut_body(pair: &PrefillPair, cut: PrefillCut) -> &PrefillBody {
    match cut {
        PrefillCut::Stable => &pair.stable,
        PrefillCut::Whole => &pair.whole,
    }
}

/// Send one prefill beat, record what it cost, and judge it by its usage
/// block, never its stop reason (ADR 0556). It takes no engine, so it cannot
/// claim the thread or delay a turn.
pub(super) async fn beat_once(
    bus: &EventBus,
    store: &super::RememberedRequests,
    llm: &dyn crate::llm::LlmProvider,
    thread_id: Uuid,
    pair: &Arc<PrefillPair>,
    cut: PrefillCut,
) {
    let body = cut_body(pair, cut);
    let Some(provider) = body.provider else {
        return;
    };
    let first = store.unproven(provider);
    let started = std::time::Instant::now();
    let reply = crate::engine::AuxCapture::new(
        bus,
        thread_id,
        crate::engine::ContextPurpose::CacheKeepAlive,
    )
    .prefill(llm, body)
    .await;
    let outcome = match reply {
        Ok(beat) => {
            let usage = beat.usage.unwrap_or_default();
            let outcome = judge_beat(&usage, body.output_cap);
            if !held_context(
                u64::from(usage.cache_read_tokens),
                u64::from(usage.input_tokens),
            ) {
                log_missed_beat(
                    thread_id,
                    "prefill",
                    Some(&body.model),
                    u64::from(usage.cache_read_tokens),
                    u64::from(usage.input_tokens),
                );
            }
            outcome
        }
        Err(e) if first && e.is::<crate::llm::prefill::PrefillRefused>() => {
            crate::log_legacy!(
                "[KeepAlive] {} refused its first prefill beat, so it beats no more \
                 until a restart: {e}",
                provider.as_str()
            );
            store.mark_unable(provider);
            return;
        }
        Err(e) => {
            crate::log_legacy!("[KeepAlive] Prefill beat failed for thread {thread_id}: {e}");
            return;
        }
    };
    match outcome {
        BeatOutcome::Read => {
            store.mark_proven(provider);
            store.refreshed(thread_id, pair, started);
        }
        BeatOutcome::Talkative => {
            crate::log_legacy!(
                "[KeepAlive] A prefill beat on {} wrote output, so it beats no more \
                 until a restart",
                provider.as_str()
            );
            store.mark_unable(provider);
            store.end_run(thread_id, pair);
        }
        BeatOutcome::Missed | BeatOutcome::Wrote => {
            crate::log_legacy!(
                "[KeepAlive] A prefill beat for thread {thread_id} missed the cache, \
                 so its run ends"
            );
            if let Some(until) = store.mark_missed(thread_id, pair, provider, Utc::now()) {
                crate::log_legacy!(
                    "[KeepAlive] {} missed {} beats in a row, so its beats pause until {until}",
                    provider.as_str(),
                    super::remembered_requests::MISSES_TO_PAUSE
                );
            }
        }
    }
}

/// What one prefill beat's usage block says it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BeatOutcome {
    /// It read the entry and wrote nothing worth counting.
    Read,
    /// It generated more output than its body allows.
    Talkative,
    /// It wrote over [`BEAT_WRITE_SHARE`] of its input: the cache moved.
    Wrote,
    /// The beat did not hold the context.
    Missed,
}

/// The share of a beat's input it may write before the run ends. A beat
/// reads a prefix the turn wrote, so any real write means it no longer
/// matches.
const BEAT_WRITE_SHARE: f64 = 0.02;

pub(super) fn judge_beat(usage: &crate::engine::ApiUsage, output_cap: Option<u32>) -> BeatOutcome {
    if output_cap.is_some_and(|cap| usage.output_tokens > cap) {
        return BeatOutcome::Talkative;
    }
    let input = f64::from(usage.input_tokens);
    let wrote = f64::from(usage.cache_creation_tokens);
    if wrote > BEAT_WRITE_SHARE * input {
        BeatOutcome::Wrote
    } else if !held_context(
        u64::from(usage.cache_read_tokens),
        u64::from(usage.input_tokens),
    ) {
        BeatOutcome::Missed
    } else {
        BeatOutcome::Read
    }
}

/// Record a copy's spend even when it returned no usable answer.
async fn record_copy_usage(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    model: &str,
    effort: Option<&str>,
    reply: &crate::runtime::SessionCopyReply,
    elapsed: std::time::Duration,
) {
    let detail = crate::engine::model_call::CallDetail {
        telemetry_owned_by_cli: true,
        reasoning_effort: effort.map(str::to_string),
        duration_ms: u64::try_from(elapsed.as_millis()).ok(),
        ..Default::default()
    };
    let capture = crate::engine::AuxCapture::new(
        bus,
        thread_id,
        crate::engine::ContextPurpose::CacheKeepAlive,
    );
    crate::engine::session_copy::record_session_copy_cost(
        reply,
        &capture,
        model,
        KEEP_ALIVE_PROMPT.chars().count(),
        detail,
    )
    .await;
}

#[cfg(test)]
#[path = "keep_alive_tests.rs"]
mod tests;
