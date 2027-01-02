//! INVARIANT: The *compactor*: the background job that writes summary tree nodes.
//!
//! **Work is a queue of scopes.** A scope is *dirty* when its log may hold
//! entries no node reflects. A worker *drains* one scope at a time: it reads
//! the log, realigns the stored nodes with it, and builds every node it can.
//! Live events go to the front of the queue and the backfill to the back. The
//! backfill takes the workspace first, then threads by last activity.
//!
//! **Model calls run in lanes** ([`super::limit`]): each provider route allows as
//! many calls at once as it has shown it can take. Live calls go first.
//!
//! **A build is a function of the log and the answers.** A drain applies
//! finished nodes in the order it launched them. So what a node reads never
//! depends on which call returned first, or on which scope was queued first.
//!
//! **Progress is durable (I8).** A node is stored the moment it is built, and
//! a drained scope records the newest event it reflects. A restart re-reads
//! that and resumes where the last process stopped.
//!
//! **A failure never wedges the queue.** A failed node puts its scope back
//! after [`RETRY`] and frees the worker for another scope. Only the first
//! failure of each node is logged.
//!
//! **A dead model does not get a call per scope.** Each model on a route has a
//! breaker ([`super::breaker`]). Once it opens, a node waits for it, and a
//! node that queued for a lane permit meanwhile waits again. A waiting node
//! keeps its drain, so its worker takes no further scope. A new model
//! preference releases the waiting nodes at once.
//!
//! **A capped backfill never calls a model with no shipped price** unless the user
//! allowed it ([`spend::may_run`]). The scopes it owes pause instead, and a
//! timer re-reads the model until it may run. Each call is pinned to the model
//! that was checked, so the router cannot step to another version.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::{FuturesOrdered, StreamExt};
use sqlx::PgPool;
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

#[cfg(test)]
use super::breaker::Waits;
use super::breaker::{Admission, Breakers, Transition, MAX_WAIT, TRIP_AFTER};
use super::compaction_view::{self, CompactionView};
use super::compactor_models::Tokens;
use super::limit::{Lanes, MAX_LIMIT};
use super::log::{self, EntryKind, LogEntry};
use super::off_worker::off_worker;
use super::shape::LeafOrder;
use super::spend::{self, Episode, StartEstimate};
use super::store::{self, StoredNode};
use super::view::ViewBlocks;
use super::workspace_log::{WorkspaceLeaf, WorkspaceLog};
use super::{prompt, shape, NodeAddr, SummaryScope, HORIZON_SECS, LIVE_DRAINS, RAW_CONTEXT_BYTES};
use super::{BackfillProgress, NODE_BYTES, READS, READY_DAYS, RETRY, TRIES};
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::{ActorMode, MessageOrigin};
use crate::engine::{AuxCapture, ContextPurpose};
use crate::llm::provider::{LlmProvider, Message, MessageContent};
use crate::llm::{CacheMode, ServiceTier};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[async_trait::async_trait]
pub(crate) trait CompactorDeps: Send + Sync {
    async fn model(&self) -> Result<CompactionModel, String>;

    fn read_artifact(&self, path: &str, commit: &str) -> Option<String>;

    async fn backfill_estimate(&self) -> Result<StartEstimate, String>;

    async fn notify_model_down(&self, model: &str);
}

pub(crate) struct CompactionModel {
    pub(crate) provider: Arc<dyn LlmProvider>,
    pub(crate) model: String,
    pub(crate) effort: Option<String>,
    pub(crate) deadline: Duration,
    pub(crate) lane: String,
    pub(crate) flex: bool,
}

impl CompactionModel {
    fn same_route(&self, other: &Self) -> bool {
        self.lane == other.lane && self.model == other.model
    }
}

const FLEX_TRIES: u32 = 2;

const EPISODE_RETRY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Drained {
    Complete,
    Paused,
    Failed,
    ModelUnavailable,
    SpendCapped(crate::llm::ProviderKind, chrono::DateTime<chrono::Utc>),
}

enum NodeError {
    SpendCapped(crate::llm::ProviderKind, chrono::DateTime<chrono::Utc>),
    ModelUnavailable(String),
    Failed(String),
    Paused,
}

impl From<BoxError> for NodeError {
    fn from(e: BoxError) -> Self {
        Self::Failed(e.to_string())
    }
}

impl From<sqlx::Error> for NodeError {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

struct LeafInput {
    message: String,
    context: LeafContext,
    source_event_id: Uuid,
    source_thread_id: Option<Uuid>,
}

enum LeafContext {
    View,
    Raw(Vec<String>),
}

enum NodeInput {
    Leaf(LeafInput),
    Merge { a: String, b: String },
}

#[derive(Default)]
struct Queue {
    order: VecDeque<SummaryScope>,
    queued: HashSet<SummaryScope>,
    urgent: HashSet<SummaryScope>,
    draining: HashMap<SummaryScope, bool>,
    backfill: Option<Backfill>,
    /// INVARIANT: Progress frames announced so far. Read with the count it orders, under
    /// this lock, so a snapshot never pairs a newer count with an older order.
    announced: u64,
}

struct Backfill {
    owed: HashSet<SummaryScope>,
    gate: HashSet<SummaryScope>,
    total: usize,
    ready: bool,
    nodes: HashMap<SummaryScope, NodeCount>,
    failing: HashSet<SummaryScope>,
    /// INVARIANT: The scopes this backfill has built. A re-seed never owes one again, so
    /// the count never steps back; live work keeps the tree current.
    built: HashSet<SummaryScope>,
}

#[derive(Clone, Copy, Debug, Default)]
struct NodeCount {
    done: u64,
    total: u64,
}

struct WorkspaceState {
    log: WorkspaceLog,
    nodes: HashMap<NodeAddr, StoredNode>,
}

/// Marks the workspace cache stale when dropped. `mem::forget` it once the
/// drain has finished.
struct StaleUnlessDone<'a>(&'a AtomicBool);

impl Drop for StaleUnlessDone<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct SpendCapWait {
    generation: u64,
    held_until: Option<chrono::DateTime<chrono::Utc>>,
    resets_at: Option<chrono::DateTime<chrono::Utc>>,
    parked: HashMap<SummaryScope, bool>,
}

pub(crate) struct Compactor {
    pool: PgPool,
    bus: EventBus,
    deps: Arc<dyn CompactorDeps>,
    lanes: Lanes,
    breakers: Breakers,
    failing_model: Mutex<Option<String>>,
    spend_cap_wait: Mutex<SpendCapWait>,
    /// INVARIANT: Woken by a change of the compactor's model or a pause, so a node
    /// parked on a breaker looks again.
    wake_parked: Notify,
    reads: Semaphore,
    queue: Mutex<Queue>,
    wake: Notify,
    workspace: tokio::sync::Mutex<Option<WorkspaceState>>,
    workspace_stale: AtomicBool,
    deleted_threads: Mutex<HashSet<Uuid>>,
    reported: Mutex<HashSet<(SummaryScope, NodeAddr)>>,
    rederived: Mutex<HashSet<SummaryScope>>,
    /// INVARIANT: Set while the workspace is off the Tree module. Workers take no scope,
    /// and a running drain launches no further node, so only the calls
    /// already in flight finish after a pause.
    paused: AtomicBool,
    resumed: Notify,
    waiting_for_model: AtomicBool,
    /// INVARIANT: Held from reading the backfill count to emitting it, so two workers
    /// never announce counts out of order.
    announcing: tokio::sync::Mutex<()>,
    episode: Mutex<Option<Episode>>,
    starter: Mutex<Option<MessageOrigin>>,
    /// INVARIANT: Held while the episode is read, opened, closed, or announces its cap.
    /// So two seeds never open two, a seed never revives an ended episode,
    /// and a cap is announced once. Never held across `announce_progress`,
    /// which can close the episode.
    opening: tokio::sync::Mutex<()>,
    episode_retry: Mutex<Option<tokio::time::Instant>>,
    flex_refusals: Mutex<HashMap<(SummaryScope, NodeAddr), u32>>,
    /// INVARIANT: Set while a task re-reads the unpriced model. Read and written under
    /// the `episode` lock, so every pause has exactly one watcher.
    watching_price: AtomicBool,
}

impl Compactor {
    pub(crate) fn new(pool: PgPool, bus: EventBus, deps: Arc<dyn CompactorDeps>) -> Arc<Self> {
        Self::with_breakers(pool, bus, deps, Breakers::default())
    }

    #[cfg(test)]
    pub(crate) fn with_breaker_waits(
        pool: PgPool,
        bus: EventBus,
        deps: Arc<dyn CompactorDeps>,
        waits: Waits,
    ) -> Arc<Self> {
        Self::with_breakers(pool, bus, deps, Breakers::with_waits(waits))
    }

    fn with_breakers(
        pool: PgPool,
        bus: EventBus,
        deps: Arc<dyn CompactorDeps>,
        breakers: Breakers,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool,
            bus,
            deps,
            lanes: Lanes::default(),
            breakers,
            failing_model: Mutex::default(),
            spend_cap_wait: Mutex::default(),
            wake_parked: Notify::new(),
            reads: Semaphore::new(READS),
            queue: Mutex::default(),
            wake: Notify::new(),
            workspace: tokio::sync::Mutex::new(None),
            workspace_stale: AtomicBool::new(false),
            deleted_threads: Mutex::default(),
            reported: Mutex::default(),
            rederived: Mutex::default(),
            paused: AtomicBool::new(false),
            resumed: Notify::new(),
            waiting_for_model: AtomicBool::new(false),
            announcing: tokio::sync::Mutex::new(()),
            episode: Mutex::default(),
            starter: Mutex::default(),
            opening: tokio::sync::Mutex::new(()),
            episode_retry: Mutex::default(),
            flex_refusals: Mutex::default(),
            watching_price: AtomicBool::new(false),
        })
    }

    pub(crate) fn backfill_progress(&self) -> Option<BackfillProgress> {
        self.count(&self.queue.lock().unwrap())
    }

    fn next_announcement(&self) -> Option<BackfillProgress> {
        let mut q = self.queue.lock().unwrap();
        q.backfill.as_ref()?;
        q.announced += 1;
        self.count(&q)
    }

    fn count(&self, q: &Queue) -> Option<BackfillProgress> {
        let backfill = q.backfill.as_ref()?;
        let done = backfill.total - backfill.owed.len();
        let (nodes_done, nodes_total) = backfill
            .nodes
            .values()
            .fold((0, 0), |(done, total), n| (done + n.done, total + n.total));
        let under_way: u64 = backfill
            .nodes
            .values()
            .filter(|n| n.total > 0)
            .map(|n| n.done.min(n.total) * 1000 / n.total)
            .sum();
        let episode = self.episode.lock().unwrap();
        let episode = episode.as_ref();
        let spend_cap_wait = self.spend_cap_wait.lock().unwrap();
        Some(BackfillProgress {
            done,
            total: backfill.total,
            done_milli: done as u64 * 1000 + under_way,
            nodes_done,
            nodes_total,
            waiting_for_model: self.waiting_for_model.load(Ordering::SeqCst),
            retrying: !backfill.failing.is_empty(),
            failing_model: self.failing_model.lock().unwrap().clone(),
            spend_cap_held_until: spend_cap_wait.held_until,
            spend_cap_resets_at: spend_cap_wait.resets_at,
            ready: backfill.ready,
            spent_usd: episode.and_then(Episode::priced_spend),
            cap_usd: episode.and_then(|e| e.cap_usd),
            next_cap_usd: episode.and_then(Episode::next_cap),
            held: episode.is_some_and(Episode::held),
            unpriced_model: episode.and_then(|e| e.unpriced_model.clone()),
            seq: q.announced,
        })
    }

    fn count_nodes(&self, scope: SummaryScope, remaining: u64) -> bool {
        let mut q = self.queue.lock().unwrap();
        let Some(backfill) = q.backfill.as_mut().filter(|b| b.owed.contains(&scope)) else {
            return false;
        };
        let count = backfill.nodes.entry(scope).or_default();
        count.total = count.done + remaining;
        true
    }

    fn node_built(&self, scope: SummaryScope) -> bool {
        let mut q = self.queue.lock().unwrap();
        let Some(count) = q.backfill.as_mut().and_then(|b| b.nodes.get_mut(&scope)) else {
            return false;
        };
        count.done += 1;
        true
    }

    async fn announce_progress(&self) {
        let _order = self.announcing.lock().await;
        let Some(progress) = self.next_announcement() else {
            return;
        };
        self.bus
            .emit_or_log(
                BusEvent::System(SystemEvent::TreeBackfillProgressed { progress }),
                "[SummaryTree] TreeBackfillProgressed",
            )
            .await;
        let finished = {
            let mut q = self.queue.lock().unwrap();
            // INVARIANT: A re-seed during the emit installs a new backfill, which stays.
            let finished = q
                .backfill
                .as_ref()
                .is_some_and(|b| b.ready && b.owed.is_empty());
            if finished {
                log_legacy!("[SummaryTree] Backfill complete; every tree is built");
                q.backfill = None;
            }
            finished
        };
        if finished {
            self.close_episode().await;
        }
    }

    async fn close_episode(&self) {
        let _one = self.opening.lock().await;
        let Some(episode) = self.episode.lock().unwrap().take() else {
            return;
        };
        self.bus
            .emit_or_log(
                BusEvent::System(SystemEvent::TreeBackfillEnded {
                    spent_usd: episode.priced_spend(),
                }),
                "[SummaryTree] TreeBackfillEnded",
            )
            .await;
    }

    async fn set_waiting_for_model(&self, waiting: bool) {
        if self.waiting_for_model.swap(waiting, Ordering::SeqCst) != waiting {
            self.announce_progress().await;
        }
    }

    pub(crate) async fn model_changed(self: &Arc<Self>) {
        self.spend_cap_hold_ended().await;
        self.set_failing_model(None).await;
        self.wake_parked.notify_waiters();
        if self.unpriced_model().is_some() {
            self.follow_price().await;
        }
    }

    pub(crate) async fn spend_cap_hold_ended(self: &Arc<Self>) {
        let parked: Vec<_> = {
            let mut wait = self.spend_cap_wait.lock().unwrap();
            wait.generation += 1;
            wait.held_until = None;
            wait.resets_at = None;
            wait.parked.drain().collect()
        };
        for (scope, urgent) in parked {
            self.mark_dirty(scope, urgent);
        }
        self.announce_progress().await;
    }

    async fn set_failing_model(&self, model: Option<&str>) {
        let changed = {
            let mut failing = self.failing_model.lock().unwrap();
            let changed = failing.as_deref() != model;
            *failing = model.map(str::to_string);
            changed
        };
        if changed {
            self.announce_progress().await;
        }
    }

    async fn breaker_moved(&self, called: &CompactionModel, transition: Transition) {
        let model = called.model.as_str();
        let current = || async {
            !self.is_paused() && self.deps.model().await.is_ok_and(|m| m.same_route(called))
        };
        match transition {
            Transition::Unchanged => {}
            Transition::Opened { wait } => {
                log_legacy!(
                    "[SummaryTree] {} failed {} calls in a row; its next call waits {:?}",
                    model,
                    TRIP_AFTER,
                    wait
                );
                if current().await {
                    self.set_failing_model(Some(model)).await;
                }
            }
            Transition::Backoff { wait, notice } => {
                log_legacy!(
                    "[SummaryTree] {} still fails; its next call waits {:?}",
                    model,
                    wait
                );
                if notice && current().await {
                    log_legacy!(
                        "[SummaryTree] {} has failed for over {:?} between calls; telling the user",
                        model,
                        MAX_WAIT
                    );
                    self.deps.notify_model_down(model).await;
                }
            }
            Transition::Closed => {
                log_legacy!("[SummaryTree] {} answers again", model);
                if self.failing_model.lock().unwrap().as_deref() == Some(model) {
                    self.set_failing_model(None).await;
                }
            }
        }
    }

    pub(crate) fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
        if let Some(episode) = self.episode.lock().unwrap().as_mut() {
            episode.unpriced_model = None;
        }
        self.wake_parked.notify_waiters();
    }

    pub(crate) async fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.resumed.notify_waiters();
        if let Err(e) = self.seed().await {
            log_legacy!("[SummaryTree] Could not re-seed the compactor: {}", e);
        }
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub(crate) fn start(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this.seed().await {
                log_legacy!("[SummaryTree] Could not seed the compactor: {}", e);
            }
            let workers = (0..MAX_LIMIT)
                .map(|_| Take::Any)
                .chain((0..LIVE_DRAINS).map(|_| Take::UrgentOnly));
            for take in workers {
                let worker = this.clone();
                tokio::spawn(async move { worker.work(take).await });
            }
        });
    }

    pub(crate) async fn seed(&self) -> Result<(), BoxError> {
        let swept = store::sweep_deleted_threads(&self.pool).await?;
        let threads = store::dirty_threads(&self.pool, READY_DAYS).await?;
        let ready = store::is_ready(&self.pool).await?;
        self.sync_episode(!ready).await?;
        let trees = store::in_scope_thread_count(&self.pool).await? + 1;
        let mut scopes = vec![SummaryScope::Workspace];
        let mut owed: HashSet<SummaryScope> = HashSet::new();
        let mut gate: HashSet<SummaryScope> = HashSet::new();
        if !ready {
            owed.insert(SummaryScope::Workspace);
            gate.insert(SummaryScope::Workspace);
        }
        for thread in &threads {
            let scope = SummaryScope::Thread(thread.thread_id);
            scopes.push(scope);
            if !ready || thread.unreflected {
                owed.insert(scope);
            }
            if !ready && thread.ready_window {
                gate.insert(scope);
            }
        }
        let scope_count = scopes.len();
        let nothing_left = {
            let mut q = self.queue.lock().unwrap();
            let (nodes, failing, built) = match q.backfill.take() {
                Some(old) => {
                    owed.retain(|scope| !old.built.contains(scope));
                    gate.retain(|scope| {
                        *scope == SummaryScope::Workspace || !old.built.contains(scope)
                    });
                    (
                        old.nodes
                            .into_iter()
                            .filter(|(scope, _)| owed.contains(scope))
                            .collect(),
                        old.failing.intersection(&owed).copied().collect(),
                        old.built,
                    )
                }
                None => Default::default(),
            };
            log_legacy!(
                "[SummaryTree] Seeding {} scopes (ready: {}, {} owed, {} before ready, swept {} nodes of deleted threads)",
                scope_count,
                ready,
                owed.len(),
                gate.len(),
                swept
            );
            let nothing_left = owed.is_empty() && gate.is_empty();
            q.backfill = (!nothing_left).then(|| Backfill {
                // INVARIANT: A thread created between the two reads is owed but uncounted.
                total: trees.max(scope_count),
                owed,
                gate,
                ready,
                nodes,
                failing,
                built,
            });
            for scope in scopes {
                mark_dirty_in(&mut q, scope, false);
            }
            nothing_left
        };
        if nothing_left {
            self.close_episode().await;
        }
        self.wake.notify_waiters();
        self.announce_progress().await;
        Ok(())
    }

    async fn sync_episode(&self, opening: bool) -> Result<(), BoxError> {
        let announced = {
            let _one = self.opening.lock().await;
            let mut episode = spend::load(&self.pool).await?;
            if episode.is_none() && opening && !self.is_paused() && self.open_episode().await {
                episode = spend::load(&self.pool).await?;
            }
            let unannounced = episode
                .as_mut()
                .filter(|e| e.held() && !e.cap_announced)
                .map(|e| {
                    e.cap_announced = true;
                    (e.spent_usd, e.cap_usd)
                });
            let was_unpriced = self.unpriced_model();
            if let Some(episode) = episode.as_mut() {
                episode.unpriced_model = was_unpriced.clone();
            }
            *self.episode.lock().unwrap() = episode;
            if was_unpriced.is_some() {
                self.reread_price().await;
            }
            match unannounced {
                Some((spent_usd, Some(cap_usd))) => {
                    self.emit_cap_reached(spent_usd, cap_usd).await;
                    true
                }
                _ => false,
            }
        };
        if announced {
            self.announce_progress().await;
        }
        Ok(())
    }

    /// INVARIANT: Open the episode a backfill toward the ready flag still lacks, before
    /// its next model call. Its estimate failed at seed, say for want of a
    /// model, so the calls the model now answers would run uncapped.
    async fn ensure_episode(&self) {
        if self.episode.lock().unwrap().is_some() {
            return;
        }
        let toward_ready = self
            .queue
            .lock()
            .unwrap()
            .backfill
            .as_ref()
            .is_some_and(|b| !b.ready);
        if !toward_ready {
            return;
        }
        {
            let now = tokio::time::Instant::now();
            let mut retry = self.episode_retry.lock().unwrap();
            if retry.is_some_and(|at| now < at) {
                return;
            }
            *retry = Some(now + EPISODE_RETRY);
        }
        if let Err(e) = self.sync_episode(true).await {
            log_legacy!("[SummaryTree] Could not open the backfill episode: {}", e);
        }
    }

    async fn open_episode(&self) -> bool {
        let estimate = match self.deps.backfill_estimate().await {
            Ok(estimate) => estimate,
            Err(e) => {
                log_legacy!(
                    "[SummaryTree] No estimate, so this backfill runs with no cap: {}",
                    e
                );
                return false;
            }
        };
        if estimate.calls.high == 0 {
            return false;
        }
        let cap_usd = estimate.cost.as_ref().map(|c| c.cap_usd);
        log_legacy!(
            "[SummaryTree] Backfill started on {} at {:?}: {}..{} calls, cap {:?} USD",
            estimate.model,
            estimate.effort,
            estimate.calls.low,
            estimate.calls.high,
            cap_usd
        );
        let actor = self.starter.lock().unwrap().take();
        self.bus
            .emit(BusEvent::System(SystemEvent::TreeBackfillStarted {
                estimate,
                cap_usd,
                actor,
            }))
            .await
            .map_err(|e| log_legacy!("[SummaryTree] TreeBackfillStarted emit failed: {}", e))
            .is_ok()
    }

    /// INVARIANT: Callers hold `opening`, and announce progress once they release it.
    async fn emit_cap_reached(&self, spent_usd: f64, cap_usd: f64) {
        log_legacy!(
            "[SummaryTree] The backfill spent {:.2} of its {:.2} USD cap; holding it",
            spent_usd,
            cap_usd
        );
        self.bus
            .emit_or_log(
                BusEvent::System(SystemEvent::TreeBackfillCapReached { spent_usd, cap_usd }),
                "[SummaryTree] TreeBackfillCapReached",
            )
            .await;
    }

    pub(crate) fn set_starter(&self, actor: Option<MessageOrigin>) {
        *self.starter.lock().unwrap() = actor;
    }

    pub(crate) async fn cap_raised(self: &Arc<Self>) {
        self.reseed("a cap raise").await;
    }

    pub(crate) async fn unpriced_model_allowed(self: &Arc<Self>) {
        self.reseed("the user allowed an unpriced model").await;
    }

    /// INVARIANT: Seed until it succeeds. A paused drain leaves its scope off the
    /// queue, so a lost seed after the pause would strand it.
    async fn reseed(self: &Arc<Self>, after: &'static str) {
        let Err(e) = self.seed().await else {
            return;
        };
        log_legacy!("[SummaryTree] Could not re-seed after {}: {}", after, e);
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RETRY).await;
                match this.seed().await {
                    Ok(()) => return,
                    Err(e) => {
                        log_legacy!("[SummaryTree] Could not re-seed after {}: {}", after, e)
                    }
                }
            }
        });
    }

    fn backfill_pauses(&self) -> bool {
        self.episode
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(spend::pauses)
    }

    fn holds(&self, scope: SummaryScope) -> bool {
        self.backfill_pauses() && owed_in(&self.queue.lock().unwrap(), scope)
    }

    fn unpriced_model(&self) -> Option<String> {
        self.episode
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|e| e.unpriced_model.clone())
    }

    fn may_call(&self, scope: SummaryScope, model: &str) -> bool {
        let may_run = self
            .episode
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|e| spend::may_run(e, model));
        may_run || !owed_in(&self.queue.lock().unwrap(), scope)
    }

    /// INVARIANT: Pause on the current model, move the pause to it, or end the pause.
    /// Returns whether the backfill is paused on a model with no shipped price.
    pub(super) async fn follow_price(self: &Arc<Self>) -> bool {
        let (was, now) = {
            let _one = self.opening.lock().await;
            let was = self.unpriced_model();
            (was, self.reread_price().await)
        };
        if now.is_some() {
            self.watch_price();
        }
        if was.is_some() && now.is_none() {
            self.reseed("the model may run again").await;
        } else if was != now {
            self.announce_progress().await;
        }
        now.is_some()
    }

    /// INVARIANT: Callers hold `opening`. The model is read under it, so a slow caller
    /// never sets the pause back to a model the user has since left.
    async fn reread_price(&self) -> Option<String> {
        let Ok(current) = self.deps.model().await else {
            return self.unpriced_model();
        };
        let (unpriced, unannounced) = {
            let mut episode = self.episode.lock().unwrap();
            let episode = episode.as_mut()?;
            let unpriced = (!self.is_paused() && !spend::may_run(episode, &current.model))
                .then_some(current.model);
            episode.unpriced_model = unpriced.clone();
            let unannounced = unpriced
                .clone()
                .filter(|model| episode.announced_models.insert(model.clone()))
                .zip(episode.cap_usd)
                .map(|(model, cap_usd)| (model, episode.spent_usd, cap_usd));
            (unpriced, unannounced)
        };
        if let Some((model, spent_usd, cap_usd)) = unannounced {
            log_legacy!(
                "[SummaryTree] {} has no built-in price, so the {:.2} USD cap cannot count it; pausing the backfill",
                model,
                cap_usd
            );
            self.bus
                .emit_or_log(
                    BusEvent::System(SystemEvent::TreeBackfillModelUnpriced {
                        model,
                        spent_usd,
                        cap_usd,
                    }),
                    "[SummaryTree] TreeBackfillModelUnpriced",
                )
                .await;
        }
        unpriced
    }

    /// INVARIANT: No event announces every change of the current model, so a pause
    /// re-reads it each [`RETRY`].
    fn watch_price(self: &Arc<Self>) {
        {
            let _episode = self.episode.lock().unwrap();
            if self.watching_price.swap(true, Ordering::SeqCst) {
                return;
            }
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RETRY).await;
                {
                    let episode = this.episode.lock().unwrap();
                    if episode.as_ref().is_none_or(|e| e.unpriced_model.is_none()) {
                        this.watching_price.store(false, Ordering::SeqCst);
                        return;
                    }
                }
                this.follow_price().await;
            }
        });
    }

    async fn record_spend(&self, model: &str, tier: Option<ServiceTier>, tokens: Tokens) {
        if tokens == Tokens::default() {
            return;
        }
        let announced = {
            let _one = self.opening.lock().await;
            let reached = {
                let mut episode = self.episode.lock().unwrap();
                let Some(episode) = episode.as_mut() else {
                    return;
                };
                (spend::record_spend(episode, model, tier, tokens))
                    .then_some((episode.spent_usd, episode.cap_usd))
            };
            match reached {
                Some((spent_usd, Some(cap_usd))) => {
                    self.emit_cap_reached(spent_usd, cap_usd).await;
                    true
                }
                _ => false,
            }
        };
        if announced {
            self.announce_progress().await;
        }
    }

    /// INVARIANT: Mark `scope` dirty. `urgent` puts it at the front, for live events.
    /// Every idle worker wakes: a live-only one cannot take a backfill scope.
    pub(crate) fn mark_dirty(&self, scope: SummaryScope, urgent: bool) {
        mark_dirty_in(&mut self.queue.lock().unwrap(), scope, urgent);
        self.wake.notify_waiters();
    }

    pub(crate) fn forget_threads(&self, ids: &[Uuid]) {
        self.deleted_threads.lock().unwrap().extend(ids);
        self.flex_refusals
            .lock()
            .unwrap()
            .retain(|(scope, _), _| !matches!(scope, SummaryScope::Thread(id) if ids.contains(id)));
        self.mark_dirty(SummaryScope::Workspace, true);
        for id in ids {
            self.mark_dirty(SummaryScope::Thread(*id), true);
        }
    }

    async fn work(self: Arc<Self>, take: Take) {
        loop {
            if self.is_paused() {
                let resumed = self.resumed.notified();
                if self.is_paused() {
                    resumed.await;
                }
                continue;
            }
            let woken = self.wake.notified();
            let Some((scope, urgent)) = self.pop(take) else {
                tokio::select! {
                    _ = self.resumed.notified() => {}
                    _ = woken => {}
                }
                continue;
            };
            let generation = self.spend_cap_wait.lock().unwrap().generation;
            let outcome = match self.drain(scope, urgent).await {
                Ok(outcome) => outcome,
                Err(e) => {
                    log_legacy!("[SummaryTree] Drain of {} failed: {}", scope.as_db(), e);
                    Drained::Failed
                }
            };
            self.finish(scope, urgent, outcome, generation).await;
            if outcome == Drained::ModelUnavailable {
                tokio::time::sleep(RETRY).await;
            }
        }
    }

    /// INVARIANT: The next scope `take` allows, and whether a live event marked it.
    ///
    /// A live-only worker takes the first urgent scope, wherever it sits: an
    /// owed workspace drain marked by a live event can hold the front.
    fn pop(&self, take: Take) -> Option<(SummaryScope, bool)> {
        let held = self.backfill_pauses();
        let mut q = self.queue.lock().unwrap();
        let takes = |q: &Queue, s: SummaryScope| !(held && owed_in(q, s));
        let at = match take {
            Take::Any => q.order.iter().position(|s| takes(&q, *s))?,
            Take::UrgentOnly if q.urgent.is_empty() => return None,
            Take::UrgentOnly => q
                .order
                .iter()
                .position(|s| urgency(&q, *s) && takes(&q, *s))?,
        };
        let scope = q.order.remove(at)?;
        let urgent = urgency(&q, scope);
        q.queued.remove(&scope);
        q.urgent.remove(&scope);
        q.draining.insert(scope, false);
        Some((scope, urgent))
    }

    #[cfg(test)]
    pub(crate) async fn drain_queue(self: &Arc<Self>) -> Vec<(SummaryScope, Drained)> {
        let mut outcomes = Vec::new();
        while let Some(outcome) = self.drain_next().await {
            outcomes.push(outcome);
        }
        outcomes
    }

    #[cfg(test)]
    pub(crate) async fn drain_next(self: &Arc<Self>) -> Option<(SummaryScope, Drained)> {
        let (scope, urgent) = self.pop(Take::Any)?;
        let generation = self.spend_cap_wait.lock().unwrap().generation;
        let outcome = self.drain(scope, urgent).await.expect("drain");
        self.finish(scope, urgent, outcome, generation).await;
        Some((scope, outcome))
    }

    #[cfg(test)]
    pub(crate) fn front(&self) -> Option<(SummaryScope, bool)> {
        let q = self.queue.lock().unwrap();
        let &front = q.order.front()?;
        Some((front, urgency(&q, front)))
    }

    #[cfg(test)]
    pub(crate) fn pop_live(&self) -> Option<(SummaryScope, bool)> {
        self.pop(Take::UrgentOnly)
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> Vec<SummaryScope> {
        self.queue.lock().unwrap().order.iter().copied().collect()
    }

    #[cfg(test)]
    pub(crate) fn lane(&self, route: &str) -> Arc<super::limit::Lane> {
        self.lanes.lane(route)
    }

    /// INVARIANT: Settle a drain. A scope that goes back on the queue keeps its urgency,
    /// so live work never lands behind the backfill.
    async fn finish(
        self: &Arc<Self>,
        scope: SummaryScope,
        urgent: bool,
        outcome: Drained,
        generation: u64,
    ) {
        let (redirty, progressed, gate_cleared, started_failing) = {
            let mut q = self.queue.lock().unwrap();
            let redirty = q.draining.remove(&scope).unwrap_or(false);
            let (mut progressed, mut gate_cleared, mut started_failing) = (false, None, false);
            if let Some(backfill) = q.backfill.as_mut() {
                match outcome {
                    Drained::Complete => {
                        progressed = backfill.owed.remove(&scope);
                        if progressed {
                            backfill.built.insert(scope);
                        }
                        backfill.nodes.remove(&scope);
                        backfill.failing.remove(&scope);
                        if backfill.gate.remove(&scope) && backfill.gate.is_empty() {
                            gate_cleared = Some(backfill.total);
                        }
                    }
                    Drained::Failed if backfill.owed.contains(&scope) => {
                        started_failing = backfill.failing.insert(scope);
                    }
                    _ => {}
                }
            }
            (redirty, progressed, gate_cleared, started_failing)
        };
        if outcome == Drained::ModelUnavailable {
            self.set_waiting_for_model(true).await;
        }
        if let Some(total) = gate_cleared {
            self.record_ready(total).await;
        }
        if progressed || started_failing {
            self.announce_progress().await;
        }
        match outcome {
            Drained::Complete => {
                if redirty {
                    self.mark_dirty(scope, true);
                }
            }
            Drained::Paused => {
                if redirty {
                    self.mark_dirty(scope, false);
                }
            }
            Drained::SpendCapped(provider, _) => {
                let held = {
                    let holds = self.bus.spend_cap_holds().lock().await;
                    let mut wait = self.spend_cap_wait.lock().unwrap();
                    let held = wait.generation == generation && holds.refusal(provider).is_some();
                    if held {
                        *wait.parked.entry(scope).or_default() |= urgent || redirty;
                    }
                    held
                };
                if !held {
                    self.mark_dirty(scope, urgent || redirty);
                }
            }
            Drained::Failed | Drained::ModelUnavailable => {
                self.mark_dirty_after(scope, urgent, RETRY)
            }
        }
    }

    /// INVARIANT: Set the ready flag, then announce it. A failed write announces nothing:
    /// turns stay on Classic, and a re-seed after [`RETRY`] builds the gate
    /// again, which finds its trees built and sets the flag.
    async fn record_ready(self: &Arc<Self>, total: usize) {
        if let Err(e) = store::mark_ready(&self.pool).await {
            log_legacy!(
                "[SummaryTree] Could not record the ready flag, re-seeding in {:?}: {}",
                RETRY,
                e
            );
            let this = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(RETRY).await;
                if let Err(e) = this.seed().await {
                    log_legacy!("[SummaryTree] Could not re-seed the compactor: {}", e);
                }
            });
            return;
        }
        if let Some(backfill) = self.queue.lock().unwrap().backfill.as_mut() {
            backfill.ready = true;
        }
        log_legacy!("[SummaryTree] The workspace tree and the recent threads are built; the workspace is ready");
        let spent_usd = self
            .episode
            .lock()
            .unwrap()
            .as_ref()
            .and_then(Episode::priced_spend);
        self.bus
            .emit_or_log(
                BusEvent::System(SystemEvent::TreeBackfillCompleted { total, spent_usd }),
                "[SummaryTree] TreeBackfillCompleted",
            )
            .await;
    }

    fn mark_dirty_after(self: &Arc<Self>, scope: SummaryScope, urgent: bool, delay: Duration) {
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            this.mark_dirty(scope, urgent);
        });
    }

    pub(crate) async fn drain(
        self: &Arc<Self>,
        scope: SummaryScope,
        urgent: bool,
    ) -> Result<Drained, BoxError> {
        match scope {
            SummaryScope::Thread(id) => self.drain_thread(id, urgent).await,
            SummaryScope::Workspace => self.drain_workspace(urgent).await,
        }
    }

    async fn drain_thread(self: &Arc<Self>, id: Uuid, urgent: bool) -> Result<Drained, BoxError> {
        let scope = SummaryScope::Thread(id);
        let reading = self.reads.acquire().await.expect("never closed");
        let Some(info) = store::thread_in_scope(&self.pool, id).await? else {
            store::realign(&self.pool, scope, Some(0), &[], &[]).await?;
            return Ok(Drained::Complete);
        };
        let loaded = store::load_thread_log(&self.pool, id, info.kind).await?;
        let leaf_ids: Vec<Uuid> = loaded.log.entries.iter().map(|e| e.event_id).collect();
        let mut nodes = store::load_nodes(&self.pool, scope).await?;
        self.realign(scope, &leaf_ids, &mut nodes).await?;
        drop(reading);

        let source = ThreadSource {
            thread_id: id,
            entries: &loaded.log.entries,
        };
        self.rederive_verbatim(scope, &source, &mut nodes).await?;
        let outcome = self.build(scope, urgent, &source, &mut nodes).await?;
        if matches!(outcome, Drained::Complete) {
            store::reflect(&self.pool, scope, loaded.through.unwrap_or(0)).await?;
            if loaded.has_newer {
                self.mark_dirty_after(scope, urgent, Duration::from_secs(HORIZON_SECS as u64));
            }
        }
        Ok(outcome)
    }

    /// INVARIANT: A workspace drain that errors, panics or is dropped leaves the
    /// cache marked stale.
    ///
    /// `build` moves the cached node map off the worker and back. A drain that
    /// stops between leaves the map empty, so the next drain reloads it.
    /// `stale` is declared after the lock guard, so it drops first. The next
    /// drain then never takes the lock before the flag is set.
    async fn drain_workspace(self: &Arc<Self>, urgent: bool) -> Result<Drained, BoxError> {
        let mut guard = self.workspace.lock().await;
        let stale = StaleUnlessDone(&self.workspace_stale);
        let result = self.drain_workspace_locked(&mut guard, urgent).await;
        if result.is_ok() {
            std::mem::forget(stale);
        }
        result
    }

    async fn drain_workspace_locked(
        self: &Arc<Self>,
        guard: &mut Option<WorkspaceState>,
        urgent: bool,
    ) -> Result<Drained, BoxError> {
        let scope = SummaryScope::Workspace;
        let reading = self.reads.acquire().await.expect("never closed");
        if self.workspace_stale.swap(false, Ordering::SeqCst) {
            *guard = None;
        }
        let deleted = std::mem::take(&mut *self.deleted_threads.lock().unwrap());
        match guard.as_mut() {
            None => {
                *guard = Some(WorkspaceState {
                    log: WorkspaceLog::default(),
                    nodes: store::load_nodes(&self.pool, scope).await?,
                });
            }
            Some(state) if !deleted.is_empty() => {
                state
                    .log
                    .leaves
                    .retain(|l| !l.thread_id().is_some_and(|t| deleted.contains(&t)));
                for leaf in &mut state.log.leaves {
                    leaf.forget_writer_in(&deleted);
                }
                state.nodes = store::load_nodes(&self.pool, scope).await?;
            }
            Some(_) => {}
        }
        let state = guard.as_mut().expect("loaded above");
        let has_newer = state.log.extend(&self.pool).await?;
        let leaf_ids: Vec<Uuid> = state.log.leaves.iter().map(|l| l.event_id()).collect();
        self.realign(scope, &leaf_ids, &mut state.nodes).await?;
        drop(reading);

        let source = WorkspaceSource::new(self, &state.log.leaves);
        self.rederive_verbatim(scope, &source, &mut state.nodes)
            .await?;
        let outcome = self.build(scope, urgent, &source, &mut state.nodes).await?;
        if matches!(outcome, Drained::Complete) {
            store::reflect(&self.pool, scope, state.log.through).await?;
        }
        if has_newer {
            self.mark_dirty_after(scope, urgent, Duration::from_secs(HORIZON_SECS as u64));
        }
        Ok(outcome)
    }

    /// INVARIANT: Bring stored nodes in line with the log, and drop what no longer fits.
    ///
    /// A leaf whose source moved is re-keyed to its new position with its
    /// text. That happens after a delete, or when a slow write committed late.
    /// Realigning starts at the lowest position a leaf left or moved to. A
    /// merge reaching past it, or missing a child, is dropped. So no stored
    /// node ever disagrees with what a rebuild would write (I1).
    async fn realign(
        &self,
        scope: SummaryScope,
        leaf_ids: &[Uuid],
        nodes: &mut HashMap<NodeAddr, StoredNode>,
    ) -> Result<(), sqlx::Error> {
        let len = leaf_ids.len() as u64;
        let position: HashMap<Uuid, u64> = leaf_ids
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i as u64))
            .collect();
        let from = nodes
            .iter()
            .filter(|(a, n)| {
                a.is_leaf()
                    && (a.start >= len || n.source_event_id != Some(leaf_ids[a.start as usize]))
            })
            .map(|(a, n)| {
                let moved_to = n.source_event_id.and_then(|s| position.get(&s)).copied();
                moved_to.map_or(a.start, |to| to.min(a.start))
            })
            .min();

        let mut moved = Vec::new();
        if let Some(from) = from {
            let stale: Vec<NodeAddr> = nodes
                .keys()
                .filter(|a| {
                    if a.is_leaf() {
                        a.start >= from
                    } else {
                        a.end() > from
                    }
                })
                .copied()
                .collect();
            for addr in stale {
                let node = nodes.remove(&addr).expect("listed above");
                let new_start = node.source_event_id.and_then(|s| position.get(&s)).copied();
                if let (true, Some(start)) = (addr.is_leaf(), new_start) {
                    moved.push((NodeAddr::leaf(start), node));
                }
            }
            for (addr, node) in &moved {
                nodes.insert(*addr, node.clone());
            }
        }

        let mut merges: Vec<NodeAddr> = nodes.keys().filter(|a| !a.is_leaf()).copied().collect();
        merges.sort_by_key(|a| a.span);
        let mut orphans = Vec::new();
        for addr in merges {
            let (a, b) = addr.children().expect("a merge has children");
            if !nodes.contains_key(&a) || !nodes.contains_key(&b) {
                nodes.remove(&addr);
                orphans.push(addr);
            }
        }

        if from.is_some() || !orphans.is_empty() {
            log_legacy!(
                "[SummaryTree] Realigned {} from entry {:?}: {} leaves moved, {} orphan merges dropped",
                scope.as_db(),
                from,
                moved.len(),
                orphans.len()
            );
            store::realign(&self.pool, scope, from, &moved, &orphans).await?;
        }
        Ok(())
    }

    /// INVARIANT: Bring nodes no model wrote in line with how their source renders now.
    /// A rebuild writes such a node verbatim, so it must equal that (I1). A
    /// leaf is re-read only when it carries a retired kind tag, and a merge
    /// is its two halves joined. Lines a model wrote keep their wording.
    ///
    /// A node whose source no longer fits needs a model call. Its old tag
    /// may have credited an agent's or the engine's words to the user. Then
    /// it goes with every line above it, and the build writes them again.
    /// Otherwise it keeps its old text, whose tag names the right sender.
    async fn rederive_verbatim(
        &self,
        scope: SummaryScope,
        source: &(dyn TreeSource + '_),
        nodes: &mut HashMap<NodeAddr, StoredNode>,
    ) -> Result<(), BoxError> {
        if self.rederived.lock().unwrap().contains(&scope) {
            return Ok(());
        }
        let mut stale: Vec<NodeAddr> = nodes
            .iter()
            .filter(|(a, n)| a.is_leaf() && n.model.is_none() && carries_retired_tag(&n.text))
            .map(|(a, _)| *a)
            .collect();
        stale.sort();
        let mut rewritten: Vec<(NodeAddr, String)> = Vec::new();
        let mut dropped: Vec<NodeAddr> = Vec::new();
        let mut outgrown = 0;
        for addr in stale {
            let message = source.leaf(addr.start).await?.message;
            if message.len() <= NODE_BYTES {
                if message != nodes[&addr].text {
                    rewritten.push((addr, message));
                }
            } else if names_another_sender(&message) {
                dropped.extend(with_ancestors(addr, nodes));
            } else {
                outgrown += 1;
            }
        }
        for (addr, text) in &rewritten {
            nodes.get_mut(addr).expect("listed above").text = text.clone();
        }
        for addr in &dropped {
            nodes.remove(addr);
        }
        let mut merges: Vec<NodeAddr> = nodes
            .iter()
            .filter(|(a, n)| !a.is_leaf() && n.model.is_none())
            .map(|(a, _)| *a)
            .collect();
        merges.sort_by_key(|a| (a.span, a.start));
        for addr in merges {
            let (a, b) = addr.children().expect("a merge has children");
            let (Some(a), Some(b), Some(own)) = (nodes.get(&a), nodes.get(&b), nodes.get(&addr))
            else {
                continue;
            };
            let joined = format!("{}\n{}", a.text, b.text);
            if joined == own.text {
                continue;
            }
            if joined.len() > NODE_BYTES {
                if names_another_sender(&joined) {
                    let above = with_ancestors(addr, nodes);
                    for node in &above {
                        nodes.remove(node);
                    }
                    dropped.extend(above);
                } else {
                    outgrown += 1;
                }
                continue;
            }
            nodes.get_mut(&addr).expect("listed above").text = joined.clone();
            rewritten.push((addr, joined));
        }
        if !rewritten.is_empty() || !dropped.is_empty() || outgrown > 0 {
            log_legacy!(
                "[SummaryTree] Re-derived {} verbatim nodes of {}; dropped {} to rebuild an agent's or the engine's words; {} no longer fit a node and keep their text",
                rewritten.len(),
                scope.as_db(),
                dropped.len(),
                outgrown
            );
        }
        dropped.sort();
        dropped.dedup();
        store::rewrite_verbatim(&self.pool, scope, &rewritten).await?;
        store::realign(&self.pool, scope, None, &[], &dropped).await?;
        self.rederived.lock().unwrap().insert(scope);
        Ok(())
    }

    /// INVARIANT: Build every node the pump allows, at most [`MAX_LIMIT`] in flight.
    ///
    /// Finished nodes are applied in launch order. So which lines exist when
    /// the next node launches, and with them its context, follow from the log
    /// alone, however long each call took. Each node runs on its own task, so
    /// a finished one releases its connection while the next leaf loads.
    async fn build(
        self: &Arc<Self>,
        scope: SummaryScope,
        urgent: bool,
        source: &(dyn TreeSource + '_),
        nodes: &mut HashMap<NodeAddr, StoredNode>,
    ) -> Result<Drained, BoxError> {
        let len = source.len();
        // A workspace tree holds over 100 000 nodes, so the setup pass runs
        // off the worker. The map travels into it and back.
        let owned = std::mem::take(nodes);
        let (owned, mut texts, mut sizes, mut pending) = off_worker(move || {
            let texts: HashMap<NodeAddr, String> =
                owned.iter().map(|(a, n)| (*a, n.text.clone())).collect();
            let sizes: HashMap<NodeAddr, usize> = texts
                .iter()
                .map(|(a, t)| (*a, compaction_view::line_bytes(t)))
                .collect();
            let pending = shape::Pending::new(len, &texts);
            (owned, texts, sizes, pending)
        })
        .await;
        *nodes = owned;
        if self.count_nodes(scope, pending.remaining()) {
            self.announce_progress().await;
        }
        let mut busy = HashSet::new();
        let mut inflight = FuturesOrdered::new();
        let (mut failed, mut unavailable) = (false, false);
        let mut spend_capped = None;
        let mut view = CompactionView::default();

        loop {
            if !failed && !self.is_paused() && !self.holds(scope) {
                let size = |a: NodeAddr| sizes.get(&a).copied();
                let room = MAX_LIMIT - inflight.len();
                for addr in pending.buildable(&texts, &busy, source.leaf_order(), room) {
                    let input = if addr.is_leaf() {
                        // INVARIANT: A failed read ends the drain only once every
                        // launched node has landed.
                        match source.leaf(addr.start).await {
                            Ok(leaf) => NodeInput::Leaf(leaf),
                            Err(e) => {
                                self.report_once(scope, addr, &e.to_string());
                                failed = true;
                                break;
                            }
                        }
                    } else {
                        let (a, b) = addr.children().expect("a merge has children");
                        NodeInput::Merge {
                            a: texts[&a].clone(),
                            b: texts[&b].clone(),
                        }
                    };
                    let context = match &input {
                        NodeInput::Leaf(LeafInput {
                            context: LeafContext::Raw(lines),
                            ..
                        }) => compaction_view::render_unshared(lines.iter().map(String::as_str)),
                        _ => {
                            let end = if addr.is_leaf() {
                                addr.start.min(pending.first_unbuilt_leaf())
                            } else {
                                addr.end()
                            };
                            view.advance(pending.built_prefix_end(), &size);
                            let tiles = view.tiles(end, &size);
                            compaction_view::render(tiles.iter().map(|a| texts[a].as_str()), &view)
                        }
                    };
                    busy.insert(addr);
                    let this = self.clone();
                    let capture_thread = source.capture_thread(addr);
                    let node = tokio::spawn(async move {
                        this.build_node(scope, addr, input, context, capture_thread, urgent)
                            .await
                    });
                    inflight.push_back(async move {
                        let result = node.await.unwrap_or_else(|e| {
                            Err(NodeError::Failed(format!("the node's task ended: {e}")))
                        });
                        (addr, result)
                    });
                }
            }
            let Some((addr, result)) = inflight.next().await else {
                break;
            };
            busy.remove(&addr);
            match result {
                Ok(node) => {
                    pending.mark_built(addr);
                    sizes.insert(addr, compaction_view::line_bytes(&node.text));
                    texts.insert(addr, node.text.clone());
                    nodes.insert(addr, node);
                    if self.node_built(scope) {
                        self.announce_progress().await;
                    }
                }
                Err(NodeError::ModelUnavailable(e)) => {
                    self.report_once(scope, addr, &e);
                    (failed, unavailable) = (true, true);
                }
                Err(NodeError::Failed(e)) => {
                    self.report_once(scope, addr, &e);
                    failed = true;
                }
                Err(NodeError::SpendCapped(provider, until)) => {
                    spend_capped = Some((provider, until));
                    failed = true;
                }
                Err(NodeError::Paused) => {}
            }
        }

        Ok(if let Some((provider, until)) = spend_capped {
            Drained::SpendCapped(provider, until)
        } else if unavailable {
            Drained::ModelUnavailable
        } else if failed {
            Drained::Failed
        } else if !pending.is_done() {
            Drained::Paused
        } else {
            Drained::Complete
        })
    }

    fn report_once(&self, scope: SummaryScope, addr: NodeAddr, error: &str) {
        if self.reported.lock().unwrap().insert((scope, addr)) {
            log_legacy!(
                "[SummaryTree] Node {} of {} failed, retrying every {:?}: {}",
                addr,
                scope.as_db(),
                RETRY,
                error
            );
        }
    }

    async fn build_node(
        self: &Arc<Self>,
        scope: SummaryScope,
        addr: NodeAddr,
        input: NodeInput,
        context: ViewBlocks,
        capture_thread: Option<Uuid>,
        urgent: bool,
    ) -> Result<StoredNode, NodeError> {
        let (verbatim, step, source_event_id, source_thread_id) = match input {
            NodeInput::Leaf(leaf) => (
                leaf.message.clone(),
                prompt::compress_step(&leaf.message),
                Some(leaf.source_event_id),
                leaf.source_thread_id,
            ),
            NodeInput::Merge { a, b } => {
                (format!("{a}\n{b}"), prompt::merge_step(&a, &b), None, None)
            }
        };
        let (text, model) = if verbatim.len() <= NODE_BYTES {
            (verbatim, None)
        } else {
            let (text, model) = self
                .write_line((scope, addr), &context, &step, capture_thread, urgent)
                .await?;
            (text, Some(model))
        };
        let node = StoredNode {
            text: crate::core::sanitize_for_jsonb(&text),
            model,
            source_event_id,
            source_thread_id,
        };
        store::insert_node(&self.pool, scope, addr, &node).await?;
        Ok(node)
    }

    async fn admit(&self) -> Result<(CompactionModel, Admission), NodeError> {
        loop {
            let woken = self.wake_parked.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.is_paused() {
                return Err(NodeError::Paused);
            }
            let model = self.model().await?;
            let breaker = self.breakers.breaker(&model.lane, &model.model);
            self.set_failing_model(breaker.is_open().then_some(model.model.as_str()))
                .await;
            tokio::select! {
                admission = breaker.admit() => {
                    // INVARIANT: The unset preference's default follows the configured
                    // providers, and no preference change announces that.
                    if !admission.is_probe() || self.model().await?.same_route(&model) {
                        return Ok((model, admission));
                    }
                }
                () = &mut woken => {}
            }
        }
    }

    async fn model(&self) -> Result<CompactionModel, NodeError> {
        self.deps.model().await.map_err(NodeError::ModelUnavailable)
    }

    async fn write_line(
        self: &Arc<Self>,
        node: (SummaryScope, NodeAddr),
        context: &ViewBlocks,
        step: &str,
        capture_thread: Option<Uuid>,
        urgent: bool,
    ) -> Result<(String, String), NodeError> {
        let generation = self.spend_cap_wait.lock().unwrap().generation;
        let capture = AuxCapture::for_thread_or_home(
            &self.bus,
            capture_thread,
            ContextPurpose::SummaryCompaction,
        );
        let mut stepped_from: HashSet<String> = HashSet::new();
        let (model, admission, permit, tier, fitted) = loop {
            let (model, admission) = self.admit().await?;
            self.ensure_episode().await;
            if !self.may_call(node.0, &model.model) {
                drop(admission);
                if self.follow_price().await {
                    return Err(NodeError::Paused);
                }
                continue;
            }
            let permit = self.lanes.lane(&model.lane).acquire(urgent).await;
            if !admission.still_admitted() || !self.may_call(node.0, &model.model) {
                continue;
            }
            // INVARIANT: The probe asks for the standard tier: a Flex refusal would hand the
            // probe on at once and leave the outage with no back-off.
            let tier = (!urgent
                && !admission.is_probe()
                && model.flex
                && self.flex_refused(node) < FLEX_TRIES)
                .then_some(ServiceTier::Flex);
            let request = prompt::request(context, step);
            let mut spent = Spent::default();
            let fitted = fit_line(&model, tier, request, &capture, &mut spent).await;
            self.record_spend(&model.model, spent.served_tier, spent.tokens)
                .await;
            match fitted {
                Err(LineError::OtherVersion(_)) if stepped_from.insert(model.model.clone()) => {}
                Err(LineError::OtherVersion(e)) => {
                    break (
                        model,
                        admission,
                        permit,
                        tier,
                        Err(LineError::CallFailed(e)),
                    )
                }
                fitted => break (model, admission, permit, tier, fitted),
            }
        };
        // INVARIANT: A Flex refusal has its own fallback, the standard tier after
        // [`FLEX_TRIES`], so it says nothing about whether the model is up.
        let flex_refused = tier.is_some()
            && matches!(&fitted, Err(LineError::CallFailed(e)) if crate::llm::is_capacity_error(e));
        let transition = match &fitted {
            Err(LineError::SpendCapped(_)) => {
                drop(admission);
                Transition::Unchanged
            }
            _ if flex_refused => {
                drop(admission);
                Transition::Unchanged
            }
            Err(LineError::CallFailed(_)) => admission.failed(),
            _ => admission.succeeded(),
        };
        self.breaker_moved(&model, transition).await;
        match fitted {
            Ok(line) => {
                permit.succeeded();
                self.flex_refusals.lock().unwrap().remove(&node);
                self.set_waiting_for_model(false).await;
                Ok((line, model.model))
            }
            Err(LineError::SpendCapped(cap)) => {
                if cap.provider == crate::llm::ProviderKind::ChatGptPlan {
                    crate::engine::event_bus::spend_cap::failed(&self.bus, &cap).await;
                }
                let until = crate::engine::event_bus::spend_cap::status(&self.bus)
                    .await
                    .into_iter()
                    .find(|hold| hold.provider == cap.provider)
                    .map(|hold| hold.held_until)
                    .unwrap_or_else(|| {
                        cap.resets_at.unwrap_or(
                            chrono::Utc::now() + crate::llm::spend_cap::SPEND_CAP_HOLD_DEFAULT,
                        )
                    });
                let changed = {
                    let mut wait = self.spend_cap_wait.lock().unwrap();
                    if wait.generation == generation {
                        wait.held_until = Some(until);
                        wait.resets_at = cap.resets_at;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.announce_progress().await;
                }
                Err(NodeError::SpendCapped(cap.provider, until))
            }
            Err(LineError::CallFailed(e)) => {
                if crate::llm::is_capacity_error(&e) {
                    permit.congested();
                    if tier.is_some() {
                        *self.flex_refusals.lock().unwrap().entry(node).or_default() += 1;
                    }
                }
                Err(NodeError::Failed(e))
            }
            Err(LineError::OtherVersion(e)) => Err(NodeError::Failed(e)),
            Err(LineError::Empty) => {
                Err(NodeError::Failed("the model returned an empty line".into()))
            }
        }
    }

    fn flex_refused(&self, node: (SummaryScope, NodeAddr)) -> u32 {
        self.flex_refusals
            .lock()
            .unwrap()
            .get(&node)
            .copied()
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Take {
    Any,
    UrgentOnly,
}

fn owed_in(q: &Queue, scope: SummaryScope) -> bool {
    q.backfill.as_ref().is_some_and(|b| b.owed.contains(&scope))
}

/// INVARIANT: Whether queued `scope` drains as urgent. The workspace drain the backfill
/// still owes never does, though a live event marked it: it holds up to
/// [`MAX_LIMIT`] calls of history, and urgent ones would starve every other
/// call in the lane.
fn urgency(q: &Queue, scope: SummaryScope) -> bool {
    let backfilling = scope == SummaryScope::Workspace && owed_in(q, scope);
    q.urgent.contains(&scope) && !backfilling
}

fn mark_dirty_in(q: &mut Queue, scope: SummaryScope, urgent: bool) {
    match q.draining.get_mut(&scope) {
        Some(redirty) => *redirty = true,
        None => enqueue(q, scope, urgent),
    }
}

fn enqueue(q: &mut Queue, scope: SummaryScope, urgent: bool) {
    if urgent {
        q.urgent.insert(scope);
    }
    if !q.queued.insert(scope) {
        if urgent {
            q.order.retain(|s| *s != scope);
            q.order.push_front(scope);
        }
        return;
    }
    if urgent {
        q.order.push_front(scope);
    } else {
        q.order.push_back(scope);
    }
}

/// INVARIANT: Why [`fit_line`] gave no line. The breaker counts only a failed call: an
/// empty line means the provider answered.
enum LineError {
    SpendCapped(crate::llm::spend_cap::SpendCapReached),
    CallFailed(String),
    /// INVARIANT: The router would have moved to another version of the model, whose
    /// price nobody checked, so it sent nothing.
    OtherVersion(String),
    Empty,
}

/// INVARIANT: Ask for a line until it fits, in one conversation (OptChat §4). After
/// [`TRIES`] answers the shortest wins, a few bytes over at worst: the size is
/// a target nothing downstream relies on.
///
/// The purpose's deadline covers every round. It bounds each provider call,
/// never its record, so a round that answered in time is never lost. Every
/// round that answered adds to `spent`, whether or not the node then fails.
async fn fit_line(
    model: &CompactionModel,
    tier: Option<ServiceTier>,
    request: MessageContent,
    capture: &AuxCapture,
    spent: &mut Spent,
) -> Result<String, LineError> {
    let mut messages = vec![Message {
        role: "user".to_string(),
        content: request,
    }];
    let mut tries: Vec<String> = Vec::new();
    let capture = capture.until(tokio::time::Instant::now() + model.deadline);
    loop {
        let call = capture.chat(
            model.provider.as_ref(),
            messages.clone(),
            vec![],
            crate::llm::ModelSelection::model(&model.model)
                .with_effort(model.effort.as_deref())
                .with_service_tier(tier)
                .with_cache_mode(CacheMode::Explicit)
                .with_pinned_model(Some(&model.model)),
            Some(prompt::COMPACT),
            None,
        );
        let response = call.await.map_err(|e| {
            if let Some(cap) = e.downcast_ref::<crate::llm::spend_cap::SpendCapReached>() {
                LineError::SpendCapped(cap.clone())
            } else if e
                .downcast_ref::<crate::llm::chatgpt_plan_error::ChatGptPlanError>()
                .is_some_and(|error| {
                    error.failure
                        == crate::llm::chatgpt_plan_error::ChatGptPlanFailure::LimitReached
                })
            {
                LineError::SpendCapped(crate::llm::spend_cap::SpendCapReached {
                    provider: crate::llm::ProviderKind::ChatGptPlan,
                    resets_at: None,
                    message: e.to_string(),
                })
            } else if e.is::<crate::llm::GenerationStepRefused>() {
                LineError::OtherVersion(e.to_string())
            } else if e.is::<tokio::time::error::Elapsed>() {
                LineError::CallFailed(format!("timed out after {:?}", model.deadline))
            } else {
                LineError::CallFailed(e.to_string())
            }
        })?;
        let usage = response.usage.unwrap_or_default();
        spent.tokens.input += f64::from(usage.input_tokens);
        spent.tokens.cache_read += f64::from(usage.cache_read_tokens);
        spent.tokens.cache_write += f64::from(usage.cache_creation_tokens);
        spent.tokens.output += f64::from(usage.output_tokens);
        spent.served_tier = usage.service_tier;
        let line = response.content.unwrap_or_default().trim().to_string();
        if line.is_empty() {
            return Err(LineError::Empty);
        }
        tries.push(line.clone());
        if line.len() <= NODE_BYTES || tries.len() >= TRIES {
            break;
        }
        messages.push(Message {
            role: "assistant".to_string(),
            content: MessageContent::Text(line.clone()),
        });
        messages.push(Message {
            role: "user".to_string(),
            content: MessageContent::Text(prompt::too_long(&line)),
        });
    }
    Ok(tries
        .into_iter()
        .min_by_key(String::len)
        .expect("at least one try"))
}

#[derive(Default)]
struct Spent {
    tokens: Tokens,
    served_tier: Option<ServiceTier>,
}

fn raw_context(entries: &[LogEntry], end: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut bytes = 0;
    for entry in entries[..end].iter().rev() {
        let line = entry.raw_line();
        bytes += line.len() + 1;
        if bytes > RAW_CONTEXT_BYTES {
            break;
        }
        lines.push(line);
    }
    lines.reverse();
    lines
}

/// Kind tags the log no longer writes (`docs/temporary-measures.md`, "Retired
/// entry kind tags in verbatim nodes").
const RETIRED_TAGS: &[&str] = &["user: ", "talk: ", "tool: ", "echo: ", "work: "];

fn carries_retired_tag(text: &str) -> bool {
    let artifact = format!("{}: ", EntryKind::Artifact.as_str());
    !text.starts_with(&artifact)
        && text
            .lines()
            .any(|line| RETIRED_TAGS.iter().any(|tag| line.starts_with(tag)))
}

fn names_another_sender(message: &str) -> bool {
    let tags = [ActorMode::Agent, ActorMode::Engine]
        .map(|mode| format!("{}: ", EntryKind::Prompt(mode).as_str()));
    message
        .lines()
        .any(|line| tags.iter().any(|tag| line.starts_with(tag.as_str())))
}

fn with_ancestors(node: NodeAddr, nodes: &HashMap<NodeAddr, StoredNode>) -> Vec<NodeAddr> {
    let mut out = vec![node];
    let mut span = 2 * node.span;
    loop {
        let parent = NodeAddr {
            start: node.start - node.start % span,
            span,
        };
        if !nodes.contains_key(&parent) {
            return out;
        }
        out.push(parent);
        span *= 2;
    }
}

fn turn_message(title: &str, lines: Option<&[String]>) -> String {
    let body = match lines {
        Some(lines) if !lines.is_empty() => lines.join("\n"),
        _ => "(no messages)".to_string(),
    };
    format!("{}: [{title}]\n{body}", EntryKind::Turn.as_str())
}

#[async_trait::async_trait]
trait TreeSource: Send + Sync {
    fn len(&self) -> u64;

    fn leaf_order(&self) -> LeafOrder;

    async fn leaf(&self, index: u64) -> Result<LeafInput, BoxError>;

    fn capture_thread(&self, addr: NodeAddr) -> Option<Uuid>;
}

struct ThreadSource<'a> {
    thread_id: Uuid,
    entries: &'a [LogEntry],
}

#[async_trait::async_trait]
impl TreeSource for ThreadSource<'_> {
    fn len(&self) -> u64 {
        self.entries.len() as u64
    }

    fn leaf_order(&self) -> LeafOrder {
        LeafOrder::Windowed
    }

    async fn leaf(&self, index: u64) -> Result<LeafInput, BoxError> {
        let entry = &self.entries[index as usize];
        Ok(LeafInput {
            message: entry.message(),
            context: LeafContext::View,
            source_event_id: entry.event_id,
            source_thread_id: None,
        })
    }

    fn capture_thread(&self, _addr: NodeAddr) -> Option<Uuid> {
        Some(self.thread_id)
    }
}

struct WorkspaceSource<'a> {
    compactor: &'a Compactor,
    leaves: &'a [WorkspaceLeaf],
    threads: Mutex<HashMap<Uuid, Option<Arc<ThreadSnapshot>>>>,
}

struct ThreadSnapshot {
    title: String,
    log: log::ThreadLog,
}

const THREAD_CACHE: usize = 64;

impl<'a> WorkspaceSource<'a> {
    fn new(compactor: &'a Compactor, leaves: &'a [WorkspaceLeaf]) -> Self {
        Self {
            compactor,
            leaves,
            threads: Mutex::default(),
        }
    }

    async fn thread(&self, id: Uuid) -> Result<Option<Arc<ThreadSnapshot>>, BoxError> {
        if let Some(hit) = self.threads.lock().unwrap().get(&id) {
            return Ok(hit.clone());
        }
        let pool = &self.compactor.pool;
        let snapshot = match store::thread_in_scope(pool, id).await? {
            None => None,
            Some(info) => {
                let loaded = store::load_thread_log(pool, id, info.kind).await?;
                Some(Arc::new(ThreadSnapshot {
                    title: info.title.unwrap_or_else(|| "Untitled thread".to_string()),
                    log: loaded.log,
                }))
            }
        };
        let mut cache = self.threads.lock().unwrap();
        if cache.len() >= THREAD_CACHE {
            cache.clear();
        }
        cache.insert(id, snapshot.clone());
        Ok(snapshot)
    }
}

#[async_trait::async_trait]
impl TreeSource for WorkspaceSource<'_> {
    fn len(&self) -> u64 {
        self.leaves.len() as u64
    }

    fn leaf_order(&self) -> LeafOrder {
        LeafOrder::Any
    }

    /// INVARIANT: A turn leaf compresses that turn's entries as raw lines, and reads the
    /// thread's earlier entries the same way as context. It reads no summary
    /// line, so it never waits on a tree and lands the same whichever scope
    /// built first. It never reads another thread, so a delete leaves no line
    /// written from the deleted words.
    async fn leaf(&self, index: u64) -> Result<LeafInput, BoxError> {
        let (event_id, thread_id) = match &self.leaves[index as usize] {
            WorkspaceLeaf::Artifact {
                event_id,
                path,
                commit,
                verb,
                ..
            } => {
                let mut message = format!("{}: {path} ({verb})", EntryKind::Artifact.as_str());
                if let Some(content) = self.compactor.deps.read_artifact(path, commit) {
                    message.push('\n');
                    message.push_str(&log::cap(&content));
                }
                return Ok(LeafInput {
                    message,
                    context: LeafContext::Raw(Vec::new()),
                    source_event_id: *event_id,
                    source_thread_id: None,
                });
            }
            WorkspaceLeaf::Turn {
                event_id,
                thread_id,
            } => (*event_id, *thread_id),
        };
        let leaf = |message: String, context: Vec<String>| LeafInput {
            message,
            context: LeafContext::Raw(context),
            source_event_id: event_id,
            source_thread_id: Some(thread_id),
        };
        let Some(thread) = self.thread(thread_id).await? else {
            return Ok(leaf(
                turn_message("(a thread no longer here)", None),
                Vec::new(),
            ));
        };
        let Some(turn) = thread.log.turn(event_id) else {
            return Ok(leaf(turn_message(&thread.title, None), Vec::new()));
        };
        let entries = &thread.log.entries;
        let lines: Vec<String> = entries[turn.entries.clone()]
            .iter()
            .map(|e| prompt::flatten(&e.raw_line()))
            .collect();
        Ok(leaf(
            turn_message(&thread.title, Some(&lines)),
            raw_context(entries, turn.entries.start),
        ))
    }

    fn capture_thread(&self, addr: NodeAddr) -> Option<Uuid> {
        self.leaves[addr.start as usize..addr.end() as usize]
            .iter()
            .rev()
            .find_map(WorkspaceLeaf::capture_thread)
    }
}
