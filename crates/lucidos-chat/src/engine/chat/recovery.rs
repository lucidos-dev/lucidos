use crate::engine::chat::rerun::RerunExt;
use std::sync::Arc;

use crate::core::EventRow;
use crate::engine::LucidosEngine;

use crate::engine::event_bus::turn_state::{backfill_done, chat_start_events};
use crate::engine::restore_boot::{turn_activity_events, turn_terminal_events};

macro_rules! orphan_threads_tail {
    () => {
        concat!(
            r#"
orphans AS (
    SELECT pt.aggregate_id::uuid AS thread_id, pt.last_start
    FROM per_thread pt
    WHERE pt.last_start IS NOT NULL
      AND pt.last_activity > pt.last_start
      AND (pt.last_terminal IS NULL OR pt.last_terminal <= pt.last_start)
)
SELECT o.thread_id,
       (SELECT LEFT(string_agg(e2.payload->>'text', '' ORDER BY e2.created), 2000)
        FROM events e2
        WHERE e2.aggregate_id = o.thread_id::text
          AND e2.event_type IN ('TextStreamed', 'CodingAgentTextStreamed')
          AND e2.created > o.last_start) AS partial_text,
       start_evt.id AS originating_event_id,
       start_evt.event_type AS originating_event_type,
       start_evt.channel AS originating_channel
FROM orphans o
LEFT JOIN LATERAL (
    SELECT e3.id, e3.event_type, e3.payload->>'channel' AS channel FROM events e3
    WHERE e3.aggregate_id = o.thread_id::text
      AND e3.event_type IN ("#,
            chat_start_events!(),
            r#")
      AND e3.created = o.last_start
    ORDER BY e3.sequence DESC LIMIT 1
) start_evt ON true
"#
        )
    };
}

const PROJECTED_ORPHAN_THREADS_SQL: &str = concat!(
    r#"
WITH per_thread AS (
    SELECT s.thread_id::text AS aggregate_id,
           s.chat_start AS last_start, s.chat_activity AS last_activity,
           s.chat_terminal AS last_terminal
    FROM thread_turn_states s
    JOIN thread_summaries ts USING (thread_id)
    WHERE s.thread_id != ALL($1::uuid[])
      AND (ts.archive_state != 'archived' OR ts.status = 'running')
),
"#,
    orphan_threads_tail!(),
);

const ORPHAN_THREADS_SQL: &str = concat!(
    r#"
WITH candidate_threads AS (
    SELECT thread_id::text AS aggregate_id
    FROM thread_summaries
    WHERE thread_id != ALL($1::uuid[])
      AND (archive_state != 'archived' OR status = 'running')
),
per_thread AS (
    SELECT
        e.aggregate_id,
        MAX(CASE WHEN e.event_type IN ("#,
    chat_start_events!(),
    r#")
                 THEN e.created END) AS last_start,
        MAX(CASE WHEN e.event_type IN ("#,
    turn_activity_events!(),
    r#")
                 THEN e.created END) AS last_activity,
        MAX(CASE WHEN e.event_type IN ("#,
    turn_terminal_events!(),
    r#")
                 THEN e.created END) AS last_terminal
    FROM events e
    WHERE e.aggregate = 'thread'
      AND e.aggregate_id IN (SELECT aggregate_id FROM candidate_threads)
      AND e.event_type IN ("#,
    chat_start_events!(),
    r#","#,
    turn_activity_events!(),
    ",",
    turn_terminal_events!(),
    r#")
    GROUP BY e.aggregate_id
),
 "#,
    orphan_threads_tail!(),
);

#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn orphan_threads_sql() -> String {
    orphan_threads_query(false)
}

fn orphan_threads_query(projected: bool) -> String {
    let sql = if projected {
        PROJECTED_ORPHAN_THREADS_SQL
    } else {
        ORPHAN_THREADS_SQL
    };
    format!(
        "{sql}\nWHERE NOT {}",
        crate::engine::question_park_sql::unanswered_question_exists_sql("o.thread_id::text"),
    )
}

#[cfg(test)]
fn orphan_tool_calls_sql() -> String {
    orphan_tool_calls_query(false)
}

fn orphan_tool_calls_query(projected: bool) -> String {
    let history = if projected {
        r#"
SELECT c.event_id AS id, 'ToolCalled'::text AS event_type,
       jsonb_build_object('name', c.name) AS payload,
       c.created, c.thread_id, c.sequence
FROM open_tool_calls c
JOIN candidate_threads t USING (thread_id)
ORDER BY c.thread_id, c.created, c.sequence
"#
    } else {
        r#"
SELECT e.id, e.event_type,
       jsonb_build_object('name', e.payload->'name',
                          'tool_called_event_id', e.payload->'tool_called_event_id') AS payload,
       e.created, e.thread_id, e.sequence
FROM events e
JOIN candidate_threads t ON t.thread_id = e.thread_id
WHERE e.event_type IN ('ToolCalled', 'ToolResult')
  AND e.thread_id IS NOT NULL
ORDER BY e.thread_id, e.created, e.sequence
"#
    };
    let candidate_filter = if projected {
        "AND EXISTS (SELECT 1 FROM open_tool_calls c WHERE c.thread_id = ts.thread_id)"
    } else {
        ""
    };
    // MATERIALIZED keeps the question-park check off the per-event join.
    format!(
        r#"
WITH candidate_threads AS MATERIALIZED (
    SELECT ts.thread_id
    FROM thread_summaries ts
    WHERE (ts.archive_state != 'archived' OR ts.status = 'running')
      {candidate_filter}
      AND NOT {}
)
{history}
"#,
        crate::engine::question_park_sql::unanswered_question_exists_sql("ts.thread_id::text"),
    )
}

#[doc(hidden)]
pub use crate::engine::ports::chat::emit_restart_abort;
pub(crate) use crate::engine::ports::chat::{start_channel, RESTART_INTERRUPTED_TEXT};

pub async fn recover_orphan_tool_calls(engine: &std::sync::Arc<LucidosEngine>) {
    engine.recover_orphan_tool_calls().await;
}

pub async fn recover_orphaned_threads(
    engine: &std::sync::Arc<LucidosEngine>,
    exclude_thread_ids: &[uuid::Uuid],
) {
    engine.recover_orphaned_threads(exclude_thread_ids).await;
}

pub async fn resume_pending_chat_switches(
    engine: &std::sync::Arc<LucidosEngine>,
) -> Vec<uuid::Uuid> {
    engine.resume_pending_chat_switches().await
}

#[easy_ext::ext(ChatRecoveryExt)]
pub(crate) impl LucidosEngine {
    async fn recover_orphaned_threads(self: &Arc<Self>, exclude_thread_ids: &[uuid::Uuid]) {
        type OrphanRow = (
            uuid::Uuid,
            Option<String>,
            Option<uuid::Uuid>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<OrphanRow> = match async {
            let projected = backfill_done(self.pool()).await?;
            sqlx::query_as(&orphan_threads_query(projected))
                .bind(exclude_thread_ids)
                .fetch_all(self.pool())
                .await
        }
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                log_legacy!("[Recovery] Failed to query orphaned threads: {}", e);
                return;
            }
        };

        if rows.is_empty() {
            return;
        }

        log_legacy!("[Recovery] Found {} orphaned thread(s)", rows.len());

        for (
            thread_id,
            partial_text,
            originating_event_id,
            originating_event_type,
            originating_channel,
        ) in rows
        {
            let text = match partial_text {
                Some(t) if !t.is_empty() => t,
                _ => RESTART_INTERRUPTED_TEXT.to_string(),
            };
            let channel = start_channel(
                originating_channel.as_deref(),
                originating_event_type.as_deref(),
            );

            if let Err(e) = emit_restart_abort(
                &self.event_bus,
                thread_id,
                text,
                originating_event_id,
                channel,
            )
            .await
            {
                log_legacy!(
                    "[Recovery] Failed to emit ResponseAborted for thread {}: {}",
                    thread_id,
                    e
                );
                continue;
            }

            log_legacy!("[Recovery] Recovered orphaned thread {}", thread_id);
        }
    }
}

const MAX_CHAT_SWITCH_RESUMES: usize = 16;

pub fn switch_resume_candidates_sql() -> String {
    let candidates = crate::engine::switch_recovery_sql::switch_abort_candidates_cte_sql(
        "t.source IN ('chat', 'trigger')
         AND t.state = 'active'
         AND t.archive_state != 'archived'",
    );
    format!(
        "{candidates}
         SELECT thread_id, sequence AS abort_sequence
         FROM switch_abort_candidates
         ORDER BY abort_sequence ASC"
    )
}

pub async fn switch_resume_candidates(pool: &sqlx::PgPool) -> Vec<uuid::Uuid> {
    match sqlx::query_as::<_, (uuid::Uuid, i64)>(&switch_resume_candidates_sql())
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows.into_iter().map(|(id, _)| id).collect(),
        Err(e) => {
            log_legacy!(
                "[Recovery] chat switch-resume candidate scan failed: {} — \
                 affected threads keep their manual Continue",
                e
            );
            Vec::new()
        }
    }
}

#[easy_ext::ext(ChatSwitchResumeExt)]
pub(crate) impl LucidosEngine {
    /// INVARIANT: Auto-resume the chat / trigger threads a user-initiated *Switch to new
    /// version* interrupted — the chat parity of `resume_pending_switches`.
    ///
    /// Drives each candidate through `continue_chat`, the same entry point the
    /// manual **Continue** button uses, so the resumed turn gets the identical
    /// `ContinuationStarted` boundary and side-effect engine note. `actor: None`
    /// matches the coding-agent path's choice: the resume is a recovery
    /// consequence, not a device click, so the boundary keeps the Lucidos-mark
    /// chip rather than reading "You".
    ///
    /// Sequential on purpose — each resume spawns an agentic loop, and a boot-time
    /// fan-out of LLM calls is worth avoiding. `continue_chat` itself returns after
    /// spawning, so this does not wait for the turns to finish.
    ///
    /// Called from `main.rs` after `recover_orphan_tool_calls`. Otherwise the
    /// re-entered turn reconstructs an unpaired `tool_use` block and the
    /// provider rejects the call.
    ///
    /// Returns the thread ids it actually drove into `continue_chat`, which
    /// `settle_unresumed_switch_threads` needs to EXCLUDE: a resume that has only
    /// reached `ContinuationStarted` is indistinguishable, by query alone, from
    /// one that never happened. Threads dropped by the per-boot cap are
    /// deliberately absent from the return, so the floor withdraws their resume
    /// promise and hands their Continue button back.
    async fn resume_pending_chat_switches(self: &Arc<Self>) -> Vec<uuid::Uuid> {
        let mut candidates = switch_resume_candidates(self.pool()).await;
        if candidates.is_empty() {
            return Vec::new();
        }

        if candidates.len() > MAX_CHAT_SWITCH_RESUMES {
            let skipped = candidates.split_off(MAX_CHAT_SWITCH_RESUMES);
            log_legacy!(
                "[Recovery] {} chat thread(s) interrupted by the switch exceed the \
                 per-boot resume cap of {} — these keep their manual Continue: {:?}",
                skipped.len(),
                MAX_CHAT_SWITCH_RESUMES,
                skipped
            );
        }

        log_legacy!(
            "[Recovery] Auto-resuming {} chat/trigger thread(s) after a user switch",
            candidates.len()
        );

        let mut resumed = Vec::with_capacity(candidates.len());
        for thread_id in candidates {
            if !crate::core::store::thread_hold::may_start_turn(self.pool(), thread_id).await {
                continue;
            }
            match self
                .continue_chat_with_reason(
                    thread_id,
                    None,
                    Default::default(),
                    Some(crate::engine::continuation_reason::AUTO_RESUME_AFTER_SWITCH_REASON),
                )
                .await
            {
                Ok(outcome) => {
                    log_legacy!(
                        "[Recovery] chat switch-resume for thread {}: {:?}",
                        thread_id,
                        outcome
                    );
                    resumed.push(thread_id);
                }
                // INVARIANT: NOT added to `resumed`: the promise was not kept, so the floor
                // must withdraw it and restore the manual Continue button.
                Err(e) => log_legacy!(
                    "[Recovery] chat switch-resume for thread {} failed: {} — \
                     the manual Continue affordance remains",
                    thread_id,
                    e
                ),
            }
        }
        resumed
    }
}

fn interrupted_tool_result(
    name: String,
    orphan_id: uuid::Uuid,
) -> crate::engine::thread_events::ThreadEvent {
    use crate::engine::thread_events::{
        sanitize_tool_summary, ThreadEvent, ToolFailureKind, ToolResultOutcome,
    };
    ThreadEvent::ToolResult {
        outcome: Some(ToolResultOutcome::Error),
        failure_kind: Some(ToolFailureKind::Actionable),
        summary: Some(sanitize_tool_summary(
            "Tool interrupted by engine restart",
            &[],
        )),
        name,
        result: format!(
            "[Tool execution interrupted by engine restart, original ToolCalled event_id: {}]",
            orphan_id
        ),
        images: vec![],
        success: false,
        tool_called_event_id: Some(orphan_id),
        retry_of_tool_called_event_id: None,
    }
}

#[easy_ext::ext(OrphanToolRecoveryExt)]
pub(crate) impl LucidosEngine {
    async fn recover_orphan_tool_calls(self: &Arc<Self>) {
        use crate::engine::event_bus::BusEvent;
        use crate::engine::thread_events::{EventMeta, MessageOrigin};

        let rows: Vec<EventRow> = match async {
            let projected = backfill_done(self.pool()).await?;
            sqlx::query_as(&orphan_tool_calls_query(projected))
                .fetch_all(self.pool())
                .await
        }
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                log_legacy!("[Recovery] orphan ToolCalled query failed: {}", e);
                return;
            }
        };

        if rows.is_empty() {
            return;
        }

        let mut total_orphans = 0usize;
        let mut start = 0usize;
        while start < rows.len() {
            let thread_id = match rows[start].thread_id {
                Some(t) => t,
                None => {
                    start += 1;
                    continue;
                }
            };
            let mut end = start + 1;
            while end < rows.len() && rows[end].thread_id == Some(thread_id) {
                end += 1;
            }

            let orphans = crate::core::store::find_orphan_tool_called_ids(&rows[start..end]);
            for (orphan_id, tool_name) in orphans {
                total_orphans += 1;
                self.event_bus
                    .emit_or_log(
                        BusEvent::Thread {
                            thread_id,
                            event: interrupted_tool_result(tool_name, orphan_id),
                            meta: EventMeta {
                                actor: Some(MessageOrigin::system()),
                                ..EventMeta::NONE
                            },
                        },
                        "[Recovery] ToolResult (orphan ToolCalled after restart)",
                    )
                    .await;
            }
            start = end;
        }

        if total_orphans > 0 {
            log_legacy!(
                "[Recovery] Emitted {} synthetic ToolResult(s) for orphan ToolCalled events",
                total_orphans
            );
        }
    }
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod recovery_tests;
