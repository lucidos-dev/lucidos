pub mod aux_purpose;
pub mod branch_recovery_queries;
pub mod card_queue_prompt;
pub mod chat_image;
pub mod consumption_claim;
pub mod continuation_reason;
pub mod event_bus;
pub mod form_requests;
pub mod git_ops;
pub mod handoff_sql;
pub mod home_thread;
pub mod in_place_merge;
pub mod model_call;
pub mod pending_handoff;
pub mod permission;
pub mod provider_events;
pub mod provider_rejection;
pub mod proxy_auth_layer;
pub mod proxy_token_cache;
pub mod question_park_sql;
pub mod question_parsing;
pub mod session_scope;
pub mod standing_instruction;
pub mod switch_recovery_sql;
pub mod thread_events;
pub mod thread_family;
pub mod thread_lifecycle;
pub mod thread_state;
pub mod tool_arguments;
pub mod trigger_context;
pub mod widget_embed;
pub mod worktree_artifacts;
pub mod worktree_provision;
pub mod worktree_removal;

pub use model_call::AuxCapture;

#[doc(hidden)]
pub mod event_bus_test_support;

#[macro_export]
macro_rules! turn_terminal_events {
    () => {
        "'ResponseGenerated','ResponseCanceled','ResponseAborted','ResponseFailed',\
         'CodingAgentIdled','SessionEnded'"
    };
}

#[macro_export]
macro_rules! turn_activity_events {
    () => {
        "'TextStreamed','Thinking','ThoughtStreamed','ToolCalled','ToolResult',\
         'CodingAgentTextStreamed','CodingAgentToolCalled','CodingAgentToolResult'"
    };
}

pub use crate::{turn_activity_events, turn_terminal_events};
