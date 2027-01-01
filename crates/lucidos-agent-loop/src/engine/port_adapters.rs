//! Thin internal adapters onto tier-4 ports (`ChatPort`, `ToolRegistryPort`).

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use crate::core::ArtifactManager;
use crate::engine::event_bus::EventBus;
use crate::engine::pending_answers::PendingCaptures;
use crate::engine::ports::chat::{ChatPort, QuestionCardRefusal, TurnFinish};
use crate::engine::ports::tools::{ToolExecutionOutcome, ToolRegistryPort};
use crate::engine::LucidosEngine;

pub(crate) fn chat_port(engine: &LucidosEngine) -> &Arc<dyn ChatPort> {
    engine.chat_port().expect(
        "ChatPort is not registered on LucidosEngine; call lucidos_chat::service::ChatServiceImpl::register(&engine)",
    )
}

pub(crate) fn tool_registry(engine: &LucidosEngine) -> &Arc<dyn ToolRegistryPort> {
    engine.tool_registry_port().expect(
        "ToolRegistryPort is not registered on LucidosEngine; call lucidos_tools::service::ToolRegistryServiceImpl::register(&engine)",
    )
}

#[easy_ext::ext(LoopPortExt)]
pub(crate) impl LucidosEngine {
    fn clean_response(&self, content: &str) -> String {
        chat_port(self).clean_response(self, content)
    }

    fn describe_tool(&self, name: &str, args: &serde_json::Value) -> String {
        chat_port(self).describe_tool(self, name, args)
    }

    async fn decide_chat_agent_read(
        &self,
        thread_id: Uuid,
        origin_id: Uuid,
        args: &serde_json::Value,
    ) -> Result<(bool, &'static str), String> {
        chat_port(self)
            .decide_chat_agent_read(self, thread_id, origin_id, args)
            .await
    }

    async fn judge_prose_handoff(&self, thread_id: Uuid, reply: &str) -> bool {
        chat_port(self)
            .judge_prose_handoff(self, thread_id, reply)
            .await
    }

    async fn gate_chat_turn_end(
        &self,
        thread_id: Uuid,
        origin_id: Uuid,
        read_decided: bool,
        reply: &str,
        finish: TurnFinish,
    ) {
        chat_port(self)
            .gate_chat_turn_end(self, thread_id, origin_id, read_decided, reply, finish)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool(
        &self,
        name: &str,
        args: &serde_json::Value,
        extraction_ctx: &str,
        request_id: Uuid,
        device_id: Option<&str>,
        thread_id: Uuid,
    ) -> ToolExecutionOutcome {
        tool_registry(self)
            .execute_tool(
                self,
                name,
                args,
                extraction_ctx,
                request_id,
                device_id,
                thread_id,
            )
            .await
    }

    async fn resolve_tool_sandbox(
        &self,
        tool_name: &str,
        thread_id: Uuid,
    ) -> Result<Option<crate::runtime::agent_sandbox::Sandbox>, String> {
        tool_registry(self)
            .resolve_tool_sandbox(self, tool_name, thread_id)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool_in_sandbox(
        &self,
        name: &str,
        args: &serde_json::Value,
        extraction_ctx: &str,
        request_id: Uuid,
        device_id: Option<&str>,
        thread_id: Uuid,
        sandbox: Option<&crate::runtime::agent_sandbox::Sandbox>,
        bash_launch: Option<&crate::core::shell::BashToolEnvironment>,
    ) -> ToolExecutionOutcome {
        tool_registry(self)
            .execute_tool_in_sandbox(
                self,
                name,
                args,
                extraction_ctx,
                request_id,
                device_id,
                thread_id,
                sandbox,
                bash_launch,
            )
            .await
    }

    async fn last_used_device(&self, thread_id: Uuid, device_id: Option<&str>) -> Option<String> {
        tool_registry(self)
            .last_used_device(self, thread_id, device_id)
            .await
    }

    async fn wake_check_facts(&self, thread_id: Uuid) -> (Option<usize>, bool) {
        tool_registry(self).wake_check_facts(self, thread_id).await
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn app_ui_tool_impl(
    engine: &LucidosEngine,
    bus: &EventBus,
    pool: &PgPool,
    pending: &PendingCaptures,
    artifacts: &ArtifactManager,
    args: &serde_json::Value,
    thread_id: Uuid,
    refresh: bool,
    last_used: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    tool_registry(engine)
        .app_ui_tool_impl(
            bus, pool, pending, artifacts, args, thread_id, refresh, last_used, timeout,
        )
        .await
}

pub(crate) mod question_card_gate {
    use super::*;

    pub(crate) use crate::engine::ports::chat::ChatRound;

    pub(crate) async fn refuse_card(
        engine: &LucidosEngine,
        pool: &PgPool,
        thread_id: Uuid,
        tool_use_id: &str,
        card: crate::engine::permission::prepare::ResolvedCard<'_>,
        message: Option<&str>,
        round: Option<ChatRound<'_>>,
    ) -> Option<QuestionCardRefusal> {
        chat_port(engine)
            .refuse_card(pool, thread_id, tool_use_id, card, message, round)
            .await
    }
}
