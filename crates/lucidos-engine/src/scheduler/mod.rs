//! Thin facade over `lucidos_core::ports::scheduler` and the `SchedulerService`
//! trait registered onto `LucidosEngine` at boot by `lucidos-engine-bin`.

pub mod cron_rules;

pub use lucidos_core::ports::notifications;
pub use lucidos_core::ports::scheduler::{
    backups_not_set_up_message, progress_sender, trigger_dispatch, BackupGuard, BackupSealingKey,
    PluginUpdateCheckReport, ScanCause, SchedulerHandle, SchedulerService, TestSchedulerHandle,
    TriggerDispatch, ACTIVE_TASK_COUNT,
};
pub use notifications::{
    Notification, NotificationStore, PresenceOutcome, PushSubscription, PushSubscriptionStore,
};

use std::path::Path;

use sqlx::PgPool;

use crate::core::backup::crypto::SealingKey;
use crate::engine::types::SharedEngine;

pub async fn run_backup(
    guard: BackupGuard,
    engine: &SharedEngine,
    pool: &PgPool,
    workspace: &Path,
    database_url: &str,
    key: SealingKey,
    provider_id: &str,
) {
    if let Some(service) = engine.scheduler_service() {
        let key = match key {
            SealingKey::Recipient(recipient) => BackupSealingKey::Recipient(recipient.to_string()),
            SealingKey::Legacy(secret) => BackupSealingKey::Legacy(secret),
        };
        service
            .run_backup(guard, pool, workspace, database_url, key, provider_id)
            .await;
    } else {
        log_legacy!("[Backup] SchedulerService is not registered; skipping backup run");
    }
}

pub mod cut_fires {
    pub use lucidos_core::ports::scheduler::FIRE_RETRY_WINDOW_SECS;
}

pub mod plugin_updates {
    use std::path::Path;

    use chrono::Utc;
    use sqlx::PgPool;

    pub use lucidos_core::ports::scheduler::{PluginUpdateCheckReport, ScanCause};

    use crate::core::plugin_catalog_cache;
    use crate::engine::types::SharedEngine;

    pub fn note_scan_queued(workspace: &Path) {
        plugin_catalog_cache::mark_scan_started(workspace, Utc::now());
    }

    pub async fn run_plugin_marketplace_update_check(
        engine: SharedEngine,
        pool: PgPool,
        cause: ScanCause,
    ) -> PluginUpdateCheckReport {
        if let Some(service) = engine.scheduler_service() {
            service
                .run_plugin_marketplace_update_check(pool, cause)
                .await
        } else {
            PluginUpdateCheckReport::default()
        }
    }
}

pub mod push {
    use sqlx::PgPool;
    use uuid::Uuid;

    pub use lucidos_core::ports::notifications::{
        emit_native_push_dismiss_requested, record_push_receipt, PushSubscription,
        PushSubscriptionStore, VapidKeys, DEADLINE_MS, PUSH_ENABLED_FROM,
    };

    use crate::engine::types::SharedEngine;
    use crate::scheduler::notifications::Tap;

    pub async fn get_or_create_vapid_keys(
        engine: &SharedEngine,
        pool: &PgPool,
    ) -> Result<VapidKeys, Box<dyn std::error::Error + Send + Sync>> {
        let service = engine
            .scheduler_service()
            .ok_or("scheduler service not registered")?;
        service.get_or_create_vapid_keys(pool).await
    }

    pub fn send_push_to_all(
        engine: &SharedEngine,
        title: &str,
        body: &str,
        notification_id: Option<Uuid>,
    ) {
        if let Some(service) = engine.scheduler_service() {
            service.send_push_to_all(title, body, notification_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_push_to_all_with_app(
        engine: &SharedEngine,
        title: &str,
        body: &str,
        notification_id: Option<Uuid>,
        app_id: Option<&str>,
        link_thread_id: Option<Uuid>,
        link_event_id: Option<Uuid>,
        tap: Tap,
    ) {
        if let Some(service) = engine.scheduler_service() {
            service.send_push_to_all_with_app(
                title,
                body,
                notification_id,
                app_id,
                link_thread_id,
                link_event_id,
                tap,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_user_only_push(
        engine: &SharedEngine,
        title: &str,
        body: &str,
        notification_id: Uuid,
        thread_id: Uuid,
        event_id: Option<Uuid>,
        tap: Tap,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let Some(service) = engine.scheduler_service() {
            service
                .send_user_only_push(notification_id, thread_id, event_id, title, body, tap)
                .await
        } else {
            Ok(())
        }
    }
}

pub mod user_tasks {
    use serde_json::Value;
    use sqlx::PgPool;
    use uuid::Uuid;

    pub use lucidos_core::ports::scheduler::{
        answered_park, chain_depth_for_thread, clamp_result_summary, current_event_trigger_depth,
        current_trigger_definition_digest, current_trigger_id, emit_trigger_notification,
        failure_notification_message, forget_chain_depth, in_trigger_run, is_self_deleting_trigger,
        is_shutdown_interruption, model_failure_reason, record_trigger_completed,
        register_chain_depth, run_folder_grants, run_program_grants, trigger_failure_title,
        AnsweredPark, BlockedCommand, BlockedGrant, BlockedRunAllow, TriggerCommandBlocked,
        TriggerGrantScope, TriggerModelFailure, TriggerNotification, TriggerRunAwaitsOwner,
        TriggerRunGrants, ACTIVE_TRIGGER_ID, EVENT_TRIGGER_DEPTH, ORIGIN_THREAD_ID,
        RESULT_SUMMARY_MAX_CHARS, TRIGGER_DEFINITION, TRIGGER_SYSTEM_ADDENDUM,
    };

    use crate::engine::event_bus::EventBus;
    use crate::engine::thread_events::{EventChannel, MessageOrigin, RetryOf, TriggerInvocation};
    use crate::engine::types::SharedEngine;
    use crate::engine::LucidosEngine;
    use crate::triggers::TriggerConfig;

    pub fn run_awaits_owner(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
        error.is::<TriggerRunAwaitsOwner>() || crate::engine::start_failure::awaits_owner(error)
    }

    pub async fn trigger_config_of_thread(
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Option<TriggerConfig> {
        lucidos_core::ports::scheduler::trigger_config_of_thread_in(
            engine.pool(),
            &engine.trigger_configs,
            thread_id,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_user_task(
        engine: SharedEngine,
        pool: &PgPool,
        config: &TriggerConfig,
        invocation: TriggerInvocation,
        event_payload: Option<&Value>,
        queue_entry_id: Uuid,
        retry_of: Option<RetryOf>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let service = engine
            .scheduler_service()
            .ok_or("scheduler service not registered")?;
        service
            .execute_user_task(
                pool,
                config,
                invocation,
                event_payload,
                queue_entry_id,
                retry_of,
            )
            .await
    }

    pub async fn park_blocked_run(
        engine: &SharedEngine,
        blocked: &mut TriggerCommandBlocked,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let service = engine
            .scheduler_service()
            .ok_or("scheduler service not registered")?;
        service.park_blocked_run(blocked).await
    }

    pub async fn park_failed_model_run(
        engine: &SharedEngine,
        failure: &TriggerModelFailure,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let service = engine
            .scheduler_service()
            .ok_or("scheduler service not registered")?;
        service.park_failed_model_run(failure).await
    }

    pub async fn allow_blocked_run(
        engine: &SharedEngine,
        allow: BlockedRunAllow<'_>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        let service = engine
            .scheduler_service()
            .ok_or_else(|| "scheduler service not registered".to_string())?;
        service.allow_blocked_run(allow, actor).await
    }

    pub async fn fail_parked_run(bus: &EventBus, run_thread_id: Uuid, reason: &str) {
        match answered_park(bus.pool(), run_thread_id).await {
            Ok(Some(AnsweredPark { turn, .. })) => {
                crate::engine::failure_terminator::ensure_failure_terminator_emitted(
                    bus,
                    bus.pool(),
                    run_thread_id,
                    turn,
                    Some(EventChannel::Trigger),
                    &format!("The run could not carry on: {reason}"),
                )
                .await;
            }
            Ok(None) => {}
            Err(error) => {
                log_legacy!("[Scheduler] The parked run on {run_thread_id} is unreadable: {error}");
            }
        }
    }

    pub async fn refuse_blocked_run(
        engine: &SharedEngine,
        run_thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) {
        lucidos_core::ports::scheduler::refuse_blocked_run_on_bus(
            &engine.event_bus,
            engine.pool(),
            run_thread_id,
            actor,
        )
        .await;
    }

    pub async fn notify_trigger_grants_cleared(engine: &SharedEngine, config: &TriggerConfig) {
        if let Some(service) = engine.scheduler_service() {
            service.notify_trigger_grants_cleared(config).await;
        }
    }
}

pub mod webhook_ingress {
    pub use lucidos_core::ports::scheduler::{
        declared_outage, declared_unverified, DeclaredOutage, UnverifiedIngress, INGRESS_DEGRADED,
        INGRESS_UNVERIFIED,
    };
}

pub mod webhook_refusal {
    pub use lucidos_core::ports::scheduler::{declared_refusals, StandingRefusal};
}
