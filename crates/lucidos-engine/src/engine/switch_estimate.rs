use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::cache_ttl::{CacheTtl, WriteSplit};
use super::handoff_estimate::thread_model;
use crate::engine::handoff_state::thread_context;
use crate::engine::session_capture_sql::{
    begin_latest_capture_read, current_session_capture_sql, last_cache_refresh_started_sql,
};
use crate::llm::model_prices::{price_of, ModelPrice};
use crate::runtime::agent_registry::AgentRegistry;
use crate::runtime::intelligence_ladder::{model_run_by, runs_same_model};
use crate::runtime::CodingAgent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchSubject {
    CodingAgent(CodingAgent),
    LucidosAgent,
}

impl SwitchSubject {
    fn run_model(self, registry: &AgentRegistry, model: &str) -> String {
        match self {
            Self::CodingAgent(agent) => model_run_by(registry, &agent.agent_id(), model),
            Self::LucidosAgent => model.to_string(),
        }
    }

    fn same_model(self, registry: &AgentRegistry, a: &str, b: &str) -> bool {
        match self {
            Self::CodingAgent(agent) => runs_same_model(registry, &agent.agent_id(), a, b),
            Self::LucidosAgent => a == b,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitchTarget {
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SwitchEstimate {
    pub context_tokens: Option<u64>,
    pub rebuilds_cache: CacheRebuild,
    pub extra_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheRebuild {
    Yes,
    No,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheRemaining {
    Warm(i64),
    Cold,
    Unknown,
}

#[doc(hidden)]
pub fn estimate(
    context_tokens: Option<u64>,
    warmth: CacheRemaining,
    changes: bool,
    ttl: CacheTtl,
    from: Option<&ModelPrice>,
    to: Option<&ModelPrice>,
) -> SwitchEstimate {
    let rebuilds_cache = match warmth {
        _ if !changes || context_tokens.is_none_or(|t| t == 0) => CacheRebuild::No,
        CacheRemaining::Warm(_) => CacheRebuild::Yes,
        CacheRemaining::Cold => CacheRebuild::No,
        CacheRemaining::Unknown => CacheRebuild::Unknown,
    };
    let extra_cost_usd = match (rebuilds_cache, context_tokens, from, to) {
        (CacheRebuild::Yes | CacheRebuild::Unknown, Some(tokens), Some(from), Some(to)) => {
            let write = to.input * ttl.write_share(to.cache);
            let read = from.input * from.cache.read;
            Some(tokens as f64 * (write - read).max(0.0) / 1e6)
        }
        _ => None,
    };
    SwitchEstimate {
        context_tokens,
        rebuilds_cache,
        extra_cost_usd,
    }
}

pub async fn last_turn_settings(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<(Option<String>, Option<String>), sqlx::Error> {
    let mut tx = begin_latest_capture_read(pool).await?;
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(&format!(
        "SELECT payload->>'model', payload->>'reasoning_effort' FROM events \
          WHERE thread_id = $1 AND {} \
          ORDER BY sequence DESC LIMIT 1",
        current_session_capture_sql("$1")
    ))
    .bind(thread_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.unwrap_or((None, None)))
}

pub async fn switch_estimate(
    pool: &PgPool,
    registry: &AgentRegistry,
    thread_id: Uuid,
    subject: SwitchSubject,
    current: (Option<String>, Option<String>),
    target: &SwitchTarget,
) -> Result<SwitchEstimate, sqlx::Error> {
    let (current_model, current_effort) = current;
    let current_model = match current_model {
        Some(model) => Some(model),
        None => thread_model(pool, thread_id).await?,
    };
    let model_changes = match (&current_model, &target.model) {
        (Some(current), Some(target)) => !subject.same_model(registry, current, target),
        _ => false,
    };
    let effort_changes = match (&current_effort, &target.effort) {
        (Some(current), Some(target)) => current != target,
        _ => false,
    };
    let context_tokens = thread_context(pool, thread_id).await?.input_tokens;
    let (age_secs, ttl) = cache_age_and_ttl(pool, thread_id).await?;
    let warmth = remaining_of(age_secs, ttl);
    let price = |model: &Option<String>| {
        model
            .as_deref()
            .and_then(|model| price_of(&subject.run_model(registry, model)))
    };
    let from = price(&current_model);
    let to = match &target.model {
        Some(_) => price(&target.model),
        None => from,
    };
    Ok(estimate(
        context_tokens,
        warmth,
        model_changes || effort_changes,
        ttl,
        from.as_ref(),
        to.as_ref(),
    ))
}

#[doc(hidden)]
pub fn remaining_of(age_secs: Option<f64>, ttl: CacheTtl) -> CacheRemaining {
    let Some(age) = age_secs else {
        return CacheRemaining::Cold;
    };
    let Some(lifetime) = ttl.lifetime() else {
        return CacheRemaining::Unknown;
    };
    match (lifetime.lifetime_secs() - age).floor() as i64 {
        secs if secs > 0 => CacheRemaining::Warm(secs),
        _ => CacheRemaining::Cold,
    }
}

/// INVARIANT: How warm `thread_id`'s cache is now. Cold when the thread has made no
/// main-session call. The age is computed in SQL, so no host clock enters.
pub async fn cache_remaining(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<CacheRemaining, sqlx::Error> {
    Ok(cache_remaining_and_ttl(pool, thread_id).await?.0)
}

pub async fn cache_remaining_and_ttl(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<(CacheRemaining, CacheTtl), sqlx::Error> {
    let (age_secs, ttl) = cache_age_and_ttl(pool, thread_id).await?;
    Ok((remaining_of(age_secs, ttl), ttl))
}

/// INVARIANT: Seconds since the thread's cache last refreshed (a turn request or a
/// keep-alive copy beat), and the TTL its latest cache write shows. A session
/// that reads the cache and reports no write has an unknown TTL. One that did
/// neither has no age, so nothing of its is warm.
async fn cache_age_and_ttl(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<(Option<f64>, CacheTtl), sqlx::Error> {
    let mut tx = begin_latest_capture_read(pool).await?;
    let age: Option<f64> = sqlx::query_scalar(&format!(
        "SELECT EXTRACT(EPOCH FROM now() - {})::float8",
        last_cache_refresh_started_sql("$1")
    ))
    .bind(thread_id)
    .fetch_one(&mut *tx)
    .await?;
    let shown = match last_cache_write_in(&mut tx, thread_id).await? {
        Some(write) => (age, write.ttl),
        None if session_read_cache_in(&mut tx, thread_id).await? => (age, CacheTtl::Unknown),
        None => (None, CacheTtl::Unknown),
    };
    tx.commit().await?;
    Ok(shown)
}

async fn session_read_cache_in(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM events \
          WHERE thread_id = $1 AND {} \
            AND (payload->'usage'->>'cache_read_tokens')::bigint > 0)",
        current_session_capture_sql("$1")
    ))
    .bind(thread_id)
    .fetch_one(conn)
    .await
}

pub struct CacheWrite {
    pub ttl: CacheTtl,
    pub model: Option<String>,
}

async fn last_cache_write_in(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<Option<CacheWrite>, sqlx::Error> {
    let write: Option<(sqlx::types::Json<WriteSplit>, Option<String>)> = sqlx::query_as(&format!(
        "SELECT payload->'usage', payload->>'model' FROM events \
          WHERE thread_id = $1 AND {} \
            AND (payload->'usage'->>'cache_creation_tokens')::bigint > 0 \
          ORDER BY sequence DESC LIMIT 1",
        current_session_capture_sql("$1")
    ))
    .bind(thread_id)
    .fetch_optional(conn)
    .await?;
    Ok(write.map(|(usage, model)| CacheWrite {
        ttl: CacheTtl::of_write(usage.0),
        model,
    }))
}

pub async fn last_cache_write(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<CacheWrite>, sqlx::Error> {
    let mut tx = begin_latest_capture_read(pool).await?;
    let write = last_cache_write_in(&mut tx, thread_id).await?;
    tx.commit().await?;
    Ok(write)
}
