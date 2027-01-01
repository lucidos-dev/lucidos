pub mod cut_fires;
pub mod plugin_updates;
pub mod push;
#[cfg(feature = "e2e-test-hooks")]
pub mod push_test_log;
mod skipped_slots;
#[cfg(test)]
mod tasks;
pub mod user_tasks;
pub mod webhook_ingress;
pub mod webhook_refusal;

pub use crate::ports::notifications;
pub use notifications::{Notification, NotificationStore, PresenceOutcome};
pub use push::{PushSubscription, PushSubscriptionStore};

pub mod cron_rules;
use cron_rules::TriggerCronExt;

use crate::core::{prefs, PreferenceStore};
use crate::engine::event_bus::{EventBus, LagReplay, ReplayScope};
use crate::engine::thread_events::{MessageOrigin, RetryOf, TriggerInvocation};
use crate::ports::notifications::{Tap, VapidKeys};
use crate::ports::scheduler::{
    trigger_registry_writer, BackupSealingKey, BlockedRunAllow, PluginUpdateCheckReport,
    SchedulerHandle, SchedulerService, TriggerCommandBlocked,
};
use crate::triggers::{
    replay_trigger_events, replay_trigger_group_events, TriggerConfig, TriggerEventRow,
    TriggerGroupEventRow, TriggerGroupProjection, TriggerRun,
};
use crate::SharedHost;
use lucidos_snapshot::core::backup::crypto::SealingKey;
use sqlx::PgPool;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_cron_scheduler::{Job, JobScheduler};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MISSED_TASK_GRACE_MINUTES: i64 = 60;

const STALE_DEVICE_DAYS: i64 = 30;

const ONE_OFF_DEVICE_DAYS: i32 = 7;

pub(crate) use crate::engine::trigger_context::trigger_id_to_uuid;

pub use crate::ports::scheduler::{trigger_dispatch, TriggerDispatch, ACTIVE_TASK_COUNT};

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct StoredTriggerCarrier {
    pub(crate) id: uuid::Uuid,
    pub(crate) sequence: i64,
    pub(crate) event_type: String,
    pub(crate) payload: serde_json::Value,
    pub(crate) thread_id: Option<uuid::Uuid>,
    pub(crate) trigger_chain_depth: Option<i32>,
    pub(crate) emitting_trigger_id: Option<String>,
}

pub(crate) fn stored_trigger_dispatch(row: &StoredTriggerCarrier) -> Option<TriggerDispatch> {
    use crate::core::event_subscription::{
        matchable_payload, validate_subscribable_event_type, SubscriptionSurface,
    };

    validate_subscribable_event_type(&row.event_type, SubscriptionSurface::Trigger).ok()?;
    Some(TriggerDispatch {
        event_type: row.event_type.clone(),
        payload: matchable_payload(&row.event_type, row.payload.clone(), row.thread_id),
        depth: row
            .trigger_chain_depth
            .and_then(|d| u32::try_from(d).ok())
            .unwrap_or(0),
        emitting_trigger_id: row.emitting_trigger_id.clone(),
        origin_thread_id: row.thread_id,
    })
}

pub(crate) async fn load_trigger_groups(
    pool: &PgPool,
) -> Result<TriggerGroupProjection, sqlx::Error> {
    let rows = sqlx::query_as::<
        _,
        (
            i64,
            String,
            serde_json::Value,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT sequence, event_type, payload, created FROM events
         WHERE aggregate = 'trigger_group'
         ORDER BY sequence ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(replay_trigger_group_events(
        rows.into_iter()
            .map(|(seq, event_type, payload, created)| TriggerGroupEventRow {
                seq,
                event_type,
                payload,
                created,
            })
            .collect(),
    ))
}

pub struct SchedulerManager {
    scheduler: JobScheduler,
    host: SharedHost,
    pool: PgPool,
    tracked_tasks: Arc<RwLock<HashMap<uuid::Uuid, TrackedTask>>>,
    // Shared with the event subscriber so preference changes can re-arm the backup.
    backup_runner: BackupRunner,
    startup_backup: Option<BackupSchedule>,
    trigger_configs: Arc<std::sync::RwLock<HashMap<String, TriggerConfig>>>,
    trigger_groups: Arc<std::sync::RwLock<TriggerGroupProjection>>,
}

impl SchedulerManager {
    /// INVARIANT: Create a new scheduler manager.
    /// `trigger_configs` is a shared Arc that the engine also holds, so both
    /// the scheduler and engine tools see the same in-memory trigger state.
    pub async fn new(
        host: SharedHost,
        pool: PgPool,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let scheduler = JobScheduler::new().await?;

        let trigger_configs = host.trigger_configs().clone();
        let trigger_groups = host.trigger_groups().clone();

        Ok(Self {
            scheduler,
            host,
            pool,
            tracked_tasks: Arc::new(RwLock::new(HashMap::new())),
            backup_runner: Arc::new(std::sync::Mutex::new(None)),
            startup_backup: None,
            trigger_configs,
            trigger_groups,
        })
    }

    pub async fn prepare_trigger_registry(
        &mut self,
        boot_stages: &mut lucidos_core::boot_report::BootStageTimer,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.register_system_tasks().await?;
        boot_stages.lap("system tasks");

        self.migrate_db_triggers_to_events().await?;
        boot_stages.lap("legacy trigger migration");

        self.replay_triggers_from_events().await?;
        boot_stages.lap("trigger replay");

        Ok(())
    }

    pub async fn finish_preparation(
        &mut self,
        boot_stages: &mut lucidos_core::boot_report::BootStageTimer,
    ) {
        cut_fires::settle_cut_trigger_fires(&self.host, &self.pool).await;
        boot_stages.sublap("cut fire settlement");

        // INVARIANT: Name any replayed schedule that can never fire. Create and update
        // reject those now, so these predate the guard. They keep their config and
        // stay registered (the runner exits cleanly), but would look healthy forever.
        self.warn_on_dead_schedules();

        {
            let ws = self.host.workspace_path().to_path_buf();
            let configs: Vec<crate::triggers::TriggerConfig> = self
                .trigger_configs
                .read()
                .unwrap()
                .values()
                .cloned()
                .collect();
            tokio::task::spawn_blocking(move || {
                crate::triggers::definition::ensure_trigger_toml_gitignored(&ws);
                crate::triggers::definition::rebuild_trigger_definitions(&ws, &configs);
            })
            .await
            .ok();
        }

        boot_stages.sublap("trigger definition rebuild");
        self.replay_trigger_groups_from_events().await;
        boot_stages.sublap("trigger group replay");

        self.migrate_stale_trigger_prompts().await;
        boot_stages.sublap("stale trigger prompts");
    }

    pub async fn start(
        &mut self,
        subscriber: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.scheduler.start().await?;
        self.register_triggers_from_configs().await?;
        self.start_prepared_backup();
        tokio::spawn(subscriber);
        log_legacy!("[Scheduler] Started");

        Ok(())
    }

    async fn register_system_tasks(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let tracked_tasks = self.tracked_tasks.clone();
        let host_health = self.host.clone();
        let trigger_configs = self.trigger_configs.clone();

        let health_job = Job::new_async("*/30 * * * * *", move |_uuid, _lock| {
            let tracked = tracked_tasks.clone();
            let host = host_health.clone();
            let configs = trigger_configs.clone();
            Box::pin(async move {
                check_task_health_and_restart(tracked, host, configs).await;
            })
        })?;

        let inbox_bus = self.host.event_bus().clone();
        self.scheduler
            .add(Job::new_async("0 0 * * * *", move |_uuid, _lock| {
                let bus = inbox_bus.clone();
                Box::pin(async move {
                    if let Err(error) = bus.expire_diagnostic_bundles().await {
                        crate::log!(
                            "[Diagnostics] inbox expiry failed: {}",
                            lucidos_diagnostic_log::private(error.to_string())
                        );
                    }
                })
            })?)
            .await?;
        self.scheduler.add(health_job).await?;
        log_legacy!("[Scheduler] Registered system task: task_health_monitor");

        // INVARIANT: Daily 03:00 UTC: disable push on devices not seen in 30 days. UTC
        // because `Job::new_async` schedules there, and a staleness sweep needs
        // no local hour (unlike the backup job below). Catches phantom
        // subscriptions left behind by PWA reinstalls whose Apple/Google
        // endpoint never returned 410 (so the per-fan-out 410 cleanup never ran).
        // Disable-not-delete: zero data loss, fully reversible from Settings, no
        // event spam beyond one DevicePushChanged per actually-flipped row.
        // The same tick removes one-off devices, which hold no push at all.
        let host_prune = self.host.clone();
        let pool_prune = self.pool.clone();
        let prune_job = Job::new_async("0 0 3 * * *", move |_uuid, _lock| {
            let host = host_prune.clone();
            let pool = pool_prune.clone();
            Box::pin(async move {
                prune_devices(&pool, host.event_bus()).await;
            })
        })?;
        self.scheduler.add(prune_job).await?;
        log_legacy!(
            "[Scheduler] Registered system task: prune_devices (daily 03:00 UTC, push off >{}d, one-off removed >{}d)",
            STALE_DEVICE_DAYS,
            ONE_OFF_DEVICE_DAYS
        );

        // INVARIANT: Also run once at startup so accumulated rows get caught right after
        // deploy without waiting for the first 03:00 tick. Awaited inline (not
        // spawned) so a shutdown mid-prune cannot emit Device* events into a
        // tearing-down EventBus. The work is bounded by the rows it matches.
        prune_devices(&self.pool, self.host.event_bus()).await;

        let pool_deliveries = self.pool.clone();
        let deliveries_job = Job::new_async("0 10 3 * * *", move |_uuid, _lock| {
            let pool = pool_deliveries.clone();
            Box::pin(async move {
                prune_webhook_deliveries(pool).await;
            })
        })?;
        self.scheduler.add(deliveries_job).await?;
        log_legacy!(
            "[Scheduler] Registered system task: prune_webhook_deliveries (daily 03:10 UTC)"
        );

        let host_plugin_updates = self.host.clone();
        let pool_plugin_updates = self.pool.clone();
        let plugin_update_job =
            Job::new_async(MARKETPLACE_UPDATE_CHECK_CRON, move |_uuid, _lock| {
                let host = host_plugin_updates.clone();
                let pool = pool_plugin_updates.clone();
                Box::pin(async move {
                    run_plugin_marketplace_update_check(host, pool, ScanCause::Routine).await;
                })
            })?;
        self.scheduler.add(plugin_update_job).await?;
        log_legacy!(
            "[Scheduler] Registered system task: plugin_marketplace_update_check ({})",
            MARKETPLACE_UPDATE_CHECK_CRON
        );

        let startup_host = self.host.clone();
        let startup_pool = self.pool.clone();
        tokio::spawn(async move {
            run_plugin_marketplace_update_check(startup_host, startup_pool, ScanCause::Routine)
                .await;
        });

        let host_ingress = self.host.clone();
        let pool_ingress = self.pool.clone();
        let ingress_job = Job::new_async(WEBHOOK_INGRESS_CRON, move |_uuid, _lock| {
            let host = host_ingress.clone();
            let pool = pool_ingress.clone();
            Box::pin(async move {
                run_webhook_ingress_check(host, pool).await;
            })
        })?;
        self.scheduler.add(ingress_job).await?;
        log_legacy!(
            "[Scheduler] Registered system task: webhook_ingress_check ({})",
            WEBHOOK_INGRESS_CRON
        );

        // INVARIANT: Read what each hook did with the deliveries that DID arrive. Its own
        // job rather than a step inside the ingress check, because that one
        // stops when no webhook is enabled. That is the very state a disabled
        // hook still taking deliveries is in.
        let host_refusal = self.host.clone();
        let pool_refusal = self.pool.clone();
        let refusal_job = Job::new_async(WEBHOOK_REFUSAL_CRON, move |_uuid, _lock| {
            let host = host_refusal.clone();
            let pool = pool_refusal.clone();
            Box::pin(async move {
                run_webhook_refusal_check(host, pool).await;
            })
        })?;
        self.scheduler.add(refusal_job).await?;
        log_legacy!(
            "[Scheduler] Registered system task: webhook_refusal_check ({})",
            WEBHOOK_REFUSAL_CRON
        );

        // INVARIANT: A sweep, not a timer per gate, so a restart loses no escalation.
        let host_gates = self.host.clone();
        let gate_cron = self.host.gate_escalation_cron();
        let gate_job = Job::new_async(gate_cron, move |_uuid, _lock| {
            let host = host_gates.clone();
            Box::pin(async move {
                host.escalate_overdue_gates().await;
            })
        })?;
        self.scheduler.add(gate_job).await?;
        log_legacy!(
            "[Scheduler] Registered system task: gate_escalation ({})",
            gate_cron
        );

        // INVARIANT: A sweep, not a timer per run: each attempt is an event, so a restart
        // loses none (`command_recheck`, `retry_parked_model_runs`).
        let host_recheck = self.host.clone();
        let recheck_job = Job::new_async(PARKED_COMMAND_RECHECK_CRON, move |_uuid, _lock| {
            let host = host_recheck.clone();
            Box::pin(async move {
                host.recheck_parked_commands().await;
                user_tasks::retry_parked_model_runs(&host).await;
            })
        })?;
        self.scheduler.add(recheck_job).await?;
        log_legacy!(
            "[Scheduler] Registered system task: parked_command_recheck ({})",
            PARKED_COMMAND_RECHECK_CRON
        );

        Ok(())
    }

    /// Migrate legacy `trigger_crons` table rows to event-sourced TriggerCreated events.
    /// Idempotent: skips if trigger events already exist or the table does not exist.
    /// After successful migration, drops the legacy table.
    ///
    /// Per-query errors propagate so a DB failure aborts startup loudly
    /// instead of leaving the legacy table in place with no events emitted.
    ///
    /// DEPRECATED: temporary measure registered in `docs/temporary-measures.md`
    /// under "Scheduler one-time startup migrations". Dead-on-arrival for newer
    /// installs without `trigger_crons`. Drop this function and its call site once
    /// telemetry confirms zero workspaces retain the legacy table. Keep the
    /// `ScheduledTrigger*` arms in `triggers/replay.rs` for historical replay.
    async fn migrate_db_triggers_to_events(
        &self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        async fn drop_legacy_trigger_crons(pool: &PgPool) {
            if let Err(e) = sqlx::query("DROP TABLE IF EXISTS trigger_crons")
                .execute(pool)
                .await
            {
                log_legacy!(
                    "[Scheduler] Failed to drop legacy trigger_crons table: {}",
                    e
                );
            }
        }

        use crate::ports::scheduler::trigger_writes::TriggerWrite;

        let table_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM information_schema.tables
                WHERE table_name = 'trigger_crons'
            )",
        )
        .fetch_one(&self.pool)
        .await?;

        if !table_exists {
            return Ok(());
        }

        let event_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE event_type = 'TriggerCreated' AND aggregate = 'trigger'"
        )
        .fetch_one(&self.pool)
        .await?;

        if event_count > 0 {
            drop_legacy_trigger_crons(&self.pool).await;
            return Ok(());
        }

        let rows = sqlx::query_as::<_, (uuid::Uuid, String, String, Option<serde_json::Value>, serde_json::Value, String, bool, Option<chrono::DateTime<chrono::Utc>>)>(
            "SELECT id, name, skill_id, args, cron_expressions, timezone, enabled, last_run FROM trigger_crons ORDER BY created_at ASC"
        )
        .fetch_all(&self.pool)
        .await?;

        if rows.is_empty() {
            drop_legacy_trigger_crons(&self.pool).await;
            return Ok(());
        }

        let count = rows.len();
        for (id, name, legacy_target, _args, cron_json, timezone, enabled, _last_run) in rows {
            let schedule = legacy_schedule(id, cron_json, |w| log_legacy!("{w}"));
            let trigger_id_str = id.to_string();
            let payload = serde_json::json!({
                "trigger_id": trigger_id_str,
                "name": name,
                "schedule": schedule,
                "timezone": timezone,
                "run": serde_json::to_value(TriggerRun::Intent { intent: format!("Run trigger {}", legacy_target) }).unwrap(),
            });

            trigger_registry_writer(self.host.as_ref())
                .write_or_log(
                    TriggerWrite::Created,
                    &trigger_id_str,
                    payload,
                    None,
                    "[Scheduler] (legacy migration)",
                )
                .await;

            if !enabled {
                trigger_registry_writer(self.host.as_ref())
                    .write_or_log(
                        TriggerWrite::Disabled,
                        &trigger_id_str,
                        serde_json::json!({ "trigger_id": trigger_id_str }),
                        None,
                        "[Scheduler] (legacy migration)",
                    )
                    .await;
            }
        }

        log_legacy!(
            "[Scheduler] Migrated {} trigger(s) from trigger_crons to events",
            count
        );

        drop_legacy_trigger_crons(&self.pool).await;
        Ok(())
    }

    /// INVARIANT: Replay trigger lifecycle events from the events table to rebuild in-memory state.
    ///
    /// A failed read aborts startup. Read as empty, it would run the session
    /// with no triggers and prune every `trigger.toml` in the rebuild after it.
    async fn replay_triggers_from_events(
        &self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let event_rows =
            sqlx::query_as::<_, TriggerEventRow>(crate::triggers::replay::TRIGGER_REPLAY_SQL)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| format!("Failed to replay trigger events: {e}"))?;

        let count = event_rows.len();
        let triggers = replay_trigger_events(event_rows);
        let active = triggers.values().filter(|t| !t.paused).count();

        let total = triggers.len();
        {
            let mut configs = self.trigger_configs.write().unwrap();
            *configs = triggers;
        }

        if count > 0 {
            log_legacy!(
                "[Scheduler] Replayed {} trigger events → {} triggers ({} active)",
                count,
                total,
                active
            );
        }
        Ok(())
    }

    async fn replay_trigger_groups_from_events(&self) {
        let groups = load_trigger_groups(&self.pool).await.unwrap_or_else(|e| {
            log_legacy!("[Scheduler] Failed to replay trigger_group events: {}", e);
            TriggerGroupProjection::default()
        });
        if !groups.is_empty() {
            log_legacy!(
                "[Scheduler] Replayed trigger_group events → {} groups",
                groups.len()
            );
        }
        self.trigger_groups.write().unwrap().merge(groups);
    }

    /// Migrate triggers whose prompt text is a stale placeholder like `"Run trigger ..."` or `"Run skill ..."`.
    ///
    /// The legacy DB migration set all trigger prompts to a placeholder which is
    /// meaningless. This replaces the text with actual prompt content by matching
    /// the trigger's display name to prompt file frontmatter names.
    ///
    /// Idempotent: only matches triggers whose text starts with `"Run skill "` or `"Run trigger "`.
    ///
    /// DEPRECATED: temporary measure registered in `docs/temporary-measures.md`
    /// under "Scheduler one-time startup migrations". Dead-on-arrival for newer
    /// installs without placeholder prompts. Drop together with
    /// `migrate_db_triggers_to_events` once telemetry confirms zero workspaces
    /// retain placeholder prompts.
    async fn migrate_stale_trigger_prompts(&self) {
        use crate::ports::scheduler::trigger_writes::TriggerWrite;

        let stale_configs: Vec<TriggerConfig> = {
            let configs = self.trigger_configs.read().unwrap();
            configs.values()
                .filter(|c| matches!(&c.run, TriggerRun::Intent { intent, .. } if intent.starts_with("Run skill ") || intent.starts_with("Run trigger ")))
                .cloned()
                .collect()
        };

        if stale_configs.is_empty() {
            return;
        }

        let workspace = self.host.workspace_path();
        let data_dir = workspace.join(crate::core::DATA_DIR);
        let access = crate::core::agent_sandbox::FileAccessCheck::for_workspace(workspace);
        let all_intents = crate::core::IntentStore::load_all(&access, &data_dir);
        let intents_by_name: HashMap<&str, &crate::core::intents::Intent> =
            all_intents.iter().map(|p| (p.name.as_str(), p)).collect();

        let mut updated = 0;
        for config in &stale_configs {
            let new_run = if let Some(intent) = intents_by_name.get(config.name.as_str()) {
                Some(TriggerRun::Intent {
                    intent: intent.content.clone(),
                })
            } else {
                find_matching_script(&data_dir, &config.name)
                    .map(|path| TriggerRun::Script { path })
            };

            if let Some(new_run) = new_run {
                let payload = serde_json::json!({
                    "trigger_id": config.id,
                    "run": serde_json::to_value(&new_run).unwrap(),
                });

                // INVARIANT: The chokepoint persists the event AND applies it to the
                // registry, which this migration needs doubly: it runs before
                // the subscriber starts, so nothing else would.
                if let Err(e) = trigger_registry_writer(self.host.as_ref())
                    .write(TriggerWrite::Updated, &config.id, payload.clone(), None)
                    .await
                {
                    log_legacy!(
                        "[Scheduler] Failed to emit TriggerUpdated for {}: {}",
                        config.id,
                        e
                    );
                    continue;
                }

                updated += 1;
                log_legacy!(
                    "[Scheduler] Fixed stale trigger prompt: {} ({})",
                    config.name,
                    config.id
                );
            } else {
                log_legacy!("[Scheduler] WARN: Trigger '{}' ({}) has stale prompt — no matching prompt or script found",
                    config.name, config.id);
            }
        }

        if updated > 0 {
            log_legacy!("[Scheduler] Migrated {} stale trigger prompt(s)", updated);
        }
    }

    fn warn_on_dead_schedules(&self) {
        let configs = self.trigger_configs.read().unwrap();
        for config in configs.values() {
            if let Some(problem) = config.schedule_error() {
                log_legacy!(
                    "[Scheduler] Trigger '{}' ({}) has a schedule that can never fire: {}. It stays registered but will not run until its cron is fixed.",
                    config.name,
                    config.id,
                    problem
                );
            }
        }
    }

    async fn register_triggers_from_configs(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let configs: Vec<TriggerConfig> = {
            let configs = self.trigger_configs.read().unwrap();
            configs
                .values()
                .filter(|t| !t.paused && !t.schedule.is_empty())
                .cloned()
                .collect()
        };

        for config in configs {
            self.register_trigger_from_config(&config).await?;
        }

        Ok(())
    }

    async fn register_trigger_from_config(
        &mut self,
        config: &TriggerConfig,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let task_id = trigger_id_to_uuid(&config.id);

        if self.tracked_tasks.read().await.contains_key(&task_id) {
            return Ok(());
        }

        register_and_track(
            config,
            &self.tracked_tasks,
            &self.host,
            &self.trigger_configs,
        )
        .await;

        log_legacy!(
            "[Scheduler] Registered trigger: {} ({} in {})",
            config.name,
            config.schedule.join(", "),
            config.timezone
        );

        Ok(())
    }

    /// Subscribe before publishing the router so events can buffer until start.
    pub fn trigger_event_subscriber(
        &self,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let (mut rx, lag_replay) =
            LagReplay::subscribe(self.host.event_bus(), ReplayScope::Workspace, None);
        let effects = bus_subscriber::EngineEffects {
            host: self.host.clone(),
            pool: self.pool.clone(),
            trigger_configs: self.trigger_configs.clone(),
            tracked_tasks: self.tracked_tasks.clone(),
            backup_runner: self.backup_runner.clone(),
        };
        let mut subscriber = bus_subscriber::BusSubscriber::new(
            effects,
            self.host.event_bus().clone(),
            self.trigger_configs.clone(),
            self.trigger_groups.clone(),
            lag_replay,
        );
        async move { while subscriber.step(rx.recv().await).await.is_continue() {} }
    }

    pub fn list_trigger_configs(&self) -> Vec<TriggerConfig> {
        let configs = self.trigger_configs.read().unwrap();
        configs.values().cloned().collect()
    }

    pub fn get_trigger_config(&self, id: &str) -> Option<TriggerConfig> {
        let configs = self.trigger_configs.read().unwrap();
        configs.get(id).cloned()
    }

    pub async fn prepare_backup_schedule(&mut self) {
        self.startup_backup = match read_backup_schedule(&self.host, &self.pool).await {
            Ok(settings) => settings,
            Err(e) => {
                log_legacy!("[Scheduler] Failed to load backup schedule: {}", e);
                None
            }
        };
    }

    fn start_prepared_backup(&mut self) {
        if let Some(settings) = self.startup_backup.take() {
            arm_backup_runner(
                &self.backup_runner,
                &self.host,
                settings,
                BackupArm::EngineStart,
            );
        }
    }

    /// INVARIANT: Set or clear the automatic backup schedule.
    ///
    /// `cron`: A 6-field cron expression (e.g., "0 0 3 * * *" for daily at 3am),
    ///         or `None` to disable.
    /// `provider`: The backup provider ID (e.g., "google_drive").
    /// `actor` is stamped on the `PreferencesChanged` events the store emits
    /// for the keys this writes. Those emits are load-bearing rather than
    /// cosmetic: the scheduler's own `PreferencesChanged` subscriber
    /// re-registers the backup cron from them, and the Settings page reloads on
    /// them. They used to be hand-rolled by the one HTTP caller, which left the
    /// next caller of this method silently un-announced.
    pub async fn set_backup_schedule(
        &mut self,
        cron: Option<&str>,
        provider: &str,
        actor: Option<crate::engine::thread_events::MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let schedule_key = prefs::BACKUP_SCHEDULE.key();
        let provider_key = prefs::BACKUP_PROVIDER.key();

        match cron {
            Some(expr) => {
                let cron = crate::scheduler::cron_rules::parse_standard_cron(expr)
                    .map_err(|e| format!("Invalid cron expression '{}': {}", expr, e))?;

                let bus = self.host.event_bus();
                PreferenceStore::set(&self.pool, bus, schedule_key, expr, actor.clone()).await?;
                PreferenceStore::set(&self.pool, bus, provider_key, provider, actor).await?;

                arm_backup_runner(
                    &self.backup_runner,
                    &self.host,
                    BackupSchedule {
                        cron,
                        tz: backup_timezone(&self.host).await,
                        provider: provider.to_owned(),
                    },
                    BackupArm::Reload,
                );
            }
            None => {
                // INVARIANT: Disable schedule, but keep writing PROVIDER. It is the
                // configured destination that the Backup page reads back, independent of
                // the cron. Skipping it leaves the destination unwritable when backups
                // are manual-only.
                let bus = self.host.event_bus();
                PreferenceStore::set(&self.pool, bus, schedule_key, "off", actor.clone()).await?;
                PreferenceStore::set(&self.pool, bus, provider_key, provider, actor).await?;
                stop_backup_runner(&self.backup_runner);
                log_legacy!("[Scheduler] Backup schedule disabled");
            }
        }

        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        log_legacy!("[Scheduler] Shutting down...");

        self.host.mark_shutting_down();
        stop_backup_runner(&self.backup_runner);

        let active = ACTIVE_TASK_COUNT.load(Ordering::Relaxed);
        if active > 0 {
            {
                let tracked = self.tracked_tasks.read().await;
                let running: Vec<_> = tracked
                    .values()
                    .filter(|t| !t.handle.is_finished())
                    .map(|t| t.task_name.as_str())
                    .collect();
                log_legacy!(
                    "[Scheduler] {} task(s) still executing ({}), waiting for completion...",
                    active,
                    running.join(", ")
                );
            }
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                if ACTIVE_TASK_COUNT.load(Ordering::Relaxed) == 0 {
                    log_legacy!("[Scheduler] All in-flight tasks completed");
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    let remaining = ACTIVE_TASK_COUNT.load(Ordering::Relaxed);
                    log_legacy!(
                        "[Scheduler] Timeout waiting for {} task(s), aborting",
                        remaining
                    );
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }

        {
            let mut tracked = self.tracked_tasks.write().await;
            for (_, task) in tracked.drain() {
                task.handle.abort();
            }
        }

        self.scheduler.shutdown().await?;
        log_legacy!("[Scheduler] Shutdown complete");
        Ok(())
    }
}

/// Every minute, so a re-check runs within a minute of falling due.
const PARKED_COMMAND_RECHECK_CRON: &str = "0 * * * * *";

/// `SchedulerHandle` wrapper over an `Arc<tokio::sync::Mutex<SchedulerManager>>`.
pub struct MutexSchedulerHandle {
    manager: Arc<tokio::sync::Mutex<SchedulerManager>>,
}

impl MutexSchedulerHandle {
    pub fn new(manager: Arc<tokio::sync::Mutex<SchedulerManager>>) -> Arc<Self> {
        Arc::new(Self { manager })
    }
}

#[async_trait::async_trait]
impl SchedulerHandle for MutexSchedulerHandle {
    async fn list_trigger_configs(&self) -> Vec<TriggerConfig> {
        self.manager.lock().await.list_trigger_configs()
    }

    async fn get_trigger_config(&self, id: &str) -> Option<TriggerConfig> {
        self.manager.lock().await.get_trigger_config(id)
    }

    async fn set_backup_schedule(
        &self,
        cron_expression: Option<&str>,
        provider: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.manager
            .lock()
            .await
            .set_backup_schedule(cron_expression, provider, actor)
            .await
    }

    async fn shutdown(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.manager.lock().await.shutdown().await
    }
}

/// Concrete `SchedulerService` backed by a `SharedHost`, registered onto
/// `LucidosEngine` at boot by `lucidos-engine-bin`.
pub struct SchedulerServiceImpl {
    host: SharedHost,
}

impl SchedulerServiceImpl {
    pub fn new(host: SharedHost) -> Arc<Self> {
        Arc::new(Self { host })
    }
}

#[async_trait::async_trait]
impl SchedulerService for SchedulerServiceImpl {
    fn send_push_to_all(&self, title: &str, body: &str, notification_id: Option<Uuid>) {
        push::send_push_to_all(&self.host, title, body, notification_id);
    }

    fn send_push_to_all_with_app(
        &self,
        title: &str,
        body: &str,
        notification_id: Option<Uuid>,
        app_id: Option<&str>,
        link_thread_id: Option<Uuid>,
        link_event_id: Option<Uuid>,
        tap: Tap,
    ) {
        push::send_push_to_all_with_app(
            &self.host,
            title,
            body,
            notification_id,
            app_id,
            link_thread_id,
            link_event_id,
            tap,
        );
    }

    async fn send_user_only_push(
        &self,
        notification_id: Uuid,
        thread_id: Uuid,
        event_id: Option<Uuid>,
        title: &str,
        body: &str,
        tap: Tap,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        push::send_user_only_push(
            &self.host,
            title,
            body,
            notification_id,
            thread_id,
            event_id,
            tap,
        )
        .await
    }

    async fn get_or_create_vapid_keys(
        &self,
        pool: &PgPool,
    ) -> Result<VapidKeys, Box<dyn std::error::Error + Send + Sync>> {
        push::get_or_create_vapid_keys(pool).await
    }

    async fn execute_user_task(
        &self,
        pool: &PgPool,
        config: &TriggerConfig,
        invocation: TriggerInvocation,
        event_payload: Option<&serde_json::Value>,
        queue_entry_id: Uuid,
        retry_of: Option<RetryOf>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        user_tasks::execute_user_task(
            self.host.clone(),
            pool,
            config,
            invocation,
            event_payload,
            queue_entry_id,
            retry_of,
        )
        .await
    }

    async fn park_blocked_run(
        &self,
        blocked: &mut TriggerCommandBlocked,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        user_tasks::park_blocked_run(&self.host, blocked).await
    }

    async fn park_failed_model_run(
        &self,
        failure: &crate::ports::scheduler::TriggerModelFailure,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        user_tasks::park_failed_model_run(&self.host, failure).await
    }

    async fn allow_blocked_run(
        &self,
        allow: BlockedRunAllow<'_>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        user_tasks::allow_blocked_run(&self.host, allow, actor).await
    }

    async fn notify_trigger_grants_cleared(&self, config: &TriggerConfig) {
        user_tasks::notify_trigger_grants_cleared(&self.host, config).await;
    }

    async fn notify_resumed_trigger_failure(
        &self,
        config: &TriggerConfig,
        error: &(dyn std::error::Error + Send + Sync + 'static),
    ) {
        if let Some(blocked) = error
            .downcast_ref::<TriggerCommandBlocked>()
            .filter(|blocked| blocked.judge_failure.is_some())
        {
            user_tasks::notify_blocked_trigger_failure(&self.host, config, blocked).await;
        }
    }

    async fn run_backup(
        &self,
        guard: BackupGuard,
        pool: &PgPool,
        workspace: &Path,
        database_url: &str,
        key: BackupSealingKey,
        provider_id: &str,
    ) {
        let key = match parse_backup_sealing_key(key) {
            Ok(key) => key,
            Err(e) => {
                log_legacy!(
                    "[Backup] Invalid backup recipient passed to scheduler: {}",
                    e
                );
                return;
            }
        };
        let provider = match lucidos_snapshot::core::backup::get_provider(
            provider_id,
            pool,
            backup::scheduler_backup_oauth(),
        ) {
            Ok(provider) => provider,
            Err(e) => {
                log_legacy!("[Backup] Unknown backup provider '{}': {}", provider_id, e);
                return;
            }
        };
        backup::run_backup(
            guard,
            &self.host,
            pool,
            workspace,
            database_url,
            key,
            provider.as_ref(),
        )
        .await;
    }

    async fn run_plugin_marketplace_update_check(
        &self,
        pool: PgPool,
        cause: ScanCause,
    ) -> PluginUpdateCheckReport {
        plugin_updates::run_plugin_marketplace_update_check(self.host.clone(), pool, cause).await
    }
}

fn parse_backup_sealing_key(
    key: BackupSealingKey,
) -> Result<SealingKey, Box<dyn std::error::Error + Send + Sync>> {
    match key {
        BackupSealingKey::Recipient(text) => Ok(SealingKey::Recipient(text.parse()?)),
        BackupSealingKey::Legacy(secret) => Ok(SealingKey::Legacy(secret)),
    }
}

#[derive(Clone, PartialEq)]
struct BackupSchedule {
    cron: cron::Schedule,
    tz: chrono_tz::Tz,
    provider: String,
}

struct RunningBackup {
    settings: BackupSchedule,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

type BackupRunner = Arc<std::sync::Mutex<Option<RunningBackup>>>;

async fn backup_timezone(host: &SharedHost) -> chrono_tz::Tz {
    let tz = host.user_timezone().await;
    if tz.is_empty() {
        return chrono_tz::UTC;
    }
    tz.parse().unwrap_or_else(|_| {
        log_legacy!(
            "[Scheduler] Invalid timezone '{}' for backup schedule, using UTC",
            tz
        );
        chrono_tz::UTC
    })
}

/// INVARIANT: The next UTC instant `schedule` fires at in `tz`, strictly after `after`.
///
/// Pure, which is the point: it takes the clock as an argument, so the DST
/// behaviour is assertable without waiting six months. `chrono_tz` resolves the
/// local time against the zone's rules at that date, so a 03:00 backup stays at
/// 03:00 across a change of offset.
///
/// A `FixedOffset` cannot do that. `tokio_cron_scheduler::Job::new_async_tz`
/// freezes one at registration, and an engine started in winter then ran every
/// nightly backup an hour off from the last Sunday in March.
fn next_backup_fire(
    schedule: &cron::Schedule,
    tz: chrono_tz::Tz,
    after: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    crate::scheduler::cron_rules::next_occurrences_after(
        std::slice::from_ref(schedule),
        tz,
        after,
        1,
    )
    .into_iter()
    .next()
    .map(|t| t.with_timezone(&chrono::Utc))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackupArm {
    EngineStart,
    Reload,
}

impl BackupArm {
    fn catches_up(self) -> bool {
        matches!(self, Self::EngineStart)
    }
}

/// INVARIANT: Whether engine start owes one backup for slots that passed while it was down.
///
/// A due slot after the floor means one backup, however many slots passed.
/// With no floor there is nothing to measure from. A restore bounds it, so the
/// rewound history never uploads the restored state over a newer backup.
fn backup_catch_up_due(
    schedule: &cron::Schedule,
    tz: chrono_tz::Tz,
    floor: backup::BackupCatchUpFloor,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Some(floor) = floor.floor() else {
        return false;
    };
    next_backup_fire(schedule, tz, floor).is_some_and(|slot| slot <= now)
}

async fn catch_up_missed_backup(
    host: &SharedHost,
    schedule: &cron::Schedule,
    tz: chrono_tz::Tz,
    provider_id: &str,
    cancel: &CancellationToken,
) {
    let floor = match backup::load_backup_catch_up_floor(host.pool()).await {
        Ok(floor) => floor,
        Err(e) => {
            log_legacy!(
                "[Scheduler] Could not read the backup catch-up floor: {}",
                e
            );
            return;
        }
    };
    if !backup_catch_up_due(schedule, tz, floor, chrono::Utc::now()) {
        return;
    }
    log_legacy!(
        "[Scheduler] A scheduled backup passed while Lucidos was not running, running it now"
    );
    run_scheduled_backup(host.clone(), provider_id.to_string(), cancel).await;
}

/// INVARIANT: Run the scheduled backup on `cron_expr`, resolving each fire through `tz` at
/// the moment it is computed.
///
/// The idiom is `task_runner::run_task_loop`'s, deliberately: short polls rather
/// than one long sleep, because a monotonic timer does not advance across macOS
/// system sleep. Exits once engine shutdown begins or on `cancel`, whichever
/// comes first. An engine-start `arm` first runs one backup for any slot missed
/// while the engine was down.
async fn run_backup_loop(
    host: SharedHost,
    schedule: cron::Schedule,
    tz: chrono_tz::Tz,
    provider_id: String,
    cancel: CancellationToken,
    arm: BackupArm,
) {
    const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
    if arm.catches_up() {
        catch_up_missed_backup(&host, &schedule, tz, &provider_id, &cancel).await;
    }
    loop {
        if host.is_shutting_down() || cancel.is_cancelled() {
            return;
        }
        let Some(next) = next_backup_fire(&schedule, tz, chrono::Utc::now()) else {
            log_legacy!("[Scheduler] Backup schedule has no further occurrences, stopping");
            return;
        };
        loop {
            if host.is_shutting_down() {
                return;
            }
            let now = chrono::Utc::now();
            if now >= next {
                break;
            }
            let remaining = (next - now)
                .to_std()
                .unwrap_or(std::time::Duration::from_secs(1));
            tokio::select! {
                _ = tokio::time::sleep(remaining.min(POLL_INTERVAL)) => {}
                _ = cancel.cancelled() => return,
            }
        }
        run_scheduled_backup(host.clone(), provider_id.clone(), &cancel).await;
    }
}

fn arm_backup_runner(
    backup_runner: &BackupRunner,
    host: &SharedHost,
    settings: BackupSchedule,
    arm: BackupArm,
) {
    let mut slot = backup_runner.lock().unwrap();
    // INVARIANT: A buffered preference event can describe the schedule we
    // already armed. Keep its runner so it can finish the startup catch-up.
    if slot
        .as_ref()
        .is_some_and(|running| running.settings == settings && !running.task.is_finished())
    {
        return;
    }
    if let Some(prev) = slot.take() {
        prev.cancel.cancel();
        log_legacy!("[Scheduler] Stopped backup runner");
    }
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_backup_loop(
        host.clone(),
        settings.cron.clone(),
        settings.tz,
        settings.provider.clone(),
        cancel.clone(),
        arm,
    ));
    log_legacy!(
        "[Scheduler] Armed backup runner: {} (provider: {}, tz: {})",
        settings.cron,
        settings.provider,
        settings.tz
    );
    *slot = Some(RunningBackup {
        settings,
        cancel,
        task,
    });
}

fn stop_backup_runner(backup_runner: &BackupRunner) {
    let prev = backup_runner.lock().unwrap().take();
    if let Some(prev) = prev {
        prev.cancel.cancel();
        log_legacy!("[Scheduler] Stopped backup runner");
    }
}

async fn read_backup_schedule(
    host: &SharedHost,
    pool: &PgPool,
) -> Result<Option<BackupSchedule>, String> {
    use lucidos_snapshot::core::backup::is_schedule_active;

    let read_schedule = prefs::BACKUP_SCHEDULE.try_stored(pool).await;
    if let Err(e) = &read_schedule {
        log_legacy!(
            "[Scheduler] Could not read {}, treating the backup schedule as \
             disabled for this reload: {}",
            prefs::BACKUP_SCHEDULE.key(),
            e
        );
    }
    let cron = match read_schedule {
        Ok(Some(c)) if is_schedule_active(&c) => c,
        _ => return Ok(None),
    };
    let read_provider = prefs::BACKUP_PROVIDER.try_stored(pool).await;
    if let Err(e) = &read_provider {
        log_legacy!(
            "[Scheduler] Could not read {}, so the backup runner stays disarmed \
             for this reload: {}",
            prefs::BACKUP_PROVIDER.key(),
            e
        );
    }
    let provider = match read_provider {
        Ok(Some(p)) if !p.is_empty() => p,
        _ => return Ok(None),
    };
    let cron = crate::scheduler::cron_rules::parse_standard_cron(&cron)?;
    Ok(Some(BackupSchedule {
        cron,
        tz: backup_timezone(host).await,
        provider,
    }))
}

async fn reload_backup_schedule(
    backup_runner: &BackupRunner,
    host: &SharedHost,
    pool: &PgPool,
    arm: BackupArm,
) {
    match read_backup_schedule(host, pool).await {
        Ok(Some(settings)) => arm_backup_runner(backup_runner, host, settings, arm),
        Ok(None) => stop_backup_runner(backup_runner),
        Err(e) => log_legacy!("[Scheduler] Failed to reload backup schedule: {}", e),
    }
}

mod bus_subscriber;
mod task_runner;
#[doc(hidden)]
pub use task_runner::{
    assert_snapshot_catch_up_excluded, cancel_tracked_task, fire_scheduled_slot, SlotEnd,
    TrackedTask,
};
use task_runner::{check_task_health_and_restart, register_and_track};

mod backup;
#[cfg(any(test, feature = "test-support"))]
pub use backup::progress_sender;
use backup::run_scheduled_backup;
use plugin_updates::{
    run_plugin_marketplace_update_check, ScanCause, MARKETPLACE_UPDATE_CHECK_CRON,
};
use webhook_ingress::{run_webhook_ingress_check, WEBHOOK_INGRESS_CRON};
use webhook_refusal::{run_webhook_refusal_check, WEBHOOK_REFUSAL_CRON};
pub use {backup::backups_not_set_up_message, backup::run_backup, backup::BackupGuard};

/// INVARIANT: Drop webhook delivery records nothing can still be deduping against.
///
/// The ledger's horizon IS the largest window a hook may configure, so a row
/// this deletes cannot still be deciding a duplicate. Silent by design: the
/// table is a nonce ledger, and expiring a row is not a state change anyone
/// made.
pub(crate) async fn prune_webhook_deliveries(pool: PgPool) {
    match crate::core::DeliveryLedger::prune(&pool).await {
        Ok(0) => {}
        Ok(gone) => log_legacy!(
            "[Scheduler] Pruned {} expired webhook delivery record(s)",
            gone
        ),
        Err(e) => log_legacy!("[Scheduler] prune_webhook_deliveries failed: {}", e),
    }
}

/// INVARIANT: The daily device sweep: one-off devices removed, then push off on stale
/// devices. Order matters: removal reads the push flag, so it must see the flag
/// as the day began, never one this sweep just turned off.
async fn prune_devices(pool: &PgPool, event_bus: &EventBus) {
    remove_one_off_devices(pool, event_bus, ONE_OFF_DEVICE_DAYS).await;
    disable_push_on_stale_devices(pool, event_bus, STALE_DEVICE_DAYS).await;
}

async fn remove_one_off_devices(pool: &PgPool, event_bus: &EventBus, older_than_days: i32) {
    match crate::core::DeviceStore::remove_one_off(pool, event_bus, older_than_days).await {
        Ok(removed) if removed.is_empty() => {}
        Ok(removed) => log_legacy!(
            "[Scheduler] Removed {} one-off device(s) (>{}d)",
            removed.len(),
            older_than_days
        ),
        Err(e) => log_legacy!("[Scheduler] remove_one_off_devices failed: {}", e),
    }
}

async fn disable_push_on_stale_devices(pool: &PgPool, event_bus: &EventBus, cutoff_days: i64) {
    let stale = match crate::core::DeviceStore::list_stale_push_enabled(pool, cutoff_days).await {
        Ok(ids) => ids,
        Err(e) => {
            log_legacy!(
                "[Scheduler] disable_push_on_stale_devices: list failed: {}",
                e
            );
            return;
        }
    };
    if stale.is_empty() {
        return;
    }
    log_legacy!(
        "[Scheduler] Disabling push on {} stale device(s) (>{}d)",
        stale.len(),
        cutoff_days
    );

    for device_id in stale {
        match crate::core::DeviceStore::set_push_enabled(pool, event_bus, &device_id, false, None)
            .await
        {
            Ok(true) => {}
            Ok(false) => {}
            Err(e) => {
                log_legacy!("[Scheduler] set_push_enabled({}) failed: {}", device_id, e);
            }
        }
    }
}

fn legacy_schedule(
    trigger_id: uuid::Uuid,
    cron_json: serde_json::Value,
    warn: impl FnOnce(String),
) -> Vec<String> {
    match serde_json::from_value(cron_json.clone()) {
        Ok(schedule) => schedule,
        Err(e) => {
            warn(format!(
                "[Scheduler] (legacy migration) trigger {trigger_id} has an unreadable \
                 cron_expressions value {cron_json}: {e}. Migrating it with an empty schedule."
            ));
            Vec::new()
        }
    }
}

fn find_matching_script(data_dir: &std::path::Path, trigger_name: &str) -> Option<String> {
    let name_lower = trigger_name.to_lowercase();
    for (subdir, prefix) in &[("triggers", "triggers"), ("apps", "apps")] {
        let search_dir = data_dir.join(subdir);
        if let Ok(entries) = std::fs::read_dir(&search_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !path.join("scripts").join("run.py").exists() {
                    continue;
                }
                let dir_keywords: Vec<&str> =
                    dir_name.split('-').filter(|kw| !kw.is_empty()).collect();
                if !dir_keywords.is_empty() && dir_keywords.iter().all(|kw| name_lower.contains(kw))
                {
                    return Some(format!("{}/{}/scripts/run.py", prefix, dir_name));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::engine::event_bus::{BusEvent, EmittedEvent, SystemEvent};
    use crate::engine::thread_events::{EventMeta, ThreadEvent};

    #[test]
    fn a_corrupt_legacy_cron_warns_and_falls_back_to_an_empty_schedule() {
        let id = uuid::Uuid::new_v4();
        let corrupt = serde_json::json!({ "not": "a list" });
        let mut warnings = Vec::new();

        let schedule = legacy_schedule(id, corrupt, |w| warnings.push(w));

        assert!(schedule.is_empty());
        assert_eq!(warnings.len(), 1, "exactly one warning: {warnings:?}");
        assert!(warnings[0].contains(&id.to_string()), "{}", warnings[0]);
        assert!(
            warnings[0].contains(r#"{"not":"a list"}"#),
            "{}",
            warnings[0]
        );
    }

    #[test]
    fn a_valid_legacy_cron_parses_without_a_warning() {
        let mut warnings = Vec::new();

        let schedule = legacy_schedule(
            uuid::Uuid::new_v4(),
            serde_json::json!(["0 0 8 * * *"]),
            |w| warnings.push(w),
        );

        assert_eq!(schedule, vec!["0 0 8 * * *".to_string()]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    fn emitted(typed: BusEvent, depth: u32) -> EmittedEvent {
        EmittedEvent {
            event_id: uuid::Uuid::new_v4(),
            seq: Some(1),
            created: chrono::Utc::now(),
            typed,
            aggregate: None,
            depth,
            emitting_trigger_id: None,
        }
    }

    fn thread_frame(thread_id: uuid::Uuid, event: ThreadEvent, depth: u32) -> EmittedEvent {
        emitted(
            BusEvent::Thread {
                thread_id,
                event,
                meta: EventMeta::NONE,
            },
            depth,
        )
    }

    fn response_generated() -> ThreadEvent {
        ThreadEvent::ResponseGenerated {
            text: "done".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        }
    }

    #[test]
    fn a_thread_event_dispatches_at_the_emitting_runs_depth() {
        let thread_id = uuid::Uuid::new_v4();
        let dispatch = trigger_dispatch(&thread_frame(thread_id, response_generated(), 2))
            .expect("a lifecycle event is a trigger carrier");

        assert_eq!(dispatch.depth, 2, "the fire's depth, not zero");
        assert_eq!(dispatch.event_type, "ResponseGenerated");
        assert_eq!(dispatch.origin_thread_id, Some(thread_id));
        assert_eq!(
            dispatch.payload.get("thread_id").and_then(|v| v.as_str()),
            Some(thread_id.to_string().as_str()),
            "the matchable payload carries thread_id, which is what makes it \
             a usable on_event filter"
        );
    }

    #[test]
    fn a_condition_on_meta_gives_the_same_verdict_live_and_stored() {
        use crate::core::event_subscription::{matchable_payload, EventSubscription};
        use crate::engine::thread_events::EventChannel;

        let thread_id = uuid::Uuid::new_v4();
        let meta = EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        };
        let event = response_generated();
        let stored =
            matchable_payload(event.event_type(), event.to_payload(&meta), Some(thread_id));
        let live = trigger_dispatch(&emitted(
            BusEvent::Thread {
                thread_id,
                event,
                meta,
            },
            0,
        ))
        .expect("a lifecycle event is a trigger carrier")
        .payload;

        let on_coding_agent = EventSubscription {
            event_type: "ResponseGenerated".into(),
            condition: Some(serde_json::json!({"channel": "claude_code"})),
        };
        assert!(on_coding_agent.matches("ResponseGenerated", &stored));
        assert!(
            on_coding_agent.matches("ResponseGenerated", &live),
            "the live frame must match what its stored row matches"
        );
        assert_eq!(live, stored);
    }

    #[test]
    fn an_ordinary_turn_dispatches_at_zero() {
        let dispatch =
            trigger_dispatch(&thread_frame(uuid::Uuid::new_v4(), response_generated(), 0))
                .expect("a lifecycle event is a trigger carrier");
        assert_eq!(dispatch.depth, 0);
    }

    #[test]
    fn per_token_streaming_never_reaches_the_matcher() {
        assert_eq!(
            trigger_dispatch(&thread_frame(
                uuid::Uuid::new_v4(),
                ThreadEvent::TextStreamed { text: "tok".into() },
                0,
            )),
            None,
            "the blocklist still gates the thread carrier"
        );
    }

    #[test]
    fn a_side_question_never_reaches_the_matcher() {
        for event in crate::test_support::every_side_question_event() {
            let name = event.event_type();
            assert_eq!(
                trigger_dispatch(&thread_frame(uuid::Uuid::new_v4(), event, 0)),
                None,
                "{name} reached the trigger matcher"
            );
        }
    }

    #[test]
    fn a_domain_event_dispatches_at_its_own_variants_depth() {
        let frame = emitted(
            BusEvent::System(SystemEvent::DomainEvent {
                event_type: "BuildObserved".into(),
                payload: serde_json::json!({"summary": "green"}),
                depth: 1,
                transient: false,
                actor: None,
            }),
            0,
        );
        let dispatch = trigger_dispatch(&frame).expect("a domain event is a trigger carrier");
        assert_eq!(dispatch.depth, 1);
        assert_eq!(dispatch.event_type, "BuildObserved");
        assert_eq!(
            dispatch.origin_thread_id, None,
            "a domain event belongs to no thread"
        );
    }

    #[test]
    fn a_domain_event_dispatches_the_same_payload_the_wait_matcher_sees() {
        use crate::core::event_subscription::matchable_system_payload;
        use crate::engine::thread_events::MessageOrigin;

        let se = SystemEvent::DomainEvent {
            event_type: "BuildObserved".into(),
            payload: serde_json::json!({"summary": "green"}),
            depth: 0,
            transient: false,
            actor: Some(MessageOrigin::Device {
                device_id: "device-1".into(),
            }),
        };
        let dispatch = trigger_dispatch(&emitted(BusEvent::System(se.clone()), 0))
            .expect("a domain event is a trigger carrier");

        assert_eq!(
            dispatch.payload,
            matchable_system_payload(&se),
            "the trigger matcher reads the stored payload, the same one the \
             event-wait dispatcher offers"
        );
        assert!(
            dispatch.payload.get("actor").is_some(),
            "the actor the emit recorded is matchable: {}",
            dispatch.payload
        );
    }

    #[test]
    fn a_persisted_system_event_is_a_carrier() {
        let now = chrono::Utc::now();
        let frame = emitted(
            BusEvent::System(SystemEvent::BackupCompleted {
                filename: "lucidos-backup-2026.tar.zst".into(),
                size_bytes: 42,
                started_at: now,
                finished_at: now,
            }),
            0,
        );
        let dispatch = trigger_dispatch(&frame).expect("a persisted frame is a trigger carrier");
        assert_eq!(dispatch.event_type, "BackupCompleted");
        assert_eq!(
            dispatch.payload.get("filename").and_then(|v| v.as_str()),
            Some("lucidos-backup-2026.tar.zst"),
            "the adjacent-tag envelope is flattened, so a condition names the \
             event's own field"
        );
        assert_eq!(
            dispatch.origin_thread_id, None,
            "a system frame belongs to no thread"
        );
    }

    #[test]
    fn a_persisted_system_event_dispatches_at_the_emitting_runs_depth() {
        let frame = emitted(
            BusEvent::System(SystemEvent::TriggerExecuted {
                trigger_id: "t-1".into(),
                payload: serde_json::json!({}),
            }),
            2,
        );
        let dispatch = trigger_dispatch(&frame).expect("TriggerExecuted is persisted");
        assert_eq!(dispatch.depth, 2, "the fire's depth, not zero");
    }

    #[test]
    fn every_carrier_reports_the_trigger_whose_fire_emitted_it() {
        let carriers = [
            thread_frame(uuid::Uuid::new_v4(), response_generated(), 0),
            emitted(
                BusEvent::System(SystemEvent::DomainEvent {
                    event_type: "BuildObserved".into(),
                    payload: serde_json::json!({}),
                    depth: 0,
                    transient: false,
                    actor: None,
                }),
                0,
            ),
            emitted(
                BusEvent::System(SystemEvent::TriggerExecuted {
                    trigger_id: "t-1".into(),
                    payload: serde_json::json!({}),
                }),
                0,
            ),
        ];

        for mut frame in carriers {
            frame.emitting_trigger_id = Some("t-1".into());
            let dispatch = trigger_dispatch(&frame).expect("a trigger carrier");
            assert_eq!(
                dispatch.emitting_trigger_id.as_deref(),
                Some("t-1"),
                "the {} carrier dropped the emitter",
                dispatch.event_type
            );
        }
    }

    #[test]
    fn a_transient_system_event_is_not_a_carrier() {
        let frame = emitted(
            BusEvent::System(SystemEvent::BackupProgress {
                phase: "archiving".into(),
                progress: 1,
                total: 3,
            }),
            0,
        );
        assert_eq!(
            trigger_dispatch(&frame),
            None,
            "a transient frame writes no row, so neither matcher may see it"
        );
    }

    fn catch_up_due(last_completed_start: Option<&str>, schedule_written: Option<&str>) -> bool {
        catch_up_due_after_restore(last_completed_start, schedule_written, None)
    }

    fn catch_up_due_after_restore(
        last_completed_start: Option<&str>,
        schedule_written: Option<&str>,
        restored_at: Option<&str>,
    ) -> bool {
        let schedule = crate::scheduler::cron_rules::parse_standard_cron("0 0 3 * * *")
            .expect("the Daily (03:00) preset parses");
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .expect("a literal timestamp")
                .with_timezone(&chrono::Utc)
        };
        backup_catch_up_due(
            &schedule,
            chrono_tz::Europe::Oslo,
            backup::BackupCatchUpFloor {
                last_completed_start: last_completed_start.map(at),
                schedule_written: schedule_written.map(at),
                restored_at: restored_at.map(at),
            },
            at("2026-11-03T08:00:00Z"),
        )
    }

    const WRITTEN_LONG_AGO: Option<&str> = Some("2026-09-01T10:00:00Z");

    #[test]
    fn a_night_the_engine_was_down_owes_one_backup() {
        assert!(catch_up_due(Some("2026-11-02T02:00:01Z"), WRITTEN_LONG_AGO));
        assert!(catch_up_due(Some("2026-10-31T02:00:01Z"), WRITTEN_LONG_AGO));
    }

    #[test]
    fn a_backup_after_the_slot_owes_nothing() {
        assert!(!catch_up_due(
            Some("2026-11-03T02:00:00Z"),
            WRITTEN_LONG_AGO
        ));
        assert!(!catch_up_due(
            Some("2026-11-03T07:30:00Z"),
            WRITTEN_LONG_AGO
        ));
    }

    #[test]
    fn a_schedule_set_after_the_slot_owes_nothing() {
        assert!(!catch_up_due(
            Some("2026-10-20T02:00:01Z"),
            Some("2026-11-03T07:00:00Z")
        ));
    }

    #[test]
    fn a_restore_after_the_slot_owes_nothing() {
        assert!(!catch_up_due_after_restore(
            Some("2026-11-01T02:00:01Z"),
            WRITTEN_LONG_AGO,
            Some("2026-11-03T07:00:00Z")
        ));
        assert!(catch_up_due_after_restore(
            Some("2026-11-01T02:00:01Z"),
            WRITTEN_LONG_AGO,
            Some("2026-11-02T07:00:00Z")
        ));
    }

    #[test]
    fn a_workspace_that_never_backed_up_counts_from_the_schedule_write() {
        assert!(catch_up_due(None, WRITTEN_LONG_AGO));
        assert!(!catch_up_due(None, Some("2026-11-03T07:00:00Z")));
        assert!(!catch_up_due(None, None), "nothing to measure from");
    }

    struct StubBackupHost {
        pool: PgPool,
        event_bus: EventBus,
        workspace_path: std::path::PathBuf,
        trigger_configs: Arc<std::sync::RwLock<HashMap<String, TriggerConfig>>>,
        trigger_groups: Arc<std::sync::RwLock<TriggerGroupProjection>>,
        trigger_write_lock: tokio::sync::Mutex<()>,
        trigger_group_write_lock: tokio::sync::Mutex<()>,
        archive_job_slot: lucidos_snapshot::core::snapshot::ArchiveJobSlot,
    }

    struct StubPermissions;
    impl crate::ports::scheduler::TriggerPermissionBridge for StubPermissions {
        fn one_line(&self, title: &str) -> String {
            title.to_string()
        }
        fn menu_options(
            &self,
            _action: crate::engine::thread_events::permission::Action,
            _asker: Uuid,
            _declined: &str,
        ) -> Vec<crate::engine::thread_events::permission::request::RequestOption> {
            vec![]
        }
        fn allow_once_label(&self) -> &'static str {
            "Allow once"
        }
        fn always_allow_label(&self) -> &'static str {
            "Always allow"
        }
        fn dont_allow_label(&self) -> &'static str {
            "Don't allow"
        }
        fn always_deny_label(&self) -> &'static str {
            "Always deny"
        }
        fn grants_nothing_by_name(&self, _program: &str) -> bool {
            false
        }
        fn extract_unsettled_trigger_program_pattern(
            &self,
            _tool: &str,
            _args: &serde_json::Value,
            _workspace_path: &Path,
        ) -> Option<String> {
            None
        }
    }

    struct StubQueue;
    #[async_trait::async_trait]
    impl crate::ports::scheduler::SchedulerQueueBridge for StubQueue {
        async fn submit(
            &self,
            _request: crate::engine::thread_events::queue::ThreadQueueRequest,
            _actor: Option<MessageOrigin>,
        ) -> crate::ports::scheduler::QueueSubmitOutcome {
            let (_tx, completion) = tokio::sync::oneshot::channel();
            crate::ports::scheduler::QueueSubmitOutcome {
                entry_id: Uuid::new_v4(),
                admitted: false,
                position: 0,
                coalesced: false,
                completion,
            }
        }
        async fn submit_boot_retry(
            &self,
            _request: crate::engine::thread_events::queue::ThreadQueueRequest,
        ) -> Result<Option<Uuid>, Box<dyn std::error::Error + Send + Sync>> {
            Ok(None)
        }
        async fn drop_entry(
            &self,
            _entry_id: Uuid,
            _reason: &str,
            _actor: Option<MessageOrigin>,
        ) -> Result<(), String> {
            Ok(())
        }
        async fn drain(&self) {}
        async fn max_event_trigger_depth(&self) -> u32 {
            5
        }
        async fn record_entry_thread(&self, _entry_id: Uuid, _thread_id: Uuid) {}
    }

    static STUB_PERMS: StubPermissions = StubPermissions;
    static STUB_QUEUE: StubQueue = StubQueue;

    #[async_trait::async_trait]
    impl crate::ports::scheduler::SchedulerHost for StubBackupHost {
        fn pool(&self) -> &PgPool {
            &self.pool
        }
        fn event_bus(&self) -> &EventBus {
            &self.event_bus
        }
        fn workspace_path(&self) -> &Path {
            &self.workspace_path
        }
        fn trigger_configs(&self) -> &Arc<std::sync::RwLock<HashMap<String, TriggerConfig>>> {
            &self.trigger_configs
        }
        fn trigger_groups(&self) -> &Arc<std::sync::RwLock<TriggerGroupProjection>> {
            &self.trigger_groups
        }
        fn trigger_write_lock(&self) -> &tokio::sync::Mutex<()> {
            &self.trigger_write_lock
        }
        fn trigger_group_write_lock(&self) -> &tokio::sync::Mutex<()> {
            &self.trigger_group_write_lock
        }
        fn archive_job_slot(&self) -> &lucidos_snapshot::core::snapshot::ArchiveJobSlot {
            &self.archive_job_slot
        }
        fn is_shutting_down(&self) -> bool {
            false
        }
        fn mark_shutting_down(&self) {}
        fn sse_connection_count(&self) -> usize {
            0
        }
        fn permission_bridge(&self) -> &dyn crate::ports::scheduler::TriggerPermissionBridge {
            &STUB_PERMS
        }
        fn queue_bridge(&self) -> &dyn crate::ports::scheduler::SchedulerQueueBridge {
            &STUB_QUEUE
        }
        fn plain_text_body(&self, markdown: &str) -> String {
            markdown.to_string()
        }
        fn awaits_owner(&self, _error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
            false
        }
        fn running_release(&self) -> Result<semver::Version, String> {
            Ok(semver::Version::new(0, 1, 0))
        }
        fn gate_escalation_cron(&self) -> &'static str {
            "0 * * * * *"
        }
        fn presence_expect(
            &self,
            _notification_id: Uuid,
            _expected_pongs: usize,
        ) -> Arc<tokio::sync::Notify> {
            Arc::new(tokio::sync::Notify::new())
        }
        fn presence_decide(&self, _notification_id: Uuid) -> bool {
            false
        }
        async fn user_timezone(&self) -> String {
            "UTC".to_string()
        }
        async fn escalate_overdue_gates(&self) {}
        async fn recheck_parked_commands(&self) {}
        async fn recheck_after_judge_change(&self) {}
        async fn audience_of_notification(
            &self,
            _tap: &Tap,
            _link_event_id: Option<Uuid>,
        ) -> Result<crate::core::store::thread_audience::Audience, sqlx::Error> {
            Ok(crate::core::store::thread_audience::Audience::Team)
        }
        async fn create_notification(
            &self,
            _title: &str,
            _message: &str,
            _app_id: Option<&str>,
            _link_thread_id: Option<Uuid>,
            _link_event_id: Option<Uuid>,
            _tap: Tap,
            _actor: Option<MessageOrigin>,
        ) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {
            Ok(Uuid::new_v4())
        }
        async fn execute_script(
            &self,
            _script_path: &str,
            _args: &[String],
            _extra_env: &[(String, String)],
            _trigger_id: Option<&str>,
        ) -> Result<
            crate::ports::scheduler::TriggerScriptRun,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            unreachable!()
        }
        async fn installed_plugin_summaries(
            &self,
            _pool: &PgPool,
        ) -> Result<
            Vec<crate::core::plugin_marketplaces::InstalledPluginSummary>,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            Ok(vec![])
        }
        async fn continue_chat_resumed(
            &self,
            _thread_id: Uuid,
            _actor: Option<MessageOrigin>,
            _grants: crate::ports::scheduler::TriggerRunGrants,
        ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
            Ok(false)
        }
        async fn process_trigger(
            &self,
            _trigger_id: &str,
            _trigger_name: &str,
            _slug: &str,
            _prompt: &str,
            _invocation: TriggerInvocation,
            _go_to_review: bool,
            _mcp_servers: Vec<String>,
            _model: Option<&str>,
            _reasoning_effort: Option<&str>,
            _provider: Option<&str>,
            _queue_entry_id: Uuid,
            _retry_of: Option<RetryOf>,
            _target: crate::triggers::continue_key::FireTarget,
            _actor_email: Option<String>,
        ) -> Result<
            crate::ports::scheduler::TriggerProcessOutput,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            unreachable!()
        }
        async fn lookup_active_question_tool_use_id(&self, _thread_id: Uuid) -> Option<String> {
            None
        }
        async fn answer_pending_question_resumed(
            &self,
            _thread_id: Uuid,
            _tool_use_id: String,
            _answer: crate::engine::thread_events::AnswerKind,
            _origin: Option<MessageOrigin>,
        ) -> Result<(), String> {
            Ok(())
        }
        async fn ensure_failure_terminator_emitted(
            &self,
            _thread_id: Uuid,
            _request_event_id: Uuid,
            _channel: Option<crate::engine::thread_events::EventChannel>,
            _error: &str,
        ) {
        }
    }

    #[tokio::test]
    async fn an_unchanged_backup_reload_keeps_the_startup_runner() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (event_bus, _rx) = EventBus::new(pool.clone());
        let workspace = tempfile::tempdir().unwrap();
        let host: SharedHost = Arc::new(StubBackupHost {
            pool: pool.clone(),
            event_bus,
            workspace_path: workspace.path().to_path_buf(),
            trigger_configs: Arc::default(),
            trigger_groups: Arc::default(),
            trigger_write_lock: tokio::sync::Mutex::new(()),
            trigger_group_write_lock: tokio::sync::Mutex::new(()),
            archive_job_slot: lucidos_snapshot::core::snapshot::ArchiveJobSlot::default(),
        });
        let runner = BackupRunner::default();
        let settings = BackupSchedule {
            cron: crate::scheduler::cron_rules::parse_standard_cron("0 0 3 * * *").unwrap(),
            tz: chrono_tz::UTC,
            provider: "google_drive".to_owned(),
        };
        arm_backup_runner(&runner, &host, settings.clone(), BackupArm::EngineStart);
        let startup_cancel = runner.lock().unwrap().as_ref().unwrap().cancel.clone();

        arm_backup_runner(&runner, &host, settings.clone(), BackupArm::Reload);
        assert!(!startup_cancel.is_cancelled());

        let updated = BackupSchedule {
            tz: chrono_tz::Europe::Oslo,
            ..settings
        };
        arm_backup_runner(&runner, &host, updated, BackupArm::Reload);
        assert!(startup_cancel.is_cancelled());

        stop_backup_runner(&runner);
        drop(host);
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }

    #[test]
    fn only_engine_start_arms_a_catch_up() {
        let source = include_str!("mod.rs");
        let production = &source[..source.find("\nmod tests {").expect("the test module")];
        let callers: Vec<&str> = production
            .match_indices("BackupArm::EngineStart")
            .map(|(at, _)| &production[..at])
            .collect();
        assert_eq!(callers.len(), 1, "exactly one caller arms at engine start");
        let opener = callers[0].rfind("fn ").expect("the caller is a function");
        assert!(
            callers[0][opener..].starts_with("fn start_prepared_backup("),
            "only `start_prepared_backup` arms with a catch-up"
        );
    }

    #[test]
    fn a_backup_in_the_repeated_hour_does_not_repeat_its_instant() {
        let schedule = crate::scheduler::cron_rules::parse_standard_cron("0 30 2 * * *")
            .expect("a daily 02:30 parses");
        let oslo: chrono_tz::Tz = "Europe/Oslo".parse().expect("a known IANA zone");
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .expect("a literal timestamp")
                .with_timezone(&chrono::Utc)
        };
        assert_eq!(
            next_backup_fire(&schedule, oslo, at("2026-10-25T01:05:00Z")),
            Some(at("2026-10-25T01:30:00Z"))
        );
        assert_eq!(
            next_backup_fire(&schedule, oslo, at("2026-10-25T01:31:00Z")),
            Some(at("2026-10-26T01:30:00Z"))
        );
    }

    #[test]
    fn the_backup_fire_time_crosses_a_dst_boundary() {
        let schedule = crate::scheduler::cron_rules::parse_standard_cron("0 0 3 * * *")
            .expect("the Daily (03:00) preset parses");
        let oslo: chrono_tz::Tz = "Europe/Oslo".parse().expect("a known IANA zone");
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .expect("a literal timestamp")
                .with_timezone(&chrono::Utc)
        };

        assert_eq!(
            next_backup_fire(&schedule, oslo, at("2026-01-15T12:00:00Z")),
            Some(at("2026-01-16T02:00:00Z"))
        );
        assert_eq!(
            next_backup_fire(&schedule, oslo, at("2026-03-28T12:00:00Z")),
            Some(at("2026-03-29T01:00:00Z"))
        );
        assert_eq!(
            next_backup_fire(&schedule, oslo, at("2026-07-15T12:00:00Z")),
            Some(at("2026-07-16T01:00:00Z"))
        );
        assert_eq!(
            next_backup_fire(&schedule, oslo, at("2026-10-26T12:00:00Z")),
            Some(at("2026-10-27T02:00:00Z"))
        );

        let frozen = chrono::FixedOffset::east_opt(3600).expect("+01:00");
        let frozen_summer = schedule
            .after(&at("2026-07-15T12:00:00Z").with_timezone(&frozen))
            .next()
            .map(|t| t.with_timezone(&chrono::Utc));
        assert_eq!(frozen_summer, Some(at("2026-07-16T02:00:00Z")));
    }

    fn fixture_root() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    #[test]
    fn find_matching_script_in_triggers() {
        let tmp = fixture_root();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("triggers/oura-import/scripts")).unwrap();
        std::fs::write(dir.join("triggers/oura-import/scripts/run.py"), "# oura").unwrap();
        std::fs::create_dir_all(dir.join("triggers/google-calendar-sync/scripts")).unwrap();
        std::fs::write(
            dir.join("triggers/google-calendar-sync/scripts/run.py"),
            "# cal",
        )
        .unwrap();

        assert_eq!(
            find_matching_script(dir, "Oura Data Import"),
            Some("triggers/oura-import/scripts/run.py".to_string())
        );
        assert_eq!(
            find_matching_script(dir, "Google Calendar sync (script, dynamisk)"),
            Some("triggers/google-calendar-sync/scripts/run.py".to_string())
        );
        assert_eq!(
            find_matching_script(dir, "Kalender: 30 min påminnelse (script, dynamisk)"),
            None
        );
    }

    #[test]
    fn find_matching_script_no_run_py() {
        let tmp = fixture_root();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("oura-import")).unwrap();

        assert_eq!(find_matching_script(dir, "Oura Data Import"), None);
    }

    #[test]
    fn find_matching_script_empty_segments_dont_match_all() {
        let tmp = fixture_root();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("triggers/weather-/scripts")).unwrap();
        std::fs::write(dir.join("triggers/weather-/scripts/run.py"), "# w").unwrap();
        assert_eq!(
            find_matching_script(dir, "weather report"),
            Some("triggers/weather-/scripts/run.py".to_string())
        );
        assert_eq!(find_matching_script(dir, "unrelated task"), None);

        let tmp2 = fixture_root();
        let dir2 = tmp2.path();
        std::fs::create_dir_all(dir2.join("triggers/--/scripts")).unwrap();
        std::fs::write(dir2.join("triggers/--/scripts/run.py"), "# x").unwrap();
        assert_eq!(find_matching_script(dir2, "literally anything"), None);
    }

    #[tokio::test]
    async fn prune_devices_keeps_a_device_whose_push_it_just_turned_off() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        crate::test_support::seed_device(&pool, "push-on", Some("UA"), None).await;
        crate::core::DeviceStore::set_push_enabled(&pool, &bus, "push-on", true, None)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE devices SET created_at = now() - make_interval(days => 40), \
             last_seen_at = now() - make_interval(days => 40) WHERE id = 'push-on'",
        )
        .execute(&pool)
        .await
        .unwrap();

        prune_devices(&pool, &bus).await;

        let push_enabled: Option<bool> =
            sqlx::query_scalar("SELECT push_enabled FROM devices WHERE id = 'push-on'")
                .fetch_optional(&pool)
                .await
                .unwrap();
        assert_eq!(
            push_enabled,
            Some(false),
            "the device stays, with push turned off by the stale prune"
        );

        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[test]
    fn parse_backup_sealing_key_accepts_pq_and_classic_recipients() {
        let (_, pq_recipient) = lucidos_snapshot::core::backup::crypto::generate_key_pair();
        let pq_text = pq_recipient.to_string();
        assert!(pq_text.starts_with("age1pq1"));
        let parsed_pq = parse_backup_sealing_key(BackupSealingKey::Recipient(pq_text.clone()))
            .expect("PQ recipient parses");
        assert!(matches!(parsed_pq, SealingKey::Recipient(r) if r.to_string() == pq_text));

        #[allow(deprecated)]
        let classic_text = age::x25519::Identity::generate().to_public().to_string();
        assert!(classic_text.starts_with("age1"));
        assert!(!classic_text.starts_with("age1pq1"));
        let parsed_classic =
            parse_backup_sealing_key(BackupSealingKey::Recipient(classic_text.clone()))
                .expect("classic X25519 recipient parses");
        assert!(
            matches!(parsed_classic, SealingKey::Recipient(r) if r.to_string() == classic_text)
        );

        assert!(
            parse_backup_sealing_key(BackupSealingKey::Recipient("not-a-recipient".into()))
                .is_err()
        );
    }
}
