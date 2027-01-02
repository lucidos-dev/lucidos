use super::*;
use lucidos_store::core::{credentials::stored_oauth_values, oauth_event_content as content};
use serde_json::Value;
use std::borrow::Cow;

fn contract_error() -> sqlx::Error {
    sqlx::Error::Protocol("OAuth redaction would change the event contract".into())
}

enum SystemContent {
    Domain,
    Typed(Value),
}

impl SystemContent {
    fn inspect(event: &SystemEvent) -> Result<Option<Self>, sqlx::Error> {
        if let SystemEvent::DomainEvent { payload, actor, .. } = event {
            return Ok(
                (content::json_has_content(payload) || actor.is_some()).then_some(Self::Domain)
            );
        }
        let value = serde_json::to_value(event).map_err(|_| contract_error())?;
        Ok(content::system_has_content(event.event_type(), &value).then_some(Self::Typed(value)))
    }

    fn redact(self, event: &mut SystemEvent, masks: &[String]) -> Result<(), sqlx::Error> {
        match self {
            Self::Domain => {
                let SystemEvent::DomainEvent { payload, actor, .. } = event else {
                    return Err(contract_error());
                };
                content::mask_json(payload, masks)?;
                redact_actor(actor, masks)?;
            }
            Self::Typed(mut value) => {
                let event_type = event.event_type();
                if !content::mask_system(event_type, &mut value, masks)? {
                    return Ok(());
                }
                let redacted =
                    SystemEvent::from_stored(value.clone()).map_err(|_| contract_error())?;
                if redacted.event_type() != event_type
                    || serde_json::to_value(&redacted).map_err(|_| contract_error())? != value
                {
                    return Err(contract_error());
                }
                *event = redacted;
            }
        }
        Ok(())
    }
}

/// Admission events are built from rows read under the append lock. Their
/// callers take the credential snapshot before opening that transaction.
pub(super) fn redact_admission_event(
    event: &mut SystemEvent,
    masks: &[String],
) -> Result<(), sqlx::Error> {
    if !masks.is_empty() {
        if let Some(content) = SystemContent::inspect(event)? {
            content.redact(event, masks)?;
        }
    }
    Ok(())
}

pub(super) fn redact_thread_event(
    event: &mut ThreadEvent,
    meta: &mut EventMeta,
    masks: &[String],
) -> Result<(), sqlx::Error> {
    if masks.is_empty() {
        return Ok(());
    }
    let event_type = event.event_type();
    let mut payload = event.to_payload(&EventMeta::NONE);
    if content::mask_thread(event_type, &mut payload, masks)? {
        let redacted =
            ThreadEvent::from_stored(event_type, payload.clone()).map_err(|_| contract_error())?;
        if redacted.event_type() != event_type || redacted.to_payload(&EventMeta::NONE) != payload {
            return Err(contract_error());
        }
        *event = redacted;
    }
    redact_actor(&mut meta.actor, masks)
}

fn redact_actor(
    actor: &mut Option<crate::engine::thread_events::MessageOrigin>,
    masks: &[String],
) -> Result<(), sqlx::Error> {
    if let Some(actor) = actor {
        let mut payload = serde_json::to_value(&*actor).map_err(|_| contract_error())?;
        if content::mask_origin(&mut payload, masks)? {
            *actor = serde_json::from_value(payload).map_err(|_| contract_error())?;
        }
    }
    Ok(())
}

fn system_candidates(events: &[SystemEvent]) -> Result<Vec<Option<SystemContent>>, sqlx::Error> {
    events.iter().map(SystemContent::inspect).collect()
}

fn redact_system_candidates(
    events: &mut [SystemEvent],
    candidates: Vec<Option<SystemContent>>,
    masks: &[String],
) -> Result<(), sqlx::Error> {
    for (event, candidate) in events.iter_mut().zip(candidates) {
        if let Some(candidate) = candidate {
            candidate.redact(event, masks)?;
        }
    }
    Ok(())
}

impl EventBus {
    /// INVARIANT: Prepare content before opening an append, so the same typed
    /// event goes to the store, projections and subscribers without a lookup
    /// under append locks. A batch uses one operation-local credential set.
    pub(super) async fn redact_system_ingress(
        &self,
        events: &mut [SystemEvent],
    ) -> Result<(), sqlx::Error> {
        let candidates = system_candidates(events)?;
        if candidates.iter().any(Option::is_some) {
            redact_system_candidates(events, candidates, &stored_oauth_values(self.pool()).await?)?;
        }
        Ok(())
    }

    /// INVARIANT: The append uses original input for validation and compose
    /// matching, then masks the final event, including any report built in the
    /// transaction. No secret query may run under its append locks.
    pub(super) async fn prepare_thread_masks(
        &self,
        events: &[(ThreadEvent, EventMeta)],
        system: &mut [SystemEvent],
        question_answer: bool,
    ) -> Result<Option<Vec<String>>, sqlx::Error> {
        let candidates = system_candidates(system)?;
        let needs_masks = candidates.iter().any(Option::is_some) || events.iter().any(|(event, meta)| {
            use crate::engine::thread_events::composer_submission;
            matches!(event, ThreadEvent::QueuedMessageRemoved { restore_to_compose: true, .. })
                || (question_answer && matches!(event, ThreadEvent::UserQuestionAnswered { answer, .. } if composer_submission(answer).is_some()))
                || content::thread_has_content(event.event_type(), &event.to_payload(meta))
        });
        if !needs_masks && events.is_empty() {
            return Ok(None);
        }
        // The envelope's aggregate has title text even if the event is schema-only.
        // On lookup failure, schema-only events still land without an aggregate.
        match stored_oauth_values(self.pool()).await {
            Ok(masks) => {
                redact_system_candidates(system, candidates, &masks)?;
                Ok(Some(masks))
            }
            Err(_) if !needs_masks => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn redact_transient_thread(
        &self,
        event: &mut ThreadEvent,
        meta: &mut EventMeta,
    ) -> Result<(), sqlx::Error> {
        if content::thread_has_content(event.event_type(), &event.to_payload(meta)) {
            redact_thread_event(event, meta, &stored_oauth_values(self.pool()).await?)?;
        }
        Ok(())
    }

    pub(super) async fn redact_historical_payload<'a>(
        &self,
        aggregate: &str,
        event_type: &str,
        payload: &'a Value,
    ) -> Result<Cow<'a, Value>, sqlx::Error> {
        let thread = aggregate == "thread" && ThreadEvent::is_reserved_type_name(event_type);
        let system = !thread && SystemEvent::is_reserved_type_name(event_type);
        let has_content = if thread {
            content::thread_has_content(event_type, payload)
        } else if system {
            content::system_has_content(event_type, payload)
        } else {
            content::json_has_content(payload)
        };
        if !has_content {
            return Ok(Cow::Borrowed(payload));
        }
        let masks = stored_oauth_values(self.pool()).await?;
        if masks.is_empty() {
            return Ok(Cow::Borrowed(payload));
        }
        let mut masked = payload.clone();
        if thread {
            if content::mask_thread(event_type, &mut masked, &masks)? {
                // Validate without normalizing legacy keys or dropping unknown
                // fields from the persisted row.
                ThreadEvent::from_stored(event_type, masked.clone())
                    .map_err(|_| contract_error())?;
            }
        } else if system {
            content::mask_system(event_type, &mut masked, &masks)?;
        } else {
            content::mask_stored_domain(&mut masked, &masks)?;
        }
        Ok(Cow::Owned(masked))
    }
}
