use uuid::Uuid;

use crate::core::changes::ChangeStatus;
use crate::engine::thread_events::{
    CodingAgentKind, IntegratedBranch, UnproposedReason, CACHE_KEEP_ALIVE_REASON_KIND,
    EVENT_WAIT_REASON_KIND,
};

pub const SESSION_BRANCH_JOIN: &str = "JOIN LATERAL ( \
         SELECT payload->>'branch' AS branch FROM events e \
         WHERE e.event_type = 'SessionStarted' AND e.thread_id = t.thread_id \
         ORDER BY e.sequence DESC LIMIT 1 \
     ) s ON TRUE";

/// INVARIANT: Whether the Thread Queue holds an integrated spawn request for
/// `thread_id`. The `ThreadQueued` event wrote that request, and its row lives
/// until the spawn's work ends. So the child's first message, which that work
/// emits, always finds it.
pub async fn queued_spawn_is_integrated(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_queue \
         WHERE thread_id = $1 AND (request->>'integrated')::boolean)",
    )
    .bind(thread_id)
    .fetch_one(conn)
    .await
}

pub const HAND_UP_ALLOWED_SQL: &str =
    "p.coding_agent_integrated AND p.parent_thread_id IS NOT NULL \
    AND NOT EXISTS (SELECT 1 FROM changes c WHERE c.branch_name = $1 AND c.status IN ($2, $3))";

pub async fn owes_hand_up<'e>(
    db: impl sqlx::PgExecutor<'e>,
    thread_id: Uuid,
    branch: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM thread_summaries p WHERE p.thread_id = $4 \
           AND {HAND_UP_ALLOWED_SQL} AND p.is_coding_agent AND p.coding_agent_kind = $5 \
           AND p.parent_callback_pending AND NOT p.is_stopped_child AND p.successor_thread_id IS NULL \
           AND $1 = (SELECT s.payload->>'branch' FROM events s WHERE s.thread_id = p.thread_id \
                     AND s.event_type = 'SessionStarted' AND s.sequence > {restore_floor} \
                     ORDER BY s.sequence DESC LIMIT 1))",
        restore_floor = crate::restore_floor_sql!(),
    ))
    .bind(branch)
    .bind(ChangeStatus::Pending)
    .bind(ChangeStatus::SetAside)
    .bind(thread_id)
    .bind(CodingAgentKind::Lucidos.as_str())
    .fetch_one(db)
    .await
}

#[derive(sqlx::FromRow)]
pub struct IntegrationAttempt {
    pub id: Uuid,
    pub branch_name: String,
    pub current: bool,
    pub ready_head: Option<String>,
    ready_sequence: Option<i64>,
}

/// SQL for prompt `p` that the engine wrote to continue the agent's own work:
/// an event-wait re-entry, delivered or expired, or a cache keep-alive.
fn engine_continuation_sql(p: &str) -> String {
    format!(
        "({p}.event_type IN ('PromptInjected', 'UserPromptInjected') \
          AND {p}.payload->'origin'->>'kind' = 'engine' \
          AND {p}.payload->'origin'->'reason'->>'kind' IN ('{EVENT_WAIT_REASON_KIND}', '{CACHE_KEEP_ALIVE_REASON_KIND}'))"
    )
}

/// Event types that start a turn or read its input.
const TURN_INPUT_TYPES: &str = "'MessageReceived', 'CodingAgentUserMessageSent', \
    'ClaudeCodeUserMessageSent', 'ContinuationRequested', 'PromptInjected', 'UserPromptInjected', \
    'CodingAgentPromptSent', 'ClaudeCodePromptSent', 'CodingAgentInputRead'";

/// SQL for event `x` that is the anchor a cache keep-alive beat writes.
fn keep_alive_anchor_sql(x: &str) -> String {
    format!(
        "({x}.event_type IN ('PromptInjected', 'UserPromptInjected') \
          AND {x}.payload->'origin'->>'kind' = 'engine' \
          AND {x}.payload->'origin'->'reason'->>'kind' = '{CACHE_KEEP_ALIVE_REASON_KIND}')"
    )
}

/// SQL for anchor `x` that a run held its thread against: some input landed
/// after the thread's last idle. The beat writes its anchor before it claims
/// the thread, and it skips itself when a run holds it.
fn skipped_beat_sql(x: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events kb WHERE kb.thread_id = {x}.thread_id \
            AND kb.sequence < {x}.sequence AND kb.event_type IN ({TURN_INPUT_TYPES}) \
            AND NOT {anchor_kb} \
            AND kb.sequence > COALESCE((SELECT MAX(ki.sequence) FROM events ki \
                 WHERE ki.thread_id = {x}.thread_id AND ki.sequence < {x}.sequence \
                   AND ki.event_type IN ('CodingAgentIdled', 'ClaudeCodeIdled')), 0))",
        anchor_kb = keep_alive_anchor_sql("kb"),
    )
}

/// SQL for event `e` inside a cache keep-alive turn: `e` is an anchor, or the
/// newest turn input at or before it is a beat's anchor or reads one. The
/// search skips the anchor of a skipped beat, so that beat claims nothing.
/// Such a turn neither starts a judged turn nor ends an attempt.
fn keep_alive_turn_sql(e: &str) -> String {
    format!(
        "({anchor_e} OR EXISTS (SELECT 1 FROM events kl \
            WHERE kl.thread_id = {e}.thread_id \
              AND kl.sequence = (SELECT kt.sequence FROM events kt \
                   WHERE kt.thread_id = {e}.thread_id AND kt.sequence <= {e}.sequence \
                     AND kt.event_type IN ({TURN_INPUT_TYPES}) \
                     AND NOT ({anchor_kt} AND {skipped_kt}) \
                   ORDER BY kt.sequence DESC LIMIT 1) \
              AND ({anchor_kl} OR EXISTS (SELECT 1 FROM events ka \
                     WHERE ka.thread_id = {e}.thread_id \
                       AND ka.id::text = kl.payload->>'input_event_id' AND {anchor_ka}))))",
        anchor_e = keep_alive_anchor_sql(e),
        anchor_kt = keep_alive_anchor_sql("kt"),
        skipped_kt = skipped_beat_sql("kt"),
        anchor_kl = keep_alive_anchor_sql("kl"),
        anchor_ka = keep_alive_anchor_sql("ka"),
    )
}

/// INVARIANT: Use the last attempt before the given idle, not the last passed check.
/// A new instruction or a stop ends that attempt's duty. So does a report to
/// the parent from an earlier turn than the judged one.
///
/// The judged turn ends at the given idle. Without one it is the turn running
/// now, or the last finished turn when none has started since its idle. The
/// judged turn's own report hands the checked commit up, so it does not end the
/// attempt. A descendant wake, an event-wait wake or a cache keep-alive continues it.
/// A keep-alive turn is not a turn here: its idle judges nothing, and its
/// failure ends nothing. A session start opens no turn alone, since a beat
/// starts one too: the turn begins when its input lands.
pub async fn integration_attempt<'e>(
    db: impl sqlx::PgExecutor<'e>,
    thread_id: Uuid,
    before_idle: Option<Uuid>,
) -> sqlx::Result<Option<IntegrationAttempt>> {
    sqlx::query_as(&format!(
        "WITH idle AS ( \
            SELECT (SELECT sequence FROM events WHERE id = $2 AND thread_id = $1 \
                      AND event_type IN ('CodingAgentIdled', 'ClaudeCodeIdled')) AS given, \
                   (SELECT d.sequence FROM events d WHERE d.thread_id = $1 \
                      AND d.event_type IN ('CodingAgentIdled', 'ClaudeCodeIdled') \
                      AND NOT {keep_alive_d} ORDER BY d.sequence DESC LIMIT 1) AS latest \
         ), settled AS ( \
            SELECT i.given, CASE WHEN NOT EXISTS ( \
                SELECT 1 FROM events s WHERE s.thread_id = $1 AND s.sequence > i.latest \
                   AND s.event_type IN ({TURN_INPUT_TYPES}) \
                   AND NOT {keep_alive_s}) THEN i.latest END AS idle \
              FROM idle i \
         ), boundary AS ( \
            SELECT CASE WHEN $2::uuid IS NULL THEN 9223372036854775807 ELSE s.given END AS edge, \
                   CASE WHEN $2::uuid IS NULL THEN COALESCE(s.idle, 9223372036854775807) \
                        ELSE s.given END AS report_edge \
              FROM settled s \
         ), attempt AS ( \
            SELECT e.id, e.sequence, e.payload->>'branch_name' AS branch_name FROM events e, boundary b \
             WHERE e.thread_id = $1 AND e.event_type = 'IntegrationCheckStarted' \
               AND e.sequence > {restore_floor} AND e.sequence < b.edge \
             ORDER BY e.sequence DESC LIMIT 1 \
         ) \
         SELECT a.id, a.branch_name, r.payload->>'head_sha' AS ready_head, r.sequence AS ready_sequence, \
            NOT EXISTS ( \
                SELECT 1 FROM events e \
                 WHERE e.thread_id = $1 AND e.sequence > a.sequence AND e.sequence < b.edge \
                   AND (e.event_type IN ('MessageReceived', 'CodingAgentUserMessageSent', \
                          'ClaudeCodeUserMessageSent', 'ContinuationRequested') \
                     OR (e.event_type IN ('ResponseFailed', 'ResponseCanceled', 'ResponseAborted') \
                         AND NOT {keep_alive_e}) \
                     OR (e.event_type IN ('PromptInjected', 'UserPromptInjected') \
                         AND NOT {continuation_e}) \
                     OR (e.event_type IN ('CodingAgentPromptSent', 'ClaudeCodePromptSent', \
                                         'CodingAgentInputRead') AND NOT EXISTS ( \
                         SELECT 1 FROM events i WHERE i.thread_id = $1 \
                           AND i.id::text = e.payload->>'input_event_id' \
                           AND (i.event_type IN ('ChildThreadCompleted', 'BackgroundBashCompleted') \
                             OR {continuation_i})))) \
            ) AND NOT EXISTS ( \
                SELECT 1 FROM thread_summaries t JOIN events e ON e.thread_id = t.parent_thread_id \
                 WHERE t.thread_id = $1 AND e.sequence > a.sequence \
                   AND e.payload->>'child_thread_id' = $1::uuid::text \
                   AND ((e.event_type = 'ChildThreadStopped' AND e.sequence < b.edge) \
                     OR (e.event_type IN ('ChildThreadCompleted', 'ChildReportFiled') \
                         AND e.sequence < b.report_edge)) \
            ) AS current \
           FROM attempt a CROSS JOIN boundary b \
           LEFT JOIN LATERAL (SELECT e.payload, e.sequence FROM events e WHERE e.thread_id = $1 \
                    AND e.event_type = 'IntegrationReadyRecorded' \
                    AND e.payload->>'attempt_id' = a.id::text \
                    AND e.sequence > a.sequence AND e.sequence < b.edge \
                    ORDER BY e.sequence DESC LIMIT 1) r ON TRUE",
        restore_floor = crate::restore_floor_sql!(),
        keep_alive_d = keep_alive_turn_sql("d"),
        keep_alive_s = keep_alive_turn_sql("s"),
        keep_alive_e = keep_alive_turn_sql("e"),
        continuation_e = engine_continuation_sql("e"),
        continuation_i = engine_continuation_sql("i"),
    ))
    .bind(thread_id)
    .bind(before_idle)
    .fetch_optional(db)
    .await
}

#[derive(sqlx::FromRow)]
struct HandUpSnapshot {
    branch_name: String,
    head_sha: String,
    proposal_head: Option<String>,
    proposal_sequence: i64,
    legacy_certificate: bool,
}

/// INVARIANT: A canceled wait can release the proposal after idle. It must still
/// name the original idle's HEAD and there must be no intervening turn or input.
pub async fn handed_up_branch(
    pool: &sqlx::PgPool,
    child_thread_id: Uuid,
    idle_id: Uuid,
) -> sqlx::Result<Option<IntegratedBranch>> {
    let snapshot: Option<HandUpSnapshot> = sqlx::query_as(&format!(
        "SELECT p.payload->>'branch_name' AS branch_name, \
                t.payload->>'worktree_head_sha' AS head_sha, p.payload->>'head_sha' AS proposal_head, \
                p.sequence AS proposal_sequence, \
                EXISTS (SELECT 1 FROM hardened_branches h \
                         WHERE h.branch_name = p.payload->>'branch_name' \
                           AND h.head_sha = t.payload->>'worktree_head_sha' \
                           AND h.hardened_at <= t.created) AS legacy_certificate \
           FROM events t JOIN thread_summaries s ON s.thread_id = t.thread_id \
           JOIN LATERAL (SELECT e.payload, e.sequence FROM events e \
                WHERE e.thread_id = t.thread_id AND e.sequence > {restore_floor} \
                  AND e.event_type IN ('ProposalWithheld', 'ChangeProposed') \
                  AND (e.sequence < t.sequence OR ( \
                    EXISTS (SELECT 1 FROM events w WHERE w.thread_id = t.thread_id \
                      AND w.sequence > t.sequence AND w.sequence < e.sequence \
                      AND w.event_type = 'EventWaitCanceled' \
                      AND w.payload->>'cause' IN ('agent_stand_down', 'user_stop')) \
                    AND NOT EXISTS (SELECT 1 FROM events n WHERE n.thread_id = t.thread_id \
                      AND n.sequence > t.sequence AND n.sequence < e.sequence \
                      AND n.event_type IN ('MessageReceived', 'SessionStarted', 'ContinuationRequested', \
                        'CodingAgentUserMessageSent', 'ClaudeCodeUserMessageSent', \
                        'CodingAgentPromptSent', 'ClaudeCodePromptSent', 'CodingAgentInputRead', \
                        'PromptInjected', 'UserPromptInjected', 'EventWaitDelivered', 'EventWaitExpired', \
                        'ResponseGenerated', 'ResponseFailed', 'ResponseCanceled', 'ResponseAborted', \
                        'CodingAgentIdled', 'ClaudeCodeIdled')))) \
                ORDER BY e.sequence DESC LIMIT 1) p ON TRUE \
          WHERE t.id = $2 AND t.thread_id = $1 AND t.sequence > {restore_floor} \
            AND t.event_type IN ('CodingAgentIdled', 'ClaudeCodeIdled') AND s.coding_agent_integrated \
            AND NULLIF(t.payload->>'worktree_head_sha', '') IS NOT NULL \
            AND NULLIF(p.payload->>'branch_name', '') IS NOT NULL \
            AND p.payload->>'reason' = $3",
        restore_floor = crate::restore_floor_sql!(),
    ))
    .bind(child_thread_id)
    .bind(idle_id)
    .bind(UnproposedReason::IntegratedIntoParent.as_str())
    .fetch_optional(pool)
    .await?;
    let Some(snapshot) = snapshot else {
        return Ok(None);
    };
    if snapshot
        .proposal_head
        .as_ref()
        .is_some_and(|sha| sha != &snapshot.head_sha)
    {
        return Ok(None);
    }
    let ready = snapshot.proposal_head.is_some()
        && integration_attempt(pool, child_thread_id, Some(idle_id))
            .await?
            .is_some_and(|a| {
                a.current
                    && a.branch_name == snapshot.branch_name
                    && a.ready_head.as_ref() == Some(&snapshot.head_sha)
                    && a.ready_sequence
                        .is_some_and(|seq| seq < snapshot.proposal_sequence)
            });
    Ok(
        (ready || snapshot.legacy_certificate).then_some(IntegratedBranch {
            branch_name: snapshot.branch_name,
            head_sha: snapshot.head_sha,
        }),
    )
}
