use sqlx::PgPool;
use uuid::Uuid;

use super::thread_events::ThreadEvent;
use crate::engine::handoff_state::MAX_HANDOFF_HOPS;
use crate::engine::question_park_sql::{closes_question_sql, turn_moved_on_event_types_sql};
use crate::engine::session_capture_sql::MAIN_SESSION_CAPTURE;

const MIN_SAMPLES: usize = 3;

#[doc(hidden)]
pub const RECENT_SAMPLES: usize = 20;

const CANDIDATE_RUNS: i64 = 60;

#[doc(hidden)]
pub const FRESH_CALL: i64 = 10;

/// INVARIANT: A SQL predicate: the `CodingAgentIdled` row aliased `idle` is a *clean
/// turn end*. Its turn finished on a `ResponseGenerated`, and at the idle no
/// question is open, no event wait is live and no message is unread. A
/// question stays open until a park-ending event, as the restart preserve
/// guard reads it. Unread follows the composer's `agentHoldsUnreadMessage`:
/// newer than the newest input read, and a thread with no reads holds none.
/// The idle of a session that handed off is none: its successor session
/// carries the work on.
///
/// Queries the per-thread `te` and `input_reads` CTEs rather than `events`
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

fn sample_calls_lifecycle_types_sql() -> String {
    let terminators = ThreadEvent::TERMINATOR_EVENT_TYPES
        .iter()
        .map(|t| format!("'{t}'"))
        .collect::<Vec<_>>()
        .join(",");
    let moved_on = turn_moved_on_event_types_sql();
    format!(
        "{terminators}, {moved_on}, \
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
#[derive(Debug, Clone, PartialEq, Eq)]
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

#[doc(hidden)]
pub async fn calls_per_unit(
    pool: &PgPool,
    key: &HistoryKey,
    context_tokens: u64,
) -> Result<Option<f64>, sqlx::Error> {
    let samples = samples(pool, key).await?;
    let in_band = |s: &&Sample| {
        s.context_tokens.saturating_mul(2) >= context_tokens
            && s.context_tokens <= context_tokens.saturating_mul(2)
    };
    let band: Vec<f64> = samples
        .iter()
        .filter(in_band)
        .map(|s| s.calls_per_unit)
        .collect();
    let all: Vec<f64> = samples.iter().map(|s| s.calls_per_unit).collect();
    Ok(median_of_recent(&band).or_else(|| median_of_recent(&all)))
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
    let mut found = Vec::new();
    for run in runs {
        let units = match (run.done, run.total) {
            (Some(done), Some(total)) => total - done,
            _ => 1,
        };
        let tokens = run.context_tokens.and_then(|t| u64::try_from(t).ok());
        let (Some(tokens), true) = (tokens, units > 0) else {
            continue;
        };
        if let Some(calls) = sample_calls(pool, run.thread_id, run.sequence).await? {
            found.push(Sample {
                context_tokens: tokens,
                calls_per_unit: calls as f64 / f64::from(units),
            });
        }
    }
    Ok(found)
}

#[doc(hidden)]
pub async fn sample_calls(
    pool: &PgPool,
    thread_id: Uuid,
    after: i64,
) -> Result<Option<i64>, sqlx::Error> {
    let sql = format!(
        "WITH te AS MATERIALIZED ( \
           SELECT id, thread_id, sequence, event_type, payload FROM events \
            WHERE thread_id = $1 AND event_type IN ({lifecycle_types}) \
         ), \
         input_reads AS MATERIALIZED ( \
           SELECT h.sequence, src.sequence AS src_seq FROM te h \
             JOIN events src ON src.id = (h.payload->>'input_event_id')::uuid \
            WHERE h.event_type = 'CodingAgentInputRead' \
         ), \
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
