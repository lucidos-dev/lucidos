use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus};
pub(crate) use crate::engine::ports::agent_session::{
    describe_spawn_refusal, spawn_provenance, SpawnRefusal,
};
#[cfg(test)]
use crate::engine::ports::agent_session::{spawn_verdict, RefusedOrigin, SpawnRoot};
use crate::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};
use crate::scheduler::notifications::Tap;
use crate::scheduler::user_tasks::{
    emit_trigger_notification, trigger_failure_title, TriggerNotification,
};

#[path = "spawn_gate_metered_billing.rs"]
pub(crate) mod metered_billing;
#[path = "spawn_gate_remote_start.rs"]
pub(crate) mod remote_start;
#[path = "spawn_gate_trigger_start.rs"]
pub(crate) mod trigger_start;

async fn record_spawn_refusal(
    bus: &EventBus,
    thread_id: Uuid,
    origin_id: Uuid,
    refusal: &SpawnRefusal,
) -> Option<TriggerNotification> {
    crate::log_legacy!("[SpawnGate] Refused a coding-agent run on thread {thread_id}: {refusal:?}");
    let failure = refusal.to_string();
    bus.emit_or_log(
        BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ResponseFailed {
                error: failure.clone(),
                spend_cap: None,
                agent_exit: None,
                provider_error: None,
            },
            meta: EventMeta {
                request_event_id: Some(origin_id),
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        },
        "[SpawnGate] ResponseFailed",
    )
    .await;
    let SpawnRefusal::DeletedTrigger {
        trigger_id,
        trigger_name,
    } = refusal
    else {
        return None;
    };
    let title = trigger_failure_title(trigger_name.as_deref().unwrap_or("Deleted trigger"));
    let notice = TriggerNotification::new(&title, &failure);
    if let Err(e) =
        emit_trigger_notification(bus, trigger_id, &notice, Some(thread_id), Tap::Modal).await
    {
        crate::log_legacy!("[SpawnGate] Failed to notify that {trigger_id} was refused: {e}");
    }
    Some(notice)
}

#[easy_ext::ext(SpawnGateExt)]
pub(crate) impl crate::engine::LucidosEngine {
    async fn gate_coding_agent_spawn(
        &self,
        thread_id: Uuid,
        origin_id: Uuid,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        remote_start::gate_remote_start(&self.event_bus, thread_id, EventChannel::CODING_AGENT)
            .await?;
        // Switch recovery can dispatch resumes before the scheduler replays
        // trigger configs. An absent grant is meaningful only after startup.
        self.session_spawn_gate.wait().await;
        let refusal = {
            let _guard = self.trigger_write_lock().lock().await;
            let provenance = spawn_provenance(self.pool(), thread_id).await;
            match describe_spawn_refusal(self.pool(), provenance, &self.trigger_configs).await {
                None => return trigger_start::park(self, thread_id, origin_id, None).await,
                Some(SpawnRefusal::UngrantedTrigger { trigger_id, .. }) => {
                    return trigger_start::park(self, thread_id, origin_id, Some(&trigger_id))
                        .await;
                }
                Some(refusal) => refusal,
            }
        };
        let notice = record_spawn_refusal(&self.event_bus, thread_id, origin_id, &refusal).await;
        if let (Some(notice), Some(engine)) = (notice, self.try_clone_arc()) {
            crate::scheduler::push::send_push_to_all(
                &engine,
                &notice.title,
                &notice.message,
                Some(notice.id),
            );
        }
        Err(refusal.to_string().into())
    }
}

#[cfg(test)]
#[path = "spawn_gate_tests.rs"]
mod tests;
