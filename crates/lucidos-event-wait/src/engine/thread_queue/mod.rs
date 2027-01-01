pub mod executor;

pub use crate::engine::ports::event_wait::{
    resolve_message_images, SubmitOutcome, ThreadQueueEntryView, ThreadQueueSnapshot,
    UserQueueEntry, UserSlotGuard, WithheldEntries,
};
pub use crate::engine::thread_events::queue::{
    truncate_summary, AdmissionCounts, AdmissionDecision, CapacityPolicy, OverflowPolicy,
    ThreadQueueKind, ThreadQueueRequest, DEFAULT_MAX_CONCURRENT_CHILDREN_PER_THREAD,
    DEFAULT_MAX_EVENT_TRIGGER_DEPTH,
};
pub use executor::{ExecutableEntry, ThreadQueueExecutor};

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::{MessageOrigin, ThreadEvent};
use crate::engine::thread_lifecycle::ThreadStatus;
use crate::engine::LucidosEngine;
use crate::service::EventWaitServiceImpl;

mod saved_drafts;
use crate::triggers::TriggerConfig;

const DELAY_ALERT_WAIT: Duration = Duration::from_secs(5 * 60);
const NOTIFY_COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// INVARIANT: Safety-net drain interval — normal drains are event-driven (completion,
/// drop, policy change, trigger resume); the timer catches anything missed
/// and drives the delay notification check.
const DRAIN_INTERVAL: Duration = Duration::from_secs(60);

// INVARIANT: Fence the queue's history before picking rows by sequence. A
// per-entry ORDER BY/LIMIT can walk the entire global sequence index instead of
// the event-type index. Split `ThreadQueued` onto its own branch keyed on
// `(aggregate = 'thread_queue', aggregate_id = q.id::text)` so Postgres uses
// `idx_events_aggregate_aggregate_id_seq` instead of scanning every historical
// `ThreadQueued` event. A restore still relies on the *first* origin, not the
// latest requeue, and only provenance may use the receipt's fallback ID.
const QUEUE_RECOVERY_SQL: &str = "
    WITH history AS MATERIALIZED (
        SELECT q.id, e.event_type, e.sequence, e.payload->'data' AS data
        FROM thread_queue q
        JOIN events e
          ON e.aggregate = 'thread_queue'
         AND e.aggregate_id = q.id::text
        WHERE e.event_type = 'ThreadQueued'
          AND e.payload->'data'->>'entry_id' = q.id::text
        UNION ALL
        SELECT q.id, e.event_type, e.sequence, e.payload->'data' AS data
        FROM thread_queue q JOIN events e ON q.id::text = COALESCE(
            e.payload->'data'->>'entry_id', e.payload->'data'->'receipt'->>'queue_entry_id')
        WHERE e.event_type IN ('DraftSubmissionAccepted', 'OrdinarySubmissionAccepted')
    ), latest_queued AS (
        SELECT DISTINCT ON (id) id, data->>'requeued' AS requeued
        FROM history WHERE event_type = 'ThreadQueued' AND data->>'entry_id' IS NOT NULL
        ORDER BY id, sequence DESC
    ), first_ordinary AS (
        SELECT DISTINCT ON (id) id, data->'request' AS request
        FROM history WHERE event_type = 'OrdinarySubmissionAccepted' AND data->>'entry_id' IS NOT NULL
        ORDER BY id, sequence
    ), origin AS (
        SELECT id, MIN(sequence) AS sequence FROM history GROUP BY id
    )
    SELECT q.id, q.kind, q.trigger_id, q.trigger_name, q.thread_id, q.summary,
           q.request, q.status, q.queued_at, COALESCE(l.requeued::boolean, false) AS requeued,
           (b.event_sequence IS NOT NULL
               AND (origin.sequence IS NULL OR origin.sequence <= b.event_sequence)) AS archived,
           d.event_id AS saved_event_id, d.thread_id AS saved_thread_id,
           accepted.payload->'data'->'request' AS saved_request,
           (d.event_id IS NOT NULL OR o.id IS NOT NULL) AS accepted_input,
           (o.id IS NOT NULL) AS ordinary_input, o.request AS ordinary_request
    FROM thread_queue q
    LEFT JOIN latest_queued l ON l.id = q.id
    LEFT JOIN first_ordinary o ON o.id = q.id
    LEFT JOIN origin ON origin.id = q.id
    LEFT JOIN snapshot_restore_boundary b ON b.singleton
    LEFT JOIN draft_submissions d ON d.queue_entry_id = q.id
    LEFT JOIN events accepted ON accepted.id = d.event_id
    ORDER BY q.sequence";

struct QueueEntry {
    id: Uuid,
    kind: ThreadQueueKind,
    trigger_id: Option<String>,
    trigger_name: Option<String>,
    thread_id: Option<Uuid>,
    summary: String,
    request: ThreadQueueRequest,
    queued_at: DateTime<Utc>,
    completion_tx: Option<oneshot::Sender<()>>,
}

struct ActiveSlot {
    kind: ThreadQueueKind,
    trigger_id: Option<String>,
    completion_tx: Option<oneshot::Sender<()>>,
    chain_thread_id: Option<Uuid>,
    chain_depth: u32,
}

struct UserReservation {
    thread_id: Uuid,
    summary: String,
    admitted_at: DateTime<Utc>,
    after_seq: i64,
    seen: bool,
}

struct RunningThread {
    summary: String,
    revived_at: DateTime<Utc>,
}

/// INVARIANT: A user-initiated response waiting for a free slot (pool at max). Drains
/// with priority — ahead of background, behind the reserved-background floor.
struct UserWaiter {
    entry_id: Uuid,
    thread_id: Uuid,
    summary: String,
    queued_at: DateTime<Utc>,
    wake: oneshot::Sender<()>,
}

struct QueueState {
    policy: CapacityPolicy,
    queued: VecDeque<QueueEntry>,
    accepted_user_inputs: HashSet<Uuid>,
    active: HashMap<Uuid, ActiveSlot>,
    user_reservations: HashMap<Uuid, UserReservation>,
    user_queued: VecDeque<UserWaiter>,
    delay_notified: HashMap<String, Instant>,
    global_notified: Option<Instant>,
}

impl QueueState {
    fn user_active(&self, running: &HashMap<Uuid, RunningThread>) -> usize {
        running.len() + self.unseen_reservations(None)
    }

    fn unseen_reservations(&self, except: Option<Uuid>) -> usize {
        self.user_reservations
            .values()
            .filter(|r| !r.seen && Some(r.thread_id) != except)
            .count()
    }

    /// INVARIANT: User occupancy without `thread_id`'s own share, for admitting a request
    /// on that thread. A follow-up whose message already set the thread
    /// `running` must not wait for a slot it holds itself.
    fn user_active_besides(
        &self,
        running: &HashMap<Uuid, RunningThread>,
        thread_id: Uuid,
    ) -> usize {
        running.len() - usize::from(running.contains_key(&thread_id))
            + self.unseen_reservations(Some(thread_id))
    }

    /// INVARIANT: The "Lucidos is at capacity" notification, when the pool is full and
    /// its cooldown has elapsed. Call under the state lock, send after.
    fn capacity_notification_due(&mut self, user_active: usize) -> Option<(String, String)> {
        if self.active.len() + user_active < self.policy.max_concurrent_total
            || self
                .global_notified
                .is_some_and(|t| t.elapsed() < NOTIFY_COOLDOWN)
        {
            return None;
        }
        self.global_notified = Some(Instant::now());
        let total_queued = self.queued.len() + self.user_queued.len();
        Some((
            "Lucidos is at capacity".to_string(),
            format!(
                "All {} slots are busy; {total_queued} thread(s) are waiting \
                 in the Thread Queue.",
                self.policy.max_concurrent_total
            ),
        ))
    }

    /// INVARIANT: Whether the trigger's delay cooldown has elapsed. Starts a new
    /// cooldown when it has, so the caller must then notify.
    fn delay_cooldown_elapsed(&mut self, trigger_id: &str) -> bool {
        let elapsed = self
            .delay_notified
            .get(trigger_id)
            .is_none_or(|t| t.elapsed() >= NOTIFY_COOLDOWN);
        if elapsed {
            self.delay_notified
                .insert(trigger_id.to_string(), Instant::now());
        }
        elapsed
    }

    fn counts_for(
        &self,
        kind: ThreadQueueKind,
        trigger_id: Option<&str>,
        user_active: usize,
    ) -> AdmissionCounts {
        let kind_active = self.active.values().filter(|s| s.kind == kind).count();
        let (trigger_active, trigger_queued) = match trigger_id {
            Some(tid) => (
                self.active
                    .values()
                    .filter(|s| s.trigger_id.as_deref() == Some(tid))
                    .count(),
                self.queued
                    .iter()
                    .filter(|e| e.trigger_id.as_deref() == Some(tid))
                    .count(),
            ),
            None => (0, 0),
        };
        AdmissionCounts {
            background_active: self.active.len(),
            user_active,
            kind_active,
            trigger_active,
            trigger_queued,
            user_queued: self.user_queued.len(),
        }
    }
}

const TURN_START_EVENT_TYPES: &[&str] = &[
    "MessageReceived",
    "SessionStarted",
    "CodingAgentUserMessageSent",
    "PromptInjected",
    "ContinuationStarted",
    "ContinuationRequested",
    "UserQuestionAnswered",
    "CodingAgentPermissionResolved",
    "CommandPermissionResolved",
    "McpPermissionResolved",
    "CodingAgentPromptSent",
];

pub(crate) fn moves_user_occupancy(event: &ThreadEvent) -> bool {
    TURN_START_EVENT_TYPES.contains(&event.event_type())
        || matches!(
            event,
            ThreadEvent::CodingAgentInputRead {
                started_turn: true,
                ..
            } | ThreadEvent::UserQuestionAsked { .. }
                | ThreadEvent::CodingAgentPermissionRequest { .. }
                | ThreadEvent::CommandPermissionRequested { .. }
                | ThreadEvent::McpPermissionRequested { .. }
                | ThreadEvent::ResponseGenerated { .. }
                | ThreadEvent::ResponseCanceled { .. }
                | ThreadEvent::ResponseAborted { .. }
                | ThreadEvent::ResponseFailed { .. }
                | ThreadEvent::CodingAgentIdled { .. }
                | ThreadEvent::TriggerCompleted { .. }
                | ThreadEvent::SessionEnded { .. }
                | ThreadEvent::ChangeApplied { .. }
                | ThreadEvent::ChangeDiscarded { .. }
                | ThreadEvent::ThreadArchived
        )
}

pub struct ThreadQueue {
    pool: PgPool,
    bus: EventBus,
    trigger_configs: Arc<std::sync::RwLock<HashMap<String, TriggerConfig>>>,
    /// INVARIANT: Needed because the overflow guard performs a real trigger write
    /// (`TriggerDisabled`) through the trigger write chokepoint, which owns
    /// both halves of the registry projection: the in-memory map and the
    /// on-disk `trigger.toml`.
    workspace_path: std::path::PathBuf,
    /// INVARIANT: The engine's `trigger_write_lock`, shared so the overflow guard's write
    /// serializes against every other trigger write rather than racing them.
    trigger_write_lock: Arc<tokio::sync::Mutex<()>>,
    executor: OnceLock<Arc<dyn ThreadQueueExecutor>>,
    engine: OnceLock<Weak<LucidosEngine>>,
    /// INVARIANT: The engine's own shutdown signal (`LucidosEngine::is_shutting_down`
    /// reads the same atomic). Held rather than reached through `engine`, so a
    /// trigger fire is held even before the engine is attached.
    shutting_down: Arc<AtomicBool>,
    boot_recovery: AtomicBool,
    /// Entries a caller is about to remove. Outside `state`, so a caller inside a
    /// transaction never waits on a queue step that waits on that transaction.
    withheld: std::sync::Mutex<Vec<Uuid>>,
    state: tokio::sync::Mutex<QueueState>,
}

impl ThreadQueue {
    pub fn new(
        pool: PgPool,
        bus: EventBus,
        trigger_configs: Arc<std::sync::RwLock<HashMap<String, TriggerConfig>>>,
        workspace_path: std::path::PathBuf,
        trigger_write_lock: Arc<tokio::sync::Mutex<()>>,
        policy: CapacityPolicy,
        shutting_down: Arc<AtomicBool>,
    ) -> Self {
        Self {
            pool,
            bus,
            trigger_configs,
            workspace_path,
            trigger_write_lock,
            executor: OnceLock::new(),
            engine: OnceLock::new(),
            shutting_down,
            boot_recovery: AtomicBool::new(false),
            withheld: std::sync::Mutex::new(Vec::new()),
            state: tokio::sync::Mutex::new(QueueState {
                policy,
                queued: VecDeque::new(),
                accepted_user_inputs: HashSet::new(),
                active: HashMap::new(),
                user_reservations: HashMap::new(),
                user_queued: VecDeque::new(),
                delay_notified: HashMap::new(),
                global_notified: None,
            }),
        }
    }

    pub async fn load_policy(pool: &PgPool) -> CapacityPolicy {
        let row: Option<(serde_json::Value,)> = sqlx::query_as(
            "SELECT payload FROM events WHERE event_type = 'CapacityPolicyChanged' \
             ORDER BY sequence DESC LIMIT 1",
        )
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|e| {
            log_legacy!(
                "[ThreadQueue] load_policy query failed: {}, using defaults",
                e
            );
            None
        });
        match row {
            Some((payload,)) => {
                // INVARIANT: `SystemEvent::to_payload` persists the serde-tagged enum
                // form: `{"type": "CapacityPolicyChanged", "data": {"policy": …}}`.
                let policy_json = payload
                    .pointer("/data/policy")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                match serde_json::from_value(policy_json) {
                    Ok(p) => p,
                    Err(e) => {
                        log_legacy!(
                            "[ThreadQueue] CapacityPolicyChanged payload unparseable: {} — using defaults",
                            e
                        );
                        CapacityPolicy::default()
                    }
                }
            }
            None => CapacityPolicy::default(),
        }
    }

    pub fn attach_service(&self, service: &Arc<EventWaitServiceImpl>) {
        if let Some(engine) = service.try_engine() {
            self.engine.set(Arc::downgrade(&engine)).ok();
        }
        self.executor
            .set(Arc::new(executor::EngineThreadQueueExecutor::new(
                Arc::downgrade(service),
            )))
            .ok();
    }

    pub fn set_executor(&self, executor: Arc<dyn ThreadQueueExecutor>) {
        self.executor.set(executor).ok();
    }

    pub async fn policy(&self) -> CapacityPolicy {
        self.state.lock().await.policy.clone()
    }

    pub async fn set_policy(
        self: &Arc<Self>,
        policy: CapacityPolicy,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.bus
            .emit(BusEvent::System(SystemEvent::CapacityPolicyChanged {
                policy: policy.clone(),
                actor,
            }))
            .await?;
        self.state.lock().await.policy = policy;
        self.drain().await;
        Ok(())
    }

    fn trigger_name(&self, trigger_id: &str) -> Option<String> {
        self.trigger_configs
            .read()
            .ok()
            .and_then(|configs| configs.get(trigger_id).map(|c| c.name.clone()))
    }

    fn trigger_paused(&self, trigger_id: &str) -> bool {
        self.trigger_configs
            .read()
            .is_ok_and(|configs| configs.get(trigger_id).is_some_and(|c| c.paused))
    }

    pub fn begin_boot_recovery(&self) {
        self.boot_recovery
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// INVARIANT: Checked at every trigger admission, including drain hints and Run now.
    fn trigger_admission_held(&self, kind: ThreadQueueKind) -> bool {
        kind.is_trigger_fire()
            && (self.boot_recovery.load(std::sync::atomic::Ordering::SeqCst)
                || self.shutting_down.load(std::sync::atomic::Ordering::SeqCst))
    }

    pub async fn submit(
        self: &Arc<Self>,
        mut request: ThreadQueueRequest,
        actor: Option<MessageOrigin>,
    ) -> SubmitOutcome {
        // INVARIANT: Before anything else, so the chain depth travels ON the request
        // rather than in a task-local the spawn below would drop. Read here
        // because a spawn submit is always awaited inline from the spawning
        // task, which is the task that owns the chain.
        request.stamp_caller_depth(crate::scheduler::user_tasks::current_event_trigger_depth());
        let attributed = request.is_attributed();
        debug_assert!(
            attributed,
            "spawn submitted with no origin and no parent linkage: {request:?}"
        );
        if !attributed {
            log_legacy!(
                "[ThreadQueue] unattributed {:?} spawn submitted; its first message has no origin",
                request.kind()
            );
        }
        let kind = request.kind();
        let trigger_id = request.trigger_id().map(str::to_string);
        let trigger_name = trigger_id.as_deref().and_then(|t| self.trigger_name(t));
        let entry_id = Uuid::new_v4();
        let (completion_tx, completion_rx) = oneshot::channel();

        let mut entry = QueueEntry {
            id: entry_id,
            kind,
            trigger_id: trigger_id.clone(),
            trigger_name: trigger_name.clone(),
            thread_id: request.thread_id(),
            summary: request.summary(trigger_name.as_deref()),
            request,
            queued_at: Utc::now(),
            completion_tx: Some(completion_tx),
        };

        let (decision, user_active) = {
            let mut state = self.state.lock().await;
            let running = self.read_user_occupancy(&mut state, None).await;
            let user_active = state.user_active(&running);
            let counts = state.counts_for(kind, trigger_id.as_deref(), user_active);
            let decision = match state
                .policy
                .decide_submit(counts, kind, trigger_id.is_some())
            {
                AdmissionDecision::Admit if self.trigger_admission_held(kind) => {
                    AdmissionDecision::Queue
                }
                decision => decision,
            };
            match decision {
                AdmissionDecision::Admit => {
                    state.active.insert(
                        entry_id,
                        ActiveSlot {
                            kind,
                            trigger_id: trigger_id.clone(),
                            completion_tx: entry.completion_tx.take(),
                            chain_thread_id: entry.thread_id,
                            chain_depth: entry.request.depth(),
                        },
                    );
                }
                AdmissionDecision::Queue
                | AdmissionDecision::Overflow
                | AdmissionDecision::Coalesce => {}
            }
            (decision, user_active)
        };

        match decision {
            AdmissionDecision::Admit => {
                self.prepare_entry(&mut entry.request).await;
                self.emit_queued(&entry, false, actor).await;
                self.emit_admitted(
                    entry_id,
                    entry.thread_id,
                    entry.trigger_id.clone(),
                    entry.request.depth(),
                    None,
                )
                .await;
                self.spawn_execution(entry);
                SubmitOutcome {
                    entry_id,
                    admitted: true,
                    position: 0,
                    coalesced: false,
                    completion: completion_rx,
                }
            }
            AdmissionDecision::Queue => {
                self.emit_queued(&entry, false, actor).await;
                let (position, notify) = {
                    let mut state = self.state.lock().await;
                    state.queued.push_back(entry);
                    (
                        state.queued.len(),
                        state.capacity_notification_due(user_active),
                    )
                };
                if let Some((title, message)) = notify {
                    self.notify(title, message).await;
                }
                SubmitOutcome {
                    entry_id,
                    admitted: false,
                    position,
                    coalesced: false,
                    completion: completion_rx,
                }
            }
            AdmissionDecision::Overflow => {
                self.handle_overflow(entry, actor).await;
                SubmitOutcome {
                    entry_id,
                    admitted: false,
                    position: 0,
                    coalesced: false,
                    completion: completion_rx,
                }
            }
            AdmissionDecision::Coalesce => {
                // INVARIANT: A fire of this cron trigger is already active or queued — this
                // one is redundant (cron fires carry no distinct payload). Drop
                // it without a persisted event (it never entered the queue), and
                // resolve completion so the awaiting submitter (cron loop /
                // missed-grace catch-up) proceeds to the next occurrence rather
                // than hanging on a fire that will never run.
                log_legacy!(
                    "[ThreadQueue] Coalesced redundant cron fire for trigger '{}'",
                    trigger_name
                        .as_deref()
                        .or(trigger_id.as_deref())
                        .unwrap_or("?")
                );
                if let Some(tx) = entry.completion_tx.take() {
                    let _ = tx.send(());
                }
                SubmitOutcome {
                    entry_id,
                    admitted: false,
                    position: 0,
                    coalesced: true,
                    completion: completion_rx,
                }
            }
        }
    }

    pub async fn submit_boot_retry(
        self: &Arc<Self>,
        request: ThreadQueueRequest,
    ) -> Result<Option<Uuid>, Box<dyn std::error::Error + Send + Sync>> {
        let kind = request.kind();
        assert!(kind.is_trigger_fire());
        let trigger_id = request.trigger_id().map(str::to_owned);
        let trigger_name = trigger_id.as_deref().and_then(|id| self.trigger_name(id));
        let mut state = self.state.lock().await;
        let running = self.read_user_occupancy(&mut state, None).await;
        let user_active = state.user_active(&running);
        let counts = state.counts_for(kind, trigger_id.as_deref(), user_active);
        let decision = state
            .policy
            .decide_submit(counts, kind, trigger_id.is_some());
        if decision == AdmissionDecision::Coalesce {
            return Ok(None);
        }
        let entry = QueueEntry {
            id: Uuid::new_v4(),
            kind,
            trigger_id,
            trigger_name: trigger_name.clone(),
            thread_id: None,
            summary: request.summary(trigger_name.as_deref()),
            request,
            queued_at: Utc::now(),
            completion_tx: None,
        };
        self.try_emit_queued(&entry, false, None).await?;
        let id = entry.id;
        if decision == AdmissionDecision::Overflow {
            drop(state);
            self.handle_persisted_overflow(entry).await;
        } else {
            state.queued.push_back(entry);
        }
        Ok(Some(id))
    }

    async fn handle_overflow(self: &Arc<Self>, entry: QueueEntry, actor: Option<MessageOrigin>) {
        self.emit_queued(&entry, false, actor).await;
        self.handle_persisted_overflow(entry).await;
    }

    async fn handle_persisted_overflow(self: &Arc<Self>, entry: QueueEntry) {
        let trigger_id = entry
            .trigger_id
            .clone()
            .expect("overflow only fires for trigger-bound entries");
        let trigger_label = entry
            .trigger_name
            .clone()
            .unwrap_or_else(|| trigger_id.clone());
        let overflow = {
            let state = self.state.lock().await;
            state.policy.overflow
        };
        match overflow {
            OverflowPolicy::DropOldest => {
                let (dropped, cap) = {
                    let mut state = self.state.lock().await;
                    let idx = state
                        .queued
                        .iter()
                        .position(|e| e.trigger_id.as_deref() == Some(trigger_id.as_str()));
                    let dropped = idx.and_then(|i| state.queued.remove(i));
                    state.queued.push_back(entry);
                    (dropped, state.policy.max_queued_per_trigger)
                };
                if let Some(mut old) = dropped {
                    if let Some(tx) = old.completion_tx.take() {
                        let _ = tx.send(());
                    }
                    let reason =
                        format!("per-trigger queue cap ({cap}) reached, oldest entry dropped");
                    self.emit_dropped(old.id, &reason, None).await;
                    self.notify(
                        format!("{trigger_label} queue overflowed"),
                        format!(
                            "The queue for trigger \"{trigger_label}\" hit its cap of {cap}; \
                             the oldest waiting fire was dropped: {}",
                            old.summary
                        ),
                    )
                    .await;
                }
            }
            OverflowPolicy::PauseTrigger => {
                let cap = {
                    let mut state = self.state.lock().await;
                    state.queued.push_back(entry);
                    state.policy.max_queued_per_trigger
                };
                // INVARIANT: Pause through the trigger write chokepoint, exactly as a user
                // pause would: the event is the record, and the registry is
                // flipped before this returns so the very next admission
                // decision already sees the trigger paused.
                crate::engine::trigger_writes::TriggerRegistryWriter {
                    event_bus: &self.bus,
                    trigger_configs: &self.trigger_configs,
                    workspace_path: &self.workspace_path,
                    write_lock: &self.trigger_write_lock,
                }
                .write_or_log(
                    crate::engine::trigger_writes::TriggerWrite::Disabled,
                    &trigger_id,
                    serde_json::json!({ "reason": "thread-queue overflow" }),
                    None,
                    "[ThreadQueue] (overflow)",
                )
                .await;
                self.notify(
                    format!("{trigger_label} paused — queue overflow"),
                    format!(
                        "Trigger \"{trigger_label}\" hit its queue cap of {cap} and was \
                         paused. Its queued fires wait in the Thread Queue; resume the \
                         trigger to continue."
                    ),
                )
                .await;
            }
        }
    }

    /// INVARIANT: Admit whatever fits, by priority. Three passes run under one lock:
    ///
    /// 1. **Background reclaim-floor** — admit background up to
    ///    `reserved_background` so user priority can't starve triggers/cron.
    /// 2. **User priority** — admit waiting user-initiated responses (FIFO)
    ///    while the pool has room. A person waits only at true pool-max.
    /// 3. **Background fill** — admit the rest of the background backlog while
    ///    capacity allows.
    ///
    /// Within background, per-trigger FIFO is strict (once a trigger is skipped
    /// — paused or at its cap — every later entry of it is skipped too);
    /// cross-trigger order is best-effort.
    pub async fn drain(self: &Arc<Self>) {
        if let Err(error) = self.load_accepted_inputs().await {
            log_legacy!("[ThreadQueue] Could not load accepted inputs: {}", error);
        }
        let (to_admit, to_drop, woke, user_inputs) = {
            let mut state = self.state.lock().await;
            let running = self.read_user_occupancy(&mut state, None).await;
            let mut to_admit: Vec<QueueEntry> = Vec::new();
            let mut to_drop: Vec<(QueueEntry, String)> = Vec::new();
            let mut user_inputs = Vec::new();
            let mut i = 0;
            while i < state.queued.len() {
                let id = state.queued[i].id;
                if state.accepted_user_inputs.contains(&id)
                    && !self.is_withheld(id)
                    && !self.bus.accepted_input_has_predecessor(id)
                    && self.executor.get().is_some()
                {
                    if matches!(
                        &state.queued[i].request,
                        ThreadQueueRequest::AgentChat {
                            user_addressing: None,
                            ..
                        }
                    ) {
                        match saved_drafts::permission_blocks_input(
                            &self.bus,
                            &state.queued[i].request,
                        )
                        .await
                        {
                            Ok(false) => {}
                            Err(error) => {
                                log_legacy!("[ThreadQueue] Could not check permission card for accepted input {id}: {error}");
                                i += 1;
                                continue;
                            }
                            Ok(true) => {
                                i += 1;
                                continue;
                            }
                        }
                    }
                    match saved_drafts::follows_permission_held_input(&self.pool, id).await {
                        Ok(false) => {}
                        Err(error) => {
                            log_legacy!(
                                "[ThreadQueue] Could not check preceding held input {id}: {error}"
                            );
                            i += 1;
                            continue;
                        }
                        Ok(true) => {
                            i += 1;
                            continue;
                        }
                    }
                    let entry = state.queued.remove(i).expect("queued input exists");
                    if entry.request.coding_agent_command().is_some()
                        || matches!(
                            &entry.request,
                            ThreadQueueRequest::AgentChat {
                                user_addressing: Some(_),
                                ..
                            }
                        )
                    {
                        user_inputs.push((entry, None, None));
                        continue;
                    }
                    let thread_id = entry.thread_id.expect("accepted input has a thread");
                    let gate_id = entry.id;
                    let (wake, ready) = oneshot::channel();
                    state.user_queued.push_back(UserWaiter {
                        entry_id: gate_id,
                        thread_id,
                        summary: entry.summary.clone(),
                        queued_at: entry.queued_at,
                        wake,
                    });
                    let guard = make_user_slot_guard(self.clone(), gate_id);
                    user_inputs.push((entry, Some(guard), Some(ready)));
                } else {
                    i += 1;
                }
            }

            let floor = state.policy.effective_reserved_background();
            self.drain_background_into(&mut state, &running, floor, &mut to_admit, &mut to_drop);
            let woke = self.drain_users(&mut state, &running).await;
            self.drain_background_into(
                &mut state,
                &running,
                usize::MAX,
                &mut to_admit,
                &mut to_drop,
            );

            (to_admit, to_drop, woke, user_inputs)
        };

        for (entry, guard, ready) in user_inputs {
            self.spawn_accepted_user_input(entry, guard, ready);
        }

        for (mut entry, reason) in to_drop {
            if let Some(tx) = entry.completion_tx.take() {
                let _ = tx.send(());
            }
            self.emit_dropped(entry.id, &reason, None).await;
        }
        let woke_any = !woke.is_empty();
        for tx in woke {
            let _ = tx.send(());
        }
        if woke_any {
            self.emit_changed().await;
        }
        for mut entry in to_admit {
            self.prepare_entry(&mut entry.request).await;
            self.emit_admitted(
                entry.id,
                entry.thread_id,
                entry.trigger_id.clone(),
                entry.request.depth(),
                None,
            )
            .await;
            self.spawn_execution(entry);
        }
    }

    async fn holds_accepted_input_for(&self, thread_id: Uuid) -> bool {
        let state = self.state.lock().await;
        state.queued.iter().any(|entry| {
            entry.thread_id == Some(thread_id) && state.accepted_user_inputs.contains(&entry.id)
        })
    }

    /// INVARIANT: Run the executor's admission hook at the request's chain depth.
    ///
    /// `prepare` emits: a sub-thread's eager `MessageReceived` goes out here.
    /// It runs on three different tasks, the submitter's, the drainer's and
    /// `run_now`'s, and only the first of those is inside the fire. Scoping the
    /// hook makes the emitted event carry the same depth whichever admitted it.
    async fn prepare_entry(&self, request: &mut ThreadQueueRequest) {
        let Some(executor) = self.executor.get() else {
            return;
        };
        let depth = request.depth();
        crate::scheduler::user_tasks::EVENT_TRIGGER_DEPTH
            .scope(depth, executor.prepare(request))
            .await;
    }

    fn drain_background_into(
        &self,
        state: &mut QueueState,
        running: &HashMap<Uuid, RunningThread>,
        bg_target: usize,
        to_admit: &mut Vec<QueueEntry>,
        to_drop: &mut Vec<(QueueEntry, String)>,
    ) {
        let mut skipped: HashSet<String> = HashSet::new();
        let mut i = 0;
        while i < state.queued.len() {
            if state.active.len() >= bg_target {
                break;
            }
            let (kind, trigger_id) = {
                let e = &state.queued[i];
                (e.kind, e.trigger_id.clone())
            };
            if state.accepted_user_inputs.contains(&state.queued[i].id) {
                i += 1;
                continue;
            }
            if self.is_withheld(state.queued[i].id)
                || self.bus.accepted_input_has_predecessor(state.queued[i].id)
            {
                if let Some(tid) = &trigger_id {
                    skipped.insert(tid.clone());
                }
                i += 1;
                continue;
            }
            if self.trigger_admission_held(kind) {
                i += 1;
                continue;
            }
            if let Some(ref tid) = trigger_id {
                if skipped.contains(tid) {
                    i += 1;
                    continue;
                }
                // INVARIANT: A registry we could not READ is unknown, never "the trigger
                // is gone": that arm drops the fire. `.ok()` collapsed the two,
                // so one poisoning panic discarded every queued fire in the
                // workspace on the next drain.
                let paused = match self.trigger_configs.read() {
                    Ok(configs) => configs.get(tid).map(|c| c.paused),
                    Err(e) => {
                        log_legacy!(
                            "[ThreadQueue] Trigger registry unreadable ({}); leaving {}'s queued fires in place",
                            e,
                            tid
                        );
                        skipped.insert(tid.clone());
                        i += 1;
                        continue;
                    }
                };
                match paused {
                    None => {
                        if let Some(e) = state.queued.remove(i) {
                            to_drop.push((e, "trigger no longer exists".to_string()));
                        }
                        continue;
                    }
                    Some(true) => {
                        skipped.insert(tid.clone());
                        i += 1;
                        continue;
                    }
                    Some(false) => {}
                }
            }
            let counts = state.counts_for(kind, trigger_id.as_deref(), state.user_active(running));
            match state
                .policy
                .decide_drain(counts, kind, trigger_id.is_some())
            {
                AdmissionDecision::Admit => {
                    if let Some(mut e) = state.queued.remove(i) {
                        state.active.insert(
                            e.id,
                            ActiveSlot {
                                kind: e.kind,
                                trigger_id: e.trigger_id.clone(),
                                completion_tx: e.completion_tx.take(),
                                chain_thread_id: e.thread_id,
                                chain_depth: e.request.depth(),
                            },
                        );
                        to_admit.push(e);
                    }
                }
                _ => {
                    if let Some(tid) = trigger_id {
                        skipped.insert(tid);
                    }
                    i += 1;
                }
            }
        }
    }

    async fn drain_users(
        &self,
        state: &mut QueueState,
        running: &HashMap<Uuid, RunningThread>,
    ) -> Vec<oneshot::Sender<()>> {
        let mut woke = Vec::new();
        while let Some(thread_id) = state.user_queued.front().map(|w| w.thread_id) {
            let besides = state.user_active_besides(running, thread_id);
            if !state.policy.user_can_admit(state.active.len() + besides) {
                break;
            }
            let waiter = state.user_queued.pop_front().expect("front checked above");
            self.reserve_user_slot(state, running, waiter.entry_id, thread_id, waiter.summary)
                .await;
            woke.push(waiter.wake);
        }
        woke
    }

    /// INVARIANT: Force-admit a queued entry, ignoring every cap. User intent ("Run
    /// now" in the Thread Queue panel), and `actor` stamps the admission.
    /// The shutdown hold still applies: it is not a cap.
    pub async fn run_now(
        self: &Arc<Self>,
        entry_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        let mut entry = {
            let mut state = self.state.lock().await;
            let idx = state
                .queued
                .iter()
                .position(|e| e.id == entry_id)
                .ok_or_else(|| "entry is not queued (already running or gone)".to_string())?;
            if self.is_withheld(entry_id) {
                return Err("this entry is being removed".into());
            }
            if state.accepted_user_inputs.contains(&entry_id) {
                return Err(
                    "User inputs run through the user priority gate when capacity is available."
                        .into(),
                );
            }
            if self.bus.accepted_input_has_predecessor(entry_id) {
                return Err("This input must wait for an earlier accepted input to record.".into());
            }
            if self.trigger_admission_held(state.queued[idx].kind) {
                return Err(
                    "trigger admission is held during engine startup or shutdown".to_string(),
                );
            }
            let mut entry = state
                .queued
                .remove(idx)
                .expect("index verified by position()");
            state.active.insert(
                entry.id,
                ActiveSlot {
                    kind: entry.kind,
                    trigger_id: entry.trigger_id.clone(),
                    completion_tx: entry.completion_tx.take(),
                    chain_thread_id: entry.thread_id,
                    chain_depth: entry.request.depth(),
                },
            );
            entry
        };
        self.prepare_entry(&mut entry.request).await;
        self.emit_admitted(
            entry.id,
            entry.thread_id,
            entry.trigger_id.clone(),
            entry.request.depth(),
            actor,
        )
        .await;
        self.spawn_execution(entry);
        Ok(())
    }

    /// Keep these entries from starting until the returned value is dropped. Then
    /// each one whose `thread_queue` row is gone is discarded, and the rest may
    /// start. One that already started carries on.
    pub fn withhold(self: &Arc<Self>, entry_ids: &[Uuid]) -> WithheldEntries {
        if entry_ids.is_empty() {
            return WithheldEntries::none();
        }
        let held = entry_ids.to_vec();
        self.withheld_ids().extend(&held);
        let queue = self.clone();
        WithheldEntries::new(move || {
            tokio::spawn(async move { queue.settle_withheld(held).await });
        })
    }

    async fn settle_withheld(self: &Arc<Self>, held: Vec<Uuid>) {
        const RETRY: Duration = Duration::from_secs(1);
        let kept: HashSet<Uuid> = loop {
            match sqlx::query_scalar("SELECT id FROM thread_queue WHERE id = ANY($1)")
                .bind(&held)
                .fetch_all(&self.pool)
                .await
            {
                Ok(kept) => break kept.into_iter().collect(),
                Err(_) if self.pool.is_closed() => return,
                Err(error) => {
                    log_legacy!("[ThreadQueue] Could not settle withheld entries: {error}");
                    tokio::time::sleep(RETRY).await;
                }
            }
        };
        let discarded: Vec<QueueEntry> = {
            let mut state = self.state.lock().await;
            let mut discarded = Vec::new();
            for id in held.iter().filter(|id| !kept.contains(id)) {
                if let Some(at) = state.queued.iter().position(|entry| entry.id == *id) {
                    state.accepted_user_inputs.remove(id);
                    discarded.extend(state.queued.remove(at));
                }
            }
            discarded
        };
        {
            let mut withheld = self.withheld_ids();
            for id in held {
                if let Some(at) = withheld.iter().position(|other| *other == id) {
                    withheld.swap_remove(at);
                }
            }
        }
        for mut entry in discarded {
            if let Some(tx) = entry.completion_tx.take() {
                let _ = tx.send(());
            }
            self.at_chain_depth(
                entry.request.depth(),
                self.emit_dropped(entry.id, "the thread it came from was deleted", None),
            )
            .await;
        }
        self.drain().await;
    }

    fn withheld_ids(&self) -> std::sync::MutexGuard<'_, Vec<Uuid>> {
        self.withheld
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_withheld(&self, entry_id: Uuid) -> bool {
        self.withheld_ids().contains(&entry_id)
    }

    pub async fn drop_entry(
        self: &Arc<Self>,
        entry_id: Uuid,
        reason: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        let (mut entry, settlement) = {
            let mut state = self.state.lock().await;
            let idx = state
                .queued
                .iter()
                .position(|e| e.id == entry_id)
                .ok_or_else(|| "entry is not queued (already running or gone)".to_string())?;
            let entry = &state.queued[idx];
            let settlement = self
                .at_chain_depth(
                    entry.request.depth(),
                    self.bus
                        .record_queue_drop(entry_id, reason, actor, entry.trigger_id.clone()),
                )
                .await
                .map_err(|error| error.to_string())?;
            state.accepted_user_inputs.remove(&entry_id);
            let entry = state
                .queued
                .remove(idx)
                .expect("index verified by position()");
            (entry, settlement)
        };
        self.bus.dispatch_queue_drop(settlement).await;
        if let Some(tx) = entry.completion_tx.take() {
            let _ = tx.send(());
        }
        Ok(())
    }

    pub async fn complete(self: &Arc<Self>, entry_id: Uuid) {
        self.finish_entry(entry_id, true).await;
    }

    async fn finish_entry(self: &Arc<Self>, entry_id: Uuid, completed: bool) {
        let slot = {
            let mut state = self.state.lock().await;
            let Some(slot) = state.active.get(&entry_id) else {
                return;
            };
            // INVARIANT: Durable membership must disappear before the reservation and
            // completion waiter do. A failed write leaves all three intact.
            if completed {
                if let Err(error) = self
                    .at_chain_depth(
                        slot.chain_depth,
                        self.bus.emit_as_trigger(
                            BusEvent::System(SystemEvent::ThreadQueueCompleted { entry_id }),
                            slot.trigger_id.clone(),
                        ),
                    )
                    .await
                {
                    drop(state);
                    log_legacy!("[ThreadQueue] Completion retained for recovery: {}", error);
                    self.notify(
                        "Queued work needs recovery".into(),
                        "Lucidos could not confirm completion durably. The entry remains in the Thread Queue for recovery.".into(),
                    ).await;
                    return;
                }
            }
            state.active.remove(&entry_id)
        };
        let Some(mut slot) = slot else {
            return;
        };
        if let Some(tid) = slot.chain_thread_id {
            crate::scheduler::user_tasks::forget_chain_depth(tid, entry_id);
        }
        if let Some(tx) = slot.completion_tx.take() {
            let _ = tx.send(());
        }
        self.drain().await;
    }

    /// INVARIANT: Bind the thread a trigger fire just created to its admitted entry.
    ///
    /// A cron / event-trigger entry has no thread at submit time: the fire
    /// creates one only while it executes, so its `ThreadQueueAdmitted` went
    /// out with a `None` thread id and the row stayed unbound. An unbound row
    /// is what left [`Self::recover_persisted_entries`] unable to tell a fire
    /// that already started from one that never did. It re-ran the whole
    /// trigger after a restart. See
    /// `docs/plans/2026-08-25-thread-queue-boot-handoff-for-trigger-fires.md`.
    ///
    /// Re-emitting `ThreadQueueAdmitted` is the carrier: the projection already
    /// COALESCEs the id onto the row, holds the status at `admitted`, and keeps
    /// the original `admitted_at`. Best-effort like every other queue emit, so
    /// an entry already completed or dropped simply matches no row.
    pub async fn record_entry_thread(&self, entry_id: Uuid, thread_id: Uuid) {
        let (trigger_id, chain_depth) = {
            let mut state = self.state.lock().await;
            match state.active.get_mut(&entry_id) {
                Some(slot) => {
                    slot.chain_thread_id = Some(thread_id);
                    crate::scheduler::user_tasks::register_chain_depth(
                        thread_id,
                        entry_id,
                        slot.chain_depth,
                    );
                    (slot.trigger_id.clone(), slot.chain_depth)
                }
                None => (None, 0),
            }
        };
        self.emit_admitted(entry_id, Some(thread_id), trigger_id, chain_depth, None)
            .await;
    }

    fn register_chain_thread(&self, entry_id: Uuid, thread_id: Option<Uuid>, depth: u32) {
        if let Some(tid) = thread_id {
            crate::scheduler::user_tasks::register_chain_depth(tid, entry_id, depth);
        }
    }

    /// INVARIANT: Run an emit at `depth`, for a queue frame that goes out on a task the
    /// fire does not own.
    ///
    /// The same reasoning that makes those frames state their trigger owner
    /// (`docs/adr/0137-a-trigger-never-wakes-itself.md`) applies to the depth.
    /// `ThreadQueueCompleted` comes from the sibling task that joins the work,
    /// so the ambient scope reads 0 there. Two triggers subscribed to it would
    /// then wake each other at depth 1 forever, with nothing to end it.
    async fn at_chain_depth<F: std::future::Future>(&self, depth: u32, fut: F) -> F::Output {
        crate::scheduler::user_tasks::EVENT_TRIGGER_DEPTH
            .scope(depth, fut)
            .await
    }

    pub async fn acquire_user_slot(
        self: &Arc<Self>,
        thread_id: Uuid,
        summary: String,
    ) -> UserSlotGuard {
        self.acquire_user_slot_for_entry(Uuid::new_v4(), thread_id, summary)
            .await
    }

    pub(crate) async fn acquire_user_slot_for_entry(
        self: &Arc<Self>,
        entry_id: Uuid,
        thread_id: Uuid,
        summary: String,
    ) -> UserSlotGuard {
        let wait = {
            let mut state = self.state.lock().await;
            let running = self.read_user_occupancy(&mut state, Some(thread_id)).await;
            let besides = state.user_active_besides(&running, thread_id);
            if state.policy.user_can_admit(state.active.len() + besides) {
                self.reserve_user_slot(&mut state, &running, entry_id, thread_id, summary)
                    .await;
                None
            } else {
                let (tx, rx) = oneshot::channel();
                state.user_queued.push_back(UserWaiter {
                    entry_id,
                    thread_id,
                    summary,
                    queued_at: Utc::now(),
                    wake: tx,
                });
                Some(rx)
            }
        };
        // INVARIANT: Own the reservation before the next await, so cancelling anything
        // below releases it instead of stranding it. See the doc comment.
        let guard = make_user_slot_guard(self.clone(), entry_id);
        self.emit_changed().await;
        if let Some(rx) = wait {
            let _ = rx.await;
        }
        guard
    }

    /// INVARIANT: Record an admission. On a thread already `running` the reservation is
    /// born seen: the thread's status holds the slot. Any other reservation
    /// counts until its thread starts a turn. The await reads the thread's
    /// high-water mark and inserts nothing, so a cancel there leaves no trace.
    async fn reserve_user_slot(
        &self,
        state: &mut QueueState,
        running: &HashMap<Uuid, RunningThread>,
        entry_id: Uuid,
        thread_id: Uuid,
        summary: String,
    ) {
        let seen = running.contains_key(&thread_id);
        let after_seq = if seen {
            0
        } else {
            self.thread_high_water(thread_id).await
        };
        state.user_reservations.insert(
            entry_id,
            UserReservation {
                thread_id,
                summary,
                admitted_at: Utc::now(),
                after_seq,
                seen,
            },
        );
    }

    /// INVARIANT: The thread's highest event sequence. A failed read returns 0, so the
    /// reservation counts as seen by the thread's next status read: an unknown
    /// admits rather than holding a slot nobody can release.
    async fn thread_high_water(&self, thread_id: Uuid) -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(sequence), 0) FROM events \
             WHERE aggregate = 'thread' AND aggregate_id = $1",
        )
        .bind(thread_id.to_string())
        .fetch_one(&self.pool)
        .await
        .unwrap_or_else(|e| {
            log_legacy!(
                "[ThreadQueue] high-water read failed for {}: {}",
                thread_id,
                e
            );
            0
        })
    }

    async fn read_user_occupancy(
        &self,
        state: &mut QueueState,
        candidate: Option<Uuid>,
    ) -> HashMap<Uuid, RunningThread> {
        let admitted: Vec<Uuid> = state
            .user_reservations
            .values()
            .map(|r| r.thread_id)
            .chain(state.user_queued.iter().map(|w| w.thread_id))
            .chain(candidate)
            .collect();
        let running: HashMap<Uuid, RunningThread> =
            match sqlx::query_as::<_, (Uuid, String, DateTime<Utc>)>(&format!(
                "SELECT thread_id, \
                    COALESCE(NULLIF(title, ''), NULLIF(first_message, ''), ''), \
                    COALESCE(last_revived_at, created_at) \
                 FROM thread_summaries \
                 WHERE status = {} AND (initiator = 'user' OR thread_id = ANY($1))",
                ThreadStatus::Running.sql_literal()
            ))
            .bind(&admitted)
            .fetch_all(&self.pool)
            .await
            {
                Ok(rows) => rows
                    .into_iter()
                    .map(|(tid, summary, revived_at)| {
                        let summary = truncate_summary(summary.trim());
                        (
                            tid,
                            RunningThread {
                                summary,
                                revived_at,
                            },
                        )
                    })
                    .collect(),
                Err(e) => {
                    log_legacy!("[ThreadQueue] user occupancy read failed: {}", e);
                    return HashMap::new();
                }
            };
        for r in state.user_reservations.values_mut() {
            if running.contains_key(&r.thread_id) {
                r.seen = true;
            }
        }

        let (ids, threads, after): (Vec<Uuid>, Vec<String>, Vec<i64>) = state
            .user_reservations
            .iter()
            .filter(|(_, r)| !r.seen)
            .map(|(id, r)| (*id, r.thread_id.to_string(), r.after_seq))
            .fold(
                (Vec::new(), Vec::new(), Vec::new()),
                |(mut ids, mut threads, mut after), (id, tid, seq)| {
                    ids.push(id);
                    threads.push(tid);
                    after.push(seq);
                    (ids, threads, after)
                },
            );
        if ids.is_empty() {
            return running;
        }
        match sqlx::query_scalar::<_, Uuid>(
            "SELECT r.entry_id \
             FROM unnest($1::uuid[], $2::text[], $3::bigint[]) AS r(entry_id, thread, after_seq) \
             WHERE EXISTS ( \
                 SELECT 1 FROM events e \
                 WHERE e.aggregate = 'thread' AND e.aggregate_id = r.thread \
                   AND e.sequence > r.after_seq AND e.event_type = ANY($4) \
             )",
        )
        .bind(&ids)
        .bind(&threads)
        .bind(&after)
        .bind(TURN_START_EVENT_TYPES)
        .fetch_all(&self.pool)
        .await
        {
            Ok(seen) => {
                for id in seen {
                    if let Some(r) = state.user_reservations.get_mut(&id) {
                        r.seen = true;
                    }
                }
            }
            Err(e) => log_legacy!("[ThreadQueue] reservation read failed: {}", e),
        }
        running
    }

    async fn release_user_slot(self: &Arc<Self>, entry_id: Uuid) {
        let removed = {
            let mut state = self.state.lock().await;
            if state.user_reservations.remove(&entry_id).is_some() {
                true
            } else {
                let before = state.user_queued.len();
                state.user_queued.retain(|w| w.entry_id != entry_id);
                state.user_queued.len() != before
            }
        };
        if removed {
            self.emit_changed().await;
            self.drain().await;
        }
    }

    pub async fn user_entries(&self) -> Vec<UserQueueEntry> {
        let mut state = self.state.lock().await;
        let running = self.read_user_occupancy(&mut state, None).await;
        let mut out = Vec::with_capacity(
            running.len() + state.user_reservations.len() + state.user_queued.len(),
        );
        for (tid, thread) in running {
            out.push(UserQueueEntry {
                id: tid,
                thread_id: tid,
                summary: thread.summary,
                status: "admitted",
                queued_at: thread.revived_at,
                admitted_at: Some(thread.revived_at),
            });
        }
        for (id, r) in state.user_reservations.iter().filter(|(_, r)| !r.seen) {
            out.push(UserQueueEntry {
                id: *id,
                thread_id: r.thread_id,
                summary: r.summary.clone(),
                status: "admitted",
                queued_at: r.admitted_at,
                admitted_at: Some(r.admitted_at),
            });
        }
        for w in &state.user_queued {
            out.push(UserQueueEntry {
                id: w.entry_id,
                thread_id: w.thread_id,
                summary: w.summary.clone(),
                status: "queued",
                queued_at: w.queued_at,
                admitted_at: None,
            });
        }
        out
    }

    pub async fn snapshot(&self) -> Result<ThreadQueueSnapshot, sqlx::Error> {
        let mut entries: Vec<ThreadQueueEntryView> = sqlx::query_as(
            "SELECT id, kind, trigger_id, trigger_name, thread_id, summary, status, queued_at, admitted_at \
             FROM thread_queue ORDER BY sequence",
        )
        .fetch_all(&self.pool)
        .await?;
        let ordinary: HashMap<Uuid, bool> = sqlx::query_as::<_, (Uuid, bool)>(
            "SELECT q.id, EXISTS(SELECT 1 FROM events recorded WHERE recorded.id=(accepted.payload->'data'->>'message_event_id')::uuid) \
             FROM thread_queue q JOIN events accepted ON accepted.event_type='OrdinarySubmissionAccepted' \
             AND accepted.payload->'data'->>'entry_id'=q.id::text",
        ).fetch_all(&self.pool).await?.into_iter().collect();
        let users = self.user_entries().await;
        entries.retain_mut(|entry| {
            if let Some(recorded) = ordinary.get(&entry.id) {
                entry.kind = "user-chat".into();
                if *recorded
                    && users.iter().any(|user| {
                        user.id == user.thread_id && Some(user.thread_id) == entry.thread_id
                    })
                {
                    return false;
                }
            }
            true
        });
        for u in users {
            if let Some(entry) = entries.iter_mut().find(|entry| entry.id == u.id) {
                entry.status = u.status.to_string();
                entry.admitted_at = u.admitted_at;
                continue;
            }
            entries.push(ThreadQueueEntryView {
                id: u.id,
                kind: "user-chat".to_string(),
                trigger_id: None,
                trigger_name: None,
                thread_id: Some(u.thread_id),
                summary: u.summary,
                status: u.status.to_string(),
                queued_at: u.queued_at,
                admitted_at: u.admitted_at,
            });
        }
        let policy = self.policy().await;
        Ok(ThreadQueueSnapshot { entries, policy })
    }

    pub fn spawn_drain_hint_subscriber(self: &Arc<Self>) {
        let rx = self.bus.subscribe();
        tokio::spawn(self.clone().run_drain_hints(rx));
    }

    async fn run_drain_hints(
        self: Arc<Self>,
        mut rx: tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
    ) {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match rx.recv().await {
                Ok(emitted) => {
                    if self.is_occupancy_hint(&emitted).await {
                        self.occupancy_moved().await;
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    log_legacy!(
                        "[ThreadQueue] drain hint subscriber lagged by {} events; draining",
                        n
                    );
                    self.occupancy_moved().await;
                }
                Err(RecvError::Closed) => {
                    log_legacy!("[ThreadQueue] drain hint channel closed — exiting");
                    break;
                }
            }
        }
    }

    async fn is_occupancy_hint(&self, emitted: &crate::engine::event_bus::EmittedEvent) -> bool {
        let BusEvent::Thread {
            thread_id, event, ..
        } = &emitted.typed
        else {
            return false;
        };
        if emitted.seq.is_none() || !moves_user_occupancy(event) {
            return false;
        }
        let user_started = emitted
            .aggregate
            .as_ref()
            .is_none_or(|a| a.initiator == crate::core::store::LegacyInitiator::User);
        user_started
            || self
                .state
                .lock()
                .await
                .user_reservations
                .values()
                .any(|r| r.thread_id == *thread_id)
    }

    async fn occupancy_moved(self: &Arc<Self>) {
        self.emit_changed().await;
        self.drain().await;
    }

    async fn emit_changed(&self) {
        self.bus
            .emit_or_log(
                BusEvent::System(SystemEvent::ThreadQueueChanged {}),
                "[ThreadQueue] ThreadQueueChanged",
            )
            .await;
    }

    fn spawn_accepted_user_input(
        self: &Arc<Self>,
        entry: QueueEntry,
        guard: Option<UserSlotGuard>,
        ready: Option<oneshot::Receiver<()>>,
    ) {
        let Some(executor) = self.executor.get().cloned() else {
            return;
        };
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut slot = guard;
            if let Some(ready) = ready {
                if ready.await.is_err() {
                    return;
                }
            }
            let Some(thread_id) = entry.thread_id else {
                return;
            };
            let message_id = saved_drafts::message_id(&entry.request).and_then(Result::ok);
            let _awake = crate::core::keep_awake::hold(
                crate::core::keep_awake::Work::QueueEntry,
                entry.id.to_string(),
            );
            let outcome = async {
                mgr.bus
                    .emit(BusEvent::System(SystemEvent::ThreadQueueAdmitted {
                        entry_id: entry.id,
                        thread_id: Some(thread_id),
                        actor: None,
                    }))
                    .await?;
                let mut deliveries = mgr.bus.subscribe();
                let work = ExecutableEntry {
                    id: entry.id,
                    request: entry.request,
                };
                let executed = tokio::spawn(async move { executor.execute(work).await }).await;
                if !matches!(executed, Ok(Ok(()))) {
                    if let Err(join_err) = &executed {
                        if join_err.is_panic() {
                            crate::internal_faults::record_pending(
                                crate::internal_faults::FaultKind::TaskPanic,
                            );
                        }
                        log_legacy!(
                            "[ThreadQueue] Ordinary input {} execution ended abnormally: {:?}",
                            entry.id,
                            join_err
                        );
                    }
                    let recorded = match message_id {
                        Some(id) => mgr.recorded_chat_outcome(thread_id, id).await,
                        None => false,
                    };
                    if !recorded {
                        executed??;
                    }
                } else if let Some(message) = message_id {
                    drop(slot.take());
                    mgr.wait_for_held_input_receipt(thread_id, message, &mut deliveries)
                        .await?;
                }
                mgr.bus
                    .emit(BusEvent::System(SystemEvent::ThreadQueueCompleted {
                        entry_id: entry.id,
                    }))
                    .await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            }
            .await;
            match outcome {
                Ok(()) => {
                    mgr.state
                        .lock()
                        .await
                        .accepted_user_inputs
                        .remove(&entry.id);
                }
                Err(error) => {
                    log_legacy!(
                        "[ThreadQueue] Ordinary input retained for recovery: {}",
                        error
                    );
                    mgr.notify(
                        "Accepted input needs recovery".into(),
                        "Lucidos could not finish the accepted input durably. It remains in the Thread Queue for recovery.".into(),
                    ).await;
                }
            }
        });
    }

    async fn wait_for_held_input_receipt(
        &self,
        thread_id: Uuid,
        message: Uuid,
        deliveries: &mut tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !saved_drafts::permission_held_message_exists(&self.pool, message).await? {
            return Ok(());
        }
        use tokio::sync::broadcast::error::RecvError;
        while !saved_drafts::accepted_input_recorded(&self.pool, message).await? {
            loop {
                match deliveries.recv().await {
                    Ok(delivery)
                        if delivery.seq.is_some()
                            && matches!(delivery.typed,
                        BusEvent::Thread { thread_id: owner, .. } if owner == thread_id) =>
                    {
                        break
                    }
                    Err(RecvError::Lagged(_)) => break,
                    Err(RecvError::Closed) => {
                        return Err("event bus closed before input receipt".into())
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// INVARIANT: Spawn admitted work and release its slot after durable execution.
    /// Failed persistence and chat panics retain work for recovery. A
    /// coding-agent start parked on the owner's card completes.
    ///
    /// **The spawn is where the chain used to end.** `EVENT_TRIGGER_DEPTH`
    /// follows an await chain and not a `tokio::spawn`, so execution read 0
    /// while the `prepare` beside it read the fire's depth. Re-establishing the
    /// scope here, from the value the request carries, is what lets
    /// the depth cap end a loop that passes through spawned work.
    /// Work that spawns AGAIN inside itself is covered by the per-thread
    /// registration below, not by this scope.
    fn spawn_execution(self: &Arc<Self>, entry: QueueEntry) {
        let entry_id = entry.id;
        let Some(executor) = self.executor.get().cloned() else {
            log_legacy!(
                "[ThreadQueue] No executor installed — entry {} stays admitted unexecuted",
                entry_id
            );
            return;
        };
        let depth = entry.request.depth();
        let chat_request = matches!(&entry.request, ThreadQueueRequest::AgentChat { .. });
        let chat_identity = match &entry.request {
            ThreadQueueRequest::AgentChat {
                thread_id,
                event_id: Some(id),
                ..
            } => Uuid::parse_str(id).ok().map(|id| (*thread_id, id)),
            _ => None,
        };
        self.register_chain_thread(entry.id, entry.thread_id, depth);
        let executable = ExecutableEntry {
            id: entry.id,
            request: entry.request,
        };
        let mgr = self.clone();
        let dispatch = self.clone();
        let work = tokio::spawn(crate::scheduler::user_tasks::EVENT_TRIGGER_DEPTH.scope(
            depth,
            async move {
                let expired = dispatch
                    .drop_retry_if_expired(executable.id, &executable.request)
                    .await?;
                if !expired {
                    executor.execute(executable).await?;
                }
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(!expired)
            },
        ));
        let awake = crate::core::keep_awake::hold(
            crate::core::keep_awake::Work::QueueEntry,
            entry_id.to_string(),
        );
        tokio::spawn(async move {
            let _awake = awake;
            let outcome = work.await;
            match outcome {
                Ok(Ok(completed)) => mgr.finish_entry(entry_id, completed).await,
                Ok(Err(error)) => {
                    if crate::engine::start_failure::awaits_owner(error.as_ref()) {
                        mgr.finish_entry(entry_id, true).await;
                        return;
                    }
                    if let Some((thread_id, message_id)) = chat_identity {
                        if mgr.recorded_chat_outcome(thread_id, message_id).await {
                            mgr.finish_entry(entry_id, true).await;
                            return;
                        }
                    }
                    // INVARIANT: Keep the admitted row and slot for recovery. Neither a
                    // failed deadline query nor an unpersisted execution
                    // outcome authorizes completing the only durable work.
                    log_legacy!(
                        "[ThreadQueue] Entry {} retained for recovery: {}",
                        entry_id,
                        error
                    );
                    mgr.notify(
                        "Queued work needs recovery".into(),
                        "Lucidos could not finish the queued work durably. The entry remains in the Thread Queue for recovery.".into(),
                    ).await;
                }
                Err(join_err) => {
                    if join_err.is_panic() {
                        crate::internal_faults::record_pending(
                            crate::internal_faults::FaultKind::TaskPanic,
                        );
                        log_legacy!(
                            "[ThreadQueue] Entry {} execution panicked: {:?}",
                            entry_id,
                            join_err
                        );
                    }
                    if let Some((thread_id, message_id)) = chat_identity {
                        if mgr.recorded_chat_outcome(thread_id, message_id).await {
                            mgr.finish_entry(entry_id, true).await;
                            return;
                        }
                    }
                    if chat_request {
                        mgr.notify(
                            "Queued chat needs recovery".into(),
                            "Lucidos could not finish the queued chat. It remains in the Thread Queue for recovery.".into(),
                        ).await;
                    } else {
                        mgr.complete(entry_id).await;
                    }
                }
            }
        });
    }

    /// INVARIANT: Rebuild in-memory state from the `thread_queue` projection. Called at
    /// boot BEFORE any submission path is live (scheduler not started), so
    /// per-trigger FIFO holds across the restart:
    ///
    /// - `queued` rows load back into the in-memory queue (no re-emit).
    /// - `admitted` rows are work the previous process had already started.
    ///   Chat requests with an identity hand off only when that message was
    ///   recorded. Spawn kinds and legacy chat requests use thread existence
    ///   instead. Thread-level recovery (CC auto-resume / chat settle) owns
    ///   recorded work; otherwise it re-queues. A trigger entry can re-queue only once: scripts
    ///   create no thread even when side effects have already happened.
    ///
    /// Draining starts separately via [`Self::start_draining`] once trigger
    /// configs are loaded.
    pub async fn recover_persisted_entries(self: &Arc<Self>) {
        #[derive(sqlx::FromRow)]
        struct Row {
            id: Uuid,
            kind: String,
            trigger_id: Option<String>,
            trigger_name: Option<String>,
            thread_id: Option<Uuid>,
            summary: String,
            request: serde_json::Value,
            status: String,
            queued_at: DateTime<Utc>,
            requeued: bool,
            archived: bool,
            saved_event_id: Option<Uuid>,
            saved_thread_id: Option<Uuid>,
            saved_request: Option<serde_json::Value>,
            accepted_input: bool,
            ordinary_input: bool,
            ordinary_request: Option<serde_json::Value>,
        }
        let rows: Vec<Row> = match sqlx::query_as(QUEUE_RECOVERY_SQL)
            .fetch_all(&self.pool)
            .await
        {
            Ok(r) => r,
            Err(e) => {
                log_legacy!(
                    "[ThreadQueue] recover_persisted_entries query failed: {}",
                    e
                );
                return;
            }
        };
        if rows.is_empty() {
            return;
        }
        log_legacy!(
            "[ThreadQueue] Recovering {} persisted entr(ies) from thread_queue",
            rows.len()
        );

        // INVARIANT: Cron coalescing on recovery: rows arrive oldest-first (ORDER BY
        // sequence). The first cron row of a trigger to go BACK IN THE QUEUE is
        // kept. Any later one is a duplicate scheduled fire, so drop it and
        // reboots stay cron-idempotent.
        //
        // A trigger enters this set only where an entry is actually pushed
        // below, never on the handoff path. A handed-off fire already ran, so
        // letting it consume the trigger's slot would drop a sibling row that
        // never ran and still owes a run.
        let mut seen_cron: HashSet<String> = HashSet::new();

        for row in rows {
            if row.ordinary_input
                && self
                    .state
                    .lock()
                    .await
                    .accepted_user_inputs
                    .contains(&row.id)
            {
                continue;
            }
            // INVARIANT: Queue sequence is its own counter. Only the FIRST originating
            // event authorizes recovery: a later requeue cannot renew archived
            // authority. Missing provenance after restore also fails closed.
            // Announce the cancellation so its projection disappears durably;
            // an unsuccessful emit never puts the entry in this boot's queue.
            if row.archived {
                self.bus
                    .emit_or_log(
                        BusEvent::System(SystemEvent::ThreadQueueDropped {
                            entry_id: row.id,
                            reason: "snapshot-restored".into(),
                            actor: None,
                        }),
                        "[ThreadQueue] Drop restored queue history",
                    )
                    .await;
                continue;
            }
            if let (Some(event_id), Some(thread_id)) = (row.saved_event_id, row.saved_thread_id) {
                let valid = row.saved_request.as_ref() == Some(&row.request)
                    && saved_drafts::validate_saved_request(&row.request, event_id, thread_id)
                        .is_ok();
                if !valid {
                    if let Err(error) = self.notify_invalid_accepted_input(row.id, thread_id).await
                    {
                        log_legacy!(
                            "[ThreadQueue] Could not report invalid accepted draft {}: {}",
                            row.id,
                            error
                        );
                    }
                    continue;
                }
            }
            if row.ordinary_input && row.ordinary_request.as_ref() != Some(&row.request) {
                if let Some(thread_id) = row.thread_id {
                    if let Err(error) = self.notify_invalid_accepted_input(row.id, thread_id).await
                    {
                        log_legacy!(
                            "[ThreadQueue] Could not report invalid ordinary input: {}",
                            error
                        );
                    }
                }
                continue;
            }
            let request: ThreadQueueRequest = match serde_json::from_value(row.request) {
                Ok(r) => r,
                Err(e) => {
                    log_legacy!(
                        "[ThreadQueue] Entry {} has unparseable request ({}) — dropping",
                        row.id,
                        e
                    );
                    self.emit_dropped(row.id, "unparseable request after restart", None)
                        .await;
                    continue;
                }
            };
            let kind = request.kind();
            debug_assert_eq!(kind.as_str(), row.kind);

            // INVARIANT: Deliberately NOT re-registering the chain depth here. A row that
            // hands off below completes without an in-memory slot, so nothing
            // would ever clear the binding. It would outlive the work, and a
            // later user Continue on that thread would inherit a chain it has
            // nothing to do with. A row that RE-QUEUES needs no help: it
            // registers when it is admitted. What survives the restart is the
            // depth on the request, which is the half that has to.
            //
            // So work handed to thread recovery resumes at depth 0. That is
            // safe because the resume is gated on cause (CLAUDE.md § Engine
            // Statelessness): a crash leaves the manual Continue button, so a
            // loop cannot restart itself into a fresh budget.
            if kind == ThreadQueueKind::Cron {
                if let Some(tid) = row.trigger_id.as_deref() {
                    if seen_cron.contains(tid) {
                        self.emit_dropped(
                            row.id,
                            "coalesced on recovery — duplicate scheduled fire",
                            None,
                        )
                        .await;
                        continue;
                    }
                }
            }

            let requeue = if row.status == "queued" && !row.accepted_input {
                false
            } else {
                let thread_exists = if let Some(recorded) =
                    self.queued_chat_message_recorded(&request).await
                {
                    match recorded {
                        Ok(recorded) => recorded,
                        Err(error) => {
                            log_legacy!(
                                "[ThreadQueue] Could not check queued chat entry {}: {}",
                                row.id,
                                error
                            );
                            continue;
                        }
                    }
                } else {
                    match row.thread_id {
                        Some(tid) => {
                            match sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM thread_summaries WHERE thread_id = $1)",
                        )
                        .bind(tid)
                        .fetch_one(&self.pool)
                        .await
                        {
                            Ok(exists) => exists,
                            Err(e) => {
                                log_legacy!(
                                    "[ThreadQueue] thread_summaries probe failed for entry {} (thread {}): {}, re-queuing",
                                    row.id,
                                    tid,
                                    e
                                );
                                false
                            }
                        }
                        }
                        None => false,
                    }
                };
                if thread_exists {
                    // INVARIANT: The work happened, so thread-level recovery owns it. This
                    // is the ONLY thing standing between a trigger fire that
                    // parked on a question and a second identical run of it:
                    // parking emits no terminal event, so nothing ever
                    // completed the entry and the row is still `admitted`.
                    log_legacy!(
                        "[ThreadQueue] Entry {} ({}) already materialized thread {:?}, handing off to thread recovery",
                        row.id,
                        kind.as_str(),
                        row.thread_id
                    );
                    self.bus
                        .emit_or_log_as_trigger(
                            BusEvent::System(SystemEvent::ThreadQueueCompleted {
                                entry_id: row.id,
                            }),
                            "[ThreadQueue] ThreadQueueCompleted (boot handoff)",
                            row.trigger_id.clone(),
                        )
                        .await;
                    continue;
                }
                match self.drop_retry_if_expired(row.id, &request).await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => {
                        log_legacy!(
                            "[ThreadQueue] Failed to check recovered retry deadline for {}: {}",
                            row.id,
                            error
                        );
                        continue;
                    }
                }
                if let Some(trigger_id) = row.trigger_id.as_deref().filter(|_| row.requeued) {
                    if let Err(error) = self.drop_interrupted_entry(
                        row.id,
                        trigger_id,
                        None,
                        "requeue-cut-again",
                        "An engine restart interrupted this run twice. Lucidos will not run it again until its next fire.",
                    ).await {
                        log_legacy!("[ThreadQueue] Failed to report repeated interruption for {}: {}", row.id, error);
                    }
                    continue;
                }
                row.status != "queued"
            };

            let entry = QueueEntry {
                id: row.id,
                kind,
                trigger_id: row.trigger_id,
                trigger_name: row.trigger_name,
                thread_id: row.thread_id,
                summary: row.summary,
                request,
                queued_at: if requeue { Utc::now() } else { row.queued_at },
                completion_tx: None,
            };
            if requeue {
                if let Err(error) = self.try_emit_queued(&entry, true, None).await {
                    log_legacy!(
                        "[ThreadQueue] Failed to persist boot requeue for {}: {}",
                        entry.id,
                        error
                    );
                    continue;
                }
            }
            if kind == ThreadQueueKind::Cron {
                if let Some(tid) = entry.trigger_id.clone() {
                    seen_cron.insert(tid);
                }
            }
            if row.accepted_input {
                if let ThreadQueueRequest::AgentChat {
                    thread_id,
                    event_id: Some(id),
                    ..
                } = &entry.request
                {
                    let Ok(message) = Uuid::parse_str(id) else {
                        self.notify("Accepted input needs recovery".into(), "The accepted input has an invalid message identity and was kept in the Thread Queue.".into()).await;
                        continue;
                    };
                    match saved_drafts::permission_held_message_exists(&self.pool, message).await {
                        Ok(false) => self
                            .bus
                            .restore_accepted_input_turn(entry.id, *thread_id, message),
                        Ok(true) => {}
                        Err(error) => {
                            log_legacy!("[ThreadQueue] Could not read held input {message} during recovery: {error}");
                            continue;
                        }
                    }
                }
            }
            let mut state = self.state.lock().await;
            if row.ordinary_input && !state.accepted_user_inputs.insert(entry.id) {
                continue;
            }
            if !state.active.contains_key(&entry.id)
                && !state.queued.iter().any(|queued| queued.id == entry.id)
            {
                state.queued.push_back(entry);
            }
        }
    }

    /// INVARIANT: Kick off the drain loop: an immediate drain (queued backlog from the
    /// previous process), then the periodic safety-net drain + delay
    /// notification check. Call AFTER the scheduler has replayed trigger
    /// configs — drain consults them for pause/deletion.
    pub fn start_draining(self: &Arc<Self>) {
        self.boot_recovery
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let mgr = self.clone();
        let mut events = self.bus.subscribe();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(DRAIN_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = interval.tick() => {},
                    _ = mgr.bus.input_order.successor_released.notified() => {},
                    event = events.recv() => match event {
                        Ok(event) if matches!(event.typed, BusEvent::System(SystemEvent::DraftSubmissionAccepted { .. } | SystemEvent::OrdinarySubmissionAccepted { .. } | SystemEvent::ThreadQueueCompleted { .. })) => {},
                        Ok(event) => {
                            let BusEvent::Thread { thread_id, ref event, .. } = event.typed else {
                                continue;
                            };
                            if !saved_drafts::may_release_permission_input(event)
                                || !mgr.holds_accepted_input_for(thread_id).await
                            {
                                continue;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {},
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    },
                }
                mgr.drain().await;
                let due = {
                    let mut state = mgr.state.lock().await;
                    mgr.delay_notifications_due(&mut state, Utc::now())
                };
                for (title, message) in due {
                    mgr.notify(title, message).await;
                }
            }
        });
    }

    fn delay_notifications_due(
        &self,
        state: &mut QueueState,
        now: DateTime<Utc>,
    ) -> Vec<(String, String)> {
        let mut oldest: HashMap<String, (DateTime<Utc>, usize)> = HashMap::new();
        for e in &state.queued {
            if let Some(ref tid) = e.trigger_id {
                let slot = oldest.entry(tid.clone()).or_insert((e.queued_at, 0));
                slot.0 = slot.0.min(e.queued_at);
                slot.1 += 1;
            }
        }
        let mut due = Vec::new();
        for (tid, (oldest_at, count)) in oldest {
            let waited = (now - oldest_at).to_std().unwrap_or_default();
            if waited < DELAY_ALERT_WAIT
                || self.trigger_paused(&tid)
                || !state.delay_cooldown_elapsed(&tid)
            {
                continue;
            }
            let label = self.trigger_name(&tid).unwrap_or_else(|| tid.clone());
            due.push((
                format!("{label} is significantly delayed"),
                format!(
                    "Trigger \"{label}\"'s oldest fire has waited {} min in the Thread \
                     Queue ({count} waiting).",
                    waited.as_secs() / 60
                ),
            ));
        }
        due
    }

    // INVARIANT: An entry's three lifecycle frames state whose fire they belong to, taken
    // from the entry itself. None of them can read it off the ambient scope.
    // `ThreadQueued` runs before the fire, and `ThreadQueueCompleted` on the
    // sibling task that joins it. A sub-thread the fire submits is submitted
    // inline, so it would inherit a marker it must not have. See
    // `EventBus::emit_as_trigger`.
    //
    // `ThreadQueueDropped` passes `None` on purpose. A dropped entry never
    // fired, so it emitted nothing and there is no self-wake to suppress. The
    // trigger should still hear that a fire of its was coalesced away.

    async fn emit_queued(&self, entry: &QueueEntry, requeued: bool, actor: Option<MessageOrigin>) {
        if let Err(error) = self.try_emit_queued(entry, requeued, actor).await {
            log_legacy!("[ThreadQueue] Cannot persist queued entry: {}", error);
        }
    }

    async fn try_emit_queued(
        &self,
        entry: &QueueEntry,
        requeued: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let request_json = serde_json::to_value(&entry.request)?;
        let depth = entry.request.depth();
        self.at_chain_depth(
            depth,
            self.bus.emit_as_trigger(
                BusEvent::System(SystemEvent::ThreadQueued {
                    entry_id: entry.id,
                    kind: entry.kind,
                    trigger_id: entry.trigger_id.clone(),
                    trigger_name: entry.trigger_name.clone(),
                    thread_id: entry.thread_id,
                    summary: entry.summary.clone(),
                    request: request_json,
                    requeued,
                    actor,
                }),
                entry.trigger_id.clone(),
            ),
        )
        .await?;
        Ok(())
    }

    async fn emit_admitted(
        &self,
        entry_id: Uuid,
        thread_id: Option<Uuid>,
        trigger_id: Option<String>,
        depth: u32,
        actor: Option<MessageOrigin>,
    ) {
        self.at_chain_depth(
            depth,
            self.bus.emit_or_log_as_trigger(
                BusEvent::System(SystemEvent::ThreadQueueAdmitted {
                    entry_id,
                    thread_id,
                    actor,
                }),
                "[ThreadQueue] ThreadQueueAdmitted",
                trigger_id,
            ),
        )
        .await;
    }

    async fn emit_dropped(&self, entry_id: Uuid, reason: &str, actor: Option<MessageOrigin>) {
        match self
            .bus
            .record_queue_drop(entry_id, reason, actor, None)
            .await
        {
            Ok(settlement) => self.bus.dispatch_queue_drop(settlement).await,
            Err(error) => log_legacy!("[ThreadQueue] Cannot record drop {entry_id}: {error}"),
        }
    }

    /// INVARIANT: Persist the notice before removing the entry. A deterministic notice
    /// id makes a crash between those writes safe to replay at the next boot.
    async fn drop_interrupted_entry(
        &self,
        entry_id: Uuid,
        trigger_id: &str,
        cut_thread: Option<Uuid>,
        reason: &str,
        message: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::scheduler::notifications::{NavigateTarget, NavigateUi, Tap};
        use crate::scheduler::user_tasks::{emit_trigger_notification, TriggerNotification};

        let notice_id = Uuid::new_v5(&entry_id, reason.as_bytes());
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'NotificationCreated' \
             AND payload->'data'->>'id' = $1)",
        )
        .bind(notice_id.to_string())
        .fetch_one(&self.pool)
        .await?;
        if !exists {
            let configured_name = self
                .trigger_configs
                .read()
                .unwrap()
                .get(trigger_id)
                .map(|config| config.name.clone());
            // INVARIANT: The registry is still empty during queue recovery. Its stored
            // queue label survives deleted triggers and that boot ordering.
            let name = match configured_name {
                Some(name) => name,
                None => sqlx::query_scalar::<_, Option<String>>(
                    "SELECT trigger_name FROM thread_queue WHERE id = $1",
                )
                .bind(entry_id)
                .fetch_optional(&self.pool)
                .await?
                .flatten()
                .unwrap_or_else(|| "Trigger".into()),
            };
            let notice = TriggerNotification::with_id(
                notice_id,
                &format!("{name}: run interrupted"),
                message,
            );
            let tap = cut_thread.map_or(Tap::Modal, |thread| Tap::Navigate {
                to: Box::new(NavigateUi {
                    target: NavigateTarget::Thread,
                    id: Some(thread.to_string()),
                    ..Default::default()
                }),
            });
            emit_trigger_notification(&self.bus, trigger_id, &notice, cut_thread, tap).await?;
            if let Some(engine) = self.engine.get().and_then(Weak::upgrade) {
                crate::scheduler::push::send_push_to_all(
                    &engine,
                    &notice.title,
                    &notice.message,
                    Some(notice.id),
                );
            }
        }
        self.bus
            .emit(BusEvent::System(SystemEvent::ThreadQueueDropped {
                entry_id,
                reason: reason.into(),
                actor: None,
            }))
            .await?;
        Ok(())
    }

    async fn notify(&self, title: String, message: String) {
        let id = Uuid::new_v4();
        let tap = crate::scheduler::notifications::Tap::Navigate {
            to: Box::new(crate::scheduler::notifications::NavigateUi {
                target: crate::scheduler::notifications::NavigateTarget::ThreadQueue,
                ..Default::default()
            }),
        };
        self.bus
            .emit_or_log(
                BusEvent::System(SystemEvent::NotificationCreated {
                    id: id.to_string(),
                    title: title.clone(),
                    message: message.clone(),
                    task_id: None,
                    app_id: None,
                    thread_id: None,
                    event_id: None,
                    tap: tap.clone(),
                    actor: None,
                    audience: None,
                    push_group: None,
                }),
                "[ThreadQueue] NotificationCreated",
            )
            .await;
        if let Some(engine) = self.engine.get().and_then(Weak::upgrade) {
            crate::scheduler::push::send_push_to_all_with_app(
                &engine,
                &title,
                &message,
                Some(id),
                None,
                None,
                None,
                tap,
            );
        }
    }
}

fn make_user_slot_guard(queue: Arc<ThreadQueue>, entry_id: Uuid) -> UserSlotGuard {
    UserSlotGuard::new(move || {
        tokio::spawn(async move {
            queue.release_user_slot(entry_id).await;
        });
    })
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod manager_tests;
