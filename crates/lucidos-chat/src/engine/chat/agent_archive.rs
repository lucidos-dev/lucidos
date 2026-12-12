use uuid::Uuid;

use crate::engine::archive_family::{archive_family, PinnedMembers};
pub(crate) use crate::engine::ports::chat::{
    record_archive_request, AgentArchiveAck, AgentArchiveError,
};
use crate::engine::thread_events::MessageOrigin;
use crate::engine::thread_lifecycle::ThreadStatus;

type TargetRow = (Option<String>, String, bool, bool, bool);

#[easy_ext::ext(AgentArchiveExt)]
pub(crate) impl crate::engine::LucidosEngine {
    async fn check_agent_archive_eligibility(
        pool: &sqlx::PgPool,
        target: Uuid,
        self_archive: bool,
    ) -> Result<(), AgentArchiveError> {
        let row: Option<TargetRow> = sqlx::query_as(
            "SELECT state, status, coding_agent_change_state = $2, is_saved, \
                    is_home \
             FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(target)
        .bind(crate::engine::thread_lifecycle::ChangeStateKind::Proposed)
        .fetch_optional(pool)
        .await
        .map_err(|e| AgentArchiveError::Internal(e.to_string()))?;
        let Some((state, status, has_pending_changes, is_saved, is_home)) = row else {
            return Err(AgentArchiveError::UnknownThread(target));
        };
        if state.as_deref() == Some("discarded") {
            return Err(AgentArchiveError::Discarded(target));
        }
        if is_home {
            return Err(AgentArchiveError::Refused(
                crate::engine::archive_family::home_thread_rejection(target),
            ));
        }
        if is_saved {
            return Err(AgentArchiveError::Refused(
                crate::engine::archive_family::pinned_rejection(target),
            ));
        }
        if self_archive && ThreadStatus::parse(&status) == ThreadStatus::WaitingForUserAnswer {
            return Err(AgentArchiveError::Refused(
                crate::engine::archive_family::waiting_rejection(target, has_pending_changes),
            ));
        }
        Ok(())
    }

    async fn archive_as_agent(
        &self,
        caller: Option<Uuid>,
        target: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentArchiveAck, AgentArchiveError> {
        let self_archive = caller == Some(target);
        Self::check_agent_archive_eligibility(self.pool(), target, self_archive).await?;
        if self_archive {
            Box::pin(record_archive_request(&self.event_bus, target))
                .await
                .map_err(|e| AgentArchiveError::Internal(e.to_string()))?;
            return Ok(AgentArchiveAck::Requested { thread_id: target });
        }
        let engine = self.clone_arc();
        Box::pin(archive_family(
            &engine,
            target,
            actor,
            PinnedMembers::LeaveOpen,
        ))
        .await
        .map(AgentArchiveAck::Archived)
        .map_err(AgentArchiveError::Refused)
    }
}

#[cfg(test)]
#[path = "agent_archive_tests.rs"]
mod tests;
