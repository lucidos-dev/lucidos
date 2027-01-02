use super::super::*;
use crate::core::webhook_deliveries::{DeliveryKey, DeliveryOutcome};
use crate::engine::thread_events::{main_check::is_factory_main_check_fact, MessageOrigin};
use crate::triggers::{TriggerConfig, TriggerRun};

fn is_factory_main_check_trigger(config: &TriggerConfig) -> bool {
    config.slug == "factory-main-check"
        && matches!(&config.run, TriggerRun::Script { path }
            if path == "triggers/factory-main-check/scripts/run.sh")
}

fn check_factory_main_check_trigger_eligibility(
    machine_made_workspace: bool,
    emitting_trigger_id: Option<String>,
    configs: &std::collections::HashMap<String, TriggerConfig>,
) -> Result<String, &'static str> {
    if machine_made_workspace {
        return Err("Machine-made workspaces cannot emit Factory main-check facts (ADR 0868).");
    }
    emitting_trigger_id
        .filter(|id| configs.get(id).is_some_and(is_factory_main_check_trigger))
        .ok_or("Factory main check facts require the registered main-check trigger.")
}

impl LucidosEngine {
    async fn factory_main_check_trigger_authorized(&self, trigger_id: &str) -> bool {
        lucidos_core::engine::standing_instruction::carries_standing_instruction(
            self.pool(),
            None,
            Some(trigger_id),
        )
        .await
    }

    pub async fn emit_domain_event(
        &self,
        event_type: &str,
        payload: serde_json::Value,
        actor: MessageOrigin,
        emitting_trigger_id: Option<String>,
    ) -> Result<uuid::Uuid, Box<dyn std::error::Error + Send + Sync>> {
        let result = if is_factory_main_check_fact(event_type) {
            let trigger_id = {
                let configs = self.trigger_configs.read().unwrap();
                check_factory_main_check_trigger_eligibility(
                    self.machine_made_workspace,
                    emitting_trigger_id,
                    &configs,
                )?
            };
            if !self
                .factory_main_check_trigger_authorized(&trigger_id)
                .await
            {
                return Err(
                    "The workspace owner must authorize the Factory main-check trigger.".into(),
                );
            }
            self.event_bus
                .emit_factory_main_check_event(event_type, payload, actor, trigger_id)
                .await?
        } else {
            self.event_bus
                .emit_domain_event(event_type, payload, false, actor, emitting_trigger_id)
                .await?
        };
        Ok(result
            .expect("non-transient DomainEvent always returns EmitResult")
            .event_id)
    }

    pub async fn emit_webhook_delivery(
        &self,
        event_type: &str,
        payload: serde_json::Value,
        actor: MessageOrigin,
        delivery: &DeliveryKey,
    ) -> Result<DeliveryOutcome, Box<dyn std::error::Error + Send + Sync>> {
        self.event_bus
            .emit_webhook_delivery(event_type, payload, actor, delivery)
            .await
    }

    /// INVARIANT: Broadcast a domain event on SSE without writing it to the events table.
    /// Used for high-churn coordination signals (heartbeats, presenter↔remote
    /// state) where the audit trail isn't valuable.
    ///
    /// `emitting_trigger_id` means what it does on [`Self::emit_domain_event`].
    /// A transient frame reaches the trigger matcher too, so it needs the same
    /// marker.
    pub async fn broadcast_transient_domain_event(
        &self,
        event_type: &str,
        payload: serde_json::Value,
        actor: MessageOrigin,
        emitting_trigger_id: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.event_bus
            .emit_domain_event(event_type, payload, true, actor, emitting_trigger_id)
            .await?;
        Ok(())
    }

    pub async fn record_trigger_executed(
        &self,
        trigger_id: &str,
        status: crate::triggers::TriggerRunStatus,
    ) {
        if let Err(error) = self
            .record_trigger_executed_at(trigger_id, status, chrono::Utc::now())
            .await
        {
            log_legacy!(
                "[Triggers] Failed to persist TriggerExecuted event: {}",
                error
            );
        }
    }

    pub(crate) async fn record_trigger_executed_at(
        &self,
        trigger_id: &str,
        status: crate::triggers::TriggerRunStatus,
        ran_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.event_bus
            .record_trigger_executed_at(trigger_id, status, ran_at)
            .await?;
        let mut configs = self.trigger_configs.write().unwrap();
        if let Some(config) = configs.get_mut(trigger_id) {
            config.last_run = Some(ran_at);
            config.last_run_status = Some(status);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn factory_trigger(id: &str) -> TriggerConfig {
        TriggerConfig {
            id: id.into(),
            name: "Factory main check".into(),
            slug: "factory-main-check".into(),
            schedule: vec!["*/5 * * * *".into()],
            timezone: "UTC".into(),
            run: TriggerRun::Script {
                path: "triggers/factory-main-check/scripts/run.sh".into(),
            },
            on: vec![],
            paused: false,
            last_run: None,
            last_run_status: None,
            app_id: None,
            go_to_review: false,
            group_id: None,
            side_effect_grant: vec![],
            program_grants: vec![],
            folder_grants: vec![],
            program_denies: vec![],
            folder_denies: vec![],
            coding_agent_grant: false,
            context_ceiling: None,
            mcp_servers: vec![],
            plugin_id: None,
            model: None,
            reasoning_effort: None,
            provider: None,
            continue_key: None,
            actor: None,
        }
    }

    #[test]
    fn machine_made_workspace_cannot_emit_factory_main_check_facts() {
        let mut configs = std::collections::HashMap::new();
        configs.insert("trig-1".into(), factory_trigger("trig-1"));

        assert_eq!(
            check_factory_main_check_trigger_eligibility(false, Some("trig-1".into()), &configs),
            Ok("trig-1".into())
        );

        let err =
            check_factory_main_check_trigger_eligibility(true, Some("trig-1".into()), &configs)
                .unwrap_err();
        assert!(err.contains("Machine-made workspaces"), "{err}");

        assert!(check_factory_main_check_trigger_eligibility(false, None, &configs).is_err());
    }
}
