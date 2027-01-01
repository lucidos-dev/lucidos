use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use serde_json::Value;
use uuid::Uuid;

use super::domain_events::validate_general_domain_event;
use super::parked_hook_start::{ParkHookStart, ParkedHookDisposition};
use super::{BusEvent, EmitResult, EventBus, SystemEvent, ThreadAppendEffect};
use crate::core::event_hooks::{
    armed_hooks, is_observe_only_event_type, ArmedHook, EventHookAsker, HookArgs, HookArmMode,
    HookAsk, HookChoice, HookInputCard, HookTrace, HookVerdict, ObservationOutcome,
    ObservedSubject, ObservingPreflight, PendingEvent, Refusal, RefusalCause, ASKED_EVENT_TYPES,
    FIRST_MESSAGE_EVENT_TYPE, FIRST_MESSAGE_KEY, LANE_LANDING_REQUESTED_EVENT,
    TIMEOUT_CEILING_SECS,
};
use crate::engine::thread_events::{EventChannel, EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::trigger_context::{
    current_event_trigger_depth, current_trigger_id, EVENT_TRIGGER_DEPTH,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const OBSERVING_HOOK_CONCURRENCY: usize = 4;
const MAX_OBSERVED_REASON_CHARS: usize = 512;

pub(super) struct HookGate {
    armed: RwLock<ArmedCache>,
    asker: OnceLock<Arc<dyn EventHookAsker>>,
    observing_slots: Arc<tokio::sync::Semaphore>,
}

impl Default for HookGate {
    fn default() -> Self {
        Self {
            armed: RwLock::new(ArmedCache::default()),
            asker: OnceLock::new(),
            observing_slots: Arc::new(tokio::sync::Semaphore::new(OBSERVING_HOOK_CONCURRENCY)),
        }
    }
}

#[derive(Default)]
struct ArmedCache {
    generation: u64,
    hooks: Option<Arc<Vec<ArmedHook>>>,
}

impl HookGate {
    async fn armed(&self, pool: &sqlx::PgPool) -> Result<Arc<Vec<ArmedHook>>, BoxError> {
        let generation = {
            let cache = self.armed.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hooks) = &cache.hooks {
                return Ok(Arc::clone(hooks));
            }
            cache.generation
        };
        let hooks = Arc::new(armed_hooks(pool).await?);
        let mut cache = self.armed.write().unwrap_or_else(|e| e.into_inner());
        if cache.generation == generation {
            cache.hooks = Some(Arc::clone(&hooks));
        }
        Ok(hooks)
    }

    pub(super) fn forget_armed_hooks(&self) {
        let mut cache = self.armed.write().unwrap_or_else(|e| e.into_inner());
        cache.generation += 1;
        cache.hooks = None;
    }
}

#[derive(Debug)]
#[must_use = "an Asked token is spent by EventBus::emit_asked"]
pub struct Asked {
    event_type: &'static str,
    thread_id: Uuid,
    returned: Vec<SystemEvent>,
    knowhow: Vec<String>,
    observing: Option<DeferredObservation>,
}

/// INVARIANT: observers of a written asking event start once its row is
/// written, so each observation names that row. A failed write, a guarded
/// append that writes no row, or a dropped token still starts them once,
/// with no request ID. Observing never waits on the request, nor it on them.
struct DeferredObservation {
    bus: EventBus,
    batch: ObservingBatch,
}

impl std::fmt::Debug for DeferredObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeferredObservation")
            .field("hooks", &self.batch.hooks.len())
            .finish_non_exhaustive()
    }
}

impl Asked {
    fn observe(&mut self, request_event_id: Option<Uuid>) {
        if let Some(DeferredObservation { bus, batch }) = self.observing.take() {
            bus.spawn_observing_hooks(batch, request_event_id);
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.observe(None);
    }
}

#[derive(Debug)]
#[must_use = "an AskedLaneLanding token is spent by EventBus::emit_asked_system or EventBus::emit_asked_lane_thread_event"]
pub struct AskedLaneLanding {
    event_type: &'static str,
    returned: Vec<SystemEvent>,
}

impl AskedLaneLanding {
    pub fn empty() -> Self {
        Self {
            event_type: LANE_LANDING_REQUESTED_EVENT,
            returned: Vec::new(),
        }
    }

    pub fn has_returned_events(&self) -> bool {
        !self.returned.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HookRefusal {
    pub slug: Option<String>,
    pub cause: RefusalCause,
    pub reason: String,
    pub input: Option<Box<HookInputCard>>,
    pub reenter_prompt: Option<String>,
    pub action: Option<Box<crate::core::event_hooks::HookAction>>,
}

impl HookRefusal {
    pub fn proposal_refusal(&self) -> crate::core::event_hooks::ProposalHookRefusal {
        crate::core::event_hooks::ProposalHookRefusal {
            reason: self.reason.clone(),
            action: self.action.as_deref().cloned(),
        }
    }
}

impl std::fmt::Display for HookRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.slug {
            Some(slug) => write!(f, "The event hook '{slug}' stopped this: {}", self.reason),
            None => write!(f, "The event hooks stopped this: {}", self.reason),
        }
    }
}

impl std::error::Error for HookRefusal {}

fn actor_of(event: &ThreadEvent, meta: &EventMeta) -> Option<MessageOrigin> {
    meta.actor.clone().or_else(|| match event {
        ThreadEvent::MessageReceived { origin, .. }
        | ThreadEvent::TriggerStarted { origin, .. }
        | ThreadEvent::ChangeProposed { origin, .. } => origin.clone(),
        _ => None,
    })
}

impl EventBus {
    pub async fn park_hook_start(
        &self,
        thread_id: Uuid,
        start: ParkHookStart,
        mut input: Box<HookInputCard>,
    ) -> Result<bool, BoxError> {
        input.starter_id = Some(start.starter_id);
        let event = ThreadEvent::UserQuestionAsked {
            tool_use_id: start.card_id.to_string(),
            batch: None,
            cc_session_id: String::new(),
            question: input.label.clone(),
            options: input.question_options(),
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: Some(input),
        };
        let meta = EventMeta {
            channel: start.meta.channel,
            event_id: Some(start.card_id),
            ..EventMeta::NONE
        };
        let mut events = Vec::with_capacity(2);
        if start.previous_card.is_none() {
            let mut starter = start.starter.to_payload(&start.meta);
            starter["type"] = Value::String(start.starter.event_type().into());
            events.push((
                ThreadEvent::HookStartParked {
                    starter_id: start.starter_id,
                    starter,
                },
                EventMeta {
                    channel: start.meta.channel,
                    ..EventMeta::NONE
                },
            ));
        }
        events.push((event, meta));
        Ok(self
            .append_thread_events_with_question(
                thread_id,
                events,
                super::thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::ParkHookStart(Box::new(start))),
            )
            .await?
            .is_some())
    }

    pub async fn install_event_hook_asker(
        &self,
        asker: Arc<dyn EventHookAsker>,
    ) -> Result<(), BoxError> {
        if self.hook_gate.asker.set(asker).is_err() {
            return Err("an event hook asker is already installed".into());
        }
        self.hook_gate.armed(&self.pool).await.map(drop)
    }

    pub async fn hooks_armed_on(&self, event_type: &str) -> Result<bool, BoxError> {
        let armed = self.hook_gate.armed(&self.pool).await?;
        Ok(armed
            .iter()
            .any(|hook| hook.event_type == event_type && hook.mode == HookArmMode::Enforcing))
    }

    pub async fn any_hooks_armed_on(&self, event_type: &str) -> Result<bool, BoxError> {
        let armed = self.hook_gate.armed(&self.pool).await?;
        Ok(armed.iter().any(|hook| hook.event_type == event_type))
    }

    pub async fn observing_hooks_armed_on(&self, event_type: &str) -> Result<bool, BoxError> {
        let armed = self.hook_gate.armed(&self.pool).await?;
        Ok(armed.iter().any(|hook| {
            hook.event_type == event_type
                && (is_observe_only_event_type(event_type) || hook.mode == HookArmMode::Observing)
        }))
    }

    pub async fn observe_first_message(
        &self,
        thread_id: Uuid,
        request_event_id: Option<Uuid>,
        event: &ThreadEvent,
        meta: &EventMeta,
        arguments: &HookArgs,
        emitting_trigger_id: Option<String>,
    ) {
        let armed = match self.hook_gate.armed(&self.pool).await {
            Ok(armed) => armed,
            Err(e) => {
                crate::log_legacy!(
                    "[EventHooks] observing {FIRST_MESSAGE_EVENT_TYPE} on {thread_id} skipped: could not read armed hooks: {e}"
                );
                return;
            }
        };
        let observing: Vec<ArmedHook> = armed
            .iter()
            .filter(|hook| {
                hook.event_type == FIRST_MESSAGE_EVENT_TYPE && hook.mode == HookArmMode::Observing
            })
            .cloned()
            .collect();
        if observing.is_empty() {
            return;
        }
        let mut pending = PendingEvent::of_thread(thread_id, event, meta);
        if let Value::Object(payload) = &mut pending.payload {
            payload.insert(FIRST_MESSAGE_KEY.to_string(), Value::Bool(true));
        }
        let emit_depth = super::thread_emit_depth(thread_id);
        self.spawn_observing_hooks(
            ObservingBatch {
                hooks: observing,
                pending,
                arguments: arguments.clone(),
                thread_id: Some(thread_id),
                built_in_refused: None,
                chain_depth: emit_depth,
                emit_depth,
                emitting_trigger_id,
            },
            request_event_id,
        );
    }

    pub async fn hook_argument_choices(
        &self,
        slug: &str,
        argument: &str,
        query: &str,
    ) -> Result<Vec<HookChoice>, String> {
        let armed = self
            .hook_gate
            .armed(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        let hook = armed
            .iter()
            .find(|hook| hook.slug == slug && hook.mode == HookArmMode::Enforcing)
            .ok_or("This hook is not armed.")?;
        let asker = self
            .hook_gate
            .asker
            .get()
            .ok_or("No event hook choices runner is installed.")?;
        asker.choices(hook, argument, query, None).await
    }

    pub async fn observe_change_hooks(
        &self,
        pending: &PendingEvent,
        thread_id: Uuid,
        built_in_refused: bool,
    ) {
        self.observe_pending_hooks(pending, Some(thread_id), built_in_refused)
            .await;
    }

    pub async fn observe_lane_landing_hooks(
        &self,
        pending: &PendingEvent,
        thread_id: Option<Uuid>,
        built_in_refused: bool,
    ) {
        self.observe_pending_hooks(pending, thread_id, built_in_refused)
            .await;
    }

    async fn observe_pending_hooks(
        &self,
        pending: &PendingEvent,
        thread_id: Option<Uuid>,
        built_in_refused: bool,
    ) {
        let armed = match self.hook_gate.armed(&self.pool).await {
            Ok(armed) => armed,
            Err(e) => {
                crate::log_legacy!(
                    "[EventHooks] {} {:?}: could not read armed hooks for observation: {e}",
                    pending.event_type,
                    thread_id
                );
                return;
            }
        };
        let matching: Vec<ArmedHook> = armed
            .iter()
            .filter(|hook| {
                hook.event_type == pending.event_type
                    && (is_observe_only_event_type(&hook.event_type)
                        || hook.mode == HookArmMode::Observing)
            })
            .cloned()
            .collect();
        if matching.is_empty() {
            return;
        }
        let mut snapshot = pending.clone();
        mark_built_in_refused(&mut snapshot, built_in_refused);
        let emit_depth = thread_id.map_or(0, super::thread_emit_depth);
        self.spawn_observing_hooks(
            ObservingBatch {
                hooks: matching,
                pending: snapshot,
                arguments: HookArgs::new(),
                thread_id,
                built_in_refused: Some(built_in_refused),
                chain_depth: emit_depth.max(1),
                emit_depth,
                emitting_trigger_id: current_trigger_id(),
            },
            None,
        );
    }

    fn spawn_observing_hooks(&self, batch: ObservingBatch, request_event_id: Option<Uuid>) {
        let ObservingBatch {
            hooks,
            pending,
            arguments,
            thread_id,
            built_in_refused,
            chain_depth,
            emit_depth,
            emitting_trigger_id,
        } = batch;
        let request = ObservedRequest {
            event_type: pending.event_type.clone(),
            thread_id,
            request_event_id,
            subject: ObservedSubject::of_payload(&pending.payload).map(Box::new),
            built_in_refused,
            emit_depth: emit_depth.max(current_event_trigger_depth()),
            emitting_trigger_id: emitting_trigger_id.or_else(|| {
                (pending.event_type == "TriggerStarted")
                    .then(|| pending.payload["trigger_id"].as_str().map(str::to_string))
                    .flatten()
            }),
        };
        let asker = self.hook_gate.asker.get().cloned();
        for hook in hooks {
            let bus = self.clone();
            let pending = pending.clone();
            let request = request.clone();
            let Some(asker) = asker.clone() else {
                tokio::spawn(async move {
                    let observation = Observation::without_answer(
                        ObservationOutcome::Unavailable,
                        "no event hook runner is installed".to_string(),
                    );
                    bus.emit_observed(hook, request, 0, observation).await;
                });
                continue;
            };
            let permit = match Arc::clone(&self.hook_gate.observing_slots).try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    tokio::spawn(async move {
                        let observation = match asker.preflight_observing(&hook, &pending).await {
                            ObservingPreflight::Skipped => return,
                            ObservingPreflight::Changed(reason) => {
                                Observation::without_answer(ObservationOutcome::Changed, reason)
                            }
                            ObservingPreflight::Matches => Observation::without_answer(
                                ObservationOutcome::Unavailable,
                                "Observing hook concurrency limit reached.".to_string(),
                            ),
                        };
                        bus.emit_observed(hook, request, 0, observation).await;
                    });
                    continue;
                }
            };
            let arguments = arguments.clone();
            tokio::spawn(async move {
                let started = tokio::time::Instant::now();
                let timed = tokio::time::timeout(
                    Duration::from_secs(TIMEOUT_CEILING_SECS),
                    asker.ask(HookAsk {
                        hook: &hook,
                        pending: &pending,
                        arguments: &arguments,
                        chain_depth,
                        can_answer: false,
                    }),
                )
                .await;
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                drop(permit);
                let Some(observation) = observation_from_verdict(&hook.slug, timed) else {
                    return;
                };
                bus.emit_observed(hook, request, duration_ms, observation)
                    .await;
            });
        }
    }

    async fn emit_observed(
        &self,
        hook: ArmedHook,
        request: ObservedRequest,
        duration_ms: u64,
        observation: Observation,
    ) {
        let slug = hook.slug;
        let event = SystemEvent::EventHookObserved {
            slug: slug.clone(),
            content_hash: hook.content_hash,
            event_type: request.event_type,
            thread_id: request.thread_id,
            duration_ms,
            returned_event_count: observation.returned_event_count,
            outcome: observation.outcome,
            argument: observation.argument,
            reason: observation.reason.map(|text| bound_observed_reason(&text)),
            request_event_id: request.request_event_id,
            subject: request.subject,
            built_in_refused: request.built_in_refused,
            trace: observation.trace.map(Box::new),
        };
        let emitted = EVENT_TRIGGER_DEPTH
            .scope(
                request.emit_depth,
                self.emit_as_trigger(BusEvent::System(event), request.emitting_trigger_id),
            )
            .await;
        if let Err(e) = emitted {
            crate::log_legacy!("[EventHooks] EventHookObserved for '{slug}' not recorded: {e}");
        }
    }

    pub async fn ask_hooks(
        &self,
        thread_id: Uuid,
        event: &ThreadEvent,
        meta: &EventMeta,
    ) -> Result<Asked, HookRefusal> {
        self.ask_hooks_with_args(thread_id, event, meta, &HookArgs::new())
            .await
    }

    pub async fn ask_hooks_with_built_in_refused(
        &self,
        thread_id: Uuid,
        event: &ThreadEvent,
        meta: &EventMeta,
        built_in_refused: bool,
    ) -> Result<Asked, HookRefusal> {
        self.judge_hooks(
            thread_id,
            event,
            meta,
            &HookArgs::new(),
            false,
            Some(built_in_refused),
        )
        .await
    }

    pub async fn ask_hooks_with_args(
        &self,
        thread_id: Uuid,
        event: &ThreadEvent,
        meta: &EventMeta,
        arguments: &HookArgs,
    ) -> Result<Asked, HookRefusal> {
        self.ask_start_hooks(thread_id, event, meta, arguments, false)
            .await
    }

    /// Ask the start funnel's hooks. Missing input may wait in the shared card slot.
    pub async fn ask_start_hooks(
        &self,
        thread_id: Uuid,
        event: &ThreadEvent,
        meta: &EventMeta,
        arguments: &HookArgs,
        can_park: bool,
    ) -> Result<Asked, HookRefusal> {
        let result = self
            .judge_hooks(thread_id, event, meta, arguments, can_park, None)
            .await;
        if let (
            Err(refusal),
            ThreadEvent::MessageReceived {
                parent_thread_id: Some(parent),
                wake_mode,
                text,
                ..
            },
        ) = (&result, event)
        {
            if refusal.input.is_none()
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT FROM parked_hook_starts WHERE thread_id = $1)",
                )
                .bind(thread_id)
                .fetch_one(&self.pool)
                .await
                .unwrap_or(false)
            {
                self.report_refused_child(
                    *parent,
                    thread_id,
                    *wake_mode,
                    text,
                    refusal.to_string(),
                )
                .await;
            }
        }
        result
    }

    async fn judge_hooks(
        &self,
        thread_id: Uuid,
        event: &ThreadEvent,
        meta: &EventMeta,
        arguments: &HookArgs,
        can_park: bool,
        observing_built_in_refused: Option<bool>,
    ) -> Result<Asked, HookRefusal> {
        let event_type = event.event_type();
        let is_start = matches!(event_type, FIRST_MESSAGE_EVENT_TYPE | "TriggerStarted");
        let can_park = can_park && is_start;
        let mut asked = Asked {
            event_type,
            thread_id,
            returned: Vec::new(),
            knowhow: Vec::new(),
            observing: None,
        };
        let actor = actor_of(event, meta);
        if !ASKED_EVENT_TYPES.contains(&event_type)
            || matches!(actor, Some(MessageOrigin::EventHook { .. }))
        {
            return Ok(asked);
        }
        let refuse = |slug: Option<&str>, cause, reason: String| Refused {
            slug: slug.map(str::to_string),
            refusal: Refusal::new(cause, reason, None),
        };
        let armed = match self.hook_gate.armed(&self.pool).await {
            Ok(armed) => armed,
            Err(e) => {
                let refused = refuse(
                    None,
                    RefusalCause::Unavailable,
                    format!("the armed event hooks could not be read: {e}"),
                );
                return Err(self.record(refused, event_type, thread_id, actor).await);
            }
        };
        let mut enforcing = Vec::new();
        let mut observing = Vec::new();
        for hook in armed.iter().filter(|hook| hook.event_type == event_type) {
            match hook.mode {
                HookArmMode::Enforcing => enforcing.push(hook),
                HookArmMode::Observing => observing.push(hook.clone()),
            }
        }
        if enforcing.is_empty() && observing.is_empty() {
            return Ok(asked);
        }
        let mut pending = PendingEvent::of_thread(thread_id, event, meta);
        if event_type == FIRST_MESSAGE_EVENT_TYPE {
            match self.thread_has_started(thread_id).await {
                Ok(true) => return Ok(asked),
                Ok(false) => {
                    if let Value::Object(payload) = &mut pending.payload {
                        payload.insert(FIRST_MESSAGE_KEY.to_string(), Value::Bool(true));
                    }
                }
                Err(e) => {
                    if let Some(first) = enforcing.first() {
                        let refused = refuse(
                            Some(&first.slug),
                            RefusalCause::Unavailable,
                            format!(
                                "whether this is the thread's first message could not be read: {e}"
                            ),
                        );
                        return Err(self.record(refused, event_type, thread_id, actor).await);
                    }
                    crate::log_legacy!(
                        "[EventHooks] observing {event_type} on {thread_id} skipped: could not read first-message state: {e}"
                    );
                    return Ok(asked);
                }
            }
            if let Some(first) = enforcing.first() {
                if matches!(
                    actor,
                    Some(MessageOrigin::Workspace {
                        remote_start: Some(_),
                        ..
                    })
                ) {
                    let refused = refuse(
                        Some(&first.slug),
                        RefusalCause::Refused,
                        "Start this thread from the receiving workspace to run its event hooks."
                            .into(),
                    );
                    return Err(self.record(refused, event_type, thread_id, actor).await);
                }
            }
        }
        let chain_depth = super::thread_emit_depth(thread_id);
        if let Some(first) = enforcing.first() {
            let Some(asker) = self.hook_gate.asker.get() else {
                let refused = refuse(
                    Some(&first.slug),
                    RefusalCause::Unavailable,
                    "no event hook runner is installed".to_string(),
                );
                return Err(self.record(refused, event_type, thread_id, actor).await);
            };
            for hook in enforcing {
                let ask = HookAsk {
                    hook,
                    pending: &pending,
                    arguments,
                    chain_depth,
                    can_answer: can_park,
                };
                let verdict = asker.ask(ask).await;
                let events = match verdict {
                    HookVerdict::Skipped => continue,
                    HookVerdict::Allowed {
                        events, knowhow, ..
                    } => {
                        if let Some(id) =
                            knowhow.filter(|id| is_start && !asked.knowhow.contains(id))
                        {
                            if asked.knowhow.len() == 8 {
                                let refused = refuse(
                                    Some(&hook.slug),
                                    RefusalCause::InvalidAnswer,
                                    "A start can load knowhow from up to eight distinct hook references.".into(),
                                );
                                return Err(self
                                    .record(refused, event_type, thread_id, actor)
                                    .await);
                            }
                            asked.knowhow.push(id);
                        }
                        events
                    }
                    HookVerdict::NeedsInput {
                        argument,
                        label,
                        create_label,
                        choices_timeout_secs,
                        choices,
                    } => {
                        let reason =
                            format!("The hook '{}' needs the argument '{argument}'.", hook.slug);
                        if can_park {
                            return Err(HookRefusal {
                                slug: Some(hook.slug.clone()),
                                cause: RefusalCause::MissingInput,
                                reason,
                                input: Some(Box::new(HookInputCard {
                                    starter_id: None,
                                    hook: hook.slug.clone(),
                                    argument,
                                    label,
                                    create_label,
                                    choices_timeout_secs,
                                    choices,
                                })),
                                reenter_prompt: None,
                                action: None,
                            });
                        }
                        let refused = refuse(Some(&hook.slug), RefusalCause::MissingInput, reason);
                        return Err(self.record(refused, event_type, thread_id, actor).await);
                    }
                    HookVerdict::Refused(refusal) => {
                        let refused = Refused {
                            slug: Some(hook.slug.clone()),
                            refusal,
                        };
                        return Err(self.record(refused, event_type, thread_id, actor).await);
                    }
                };
                for returned in events {
                    if let Err(e) = validate_general_domain_event(&returned.event_type) {
                        let refused = refuse(
                            Some(&hook.slug),
                            RefusalCause::InvalidAnswer,
                            format!(
                                "The hook '{}' gave no answer: a hook returns domain events only: {e}",
                                hook.slug
                            ),
                        );
                        return Err(self.record(refused, event_type, thread_id, actor).await);
                    }
                    asked.returned.push(SystemEvent::DomainEvent {
                        event_type: returned.event_type,
                        payload: Value::Object(returned.payload),
                        depth: chain_depth,
                        transient: false,
                        actor: Some(MessageOrigin::EventHook {
                            slug: hook.slug.clone(),
                        }),
                    });
                }
            }
        }
        if !observing.is_empty() {
            if let Some(refused) = observing_built_in_refused {
                mark_built_in_refused(&mut pending, refused);
            }
            asked.observing = Some(DeferredObservation {
                bus: self.clone(),
                batch: ObservingBatch {
                    hooks: observing,
                    pending,
                    arguments: arguments.clone(),
                    thread_id: Some(thread_id),
                    built_in_refused: observing_built_in_refused,
                    chain_depth,
                    emit_depth: chain_depth,
                    emitting_trigger_id: current_trigger_id(),
                },
            });
        }
        Ok(asked)
    }

    pub async fn ask_lane_landing_hooks(
        &self,
        mut pending: PendingEvent,
        thread_id: Option<Uuid>,
        observing_built_in_refused: Option<bool>,
    ) -> Result<AskedLaneLanding, HookRefusal> {
        let event_type = LANE_LANDING_REQUESTED_EVENT;
        let mut asked = AskedLaneLanding::empty();
        if pending.event_type != event_type {
            return Ok(asked);
        }
        let refuse = |slug: Option<&str>, cause, reason: String| Refused {
            slug: slug.map(str::to_string),
            refusal: Refusal::new(cause, reason, None),
        };
        let armed = match self.hook_gate.armed(&self.pool).await {
            Ok(armed) => armed,
            Err(e) => {
                let refused = refuse(
                    None,
                    RefusalCause::Unavailable,
                    format!("the armed event hooks could not be read: {e}"),
                );
                return Err(self.record_for(refused, event_type, thread_id, None).await);
            }
        };
        let mut enforcing = Vec::new();
        let mut observing = Vec::new();
        for hook in armed.iter().filter(|hook| hook.event_type == event_type) {
            match hook.mode {
                HookArmMode::Enforcing => enforcing.push(hook),
                HookArmMode::Observing => observing.push(hook.clone()),
            }
        }
        if enforcing.is_empty() && observing.is_empty() {
            return Ok(asked);
        }
        let arguments = HookArgs::new();
        let chain_depth = thread_id.map_or(0, super::thread_emit_depth);
        if let Some(first) = enforcing.first() {
            let Some(asker) = self.hook_gate.asker.get() else {
                let refused = refuse(
                    Some(&first.slug),
                    RefusalCause::Unavailable,
                    "no event hook runner is installed".to_string(),
                );
                return Err(self.record_for(refused, event_type, thread_id, None).await);
            };
            for hook in enforcing {
                let ask = HookAsk {
                    hook,
                    pending: &pending,
                    arguments: &arguments,
                    chain_depth,
                    can_answer: false,
                };
                let events = match asker.ask(ask).await {
                    HookVerdict::Skipped => continue,
                    HookVerdict::Allowed { events, .. } => events,
                    HookVerdict::NeedsInput { argument, .. } => {
                        let reason =
                            format!("The hook '{}' needs the argument '{argument}'.", hook.slug);
                        let refused = refuse(Some(&hook.slug), RefusalCause::MissingInput, reason);
                        return Err(self.record_for(refused, event_type, thread_id, None).await);
                    }
                    HookVerdict::Refused(refusal) => {
                        let refused = Refused {
                            slug: Some(hook.slug.clone()),
                            refusal,
                        };
                        return Err(self.record_for(refused, event_type, thread_id, None).await);
                    }
                };
                for returned in events {
                    if let Err(e) = validate_general_domain_event(&returned.event_type) {
                        let refused = refuse(
                            Some(&hook.slug),
                            RefusalCause::InvalidAnswer,
                            format!(
                                "The hook '{}' gave no answer: a hook returns domain events only: {e}",
                                hook.slug
                            ),
                        );
                        return Err(self.record_for(refused, event_type, thread_id, None).await);
                    }
                    asked.returned.push(SystemEvent::DomainEvent {
                        event_type: returned.event_type,
                        payload: Value::Object(returned.payload),
                        depth: chain_depth,
                        transient: false,
                        actor: Some(MessageOrigin::EventHook {
                            slug: hook.slug.clone(),
                        }),
                    });
                }
            }
        }
        if !observing.is_empty() {
            if let Some(refused) = observing_built_in_refused {
                mark_built_in_refused(&mut pending, refused);
            }
            self.spawn_observing_hooks(
                ObservingBatch {
                    hooks: observing,
                    pending,
                    arguments,
                    thread_id,
                    built_in_refused: observing_built_in_refused,
                    chain_depth: chain_depth.max(1),
                    emit_depth: chain_depth,
                    emitting_trigger_id: current_trigger_id(),
                },
                None,
            );
        }
        Ok(asked)
    }

    pub async fn emit_asked_system(
        &self,
        asked: AskedLaneLanding,
        event: SystemEvent,
    ) -> Result<(), BoxError> {
        if asked.event_type != LANE_LANDING_REQUESTED_EVENT {
            return Err(format!(
                "an AskedLaneLanding token for {} cannot record {}",
                asked.event_type,
                event.stored_event_type()
            )
            .into());
        }
        if asked.returned.is_empty() {
            self.emit(BusEvent::System(event)).await?;
            return Ok(());
        }
        let mut batch = Vec::with_capacity(asked.returned.len() + 1);
        batch.push(event);
        batch.extend(asked.returned);
        super::EventBusEmitter::emit_system_batch(self, batch).await
    }

    pub async fn emit_asked_lane_thread_event(
        &self,
        asked: AskedLaneLanding,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
    ) -> Result<Option<EmitResult>, BoxError> {
        if asked.event_type != LANE_LANDING_REQUESTED_EVENT {
            return Err(format!(
                "an AskedLaneLanding token for {} cannot record {} on {thread_id}",
                asked.event_type,
                event.event_type()
            )
            .into());
        }
        self.emit_hook_start(
            asked.returned,
            thread_id,
            event,
            meta,
            current_trigger_id(),
            None,
        )
        .await
    }

    pub async fn emit_asked(
        &self,
        asked: Asked,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
    ) -> Result<Option<EmitResult>, BoxError> {
        let emitting_trigger_id = current_trigger_id();
        self.emit_asked_as_trigger(asked, thread_id, event, meta, emitting_trigger_id)
            .await
    }

    pub async fn emit_asked_as_trigger(
        &self,
        mut asked: Asked,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<EmitResult>, BoxError> {
        if asked.event_type != event.event_type() || asked.thread_id != thread_id {
            return Err(format!(
                "an Asked token for {} on {} cannot record {} on {thread_id}",
                asked.event_type,
                asked.thread_id,
                event.event_type()
            )
            .into());
        }
        let written = self
            .emit_hook_start(
                std::mem::take(&mut asked.returned),
                thread_id,
                event,
                EventMeta {
                    start_hook_knowhow: std::mem::take(&mut asked.knowhow),
                    ..meta
                },
                emitting_trigger_id,
                None,
            )
            .await;
        asked.observe(written_event_id(&written));
        written
    }

    pub async fn emit_parked_hook_start(
        &self,
        mut asked: Asked,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        card_id: Uuid,
    ) -> Result<Option<EmitResult>, BoxError> {
        if asked.event_type != event.event_type() || asked.thread_id != thread_id {
            return Err("Hook approval does not match the parked start.".into());
        }
        let written = self
            .emit_hook_start(
                std::mem::take(&mut asked.returned),
                thread_id,
                event,
                EventMeta {
                    start_hook_knowhow: std::mem::take(&mut asked.knowhow),
                    ..meta
                },
                current_trigger_id(),
                Some(ParkedHookDisposition::RecordStarter(card_id)),
            )
            .await;
        asked.observe(written_event_id(&written));
        written
    }

    pub async fn fail_parked_hook_start(
        &self,
        thread_id: Uuid,
        card_id: Uuid,
        starter_id: Uuid,
        channel: Option<EventChannel>,
        reason: String,
        refusal: Option<SystemEvent>,
    ) -> Result<Option<EmitResult>, BoxError> {
        let failed = |error| ThreadEvent::ResponseFailed {
            error,
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        };
        let meta = EventMeta {
            event_id: Some(starter_id),
            channel,
            ..EventMeta::NONE
        };
        let accepted = crate::engine::consumption_claim::has_accepted_input(
            &self.pool,
            thread_id,
            &starter_id.to_string(),
        )
        .await?;
        let returned: Vec<_> = refusal.into_iter().collect();
        let mut events = vec![(failed(reason), meta)];
        if accepted {
            events.push((
                ThreadEvent::QueuedMessageRemoved {
                    removed_message_id: starter_id,
                    restore_to_compose: false,
                    compose: None,
                },
                EventMeta::NONE,
            ));
        }
        let appended = self
            .append_thread_events_with_question(
                thread_id,
                events,
                super::thread_emit_depth(thread_id),
                current_trigger_id(),
                None,
                Some(ThreadAppendEffect::HookReturned {
                    events: returned,
                    parked: Some(ParkedHookDisposition::Fail(card_id)),
                }),
            )
            .await?;
        Ok(appended.and_then(|results| results.into_iter().next()))
    }

    async fn emit_hook_start(
        &self,
        returned: Vec<SystemEvent>,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        emitting_trigger_id: Option<String>,
        parked: Option<ParkedHookDisposition>,
    ) -> Result<Option<EmitResult>, BoxError> {
        let effect = (!returned.is_empty() || parked.is_some()).then_some(
            ThreadAppendEffect::HookReturned {
                events: returned,
                parked,
            },
        );
        let appended = self
            .append_thread_events_with_question(
                thread_id,
                vec![(event, meta)],
                super::thread_emit_depth(thread_id),
                emitting_trigger_id,
                None,
                effect,
            )
            .await?;
        Ok(appended.and_then(|results| results.into_iter().next()))
    }

    async fn thread_has_started(&self, thread_id: Uuid) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM events WHERE thread_id = $1 \
             AND event_type IN ('MessageReceived', 'TriggerStarted'))",
        )
        .bind(thread_id)
        .fetch_one(&self.pool)
        .await
    }

    async fn record(
        &self,
        refused: Refused,
        event_type: &str,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> HookRefusal {
        self.record_for(refused, event_type, Some(thread_id), actor)
            .await
    }

    async fn record_for(
        &self,
        refused: Refused,
        event_type: &str,
        thread_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) -> HookRefusal {
        let Refused { slug, refusal } = refused;
        if let Some(slug) = &slug {
            let event = SystemEvent::EventHookRefused {
                slug: slug.clone(),
                event_type: event_type.to_string(),
                thread_id,
                cause: refusal.cause,
                reason: refusal.reason.clone(),
                detail: refusal.detail,
                actor,
            };
            if let Err(e) = self.emit(BusEvent::System(event)).await {
                crate::log_legacy!("[EventHooks] EventHookRefused for '{slug}' not recorded: {e}");
            }
        } else {
            crate::log_legacy!(
                "[EventHooks] {event_type} on {:?} refused: {}",
                thread_id,
                refusal.reason
            );
        }
        HookRefusal {
            slug,
            cause: refusal.cause,
            reason: refusal.reason,
            input: None,
            reenter_prompt: refusal.reenter_prompt,
            action: refusal.action,
        }
    }
}

struct Refused {
    slug: Option<String>,
    refusal: Refusal,
}

struct ObservingBatch {
    hooks: Vec<ArmedHook>,
    pending: PendingEvent,
    arguments: HookArgs,
    thread_id: Option<Uuid>,
    built_in_refused: Option<bool>,
    chain_depth: u32,
    emit_depth: u32,
    emitting_trigger_id: Option<String>,
}

#[derive(Clone)]
struct ObservedRequest {
    event_type: String,
    thread_id: Option<Uuid>,
    request_event_id: Option<Uuid>,
    subject: Option<Box<ObservedSubject>>,
    built_in_refused: Option<bool>,
    emit_depth: u32,
    emitting_trigger_id: Option<String>,
}

#[derive(Debug)]
struct Observation {
    outcome: ObservationOutcome,
    returned_event_count: u32,
    argument: Option<String>,
    reason: Option<String>,
    trace: Option<HookTrace>,
}

impl Observation {
    fn without_answer(outcome: ObservationOutcome, reason: String) -> Self {
        Self {
            outcome,
            returned_event_count: 0,
            argument: None,
            reason: Some(reason),
            trace: None,
        }
    }
}

fn mark_built_in_refused(pending: &mut PendingEvent, refused: bool) {
    if let Value::Object(payload) = &mut pending.payload {
        payload.insert("built_in_refused".to_string(), Value::Bool(refused));
    }
}

fn written_event_id(written: &Result<Option<EmitResult>, BoxError>) -> Option<Uuid> {
    match written {
        Ok(Some(result)) => Some(result.event_id),
        Ok(None) | Err(_) => None,
    }
}

fn bound_observed_reason(reason: &str) -> String {
    let mut chars = reason.chars();
    let prefix: String = chars.by_ref().take(MAX_OBSERVED_REASON_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn observation_from_verdict(
    slug: &str,
    timed: Result<HookVerdict, tokio::time::error::Elapsed>,
) -> Option<Observation> {
    match timed {
        Err(_) => Some(Observation::without_answer(
            ObservationOutcome::TimedOut,
            format!("The hook '{slug}' ran past the {TIMEOUT_CEILING_SECS}s observing timeout."),
        )),
        Ok(HookVerdict::Skipped) => None,
        Ok(HookVerdict::Allowed { events, trace, .. }) => {
            for returned in &events {
                if let Err(e) = validate_general_domain_event(&returned.event_type) {
                    return Some(Observation::without_answer(
                        ObservationOutcome::InvalidAnswer,
                        format!(
                            "The hook '{slug}' gave no answer: a hook returns domain events only: {e}"
                        ),
                    ));
                }
            }
            Some(Observation {
                outcome: ObservationOutcome::Allowed,
                returned_event_count: u32::try_from(events.len()).unwrap_or(u32::MAX),
                argument: None,
                reason: None,
                trace,
            })
        }
        Ok(HookVerdict::NeedsInput {
            argument, label, ..
        }) => Some(Observation {
            outcome: ObservationOutcome::NeedsInput,
            returned_event_count: 0,
            argument: Some(argument),
            reason: Some(label),
            trace: None,
        }),
        Ok(HookVerdict::Refused(refusal)) => {
            let outcome = match refusal.cause {
                RefusalCause::Refused => ObservationOutcome::Refused,
                RefusalCause::MissingInput => ObservationOutcome::NeedsInput,
                RefusalCause::TimedOut => ObservationOutcome::TimedOut,
                RefusalCause::Crashed => ObservationOutcome::Crashed,
                RefusalCause::InvalidAnswer => ObservationOutcome::InvalidAnswer,
                RefusalCause::Changed => ObservationOutcome::Changed,
                RefusalCause::Unavailable => ObservationOutcome::Unavailable,
            };
            Some(Observation {
                trace: refusal.trace,
                ..Observation::without_answer(outcome, refusal.reason)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::event_hooks::{HookArmMode, ObservationOutcome};
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[test]
    fn observing_hook_rejects_factory_main_check_facts() {
        let verdict = HookVerdict::allowed(vec![crate::core::event_hooks::ReturnedEvent {
            event_type: "FactoryMainCheckPassed".into(),
            payload: Default::default(),
        }]);
        let observation = observation_from_verdict("example", Ok(verdict)).unwrap();
        assert_eq!(observation.outcome, ObservationOutcome::InvalidAnswer);
        assert_eq!(observation.returned_event_count, 0);
    }

    #[tokio::test]
    async fn enforcing_lane_hook_rejects_factory_main_check_facts() {
        struct FactoryFactAsker;

        #[async_trait::async_trait]
        impl EventHookAsker for FactoryFactAsker {
            async fn ask(&self, _: HookAsk<'_>) -> HookVerdict {
                HookVerdict::allowed(vec![crate::core::event_hooks::ReturnedEvent {
                    event_type: "FactoryMainCheckPassed".into(),
                    payload: Default::default(),
                }])
            }
        }

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        bus.install_event_hook_asker(Arc::new(FactoryFactAsker))
            .await
            .unwrap();
        bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: "lane-check".into(),
            event_type: LANE_LANDING_REQUESTED_EVENT.into(),
            content_hash: "h1".into(),
            mode: HookArmMode::Enforcing,
            actor: None,
        }))
        .await
        .unwrap();

        let result = bus
            .ask_lane_landing_hooks(
                PendingEvent {
                    event_type: LANE_LANDING_REQUESTED_EVENT.into(),
                    payload: serde_json::json!({}),
                },
                None,
                None,
            )
            .await;
        pool.close().await;
        teardown_test_db(&db).await;

        let Err(refusal) = result else {
            panic!("The lane hook returned a Factory main check fact");
        };
        assert_eq!(refusal.cause, RefusalCause::InvalidAnswer);
        assert!(refusal.reason.contains("authenticated trigger"));
    }

    #[tokio::test]
    async fn event_hook_observed_does_not_invalidate_hook_gate_cache() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());

        let gen_before_arm = bus.hook_gate.armed.read().unwrap().generation;
        bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: "obs-cache".into(),
            event_type: "MessageReceived".into(),
            content_hash: "h1".into(),
            mode: HookArmMode::Observing,
            actor: None,
        }))
        .await
        .unwrap();
        let gen_after_arm = bus.hook_gate.armed.read().unwrap().generation;
        assert_eq!(gen_after_arm, gen_before_arm + 1);

        bus.emit(BusEvent::System(SystemEvent::EventHookObserved {
            slug: "obs-cache".into(),
            content_hash: "h1".into(),
            event_type: "MessageReceived".into(),
            thread_id: None,
            duration_ms: 3,
            returned_event_count: 0,
            outcome: ObservationOutcome::Allowed,
            argument: None,
            reason: None,
            request_event_id: None,
            subject: None,
            built_in_refused: None,
            trace: None,
        }))
        .await
        .unwrap();
        let gen_after_obs = bus.hook_gate.armed.read().unwrap().generation;
        assert_eq!(
            gen_after_obs, gen_after_arm,
            "EventHookObserved must not invalidate the armed-hook cache"
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }
}
