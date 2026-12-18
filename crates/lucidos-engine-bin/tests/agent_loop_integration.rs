//! Cross-crate integration tests for `lucidos-agent-loop` (Wave D Unit 5).
//!
//! Hosts tests moved out of `lucidos-api` that assert contracts across
//! `lucidos-agent-loop` and its peer crates.

#[allow(dead_code)]
#[path = "../src/wiring/agent_host.rs"]
mod agent_host_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_loop.rs"]
mod agent_loop_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_session.rs"]
mod agent_session_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/chat.rs"]
mod chat_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/guard.rs"]
mod guard_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/tools.rs"]
mod tools_wiring;

pub use lucidos_api::api;
pub use lucidos_engine::{
    boot_report, core, diagnostic_log, gateway_devices, gateway_users, internal_faults, llm,
    memory, paths, runtime, scheduler, triggers,
};

pub async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

pub mod test_support {
    pub use lucidos_engine::test_support::*;

    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::setup_test_db().await
    }

    pub async fn boot_mock_engine(
        db: &str,
    ) -> (
        std::sync::Arc<lucidos_engine::engine::LucidosEngine>,
        tempfile::TempDir,
    ) {
        let (engine, workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
            db,
            std::sync::Arc::new(crate::agent_host_wiring::EngineAgentHost),
        )
        .await;
        let _event_wait = lucidos_event_wait::EventWaitServiceImpl::register(&engine).await;
        lucidos_engine_boot::register(&engine);
        crate::guard_wiring::register(&engine);
        crate::tools_wiring::register(&engine);
        crate::chat_wiring::register(&engine);
        crate::agent_session_wiring::register(&engine);
        crate::agent_loop_wiring::register(&engine);
        (engine, workspace)
    }
}

#[allow(dead_code, unused_imports)]
pub mod engine {
    pub use lucidos_engine::engine::*;
    pub use lucidos_guard::engine::agent_permission;

    pub mod agent_recovery {
        pub use crate::agent_host_wiring::EngineAgentHost;
        pub use lucidos_agent_loop::engine::agent_recovery::*;
        pub use lucidos_agent_loop::test_support::*;
        pub use lucidos_engine::engine::branch_recovery_queries::{
            restored_recovery_branches, BRANCH_CLASSIFICATION_SQL,
        };
        pub use lucidos_engine::engine::coding_turn_end::{
            last_turn_end, last_turn_ended_cleanly, TurnEnd,
        };
        pub use lucidos_engine::engine::thread_events::SessionStart;

        mod continuation_tests {
            include!("agent_loop_integration/agent_recovery_continuation.rs");
        }

        mod recovery_tests {
            include!("agent_loop_integration/agent_recovery_recovery.rs");
        }

        mod startup_tests {
            include!("agent_loop_integration/agent_recovery_startup.rs");
        }

        mod switch_candidates_tests {
            include!("agent_loop_integration/switch_candidates.rs");
        }
    }

    pub mod agentic_loop {
        pub use lucidos_agent_loop::engine::agentic_loop::*;
        pub use lucidos_agent_loop::test_support::*;
        pub use lucidos_engine::engine::ports::agent_loop::{
            cancel_cause_for_turn, emit_prompt_injected_event, ensure_terminator_emitted,
            filter_removed_queued_prompts, meta_with_cancel_actor, split_tool_result,
            ToolResultSplit,
        };

        pub mod helpers {
            use uuid::Uuid;

            use super::ToolResultSplit;
            use crate::engine::thread_events::EventMeta;
            use crate::engine::LucidosEngine;

            #[allow(async_fn_in_trait)]
            pub trait HelpersExt {
                async fn emit_tool_result(
                    &self,
                    thread_id: Uuid,
                    meta: &EventMeta,
                    name: &str,
                    split: &mut ToolResultSplit,
                    success: bool,
                    tool_called_event_id: Option<Uuid>,
                );
            }

            impl HelpersExt for LucidosEngine {
                async fn emit_tool_result(
                    &self,
                    thread_id: Uuid,
                    meta: &EventMeta,
                    name: &str,
                    split: &mut ToolResultSplit,
                    success: bool,
                    tool_called_event_id: Option<Uuid>,
                ) {
                    lucidos_agent_loop::test_support::emit_tool_result_for_test(
                        self,
                        thread_id,
                        meta,
                        name,
                        split,
                        success,
                        tool_called_event_id,
                    )
                    .await;
                }
            }
        }

        mod tests {
            include!("agent_loop_integration/agentic_loop_tests.rs");
        }
    }

    pub mod agent_session {
        pub mod spawn_dispatcher {
            pub use lucidos_engine::engine::event_bus::SpawnRequest;
            pub use lucidos_engine::engine::ports::agent_session::*;
        }

        pub mod stranded_follow_ups {
            pub use lucidos_engine::engine::ports::agent_session::stranded_follow_ups;
        }

        pub mod spawn_claim {
            use uuid::Uuid;

            use crate::engine::agent_host::SettleTerminal;
            use crate::engine::thread_events::MessageOrigin;
            use crate::engine::LucidosEngine;

            #[allow(async_fn_in_trait)]
            pub trait SpawnClaimExt {
                async fn settle_unclaimed_running_thread(
                    &self,
                    thread_id: Uuid,
                    actor: Option<MessageOrigin>,
                    terminal: SettleTerminal,
                ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>;
            }

            impl SpawnClaimExt for LucidosEngine {
                async fn settle_unclaimed_running_thread(
                    &self,
                    thread_id: Uuid,
                    actor: Option<MessageOrigin>,
                    terminal: SettleTerminal,
                ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
                    lucidos_engine::engine::ports::agent_session::settle_unclaimed_running_thread(
                        self, thread_id, actor, terminal,
                    )
                    .await
                }
            }
        }
    }

    pub mod chat {
        pub mod process {
            pub use lucidos_engine::engine::context_curation::working_understanding;
        }
        pub mod recovery {
            pub use lucidos_chat::test_support::switch_resume_candidates_sql;
        }
    }

    pub mod coding_agent {
        pub use lucidos_agent_loop::engine::coding_agent::*;

        pub mod control {
            use uuid::Uuid;

            use crate::engine::agent_host::SettleTerminal;
            use crate::engine::thread_events::MessageOrigin;
            use crate::engine::LucidosEngine;

            #[allow(async_fn_in_trait)]
            pub trait ControlExt {
                async fn interrupt_agent(
                    &self,
                    thread_id: Option<Uuid>,
                    actor: Option<MessageOrigin>,
                    terminal: SettleTerminal,
                ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>;
            }

            impl ControlExt for LucidosEngine {
                async fn interrupt_agent(
                    &self,
                    thread_id: Option<Uuid>,
                    actor: Option<MessageOrigin>,
                    terminal: SettleTerminal,
                ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
                    lucidos_agent_loop::engine::coding_agent::interrupt_agent(
                        self, thread_id, actor, terminal,
                    )
                    .await
                }
            }
        }
    }

    pub mod event_bus_tests {
        use lucidos_engine::engine::event_bus::*;
        use lucidos_engine::engine::event_bus_test_support::*;
        use lucidos_engine::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};
        use sqlx::PgPool;
        use uuid::Uuid;

        use crate::test_support::{setup_test_db, start_cc_session, teardown_test_db};

        async fn assert_children_counters(
            pool: &PgPool,
            parent_id: Uuid,
            expected_active: i32,
            expected_total: i32,
            msg: &str,
        ) {
            let (active, total): (i32, i32) = sqlx::query_as(
                "SELECT active_children_count, total_children_count FROM thread_summaries WHERE thread_id = $1",
            )
            .bind(parent_id)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(active, expected_active, "{} — active_children_count", msg);
            assert_eq!(total, expected_total, "{} — total_children_count", msg);
        }

        mod change_apply_archive {
            include!("agent_loop_integration/change_apply_archive.rs");
        }
    }

    pub mod successor {
        pub use lucidos_engine::engine::handoff_state::*;
    }

    pub mod shutdown_suite {
        pub use lucidos_engine::engine::engine_impl::{
            emit_teardown_abort_unless_question_parked, TeardownBoundary,
        };

        mod shutdown_tests {
            include!("agent_loop_integration/shutdown_tests.rs");
        }
    }

    pub mod thread_liveness_suite {
        pub use lucidos_engine::engine::thread_events::SessionStart;
        pub use lucidos_engine::engine::thread_liveness::*;
        use sqlx::PgPool;
        use uuid::Uuid;

        mod thread_liveness_tests {
            include!("agent_loop_integration/thread_liveness_tests.rs");
        }
    }
}

#[path = "agent_loop_integration/draft_submission_permission_tests.rs"]
mod draft_submission_permission_tests;
