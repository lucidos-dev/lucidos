use super::{BusEvent, EmitResult, EventBus, SystemEvent};
use crate::core::webhook_deliveries::{DeliveryKey, DeliveryOutcome};
use crate::engine::thread_events::{
    main_check::is_factory_main_check_fact, MessageOrigin, OptionDomainEvent, QuestionOption,
};
use crate::engine::trigger_context::{current_event_trigger_depth, TriggerRunStatus};
use uuid::Uuid;

#[derive(serde::Deserialize)]
struct RepairObservation {
    thread_id: Uuid,
    sequence: i64,
}

impl EventBus {
    pub async fn record_trigger_executed_at(
        &self,
        trigger_id: &str,
        status: TriggerRunStatus,
        ran_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.emit(BusEvent::System(SystemEvent::TriggerExecuted {
            trigger_id: trigger_id.to_string(),
            payload: serde_json::json!({
                "trigger_id": trigger_id,
                "last_run": ran_at.to_rfc3339(),
                "status": status.as_str(),
            }),
        }))
        .await?;
        Ok(())
    }

    pub async fn emit_domain_event(
        &self,
        event_type: &str,
        payload: serde_json::Value,
        transient: bool,
        actor: MessageOrigin,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        validate_general_domain_event(event_type)?;
        let event = domain_event(
            event_type,
            payload,
            transient,
            actor,
            current_event_trigger_depth(),
        );
        self.emit_as_trigger(BusEvent::System(event), emitting_trigger_id)
            .await
    }

    /// INVARIANT: The engine verifies the registered trigger before calling this writer.
    pub async fn emit_factory_main_check_event(
        &self,
        event_type: &str,
        mut payload: serde_json::Value,
        actor: MessageOrigin,
        trigger_id: String,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        if !is_factory_main_check_fact(event_type)
            || !matches!(&actor, MessageOrigin::Api { emitting_trigger_id: Some(id), .. } if id == &trigger_id)
        {
            return Err("Factory main check facts require their authenticated trigger.".into());
        }
        crate::core::event_subscription::validate_emittable_event_type(event_type)?;
        let observation = (event_type == "FactoryMainCheckFailed")
            .then(|| payload.as_object_mut()?.remove("repair_observation"))
            .flatten();
        let mut event = domain_event(
            event_type,
            payload,
            false,
            actor,
            current_event_trigger_depth(),
        );
        if let Some(observation) = observation {
            let RepairObservation {
                thread_id,
                sequence,
            } = serde_json::from_value(observation)?;
            self.redact_system_ingress(std::slice::from_mut(&mut event))
                .await?;
            let mut append = self.begin_append().await?;
            // INVARIANT: Validate under the append lock shared by repair lifecycle events.
            Self::lock_thread_append(&mut append.tx, thread_id).await?;
            let changed: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM events WHERE thread_id = $1 \
                    AND sequence > $2 AND (event_type IN ('SuccessorThreadSpawned', 'ThreadArchived', 'ThreadUnarchived') OR \
                    (event_type = 'ChangeApplied' AND payload->>'landing_merge_sha' IS NOT NULL)))",
            )
            .bind(thread_id)
            .bind(sequence)
            .fetch_one(&mut *append.tx)
            .await?;
            if changed {
                return Err(
                    "The repair changed during settlement. Refresh the check before retrying."
                        .into(),
                );
            }
            let result = self
                .append_system_event(
                    append,
                    Uuid::new_v4(),
                    event,
                    current_event_trigger_depth(),
                    Some(trigger_id),
                )
                .await?;
            return Ok(Some(result));
        }
        self.emit_as_trigger(BusEvent::System(event), Some(trigger_id))
            .await
    }

    pub async fn emit_webhook_delivery(
        &self,
        event_type: &str,
        payload: serde_json::Value,
        actor: MessageOrigin,
        delivery: &DeliveryKey,
    ) -> Result<DeliveryOutcome, Box<dyn std::error::Error + Send + Sync>> {
        validate_general_domain_event(event_type)?;
        let event = domain_event(
            event_type,
            payload,
            false,
            actor,
            current_event_trigger_depth(),
        );
        self.append_webhook_delivery(event, delivery).await
    }
}

pub(super) fn validate_general_domain_event(event_type: &str) -> Result<(), String> {
    if is_factory_main_check_fact(event_type) {
        return Err("Factory main check facts require their authenticated trigger.".into());
    }
    crate::core::event_subscription::validate_emittable_event_type(event_type)
}

pub fn validate_question_option_events(options: &[QuestionOption]) -> Result<(), String> {
    for (option, emits) in options
        .iter()
        .filter_map(|option| option.emits.as_ref().map(|emits| (option, emits)))
    {
        validate_option_event(emits)
            .map_err(|error| format!("Option {:?}: {error}", option.label))?;
        if options.iter().filter(|other| other.id == option.id).count() != 1 {
            return Err(format!(
                "An emitting option needs a unique option id: {}",
                option.id
            ));
        }
    }
    Ok(())
}

fn validate_option_event(event: &OptionDomainEvent) -> Result<(), String> {
    if event.event_type.trim().is_empty() || event.event_type.trim() != event.event_type {
        return Err("emits.event_type must be non-empty without surrounding whitespace".into());
    }
    validate_general_domain_event(&event.event_type)?;
    if event
        .digest
        .as_ref()
        .is_some_and(|digest| digest.trim().is_empty())
    {
        return Err("emits.digest must be non-empty when supplied".into());
    }
    Ok(())
}

pub(super) fn option_event(
    event: OptionDomainEvent,
    actor: &MessageOrigin,
    depth: u32,
) -> Result<SystemEvent, Box<dyn std::error::Error + Send + Sync>> {
    validate_option_event(&event)?;
    let mut payload = event.payload;
    if let Some(digest) = event.digest {
        payload.insert("digest".into(), digest.into());
    }
    if let Some(ref_event_id) = event.ref_event_id {
        payload.insert("ref_event_id".into(), ref_event_id.to_string().into());
    }
    Ok(domain_event(
        &event.event_type,
        serde_json::Value::Object(payload.into_iter().collect()),
        false,
        actor.clone(),
        depth,
    ))
}

fn domain_event(
    event_type: &str,
    payload: serde_json::Value,
    transient: bool,
    actor: MessageOrigin,
    depth: u32,
) -> SystemEvent {
    // INVARIANT: `to_payload` drops the caller's `actor`. Logged here rather than
    // there, because every reader of the event calls `to_payload` again.
    if let Some(claimed) = payload.get(SystemEvent::ACTOR_KEY) {
        log_legacy!(
            "[Events] {} carried its own `actor` ({}); recorded the engine's instead ({})",
            event_type,
            claimed,
            serde_json::to_value(&actor).unwrap_or_default()
        );
    }
    SystemEvent::DomainEvent {
        event_type: event_type.to_string(),
        payload,
        depth,
        transient,
        actor: Some(actor),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::thread_events::{ActorMode, ThreadEvent};
    use crate::test_support::{seed_thread_event, setup_test_db, teardown_test_db};

    #[test]
    fn question_options_cannot_emit_factory_main_check_facts() {
        let event = OptionDomainEvent {
            event_type: "FactoryMainCheckFailed".into(),
            payload: Default::default(),
            ref_event_id: None,
            digest: None,
        };

        assert_eq!(
            validate_option_event(&event).unwrap_err(),
            "Factory main check facts require their authenticated trigger."
        );
    }

    #[tokio::test]
    async fn factory_failure_rejects_a_landing_newer_than_its_repair_observation() {
        let (pool, db) = setup_test_db().await;
        let (bus, _) = EventBus::new(pool.clone());
        let thread = Uuid::new_v4();
        let event_id = seed_thread_event(
            &bus,
            thread,
            ThreadEvent::ChangeApplied {
                content: Default::default(),
                change_id: Uuid::new_v4().to_string(),
                requires_restart: false,
                client_update: false,
                commits: Vec::new(),
                thread_title: None,
                actor: None,
                pre_merge_sha: None,
                post_merge_sha: None,
                landing_merge_sha: Some("a".repeat(40)),
                path: String::new(),
            },
        )
        .await;
        let sequence: i64 = sqlx::query_scalar("SELECT sequence FROM events WHERE id = $1")
            .bind(event_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let emit = |sequence| {
            bus.emit_factory_main_check_event(
                "FactoryMainCheckFailed",
                serde_json::json!({
                    "fix_thread_id": thread,
                    "repair_observation": { "thread_id": thread, "sequence": sequence }
                }),
                MessageOrigin::Api {
                    user_agent: None,
                    mode: ActorMode::Agent,
                    source_thread_id: None,
                    emitting_trigger_id: Some("trigger".into()),
                },
                "trigger".into(),
            )
        };
        let Err(refusal) = emit(sequence - 1).await else {
            panic!("a stale repair observation must be rejected");
        };
        assert!(refusal.to_string().contains("changed during settlement"));
        let accepted = emit(sequence).await.unwrap().unwrap();
        let payload: serde_json::Value =
            sqlx::query_scalar("SELECT payload FROM events WHERE id = $1")
                .bind(accepted.event_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(payload.get("repair_observation").is_none());
        seed_thread_event(&bus, thread, ThreadEvent::ThreadArchived).await;
        let Err(refusal) = emit(sequence).await else {
            panic!("an archive must invalidate the owner observation");
        };
        assert!(refusal.to_string().contains("changed during settlement"));
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
