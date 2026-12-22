use chrono::{DateTime, Utc};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use uuid::Uuid;

pub(crate) use crate::engine::ports::agent_session::{stranded_follow_ups, StrandedFollowUp};
use crate::engine::thread_events::ActorMode;
use crate::engine::types::{AgentSession, AgentUserInput, RedeliveredInput};
use crate::engine::AgentInputKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputFate {
    Read,
    Stranded,
    NeverForwarded,
}

pub(crate) async fn input_fate(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    input_event_id: Uuid,
) -> Result<InputFate, sqlx::Error> {
    let (forwarded, read): (bool, bool) = sqlx::query_as(
        "SELECT \
           EXISTS (SELECT 1 FROM events WHERE thread_id = $1 \
                     AND event_type = 'CodingAgentPromptSent' \
                     AND payload->>'input_event_id' = $2), \
           EXISTS (SELECT 1 FROM events WHERE thread_id = $1 \
                     AND event_type = 'CodingAgentInputRead' \
                     AND payload->>'input_event_id' = $2)",
    )
    .bind(thread_id)
    .bind(input_event_id.to_string())
    .fetch_one(pool)
    .await?;
    Ok(match (read, forwarded) {
        (true, _) => InputFate::Read,
        (false, true) => InputFate::Stranded,
        (false, false) => InputFate::NeverForwarded,
    })
}

pub(crate) fn late_delivery_note(input: RedeliveredInput, sent_at: DateTime<Utc>) -> String {
    let sent_at = sent_at.format("%Y-%m-%d %H:%M");
    let (what, sender) = match input {
        RedeliveredInput::Message {
            sender: ActorMode::Human,
        } => {
            return format!(
                "[The previous session ended before you read the message below. \
                 The user sent it at {sent_at} UTC.]"
            )
        }
        RedeliveredInput::Message {
            sender: ActorMode::Engine,
        }
        | RedeliveredInput::EnginePrompt => ("message", "Lucidos"),
        RedeliveredInput::Message {
            sender: ActorMode::Agent,
        } => ("message", "Another thread"),
        RedeliveredInput::ChildReport => ("child thread's report", "The child thread"),
    };
    format!(
        "[The previous session ended before you read the {what} below. {sender} sent it at \
         {sent_at} UTC. Check that its request still applies before you act on it.]"
    )
}

#[easy_ext::ext(StrandedFollowUpsExt)]
pub(crate) impl crate::engine::LucidosEngine {
    async fn redeliver_stranded_follow_ups(
        &self,
        thread_id: Uuid,
        msg_tx: &UnboundedSender<AgentUserInput>,
        msg_rx: &mut UnboundedReceiver<AgentUserInput>,
        stranded: Vec<StrandedFollowUp>,
    ) {
        if stranded.is_empty() {
            return;
        }
        // INVARIANT: Under the lock every sender takes, so nothing slips in between.
        let mut sessions = self.agent_sessions.lock().await;
        let Some(session) = sessions
            .get_mut(&thread_id)
            .filter(|s| s.msg_tx.same_channel(msg_tx))
        else {
            return;
        };
        log_legacy!(
            "[AgentSession] Redelivering {} follow-up(s) the previous session never read on thread {}",
            stranded.len(),
            thread_id
        );
        queue_ahead_of_startup_input(session, msg_rx, stranded);
    }
}

fn queue_ahead_of_startup_input(
    session: &mut AgentSession,
    msg_rx: &mut UnboundedReceiver<AgentUserInput>,
    stranded: Vec<StrandedFollowUp>,
) {
    let sent_during_startup: Vec<_> = std::iter::from_fn(|| msg_rx.try_recv().ok()).collect();
    for follow_up in stranded {
        queue_follow_up(session, follow_up);
    }
    for input in sent_during_startup {
        let _ = session.msg_tx.send(input);
    }
}

/// INVARIANT: Queue one stranded follow-up as its own input. It is marked unforwarded
/// first, so a withdraw waits for its forward rather than overtaking it.
fn queue_follow_up(session: &mut AgentSession, follow_up: StrandedFollowUp) {
    if session
        .unforwarded_withdraws
        .is_withdrawn_or_pending(follow_up.event_id)
    {
        return;
    }
    session.unforwarded_inputs.insert(follow_up.event_id);
    // INVARIANT: The caller holds the open receiver, so the send cannot fail.
    let _ = session.msg_tx.send(AgentUserInput {
        text: follow_up.text,
        images: follow_up.images,
        origin_event_id: Some(follow_up.event_id),
        kind: AgentInputKind::Redelivered {
            sent_at: follow_up.sent_at,
            input: follow_up.input,
        },
        completion: None,
    });
}

#[cfg(test)]
#[path = "stranded_follow_ups_tests.rs"]
mod tests;
