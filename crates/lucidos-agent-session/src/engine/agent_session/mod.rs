pub mod apply_now;
pub mod background_task;
pub(crate) mod child_reports;
pub mod coding_agent_kind;
mod commit_message;
pub mod confinement_run;
mod continuity;
pub mod external_edits;
pub mod external_watchdog;
mod input_ledger;
mod io_helpers;
pub mod lifecycle;
#[cfg(test)]
mod node_modules_setup;
pub mod prompts;
mod reconstruct;
pub mod resume;
pub mod run_session;
pub mod runtime_helpers;
pub mod side_question;
mod spawn;
pub mod spawn_claim;
pub mod spawn_dispatcher;
pub mod spawn_gate;
mod start_failure;
pub mod stranded_follow_ups;
mod text_buffer;
mod tool_output;
mod turn_gap;
pub mod withdraw;

pub(crate) use coding_agent_kind::err_no_lucidos_source;
pub(crate) use resume::lookup_pinned_cc_config_dir;

pub(crate) fn agent_loop_port(
    engine: &crate::engine::LucidosEngine,
) -> &std::sync::Arc<dyn crate::engine::ports::agent_loop::AgentLoopPort> {
    engine.agent_loop_port().expect(
        "AgentLoopPort is not registered on LucidosEngine; call agent_loop_wiring::register(&engine)",
    )
}

pub(crate) fn chat_port(
    engine: &crate::engine::LucidosEngine,
) -> &std::sync::Arc<dyn crate::engine::ports::chat::ChatPort> {
    engine
        .chat_port()
        .expect("ChatPort is not registered on LucidosEngine; call chat_wiring::register(&engine)")
}

#[cfg(test)]
#[path = "cancel_lifecycle_tests.rs"]
mod cancel_lifecycle_tests;
