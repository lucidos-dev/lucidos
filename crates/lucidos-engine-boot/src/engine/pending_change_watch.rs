use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use tokio::sync::broadcast;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use uuid::Uuid;

use super::event_bus::{BusEvent, EmittedEvent};
use super::thread_events::ThreadEvent;
use super::LucidosEngine;
use lucidos_engine::engine::thread_lifecycle::ThreadStatus;

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub status: ThreadStatus,
    pub watching: bool,
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionMove {
    Asked(String),
    Ended,
    ResultOf(String),
    Untouched,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QuestionPark {
    Open { tool_use_id: String },
    Closed,
}

impl QuestionMove {
    /// INVARIANT: The same reading as the gate's unanswered-question predicate.
    #[doc(hidden)]
    pub fn of(event: &ThreadEvent) -> Self {
        if let ThreadEvent::UserQuestionAsked { tool_use_id, .. } = event {
            Self::Asked(tool_use_id.clone())
        } else if let ThreadEvent::CodingAgentToolResult { tool_use_id, .. } = event {
            Self::ResultOf(tool_use_id.clone())
        } else if lucidos_events::engine::question_park_sql::ends_question_park(event.event_type())
        {
            Self::Ended
        } else {
            Self::Untouched
        }
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateInputs {
    snapshot: Snapshot,
    question_open: Option<bool>,
}

#[doc(hidden)]
#[derive(Debug, Default)]
pub struct PendingChangeWatch {
    pub last: HashMap<Uuid, GateInputs>,
    /// INVARIANT: Each thread's question park, where known. An open one is kept for any
    /// thread, since a question can open before the proposal. A closed one is
    /// kept only while the thread holds a pending change.
    questions: HashMap<Uuid, QuestionPark>,
}

impl PendingChangeWatch {
    #[doc(hidden)]
    pub fn observe(&mut self, thread_id: Uuid, proposed: bool, snapshot: Snapshot) -> bool {
        if !proposed {
            self.last.remove(&thread_id);
            if self.questions.get(&thread_id) == Some(&QuestionPark::Closed) {
                self.questions.remove(&thread_id);
            }
            return false;
        }
        let inputs = GateInputs {
            snapshot,
            question_open: self
                .questions
                .get(&thread_id)
                .map(|park| matches!(park, QuestionPark::Open { .. })),
        };
        self.last.insert(thread_id, inputs) != Some(inputs)
    }

    #[doc(hidden)]
    pub fn note_question(&mut self, thread_id: Uuid, question: QuestionMove) {
        let park = match question {
            QuestionMove::Asked(tool_use_id) => QuestionPark::Open { tool_use_id },
            QuestionMove::Ended => QuestionPark::Closed,
            QuestionMove::ResultOf(result_id) => match self.questions.get(&thread_id) {
                Some(QuestionPark::Open { tool_use_id }) if *tool_use_id == result_id => {
                    QuestionPark::Closed
                }
                _ => return,
            },
            QuestionMove::Untouched => return,
        };
        self.questions.insert(thread_id, park);
    }

    #[doc(hidden)]
    pub fn forget_all(&mut self) {
        self.last.clear();
        self.questions.clear();
    }
}

/// INVARIANT: Spawn the consumer. Returns the `JoinHandle` so a caller can observe panics.
pub fn spawn(engine: Arc<LucidosEngine>) -> tokio::task::JoinHandle<()> {
    let rx = engine.event_bus.subscribe();
    tokio::spawn(watch(rx, move || {
        let engine = engine.clone();
        async move { engine.broadcast_changes_updated().await }
    }))
}

#[doc(hidden)]
pub async fn watch<F, Fut>(rx: broadcast::Receiver<EmittedEvent>, mut on_shift: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut state = PendingChangeWatch::default();
    let stream = BroadcastStream::new(rx);
    tokio::pin!(stream);
    while let Some(result) = stream.next().await {
        let emitted = match result {
            Ok(e) => e,
            // INVARIANT: A lag may have hidden a shift, so rebuild rather than guess. The
            // cache is stale too, and a thread back in its cached state would
            // read as unchanged.
            Err(BroadcastStreamRecvError::Lagged(n)) => {
                log_legacy!(
                    "[PendingChangeWatch] Broadcast lagged by {} events, rebuilding the changes frame",
                    n
                );
                state.forget_all();
                on_shift().await;
                continue;
            }
        };
        let BusEvent::Thread {
            thread_id, event, ..
        } = &emitted.typed
        else {
            continue;
        };
        if emitted.seq.is_some() {
            state.note_question(*thread_id, QuestionMove::of(event));
        }
        let Some(aggregate) = &emitted.aggregate else {
            continue;
        };
        let snapshot = Snapshot {
            status: aggregate.status,
            watching: aggregate.live_event_wait_count > 0,
        };
        let proposed = aggregate.coding_agent_change_state.is_proposed();
        if state.observe(*thread_id, proposed, snapshot) {
            on_shift().await;
        }
    }
}

#[cfg(test)]
#[path = "pending_change_watch_tests.rs"]
mod pending_change_watch_tests;
