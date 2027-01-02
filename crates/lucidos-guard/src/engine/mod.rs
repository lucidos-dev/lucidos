pub use lucidos_core::engine::card_queue_prompt as card_queue;
pub use lucidos_core::engine::event_bus;
pub use lucidos_core::engine::git_ops;
pub use lucidos_core::engine::home_thread;
pub use lucidos_core::engine::question_park_sql;
pub use lucidos_core::engine::question_parsing;
pub use lucidos_core::engine::thread_events;
pub use lucidos_core::engine::thread_events::ContextPurpose;
pub use lucidos_core::engine::tool_arguments;
pub use lucidos_core::ports::scheduler::trigger_writes;
pub use lucidos_llm::engine::{aux_purpose, model_call, AuxCapture};
pub use lucidos_llm::llm::api_usage::ApiUsage;

pub mod context {
    pub use lucidos_llm::llm::context_tokens::{
        agent_context_char_budget, agent_context_char_budget_for, estimate_tokens_from_chars,
        tool_definitions_chars,
    };
}

pub mod agent_permission;
pub(crate) mod blocking_guard;
pub mod coding_command_grants;
pub mod command_guard;
pub mod command_guard_corpus;
pub mod command_judge;
pub mod command_judge_questions;
pub mod command_permission;
pub mod command_recheck;
pub mod covered_gates;
pub mod judge_recheck;
pub mod mcp_permission;
pub mod permission;
pub mod trusted_repo_scripts;
pub(crate) mod unposted_card;

pub use command_guard::SideEffectCategory;
pub use command_judge::{classify_for_eval as classify_command_for_eval, EvalVerdict};

#[cfg(test)]
mod event_bus_command_permission_tests;
#[cfg(test)]
mod script_trust_recheck_tests;
#[cfg(test)]
mod shell_label_tests;
