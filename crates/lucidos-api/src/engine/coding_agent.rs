//! Thin facade over `AgentLoopPort` and `AgentHost` while Wave D completes Round 3.

pub use crate::engine::agent_host::SettleTerminal;
pub use crate::engine::ports::agent_loop::{
    RungPick, RungPickOutcome, QUESTION_OPEN_MESSAGE, QUESTION_UNKNOWN_MESSAGE,
};
pub use crate::engine::session_claim_refusal::claim_refusal_reason;
pub use crate::engine::types::StopReason;

pub(crate) const SESSION_ALREADY_WAITING: &str = "Session is already waiting";

pub(crate) mod control {
    use std::path::Path;
    use std::sync::Arc;
    use uuid::Uuid;

    use crate::engine::agent_host::SettleTerminal;
    use crate::engine::ports::agent_loop::{RungPick, RungPickOutcome};
    use crate::engine::question_flushes::QuestionFlushes;
    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::types::{CcCommandsResult, StopReason};
    use crate::engine::LucidosEngine;
    use crate::runtime::AgentId;

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    #[easy_ext::ext(ControlExt)]
    pub(crate) impl LucidosEngine {
        async fn stop_agent(
            self: &Arc<Self>,
            reason: StopReason,
            thread_id: Option<Uuid>,
            actor: Option<MessageOrigin>,
        ) -> Result<(), BoxError> {
            self.agent_host()
                .stop_agent(self, reason, thread_id, actor)
                .await
        }

        async fn interrupt_agent(
            &self,
            thread_id: Option<Uuid>,
            actor: Option<MessageOrigin>,
            terminal: SettleTerminal,
        ) -> Result<bool, BoxError> {
            self.agent_host()
                .interrupt_agent(self, thread_id, actor, terminal)
                .await
        }

        async fn record_rung_pick(
            &self,
            thread_id: Uuid,
            pick: RungPick,
            actor: Option<MessageOrigin>,
        ) -> Result<RungPickOutcome, BoxError> {
            self.agent_loop_port()
                .expect("AgentLoopPort not registered on LucidosEngine")
                .record_rung_pick(self, thread_id, pick, actor)
                .await
        }

        async fn cc_categorized_commands(
            &self,
            thread_id: Uuid,
            agent_id: &AgentId,
        ) -> CcCommandsResult {
            self.agent_loop_port()
                .expect("AgentLoopPort not registered on LucidosEngine")
                .cc_categorized_commands(self, thread_id, agent_id)
                .await
        }

        async fn cc_commands_for_repo(
            &self,
            repo_path: &Path,
            agent_id: &AgentId,
        ) -> CcCommandsResult {
            self.agent_loop_port()
                .expect("AgentLoopPort not registered on LucidosEngine")
                .cc_commands_for_repo(self, repo_path, agent_id)
                .await
        }

        async fn question_flushes(&self, thread_id: Uuid) -> Option<Arc<QuestionFlushes>> {
            self.agent_loop_port()
                .expect("AgentLoopPort not registered on LucidosEngine")
                .question_flushes(self, thread_id)
                .await
        }
    }
}

pub(crate) mod spawn {
    use std::sync::Arc;
    use uuid::Uuid;

    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::LucidosEngine;

    #[easy_ext::ext(CodingAgentSpawnExt)]
    pub(crate) impl LucidosEngine {
        async fn discard_cc_changes(
            self: &Arc<Self>,
            thread_id: Uuid,
            actor: Option<MessageOrigin>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            self.agent_loop_port()
                .expect("AgentLoopPort not registered on LucidosEngine")
                .discard_cc_changes(self, thread_id, actor)
                .await
        }
    }
}
