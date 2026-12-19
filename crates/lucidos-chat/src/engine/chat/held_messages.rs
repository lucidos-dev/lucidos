use crate::engine::chat::process::ChatProcessExt;
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::PreEmittedOrigin;
use crate::engine::event_bus::EventBus;
use crate::engine::thread_events::{
    ActorMode, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::engine::types::ChatImage;
use crate::engine::LucidosEngine;

macro_rules! unreleased_held_message_sql {
    () => {
        "e.aggregate = 'thread' \
   AND e.event_type = 'MessageHeld' \
   AND NOT EXISTS ( \
         SELECT 1 FROM events r \
          WHERE r.aggregate = 'thread' AND r.aggregate_id = e.aggregate_id \
            AND r.event_type = 'HeldMessageReleased' \
            AND r.payload->>'held_message_id' = e.id::text)"
    };
}

pub(crate) const UNRELEASED_HELD_MESSAGES_SQL: &str = concat!(
    "SELECT e.id, e.payload FROM events e WHERE e.aggregate_id = $1 AND ",
    unreleased_held_message_sql!(),
    " ORDER BY e.sequence ASC"
);

const WORKSPACE_HELD_MESSAGES_SQL: &str = concat!(
    "SELECT e.id, e.aggregate_id, e.payload, e.created, \
            t.title, t.first_message, t.source, t.archive_state, t.status \
       FROM events e \
       JOIN thread_summaries t ON t.thread_id::text = e.aggregate_id \
      WHERE ",
    unreleased_held_message_sql!(),
    " ORDER BY e.created DESC LIMIT $1"
);

pub use crate::engine::ports::chat::HeldMessageSummary;

#[derive(sqlx::FromRow)]
struct HeldMessageRow {
    id: Uuid,
    aggregate_id: String,
    payload: serde_json::Value,
    created: chrono::DateTime<chrono::Utc>,
    title: Option<String>,
    first_message: Option<String>,
    source: String,
    archive_state: String,
    status: String,
}

#[easy_ext::ext(HeldMessagesExt)]
pub(crate) impl LucidosEngine {
    async fn list_held_messages(&self, limit: i64) -> Result<Vec<HeldMessageSummary>, sqlx::Error> {
        list_held_messages(self.pool(), &self.workspace_name(), limit).await
    }
}

pub(crate) async fn list_held_messages(
    pool: &sqlx::PgPool,
    workspace: &str,
    limit: i64,
) -> Result<Vec<HeldMessageSummary>, sqlx::Error> {
    use crate::core::store::{char_length, format_display_title, text_preview, thread_link};
    let rows: Vec<HeldMessageRow> = sqlx::query_as(WORKSPACE_HELD_MESSAGES_SQL)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let text = row
                .payload
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            HeldMessageSummary {
                held_message_id: row.id,
                link: thread_link(workspace, &row.aggregate_id),
                thread_id: row.aggregate_id,
                title: format_display_title(row.title, row.first_message),
                channel: crate::engine::thread_lifecycle::coding_agent_source_wire_channel(
                    row.source,
                ),
                section: row.archive_state,
                status: crate::engine::thread_lifecycle::ThreadStatus::parse(&row.status),
                preview: text_preview(text),
                length: char_length(text),
                image_count: row
                    .payload
                    .get("user_image_hashes")
                    .and_then(|v| v.as_array())
                    .map_or(0, Vec::len),
                held_at: row.created,
            }
        })
        .collect())
}

#[derive(Debug, Clone)]
pub(crate) struct HeldMessage {
    pub(crate) id: Uuid,
    pub(crate) text: String,
    pub(crate) images: Option<Vec<ChatImage>>,
    pub(crate) origin: Option<MessageOrigin>,
}

pub(crate) async fn unreleased_held_messages(
    pool: &sqlx::PgPool,
    workspace: &Path,
    thread_id: Uuid,
) -> Result<Vec<HeldMessage>, sqlx::Error> {
    let rows: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(UNRELEASED_HELD_MESSAGES_SQL)
        .bind(thread_id.to_string())
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, payload)| HeldMessage {
            id,
            text: payload
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            images: super::queued_recovery::images_for_row(workspace, &payload),
            origin: held_origin(id, &payload),
        })
        .collect())
}

fn held_origin(id: Uuid, payload: &serde_json::Value) -> Option<MessageOrigin> {
    let raw = payload.get("origin").filter(|v| !v.is_null())?;
    match serde_json::from_value::<MessageOrigin>(raw.clone()) {
        Ok(origin) => Some(origin),
        Err(e) => {
            crate::log_legacy!(
                "[HeldMessages] held message {} has an origin that no longer decodes, \
                 releasing it unattributed: {}",
                id,
                e
            );
            None
        }
    }
}

pub(crate) async fn has_blocking_card(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    if crate::engine::agent_question::lookup_active_question_tool_use_id(pool, thread_id)
        .await
        .is_some()
    {
        return Ok(true);
    }
    if crate::engine::agent_permission::has_pending_permission_card(pool, thread_id).await? {
        return Ok(true);
    }
    let queued_sql = format!(
        "SELECT EXISTS (SELECT 1 FROM events q \
          WHERE q.aggregate_id = $1 AND {} AND NOT {})",
        crate::engine::question_park_sql::waiting_queued_card_sql("q"),
        crate::engine::question_park_sql::engine_raised_card_sql("q"),
    );
    sqlx::query_scalar(&queued_sql)
        .bind(thread_id.to_string())
        .fetch_one(pool)
        .await
}

pub(crate) async fn message_is_held(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    mode: ActorMode,
    pre_emitted_origin: Option<PreEmittedOrigin>,
) -> bool {
    if mode != ActorMode::Agent || pre_emitted_origin.is_some() {
        return false;
    }
    let waiting = match has_blocking_card(pool, thread_id).await {
        Ok(true) => Ok(true),
        Ok(false) => has_unreleased_held_messages(pool, thread_id).await,
        Err(e) => Err(e),
    };
    match waiting {
        Ok(held) => held,
        Err(e) => {
            crate::log_legacy!(
                "[HeldMessages] hold lookup failed on thread {}: {}; delivering",
                thread_id,
                e
            );
            false
        }
    }
}

pub(crate) async fn has_unreleased_held_messages(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!("SELECT EXISTS ({UNRELEASED_HELD_MESSAGES_SQL})"))
        .bind(thread_id.to_string())
        .fetch_one(pool)
        .await
}

pub(crate) struct ReleasedMessage {
    pub(crate) held: HeldMessage,
    pub(crate) message_id: Uuid,
}

pub(crate) async fn claim_next_held_message(
    bus: &EventBus,
    pool: &sqlx::PgPool,
    workspace: &Path,
    thread_id: Uuid,
) -> Option<ReleasedMessage> {
    let mut refused: Option<Uuid> = None;
    loop {
        let oldest = match unreleased_held_messages(pool, workspace, thread_id).await {
            Ok(held) => held.into_iter().next()?,
            Err(e) => {
                crate::log_legacy!(
                    "[HeldMessages] read failed on thread {}: {}; they stay held",
                    thread_id,
                    e
                );
                return None;
            }
        };
        if refused == Some(oldest.id) {
            crate::log_legacy!(
                "[HeldMessages] release of {} on thread {} keeps failing; it stays held",
                oldest.id,
                thread_id
            );
            return None;
        }
        let coding_agent_meta = || EventMeta {
            channel: Some(EventChannel::CODING_AGENT),
            ..EventMeta::NONE
        };
        let received = super::make_message_received(
            workspace,
            &oldest.text,
            oldest.images.as_deref(),
            None,
            None,
            None,
            None,
            ActorMode::Agent,
            None,
            None,
            None,
            oldest.origin.clone(),
            None,
        );
        let released = bus
            .emit_atomically(
                thread_id,
                vec![
                    (
                        ThreadEvent::HeldMessageReleased {
                            held_message_id: oldest.id,
                        },
                        coding_agent_meta(),
                    ),
                    (received, coding_agent_meta()),
                ],
            )
            .await;
        match released {
            Ok(Some(results)) => {
                return Some(ReleasedMessage {
                    message_id: results[1].event_id,
                    held: oldest,
                })
            }
            outcome => {
                crate::log_legacy!(
                    "[HeldMessages] release of {} on thread {} refused: {:?}",
                    oldest.id,
                    thread_id,
                    outcome.err()
                );
                refused = Some(oldest.id);
            }
        }
    }
}

fn delivery_locks() -> &'static std::sync::Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    LOCKS.get_or_init(Default::default)
}

/// INVARIANT: One lock per thread, so two releases never interleave their deliveries.
/// In memory by design: it guards a delivery in progress, and a restart ends
/// that delivery anyway.
fn delivery_lock(thread_id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
    delivery_locks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(thread_id)
        .or_default()
        .clone()
}

pub(crate) fn has_delivery_in_flight(thread_id: Uuid) -> bool {
    let lock = delivery_locks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&thread_id)
        .cloned();
    lock.is_some_and(|l| l.try_lock().is_err())
}

fn held_dispatch_admissions(
) -> &'static std::sync::Mutex<HashMap<Uuid, tokio::sync::oneshot::Sender<()>>> {
    static ADMISSIONS: OnceLock<std::sync::Mutex<HashMap<Uuid, tokio::sync::oneshot::Sender<()>>>> =
        OnceLock::new();
    ADMISSIONS.get_or_init(Default::default)
}

struct HeldDispatchAdmissionGuard {
    message_id: Uuid,
}

impl Drop for HeldDispatchAdmissionGuard {
    fn drop(&mut self) {
        held_dispatch_admissions()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.message_id);
    }
}

fn register_held_dispatch_admission(
    message_id: Uuid,
) -> (
    HeldDispatchAdmissionGuard,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    held_dispatch_admissions()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(message_id, tx);
    (HeldDispatchAdmissionGuard { message_id }, rx)
}

pub(crate) fn notify_held_dispatch_admitted(message_id: Uuid) {
    if let Some(tx) = held_dispatch_admissions()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&message_id)
    {
        let _ = tx.send(());
    }
}

async fn await_dispatch_or_admission(
    admitted_rx: tokio::sync::oneshot::Receiver<()>,
    mut handle: tokio::task::JoinHandle<()>,
) {
    let admitted = async {
        if admitted_rx.await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        _ = &mut handle => {}
        _ = admitted => {}
        _ = tokio::time::sleep(AGENT_START_GRACE) => {}
    }
}

pub(crate) fn held_message_event(
    workspace: &Path,
    text: &str,
    images: Option<&[ChatImage]>,
    mode: ActorMode,
    origin: Option<MessageOrigin>,
) -> ThreadEvent {
    ThreadEvent::MessageHeld {
        text: text.to_string(),
        user_image_hashes: crate::engine::message_events::images_to_hashes(workspace, images),
        mode,
        origin,
    }
}

/// How long a release waits for a coding agent to come up after a resume. A
/// temporary measure: see "Held-message delivery polls for the spawned
/// session" in `docs/temporary-measures.md`.
const AGENT_START_GRACE: Duration = Duration::from_secs(60);
const AGENT_POLL: Duration = Duration::from_millis(500);

#[easy_ext::ext(HeldMessageDeliveryExt)]
pub(crate) impl LucidosEngine {
    fn deliver_held_messages(
        self: &Arc<Self>,
        thread_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let lock = delivery_lock(thread_id);
            let _delivering = lock.lock().await;
            loop {
                match has_blocking_card(self.pool(), thread_id).await {
                    Ok(true) => return,
                    Ok(false) => {}
                    Err(e) => {
                        crate::log_legacy!(
                            "[HeldMessages] card lookup failed on thread {}: {}; they stay held",
                            thread_id,
                            e
                        );
                        return;
                    }
                }
                let Some(message) = claim_next_held_message(
                    &self.event_bus,
                    self.pool(),
                    &self.workspace_path,
                    thread_id,
                )
                .await
                else {
                    return;
                };
                self.deliver_held_message(thread_id, message).await;
            }
        })
    }

    /// INVARIANT: Forward one released message to the agent. Its `MessageReceived` is
    /// already recorded, which is what keeps the router from holding it a
    /// second time.
    ///
    /// Dispatch always runs in a spawned task so a session exit race cannot
    /// hold the delivery lock across an entire replacement turn. When the prior
    /// session stays live, the fast path returns promptly. When dispatch admits
    /// its own turn, its per-message admission signal releases the lock only
    /// after this message has claimed the thread and released `turn_start_gate`.
    async fn deliver_held_message(self: &Arc<Self>, thread_id: Uuid, released: ReleasedMessage) {
        let ReleasedMessage {
            held: message,
            message_id,
        } = released;
        let held_id = message.id;
        let (_admission_guard, admitted_rx) = register_held_dispatch_admission(message_id);
        let engine = self.clone();
        let dispatch = async move {
            let delivered = engine
                .process_message_with_steps(
                    &message.text,
                    None,
                    None,
                    None,
                    None,
                    None,
                    message.images.as_deref(),
                    None,
                    Some(true),
                    None,
                    Some(thread_id),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    ActorMode::Agent,
                    None,
                    None,
                    Some(PreEmittedOrigin::Message(message_id)),
                    None,
                    message.origin,
                    None,
                    crate::engine::FollowUpUrgency::Normal,
                    None,
                    None,
                )
                .await;
            if let Err(e) = delivered {
                crate::log_legacy!(
                    "[HeldMessages] delivery of {} on thread {} failed: {}",
                    held_id,
                    thread_id,
                    e
                );
            }
        };
        let dispatch: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(dispatch);
        let handle = tokio::spawn(dispatch);
        await_dispatch_or_admission(admitted_rx, handle).await;
    }

    fn spawn_held_message_release(self: &Arc<Self>, thread_id: Uuid) {
        let engine = self.clone();
        tokio::spawn(async move {
            match has_blocking_card(engine.pool(), thread_id).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(e) => {
                    crate::log_legacy!(
                        "[HeldMessages] card lookup failed on thread {}: {}; they stay held",
                        thread_id,
                        e
                    );
                    return;
                }
            }
            match has_unreleased_held_messages(engine.pool(), thread_id).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => {
                    crate::log_legacy!(
                        "[HeldMessages] backlog lookup failed on thread {}: {}; they stay held",
                        thread_id,
                        e
                    );
                    return;
                }
            }
            engine.wait_until_agent_takes_messages(thread_id).await;
            engine.deliver_held_messages(thread_id).await;
        });
    }

    /// INVARIANT: Wait until the thread's coding agent can take a message.
    ///
    /// A resumed session needs time to start, so a missing one gets a grace
    /// period. Agents that queue messages mid-turn accept immediately; others
    /// wait for an active turn to end.
    async fn wait_until_agent_takes_messages(&self, thread_id: Uuid) {
        let started = Instant::now();
        loop {
            let state = self
                .agent_sessions
                .lock()
                .await
                .get(&thread_id)
                .filter(|s| s.is_live())
                .map(|s| {
                    let queues_mid_turn = self
                        .agent_registry()
                        .capabilities(&s.coding_agent.agent_id())
                        .is_some_and(|caps| caps.supports_mid_turn_queueing);
                    (queues_mid_turn, s.is_in_flight())
                });
            match state {
                Some((true, _)) | Some((false, false)) => return,
                Some((false, true)) => {}
                None if started.elapsed() >= AGENT_START_GRACE => return,
                None => {}
            }
            tokio::time::sleep(AGENT_POLL).await;
        }
    }
}

#[cfg(test)]
#[path = "held_messages_tests.rs"]
mod tests;
