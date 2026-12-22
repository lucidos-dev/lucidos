use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus, IntegratedChildMoveRefused};
pub(crate) use crate::engine::ports::chat::{ChildDetachError, DetachAck, DetachCaller};
use crate::engine::thread_events::{EventMeta, ThreadEvent};

type TargetRow = (Option<Uuid>, Option<String>, Option<String>, Option<String>);

#[easy_ext::ext(ChildDetachExt)]
pub(crate) impl crate::engine::LucidosEngine {
    async fn authorize_child_detach(
        pool: &sqlx::PgPool,
        caller: DetachCaller,
        target: Uuid,
    ) -> Result<(Uuid, String), ChildDetachError> {
        if let DetachCaller::Agent(caller_thread) = caller {
            match caller_thread {
                None => return Err(ChildDetachError::NoCaller),
                Some(id) if id == target => return Err(ChildDetachError::SelfTarget(target)),
                Some(_) => {}
            }
        }

        let row: Option<TargetRow> = sqlx::query_as(
            "SELECT parent_thread_id, state, title, first_message \
             FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(target)
        .fetch_optional(pool)
        .await
        .map_err(|e| ChildDetachError::Internal(e.to_string()))?;
        let Some((parent, state, title, first_message)) = row else {
            return Err(ChildDetachError::UnknownThread(target));
        };

        let parent = match (caller, parent) {
            (DetachCaller::Agent(caller_thread), parent) if parent != caller_thread => {
                return Err(ChildDetachError::NotYourChild(target));
            }
            (_, None) => return Err(ChildDetachError::NotAChild(target)),
            (_, Some(parent)) => parent,
        };
        if state.as_deref() == Some("discarded") {
            return Err(ChildDetachError::Discarded(target));
        }

        Ok((
            parent,
            super::child_follow_up::child_label(title, first_message.as_deref()),
        ))
    }

    async fn detach_child_thread(
        &self,
        caller: DetachCaller,
        target: Uuid,
        meta: EventMeta,
    ) -> Result<DetachAck, ChildDetachError> {
        Self::move_child_to_top_level(&self.event_bus, caller, target, meta).await
    }

    async fn move_child_to_top_level(
        bus: &EventBus,
        caller: DetachCaller,
        target: Uuid,
        meta: EventMeta,
    ) -> Result<DetachAck, ChildDetachError> {
        let (former_parent_id, child_title) =
            Self::authorize_child_detach(bus.pool(), caller, target).await?;

        let emitted = Box::pin(bus.emit(BusEvent::Thread {
            thread_id: former_parent_id,
            event: ThreadEvent::ChildThreadDetached {
                child_thread_id: target,
                child_thread_title: Some(child_title.clone()),
            },
            meta,
        }))
        .await
        .map_err(
            |error| match error.downcast::<IntegratedChildMoveRefused>() {
                Ok(refusal) => ChildDetachError::Integrated(*refusal),
                Err(error) => ChildDetachError::Internal(error.to_string()),
            },
        )?;
        if emitted.is_none() {
            return Err(ChildDetachError::NotAChild(target));
        }

        crate::log_legacy!(
            "[ChildDetach] Moved {} out of {} to top level",
            target,
            former_parent_id
        );
        Ok(DetachAck {
            child_thread_id: target,
            child_title,
            former_parent_id,
        })
    }
}

#[cfg(test)]
#[path = "child_detach_tests.rs"]
mod tests;
