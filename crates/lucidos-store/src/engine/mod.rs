pub mod consumption_claim;
mod tool_summary;
pub use lucidos_events::engine::{
    chat_image, continuation_reason, event_bus, handoff_sql, provider_events, provider_rejection,
    question_park_sql, question_parsing, session_scope, standing_instruction, switch_recovery_sql,
    thread_family, thread_lifecycle, thread_state, tool_arguments, trigger_context, widget_embed,
};

pub mod thread_events {
    pub use crate::engine::tool_summary::sanitize_tool_summary;
    pub use lucidos_events::engine::thread_events::*;
}

/// An [`event_bus::EventEmitter`] backed by a PostgreSQL pool.
pub trait PooledEventEmitter: event_bus::EventEmitter {
    fn pool(&self) -> &sqlx::PgPool;
}

pub type MutationFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'a>>;

pub type SystemMutation =
    Box<dyn for<'a> FnOnce(&'a mut sqlx::PgConnection) -> MutationFuture<'a> + Send>;

#[async_trait::async_trait]
pub trait SystemMutationEmitter: PooledEventEmitter {
    async fn emit_system_with_boxed_mutation(
        &self,
        event: event_bus::SystemEvent,
        mutation: SystemMutation,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}
