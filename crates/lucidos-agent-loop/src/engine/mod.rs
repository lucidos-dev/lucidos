pub use lucidos_engine::engine::*;

pub mod agent_recovery;
pub mod agent_sign_in;
pub mod agentic_loop;
pub mod archive_request;
pub mod coding_agent;
pub mod draft_submission;
pub mod http;
pub(crate) mod port_adapters;
pub(crate) use port_adapters::question_card_gate;
pub mod terminal_folder;

pub(crate) mod successor {
    use uuid::Uuid;

    pub use crate::engine::handoff_state::*;

    pub(crate) async fn resume_failed_input(
        pool: &sqlx::PgPool,
        thread_id: Uuid,
        message: &str,
    ) -> String {
        let brief = handoff_brief(thread_id, BriefCause::ResumeFailed, true, None);
        let input =
            crate::engine::pending_handoff::successor_first_message(&brief, Some(message), message);
        crate::engine::ports::agent_session::prepend_reconstruction(pool, thread_id, &input).await
    }
}

#[cfg(test)]
pub mod context;

#[cfg(test)]
pub mod event_bus;

#[cfg(test)]
pub mod todo_consumer;
