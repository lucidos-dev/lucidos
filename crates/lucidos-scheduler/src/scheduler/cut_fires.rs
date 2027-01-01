use crate::engine::event_bus::{turn_state::backfill_done, BusEvent, EventBus};
use crate::engine::thread_events::queue::ThreadQueueRequest;
use crate::engine::thread_events::{
    emit_response_aborted, AbortCause, ActorMode, EventChannel, EventMeta, FireRetry,
    MessageOrigin, RetryOf, RetrySkipReason, ThreadEvent, HUMAN_MESSAGE_SQL,
};
use crate::ports::notifications::{NavigateTarget, NavigateUi, Tap};
use crate::ports::scheduler::{
    emit_trigger_notification, record_trigger_executed_at, SchedulerQueueBridge,
    TriggerNotification,
};
use crate::scheduler::user_tasks::send_trigger_notification_push;
use crate::triggers::{TriggerConfig, TriggerRunStatus};
use crate::SharedHost;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) const FIRE_RETRY_WINDOW_SECS: i64 = 24 * 60 * 60;
pub(super) const BOOT_REPORT_LOOKBACK_SECS: i64 = 7 * 24 * 60 * 60;
type Error = Box<dyn std::error::Error + Send + Sync>;

// INVARIANT: `recent` only narrows the driving set. A cut fire's last terminal
// lies inside the lookback, so its thread is always in `recent`; every
// predicate below still decides. `idx_events_type_created_id` serves it.
// `OFFSET 0` keeps each NOT EXISTS a per-thread probe. As an anti-join, the
// planner reads every human message in the table instead.
const HISTORICAL_CUT_FIRE_THREADS: &str = concat!(
    "(SELECT DISTINCT aggregate_id FROM events \
         WHERE created > now() - make_interval(secs => $1) AND event_type IN (",
    turn_terminal_events!(),
    ")) recent JOIN thread_summaries ts ON ts.thread_id::text = recent.aggregate_id",
);

const PROJECTED_CUT_FIRE_THREADS: &str =
    "thread_turn_states s JOIN thread_summaries ts USING (thread_id)";

const CUT_TRIGGER_FIRES_SQL: &str = concat!(
    "SELECT ts.thread_id, fire.id AS fire_event_id, fire.created AS started_at, \
     fire.payload AS fire_payload, terminal.payload AS terminal_payload, \
     terminal.event_type AS terminal_type, \
     EXISTS(SELECT 1 FROM events WHERE aggregate_id = ts.thread_id::text \
            AND event_type = 'TriggerCompleted' AND sequence > fire.sequence) AS completed \
     FROM {fire_threads} \
     CROSS JOIN LATERAL (SELECT id, created, payload, sequence FROM events \
         WHERE aggregate_id = ts.thread_id::text AND event_type = 'TriggerStarted' \
         ORDER BY sequence DESC LIMIT 1) fire \
     CROSS JOIN LATERAL (SELECT event_type, payload, created, sequence FROM events \
         WHERE aggregate_id = ts.thread_id::text AND sequence > fire.sequence \
           AND event_type IN (",
    turn_terminal_events!(),
    concat!(
        ") ORDER BY sequence DESC LIMIT 1) terminal \
     WHERE ts.source = 'trigger' AND ts.parent_thread_id IS NULL {projection_filter} \
       AND fire.sequence > ",
        lucidos_snapshot::core::snapshot::boundary::restore_floor_sql!(),
        " \
       AND terminal.created > now() - make_interval(secs => $1) \
       AND NOT EXISTS(SELECT 1 FROM events WHERE aggregate_id = ts.thread_id::text \
           AND sequence > fire.sequence AND ({human_message}) OFFSET 0) \
       AND NOT EXISTS(SELECT 1 FROM events WHERE aggregate_id = ts.thread_id::text \
           AND event_type = 'TriggerRunInterrupted' AND sequence > terminal.sequence OFFSET 0) \
       AND NOT {parked} \
     ORDER BY fire.sequence"
    )
);

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Candidate {
    thread_id: Uuid,
    fire_event_id: Uuid,
    started_at: DateTime<Utc>,
    fire_payload: serde_json::Value,
    terminal_payload: serde_json::Value,
    terminal_type: String,
    completed: bool,
}

#[doc(hidden)]
pub struct CutFire {
    pub thread_id: Uuid,
    pub fire_event_id: Uuid,
    pub trigger_id: String,
    pub trigger_name: String,
    pub started_at: DateTime<Utc>,
    pub completed: bool,
    pub already_retried: bool,
}

#[doc(hidden)]
pub async fn find_cut_fires(pool: &PgPool) -> Result<Vec<CutFire>, Error> {
    let rows = cut_fire_candidates(pool, backfill_done(pool).await?).await?;
    let mut fires = Vec::new();
    for row in rows {
        let terminal = ThreadEvent::from_stored(&row.terminal_type, row.terminal_payload.clone());
        let actor = row
            .terminal_payload
            .get("actor")
            .cloned()
            .map(serde_json::from_value::<MessageOrigin>)
            .transpose()
            .map_err(Error::from);
        let start = ThreadEvent::from_stored("TriggerStarted", row.fire_payload);
        match (terminal, actor, start) {
            (
                Ok(ThreadEvent::ResponseAborted { cause, .. }),
                Ok(actor),
                Ok(ThreadEvent::TriggerStarted {
                    trigger_id,
                    trigger_name,
                    retry_of,
                    ..
                }),
            ) if cause.is_transient() && !cause.promises_auto_resume(actor.as_ref()) => {
                fires.push(CutFire {
                    thread_id: row.thread_id,
                    fire_event_id: row.fire_event_id,
                    trigger_name: trigger_name.unwrap_or_else(|| trigger_id.clone()),
                    trigger_id,
                    started_at: row.started_at,
                    completed: row.completed,
                    already_retried: retry_of.is_some(),
                });
            }
            (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
                log_legacy!(
                    "[CutFires] Cannot read fire on thread {}: {}",
                    row.thread_id,
                    error
                );
            }
            _ => log_legacy!(
                "[CutFires] Skipping thread {}: no unresumed restart abort",
                row.thread_id
            ),
        }
    }
    Ok(fires)
}

async fn cut_fire_candidates(
    pool: &PgPool,
    projected: bool,
) -> Result<Vec<Candidate>, sqlx::Error> {
    let (fire_threads, projection_filter) = if projected {
        (
            PROJECTED_CUT_FIRE_THREADS,
            "AND s.fire_id IS NOT NULL AND s.terminal_created > now() - make_interval(secs => $1)",
        )
    } else {
        (HISTORICAL_CUT_FIRE_THREADS, "")
    };
    let sql = CUT_TRIGGER_FIRES_SQL
        .replace("{fire_threads}", fire_threads)
        .replace("{projection_filter}", projection_filter)
        .replace("{human_message}", HUMAN_MESSAGE_SQL)
        .replace(
            "{parked}",
            &crate::engine::question_park_sql::unanswered_question_exists_sql("ts.thread_id::text"),
        );
    sqlx::query_as::<_, Candidate>(&sql)
        .bind(BOOT_REPORT_LOOKBACK_SECS as f64)
        .bind(ActorMode::Human.as_str())
        .fetch_all(pool)
        .await
}

/// INVARIANT: Failure stamping precedes catch-up; a query or emit error never prevents boot.
pub(super) async fn settle_cut_trigger_fires(host: &SharedHost, pool: &PgPool) {
    let fires = match find_cut_fires(pool).await {
        Ok(fires) => fires,
        Err(error) => {
            log_legacy!(
                "[CutFires] Could not find interrupted trigger fires: {}",
                error
            );
            return;
        }
    };
    for fire in fires {
        let result = async {
            let config = host
                .trigger_configs()
                .read()
                .unwrap()
                .get(&fire.trigger_id)
                .cloned();
            let retry = prepare_retry(pool, host.queue_bridge(), config.as_ref(), &fire).await?;
            log_legacy!(
                "[CutFires] Retry decision for thread {}: {:?}",
                fire.thread_id,
                retry
            );
            if failure_stamp_needed(pool, &fire).await? {
                record_trigger_executed_at(
                    host.event_bus(),
                    host.trigger_configs(),
                    &fire.trigger_id,
                    TriggerRunStatus::Failed,
                    fire.started_at,
                )
                .await?;
            }
            report_cut_fire(pool, host.event_bus(), &fire, retry, Some(host)).await?;
            Ok::<_, Error>(())
        }
        .await;
        match result {
            Ok(()) => log_legacy!(
                "[CutFires] Reported interrupted fire on thread {}",
                fire.thread_id
            ),
            Err(error) => log_legacy!(
                "[CutFires] Could not report thread {}: {}",
                fire.thread_id,
                error
            ),
        }
    }
}

#[derive(Clone, Copy)]
struct RetryFacts {
    already_retried: bool,
    completed: bool,
    spawned_work: bool,
    fresh: bool,
    later_slot_due: bool,
    newer_fire: bool,
    available: bool,
    request_available: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum FireRetryDecision {
    Submit,
    Skip(RetrySkipReason),
}

fn decide_retry(facts: RetryFacts) -> FireRetryDecision {
    for (fails, reason) in [
        (facts.already_retried, RetrySkipReason::AlreadyRetried),
        (facts.completed, RetrySkipReason::FireCompleted),
        (facts.spawned_work, RetrySkipReason::SpawnedWork),
        (!facts.fresh, RetrySkipReason::TooOld),
        (facts.later_slot_due, RetrySkipReason::LaterSlotDue),
        (facts.newer_fire, RetrySkipReason::NewerFire),
        (!facts.available, RetrySkipReason::TriggerUnavailable),
        (
            !facts.request_available,
            RetrySkipReason::RequestUnavailable,
        ),
    ] {
        if fails {
            return FireRetryDecision::Skip(reason);
        }
    }
    FireRetryDecision::Submit
}

fn next_slot(
    config: &TriggerConfig,
    started_at: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, Error> {
    let schedules = config
        .schedule
        .iter()
        .map(|s| crate::scheduler::cron_rules::parse_standard_cron(s).map_err(Error::from))
        .collect::<Result<Vec<_>, _>>()?;
    let timezone = config.timezone.parse::<chrono_tz::Tz>()?;
    Ok(
        crate::scheduler::cron_rules::next_occurrences_after(&schedules, timezone, started_at, 1)
            .first()
            .map(|time| time.with_timezone(&Utc)),
    )
}

#[doc(hidden)]
pub async fn rebuild_request(
    pool: &PgPool,
    fire: &CutFire,
) -> Result<Option<ThreadQueueRequest>, Error> {
    let payload: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT queued.payload->'data'->'request' FROM events admitted \
         JOIN events queued ON queued.event_type = 'ThreadQueued' \
           AND queued.payload->'data'->>'entry_id' = admitted.payload->'data'->>'entry_id' \
         WHERE admitted.event_type = 'ThreadQueueAdmitted' \
           AND admitted.payload->'data'->>'thread_id' = $1 \
         ORDER BY admitted.sequence DESC, queued.sequence DESC LIMIT 1",
    )
    .bind(fire.thread_id.to_string())
    .fetch_optional(pool)
    .await?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let request: ThreadQueueRequest = match serde_json::from_value(payload) {
        Ok(request) => request,
        Err(error) => {
            log_legacy!(
                "[CutFires] Cannot rebuild request on thread {}: {}",
                fire.thread_id,
                error
            );
            return Ok(None);
        }
    };
    Ok(match &request {
        ThreadQueueRequest::Cron { trigger_id, .. }
        | ThreadQueueRequest::EventTrigger { trigger_id, .. }
            if trigger_id == &fire.trigger_id =>
        {
            Some(request)
        }
        _ => None,
    })
}

#[doc(hidden)]
pub async fn prepare_retry(
    pool: &PgPool,
    queue: &dyn SchedulerQueueBridge,
    config: Option<&TriggerConfig>,
    fire: &CutFire,
) -> Result<FireRetry, Error> {
    let existing: Option<(String, String)> = sqlx::query_as(
        "SELECT payload->'data'->>'entry_id', payload->'data'->'request'->'retry_of'->>'deadline' \
         FROM events WHERE event_type = 'ThreadQueued' \
           AND payload->'data'->'request'->'retry_of'->>'thread_id' = $1 ORDER BY sequence LIMIT 1",
    )
    .bind(fire.thread_id.to_string())
    .fetch_optional(pool)
    .await?;
    if let Some((entry_id, deadline)) = existing {
        return Ok(FireRetry::Queued {
            entry_id: entry_id.parse()?,
            deadline: deadline.parse()?,
        });
    }
    let next = config
        .map(|config| next_slot(config, fire.started_at))
        .transpose()?
        .flatten();
    let (fresh, later_slot_due, spawned_work, newer_fire): (bool, bool, bool, bool) =
        sqlx::query_as(
            "SELECT now() < $1::timestamptz + make_interval(secs => $2), \
         COALESCE($3::timestamptz <= now(), false), \
         EXISTS(SELECT 1 FROM thread_summaries WHERE parent_thread_id = $4), \
         EXISTS(SELECT 1 FROM events WHERE event_type = 'TriggerStarted' \
           AND payload->>'trigger_id' = $5 \
           AND sequence > (SELECT sequence FROM events WHERE id = $6))",
        )
        .bind(fire.started_at)
        .bind(FIRE_RETRY_WINDOW_SECS as f64)
        .bind(next)
        .bind(fire.thread_id)
        .bind(&fire.trigger_id)
        .bind(fire.fire_event_id)
        .fetch_one(pool)
        .await?;
    let request = rebuild_request(pool, fire).await?;
    let facts = RetryFacts {
        already_retried: fire.already_retried,
        completed: fire.completed,
        spawned_work,
        fresh,
        later_slot_due,
        newer_fire,
        available: config.is_some_and(|config| !config.paused),
        request_available: request.is_some(),
    };
    if let FireRetryDecision::Skip(reason) = decide_retry(facts) {
        return Ok(FireRetry::Skipped { reason });
    }
    let deadline = (fire.started_at + chrono::Duration::seconds(FIRE_RETRY_WINDOW_SECS))
        .min(next.unwrap_or(DateTime::<Utc>::MAX_UTC));
    let mut request = request.expect("eligible request");
    match &mut request {
        ThreadQueueRequest::Cron { retry_of, .. }
        | ThreadQueueRequest::EventTrigger { retry_of, .. } => {
            *retry_of = Some(RetryOf {
                thread_id: fire.thread_id,
                deadline,
            });
        }
        _ => unreachable!("rebuild_request accepts only trigger fires"),
    }
    Ok(match queue.submit_boot_retry(request).await? {
        Some(entry_id) => FireRetry::Queued { entry_id, deadline },
        None => FireRetry::Skipped {
            reason: RetrySkipReason::AlreadyQueued,
        },
    })
}

/// `SystemEvent::aggregate_id` keys a `TriggerExecuted` by its `trigger_id`,
/// so the aggregate index finds this trigger's runs without reading every run.
#[doc(hidden)]
pub async fn failure_stamp_needed(pool: &PgPool, fire: &CutFire) -> Result<bool, Error> {
    Ok(!sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM events WHERE aggregate = 'trigger' AND aggregate_id = $1 \
         AND event_type = 'TriggerExecuted' \
         AND payload->>'trigger_id' = $1 AND (payload->>'last_run')::timestamptz >= $2)",
    )
    .bind(&fire.trigger_id)
    .bind(fire.started_at)
    .fetch_one(pool)
    .await?)
}

fn skip_explanation(reason: RetrySkipReason) -> &'static str {
    match reason {
        RetrySkipReason::AlreadyRetried => "this run was already a retry",
        RetrySkipReason::FireCompleted => {
            "its main work had finished, and Continue resumes the rest"
        }
        RetrySkipReason::SpawnedWork => "it had started sub-threads, which carry on by themselves",
        RetrySkipReason::TooOld => "it started more than 24 hours ago",
        RetrySkipReason::LaterSlotDue => "its next scheduled run is already due",
        RetrySkipReason::NewerFire => "a newer run of this trigger has started",
        RetrySkipReason::TriggerUnavailable => "the trigger is paused, disabled or deleted",
        RetrySkipReason::RequestUnavailable => "Lucidos could not find what started it",
        RetrySkipReason::AlreadyQueued => "another run of this trigger is already queued",
    }
}

#[doc(hidden)]
pub async fn notify_cut_fire(
    pool: &PgPool,
    bus: &EventBus,
    fire: &CutFire,
    retry: &FireRetry,
) -> Result<Option<TriggerNotification>, Error> {
    let title = format!("{}: run interrupted", fire.trigger_name);
    let body = match retry {
        FireRetry::Queued { .. } => {
            "An engine restart interrupted this run. Lucidos is running it again once.".into()
        }
        FireRetry::Skipped { reason } => format!(
            "An engine restart interrupted this run. It was not run again: {}.",
            skip_explanation(*reason)
        ),
    };
    let notice = TriggerNotification::new(&title, &body);
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'NotificationCreated' \
         AND payload->'data'->>'thread_id' = $1 AND payload->'data'->>'title' = $2 \
         AND sequence > (SELECT sequence FROM events WHERE id = $3))",
    )
    .bind(fire.thread_id.to_string())
    .bind(notice.title())
    .bind(fire.fire_event_id)
    .fetch_one(pool)
    .await?;
    if exists {
        return Ok(None);
    }
    emit_trigger_notification(
        bus,
        &fire.trigger_id,
        &notice,
        Some(fire.thread_id),
        Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Thread,
                id: Some(fire.thread_id.to_string()),
                ..Default::default()
            }),
        },
    )
    .await?;
    Ok(Some(notice))
}

#[doc(hidden)]
pub async fn report_cut_fire(
    pool: &PgPool,
    bus: &EventBus,
    fire: &CutFire,
    retry: FireRetry,
    host: Option<&SharedHost>,
) -> Result<(), Error> {
    let notice = notify_cut_fire(pool, bus, fire, &retry).await?;
    if let (Some(notice), Some(host)) = (notice, host) {
        send_trigger_notification_push(&notice, host);
    }
    bus.emit(BusEvent::Thread {
        thread_id: fire.thread_id,
        event: ThreadEvent::TriggerRunInterrupted {
            trigger_id: fire.trigger_id.clone(),
            trigger_name: fire.trigger_name.clone(),
            fire_event_id: fire.fire_event_id,
            retry,
        },
        meta: EventMeta::NONE,
    })
    .await?;
    Ok(())
}

#[doc(hidden)]
pub async fn report_all_with_queue(
    pool: &PgPool,
    bus: &EventBus,
    queue: &dyn SchedulerQueueBridge,
) {
    let config = TriggerConfig::from_created_payload(&serde_json::json!({
        "trigger_id": "cut-fire", "name": "Nightly report",
        "run": {"type": "intent", "intent": "Prepare a report"}, "timezone": "UTC"
    }))
    .unwrap();
    for fire in find_cut_fires(pool).await.unwrap() {
        let retry = prepare_retry(pool, queue, Some(&config), &fire)
            .await
            .unwrap();
        if failure_stamp_needed(pool, &fire).await.unwrap() {
            bus.record_trigger_executed_at(
                &fire.trigger_id,
                TriggerRunStatus::Failed,
                fire.started_at,
            )
            .await
            .unwrap();
        }
        report_cut_fire(pool, bus, &fire, retry, None)
            .await
            .unwrap();
        let notification: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'data' FROM events WHERE event_type = 'NotificationCreated' AND payload->'data'->>'thread_id' = $1"
        ).bind(fire.thread_id.to_string()).fetch_one(pool).await.unwrap();
        assert_eq!(notification["tap"]["to"]["id"], fire.thread_id.to_string());
        assert_eq!(notification["tap"]["to"]["target"], "thread");
        let (stamp, status): (String, String) = sqlx::query_as(
            "SELECT payload->>'last_run', payload->>'status' FROM events WHERE event_type = 'TriggerExecuted' AND payload->>'trigger_id' = $1 ORDER BY sequence DESC LIMIT 1"
        ).bind(&fire.trigger_id).fetch_one(pool).await.unwrap();
        assert_eq!(status, "failed");
        assert_eq!(stamp.parse::<DateTime<Utc>>().unwrap(), fire.started_at);
    }
}

#[doc(hidden)]
pub async fn seed_snapshot_cut(bus: &EventBus) -> Uuid {
    let id = Uuid::new_v4();
    bus.emit(BusEvent::Thread {
        thread_id: id,
        event: ThreadEvent::from_stored(
            "TriggerStarted",
            serde_json::json!({
                "trigger_id": "cut-fire", "trigger_name": "Nightly report", "go_to_review": false
            }),
        )
        .unwrap(),
        meta: EventMeta {
            channel: Some(EventChannel::Trigger),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    emit_response_aborted(
        bus,
        id,
        AbortCause::EngineShutdown,
        "Interrupted".into(),
        vec![],
        None,
        None,
        EventMeta {
            actor: Some(MessageOrigin::system()),
            ..EventMeta::NONE
        },
        "[Test] cut fire",
    )
    .await;
    assert!(find_cut_fires(bus.pool())
        .await
        .unwrap()
        .iter()
        .any(|f| f.thread_id == id));
    id
}

#[doc(hidden)]
pub async fn assert_snapshot_cut_excluded(pool: &PgPool, id: Uuid) {
    assert!(!find_cut_fires(pool)
        .await
        .unwrap()
        .iter()
        .any(|f| f.thread_id == id));
}

#[cfg(test)]
#[path = "cut_fires_tests.rs"]
pub mod tests;
