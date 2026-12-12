//! Card-slot waiting and permission-prompt posting helpers.

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::event_bus::{BusEvent, CardSlotTaken, EventBus};
use super::question_park_sql::{
    ends_question_park, open_card_exists, PERMISSION_PROMPT_EVENT_TYPES,
};
use super::thread_events::{EventMeta, ThreadEvent};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
pub enum PromptPost {
    Posted,
    Canceled,
}

/// Whether a persisted event can close the thread's open card.
pub fn may_close_a_card(event: &ThreadEvent) -> bool {
    let event_type = event.event_type();
    matches!(
        event_type,
        "UserQuestionAnswered" | "UserQuestionQueued" | "CodingAgentToolResult"
    ) || PERMISSION_PROMPT_EVENT_TYPES
        .iter()
        .any(|(_, resolved)| *resolved == event_type)
        || ends_question_park(event_type)
}

/// Wait until `thread_id` has no open card.
///
/// INVARIANT: Subscribes before checking, so a close between the check and the
/// wait still wakes the caller.
pub async fn wait_for_free_slot(bus: &EventBus, thread_id: Uuid) -> Result<(), BoxError> {
    let mut rx = bus.subscribe();
    while open_card_exists(&mut *bus.pool().acquire().await?, thread_id).await? {
        loop {
            match rx.recv().await {
                Ok(emitted) => {
                    if let BusEvent::Thread {
                        thread_id: id,
                        event,
                        ..
                    } = &emitted.typed
                    {
                        if *id == thread_id && emitted.seq.is_some() && may_close_a_card(event) {
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(broadcast::error::RecvError::Closed) => {
                    return Err("the event bus closed".into())
                }
            }
        }
    }
    Ok(())
}

/// Emit a permission prompt once the thread's card slot is free.
///
/// INVARIANT: `cancel` interrupts only the wait, never the emit, so a written
/// card always reaches its caller.
pub async fn post_permission_prompt(
    bus: &EventBus,
    thread_id: Uuid,
    event: ThreadEvent,
    meta: EventMeta,
    cancel: Option<&CancellationToken>,
) -> Result<PromptPost, BoxError> {
    loop {
        let wait = wait_for_free_slot(bus, thread_id);
        match cancel {
            Some(token) => tokio::select! {
                biased;
                _ = token.cancelled() => return Ok(PromptPost::Canceled),
                waited = wait => waited?,
            },
            None => wait.await?,
        }
        match bus
            .emit(BusEvent::Thread {
                thread_id,
                event: event.clone(),
                meta: meta.clone(),
            })
            .await
        {
            Err(e) if e.is::<CardSlotTaken>() => continue,
            emitted => return emitted.map(|_| PromptPost::Posted),
        }
    }
}
