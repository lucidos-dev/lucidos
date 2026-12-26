pub mod cache_ttl;
pub mod chat_image;
pub mod continuation_reason;
pub mod event_bus;
pub mod file_text;
pub mod handoff_sql;
pub mod provider_events;
pub mod provider_rejection;
pub mod question_park_sql;
pub mod question_parsing;
pub mod review_verdict;
pub mod session_scope;
pub mod standing_instruction;
pub mod switch_recovery_sql;
pub mod thread_events;
pub mod thread_family;
pub mod thread_lifecycle;
pub mod thread_state;
pub mod title_match;
pub mod tool_arguments;
pub mod trigger_context;
pub mod widget_embed;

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
