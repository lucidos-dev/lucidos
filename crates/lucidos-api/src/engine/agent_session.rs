//! Thin facade over `AgentSessionPort` for `lucidos-api` handlers.

use std::sync::Arc;

use crate::engine::ports::agent_session::AgentSessionPort;
use crate::engine::LucidosEngine;

pub(crate) fn agent_session(engine: &LucidosEngine) -> &Arc<dyn AgentSessionPort> {
    engine.agent_session_port().expect(
        "AgentSessionPort is not registered on LucidosEngine; call agent_session_wiring::register(&engine)",
    )
}

pub(crate) mod apply_now {
    use std::sync::Arc;
    use uuid::Uuid;

    use super::agent_session;
    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::LucidosEngine;

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    #[easy_ext::ext(ApplyNowExt)]
    pub(crate) impl LucidosEngine {
        async fn apply_now(
            self: &Arc<Self>,
            thread_id: Uuid,
            actor: Option<MessageOrigin>,
        ) -> Result<Option<i64>, BoxError> {
            agent_session(self).apply_now(self, thread_id, actor).await
        }
    }
}

pub(crate) mod resume {
    pub(crate) use crate::engine::ports::agent_session::{
        lookup_latest_session_repo_and_branch, lookup_latest_worktree_head_sha, IdleAnchor,
    };
}

pub(crate) mod side_question {
    use uuid::Uuid;

    use super::agent_session;
    pub(crate) use crate::engine::session_copy::SideQuestionFailure;
    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::LucidosEngine;

    #[easy_ext::ext(AgentSessionSideQuestionExt)]
    pub(crate) impl LucidosEngine {
        async fn ask_side_question(
            &self,
            thread_id: Uuid,
            side_question_id: Uuid,
            question: &str,
            image_hashes: &[String],
            actor: MessageOrigin,
        ) -> Result<String, SideQuestionFailure> {
            agent_session(self)
                .ask_side_question(
                    self,
                    thread_id,
                    side_question_id,
                    question,
                    image_hashes,
                    actor,
                )
                .await
        }

        async fn dismiss_side_question(
            &self,
            thread_id: Uuid,
            side_question_id: Uuid,
            actor: MessageOrigin,
        ) -> Result<(), SideQuestionFailure> {
            agent_session(self)
                .dismiss_side_question(self, thread_id, side_question_id, actor)
                .await
        }
    }
}

pub(crate) mod spawn_gate {
    pub(crate) use crate::engine::ports::agent_session::spawn_verdict;
}
