use uuid::Uuid;

pub async fn last_turn_ended_cleanly(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
    last_turn_end(pool, thread_id).await == Some(TurnEnd::Finished)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    Finished,
    Unfinished,
}

/// INVARIANT: How the thread's last coding-agent turn ended, mirroring the live idle
/// gate. `None` for a redirect, an Apply or Discard stop, no turn at all, or a
/// failed read: a sweep then settles nothing.
/// A persisted auto-commit failure also prevents recovery from proposing the branch.
pub async fn last_turn_end(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<TurnEnd> {
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT event_type, payload->>'cause' FROM events \
         WHERE thread_id = $1 \
           AND event_type IN ('ResponseGenerated', 'ResponseAborted', 'ResponseCanceled', \
                              'ResponseFailed', 'CodingAgentAutoCommitFailed') \
           AND payload->>'channel' = 'claude_code' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        log_legacy!(
            "[Recovery] last_turn_end({}): {}; settling nothing",
            thread_id,
            e
        );
        None
    });
    let (event_type, cause) = row?;
    match (event_type.as_str(), cause.as_deref()) {
        ("ResponseGenerated", _) => Some(TurnEnd::Finished),
        ("ResponseCanceled", Some("user_stop")) | ("ResponseFailed" | "ResponseAborted", _) => {
            Some(TurnEnd::Unfinished)
        }
        _ => None,
    }
}

pub fn send_awaited_prompt(
    msg_tx: &tokio::sync::mpsc::UnboundedSender<super::AgentUserInput>,
    text: String,
) -> Result<
    tokio::sync::oneshot::Receiver<super::InputAnswered>,
    Box<dyn std::error::Error + Send + Sync>,
> {
    let (completion, answered) = tokio::sync::oneshot::channel();
    msg_tx
        .send(super::AgentUserInput {
            text,
            images: None,
            origin_event_id: None,
            kind: crate::engine::AgentInputKind::User,
            completion: Some(completion),
        })
        .map_err(|_| "Session channel closed")?;
    Ok(answered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::{CodingAgent, EventChannel, EventMeta, ThreadEvent};
    use crate::test_support::{setup_test_db, start_cc_session, teardown_test_db};

    #[tokio::test]
    async fn auto_commit_failure_prevents_recovery_from_proposing_the_last_reply() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        start_cc_session(&bus, thread_id, "claude-code/auto-commit", None).await;
        let emit = |event| {
            bus.emit(BusEvent::Thread {
                thread_id,
                event,
                meta: EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    ..EventMeta::NONE
                },
            })
        };
        let reply = || ThreadEvent::ResponseGenerated {
            text: "Finished editing.".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        };

        emit(reply()).await.unwrap().expect("reply persisted");
        assert_eq!(
            last_turn_end(&pool, thread_id).await,
            Some(TurnEnd::Finished)
        );
        emit(ThreadEvent::CodingAgentAutoCommitFailed {
            reason: "hook refused".into(),
        })
        .await
        .unwrap()
        .expect("failure persisted");
        assert_eq!(last_turn_end(&pool, thread_id).await, None);

        emit(ThreadEvent::CodingAgentUserMessageSent {
            text: "Fix the lint error.".into(),
            coding_agent: CodingAgent::ClaudeCode,
        })
        .await
        .unwrap()
        .expect("follow-up persisted");
        emit(reply()).await.unwrap().expect("new reply persisted");
        assert_eq!(
            last_turn_end(&pool, thread_id).await,
            Some(TurnEnd::Finished)
        );
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
