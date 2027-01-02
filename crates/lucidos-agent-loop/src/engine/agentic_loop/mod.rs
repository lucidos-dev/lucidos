pub(crate) mod helpers;
mod mcp_content;
pub mod run;

pub(crate) use helpers::*;
#[cfg(any(test, feature = "test-support"))]
pub use helpers::{build_tool_result_blocks, ToolOutput, PARALLEL_SAFE_TOOLS};

#[path = "../agentic_loop_special_tool.rs"]
mod special_tool;

#[cfg(feature = "test-support")]
use crate::engine::agentic_loop::special_tool::SpecialToolDispatchExt;

#[cfg(feature = "test-support")]
pub use special_tool::sub_thread_route_overrides;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/flush.rs"]
mod flush_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/call_key.rs"]
mod call_key_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/serialize.rs"]
mod serialize_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/flush_text.rs"]
mod flush_text_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/sentinel.rs"]
mod sentinel_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/capture.rs"]
mod capture_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/injection_coalescing.rs"]
mod injection_coalescing_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/spoken_aside.rs"]
mod spoken_aside_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/question_reask.rs"]
mod question_reask_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/question_card.rs"]
mod question_card_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/todo_wake_nudge.rs"]
mod todo_wake_nudge_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/failure_breaker.rs"]
mod failure_breaker_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/image_pins.rs"]
mod image_pins_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/tool_result_split.rs"]
mod tool_result_split_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/turn_tools.rs"]
mod turn_tools_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/parallel_reads.rs"]
mod parallel_reads_unit_tests;

#[cfg(test)]
#[path = "../agentic_loop_unit_tests/turn_end_decisions.rs"]
mod turn_end_decisions_unit_tests;

#[cfg(feature = "test-support")]
pub async fn run_coding_agent_for_test(
    engine: &crate::engine::LucidosEngine,
    thread_id: uuid::Uuid,
    args: serde_json::Value,
) -> crate::engine::ports::tools::ToolExecutionOutcome {
    engine
        .handle_special_tool(
            crate::llm::tool_names::RUN_CODING_AGENT,
            &args,
            thread_id,
            None,
            None,
            None,
            "run-coding-agent-test",
            &crate::engine::thread_events::EventMeta::NONE,
            &crate::tokio_util::sync::CancellationToken::new(),
            &crate::core::ResolvedModelSelection::default(),
            &[],
        )
        .await
        .expect("run_coding_agent is handled by the special tool dispatcher")
}

#[cfg(feature = "test-support")]
pub async fn ask_prepared_batch_for_test(
    engine: &crate::engine::LucidosEngine,
    thread: uuid::Uuid,
    tool: &str,
    id: &str,
) -> String {
    let args = serde_json::json!({"questions": [{"question": id}]});
    let prepared = crate::engine::permission::prepare::prepared_ask(
        engine.pool(),
        thread,
        tool,
        &args["questions"],
    )
    .await
    .expect("prepared test card resolves");
    engine
        .handle_chat_ask_user_question(
            thread,
            tool,
            &args,
            &crate::engine::thread_events::EventMeta::NONE,
            prepared,
        )
        .await
        .result
        .into_parts()
        .1
}

#[cfg(feature = "test-support")]
pub async fn emit_tool_called_for_test(
    engine: &crate::engine::LucidosEngine,
    thread_id: uuid::Uuid,
    meta: &crate::engine::thread_events::EventMeta,
    tool_call: &crate::llm::provider::ToolCall,
    step: usize,
    max: usize,
    round_masks: &[String],
) -> Option<uuid::Uuid> {
    engine
        .emit_tool_called(thread_id, meta, tool_call, step, max, round_masks)
        .await
}
