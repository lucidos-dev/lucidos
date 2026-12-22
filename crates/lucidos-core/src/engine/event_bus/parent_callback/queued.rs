use super::{batch_still_working_sql, child_label};
use crate::engine::event_bus::{
    thread_emit_depth, BusEvent, EventBus, SystemEvent, ThreadAppendEffect,
};
use crate::engine::thread_events::{
    ChildCompletionStatus, EventMeta, MessageOrigin, ThreadEvent, WakeMode,
};
use uuid::Uuid;

pub struct QueuedParentSettlement {
    parent: Uuid,
    child: Uuid,
    parent_is_coding_agent: bool,
    wake: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct QueuedChild {
    thread_id: Uuid,
    parent_is_coding_agent: bool,
    wake_mode: Option<String>,
    title: Option<String>,
    summary: String,
    batch_still_working: bool,
}

const QUEUED_CHILD_SQL: &str = "SELECT q.thread_id, p.thread_id AS parent_thread_id, \
    p.is_coding_agent AS parent_is_coding_agent, q.request->>'wake_mode' AS wake_mode, \
    q.request->>'title' AS title, q.summary FROM thread_queue q \
    JOIN thread_summaries p ON p.thread_id::text = q.request->>'parent_thread_id' \
    WHERE q.id = $1 AND p.state IS DISTINCT FROM 'discarded' \
      AND q.thread_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM thread_summaries c WHERE c.thread_id = q.thread_id)";

impl EventBus {
    /// INVARIANT: Append the queue drop and its report under the same fan-in lock.
    /// The caller delivers the wake only after releasing its queue lock.
    pub async fn record_queue_drop(
        &self,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<QueuedParentSettlement>, Box<dyn std::error::Error + Send + Sync>> {
        let dropped = SystemEvent::ThreadQueueDropped {
            entry_id,
            reason: reason.into(),
            actor,
        };
        let parent: Option<Uuid> = sqlx::query_scalar(&format!(
            "SELECT parent_thread_id FROM ({QUEUED_CHILD_SQL}) c"
        ))
        .bind(entry_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(parent) = parent else {
            self.emit_as_trigger(BusEvent::System(dropped), emitting_trigger_id)
                .await?;
            return Ok(None);
        };
        let _lock = self.fan_in_locks.lock(parent).await;
        let work = batch_still_working_sql("c", "$2", "$3");
        let child: Option<QueuedChild> = sqlx::query_as(&format!(
            "SELECT c.*, {work} AS batch_still_working FROM ({QUEUED_CHILD_SQL}) c WHERE c.parent_thread_id = $4"
        ))
        .bind(entry_id)
        .bind(crate::core::store::active_thread_statuses())
        .bind(WakeMode::WakeWhenAllDone.as_str())
        .bind(parent)
        .fetch_optional(&self.pool)
        .await?;
        let Some(child) = child else {
            self.emit_as_trigger(BusEvent::System(dropped), emitting_trigger_id)
                .await?;
            return Ok(None);
        };
        let title = child_label(child.title, Some(child.summary));
        let status = ChildCompletionStatus::Canceled;
        let summary = "Canceled before start.".to_owned();
        let mode = child.wake_mode.as_deref().and_then(WakeMode::parse);
        let file = mode == Some(WakeMode::NoWake)
            || (mode == Some(WakeMode::WakeWhenAllDone) && child.batch_still_working)
            || self
                .parent_holds_wake(parent, Some(child.parent_is_coding_agent))
                .await;
        let card = if file {
            ThreadEvent::ChildReportFiled {
                child_thread_id: child.thread_id,
                child_thread_title: Some(title),
                status,
                summary,
                never_started: true,
                pending_change_ids: Vec::new(),
                sub_thread_pending_changes: Vec::new(),
                integrated_branch: None,
            }
        } else {
            ThreadEvent::ChildThreadCompleted {
                child_thread_id: child.thread_id,
                child_thread_title: Some(title),
                child_terminal_event_id: None,
                status,
                summary,
                never_started: true,
                pending_change_ids: Vec::new(),
                sub_thread_pending_changes: Vec::new(),
                integrated_branch: None,
            }
        };
        let appended = self
            .append_thread_events_with_question(
                parent,
                vec![(card, EventMeta::NONE)],
                thread_emit_depth(parent),
                emitting_trigger_id,
                None,
                Some(ThreadAppendEffect::QueueDrop(Box::new(dropped))),
            )
            .await?
            .and_then(|mut events| events.pop())
            .ok_or("The queued cancellation report could not be recorded.")?;
        Ok(Some(QueuedParentSettlement {
            parent,
            child: child.thread_id,
            parent_is_coding_agent: child.parent_is_coding_agent,
            wake: (!file).then_some(appended.event_id),
        }))
    }

    pub async fn dispatch_queue_drop(&self, settlement: Option<QueuedParentSettlement>) {
        let Some(settlement) = settlement else { return };
        if let Some(completed) = settlement.wake {
            let wake = self
                .update_parent_after_child_terminal(settlement.parent)
                .await;
            if !self.send_parent_callback(
                settlement.parent,
                settlement.child,
                completed,
                None,
                settlement.parent_is_coding_agent,
            ) {
                self.roll_back_parent_wake(settlement.parent, wake.as_ref())
                    .await;
            }
        }
        self.settle_idle_integrated_ancestors(settlement.parent)
            .await;
    }
}
