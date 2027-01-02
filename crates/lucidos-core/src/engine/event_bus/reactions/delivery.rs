use super::*;
use lucidos_events::engine::thread_events::queue::ThreadQueueRequest;

pub(in crate::engine::event_bus) enum Delivery {
    Settled,
    Waiting,
    Start(Uuid),
}

impl EventBus {
    pub async fn is_reaction_wake(&self, input: Uuid) -> Result<bool, sqlx::Error> {
        if input.get_version_num() != 5 {
            return Ok(false);
        }
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM events WHERE id=$1 AND event_type='MessageReceived' AND payload ? 'reaction_event_id')")
            .bind(input).fetch_one(self.pool()).await
    }

    pub async fn deliver_reaction_wake(
        &self,
        thread: Uuid,
        reaction: Uuid,
    ) -> Result<Option<Uuid>, Error> {
        let mut events = self.subscribe();
        loop {
            let mut delivery = Delivery::Settled;
            self.append_thread_events_with_question(
                thread,
                vec![],
                thread_emit_depth(thread),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::DeliverReaction(reaction, &mut delivery)),
            )
            .await?
            .ok_or("reaction delivery refused")?;
            match delivery {
                Delivery::Settled => return Ok(None),
                Delivery::Start(message) => return Ok(Some(message)),
                Delivery::Waiting => loop {
                    match events.recv().await {
                        Ok(event)
                            if event.seq.is_some()
                                && matches!(event.typed,BusEvent::Thread {thread_id,..} if thread_id==thread) =>
                        {
                            break
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => break,
                        Err(broadcast::error::RecvError::Closed) => {
                            return Err("event bus closed while awaiting a reaction turn".into())
                        }
                        _ => {}
                    }
                },
            }
        }
    }
}

impl Delivery {
    pub(in crate::engine::event_bus) async fn prepare(
        &mut self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread: Uuid,
        reaction: Uuid,
    ) -> Result<Option<(ThreadEvent, EventMeta)>, Error> {
        // INVARIANT: Both terminal outcomes own the accepted message id. Recovery,
        // recording barriers and restore boundaries therefore use the ordinary receipt.
        let message = wake_message_id(reaction);
        ordinary_submission::lock_ordinary_message(tx, message).await?;
        let row:Option<(bool,bool,serde_json::Value)> = sqlx::query_as(
            "SELECT s.open_cards <> '[]'::jsonb, s.status='running', e.payload
             FROM thread_summaries s JOIN events e ON e.payload->'data'->>'thread_id'=s.thread_id::text
             WHERE s.thread_id=$1 AND e.event_type='OrdinarySubmissionAccepted'
             AND e.payload->'data'->>'entry_id'=$2 AND e.payload->'data'->>'message_event_id'=$3::uuid::text
             AND e.payload->'data'->'intent'->'request'->>'kind'='reaction-wake'
             AND e.sequence > COALESCE((SELECT event_sequence FROM snapshot_restore_boundary WHERE singleton),0)
             AND NOT EXISTS (SELECT 1 FROM events WHERE id=$3)"
        ).bind(thread).bind(reaction.to_string()).bind(message).fetch_optional(&mut **tx).await?;
        let Some((open, running, payload)) = row else {
            return Ok(None);
        };
        if open {
            return Ok(Some((
                ThreadEvent::ReactionWakeFolded {
                    reaction_event_id: reaction,
                },
                EventMeta {
                    event_id: Some(message),
                    ..EventMeta::NONE
                },
            )));
        }
        if running {
            *self = Self::Waiting;
            return Ok(None);
        }
        let SystemEvent::OrdinarySubmissionAccepted { request, .. } =
            serde_json::from_value(payload)?
        else {
            return Err("missing reaction receipt".into());
        };
        let ThreadQueueRequest::AgentChat {
            message: text,
            origin: Some(origin @ MessageOrigin::Device { .. }),
            device_id,
            mode: ActorMode::Human,
            ..
        } = *request
        else {
            return Err("invalid reaction origin".into());
        };
        *self = Self::Start(message);
        Ok(Some((
            ThreadEvent::MessageReceived {
                reaction_event_id: Some(reaction),
                text,
                user_image_hashes: vec![],
                device_id,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                wake_mode: None,
                mode: ActorMode::Human,
                model: None,
                reasoning_effort: None,
                provider: None,
                origin: Some(origin.clone()),
                voice_session_id: None,
            },
            EventMeta {
                event_id: Some(message),
                ..EventMeta::with_actor(Some(origin))
            },
        )))
    }
}
