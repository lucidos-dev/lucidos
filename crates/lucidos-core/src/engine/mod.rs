pub mod apply_claim;
pub mod approved_plan;
pub mod boot_types;
pub mod branch_recovery_queries;
pub mod card_queue_prompt;
pub mod consumption_claim;
pub mod event_bus;
pub mod gateway_control;
pub mod git_ops;
pub mod home_thread;
pub mod in_place_merge;
pub mod integrated;
pub mod pending_apply_actors;
pub mod pending_handoff;
pub mod permission;
pub mod proxy_auth_layer;
pub mod proxy_token_cache;
pub mod review_snapshot;
pub mod review_verdict;
pub mod session_scope;
pub mod spoken_tags;
pub mod standing_instruction;
pub mod thread_events;
pub mod thread_family;
pub mod thread_lifecycle;
pub mod worktree_artifacts;
pub mod worktree_files;
pub mod worktree_provision;
pub mod worktree_removal;

pub use lucidos_events::engine::{
    chat_image, continuation_reason, handoff_sql, provider_events, provider_rejection,
    question_park_sql, question_parsing, switch_recovery_sql, thread_state, tool_arguments,
    trigger_context, widget_embed,
};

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
