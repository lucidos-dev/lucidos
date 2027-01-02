use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::event_bus::{BusEvent, EventBus};
use super::handoff_history::{
    advisory_calls_per_unit, advisory_fresh_tokens_median, thread_repo_sql, HistoryKey, FRESH_CALL,
};
use super::switch_estimate::{cache_remaining, last_cache_write, CacheRemaining};
use super::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::handoff_state::ThreadContext;
use crate::llm::model_prices::{price_of, CacheShares, ModelPrice};
use crate::runtime::intelligence_ladder::{IntelligenceLadder, IntelligenceRung};

use crate::engine::thread_events::{ContextCeiling, HANDOFF_FLOOR_TOKENS};
use lucidos_engine::engine::handoff_estimate::{
    thread_effort_in_force, thread_model, OFFER_DECLINE_HOLD_TOKENS,
};

pub const CALLS_PER_UNIT_FALLBACK: f64 = 40.0;

pub const FRESH_TOKENS_FALLBACK: f64 = 60_000.0;

#[doc(hidden)]
pub const NARRATIVE_OUTPUT_TOKENS: f64 = 4_000.0;

pub const CARD_CHECKPOINT: &str = "successor-card";

const MAX_NAME_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct CheckpointName(String);

impl CheckpointName {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let well_formed = !raw.is_empty()
            && raw.len() <= MAX_NAME_LEN
            && raw.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && raw
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if well_formed {
            Ok(Self(raw.to_string()))
        } else {
            Err(format!(
                "A checkpoint name is 1 to {MAX_NAME_LEN} lowercase letters, digits and hyphens, \
                 starting with a letter or digit. Got `{raw}`."
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

use crate::engine::thread_events::checkpoint::CheckpointProgress;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRun {
    pub name: CheckpointName,
    pub progress: Option<CheckpointProgress>,
}

impl CheckpointRun {
    pub fn parse(name: &str, progress: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            name: CheckpointName::parse(name)?,
            progress: progress.map(CheckpointProgress::parse).transpose()?,
        })
    }

    pub fn units_left(&self) -> u32 {
        self.progress.map_or(1, |p| p.units_left())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheWarmth {
    Warm,
    Cold,
    Unknown,
}

impl CacheWarmth {
    #[doc(hidden)]
    pub fn of_remaining(remaining: CacheRemaining) -> Self {
        match remaining {
            CacheRemaining::Warm(_) => Self::Warm,
            CacheRemaining::Cold => Self::Cold,
            CacheRemaining::Unknown => Self::Unknown,
        }
    }
}

pub async fn cache_warmth(pool: &PgPool, thread_id: Uuid) -> Result<CacheWarmth, sqlx::Error> {
    Ok(CacheWarmth::of_remaining(
        cache_remaining(pool, thread_id).await?,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct HandoffEstimate {
    pub pays: bool,
    /// The work left would cross the *context ceiling*, and at most half a
    /// fresh session's room is left below it. `pays` includes it.
    pub near_ceiling: bool,
    /// INVARIANT: `near_ceiling`, and a fresh session would finish the work below
    /// the ceiling. An older CLI states exactly that.
    pub reaches_ceiling: bool,
    /// The ceiling in force. `None` when this estimate does not read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceiling: Option<CeilingInForce>,
    /// The largest context that never pays.
    pub floor_tokens: u64,
    pub warmth: CacheWarmth,
    pub units_left: u32,
    pub calls_per_unit: f64,
    pub calls_left: f64,
    pub fresh_tokens: f64,
    pub saving_usd: f64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CeilingInForce {
    Off,
    /// A share of a context window the session never reported.
    Unknown,
    Tokens(u64),
}

impl CeilingInForce {
    fn of(ceiling: ContextCeiling, window: Option<u64>) -> Self {
        match (ceiling, ceiling.effective(window)) {
            (ContextCeiling::Off, _) => Self::Off,
            (_, Some(tokens)) => Self::Tokens(tokens),
            (_, None) => Self::Unknown,
        }
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CeilingReading {
    pub ceiling: CeilingInForce,
    /// `None` when the session is too short, or not growing.
    pub growth_per_call: Option<f64>,
}

impl CeilingReading {
    fn forecast(&self) -> Option<CeilingForecast> {
        match self.ceiling {
            CeilingInForce::Tokens(ceiling) => Some(CeilingForecast {
                ceiling: ceiling as f64,
                growth_per_call: self.growth_per_call?,
            }),
            CeilingInForce::Off | CeilingInForce::Unknown => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CeilingForecast {
    ceiling: f64,
    growth_per_call: f64,
}

impl CeilingForecast {
    fn crosses(&self, start: f64, calls_left: f64) -> bool {
        (start + calls_left * self.growth_per_call).round() > self.ceiling
    }

    /// INVARIANT: Compares sizes, never a count of later handoffs. More calls left
    /// can turn this on, and never off.
    fn is_near(&self, context_tokens: f64, fresh_tokens: f64, calls_left: f64) -> bool {
        let fresh_room = self.ceiling - fresh_tokens;
        self.crosses(context_tokens, calls_left)
            && fresh_room > 0.0
            && 2.0 * (self.ceiling - context_tokens) <= fresh_room
    }
}

async fn ceiling_reading(pool: &PgPool, thread_id: Uuid) -> Result<CeilingReading, sqlx::Error> {
    let window = crate::engine::handoff_state::session_reading(pool, thread_id)
        .await?
        .window;
    let ceiling = crate::engine::context_ceiling::ceiling_of(pool, thread_id).await?;
    Ok(CeilingReading {
        ceiling: CeilingInForce::of(ceiling, window),
        growth_per_call: crate::engine::handoff_state::session_growth(pool, thread_id, FRESH_CALL)
            .await?,
    })
}

/// INVARIANT: What one token costs this session, in USD.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionRates {
    write: f64,
    read: f64,
    output: f64,
}

impl SessionRates {
    #[doc(hidden)]
    pub fn new(price: &ModelPrice, write_share: f64) -> Self {
        let input = price.input / 1e6;
        Self {
            write: input * write_share,
            read: input * price.cache.read,
            output: price.output / 1e6,
        }
    }
}

/// INVARIANT: A session that reports no cache write is billed plain input for the
/// tokens it adds, so its write share is one.
async fn session_write_share(
    pool: &PgPool,
    thread_id: Uuid,
    cache: CacheShares,
) -> Result<f64, sqlx::Error> {
    Ok(last_cache_write(pool, thread_id)
        .await?
        .map_or(1.0, |write| write.ttl.write_share(cache)))
}

#[doc(hidden)]
pub fn estimate(
    context_tokens: u64,
    rates: &SessionRates,
    units_left: u32,
    calls_per_unit: f64,
    fresh_tokens: f64,
    warmth: CacheWarmth,
    ceiling: Option<CeilingReading>,
) -> HandoffEstimate {
    let calls_left = f64::from(units_left) * calls_per_unit;
    let saved_per_call = (context_tokens as f64 - fresh_tokens).max(0.0);
    let mut saving_usd = calls_left * saved_per_call * rates.read;
    let mut cost_usd = fresh_tokens * rates.write;
    match warmth {
        CacheWarmth::Warm => {
            cost_usd += context_tokens as f64 * rates.read + NARRATIVE_OUTPUT_TOKENS * rates.output;
        }
        CacheWarmth::Cold => {
            saving_usd += context_tokens as f64 * rates.write;
        }
        // INVARIANT: Neither a narrative turn's warm read nor a cold rewrite can be
        // claimed, so only the calls left weigh. The handoff takes the brief.
        CacheWarmth::Unknown => {}
    }
    let above_floor = context_tokens > HANDOFF_FLOOR_TOKENS;
    let forecast = ceiling.and_then(|c| c.forecast());
    let near_ceiling = above_floor
        && saving_usd > 0.0
        && forecast.is_some_and(|f| f.is_near(context_tokens as f64, fresh_tokens, calls_left));
    let reaches_ceiling =
        near_ceiling && forecast.is_some_and(|f| !f.crosses(fresh_tokens, calls_left));
    HandoffEstimate {
        pays: near_ceiling || (above_floor && saving_usd > cost_usd),
        near_ceiling,
        reaches_ceiling,
        ceiling: ceiling.map(|c| c.ceiling),
        floor_tokens: HANDOFF_FLOOR_TOKENS,
        warmth,
        units_left,
        calls_per_unit,
        calls_left,
        fresh_tokens,
        saving_usd,
        cost_usd,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OtherBackendRungs {
    pub coding_agent: lucidos_core::runtime::AgentId,
    pub floor_rung: IntelligenceRung,
    pub risk_rung: Option<IntelligenceRung>,
}

impl OtherBackendRungs {
    pub fn on_ladder(
        ladder: &IntelligenceLadder,
        refused: impl Fn(&lucidos_core::runtime::AgentId, &str) -> bool,
    ) -> Option<Self> {
        if !ladder.climbs {
            return None;
        }
        let coding_agent = ladder.coding_agent.clone()?;
        let runs = |rung: &&IntelligenceRung| !refused(&coding_agent, &rung.model);
        let floor = ladder.default_intelligence_rung.as_ref().filter(runs)?;
        let at = ladder.on_position_of(floor)?;
        let on = ladder.pairs();
        let risk_rung = on
            .get(at + 1)
            .filter(|_| at + 2 < on.len())
            .filter(runs)
            .cloned();
        Some(Self {
            coding_agent,
            floor_rung: floor.clone(),
            risk_rung,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FloorRungs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_rung: Option<IntelligenceRung>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_rung: Option<IntelligenceRung>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_backends: Vec<OtherBackendRungs>,
}

impl FloorRungs {
    #[doc(hidden)]
    pub fn offered(
        on: &[IntelligenceRung],
        default_at: Option<usize>,
        thread_at: Option<usize>,
    ) -> Self {
        let (Some(default_at), Some(thread_at)) = (default_at, thread_at) else {
            return Self::default();
        };
        let below = |at: usize| on.get(at).filter(|_| thread_at < at).cloned();
        let risk_at = default_at + 1;
        Self {
            other_backends: Vec::new(),
            floor_rung: below(default_at),
            risk_rung: below(risk_at).filter(|_| risk_at + 1 < on.len()),
        }
    }

    pub fn on_ladder(
        ladder: &IntelligenceLadder,
        thread: Option<&IntelligenceRung>,
        refused: impl Fn(&lucidos_core::runtime::AgentId, &str) -> bool,
    ) -> Self {
        if !ladder.climbs {
            return Self::default();
        }
        let at = |rung: &IntelligenceRung| ladder.on_position_of(rung);
        let offered = Self::offered(
            &ladder.pairs(),
            ladder.default_intelligence_rung.as_ref().and_then(at),
            thread.and_then(at),
        );
        let runs = |rung: &IntelligenceRung| {
            ladder
                .coding_agent
                .as_ref()
                .is_none_or(|agent| !refused(agent, &rung.model))
        };
        Self {
            floor_rung: offered.floor_rung.filter(runs),
            risk_rung: offered.risk_rung.filter(runs),
            ..offered
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StayReason {
    SmallContext,
    CostsMore,
    OpenChange,
    AlreadyHandedOff,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HandoffVerdict {
    pub name: CheckpointName,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<CheckpointProgress>,
    pub pays: Option<bool>,
    /// INVARIANT: Present exactly when `pays` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stay_reason: Option<StayReason>,
    pub estimate: Option<HandoffEstimate>,
    pub past_ceiling: bool,
    #[serde(flatten)]
    pub rungs: FloorRungs,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Readings {
    context_tokens: Option<u64>,
    model: Option<String>,
    reasoning_effort: Option<String>,
}

pub async fn handoff_verdict(
    pool: &PgPool,
    thread_id: Uuid,
    run: &CheckpointRun,
) -> Result<HandoffVerdict, sqlx::Error> {
    let readings = read_thread(pool, thread_id).await?;
    verdict_from(pool, thread_id, run, &readings, FloorRungs::default()).await
}

async fn verdict_from(
    pool: &PgPool,
    thread_id: Uuid,
    run: &CheckpointRun,
    readings: &Readings,
    offered: FloorRungs,
) -> Result<HandoffVerdict, sqlx::Error> {
    let context = crate::engine::handoff_state::thread_context(pool, thread_id).await?;
    let blocked = if !context.can_hand_off {
        Some(StayReason::AlreadyHandedOff)
    } else if holds_open_change(pool, thread_id).await? {
        Some(StayReason::OpenChange)
    } else {
        None
    };
    let eligible = blocked.is_none();
    let unknown = HandoffVerdict {
        name: run.name.clone(),
        progress: run.progress,
        pays: None,
        stay_reason: None,
        estimate: None,
        past_ceiling: super::context_ceiling::checkpoint_past_ceiling(pool, thread_id).await?,
        rungs: if eligible {
            offered
        } else {
            FloorRungs::default()
        },
    };
    let Some(readings) = PricedReadings::new(
        readings.context_tokens,
        readings.model.as_deref(),
        readings.reasoning_effort.as_deref(),
    ) else {
        return Ok(unknown);
    };
    let (inputs, warmth, ceiling) = tokio::try_join!(
        estimate_inputs(pool, thread_id, run.name.as_str(), readings),
        cache_warmth(pool, thread_id),
        ceiling_reading(pool, thread_id),
    )?;
    let mut estimate = inputs.estimate(run.units_left(), warmth, Some(ceiling));
    estimate.pays &= eligible;
    estimate.near_ceiling &= eligible;
    estimate.reaches_ceiling &= eligible;
    let unpaid = if inputs.context_tokens > HANDOFF_FLOOR_TOKENS {
        StayReason::CostsMore
    } else {
        StayReason::SmallContext
    };
    Ok(HandoffVerdict {
        pays: Some(estimate.pays),
        stay_reason: (!estimate.pays).then(|| blocked.unwrap_or(unpaid)),
        estimate: Some(estimate),
        ..unknown
    })
}

struct EstimateInputs {
    context_tokens: u64,
    rates: SessionRates,
    calls_per_unit: f64,
    fresh_tokens: f64,
}

impl EstimateInputs {
    fn estimate(
        &self,
        units_left: u32,
        warmth: CacheWarmth,
        ceiling: Option<CeilingReading>,
    ) -> HandoffEstimate {
        estimate(
            self.context_tokens,
            &self.rates,
            units_left,
            self.calls_per_unit,
            self.fresh_tokens,
            warmth,
            ceiling,
        )
    }
}

struct PricedReadings<'a> {
    context_tokens: u64,
    model: &'a str,
    reasoning_effort: Option<&'a str>,
    price: ModelPrice,
}

impl<'a> PricedReadings<'a> {
    fn new(
        context_tokens: Option<u64>,
        model: Option<&'a str>,
        reasoning_effort: Option<&'a str>,
    ) -> Option<Self> {
        let model = model?;
        Some(Self {
            context_tokens: context_tokens?,
            model,
            reasoning_effort,
            price: price_of(model)?,
        })
    }
}

async fn estimate_inputs(
    pool: &PgPool,
    thread_id: Uuid,
    checkpoint: &str,
    readings: PricedReadings<'_>,
) -> Result<EstimateInputs, sqlx::Error> {
    let calls_per_unit = async {
        let key = HistoryKey {
            repo: thread_repo(pool, thread_id).await?,
            name: checkpoint.to_string(),
            model: readings.model.to_string(),
            reasoning_effort: readings.reasoning_effort.map(str::to_string),
        };
        advisory_calls_per_unit(pool, key, readings.context_tokens).await
    };
    let (calls_per_unit, fresh_tokens, write_share) = tokio::try_join!(
        calls_per_unit,
        advisory_fresh_tokens_median(pool),
        session_write_share(pool, thread_id, readings.price.cache),
    )?;
    Ok(EstimateInputs {
        context_tokens: readings.context_tokens,
        rates: SessionRates::new(&readings.price, write_share),
        calls_per_unit: calls_per_unit.unwrap_or(CALLS_PER_UNIT_FALLBACK),
        fresh_tokens: fresh_tokens.unwrap_or(FRESH_TOKENS_FALLBACK),
    })
}

#[doc(hidden)]
pub fn offer_held_back(declined_at: Option<u64>, current: u64) -> bool {
    declined_at
        .is_some_and(|d| (d..=d.saturating_add(OFFER_DECLINE_HOLD_TOKENS)).contains(&current))
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CardVerdict {
    pub warm: bool,
    pub cold: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cold_at: Option<DateTime<Utc>>,
    pub fresh_ratio: f64,
}

pub async fn card_verdict(
    pool: &PgPool,
    thread_id: Uuid,
    context: &ThreadContext,
    reasoning_effort: Option<&str>,
) -> Result<Option<CardVerdict>, sqlx::Error> {
    let Some(context_tokens) = context.input_tokens else {
        return Ok(None);
    };
    let model = thread_model(pool, thread_id).await?;
    let Some(readings) =
        PricedReadings::new(Some(context_tokens), model.as_deref(), reasoning_effort)
    else {
        return Ok(None);
    };
    let eligible = async {
        let declined = crate::engine::handoff_state::latest_offer_decline(pool, thread_id).await?;
        Ok(context.can_hand_off
            && !offer_held_back(declined, context_tokens)
            && !holds_open_change(pool, thread_id).await?)
    };
    let cache_state = async {
        Ok(match cache_remaining(pool, thread_id).await? {
            CacheRemaining::Unknown => (CacheWarmth::Unknown, None),
            CacheRemaining::Cold => (CacheWarmth::Cold, None),
            CacheRemaining::Warm(secs) => (
                CacheWarmth::Cold,
                Some(Utc::now() + chrono::Duration::seconds(secs)),
            ),
        })
    };
    let (inputs, eligible, (after_warm, cold_at)) = tokio::try_join!(
        estimate_inputs(pool, thread_id, CARD_CHECKPOINT, readings),
        eligible,
        cache_state,
    )?;
    let shows = |warmth| eligible && inputs.estimate(1, warmth, None).pays;
    Ok(Some(CardVerdict {
        warm: shows(CacheWarmth::Warm),
        cold: shows(after_warm),
        cold_at,
        fresh_ratio: inputs.context_tokens as f64 / inputs.fresh_tokens.max(1.0),
    }))
}

pub async fn record_checkpoint(
    bus: &EventBus,
    pool: &PgPool,
    thread_id: Uuid,
    run: &CheckpointRun,
    offered: bool,
    floor: Option<FloorRungs>,
    actor: Option<MessageOrigin>,
) -> Result<HandoffVerdict, Box<dyn std::error::Error + Send + Sync>> {
    let readings = read_thread(pool, thread_id).await?;
    let default_floor = floor.is_some();
    let verdict = verdict_from(pool, thread_id, run, &readings, floor.unwrap_or_default()).await?;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::HandoffCheckpointReached {
            name: run.name.as_str().to_string(),
            progress: run.progress,
            context_tokens: readings.context_tokens,
            model: readings.model,
            reasoning_effort: readings.reasoning_effort,
            offered,
            pays: verdict.pays,
            default_floor,
            floor_rung: verdict.rungs.floor_rung.clone(),
            risk_rung: verdict.rungs.risk_rung.clone(),
        },
        meta: EventMeta::with_actor(actor),
    })
    .await?;
    Ok(verdict)
}

async fn read_thread(pool: &PgPool, thread_id: Uuid) -> Result<Readings, sqlx::Error> {
    Ok(Readings {
        context_tokens: crate::engine::handoff_state::thread_context(pool, thread_id)
            .await?
            .input_tokens,
        model: thread_model(pool, thread_id).await?,
        reasoning_effort: thread_effort_in_force(pool, thread_id).await?,
    })
}

/// INVARIANT: Whether `thread_id` holds a change the user may be applying: a pending
/// one, one applying now, or one in the landing lane. A handoff starts new
/// work on the branch, so an Apply waiting on this hardening would fail.
async fn holds_open_change(pool: &PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM changes WHERE thread_id = $1 AND status = $2) \
             OR EXISTS (SELECT 1 FROM thread_summaries \
                         WHERE thread_id = $1 AND apply_in_flight)",
    )
    .bind(thread_id)
    .bind(crate::core::changes::ChangeStatus::Pending)
    .fetch_one(pool)
    .await?;
    Ok(open || crate::engine::handoff_state::awaits_landing(pool, thread_id).await?)
}

async fn thread_repo(pool: &PgPool, thread_id: Uuid) -> Result<Option<String>, sqlx::Error> {
    let sql = format!(
        "SELECT {} FROM thread_summaries t WHERE t.thread_id = $1",
        thread_repo_sql("t")
    );
    Ok(sqlx::query_scalar::<_, Option<String>>(&sql)
        .bind(thread_id)
        .fetch_optional(pool)
        .await?
        .flatten())
}

#[cfg(test)]
#[path = "handoff_estimate_tests.rs"]
mod handoff_estimate_tests;
