use crate::engine::handoff_sql::unprompted_handoff_sql;
pub use crate::engine::handoff_state::*;
use crate::engine::pending_handoff::successor_first_message;
pub use crate::engine::pending_handoff::Implementer;
#[cfg(test)]
pub(crate) use crate::engine::ports::chat::provider_blocked_input;
use uuid::Uuid;

pub(crate) async fn resume_failed_input(
    engine: &super::LucidosEngine,
    thread_id: Uuid,
    message: &str,
) -> String {
    let brief = handoff_brief(thread_id, BriefCause::ResumeFailed, true, None);
    let input = successor_first_message(&brief, Some(message), message);
    crate::engine::ports::agent_session::prepend_reconstruction(engine.pool(), thread_id, &input)
        .await
}

static STARTING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<Uuid, bool>>> =
    std::sync::LazyLock::new(Default::default);

struct StartingGuard {
    thread_id: Uuid,
    engine: std::sync::Arc<super::LucidosEngine>,
}

impl StartingGuard {
    fn take(engine: &std::sync::Arc<super::LucidosEngine>, thread_id: Uuid) -> Option<Self> {
        let mut starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(again) = starting.get_mut(&thread_id) {
            *again = true;
            return None;
        }
        starting.insert(thread_id, false);
        Some(Self {
            thread_id,
            engine: engine.clone(),
        })
    }
}

impl Drop for StartingGuard {
    fn drop(&mut self) {
        let again = STARTING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.thread_id)
            .unwrap_or(false);
        if again {
            self.engine.start_successor_session(self.thread_id);
        }
    }
}

#[easy_ext::ext(SuccessorExt)]
pub(crate) impl super::LucidosEngine {
    fn start_successor_session(self: &std::sync::Arc<Self>, thread_id: Uuid) {
        let Some(guard) = StartingGuard::take(self, thread_id) else {
            return;
        };
        let engine = self.clone();
        tokio::spawn(async move {
            wait_until_thread_released(&engine.agent_sessions, thread_id).await;
            if engine.is_shutting_down() {
                crate::log_legacy!(
                    "[Successor] Engine shutting down; thread {} starts its successor session on the next boot",
                    thread_id
                );
                return;
            }
            let handoff = match successor_to_start(engine.pool(), thread_id).await {
                Ok(Some(handoff)) => handoff,
                Ok(None) => return,
                Err(e) => {
                    crate::log_legacy!("[Successor] pending handoff of {}: {}", thread_id, e);
                    return;
                }
            };
            crate::log_legacy!(
                "[Successor] Thread {} starts its successor session on {:?}",
                thread_id,
                handoff.coding_agent
            );
            let implementer = handoff.implementer();
            let (prompt, origin) = match handoff.request {
                Some(request) => (request.message, request.by),
                None => (
                    handoff.message,
                    super::thread_events::MessageOrigin::engine(
                        super::thread_events::EngineReason::SuccessorSession,
                    ),
                ),
            };
            // INVARIANT: The guard lives as long as the turn's task.
            if let Some(port) = engine.agent_session_port() {
                port.spawn_engine_coding_turn_as(
                    &engine,
                    thread_id,
                    prompt,
                    None,
                    origin,
                    implementer,
                    Box::new(move |_| drop(guard)),
                );
            }
        });
    }
}

async fn wait_until_thread_released(
    agent_sessions: &tokio::sync::Mutex<
        std::collections::HashMap<Uuid, super::types::AgentSession>,
    >,
    thread_id: Uuid,
) {
    loop {
        let holder = {
            let sessions = agent_sessions.lock().await;
            sessions
                .get(&thread_id)
                .filter(|s| crate::engine::session_claim::holds_thread(s))
                .map(|s| s.msg_tx.clone())
        };
        match holder {
            Some(holder) => holder.closed().await,
            None => return,
        }
    }
}

pub async fn start_pending_successor_sessions(engine: std::sync::Arc<super::LucidosEngine>) {
    let threads: Vec<Uuid> = match sqlx::query_scalar(&format!(
        "SELECT ts.thread_id FROM thread_summaries ts \
         WHERE ts.is_coding_agent AND {}",
        unprompted_handoff_sql("ts.thread_id")
    ))
    .fetch_all(engine.pool())
    .await
    {
        Ok(threads) => threads,
        Err(e) => {
            crate::log_legacy!("[Successor] Could not list unprompted handoffs: {}", e);
            return;
        }
    };
    for thread_id in threads {
        engine.start_successor_session(thread_id);
    }
}

#[cfg(test)]
#[path = "successor_tests.rs"]
mod tests;

#[cfg(test)]
mod explicit_pick_tests {
    use super::*;
    use crate::runtime::CodingAgent;
    #[test]
    fn backend_only_is_an_explicit_pick() {
        assert!(!ImplementerRequest::default().is_explicit());
        assert!(ImplementerRequest {
            coding_agent: Some(CodingAgent::Codex),
            ..Default::default()
        }
        .is_explicit());
    }
}
