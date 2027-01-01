use super::{AbortCause, CancelCause, EventChannel, EventMeta, MessageOrigin, ThreadEvent};

/// INVARIANT: Single grep target for "where can a response be canceled?". `meta.actor`
/// should be `Some(_)` whenever the cancel originated at the chat-cancel
/// HTTP handler — the handler resolves the actor and stamps it on the
/// per-thread `ThreadHandle.cancel_actor` slot, which the agentic loop's
/// cancel arms drain via `take_cancel_actor` and merge into the emitted
/// meta (see `meta_with_cancel_actor` in `agentic_loop.rs`). Engine-
/// internal cancels (shutdown, restart) leave the slot empty on purpose
/// because they pre-emit their own boundary events with explicit actor
/// upstream. The idempotency gate below suppresses the loop's follow-up emit
/// when the pre-emitted terminator shares the same `request_event_id`. All
/// three engine-internal pre-emits resolve that anchor through
/// `engine::in_flight_request_event_id` (`/api/v1/restart` via
/// `abort_in_flight_for_restart`, the 60 s safety net via
/// `emit_stuck_thread_eviction_abort`, and the teardown sweep via
/// `shutdown_active_threads`), so they match whenever the turn is one that
/// registered a `ThreadHandle`, which is every chat turn. A turn with no handle
/// (the spawn dispatcher's `run_direct_agent` resume) still falls back to the
/// originating-type guess and can still miss, exactly as before.
///
/// Idempotent against pre-emitted terminators: if `meta.request_event_id` is
/// set and a `ResponseGenerated`/`ResponseCanceled`/`ResponseAborted`/
/// `ResponseFailed` already exists for it, this is a no-op. Covers the
/// `/api/v1/restart` race: `abort_in_flight_for_restart` pre-emits
/// `ResponseAborted{actor: device}` for the in-flight chat thread, then
/// cancels its token; the agentic loop's cancel branch fires moments later
/// and would otherwise stack a phantom `ResponseCanceled{UserStop}` boundary
/// on top of the "Paused by restart" panel.
///
/// The gate matches on the request id and nothing else, deliberately. It is
/// therefore only as good as the anchor the pre-emit carries: while the restart
/// path guessed that anchor from the newest originating-type event, a queued
/// follow-up or a `ContinuationStarted` turn made the ids disagree, the gate
/// found nothing, and both boundaries rendered on two different exchanges
/// (`docs/plans/2026-08-06-restart-abort-anchors-on-the-in-flight-turn.md`).
/// Widening it to "any recent terminator" would paper over that class and would
/// also swallow the legitimate cancel a user's Stop produces moments after an
/// unrelated abort. Fix the anchor, not the gate.
#[allow(clippy::too_many_arguments)]
pub async fn emit_response_canceled(
    bus: &crate::engine::event_bus::EventBus,
    pool: &sqlx::PgPool,
    thread_id: uuid::Uuid,
    cause: CancelCause,
    text: String,
    images: Vec<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    meta: EventMeta,
    log_tag: &str,
) {
    if let Some(req_id) = meta.request_event_id {
        if has_terminator_for(pool, thread_id, req_id).await {
            crate::log_legacy!(
                "[{}] Skipping ResponseCanceled — terminator already exists for request {} on thread {}",
                log_tag,
                req_id,
                thread_id
            );
            return;
        }
    }
    bus.emit_or_log(
        crate::engine::event_bus::BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ResponseCanceled {
                text,
                images,
                model,
                reasoning_effort,
                cause,
            },
            meta,
        },
        log_tag,
    )
    .await;
}

/// INVARIANT: True iff a terminator (`ResponseGenerated`/`ResponseCanceled`/
/// `ResponseAborted`/`ResponseFailed`), or the run's late failure, already exists in the events table
/// for `(thread_id, request_event_id)`. Shared by `emit_response_canceled`
/// (skip-emit gate) and `agentic_loop::ensure_terminator_emitted`
/// (post-loop fallback gate). Fails open on DB error: returns `false` so
/// the caller still emits — a phantom terminal is much better than leaving
/// the UI stuck on "running" because the DB hiccupped.
pub async fn has_terminator_for(
    pool: &sqlx::PgPool,
    thread_id: uuid::Uuid,
    request_event_id: uuid::Uuid,
) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(\
            SELECT 1 FROM events \
            WHERE aggregate_id = $1 \
              AND event_type = ANY($3::text[]) \
              AND payload->>'request_event_id' = $2\
        )",
    )
    .bind(thread_id.to_string())
    .bind(request_event_id.to_string())
    .bind(crate::engine::event_bus::late_failure::run_end_event_types())
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[ThreadEvents] has_terminator_for query failed for request {} on thread {}: {}",
            request_event_id,
            thread_id,
            e
        );
        false
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn emit_response_aborted(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    cause: AbortCause,
    text: String,
    images: Vec<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    meta: EventMeta,
    log_tag: &str,
) {
    bus.emit_or_log(
        crate::engine::event_bus::BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ResponseAborted {
                text,
                images,
                model,
                reasoning_effort,
                cause,
            },
            meta,
        },
        log_tag,
    )
    .await;
}

/// INVARIANT: Fire-and-forget `ContinuationRequested` emit with consistent meta shape.
/// Its callers include `agent_question`'s answered-after-idle resume, the
/// safety-net watchdog auto-recovery and the strip's **Harden**. The continue
/// endpoint `/api/v1/threads/{id}/continue` emits inline, because it
/// propagates `Err` to an HTTP 500. `reason` must be one of the `*_REASON`
/// constants in `agent_recovery`; new reasons must opt in to
/// `continue_should_open_resume_exchange` deliberately.
///
/// Returns whether the request actually PERSISTED, so a caller that has to know
/// can tell "the dispatcher will see this" from "it was logged and dropped".
/// Fire-and-forget callers ignore it, as the `_or_log` name implies. The one
/// caller that must not is `resume_pending_switches`: it hands its actuated ids
/// to `settle_unresumed_switch_threads`, which SKIPS them, so treating a dropped
/// request as actuated would suppress the thread's Continue button forever.
/// `Ok(None)` counts as not-persisted for the same reason an `Err` does: the
/// lifecycle rejected the event, so no dispatcher will ever act on it.
pub async fn emit_continuation_requested_or_log(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    reason: &str,
    actor: Option<MessageOrigin>,
    log_tag: &str,
) -> bool {
    let event = crate::engine::event_bus::BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ContinuationRequested {
            reason: reason.to_string(),
        },
        meta: EventMeta {
            channel: Some(EventChannel::CODING_AGENT),
            actor,
            ..EventMeta::NONE
        },
    };
    match bus.emit(event).await {
        Ok(Some(_)) => true,
        Ok(None) => {
            crate::log_legacy!(
                "[EventBus] {} not persisted (rejected by lifecycle)",
                log_tag
            );
            false
        }
        Err(e) => {
            crate::log_legacy!("[EventBus] {} emit failed: {}", log_tag, e);
            false
        }
    }
}

#[derive(Debug)]
pub enum ApplyRequestError {
    Refused(crate::engine::event_bus::HookRefusal),
    Persist(Box<dyn std::error::Error + Send + Sync>),
}

impl std::fmt::Display for ApplyRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refusal) => write!(f, "{refusal}"),
            Self::Persist(error) => write!(f, "Could not record Apply request: {error}"),
        }
    }
}

impl std::error::Error for ApplyRequestError {}

#[allow(clippy::too_many_arguments)]
pub async fn emit_change_apply_requested(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    change_id: uuid::Uuid,
    branch_name: &str,
    repo_root: &str,
    attempt: u32,
    commit_sha: Option<&str>,
    actor: Option<MessageOrigin>,
) -> Result<i64, ApplyRequestError> {
    emit_change_apply_requested_with_batch(
        bus,
        thread_id,
        change_id,
        branch_name,
        repo_root,
        attempt,
        commit_sha,
        None,
        actor,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn emit_change_apply_requested_with_batch(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    change_id: uuid::Uuid,
    branch_name: &str,
    repo_root: &str,
    attempt: u32,
    commit_sha: Option<&str>,
    batch_id: Option<uuid::Uuid>,
    actor: Option<MessageOrigin>,
) -> Result<i64, ApplyRequestError> {
    let event = ThreadEvent::ChangeApplyRequested {
        change_id: change_id.to_string(),
        branch_name: branch_name.into(),
        repo_root: repo_root.into(),
        attempt,
        commit_sha: commit_sha.map(str::to_string),
        snapshot_sha: None,
        files: None,
        batch_id,
    };
    emit_apply_request(bus, thread_id, event, actor).await
}

#[allow(clippy::too_many_arguments)]
pub async fn emit_change_apply_requested_at(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    change_id: uuid::Uuid,
    branch_name: &str,
    repo_root: &str,
    snapshot_sha: &str,
    files: &[String],
    actor: Option<MessageOrigin>,
    built_in_refused: Option<bool>,
) -> Result<i64, ApplyRequestError> {
    let event = ThreadEvent::ChangeApplyRequested {
        change_id: change_id.to_string(),
        branch_name: branch_name.into(),
        repo_root: repo_root.into(),
        attempt: 1,
        commit_sha: Some(snapshot_sha.to_owned()),
        snapshot_sha: Some(snapshot_sha.to_owned()),
        files: Some(files.to_vec()),
        batch_id: None,
    };
    emit_apply_request_with_built_in_refused(bus, thread_id, event, actor, built_in_refused).await
}

pub async fn emit_apply_request(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    event: ThreadEvent,
    actor: Option<MessageOrigin>,
) -> Result<i64, ApplyRequestError> {
    emit_apply_request_with_built_in_refused(bus, thread_id, event, actor, None).await
}

pub async fn emit_apply_request_with_built_in_refused(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    event: ThreadEvent,
    actor: Option<MessageOrigin>,
    built_in_refused: Option<bool>,
) -> Result<i64, ApplyRequestError> {
    let meta = EventMeta::with_actor(actor);
    let asked = match built_in_refused {
        Some(refused) => {
            bus.ask_hooks_with_built_in_refused(thread_id, &event, &meta, refused)
                .await
        }
        None => bus.ask_hooks(thread_id, &event, &meta).await,
    }
    .map_err(ApplyRequestError::Refused)?;
    let emitted = bus
        .emit_asked(asked, thread_id, event, meta)
        .await
        .map_err(ApplyRequestError::Persist)?;
    emitted
        .map(|r| r.seq)
        .ok_or_else(|| ApplyRequestError::Persist("ChangeApplyRequested was not persisted".into()))
}

pub async fn emit_change_apply_answered(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    change_id: uuid::Uuid,
    status: crate::engine::thread_events::ApplyAnswerStatus,
    request_sequence: Option<i64>,
) {
    bus.emit_or_log(
        crate::engine::event_bus::BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ChangeApplyAnswered {
                change_id: change_id.to_string(),
                status,
                request_sequence,
            },
            meta: EventMeta::NONE,
        },
        "[Apply] ChangeApplyAnswered",
    )
    .await;
}
