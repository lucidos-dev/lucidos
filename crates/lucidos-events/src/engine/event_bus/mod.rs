use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::engine::thread_events::{EventMeta, ThreadEvent};
use crate::engine::thread_lifecycle::ThreadStatus;

pub use crate::{EmitResult, HistoricalReplay};

#[path = "../event_bus_system_event.rs"]
mod system_event;
pub use system_event::{ArtifactWriter, SubThreadCardKind, SystemEvent};

/// CC session-end status — always `'idle'`. A proposed change is a review
/// artifact, not a parked loop, so it does not block the parent's "is my
/// child still working?" rollup. Pending review surfaces via the `proposed`
/// change state (and `is_blocking` clause 3) instead.
pub const STATUS_FROM_PROPOSED_CHANGE: &str = ThreadStatus::Idle.sql_literal();

/// Advisory-lock class for `EventBus::lock_thread_append`. The two-key form
/// keeps it apart from the one-key locks elsewhere in the engine.
pub const THREAD_APPEND_LOCK_CLASS: i32 = 0x6170_6e64;

pub async fn lock_thread_append(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(THREAD_APPEND_LOCK_CLASS)
        .bind(thread_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Typed union of all aggregate events.
// `Thread` carries a fat `ThreadEvent` payload; boxing would touch every emit
// site for a marginal cache win on a struct that's already cheap to clone.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum BusEvent {
    /// Thread-scoped event (persisted or transient, determined by event.is_persisted()).
    Thread {
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
    },
    /// System/global event (aggregate identity on the event itself).
    System(SystemEvent),
}

/// What flows through the broadcast channel. Consumers match on `typed`.
#[derive(Clone, Debug)]
pub struct EmittedEvent {
    /// Event UUID — always present. For persisted events this is the DB primary key;
    /// for transient events a fresh UUID is generated for SSE correlation.
    pub event_id: Uuid,
    /// DB sequence number (None for transient events).
    pub seq: Option<i64>,
    /// When the event was created.
    pub created: DateTime<Utc>,
    /// Typed event — consumers match on the variant.
    pub typed: BusEvent,
    /// Post-event projection snapshot. Set for persisted Thread events
    /// (fetched in-tx after the projection update) and for a few transient
    /// thread broadcasts that carry out-of-band projection refreshes.
    /// `None` for System events and projection-free transient Thread events.
    pub aggregate: Option<crate::core::store::ThreadAggregate>,
    /// How deep in an event-trigger chain the work that emitted this was
    /// running.
    pub depth: u32,
    /// Which trigger's fire emitted this, if any.
    pub emitting_trigger_id: Option<String>,
}

/// The depth the trigger matcher dispatches `event` at, given the depth of the
/// frame that carries it.
///
/// A domain event reads its own variant's depth, set when it was built. Every
/// other event reads the frame's. `persist` stores the same answer, so a replay
/// dispatches at the live depth.
pub fn trigger_chain_depth(event: &BusEvent, frame_depth: u32) -> u32 {
    match event {
        BusEvent::System(se) => system_trigger_chain_depth(se, frame_depth),
        BusEvent::Thread { .. } => thread_trigger_chain_depth(frame_depth),
    }
}

pub fn thread_trigger_chain_depth(frame_depth: u32) -> u32 {
    frame_depth
}

pub fn system_trigger_chain_depth(event: &SystemEvent, frame_depth: u32) -> u32 {
    match event {
        SystemEvent::DomainEvent { depth, .. } => *depth,
        _ => frame_depth,
    }
}

impl EmittedEvent {
    /// The depth the trigger matcher dispatches this frame at. See
    /// [`trigger_chain_depth`].
    pub fn trigger_chain_depth(&self) -> u32 {
        trigger_chain_depth(&self.typed, self.depth)
    }

    /// Convert to SSE-compatible JSON string.
    /// Thread events use `{ "type": "ThreadEvent", "data": { thread_id, seq?, event } }`.
    /// System events serialize via serde `#[serde(tag = "type", content = "data")]`.
    /// Every envelope carries its emitted `event_id`, separate from payload ids.
    pub fn to_sse_json(&self) -> String {
        let mut json = match &self.typed {
            BusEvent::Thread {
                thread_id,
                event,
                meta,
            } => {
                let mut event_json = serde_json::to_value(event).unwrap_or_default();
                if let Some(obj) = event_json.as_object_mut() {
                    meta.apply(obj);
                    if matches!(event, ThreadEvent::CodingAgentToolResult { .. }) {
                        ThreadEvent::strip_result_text(obj);
                    }
                    ThreadEvent::strip_tool_call_args(event.event_type(), obj);
                }
                let mut data = serde_json::json!({
                    "thread_id": thread_id.to_string(),
                    "event": event_json,
                    "created": self.created.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                });
                if let Some(seq) = self.seq {
                    data["seq"] = serde_json::json!(seq);
                }
                data["event_id"] = serde_json::json!(self.event_id.to_string());
                if let Some(agg) = &self.aggregate {
                    if let Ok(agg_json) = serde_json::to_value(agg) {
                        data["aggregate"] = agg_json;
                    }
                }
                serde_json::json!({ "type": "ThreadEvent", "data": data })
            }
            BusEvent::System(domain @ SystemEvent::DomainEvent { event_type, .. }) => {
                serde_json::json!({ "type": event_type, "data": domain.to_payload() })
            }
            BusEvent::System(event) => serde_json::to_value(event).unwrap_or_default(),
        };
        json["event_id"] = serde_json::json!(self.event_id.to_string());
        json.to_string()
    }
}

/// Trait for emitting domain events. Extracted from `EventBus` to allow
/// mock implementations in tests.
#[async_trait]
pub trait EventBusEmitter: Send + Sync {
    async fn emit(
        &self,
        event: BusEvent,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>>;
    async fn emit_system_batch(
        &self,
        mut events: Vec<SystemEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if events.len() != 1 {
            return Err("This event emitter cannot write a system event batch.".into());
        }
        self.emit(BusEvent::System(events.remove(0))).await?;
        Ok(())
    }
}

/// Full emission port for foundation crates (`lucidos-store`, `lucidos-content`,
/// `lucidos-snapshot`, `lucidos-llm`) so they can emit and broadcast events
/// without depending on `lucidos-core::engine::event_bus::EventBus`.
#[async_trait]
pub trait EventEmitter: EventBusEmitter {
    async fn emit_as_trigger(
        &self,
        event: BusEvent,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        let _ = emitting_trigger_id;
        self.emit(event).await
    }

    async fn emit_or_log(&self, event: BusEvent, ctx: &str) {
        if let Err(e) = self.emit(event).await {
            crate::warn_legacy!("[EventBus] {} emit failed: {}", ctx, e);
        }
    }

    async fn emit_or_log_as_trigger(
        &self,
        event: BusEvent,
        ctx: &str,
        emitting_trigger_id: Option<String>,
    ) {
        if let Err(e) = self.emit_as_trigger(event, emitting_trigger_id).await {
            crate::warn_legacy!("[EventBus] {} emit failed: {}", ctx, e);
        }
    }

    async fn emit_system_once(
        &self,
        _event_id: Uuid,
        event: SystemEvent,
    ) -> Result<EmitResult, Box<dyn std::error::Error + Send + Sync>> {
        self.emit(BusEvent::System(event))
            .await?
            .ok_or_else(|| "durable_announcement_requires_persisted_event".into())
    }

    fn broadcast_transient_system(&self, event: SystemEvent);

    async fn replay_historical_event(
        &self,
        replay: HistoricalReplay<'_>,
    ) -> Result<Option<i64>, sqlx::Error>;
}

#[async_trait]
impl<T: EventBusEmitter + ?Sized> EventBusEmitter for std::sync::Arc<T> {
    async fn emit(
        &self,
        event: BusEvent,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        (**self).emit(event).await
    }

    async fn emit_system_batch(
        &self,
        events: Vec<SystemEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        (**self).emit_system_batch(events).await
    }
}

#[async_trait]
impl<T: EventEmitter + ?Sized> EventEmitter for std::sync::Arc<T> {
    async fn emit_as_trigger(
        &self,
        event: BusEvent,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        (**self).emit_as_trigger(event, emitting_trigger_id).await
    }

    async fn emit_or_log(&self, event: BusEvent, ctx: &str) {
        (**self).emit_or_log(event, ctx).await
    }

    async fn emit_or_log_as_trigger(
        &self,
        event: BusEvent,
        ctx: &str,
        emitting_trigger_id: Option<String>,
    ) {
        (**self)
            .emit_or_log_as_trigger(event, ctx, emitting_trigger_id)
            .await
    }

    async fn emit_system_once(
        &self,
        event_id: Uuid,
        event: SystemEvent,
    ) -> Result<EmitResult, Box<dyn std::error::Error + Send + Sync>> {
        (**self).emit_system_once(event_id, event).await
    }

    fn broadcast_transient_system(&self, event: SystemEvent) {
        (**self).broadcast_transient_system(event)
    }

    async fn replay_historical_event(
        &self,
        replay: HistoricalReplay<'_>,
    ) -> Result<Option<i64>, sqlx::Error> {
        (**self).replay_historical_event(replay).await
    }
}

/// Emit `event` unless one with this `event_id` was ever recorded. Unlike
/// [`EventEmitter::emit_system_once`] alone, changed wording is no conflict.
pub async fn emit_system_unless_sent(
    pool: &sqlx::PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    event_id: Uuid,
    event: SystemEvent,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let sent: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE id = $1)")
        .bind(event_id)
        .fetch_one(pool)
        .await?;
    if !sent {
        event_bus.emit_system_once(event_id, event).await?;
    }
    Ok(())
}

/// Bus port for `lucidos-llm` (`AuxCapture`, `turn_chat`).
/// Lets metered model calls emit usage events, check spend-cap holds, and
/// resolve the Home thread without depending on `EventBus`.
#[async_trait]
pub trait ModelCallBus: EventEmitter + crate::llm::spend_cap::SpendCapPolicy {
    async fn ensure_home_thread(&self) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>>;
}

/// Adapts an `Arc<dyn ModelCallBus>` into a `SpendCapPolicy` trait object.
pub struct ModelCallSpendCapPolicy(pub std::sync::Arc<dyn ModelCallBus>);

#[async_trait]
impl crate::llm::spend_cap::SpendCapPolicy for ModelCallSpendCapPolicy {
    async fn check(
        &self,
        provider: Option<crate::llm::ProviderKind>,
        interactive: bool,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.0.check(provider, interactive).await
    }

    async fn failed(&self, error: &(dyn std::error::Error + Send + Sync + 'static)) {
        self.0.failed(error).await;
    }

    async fn succeeded(&self, provider: Option<crate::llm::ProviderKind>) {
        self.0.succeeded(provider).await;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct OrdinarySubmissionIntent {
    thread_id: Uuid,
    message_event_id: Uuid,
    request: serde_json::Value,
}

impl OrdinarySubmissionIntent {
    pub fn new(
        thread_id: Uuid,
        message_event_id: Uuid,
        request: &impl Serialize,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let request = serde_json::to_value(request)?;
        if thread_id.is_nil() || message_event_id.is_nil() || !request.is_object() {
            return Err("ordinary_intent_invalid".into());
        }
        Ok(Self {
            thread_id,
            message_event_id,
            request,
        })
    }

    pub fn thread_id(&self) -> Uuid {
        self.thread_id
    }

    pub fn message_event_id(&self) -> Uuid {
        self.message_event_id
    }

    pub fn request(&self) -> &serde_json::Value {
        &self.request
    }
}
