//! How a coding-agent run's failure lands when a newer run was asked for first (ADR 0955).

use std::sync::LazyLock;

use sqlx::{Acquire, Postgres, Transaction};
use uuid::Uuid;

use super::{current_trigger_id, thread_emit_depth, EventBus, ThreadAppendEffect};
use crate::engine::thread_events::{AbortCause, EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::thread_lifecycle::{
    ThreadStatus, ThreadType, CODING_AGENT_SOURCE, LEGACY_CODING_AGENT_SOURCE,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Where a coding-agent run began.
#[derive(Debug, Clone, Copy)]
pub struct RunStart {
    starter: Uuid,
    /// The thread's newest sequence before the run, for a run that fails before its
    /// starter is stored.
    noted_sequence: Option<i64>,
}

impl RunStart {
    pub fn starter(&self) -> Uuid {
        self.starter
    }

    /// A run whose starter is already stored.
    pub fn stored(starter: Uuid) -> Self {
        Self {
            starter,
            noted_sequence: None,
        }
    }

    /// A run about to store `starter`.
    pub async fn note(pool: &sqlx::PgPool, thread_id: Uuid, starter: Uuid) -> Self {
        let noted_sequence = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE thread_id = $1",
        )
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .inspect_err(|e| {
            crate::log_legacy!(
                "[LateFailure] Could not note where the run on thread {thread_id} starts: {e}"
            );
        })
        .ok();
        Self {
            starter,
            noted_sequence,
        }
    }
}

/// A run that failed, and when it counts as already settled.
#[derive(Debug, Clone, Copy)]
pub struct FailedRun {
    start: RunStart,
    settled: SettledWhen,
}

impl FailedRun {
    /// A run whose failure answers `starter`, unless a terminator already names it.
    pub fn answering(starter: Uuid) -> Self {
        Self {
            start: RunStart::stored(starter),
            settled: SettledWhen::StarterEnded,
        }
    }

    /// A background run, which may have ended its own last turn before it returned.
    pub fn background(start: RunStart) -> Self {
        Self {
            start,
            settled: SettledWhen::LastTurnEnded,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettledWhen {
    /// A terminator names the run's starter.
    StarterEnded,
    /// The run's last turn ended. A session that took follow-ups may have ended its
    /// starter's turn long before it failed.
    LastTurnEnded,
}

#[doc(hidden)]
pub enum RunCheck {
    Failure(FailedRun),
    UnlessNewerRun(RunStart),
}

/// SQL for "a coding-agent session took the event at `alias` in as a follow-up".
pub fn forwarded_to_a_session_sql(alias: &str) -> String {
    forwarded_sql(alias, "")
}

fn forwarded_sql(alias: &str, bound: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events p \
          WHERE p.thread_id = {alias}.thread_id \
            AND p.event_type = 'CodingAgentPromptSent' \
            AND p.payload->>'input_event_id' = {alias}.id::text{bound})"
    )
}

/// SQL for "the event at `n` starts a run and still stands". A reaction wake leaves no
/// mark when a live session takes it in, so it does not count.
const RUN_STARTER_SQL: &str = "((n.event_type IN ('ContinuationRequested', 'TriggerStarted') \
     OR (n.event_type = 'MessageReceived' AND n.payload->>'reaction_event_id' IS NULL) \
     OR (n.event_type = 'CodingAgentPromptSent' AND n.payload->>'input_event_id' IS NULL \
         AND COALESCE(n.payload->>'text', '') <> '')) \
   AND NOT EXISTS (SELECT 1 FROM events r WHERE r.thread_id = n.thread_id \
         AND r.event_type = 'QueuedMessageRemoved' \
         AND r.payload->>'removed_message_id' = n.id::text))";

/// The events that settle a run: its terminators, and its late failure.
pub fn run_end_event_types() -> Vec<&'static str> {
    ThreadEvent::TERMINATOR_EVENT_TYPES
        .iter()
        .copied()
        .chain(
            ThreadEvent::RUN_FAILURE_EVENT_TYPES
                .iter()
                .copied()
                .filter(|kind| !ThreadEvent::TERMINATOR_EVENT_TYPES.contains(kind)),
        )
        .collect()
}

#[derive(Debug, sqlx::FromRow)]
struct RunState {
    start: Option<i64>,
    starter_stored: bool,
    starter_ended: bool,
    newer_run: bool,
    last_turn_ended: bool,
    running: bool,
}

static RUN_STATE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH starter AS (SELECT sequence FROM events WHERE thread_id = $1 AND id = $2), \
              run AS (SELECT COALESCE((SELECT sequence FROM starter), $3) AS start), \
              newer AS (SELECT n.id FROM events n, run \
                         WHERE n.thread_id = $1 AND n.sequence > run.start \
                           AND {RUN_STARTER_SQL} AND NOT {forwarded}), \
              last_input AS (SELECT GREATEST(run.start, ( \
                         SELECT MAX(p.sequence) FROM events p \
                          WHERE p.thread_id = $1 AND p.sequence > run.start \
                            AND p.event_type = 'CodingAgentPromptSent' \
                            AND p.payload->>'input_event_id' IS NOT NULL)) AS sequence FROM run) \
         SELECT run.start, \
                EXISTS (SELECT 1 FROM starter) AS starter_stored, \
                EXISTS (SELECT 1 FROM events t WHERE t.thread_id = $1 \
                          AND t.event_type = ANY($4) \
                          AND t.payload->>'request_event_id' = $2::text) AS starter_ended, \
                EXISTS (SELECT 1 FROM newer) AS newer_run, \
                EXISTS (SELECT 1 FROM events t, last_input WHERE t.thread_id = $1 \
                          AND t.sequence > last_input.sequence \
                          AND t.event_type = ANY($4) \
                          AND NOT EXISTS (SELECT 1 FROM newer \
                                WHERE newer.id::text = t.payload->>'request_event_id') \
                ) AS last_turn_ended, \
                COALESCE((SELECT s.status = $5 FROM thread_summaries s \
                           WHERE s.thread_id = $1), FALSE) AS running \
           FROM run",
        forwarded = forwarded_to_a_session_sql("n"),
    )
});

async fn run_state(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
    run: RunStart,
) -> Result<RunState, sqlx::Error> {
    sqlx::query_as(&RUN_STATE_SQL)
        .bind(thread_id)
        .bind(run.starter)
        .bind(run.noted_sequence)
        .bind(run_end_event_types())
        .bind(ThreadStatus::Running.as_str())
        .fetch_one(conn)
        .await
}

#[derive(Debug, PartialEq, Eq)]
enum Landing {
    Nothing,
    Failed { anchored: bool },
    Superseded { anchored: bool },
}

/// INVARIANT: Doubt lands as `ResponseFailed`. A wrong "failed" is visible, and a hidden
/// failure is not.
fn landing(read: Result<RunState, sqlx::Error>, settled: SettledWhen, thread_id: Uuid) -> Landing {
    let state = match read {
        Ok(state) => state,
        Err(e) => {
            crate::log_legacy!(
                "[LateFailure] Cannot tell whether thread {thread_id} has a newer run, so the failure lands on it: {e}"
            );
            return Landing::Failed { anchored: true };
        }
    };
    if state.start.is_none() {
        crate::log_legacy!(
            "[LateFailure] No start is known for the failed run on thread {thread_id}, so the failure lands on it"
        );
    }
    let ended = match (settled, state.newer_run) {
        (SettledWhen::StarterEnded, _) => state.starter_ended,
        (SettledWhen::LastTurnEnded, true) => state.last_turn_ended,
        (SettledWhen::LastTurnEnded, false) => !state.running,
    };
    if ended {
        Landing::Nothing
    } else if state.newer_run {
        Landing::Superseded {
            anchored: state.starter_stored,
        }
    } else {
        // A second terminator must not name a turn that already has one.
        Landing::Failed {
            anchored: state.starter_stored && !state.starter_ended,
        }
    }
}

fn superseded(event: ThreadEvent) -> ThreadEvent {
    match event {
        ThreadEvent::ResponseFailed {
            error,
            spend_cap,
            agent_exit,
            provider_error,
        } => ThreadEvent::SupersededRunFailed {
            error,
            spend_cap,
            agent_exit,
            provider_error,
        },
        other => other,
    }
}

/// The run's state as its failure sees it. Only a coding-agent thread can have a newer
/// run: a chat turn holds its thread while it stores its failure.
async fn failed_run_state(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
    run: RunStart,
) -> Result<RunState, sqlx::Error> {
    let mut state = run_state(conn, thread_id, run).await?;
    if state.newer_run {
        state.newer_run =
            EventBus::get_thread_type(&mut *conn, &thread_id).await? == ThreadType::CodingAgent;
    }
    Ok(state)
}

/// Settle `check` under the append lock. `false` means the append writes nothing.
#[doc(hidden)]
pub async fn admit(
    tx: &mut Transaction<'_, Postgres>,
    thread_id: Uuid,
    check: &RunCheck,
    events: &mut Vec<(ThreadEvent, EventMeta)>,
) -> Result<bool, sqlx::Error> {
    let (run, settled) = match check {
        RunCheck::UnlessNewerRun(run) => {
            let state = run_state(tx, thread_id, *run).await?;
            return Ok(state.running && !state.newer_run);
        }
        RunCheck::Failure(failed) => (failed.start, failed.settled),
    };
    // A failed statement poisons its transaction, so the read runs in a savepoint.
    let mut probe = tx.begin().await?;
    let read = failed_run_state(&mut probe, thread_id, run).await;
    if read.is_ok() {
        probe.commit().await?;
    } else {
        probe.rollback().await?;
    }
    let landing = landing(read, settled, thread_id);
    let Some((event, mut meta)) = events.pop() else {
        return Ok(false);
    };
    let (event, anchored) = match landing {
        Landing::Nothing => return Ok(false),
        Landing::Failed { anchored } => (event, anchored),
        Landing::Superseded { anchored } => (superseded(event), anchored),
    };
    if !anchored {
        meta.request_event_id = None;
    }
    events.push((event, meta));
    Ok(true)
}

/// A read after the failure means the failed run's own session lives on and works.
static REMOVAL_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH failure AS (SELECT $2::bigint AS sequence), \
              run AS (SELECT COALESCE( \
                  (SELECT a.sequence FROM events a WHERE a.thread_id = $1 AND a.id = $3), \
                  (SELECT MAX(t.sequence) FROM events t, failure WHERE t.thread_id = $1 \
                      AND t.sequence < failure.sequence AND t.event_type = ANY($5)), \
                  0) AS start) \
         SELECT COALESCE((SELECT s.status = $6 AND s.source IN ($7, $8) FROM thread_summaries s \
                           WHERE s.thread_id = $1), FALSE) \
            AND NOT COALESCE((SELECT o.event_type = 'SessionStarted' FROM events o, failure \
                           WHERE o.thread_id = $1 AND o.sequence > failure.sequence \
                             AND o.event_type IN ('SessionStarted', 'SessionEnded') \
                           ORDER BY o.sequence DESC LIMIT 1), FALSE) \
            AND NOT EXISTS (SELECT 1 FROM events i, failure WHERE i.thread_id = $1 \
                           AND i.sequence > failure.sequence \
                           AND i.event_type = 'CodingAgentInputRead') \
            AND NOT EXISTS (SELECT 1 FROM events n, run WHERE n.thread_id = $1 \
                           AND n.sequence > run.start AND n.id <> $4 \
                           AND {RUN_STARTER_SQL} AND NOT {forwarded})",
        forwarded = forwarded_sql("n", " AND p.sequence < (SELECT sequence FROM failure)"),
    )
});

/// The terminal a removal owes, when `removed` was all that kept a failed run's thread
/// `running`. Read under the append lock, before the removal is stored.
///
/// INVARIANT: A late failure ends the thread here, for the first time. A failure that
/// already ended it is not stored again, so the thread settles as `StaleSettle`.
pub(super) async fn owed_by_removal(
    tx: &mut Transaction<'_, Postgres>,
    thread_id: Uuid,
    removed: Uuid,
) -> Result<Option<(ThreadEvent, EventMeta)>, BoxError> {
    let last_end: Option<(String, serde_json::Value, i64)> = sqlx::query_as(
        "SELECT event_type, payload, sequence FROM events \
          WHERE thread_id = $1 AND event_type = ANY($2) ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .bind(run_end_event_types())
    .fetch_optional(&mut **tx)
    .await?;
    let Some((event_type, payload, sequence)) = last_end else {
        return Ok(None);
    };
    if !ThreadEvent::RUN_FAILURE_EVENT_TYPES.contains(&event_type.as_str()) {
        return Ok(None);
    }
    let meta = EventMeta::from_payload(&payload);
    let stranded: bool = sqlx::query_scalar(&REMOVAL_SQL)
        .bind(thread_id)
        .bind(sequence)
        .bind(meta.request_event_id)
        .bind(removed)
        .bind(run_end_event_types())
        .bind(ThreadStatus::Running.as_str())
        .bind(CODING_AGENT_SOURCE)
        .bind(LEGACY_CODING_AGENT_SOURCE)
        .fetch_one(&mut **tx)
        .await?;
    if !stranded {
        return Ok(None);
    }
    if event_type == "SupersededRunFailed" {
        return Ok(Some((
            ThreadEvent::from_stored("ResponseFailed", payload)?,
            meta,
        )));
    }
    Ok(Some((
        ThreadEvent::ResponseAborted {
            text: String::new(),
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: AbortCause::StaleSettle,
        },
        EventMeta::with_actor(Some(MessageOrigin::system())),
    )))
}

impl EventBus {
    /// Store a run's `ResponseFailed`, or its `SupersededRunFailed` when a newer run was
    /// asked for since it began. `Ok(false)` means the run had already settled.
    pub async fn emit_run_failure(
        &self,
        thread_id: Uuid,
        failure: ThreadEvent,
        meta: EventMeta,
        failed: FailedRun,
    ) -> Result<bool, BoxError> {
        if !matches!(failure, ThreadEvent::ResponseFailed { .. }) {
            return Err("a run failure is a ResponseFailed".into());
        }
        self.emit_checked(thread_id, failure, meta, RunCheck::Failure(failed))
            .await
    }

    pub async fn emit_run_failure_or_log(
        &self,
        thread_id: Uuid,
        failure: ThreadEvent,
        meta: EventMeta,
        failed: FailedRun,
        ctx: &str,
    ) {
        if let Err(e) = self
            .emit_run_failure(thread_id, failure, meta, failed)
            .await
        {
            crate::log_legacy!("[EventBus] {ctx} emit failed: {e}");
        }
    }

    /// End a `running` thread with `event`, unless a newer run was asked for since `run`
    /// began.
    pub async fn emit_unless_newer_run(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        run: RunStart,
    ) -> Result<bool, BoxError> {
        self.emit_checked(thread_id, event, meta, RunCheck::UnlessNewerRun(run))
            .await
    }

    /// The extra terminal for a batch that removes a waiting message, if it owes one.
    /// A batch that already ends the turn owes none, and neither does a repeated removal.
    pub(super) async fn terminal_owed_by_removal(
        tx: &mut Transaction<'_, Postgres>,
        thread_id: Uuid,
        events: &[(ThreadEvent, EventMeta)],
    ) -> Result<Option<(ThreadEvent, EventMeta)>, BoxError> {
        let removed = events.iter().find_map(|(event, _)| match event {
            ThreadEvent::QueuedMessageRemoved {
                removed_message_id, ..
            } => Some(*removed_message_id),
            _ => None,
        });
        let Some(removed) = removed else {
            return Ok(None);
        };
        let ends_the_turn = events
            .iter()
            .any(|(event, _)| ThreadEvent::TERMINATOR_EVENT_TYPES.contains(&event.event_type()));
        if ends_the_turn
            || crate::engine::consumption_claim::was_removed(&mut **tx, thread_id, removed).await?
        {
            return Ok(None);
        }
        owed_by_removal(tx, thread_id, removed).await
    }

    async fn emit_checked(
        &self,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        check: RunCheck,
    ) -> Result<bool, BoxError> {
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::RunCheck(check)),
            )
            .await?
            .is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_check_lands_as_a_plain_failure() {
        for settled in [SettledWhen::StarterEnded, SettledWhen::LastTurnEnded] {
            assert_eq!(
                landing(Err(sqlx::Error::RowNotFound), settled, Uuid::nil()),
                Landing::Failed { anchored: true }
            );
        }
    }
}
