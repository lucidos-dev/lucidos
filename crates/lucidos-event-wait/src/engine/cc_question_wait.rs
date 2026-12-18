//! INVARIANT: Rendezvous between a blocked agent waiting for the user's answer and
//! the answer-submission API (POST /api/v1/threads/{thread_id}/answer-question).
//! One broadcast channel per pending (thread_id, tool_use_id). The waiter
//! subscribes and the answer handler sends. Waiters include coding-agent hook and MCP
//! question tools (waiting on POST /api/v1/internal/ask-user-question) and the
//! chat agent's in-process `ask_user_question` tool (waiting inside the
//! agentic loop).
//!
//! In-memory only. On engine restart, both kinds of waiters die — CC
//! hooks with their subprocesses; chat tools with their LLM call. Neither
//! waiter comes back, so **a question answered after its waiter died is
//! delivered out of band, not by re-running the tool**: CC does NOT re-emit
//! the `AskUserQuestion` tool_use on `--resume` (its transcript already closed
//! that call at teardown), so the answer rides the `answered_after_idle`
//! resume message instead (`agent_question::answered_question_recap`). A chat
//! thread parked on a question is PRESERVED across a restart (not aborted):
//! the card stays answerable, and answering with no live waiter (`notify`
//! returns `false`) re-enters the agentic loop via `resume_chat_after_answer`,
//! which reconstructs the `ToolResult` from the persisted answer. Both lanes
//! hand the answer back themselves; neither relies on the agent asking again.
//!
//! The endpoint's crash-recovery lookup (a previously-persisted
//! `UserQuestionAnswered` read back in `walk_question_batch`) still covers the
//! narrower case where the waiter died but the SUBPROCESS did not, so the hook
//! genuinely re-registers: a transient hook error, or an answer that landed in
//! the gap between the two.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

pub use crate::engine::ports::event_wait::AnswerPayload;

type ThreadWaiters = HashMap<Uuid, HashMap<String, broadcast::Sender<AnswerPayload>>>;

#[derive(Clone, Default)]
pub struct QuestionWaitRegistry {
    inner: Arc<RwLock<ThreadWaiters>>,
}

impl QuestionWaitRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
    ) -> broadcast::Receiver<AnswerPayload> {
        self.inner
            .write()
            .await
            .entry(thread_id)
            .or_default()
            .entry(tool_use_id.to_string())
            .or_insert_with(|| broadcast::channel(1).0)
            .subscribe()
    }

    /// INVARIANT: Wake only the waiters on this thread and tool call. Returns whether a live in-process
    /// waiter actually received the payload. `false` means no live loop is
    /// blocked on this id — either nothing is registered (the answer arrived
    /// before the hook re-subscribed after a crash) or the registered channel
    /// has no receivers left. The chat answer path keys on this: a `false`
    /// return after an engine restart (the in-process loop died with the
    /// process, so the map is empty) is what tells it to re-enter the agentic
    /// loop instead of relying on an in-memory wake that no longer lands. The
    /// coding-agent path ignores the return (it decides resume via
    /// `agent_sessions` / the DB crash-recovery lookup instead).
    pub async fn notify(&self, thread_id: Uuid, tool_use_id: &str, payload: AnswerPayload) -> bool {
        let map = self.inner.read().await;
        match map
            .get(&thread_id)
            .and_then(|entries| entries.get(tool_use_id))
        {
            Some(sender) => sender.send(payload).is_ok(),
            None => false,
        }
    }

    pub async fn has_waiter(&self, thread_id: Uuid, tool_use_id: &str) -> bool {
        self.inner
            .read()
            .await
            .get(&thread_id)
            .and_then(|entries| entries.get(tool_use_id))
            .is_some_and(|sender| sender.receiver_count() > 0)
    }

    pub async fn forget(&self, thread_id: Uuid, tool_use_id: &str) {
        self.remove_entry(thread_id, tool_use_id, |_| true).await;
    }

    pub async fn forget_if_unsubscribed(&self, thread_id: Uuid, tool_use_id: &str) {
        self.remove_entry(thread_id, tool_use_id, |sender| {
            sender.receiver_count() == 0
        })
        .await;
    }

    async fn remove_entry(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
        remove: impl FnOnce(&broadcast::Sender<AnswerPayload>) -> bool,
    ) {
        let mut threads = self.inner.write().await;
        if let Some(entries) = threads.get_mut(&thread_id) {
            if entries.get(tool_use_id).is_some_and(remove) {
                entries.remove(tool_use_id);
            }
            if entries.is_empty() {
                threads.remove(&thread_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{timeout, Duration};

    #[tokio::test]
    async fn the_same_tool_use_id_on_two_threads_has_two_waiters() {
        let registry = QuestionWaitRegistry::new();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let id = "same-tool-use#q0";
        let mut one = registry.register(first, id).await;
        let mut two = registry.register(second, id).await;
        let payload = AnswerPayload {
            answers: serde_json::json!("First thread only"),
        };
        assert!(registry.notify(first, id, payload).await);
        registry.forget(first, id).await;
        assert_eq!(one.try_recv().unwrap().answers, "First thread only");
        assert_eq!(
            two.try_recv().unwrap_err(),
            broadcast::error::TryRecvError::Empty
        );
    }

    #[tokio::test]
    async fn register_and_wake_round_trip() {
        let thread = Uuid::new_v4();
        let registry = QuestionWaitRegistry::new();
        let mut waiter = registry.register(thread, "toolu_test_1").await;

        let r2 = registry.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            r2.notify(
                thread,
                "toolu_test_1",
                AnswerPayload {
                    answers: serde_json::json!({"q?": "Red"}),
                },
            )
            .await;
        });

        let got = timeout(Duration::from_secs(1), waiter.recv())
            .await
            .expect("did not time out")
            .expect("received");

        assert_eq!(got.answers, serde_json::json!({"q?": "Red"}));
    }

    #[tokio::test]
    async fn has_waiter_is_true_only_while_a_receiver_is_live() {
        let thread = Uuid::new_v4();
        let registry = QuestionWaitRegistry::new();
        assert!(!registry.has_waiter(thread, "toolu_test_2").await);

        let waiter = registry.register(thread, "toolu_test_2").await;
        assert!(registry.has_waiter(thread, "toolu_test_2").await);

        drop(waiter);
        assert!(
            !registry.has_waiter(thread, "toolu_test_2").await,
            "a channel whose hook died wakes nobody"
        );
    }

    #[tokio::test]
    async fn notify_unknown_id_is_noop() {
        let thread = Uuid::new_v4();
        let registry = QuestionWaitRegistry::new();
        registry
            .notify(
                thread,
                "never-registered",
                AnswerPayload {
                    answers: serde_json::json!({}),
                },
            )
            .await;
    }

    #[tokio::test]
    async fn notify_reports_live_waiter_presence() {
        let thread = Uuid::new_v4();
        let registry = QuestionWaitRegistry::new();
        let payload = || AnswerPayload {
            answers: serde_json::json!({"q?": "A"}),
        };

        assert!(
            !registry.notify(thread, "toolu_gone", payload()).await,
            "no registered waiter must report no live loop"
        );

        let waiter = registry.register(thread, "toolu_live").await;
        assert!(
            registry.notify(thread, "toolu_live", payload()).await,
            "a live in-process waiter must be reported"
        );

        drop(waiter);
        assert!(
            !registry.notify(thread, "toolu_live", payload()).await,
            "a registered id whose receiver is gone must report no live loop"
        );
    }

    #[tokio::test]
    async fn forget_drops_the_channel() {
        let thread = Uuid::new_v4();
        let registry = QuestionWaitRegistry::new();
        let mut waiter = registry.register(thread, "toolu_x").await;
        registry.forget(thread, "toolu_x").await;
        assert_eq!(
            waiter.try_recv().unwrap_err(),
            broadcast::error::TryRecvError::Closed
        );
    }
}
