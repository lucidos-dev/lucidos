#[cfg(test)]
use crate::engine::session_follow_ups::{drain_lost_followups, lost_followups_to_orphans};
use crate::engine::AgentUserInput;

/// INVARIANT: Put `input`, just received, back at the head of `msg_rx`. The caller holds
/// the `agent_sessions` lock every sender takes, so nothing slips in between.
pub(super) fn requeue_at_head(
    msg_tx: &tokio::sync::mpsc::UnboundedSender<AgentUserInput>,
    msg_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentUserInput>,
    input: AgentUserInput,
) {
    let behind: Vec<_> = std::iter::from_fn(|| msg_rx.try_recv().ok()).collect();
    for input in std::iter::once(input).chain(behind) {
        let _ = msg_tx.send(input);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str) -> AgentUserInput {
        AgentUserInput {
            text: text.into(),
            images: None,
            origin_event_id: None,
            kind: crate::engine::AgentInputKind::User,
            completion: None,
        }
    }

    #[test]
    fn requeue_puts_the_input_back_ahead_of_what_queued_behind_it() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentUserInput>();
        tx.send(input("first")).unwrap();
        tx.send(input("second")).unwrap();
        let first = rx.try_recv().unwrap();
        requeue_at_head(&tx, &mut rx, first);
        let order: Vec<String> = drain_lost_followups(&mut rx)
            .into_iter()
            .map(|input| input.text)
            .collect();
        assert_eq!(order, ["first", "second"]);
    }

    #[test]
    fn drain_returns_unconsumed_followups() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentUserInput>();
        let eid = uuid::Uuid::new_v4();
        tx.send(AgentUserInput {
            text: "follow-up 1".into(),
            images: None,
            origin_event_id: Some(eid),
            kind: crate::engine::AgentInputKind::User,
            completion: None,
        })
        .unwrap();
        tx.send(AgentUserInput {
            text: "internal".into(),
            images: None,
            origin_event_id: None,
            kind: crate::engine::AgentInputKind::User,
            completion: None,
        })
        .unwrap();

        let lost = drain_lost_followups(&mut rx);
        assert_eq!(lost.len(), 2, "drain must return all pending messages");
        assert_eq!(lost[0].origin_event_id, Some(eid));
        assert!(lost[1].origin_event_id.is_none());
        assert!(rx.try_recv().is_err(), "channel must be empty after drain");
    }

    #[test]
    fn only_a_redelivered_human_message_becomes_an_orphan() {
        use crate::engine::thread_events::ActorMode;
        use crate::engine::{AgentInputKind, RedeliveredInput};
        let redelivered = |input| AgentUserInput {
            text: "late".into(),
            images: None,
            origin_event_id: Some(uuid::Uuid::new_v4()),
            kind: AgentInputKind::Redelivered {
                sent_at: chrono::Utc::now(),
                input,
            },
            completion: None,
        };
        let human = redelivered(RedeliveredInput::Message {
            sender: ActorMode::Human,
        });
        let human_id = human.origin_event_id;
        let orphans = lost_followups_to_orphans(vec![
            human,
            redelivered(RedeliveredInput::ChildReport),
            redelivered(RedeliveredInput::EnginePrompt),
            redelivered(RedeliveredInput::Message {
                sender: ActorMode::Engine,
            }),
        ]);
        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0].event_id, human_id);
    }

    #[test]
    fn a_drained_input_keeps_its_kind() {
        use crate::engine::thread_events::ActorMode;
        use crate::engine::{AgentInputKind, InjectedPromptKind};
        let anchored = |kind| AgentUserInput {
            origin_event_id: Some(uuid::Uuid::new_v4()),
            kind,
            ..input("drained")
        };
        let kept: Vec<(ActorMode, InjectedPromptKind)> = lost_followups_to_orphans(vec![
            anchored(AgentInputKind::User),
            anchored(AgentInputKind::ReentryFromEngine),
            anchored(AgentInputKind::CeilingReentry),
            anchored(AgentInputKind::Continuation),
        ])
        .into_iter()
        .map(|orphan| (orphan.mode, orphan.kind))
        .collect();
        assert!(
            matches!(
                kept.as_slice(),
                [
                    (ActorMode::Human, InjectedPromptKind::UserText),
                    (ActorMode::Agent, InjectedPromptKind::ReentryFromEngine),
                    (ActorMode::Agent, InjectedPromptKind::ReentryFromEngine),
                    (ActorMode::Agent, InjectedPromptKind::ReentryFromEngine),
                ]
            ),
            "{kept:?}"
        );
    }

    #[test]
    fn drain_empty_channel_returns_empty() {
        let (_tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentUserInput>();
        let lost = drain_lost_followups(&mut rx);
        assert!(lost.is_empty());
    }
}
