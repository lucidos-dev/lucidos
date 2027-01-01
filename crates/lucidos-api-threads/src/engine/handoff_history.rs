use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::{stream, StreamExt, TryStreamExt};
use sqlx::{postgres::PgConnectOptions, PgPool};
use tokio::{sync::OnceCell, time::Instant};
use uuid::Uuid;

use super::thread_events::{ThreadEvent, WakeMode};
use crate::engine::handoff_state::MAX_HANDOFF_HOPS;
use crate::engine::question_park_sql::{closes_question_sql, turn_moved_on_event_types_sql};
use crate::engine::session_capture_sql::MAIN_SESSION_CAPTURE;
use crate::engine::todo_state::CHILD_RESOLUTION_EVENT_TYPES;

const MIN_SAMPLES: usize = 3;

#[doc(hidden)]
pub const RECENT_SAMPLES: usize = 20;

const CANDIDATE_RUNS: i64 = 60;
const SAMPLE_CONCURRENCY: usize = 8;
const HISTORY_TTL: Duration = Duration::from_secs(60);

#[doc(hidden)]
pub const FRESH_CALL: i64 = 10;

/// INVARIANT: A SQL predicate: the `CodingAgentIdled` row aliased `idle` is a *clean
/// turn end*. Its turn finished on a `ResponseGenerated`, and at the idle no
/// question is open, no event wait is live, no sub-thread is awaited and no
/// message is unread. A
/// question stays open until a park-ending event, as the restart preserve
/// guard reads it. Unread follows the composer's `agentHoldsUnreadMessage`:
/// newer than the newest input read, and a thread with no reads holds none.
/// The idle of a session that handed off is none: its successor session
/// carries the work on.
///
/// Queries the per-thread `te`, `input_reads` and `child_waits` CTEs rather than `events`
/// directly: without a `(thread_id, event_type, sequence)` index, Postgres
/// plans correlated `CodingAgentInputRead` lookups as a `BitmapAnd` against
/// `idx_events_type_created` across the whole table on every `(idle, m)` pair.
pub(crate) fn clean_turn_end_sql(idle: &str) -> String {
    let before_idle = |alias: &str| format!("{alias}.sequence < {idle}.sequence");
    let terminators = ThreadEvent::TERMINATOR_EVENT_TYPES
        .iter()
        .map(|t| format!("'{t}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{idle}.event_type = 'CodingAgentIdled' AND {idle}.payload->>'reason' IS NULL \
         AND (SELECT t.event_type FROM te t WHERE {t_before} \
                AND t.event_type IN ({terminators}) \
              ORDER BY t.sequence DESC LIMIT 1) = 'ResponseGenerated' \
         AND NOT EXISTS (SELECT 1 FROM te q WHERE {q_before} \
               AND q.event_type = 'UserQuestionAsked' \
               AND NOT EXISTS (SELECT 1 FROM te p WHERE {p_before} \
                     AND p.sequence > q.sequence \
                     AND {closes})) \
         AND NOT EXISTS (SELECT 1 FROM te w WHERE {w_before} \
               AND w.event_type = 'EventWaitStarted' \
               AND NOT EXISTS (SELECT 1 FROM te r WHERE {r_before} \
                     AND r.event_type IN ('EventWaitDelivered', 'EventWaitExpired', \
                                          'EventWaitCanceled') \
                     AND r.payload->>'wait_id' = w.payload->>'wait_id')) \
         AND NOT EXISTS (SELECT 1 FROM child_waits cw \
               WHERE cw.spawned_at < {idle}.created \
                 AND cw.resolved_seq > {idle}.sequence) \
         AND NOT EXISTS (SELECT 1 FROM te m WHERE {m_before} \
               AND m.event_type = 'MessageReceived' \
               AND NOT EXISTS (SELECT 1 FROM te x WHERE {x_before} \
                     AND x.event_type = 'QueuedMessageRemoved' \
                     AND x.payload->>'removed_message_id' = m.id::text) \
               AND m.sequence > (SELECT max(ir.src_seq) FROM input_reads ir \
                    WHERE ir.sequence < {idle}.sequence)) \
         AND NOT EXISTS (SELECT 1 FROM te ho WHERE {ho_before} \
               AND ho.event_type = 'SessionHandedOff' \
               AND NOT EXISTS (SELECT 1 FROM te ss WHERE {ss_before} \
                     AND {ho_ended}))",
        t_before = before_idle("t"),
        q_before = before_idle("q"),
        p_before = before_idle("p"),
        closes = closes_question_sql("q", "p"),
        w_before = before_idle("w"),
        r_before = before_idle("r"),
        m_before = before_idle("m"),
        x_before = before_idle("x"),
        ho_before = before_idle("ho"),
        ss_before = before_idle("ss"),
        ho_ended = crate::engine::handoff_sql::ends_handoff_sql("ss", "ho"),
    )
}

/// INVARIANT: The children `$1` waited on, each with its spawn time and the
/// sequence of its first resolution here. One still awaited reads as resolved
/// after every event.
///
/// The resolution itself proves parentage, because a detachment clears the
/// child's parent link. Only a child awaited now is found by that link.
///
/// A child held in the *Thread Queue* has no summary row before admission, and
/// never gets one if the entry is dropped. Its `ThreadQueued` event dates the spawn.
fn child_waits_sql() -> String {
    let queued = |child: &str| {
        format!(
            "LEFT JOIN LATERAL ( \
               SELECT e.created, e.payload->'data'->'request'->>'wake_mode' AS wake_mode \
                 FROM events e WHERE e.event_type = 'ThreadQueued' \
                  AND ((e.payload->'data')->>'thread_id') = {child}::text \
                ORDER BY e.sequence LIMIT 1 \
             ) q ON TRUE"
        )
    };
    format!(
        "resolved AS MATERIALIZED ( \
           SELECT (payload->>'child_thread_id')::uuid AS child, min(sequence) AS seq FROM te \
            WHERE event_type IN ({resolutions}) GROUP BY 1 \
         ), \
         child_waits AS MATERIALIZED ( \
           SELECT LEAST(k.created_at, q.created) AS spawned_at, r.seq AS resolved_seq \
             FROM resolved r LEFT JOIN thread_summaries k ON k.thread_id = r.child \
             {queued_resolved} \
            WHERE COALESCE(k.wake_mode, q.wake_mode) IS DISTINCT FROM '{no_wake}' \
           UNION ALL \
           SELECT LEAST(k.created_at, q.created), 9223372036854775807 FROM thread_summaries k \
             {queued_awaited} \
            WHERE k.parent_thread_id = $1 AND k.awaited_by_parent \
              AND k.wake_mode IS DISTINCT FROM '{no_wake}' \
              AND NOT EXISTS (SELECT 1 FROM resolved r WHERE r.child = k.thread_id) \
           UNION ALL \
           SELECT w.queued_at, 9223372036854775807 FROM thread_queue w \
            WHERE w.thread_id IS NOT NULL AND w.request->>'parent_thread_id' = $1::text \
              AND w.request->>'wake_mode' IS DISTINCT FROM '{no_wake}' \
              AND NOT EXISTS (SELECT 1 FROM resolved r WHERE r.child = w.thread_id) \
              AND NOT EXISTS (SELECT 1 FROM thread_summaries k WHERE k.thread_id = w.thread_id) \
         )",
        resolutions = child_resolution_types_sql(),
        queued_resolved = queued("r.child"),
        queued_awaited = queued("k.thread_id"),
        no_wake = WakeMode::NoWake.as_str(),
    )
}

fn child_resolution_types_sql() -> String {
    CHILD_RESOLUTION_EVENT_TYPES
        .map(|t| format!("'{t}'"))
        .join(",")
}

fn sample_calls_lifecycle_types_sql() -> String {
    let terminators = ThreadEvent::TERMINATOR_EVENT_TYPES
        .iter()
        .map(|t| format!("'{t}'"))
        .collect::<Vec<_>>()
        .join(",");
    let moved_on = turn_moved_on_event_types_sql();
    let resolutions = child_resolution_types_sql();
    format!(
        "{terminators}, {moved_on}, {resolutions}, \
         'CodingAgentIdled', 'UserQuestionAsked', 'UserQuestionAnswered', \
         'CodingAgentToolResult', 'EventWaitStarted', 'EventWaitDelivered', \
         'EventWaitExpired', 'EventWaitCanceled', 'MessageReceived', \
         'QueuedMessageRemoved', 'CodingAgentInputRead', 'SessionHandedOff', \
         'SessionStarted', 'SessionHandoffWithdrawn', 'ResponseCanceled', \
         'ResponseFailed', 'SuccessorThreadSpawned'"
    )
}

pub(crate) fn thread_repo_sql(alias: &str) -> String {
    format!("COALESCE({alias}.cc_repo_id, {alias}.coding_agent_folder)")
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HistoryKey {
    pub repo: Option<String>,
    pub name: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Sample {
    context_tokens: u64,
    calls_per_unit: f64,
}

type CacheSlot<V> = Arc<OnceCell<TimedValue<V>>>;
type HistoryCache<K, V> = Mutex<Vec<PoolHistory<K, V>>>;

struct PoolHistory<K, V> {
    options: Weak<PgConnectOptions>,
    entries: HashMap<K, CacheSlot<V>>,
}

struct TimedValue<V> {
    value: V,
    expires_at: Instant,
}

static SAMPLE_CACHE: HistoryCache<HistoryKey, Arc<[Sample]>> = Mutex::new(Vec::new());
static FRESH_CACHE: HistoryCache<(), Option<f64>> = Mutex::new(Vec::new());

async fn cached<K: Eq + Hash, V: Clone>(
    cache: &HistoryCache<K, V>,
    pool: &PgPool,
    key: K,
    load: impl Future<Output = Result<V, sqlx::Error>>,
) -> Result<V, sqlx::Error> {
    // INVARIANT: SQLx gives each pool its own options Arc. A weak reference
    // identifies clones of that pool without keeping its connections alive.
    let options = Arc::downgrade(&pool.connect_options());
    let slot = {
        let mut pools = cache.lock().expect("history cache lock");
        pools.retain(|entry| entry.options.strong_count() != 0);
        let index = pools
            .iter()
            .position(|entry| entry.options.ptr_eq(&options));
        let entries = match index {
            Some(index) => &mut pools[index].entries,
            None => {
                pools.push(PoolHistory {
                    options,
                    entries: HashMap::new(),
                });
                &mut pools.last_mut().expect("just inserted pool").entries
            }
        };
        let now = Instant::now();
        entries.retain(|_, slot| {
            let in_flight = Arc::strong_count(slot) > 1;
            slot.get().map_or(in_flight, |entry| now < entry.expires_at)
        });
        entries.entry(key).or_default().clone()
    };
    let entry = slot
        .get_or_try_init(|| async {
            let value = load.await?;
            Ok::<_, sqlx::Error>(TimedValue {
                value,
                expires_at: Instant::now() + HISTORY_TTL,
            })
        })
        .await?;
    Ok(entry.value.clone())
}

pub(super) async fn advisory_calls_per_unit(
    pool: &PgPool,
    key: HistoryKey,
    context_tokens: u64,
) -> Result<Option<f64>, sqlx::Error> {
    let samples = cached(&SAMPLE_CACHE, pool, key.clone(), async {
        Ok(samples(pool, &key).await?.into())
    })
    .await?;
    Ok(median_calls_per_unit(&samples, context_tokens))
}

pub(super) async fn advisory_fresh_tokens_median(
    pool: &PgPool,
) -> Result<Option<f64>, sqlx::Error> {
    cached(&FRESH_CACHE, pool, (), fresh_tokens_median(pool)).await
}

#[cfg(test)]
async fn calls_per_unit(
    pool: &PgPool,
    key: &HistoryKey,
    context_tokens: u64,
) -> Result<Option<f64>, sqlx::Error> {
    Ok(median_calls_per_unit(
        &samples(pool, key).await?,
        context_tokens,
    ))
}

fn median_calls_per_unit(samples: &[Sample], context_tokens: u64) -> Option<f64> {
    let in_band = |s: &&Sample| {
        s.context_tokens.saturating_mul(2) >= context_tokens
            && s.context_tokens <= context_tokens.saturating_mul(2)
    };
    let band: Vec<f64> = samples
        .iter()
        .filter(in_band)
        .map(|s| s.calls_per_unit)
        .collect();
    median_of_recent(&band).or_else(|| {
        let all: Vec<f64> = samples.iter().map(|s| s.calls_per_unit).collect();
        median_of_recent(&all)
    })
}

#[doc(hidden)]
pub fn median_of_recent(values: &[f64]) -> Option<f64> {
    let mut recent: Vec<f64> = values.iter().take(RECENT_SAMPLES).copied().collect();
    if recent.len() < MIN_SAMPLES {
        return None;
    }
    recent.sort_by(f64::total_cmp);
    let mid = recent.len() / 2;
    Some(if recent.len().is_multiple_of(2) {
        (recent[mid - 1] + recent[mid]) / 2.0
    } else {
        recent[mid]
    })
}

#[derive(sqlx::FromRow)]
struct CheckpointRow {
    thread_id: Uuid,
    sequence: i64,
    context_tokens: Option<i64>,
    done: Option<i32>,
    total: Option<i32>,
}

async fn samples(pool: &PgPool, key: &HistoryKey) -> Result<Vec<Sample>, sqlx::Error> {
    let sql = format!(
        "SELECT e.thread_id, e.sequence, \
                (e.payload->>'context_tokens')::bigint AS context_tokens, \
                (e.payload->'progress'->>'done')::int AS done, \
                (e.payload->'progress'->>'total')::int AS total \
           FROM events e JOIN thread_summaries t ON t.thread_id = e.thread_id \
          WHERE e.event_type = 'HandoffCheckpointReached' \
            AND {repo} IS NOT DISTINCT FROM $1 \
            AND e.payload->>'name' = $2 \
            AND split_part(e.payload->>'model', '[', 1) = split_part($3, '[', 1) \
            AND e.payload->>'reasoning_effort' IS NOT DISTINCT FROM $4 \
          ORDER BY e.sequence DESC LIMIT $5",
        repo = thread_repo_sql("t"),
    );
    let runs: Vec<CheckpointRow> = sqlx::query_as(&sql)
        .bind(&key.repo)
        .bind(&key.name)
        .bind(&key.model)
        .bind(&key.reasoning_effort)
        .bind(CANDIDATE_RUNS)
        .fetch_all(pool)
        .await?;
    stream::iter(runs)
        .map(|run| async move {
            let units = match (run.done, run.total) {
                (Some(done), Some(total)) => total - done,
                _ => 1,
            };
            let tokens = run.context_tokens.and_then(|t| u64::try_from(t).ok());
            let (Some(tokens), true) = (tokens, units > 0) else {
                return Ok(None);
            };
            Ok(sample_calls(pool, run.thread_id, run.sequence)
                .await?
                .map(|calls| Sample {
                    context_tokens: tokens,
                    calls_per_unit: calls as f64 / f64::from(units),
                }))
        })
        .buffered(SAMPLE_CONCURRENCY)
        .try_filter_map(|sample| async move { Ok(sample) })
        .try_collect()
        .await
}

#[doc(hidden)]
pub async fn sample_calls(
    pool: &PgPool,
    thread_id: Uuid,
    after: i64,
) -> Result<Option<i64>, sqlx::Error> {
    let sql = format!(
        "WITH te AS MATERIALIZED ( \
           SELECT id, thread_id, sequence, created, event_type, payload FROM events \
            WHERE thread_id = $1 AND event_type IN ({lifecycle_types}) \
         ), \
         input_reads AS MATERIALIZED ( \
           SELECT h.sequence, src.sequence AS src_seq FROM te h \
             JOIN events src ON src.id = (h.payload->>'input_event_id')::uuid \
            WHERE h.event_type = 'CodingAgentInputRead' \
         ), \
         {child_waits}, \
         turn_end AS ( \
           SELECT idle.sequence AS seq FROM te idle \
            WHERE idle.sequence > $2 AND {clean} \
            ORDER BY idle.sequence ASC LIMIT 1 \
         ), \
         handoff AS ( \
           SELECT sequence, (payload->>'successor_thread_id')::uuid AS successor FROM te \
            WHERE event_type = 'SuccessorThreadSpawned' AND sequence > $2 \
              AND sequence < COALESCE((SELECT seq FROM turn_end), 9223372036854775807) \
            ORDER BY sequence LIMIT 1 \
         ) \
         SELECT (SELECT seq FROM turn_end), (SELECT successor FROM handoff), \
                (SELECT count(*) FROM events WHERE thread_id = $1 AND sequence > $2 \
                   AND sequence <= COALESCE((SELECT sequence FROM handoff), \
                                            (SELECT seq FROM turn_end), 9223372036854775807) \
                   AND {MAIN_SESSION_CAPTURE})",
        lifecycle_types = sample_calls_lifecycle_types_sql(),
        child_waits = child_waits_sql(),
        clean = clean_turn_end_sql("idle"),
    );
    let (mut thread, mut after, mut calls) = (thread_id, after, 0_i64);
    for _ in 0..MAX_HANDOFF_HOPS {
        let (end, successor, leg): (Option<i64>, Option<Uuid>, i64) = sqlx::query_as(&sql)
            .bind(thread)
            .bind(after)
            .fetch_one(pool)
            .await?;
        calls += leg;
        match (successor, end) {
            (Some(successor), _) => (thread, after) = (successor, 0),
            (None, Some(_)) => return Ok(Some(calls)),
            (None, None) => return Ok(None),
        }
    }
    Ok(None)
}

#[doc(hidden)]
pub async fn fresh_tokens_median(pool: &PgPool) -> Result<Option<f64>, sqlx::Error> {
    let sql = format!(
        "SELECT (SELECT (c.payload->'usage'->>'input_tokens')::bigint FROM events c \
                  WHERE c.thread_id = fresh.thread_id AND c.sequence > fresh.after \
                    AND {MAIN_SESSION_CAPTURE} \
                  ORDER BY c.sequence OFFSET {call_offset} LIMIT 1) \
           FROM ( \
             SELECT s.created AS started, s.thread_id, s.sequence AS after FROM events s \
              WHERE s.event_type = 'SessionStarted' \
                AND s.payload->'continuity'->>'kind' = 'handoff' \
             UNION ALL \
             SELECT t.created_at, t.thread_id, 0 FROM thread_summaries t \
              WHERE t.successor_of IS NOT NULL \
             ORDER BY started DESC LIMIT {RECENT_SAMPLES} \
           ) fresh",
        call_offset = FRESH_CALL - 1,
    );
    let tokens: Vec<Option<i64>> = sqlx::query_scalar(&sql).fetch_all(pool).await?;
    let tokens: Vec<f64> = tokens.into_iter().flatten().map(|t| t as f64).collect();
    Ok(median_of_recent(&tokens))
}

#[cfg(test)]
#[path = "handoff_history_tests.rs"]
mod handoff_history_tests;
