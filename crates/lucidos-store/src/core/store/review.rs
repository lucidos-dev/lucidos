use uuid::Uuid;

use crate::engine::thread_events::ReviewRange;

/// INVARIANT: Whether the Thread Queue holds a review sub-thread spawn request
/// for `thread_id`. `ThreadQueued` writes that row until the work ends, so the
/// child's first message always reads the same review range.
pub async fn queued_spawn_review(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<Option<ReviewRange>, sqlx::Error> {
    let row: Option<sqlx::types::Json<ReviewRange>> = sqlx::query_scalar(
        "SELECT request->'review' \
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
    Ok(row.map(|review| review.0))
}

/// Returns the frozen review commit range when `thread_id` is a review sub-thread.
pub async fn thread_review_range(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Option<ReviewRange>, sqlx::Error> {
    type ReviewRow = (
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
    );
    let row: Option<ReviewRow> = sqlx::query_as(
        "SELECT coding_agent_review, review_base_sha, review_head_sha, review_cycle, \
                COALESCE(review_round, substring(title FROM '#([0-9]{1,9})')::bigint) \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    match row {
        Some((true, Some(base_sha), Some(head_sha), cycle, round)) => Ok(Some(ReviewRange {
            base_sha,
            head_sha,
            cycle,
            round: round.and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0),
        })),
        Some((true, ..)) => Err(sqlx::Error::Protocol(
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

/// The next 1-based number is monotonic within each label, across applies.
pub async fn next_review_round(
    pool: &sqlx::PgPool,
    parent_thread_id: Uuid,
    cycle: Option<&str>,
) -> Result<u32, sqlx::Error> {
    Ok(review_round_count(pool, parent_thread_id, cycle, false)
        .await?
        .saturating_add(1))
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

/// Counts rounds of one label since the latest apply, settled harden run,
/// or device message. Unlike the title number, this count resets.
pub async fn review_rounds_in_current_cycle(
    pool: &sqlx::PgPool,
    parent_thread_id: Uuid,
    cycle: Option<&str>,
) -> Result<u32, sqlx::Error> {
    review_round_count(pool, parent_thread_id, cycle, true).await
}

async fn review_round_count(
    pool: &sqlx::PgPool,
    parent_thread_id: Uuid,
    cycle: Option<&str>,
    current_only: bool,
) -> Result<u32, sqlx::Error> {
    let sql = format!(
        "WITH cycle_boundary AS ({CYCLE_BOUNDARY_SQL}),
         candidates AS (
             SELECT ts.thread_id, 1 AS priority,
                    COALESCE(ts.review_round, substring(ts.title FROM '#([0-9]{{1,9}})')::bigint) AS round_num,
                    COALESCE(ts.coding_agent, ts.thread_id::text) AS family_key
             FROM thread_summaries ts, cycle_boundary cb
             WHERE ts.parent_thread_id = $1 AND ts.coding_agent_review
               AND ts.review_cycle IS NOT DISTINCT FROM $2
               AND (NOT $3 OR cb.since IS NULL OR ts.created_at > cb.since)
             UNION ALL
             SELECT tq.thread_id, 0 AS priority,
                    COALESCE((tq.request->'review'->>'round')::bigint,
                             substring(tq.request->>'title' FROM '#([0-9]{{1,9}})')::bigint),
                    COALESCE(tq.request->>'coding_agent', tq.thread_id::text)
             FROM thread_queue tq, cycle_boundary cb
             WHERE tq.request->>'parent_thread_id' = $1::text
               AND tq.request->'review'->>'base_sha' IS NOT NULL
               AND (tq.request->'review'->>'cycle') IS NOT DISTINCT FROM $2
               AND (NOT $3 OR cb.since IS NULL OR tq.queued_at > cb.since)
         ), unique_reviews AS (
             SELECT DISTINCT ON (thread_id) round_num, family_key
             FROM candidates ORDER BY thread_id, round_num IS NULL, priority DESC
         ), per_family AS (
             SELECT COUNT(*) FILTER (WHERE round_num IS NULL) + COUNT(DISTINCT round_num) AS cnt
             FROM unique_reviews
             GROUP BY family_key
         )
         SELECT GREATEST(
             COALESCE((SELECT MAX(cnt) FROM per_family), 0),
             CASE WHEN $3 THEN COUNT(DISTINCT round_num) ELSE COALESCE(MAX(round_num), 0) END
         ) FROM unique_reviews"
    );
    let rounds: i64 = sqlx::query_scalar(&sql)
        .bind(parent_thread_id)
        .bind(cycle)
        .bind(current_only)
        .fetch_one(pool)
        .await?;
    Ok(u32::try_from(rounds).unwrap_or(u32::MAX))
}

/// Returns prior outcomes from the requested label, oldest first.
pub async fn cycle_review_outcomes(
    pool: &sqlx::PgPool,
    parent_thread_id: Uuid,
    cycle: Option<&str>,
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
           AND ts.review_cycle IS NOT DISTINCT FROM $2 \
           AND (cb.since IS NULL OR ts.created_at > cb.since) \
         ORDER BY ts.created_at ASC"
    );
    sqlx::query_as::<_, CycleReviewOutcome>(&sql)
        .bind(parent_thread_id)
        .bind(cycle)
        .fetch_all(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn three_numbered_pi_children_in_round_one_count_as_one_round() {
        let (pool, db) = setup_test_db().await;
        let parent = Uuid::new_v4();
        let base = "a".repeat(40);
        let head = "b".repeat(40);

        for title in [
            "Review #1 (Pi · Anthropic)",
            "Review #1 (Pi · OpenAI)",
            "Review #1 (Pi · Google)",
        ] {
            sqlx::query(
                "INSERT INTO thread_summaries \
                 (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
                  review_head_sha, coding_agent, review_round) \
                 VALUES ($1, $2, $3, TRUE, $4, $5, 'pi', 1)",
            )
            .bind(Uuid::new_v4())
            .bind(parent)
            .bind(title)
            .bind(&base)
            .bind(&head)
            .execute(&pool)
            .await
            .unwrap();
        }

        assert_eq!(
            review_rounds_in_current_cycle(&pool, parent, None)
                .await
                .unwrap(),
            1
        );
        assert_eq!(next_review_round(&pool, parent, None).await.unwrap(), 2);

        // A queued Round 2 Pi delta child advances both counts to 2 (next round 3).
        sqlx::query(
            "INSERT INTO thread_queue (id, kind, thread_id, request) VALUES ($1, 'coding-agent', $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({
            "type": "AgentChat",
            "parent_thread_id": parent,
            "coding_agent": "pi",
            "title": "Review #2 (Pi)",
            "review": { "base_sha": base, "head_sha": head, "round": 2 }
        }))
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(
            review_rounds_in_current_cycle(&pool, parent, None)
                .await
                .unwrap(),
            2
        );
        assert_eq!(next_review_round(&pool, parent, None).await.unwrap(), 3);

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn mixed_unnumbered_and_multi_slot_numbered_pi_rounds_count_each_round_once() {
        let (pool, db) = setup_test_db().await;
        let parent = Uuid::new_v4();
        let base = "a".repeat(40);
        let head = "b".repeat(40);

        // Legacy unnumbered Pi review.
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
              review_head_sha, coding_agent) \
             VALUES ($1, $2, 'Review (Pi)', TRUE, $3, $4, 'pi')",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .bind(&base)
        .bind(&head)
        .execute(&pool)
        .await
        .unwrap();

        // Followed by three numbered Pi children in Round 2.
        for title in [
            "Review #2 (Pi · Anthropic)",
            "Review #2 (Pi · OpenAI)",
            "Review #2 (Pi · Google)",
        ] {
            sqlx::query(
                "INSERT INTO thread_summaries \
                 (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
                  review_head_sha, coding_agent, review_round) \
                 VALUES ($1, $2, $3, TRUE, $4, $5, 'pi', 2)",
            )
            .bind(Uuid::new_v4())
            .bind(parent)
            .bind(title)
            .bind(&base)
            .bind(&head)
            .execute(&pool)
            .await
            .unwrap();
        }

        assert_eq!(
            review_rounds_in_current_cycle(&pool, parent, None)
                .await
                .unwrap(),
            2
        );
        assert_eq!(next_review_round(&pool, parent, None).await.unwrap(), 3);

        teardown_test_db(&db).await;
    }
}
