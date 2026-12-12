#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_engine;

pub use lucidos_engine::*;
pub mod engine;
pub mod service;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    #[cfg(feature = "test-support")]
    pub use crate::engine::agent_recovery::recovery::{
        branch_awaits_recovery, branch_proposal_details, review_switch_resume_candidates,
        review_switch_resume_candidates_sql, settle_orphaned_live_threads,
        settle_stranded_trigger_runs, settle_unresumed_switch_threads, switch_was_user_initiated,
        unengaged_switch_resume_candidates, unengaged_switch_resume_candidates_sql,
        unresumed_switch_threads_sql, BranchProposalDetails,
    };
    #[cfg(feature = "test-support")]
    pub use crate::engine::agentic_loop::helpers::{
        append_injected_prompts_to_messages, emit_iteration_cap_response_generated,
        read_working_understanding, round_backstop_message, tool_call_cap_message,
    };
    #[cfg(feature = "test-support")]
    pub use crate::engine::agentic_loop::{
        ask_prepared_batch_for_test, build_tool_result_blocks, emit_tool_called_for_test,
        sub_thread_route_overrides, ToolOutput, PARALLEL_SAFE_TOOLS,
    };
    #[cfg(feature = "test-support")]
    pub async fn emit_tool_result_for_test(
        engine: &crate::engine::LucidosEngine,
        thread_id: uuid::Uuid,
        meta: &crate::engine::thread_events::EventMeta,
        name: &str,
        split: &mut crate::engine::ports::agent_loop::ToolResultSplit,
        success: bool,
        tool_called_event_id: Option<uuid::Uuid>,
    ) {
        use crate::engine::agentic_loop::helpers::HelpersExt;
        use crate::engine::thread_events::{
            tool_failure_summary, ToolFailureKind, ToolResultOutcome,
        };
        let resolution = if success {
            (ToolResultOutcome::Success, None, None)
        } else {
            (
                ToolResultOutcome::Error,
                Some(ToolFailureKind::Actionable),
                tool_failure_summary(split.event_text()),
            )
        };
        engine
            .emit_tool_result(
                thread_id,
                meta,
                name,
                split,
                resolution,
                tool_called_event_id.into(),
            )
            .await;
    }
    #[cfg(feature = "test-support")]
    pub use crate::engine::coding_agent::control::turn_open as coding_agent_turn_open;
    #[cfg(feature = "test-support")]
    pub use crate::engine::draft_submission::{
        refusal_report, submit_saved_draft_for_test, RefusalAudience,
    };
    #[cfg(feature = "test-support")]
    pub use reqwest;

    #[cfg(feature = "test-support")]
    pub async fn cc_categorized_commands_for_test(
        engine: &crate::engine::LucidosEngine,
        thread_id: uuid::Uuid,
        agent_id: &crate::runtime::AgentId,
    ) -> crate::engine::types::CcCommandsResult {
        use crate::engine::coding_agent::control::ControlExt;
        engine.cc_categorized_commands(thread_id, agent_id).await
    }

    #[cfg(test)]
    pub use lucidos_engine::test_support::*;

    #[cfg(test)]
    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_engine::test_support::setup_test_db().await
    }

    #[cfg(test)]
    pub async fn boot_mock_engine(
        db: &str,
    ) -> (
        std::sync::Arc<crate::engine::LucidosEngine>,
        tempfile::TempDir,
    ) {
        let (engine, workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
            db,
            std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
        )
        .await;
        crate::service::AgentLoopServiceImpl::register(&engine);
        (engine, workspace)
    }
}
