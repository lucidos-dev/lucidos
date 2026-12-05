pub(crate) mod expected_wake_decision;
pub(crate) mod read_decision;
pub(crate) mod wake_decision;

pub use read_decision::{
    decide_read_for_eval, read_decision_chat_judge, AnsweredQuestion, EvalReadDecision, InFlight,
    OpeningSource, PushedNotification, TurnRead,
};
pub(crate) use wake_decision::TurnFinish;
pub use wake_decision::{
    decide_wake_for_eval, wake_decision_chat_judge, EvalWakeDecision, ParentView,
};

pub(crate) use crate::engine::turn_requirements::*;

/// INVARIANT: A thread awaits sub-threads while any awaited child is projected on
/// `thread_summaries` or still queued in `thread_queue` ahead of its summary row.
/// A `no-wake` child never wakes the parent and is excluded.
pub(crate) async fn thread_awaits_children(pool: &sqlx::PgPool, thread_id: uuid::Uuid) -> bool {
    use crate::core::store::awaits_children_sql;
    use crate::engine::thread_events::WakeMode;

    sqlx::query_scalar::<_, bool>(&format!(
        "SELECT {} FROM (SELECT 1) AS _ LEFT JOIN thread_summaries t ON t.thread_id = $1",
        awaits_children_sql("t", "$1", "$2")
    ))
    .bind(thread_id)
    .bind(WakeMode::NoWake.as_str())
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[TurnEnd] Could not read awaited children for {}: {}",
            thread_id,
            e
        );
        false
    })
}

#[cfg(test)]
use crate::engine::change_ops::ProposalHold;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
