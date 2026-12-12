use std::collections::HashMap;
use std::sync::RwLock;

use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus};
pub(crate) use crate::engine::ports::agent_session::{
    describe_spawn_refusal, spawn_provenance, SpawnRefusal,
};
#[cfg(test)]
use crate::engine::ports::agent_session::{spawn_refusal, spawn_verdict, RefusedOrigin, SpawnRoot};
use crate::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};
use crate::scheduler::notifications::Tap;
use crate::scheduler::user_tasks::{
    emit_trigger_notification, trigger_failure_title, TriggerNotification,
};
use crate::triggers::TriggerConfig;

#[path = "spawn_gate_remote_start.rs"]
pub(crate) mod remote_start;

/// A refused run, after the gate recorded it. The caller pushes `notice`.
pub(crate) struct SpawnRefused {
    pub(crate) refusal: SpawnRefusal,
    pub(crate) notice: Option<TriggerNotification>,
}

/// Refuse a run on `thread_id` that its root may not start. The refusal ends
/// the turn anchored at `origin_id` with `ResponseFailed`. A trigger's refusal
/// also records a failure notification for that trigger.
pub(crate) async fn enforce_spawn_gate(
    bus: &EventBus,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
    thread_id: Uuid,
    origin_id: Uuid,
) -> Result<(), SpawnRefused> {
    let provenance = spawn_provenance(bus.pool(), thread_id).await;
    let Some(refusal) = describe_spawn_refusal(bus.pool(), provenance, trigger_configs).await
    else {
        return Ok(());
    };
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
    let notice = match &refusal {
        SpawnRefusal::UngrantedTrigger {
            trigger_id,
            trigger_name,
        } => Some((trigger_id, trigger_name.as_str())),
        SpawnRefusal::DeletedTrigger {
            trigger_id,
            trigger_name,
        } => Some((
            trigger_id,
            trigger_name.as_deref().unwrap_or("Deleted trigger"),
        )),
        SpawnRefusal::Origin(_)
        | SpawnRefusal::CallerWorkspace { .. }
        | SpawnRefusal::Unattested(_) => None,
    };
    let notice = if let Some((trigger_id, trigger_name)) = notice {
        let notice = TriggerNotification::new(&trigger_failure_title(trigger_name), &failure);
        if let Err(e) =
            emit_trigger_notification(bus, trigger_id, &notice, Some(thread_id), Tap::Modal).await
        {
            crate::log_legacy!("[SpawnGate] Failed to notify that {trigger_id} was refused: {e}");
        }
        Some(notice)
    } else {
        None
    };
    Err(SpawnRefused { refusal, notice })
}

#[easy_ext::ext(SpawnGateExt)]
pub(crate) impl crate::engine::LucidosEngine {
    /// [`enforce_spawn_gate`] for a run on `thread_id`, pushing a trigger's
    /// failure notice to every device. A remote start the owner has not yet
    /// allowed parks first, with no failure.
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
        let refused =
            match enforce_spawn_gate(&self.event_bus, &self.trigger_configs, thread_id, origin_id)
                .await
            {
                Ok(()) => return Ok(()),
                Err(refused) => refused,
            };
        if let (Some(notice), Some(engine)) = (&refused.notice, self.try_clone_arc()) {
            crate::scheduler::push::send_push_to_all(
                &engine,
                &notice.title,
                &notice.message,
                Some(notice.id),
            );
        }
        Err(refused.refusal.to_string().into())
    }
}

#[cfg(test)]
#[path = "spawn_gate_tests.rs"]
mod tests;
