use uuid::Uuid;

use crate::engine::thread_events::ReviewRange;

/// INVARIANT: Whether the Thread Queue holds a review sub-thread spawn request
/// for `thread_id`. `ThreadQueued` writes that row until the work ends, so the
/// child's first message always reads the same review range.
pub(crate) async fn queued_spawn_review(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<Option<ReviewRange>, sqlx::Error> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT request->'review'->>'base_sha', request->'review'->>'head_sha' \
         FROM thread_queue \
         WHERE thread_id = $1 \
           AND request ? 'review' \
           AND request->'review'->>'base_sha' IS NOT NULL \
           AND request->'review'->>'head_sha' IS NOT NULL \
         LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(base_sha, head_sha)| ReviewRange { base_sha, head_sha }))
}

/// Returns the frozen review commit range when `thread_id` is a review sub-thread.
pub async fn thread_review_range(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Option<ReviewRange>, sqlx::Error> {
    let row: Option<(bool, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT coding_agent_review, review_base_sha, review_head_sha \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    match row {
        Some((true, Some(base_sha), Some(head_sha))) => {
            Ok(Some(ReviewRange { base_sha, head_sha }))
        }
        Some((true, _, _)) => Err(sqlx::Error::Protocol(
            "Review thread has no frozen commit range".into(),
        )),
        _ => Ok(None),
    }
}

/// Returns true for a projected review sub-thread. A thread with no summary
/// row is not one: the projection writes the row when the review starts.
pub async fn is_review_thread(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    let review: Option<bool> =
        sqlx::query_scalar("SELECT coding_agent_review FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(pool)
            .await?;
    Ok(review.unwrap_or(false))
}

/// Returns all non-empty, unremoved prompt texts recorded for a review sub-thread in order.
/// Preserves the original review instructions when follow-up messages were also sent.
pub async fn review_prompt_text(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let texts: Vec<String> = sqlx::query_scalar(
        "SELECT m.payload->>'text' FROM events m \
         WHERE m.thread_id = $1 AND m.event_type = 'MessageReceived' \
           AND NULLIF(BTRIM(m.payload->>'text'), '') IS NOT NULL \
           AND NOT EXISTS ( \
               SELECT 1 FROM events r \
               WHERE r.thread_id = $1 \
                 AND r.event_type = 'QueuedMessageRemoved' \
                 AND r.payload->>'removed_message_id' = m.id::text \
           ) \
         ORDER BY m.sequence ASC",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await?;
    if texts.is_empty() {
        Ok(None)
    } else {
        Ok(Some(texts.join("\n\n")))
    }
}

/// Returns the next 1-based review round number for `parent_thread_id`.
/// Uses the maximum of existing per-family review counts and recorded `#N`
/// title rounds across `thread_summaries` and `thread_queue`.
pub async fn next_review_round(
    pool: &sqlx::PgPool,
    parent_thread_id: Uuid,
) -> Result<u32, sqlx::Error> {
    let highest_round: i64 = sqlx::query_scalar(
        "SELECT GREATEST( \
             COALESCE(( \
                 SELECT MAX(family_count) \
                 FROM ( \
                     SELECT COUNT(*) AS family_count \
                     FROM ( \
                         SELECT thread_id, COALESCE(coding_agent, '') AS agent \
                         FROM thread_summaries \
                         WHERE parent_thread_id = $1 AND coding_agent_review = TRUE \
                         UNION \
                         SELECT thread_id, COALESCE(request->>'coding_agent', '') AS agent \
                         FROM thread_queue \
                         WHERE request->>'parent_thread_id' = $1::text \
                           AND request ? 'review' \
                           AND request->'review'->>'base_sha' IS NOT NULL \
                     ) existing \
                     GROUP BY agent \
                 ) counts \
             ), 0), \
             COALESCE(( \
                 SELECT MAX(NULLIF(substring(title FROM '#([0-9]{1,9})'), '')::bigint) \
                 FROM ( \
                     SELECT title \
                     FROM thread_summaries \
                     WHERE parent_thread_id = $1 AND coding_agent_review = TRUE \
                     UNION ALL \
                     SELECT request->>'title' AS title \
                     FROM thread_queue \
                     WHERE request->>'parent_thread_id' = $1::text \
                       AND request ? 'review' \
                       AND request->'review'->>'base_sha' IS NOT NULL \
                 ) titles \
             ), 0) \
         )",
    )
    .bind(parent_thread_id)
    .fetch_one(pool)
    .await?;
    Ok(u32::try_from(highest_round.saturating_add(1)).unwrap_or(u32::MAX))
}

const CYCLE_BOUNDARY_SQL: &str = "\
    SELECT MAX(created) AS since \
    FROM events \
    WHERE (event_type = 'ChangeApplied' AND thread_id = $1) \
       OR (event_type = 'HardenRunCompleted' \
           AND (payload->>'verdict' = 'pass' \
                OR payload->>'failed_phase' = 'escalation') \
           AND (thread_id = $1 OR payload->>'thread_id' = $1::text)) \
       OR (event_type = 'MessageReceived' \
           AND thread_id = $1 \
           AND payload->'origin'->>'kind' = 'device')";

/// Summary of one review sub-thread already run in the current hardening cycle.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct CycleReviewOutcome {
    pub coding_agent: Option<String>,
    pub status: String,
    pub review_head_sha: Option<String>,
    pub response_text: Option<String>,
}

/// Counts review rounds spawned for `parent_thread_id` in the current
/// hardening cycle. A cycle starts after the latest `ChangeApplied`, passing
/// or escalated `HardenRunCompleted`, or device-originated `MessageReceived`
/// event on that parent thread.
///
/// [`next_review_round`] stays monotonic so `#1`, `#2`, `#3` titles never
/// collide across applies. This counter resets per cycle so the next change
/// or new `/harden` run on a long-lived thread gets a fresh budget.
pub async fn review_rounds_in_current_cycle(
    pool: &sqlx::PgPool,
    parent_thread_id: Uuid,
) -> Result<u32, sqlx::Error> {
    let sql = format!(
        "WITH cycle_boundary AS ({CYCLE_BOUNDARY_SQL}), \
         cycle_reviews AS ( \
             SELECT \
                 NULLIF(substring(ts.title FROM '#([0-9]{{1,9}})'), '') AS round_num, \
                 COALESCE(ts.coding_agent, ts.thread_id::text) AS family_key \
             FROM thread_summaries ts, cycle_boundary cb \
             WHERE ts.parent_thread_id = $1 \
               AND ts.coding_agent_review = TRUE \
               AND (cb.since IS NULL OR ts.created_at > cb.since) \
             UNION ALL \
             SELECT \
                 NULLIF(substring(tq.request->>'title' FROM '#([0-9]{{1,9}})'), '') AS round_num, \
                 COALESCE(tq.request->>'coding_agent', tq.thread_id::text) AS family_key \
             FROM thread_queue tq, cycle_boundary cb \
             WHERE tq.request->>'parent_thread_id' = $1::text \
               AND tq.request ? 'review' \
               AND tq.request->'review'->>'base_sha' IS NOT NULL \
               AND (cb.since IS NULL OR tq.queued_at > cb.since) \
         ), \
         numbered AS ( \
             SELECT COUNT(DISTINCT round_num) AS cnt \
             FROM cycle_reviews \
             WHERE round_num IS NOT NULL \
         ), \
         per_family_max AS ( \
             SELECT COALESCE(MAX(family_cnt), 0) AS cnt \
             FROM ( \
                 SELECT COUNT(*) AS family_cnt \
                 FROM cycle_reviews \
                 GROUP BY family_key \
             ) per_family \
         ) \
         SELECT GREATEST((SELECT cnt FROM numbered), (SELECT cnt FROM per_family_max))"
    );
    let rounds: i64 = sqlx::query_scalar(&sql)
        .bind(parent_thread_id)
        .fetch_one(pool)
        .await?;
    Ok(u32::try_from(rounds.max(0)).unwrap_or(u32::MAX))
}

/// Returns prior review sub-thread outcomes from the current hardening cycle
/// for `parent_thread_id`, ordered oldest-first.
pub async fn cycle_review_outcomes(
    pool: &sqlx::PgPool,
    parent_thread_id: Uuid,
) -> Result<Vec<CycleReviewOutcome>, sqlx::Error> {
    let sql = format!(
        "WITH cycle_boundary AS ({CYCLE_BOUNDARY_SQL}) \
         SELECT \
             ts.coding_agent, \
             ts.status, \
             ts.review_head_sha, \
             ( \
                 SELECT e.payload->>'text' \
                 FROM events e \
                 WHERE e.thread_id = ts.thread_id \
                   AND e.event_type = 'ResponseGenerated' \
                 ORDER BY e.created DESC, e.sequence DESC \
                 LIMIT 1 \
             ) AS response_text \
         FROM thread_summaries ts, cycle_boundary cb \
         WHERE ts.parent_thread_id = $1 \
           AND ts.coding_agent_review = TRUE \
           AND (cb.since IS NULL OR ts.created_at > cb.since) \
         ORDER BY ts.created_at ASC"
    );
    sqlx::query_as::<_, CycleReviewOutcome>(&sql)
        .bind(parent_thread_id)
        .fetch_all(pool)
        .await
}
