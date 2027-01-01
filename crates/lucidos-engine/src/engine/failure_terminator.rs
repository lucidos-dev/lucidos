use uuid::Uuid;

/// INVARIANT: The failure sibling of `ensure_terminator_emitted`, sharing its gate.
/// Emits an ANCHORED `ResponseFailed` unless a terminator already landed for
/// `request_event_id`. A coding-agent run that a newer run overtook gets a
/// `SupersededRunFailed` instead (`event_bus::late_failure`).
///
/// Every error exit that happens once an exchange exists funnels through
/// here, which is what makes `process_message_with_steps` the single owner of
/// a turn's terminator. Its callers used to each bolt on their own
/// `ResponseFailed` with `EventMeta::NONE`, because the pre-loop exits emitted
/// nothing. Anchorless, those copies walked straight past the gate. So every
/// in-loop failure wrote the event twice and fired every subscribed trigger
/// twice. Anchor the emit and the gate does its job.
pub async fn ensure_failure_terminator_emitted(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    request_event_id: Uuid,
    channel: Option<crate::engine::thread_events::EventChannel>,
    error: &str,
) {
    ensure_agent_failure_terminator_emitted(bus, thread_id, request_event_id, channel, error, None)
        .await;
}

pub async fn ensure_run_failure_terminator_emitted(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    request_event_id: Uuid,
    channel: Option<crate::engine::thread_events::EventChannel>,
    error: &(dyn std::error::Error + Send + Sync + 'static),
) {
    if crate::engine::start_failure::awaits_owner(error) {
        return;
    }
    ensure_agent_failure_terminator_emitted(
        bus,
        thread_id,
        request_event_id,
        channel,
        &error.to_string(),
        crate::engine::start_failure::agent_exit_of(error),
    )
    .await;
}

async fn ensure_agent_failure_terminator_emitted(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    request_event_id: Uuid,
    channel: Option<crate::engine::thread_events::EventChannel>,
    error: &str,
    agent_exit: Option<crate::engine::thread_events::CodingAgentExit>,
) {
    // INVARIANT: The quoted reason belongs to the closed batch, not the current run.
    let spend_cap = if error.starts_with(crate::engine::ports::landing::FAILED_BATCH_REFUSAL_PREFIX)
    {
        None
    } else {
        crate::llm::spend_cap::SpendCapNotice::from_text(
            crate::llm::spend_cap::SpendCapFallback::Provider,
            error,
        )
    };
    bus.emit_run_failure_or_log(
        thread_id,
        crate::engine::thread_events::ThreadEvent::ResponseFailed {
            error: error.to_string(),
            spend_cap,
            agent_exit,
            provider_error: None,
        },
        crate::engine::thread_events::EventMeta {
            request_event_id: Some(request_event_id),
            channel,
            ..crate::engine::thread_events::EventMeta::NONE
        },
        crate::engine::event_bus::late_failure::FailedRun::answering(request_event_id),
        "[AgenticLoop] ResponseFailed (turn failed outside the loop)",
    )
    .await;
}
