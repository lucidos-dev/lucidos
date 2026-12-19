//! Service ports, shared types, and pure DB/event helpers for `lucidos-scheduler` (Wave C).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::{oneshot, Notify};
use uuid::Uuid;

use crate::core::keep_awake::{self, AwakeHold, Work};
use crate::core::secret_store::SecretKey;
use crate::core::store::thread_audience::Audience;
use crate::core::trigger_folder_grant::TriggerFolderGrant;
use crate::engine::event_bus::{BusEvent, EmittedEvent, EventBus, SystemEvent};
use crate::engine::thread_events::permission::request::RequestOption;
use crate::engine::thread_events::permission::{Action, JudgeFailureInfo};
use crate::engine::thread_events::queue::ThreadQueueRequest;
use crate::engine::thread_events::{
    emit_response_canceled, AnswerKind, CancelCause, EventChannel, EventMeta, MessageOrigin,
    RetryOf, ThreadEvent, TriggerInvocation,
};
use crate::ports::notifications::{SettingsPage, Tap, VapidKeys};
use lucidos_events::core::plugin_marketplaces::InstalledPluginSummary;
use lucidos_events::core::snapshot::{ArchiveJobGuard, ArchiveJobKind, ArchiveJobSlot};
use lucidos_events::core::webhook_ingress::{AddressProbe, Family};
use lucidos_events::core::webhook_refusal::{Declared, RefusalCause};

pub mod cron_rules;
pub mod trigger_group_writes;
pub mod trigger_writes;
pub mod triggers;

pub use crate::engine::trigger_context::{
    chain_depth_for_thread, current_event_trigger_depth, current_trigger_id, forget_chain_depth,
    is_self_deleting_trigger, register_chain_depth, trigger_id_to_uuid, TriggerRunStatus,
    ACTIVE_TRIGGER_ID, EVENT_TRIGGER_DEPTH, ORIGIN_THREAD_ID,
};

use triggers::config::TriggerProgramGrant;
use triggers::continue_key::FireTarget;
use triggers::{TriggerConfig, TriggerGroupProjection};

pub static ACTIVE_TASK_COUNT: AtomicUsize = AtomicUsize::new(0);

pub const FIRE_RETRY_WINDOW_SECS: i64 = 24 * 60 * 60;

pub const RESULT_SUMMARY_MAX_CHARS: usize = 500;
const ERROR_TITLE_SUFFIX: &str = " failed";

pub fn clamp_result_summary(summary: &str) -> String {
    if summary.chars().count() > RESULT_SUMMARY_MAX_CHARS {
        let kept: String = summary.chars().take(RESULT_SUMMARY_MAX_CHARS - 3).collect();
        format!("{}...", kept)
    } else {
        summary.to_string()
    }
}

pub fn failure_notification_message(body: &str) -> String {
    clamp_result_summary(body)
}

/// INVARIANT: The title of a trigger's failure notification. The dedup window matches
/// on its suffix.
pub fn trigger_failure_title(trigger_name: &str) -> String {
    format!("{trigger_name}{ERROR_TITLE_SUFFIX}")
}

pub const TRIGGER_SYSTEM_ADDENDUM: &str = "\n\n## Trigger Execution\n\
When the user message starts with `[SCHEDULED TRIGGER FIRE: ...]` or \
`[EVENT TRIGGER FIRE: ...]`, treat it as a trigger firing request and \
fulfill the intent for this firing. Do not \
call create_trigger, update_trigger, or other scheduling tools from inside a \
firing. The only scheduling calls available during a firing are pause_trigger \
/ delete_trigger for the trigger id named in the header, and only if the \
intent explicitly says to self-pause/delete.\n\n\
If the intent is procedural (multi-step, uses subprocesses, follows a known \
recipe), and the fire's message includes a `[TRIGGER KNOW-HOW]` section, items \
listed there belong to THIS trigger and are likely relevant. Use \
`load_knowhow` to load what you need before acting. Beyond that, the \
workspace and system know-how lists are also available — load whatever the \
intent calls for, same as in chat.\n\n\
Make your request_read call beside your last other tool call, before your final \
reply. A call on its own round costs an extra model round.";

tokio::task_local! {
    pub static TRIGGER_DEFINITION: String;
}

pub fn current_trigger_definition_digest() -> Option<String> {
    TRIGGER_DEFINITION.try_with(Clone::clone).ok()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriggerRunGrants {
    pub programs: Vec<TriggerProgramGrant>,
    pub folders: Vec<TriggerFolderGrant>,
    pub commands: Vec<String>,
}

tokio::task_local! {
    static TRIGGER_RUN_GRANTS: TriggerRunGrants;
}

pub fn run_program_grants() -> Vec<TriggerProgramGrant> {
    TRIGGER_RUN_GRANTS
        .try_with(|grants| grants.programs.clone())
        .unwrap_or_default()
}

pub fn run_folder_grants() -> Vec<TriggerFolderGrant> {
    TRIGGER_RUN_GRANTS
        .try_with(|grants| grants.folders.clone())
        .unwrap_or_default()
}

pub fn run_command_grants() -> Vec<String> {
    TRIGGER_RUN_GRANTS
        .try_with(|grants| grants.commands.clone())
        .unwrap_or_default()
}

/// INVARIANT: Run `work` as a run of `config`: its emits are the trigger's own, the
/// guard reads its grants, and `grants` add to them for this run only.
pub async fn in_trigger_run<F: std::future::Future>(
    config: &TriggerConfig,
    grants: TriggerRunGrants,
    work: F,
) -> F::Output {
    ACTIVE_TRIGGER_ID
        .scope(
            config.id.clone(),
            TRIGGER_DEFINITION.scope(
                config.definition_digest(),
                TRIGGER_RUN_GRANTS.scope(grants, work),
            ),
        )
        .await
}

/// Failure of an unattended command, with what the owner may grant for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerCommandBlocked {
    pub judge_failure: Option<JudgeFailureInfo>,
    pub saved_deny_reason: Option<String>,
    pub reason: String,
    pub grant: BlockedGrant,
    pub thread_id: Uuid,
}

/// What the owner may grant a blocked trigger run. `Nothing` fails the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockedGrant {
    Nothing,
    /// One program grant covers the whole command.
    Program(String),
    /// No single program grant covers the command, or the judge failed.
    Command(BlockedCommand),
    Folder(TriggerFolderGrant),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedCommand {
    /// The command as the run issued it. A once command grant matches it.
    pub command: String,
    /// The program grants that together cover the command. Empty when none can.
    pub covering: Vec<String>,
    /// Every segment's program grant. A trigger deny on any one ends the run.
    pub programs: Vec<String>,
}

impl std::fmt::Display for TriggerCommandBlocked {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for TriggerCommandBlocked {}

/// A trigger intent run's own model call that failed.
pub struct TriggerModelFailure {
    pub thread_id: uuid::Uuid,
    /// The turn the failed call belongs to. The card carries it, since nothing
    /// persisted may name the turn when the run's first call fails.
    pub turn: uuid::Uuid,
    pub model: String,
    /// What the owner reads. Never raw provider text, which may echo secrets.
    pub reason: String,
    pub switch_to: Option<crate::engine::thread_events::permission::batch::TriggerModelPick>,
}

/// What the owner reads about a failed model call. It never quotes provider text,
/// which may echo secrets.
pub fn model_failure_reason(
    model: &str,
    error: &(dyn std::error::Error + Send + Sync + 'static),
) -> String {
    use lucidos_events::llm::provider_error::{ProviderError, ProviderErrorKind};
    let provider_error = error.downcast_ref::<ProviderError>();
    if error.is::<lucidos_events::llm::ModelNotServed>()
        || provider_error.is_some_and(lucidos_events::llm::not_served::is_model_unavailable)
    {
        format!("{model} is no longer served by its provider.")
    } else if error.is::<lucidos_events::llm::spend_cap::SpendCapReached>() {
        "A spend cap stopped the model call.".into()
    } else if error.is::<tokio::time::error::Elapsed>() {
        format!("{model} timed out.")
    } else if let Some(failure) = provider_error {
        match failure.kind {
            ProviderErrorKind::Unknown(_) => "The provider returned an unrecognized error.".into(),
            _ => failure.kind.meaning(&failure.provider),
        }
    } else {
        format!("{model} could not answer.")
    }
}

#[derive(Debug)]
pub struct TriggerRunAwaitsOwner;

impl std::fmt::Display for TriggerRunAwaitsOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This trigger run waits for the owner's answer on its grant card.")
    }
}

impl std::error::Error for TriggerRunAwaitsOwner {}

pub struct TriggerNotification {
    pub id: Uuid,
    pub title: String,
    pub message: String,
}

impl TriggerNotification {
    pub fn new(title: &str, message: &str) -> Self {
        Self::with_id(Uuid::new_v4(), title, message)
    }

    pub fn with_id(id: Uuid, title: &str, message: &str) -> Self {
        Self {
            id,
            title: failure_notification_message(title),
            message: failure_notification_message(message),
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }
}

pub fn is_shutdown_interruption(
    shutting_down: bool,
    error: &(dyn std::error::Error + Send + Sync + 'static),
) -> bool {
    shutting_down
        && error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::Interrupted)
}

pub async fn emit_trigger_notification(
    bus: &EventBus,
    trigger_id: &str,
    notice: &TriggerNotification,
    thread_id: Option<Uuid>,
    tap: Tap,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let event_id = match &tap {
        Tap::Navigate { to } => to.event_id.clone(),
        _ => None,
    };
    bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
        id: notice.id.to_string(),
        title: notice.title.clone(),
        message: notice.message.clone(),
        task_id: Some(trigger_id.to_string()),
        app_id: None,
        thread_id: thread_id.map(|id| id.to_string()),
        event_id,
        tap,
        actor: None,
        audience: None,
        push_group: None,
    }))
    .await?;
    Ok(())
}

pub async fn record_trigger_completed(
    event_bus: &EventBus,
    trigger_id: &str,
    trigger_name: &str,
    result_summary: &str,
    thread_id: Option<Uuid>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let result_summary = triggers::ensure_non_empty_summary(result_summary, trigger_name);
    if let Some(tid) = thread_id {
        event_bus
            .emit(BusEvent::Thread {
                thread_id: tid,
                event: ThreadEvent::TriggerCompleted {
                    trigger_id: trigger_id.to_string(),
                    trigger_name: Some(trigger_name.to_string()),
                    result_summary: Some(result_summary),
                },
                meta: EventMeta {
                    channel: Some(EventChannel::Trigger),
                    ..EventMeta::NONE
                },
            })
            .await?;
    } else {
        event_bus
            .emit(BusEvent::System(SystemEvent::TriggerCompleted {
                trigger_id: trigger_id.to_string(),
                trigger_name: trigger_name.to_string(),
                result_summary,
            }))
            .await?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnsweredPark {
    pub turn: Uuid,
    /// The owner granted the card, or the engine resolved it: a judge clearance,
    /// a model retry, or another card's standing grant.
    pub granted: bool,
    /// The model whose own call failed, when the run parked for that.
    /// The resumed run tries this model again.
    pub retry_model: Option<String>,
}

pub async fn answered_park(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<AnsweredPark>, sqlx::Error> {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "WITH card AS ( \
               SELECT q.sequence, q.payload->>'tool_use_id' AS tool_use_id, \
                      CASE WHEN q.payload->'permission_request'->'batch'->'items'->0->>'kind' \
                                = 'trigger_model_retry' \
                           THEN q.payload->'permission_request'->'batch'->'items'->0->>'model' \
                      END AS retry_model, \
                      (SELECT NULLIF(e.payload->>'request_event_id', '')::uuid FROM events e \
                        WHERE e.thread_id = $1 AND e.sequence <= q.sequence \
                          AND NULLIF(e.payload->>'request_event_id', '') IS NOT NULL \
                        ORDER BY e.sequence DESC LIMIT 1) AS turn \
                 FROM events q \
                WHERE q.thread_id = $1 AND q.event_type = 'UserQuestionAsked' AND {engine_raised} \
                ORDER BY q.sequence DESC LIMIT 1) \
             SELECT card.turn, card.retry_model, \
                    a.payload->'answer'->>'kind' IN ('JudgeCleared', 'ModelRetried', 'GrantCovered') \
                    OR EXISTS (SELECT 1 FROM events g WHERE g.thread_id = $1 \
                                 AND g.event_type = 'PermissionGranted' \
                                 AND g.payload->>'request_tool_use_id' = card.tool_use_id) \
               FROM card \
              JOIN events a ON a.thread_id = $1 AND a.event_type = 'UserQuestionAnswered' \
                           AND a.payload->>'tool_use_id' = card.tool_use_id \
              WHERE NOT EXISTS (SELECT 1 FROM events q2 WHERE q2.thread_id = $1 \
                                  AND q2.event_type = 'UserQuestionAsked' \
                                  AND q2.sequence > card.sequence) \
                AND NOT EXISTS (SELECT 1 FROM events t WHERE t.thread_id = $1 \
                                  AND t.sequence > card.sequence \
                                  AND (t.event_type IN ('ResponseGenerated', 'ResponseCanceled', \
                                                        'ResponseAborted', 'ResponseFailed') \
                                       OR (t.sequence > a.sequence \
                                           AND t.payload->>'request_event_id' = card.turn::text)))",
            engine_raised = crate::engine::question_park_sql::engine_raised_card_sql("q"),
        )
    });
    let row: Option<(Option<Uuid>, Option<String>, bool)> = sqlx::query_as(&SQL)
        .bind(thread_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.and_then(|(turn, retry_model, granted)| {
        Some(AnsweredPark {
            turn: turn?,
            granted,
            retry_model,
        })
    }))
}

pub async fn refuse_blocked_run_on_bus(
    event_bus: &EventBus,
    pool: &PgPool,
    run_thread_id: Uuid,
    actor: Option<MessageOrigin>,
) {
    let turn = match answered_park(pool, run_thread_id).await {
        Ok(Some(AnsweredPark {
            turn,
            granted: false,
            ..
        })) => turn,
        Ok(_) => return,
        Err(error) => {
            log_legacy!("[Scheduler] The refused run on {run_thread_id} is unreadable: {error}");
            return;
        }
    };
    emit_response_canceled(
        event_bus,
        pool,
        run_thread_id,
        CancelCause::Refused,
        String::new(),
        Vec::new(),
        None,
        None,
        EventMeta {
            request_event_id: Some(turn),
            channel: Some(EventChannel::Trigger),
            actor,
            ..EventMeta::NONE
        },
        "[Scheduler] ResponseCanceled (the owner refused the run's grant)",
    )
    .await;
}

pub async fn record_trigger_executed_at(
    event_bus: &EventBus,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
    trigger_id: &str,
    status: TriggerRunStatus,
    ran_at: DateTime<Utc>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    event_bus
        .record_trigger_executed_at(trigger_id, status, ran_at)
        .await?;
    let mut configs = trigger_configs.write().unwrap();
    if let Some(config) = configs.get_mut(trigger_id) {
        config.last_run = Some(ran_at);
        config.last_run_status = Some(status);
    }
    Ok(())
}

pub async fn trigger_config_of_thread_in(
    pool: &PgPool,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
    thread_id: Uuid,
) -> Option<TriggerConfig> {
    let trigger_id: Option<String> = sqlx::query_scalar(
        "SELECT trigger_id FROM thread_summaries WHERE thread_id = $1 AND trigger_id IS NOT NULL",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|error| {
        log_legacy!("[Scheduler] The trigger of thread {thread_id} is unreadable: {error}");
        None
    });
    let configs = trigger_configs.read().unwrap_or_else(|e| e.into_inner());
    configs.get(&trigger_id?).cloned()
}

pub enum TriggerGrantScope<'a> {
    Program(&'a str),
    Folder(&'a TriggerFolderGrant),
    /// A blocked command, and the program grants that together cover it.
    Command {
        covering: &'a [String],
    },
    /// A failed model call. A lasting Allow writes `switch_to` as the trigger's model.
    Model {
        switch_to: Option<&'a crate::engine::thread_events::permission::batch::TriggerModelPick>,
    },
}

pub struct BlockedRunAllow<'a> {
    pub trigger_id: &'a str,
    pub definition_digest: &'a str,
    pub scope: TriggerGrantScope<'a>,
    pub queue_entry_id: Option<Uuid>,
    pub run_thread_id: Uuid,
    pub lasting: bool,
}

#[derive(Debug, Clone)]
pub struct TriggerProcessOutput {
    pub response: String,
    pub thread_id: Uuid,
}

#[derive(Debug)]
pub struct TriggerScriptRun {
    pub output: String,
    pub refused_folder: Option<TriggerFolderGrant>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TriggerDispatch {
    pub event_type: String,
    /// INVARIANT: The *matchable payload*: the same view the event-wait dispatcher
    /// matches against, so one `condition` cannot mean different things to a
    /// trigger and to a wait. That parity is what `core::event_subscription`
    /// exists to hold, and it is what makes `thread_id` a usable `on_event:`
    /// filter.
    pub payload: Value,
    /// INVARIANT: The depth to dispatch at, so `MAX_EVENT_TRIGGER_DEPTH` engages.
    pub depth: u32,
    pub emitting_trigger_id: Option<String>,
    pub origin_thread_id: Option<Uuid>,
}

pub fn trigger_dispatch(emitted: &EmittedEvent) -> Option<TriggerDispatch> {
    use crate::core::event_subscription::{
        is_subscribable, is_subscribable_system_event, matchable_system_payload,
        matchable_thread_payload,
    };

    let (event_type, payload, origin_thread_id) = match &emitted.typed {
        BusEvent::Thread {
            thread_id,
            event,
            meta,
        } => {
            if !is_subscribable(event) {
                return None;
            }
            (
                event.event_type().to_string(),
                matchable_thread_payload(event, meta, *thread_id),
                Some(*thread_id),
            )
        }
        BusEvent::System(se)
            if is_subscribable_system_event(se)
                && se.stored_event_type() != SystemEvent::SUB_THREAD_CARD_OPENED =>
        {
            (
                se.stored_event_type().to_string(),
                matchable_system_payload(se),
                None,
            )
        }
        BusEvent::System(_) => return None,
    };
    Some(TriggerDispatch {
        event_type,
        payload,
        depth: emitted.trigger_chain_depth(),
        emitting_trigger_id: emitted.emitting_trigger_id.clone(),
        origin_thread_id,
    })
}

#[derive(Debug, Default)]
pub struct PluginUpdateCheckReport {
    pub marketplaces: usize,
    pub candidates: usize,
    pub notified: bool,
    pub errors: Vec<String>,
}

impl PluginUpdateCheckReport {
    pub fn failure_log_lines(&self) -> Vec<String> {
        let total = self.errors.len();
        self.errors
            .iter()
            .enumerate()
            .map(|(i, e)| format!("sync failure {}/{}: {}", i + 1, total, e))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanCause {
    Routine,
    RegistryChanged,
    Requested,
}

impl ScanCause {
    pub fn leaves_trailing_pass(self) -> bool {
        matches!(self, Self::RegistryChanged | Self::Requested)
    }
}

pub enum BackupSealingKey {
    Recipient(String),
    Legacy(SecretKey),
}

pub struct BackupGuard {
    _slot: ArchiveJobGuard,
    _awake: AwakeHold,
}

impl BackupGuard {
    pub fn try_acquire_from_slot(slot: &ArchiveJobSlot) -> Option<Self> {
        slot.try_acquire(ArchiveJobKind::Backup).map(Self::holding)
    }

    pub fn holding(slot: ArchiveJobGuard) -> Self {
        Self {
            _slot: slot,
            _awake: keep_awake::hold(Work::Backup, "backup"),
        }
    }
}

pub fn backups_not_set_up_message() -> String {
    format!(
        "Backups are not set up yet. Open {} and create a backup key.",
        SettingsPage::BACKUP.link()
    )
}

pub fn progress_sender(event_bus: EventBus) -> impl Fn(&str, usize, usize) + Send + Sync + 'static {
    move |phase: &str, current: usize, total: usize| {
        // INVARIANT: Broadcast synchronously from both async and blocking callers.
        // Detached sends could deliver progress after completion or failure and
        // leave the Backup card showing an active upload.
        event_bus.broadcast_transient_system(SystemEvent::BackupProgress {
            phase: phase.to_string(),
            progress: current,
            total,
        });
    }
}

#[derive(Debug, Clone)]
pub struct StandingRefusal {
    pub webhook_name: String,
    pub declared: Declared,
    pub refusing_secs: i64,
}

#[derive(Debug, Deserialize)]
struct RefusedPayload {
    webhook_id: String,
    webhook_name: String,
    cause: RefusalCause,
    refusing_since: DateTime<Utc>,
    #[serde(default)]
    refusing_secs: i64,
}

pub async fn declared_refusals(
    pool: &PgPool,
) -> Result<HashMap<String, StandingRefusal>, sqlx::Error> {
    type Row = (String, String, Option<Value>, i64);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT DISTINCT ON (aggregate_id) aggregate_id, event_type, payload->'data', \
         EXTRACT(EPOCH FROM now() - created)::bigint \
         FROM events \
         WHERE event_type IN ('WebhookDeliveriesRefused', 'WebhookDeliveriesRecovered') \
         ORDER BY aggregate_id, created DESC",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .filter_map(|(_, event_type, data, row_age_secs)| {
            let payload = parse_refusal_declaration(&event_type, &data.unwrap_or(Value::Null))?;
            Some((
                payload.webhook_id.clone(),
                StandingRefusal {
                    webhook_name: payload.webhook_name,
                    declared: Declared {
                        cause: payload.cause,
                        since: payload.refusing_since,
                    },
                    refusing_secs: payload.refusing_secs.saturating_add(row_age_secs.max(0)),
                },
            ))
        })
        .collect())
}

fn parse_refusal_declaration(event_type: &str, data: &Value) -> Option<RefusedPayload> {
    if event_type != "WebhookDeliveriesRefused" {
        return None;
    }
    serde_json::from_value(data.clone()).ok()
}

/// The hook named by the standing workspace-wide declaration.
#[derive(Debug, Deserialize)]
pub struct UnverifiedIngress {
    pub webhook_id: String,
    pub webhook_name: String,
}

pub const INGRESS_UNVERIFIED: &str = "WebhookIngressUnverified";
pub const INGRESS_DEGRADED: &str = "WebhookIngressDegraded";

// INVARIANT: Bound each type before merging. This lets the planner use the
// type-and-created index instead of filtering the global created index.
pub fn latest_ingress_events(
    columns: &'static str,
    types: [&'static str; 2],
    limit: u32,
) -> sqlx::QueryBuilder<'static, sqlx::Postgres> {
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(columns).push(" FROM (");
    for (index, kind) in types.into_iter().enumerate() {
        if index > 0 {
            query.push(" UNION ALL ");
        }
        query
            .push("(SELECT event_type, payload, created FROM events WHERE event_type = ")
            .push_bind(kind)
            .push(" ORDER BY created DESC LIMIT ")
            .push(limit)
            .push(")");
    }
    query
        .push(") AS latest ORDER BY created DESC LIMIT ")
        .push(limit);
    query
}

pub async fn declared_unverified(pool: &PgPool) -> Result<Option<UnverifiedIngress>, sqlx::Error> {
    let row: Option<(String, Value)> = latest_ingress_events(
        "event_type, payload->'data'",
        [INGRESS_UNVERIFIED, "WebhookIngressVerified"],
        1,
    )
    .build_query_as()
    .fetch_optional(pool)
    .await?;

    match row {
        Some((kind, data)) if kind == INGRESS_UNVERIFIED => serde_json::from_value(data)
            .map(Some)
            .map_err(|e| sqlx::Error::Decode(Box::new(e))),
        _ => Ok(None),
    }
}

/// INVARIANT: The current outage, as the timeline records it.
#[derive(Debug, Clone)]
pub struct DeclaredOutage {
    pub webhook_id: String,
    pub webhook_name: String,
    pub host: String,
    pub port: u16,
    pub families: Vec<Family>,
    pub addresses: Vec<AddressProbe>,
    pub down_since: DateTime<Utc>,
    pub down_secs: i64,
}

#[doc(hidden)]
#[derive(Debug, Deserialize)]
pub struct DegradedPayload {
    pub webhook_id: String,
    pub webhook_name: String,
    pub host: String,
    pub port: u16,
    pub degraded_families: Vec<Family>,
    #[serde(skip)]
    pub addresses: Vec<AddressProbe>,
}

pub async fn declared_outage(pool: &PgPool) -> Result<Option<DeclaredOutage>, sqlx::Error> {
    type Row = (String, Option<Value>, DateTime<Utc>, i64);
    let row: Option<Row> = latest_ingress_events(
        "event_type, payload->'data', created, EXTRACT(EPOCH FROM now() - created)::bigint",
        [INGRESS_DEGRADED, "WebhookIngressRecovered"],
        1,
    )
    .build_query_as()
    .fetch_optional(pool)
    .await?;

    let Some((event_type, data, created, age_secs)) = row else {
        return Ok(None);
    };
    let data = data.unwrap_or(Value::Null);
    Ok(
        parse_outage_declaration(&event_type, &data).map(|payload| DeclaredOutage {
            webhook_id: payload.webhook_id,
            webhook_name: payload.webhook_name,
            host: payload.host,
            port: payload.port,
            families: payload.degraded_families,
            addresses: payload.addresses,
            down_since: created,
            down_secs: age_secs,
        }),
    )
}

#[doc(hidden)]
pub fn parse_outage_declaration(event_type: &str, data: &Value) -> Option<DegradedPayload> {
    if event_type != INGRESS_DEGRADED {
        return None;
    }
    let mut payload: DegradedPayload = serde_json::from_value(data.clone()).ok()?;
    payload.degraded_families.sort();
    payload.degraded_families.dedup();
    if payload.degraded_families.is_empty() {
        return None;
    }
    payload.addresses = data
        .get("addresses")
        .and_then(|addresses| serde_json::from_value(addresses.clone()).ok())
        .unwrap_or_default();
    Some(payload)
}

/// Cross-service bridge for permission card formatting, command-guard checks,
/// and grant menu construction used by `trigger_writes` and `lucidos-scheduler`.
pub trait TriggerPermissionBridge: Send + Sync {
    fn one_line(&self, title: &str) -> String;
    fn menu_options(&self, action: Action, asker: Uuid, declined: &str) -> Vec<RequestOption>;
    fn allow_once_label(&self) -> &'static str;
    fn always_allow_label(&self) -> &'static str;
    fn dont_allow_label(&self) -> &'static str;
    fn always_deny_label(&self) -> &'static str;
    fn grants_nothing_by_name(&self, program: &str) -> bool;
    fn extract_unsettled_trigger_program_pattern(
        &self,
        tool: &str,
        args: &Value,
        workspace_path: &Path,
    ) -> Option<String>;
}

pub struct QueueSubmitOutcome {
    pub entry_id: Uuid,
    pub admitted: bool,
    pub position: usize,
    pub coalesced: bool,
    pub completion: oneshot::Receiver<()>,
}

/// Cross-service bridge for enqueuing `Cron` and `EventTrigger` work onto `ThreadQueue`.
#[async_trait::async_trait]
pub trait SchedulerQueueBridge: Send + Sync {
    async fn submit(
        &self,
        request: ThreadQueueRequest,
        actor: Option<MessageOrigin>,
    ) -> QueueSubmitOutcome;
    async fn submit_boot_retry(
        &self,
        request: ThreadQueueRequest,
    ) -> Result<Option<Uuid>, Box<dyn std::error::Error + Send + Sync>>;
    async fn drop_entry(
        &self,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;
    async fn drain(&self);
    async fn max_event_trigger_depth(&self) -> u32;
    async fn record_entry_thread(&self, entry_id: Uuid, thread_id: Uuid);
}

/// Host port implemented by `lucidos-engine-bin` wrapping `SharedEngine` so
/// `lucidos-scheduler` runs at tier 3 without depending on `lucidos-engine`.
#[async_trait::async_trait]
pub trait SchedulerHost: Send + Sync {
    fn pool(&self) -> &PgPool;
    fn event_bus(&self) -> &EventBus;
    fn workspace_path(&self) -> &Path;
    fn trigger_configs(&self) -> &Arc<RwLock<HashMap<String, TriggerConfig>>>;
    fn trigger_groups(&self) -> &Arc<RwLock<TriggerGroupProjection>>;
    fn trigger_write_lock(&self) -> &tokio::sync::Mutex<()>;
    fn trigger_group_write_lock(&self) -> &tokio::sync::Mutex<()>;
    fn archive_job_slot(&self) -> &ArchiveJobSlot;
    fn is_shutting_down(&self) -> bool;
    fn mark_shutting_down(&self);
    fn sse_connection_count(&self) -> usize;
    fn permission_bridge(&self) -> &dyn TriggerPermissionBridge;
    fn queue_bridge(&self) -> &dyn SchedulerQueueBridge;

    fn plain_text_body(&self, markdown: &str) -> String;
    fn awaits_owner(&self, error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool;
    fn running_release(&self) -> Result<semver::Version, String>;
    fn gate_escalation_cron(&self) -> &'static str;

    fn presence_expect(&self, notification_id: Uuid, expected_pongs: usize) -> Arc<Notify>;
    fn presence_decide(&self, notification_id: Uuid) -> bool;

    async fn user_timezone(&self) -> String;
    async fn escalate_overdue_gates(&self);
    async fn recheck_parked_commands(&self);
    async fn recheck_after_judge_change(&self);
    async fn audience_of_notification(
        &self,
        tap: &Tap,
        link_event_id: Option<Uuid>,
    ) -> Result<Audience, sqlx::Error>;

    #[allow(clippy::too_many_arguments)]
    async fn create_notification(
        &self,
        title: &str,
        message: &str,
        app_id: Option<&str>,
        link_thread_id: Option<Uuid>,
        link_event_id: Option<Uuid>,
        tap: Tap,
        actor: Option<MessageOrigin>,
    ) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>>;

    async fn execute_script(
        &self,
        script_path: &str,
        args: &[String],
        extra_env: &[(String, String)],
        trigger_id: Option<&str>,
    ) -> Result<TriggerScriptRun, Box<dyn std::error::Error + Send + Sync>>;

    async fn installed_plugin_summaries(
        &self,
        pool: &PgPool,
    ) -> Result<Vec<InstalledPluginSummary>, Box<dyn std::error::Error + Send + Sync>>;

    async fn continue_chat_resumed(
        &self,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
        grants: TriggerRunGrants,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>;

    #[allow(clippy::too_many_arguments)]
    async fn process_trigger(
        &self,
        trigger_id: &str,
        trigger_name: &str,
        slug: &str,
        prompt: &str,
        invocation: TriggerInvocation,
        go_to_review: bool,
        mcp_servers: Vec<String>,
        model: Option<&str>,
        reasoning_effort: Option<&str>,
        provider: Option<&str>,
        queue_entry_id: Uuid,
        retry_of: Option<RetryOf>,
        target: FireTarget,
        actor_email: Option<String>,
    ) -> Result<TriggerProcessOutput, Box<dyn std::error::Error + Send + Sync>>;

    async fn lookup_active_question_tool_use_id(&self, thread_id: Uuid) -> Option<String>;

    async fn answer_pending_question_resumed(
        &self,
        thread_id: Uuid,
        tool_use_id: String,
        answer: AnswerKind,
        origin: Option<MessageOrigin>,
    ) -> Result<(), String>;

    async fn ensure_failure_terminator_emitted(
        &self,
        thread_id: Uuid,
        request_event_id: Uuid,
        channel: Option<EventChannel>,
        error: &str,
    );
}

pub fn trigger_registry_writer(
    host: &dyn SchedulerHost,
) -> trigger_writes::TriggerRegistryWriter<'_> {
    trigger_writes::TriggerRegistryWriter {
        event_bus: host.event_bus(),
        trigger_configs: host.trigger_configs(),
        workspace_path: host.workspace_path(),
        write_lock: host.trigger_write_lock(),
    }
}

/// API-facing scheduler handle stored on `AppState`.
#[async_trait::async_trait]
pub trait SchedulerHandle: Send + Sync {
    async fn list_trigger_configs(&self) -> Vec<TriggerConfig>;
    async fn get_trigger_config(&self, id: &str) -> Option<TriggerConfig>;
    async fn set_backup_schedule(
        &self,
        cron_expression: Option<&str>,
        provider: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
    async fn shutdown(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}

/// Test-only `SchedulerHandle` backed directly by the engine's live `trigger_configs` map.
pub struct TestSchedulerHandle {
    trigger_configs: Arc<RwLock<HashMap<String, TriggerConfig>>>,
}

impl TestSchedulerHandle {
    pub fn new(trigger_configs: Arc<RwLock<HashMap<String, TriggerConfig>>>) -> Arc<Self> {
        Arc::new(Self { trigger_configs })
    }
}

#[async_trait::async_trait]
impl SchedulerHandle for TestSchedulerHandle {
    async fn list_trigger_configs(&self) -> Vec<TriggerConfig> {
        self.trigger_configs
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }

    async fn get_trigger_config(&self, id: &str) -> Option<TriggerConfig> {
        self.trigger_configs.read().unwrap().get(id).cloned()
    }

    async fn set_backup_schedule(
        &self,
        _cron_expression: Option<&str>,
        _provider: &str,
        _actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }
}

/// Engine-facing runtime service registered by `lucidos-engine-bin` onto `LucidosEngine`.
#[async_trait::async_trait]
pub trait SchedulerService: Send + Sync {
    fn send_push_to_all(&self, title: &str, body: &str, notification_id: Option<Uuid>);

    #[allow(clippy::too_many_arguments)]
    fn send_push_to_all_with_app(
        &self,
        title: &str,
        body: &str,
        notification_id: Option<Uuid>,
        app_id: Option<&str>,
        link_thread_id: Option<Uuid>,
        link_event_id: Option<Uuid>,
        tap: Tap,
    );

    async fn send_user_only_push(
        &self,
        notification_id: Uuid,
        thread_id: Uuid,
        event_id: Option<Uuid>,
        title: &str,
        body: &str,
        tap: Tap,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    async fn get_or_create_vapid_keys(
        &self,
        pool: &PgPool,
    ) -> Result<VapidKeys, Box<dyn std::error::Error + Send + Sync>>;

    async fn execute_user_task(
        &self,
        pool: &PgPool,
        config: &TriggerConfig,
        invocation: TriggerInvocation,
        event_payload: Option<&Value>,
        queue_entry_id: Uuid,
        retry_of: Option<RetryOf>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    async fn park_blocked_run(
        &self,
        blocked: &mut TriggerCommandBlocked,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>;

    async fn park_failed_model_run(
        &self,
        failure: &TriggerModelFailure,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>;

    async fn allow_blocked_run(
        &self,
        allow: BlockedRunAllow<'_>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;

    async fn notify_trigger_grants_cleared(&self, config: &TriggerConfig);

    async fn notify_resumed_trigger_failure(
        &self,
        config: &TriggerConfig,
        error: &(dyn std::error::Error + Send + Sync + 'static),
    );

    #[allow(clippy::too_many_arguments)]
    async fn run_backup(
        &self,
        guard: BackupGuard,
        pool: &PgPool,
        workspace: &Path,
        database_url: &str,
        key: BackupSealingKey,
        provider_id: &str,
    );

    async fn run_plugin_marketplace_update_check(
        &self,
        pool: PgPool,
        cause: ScanCause,
    ) -> PluginUpdateCheckReport;
}
