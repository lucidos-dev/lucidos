use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use serde_json::Value;
use uuid::Uuid;

use super::parked_hook_start::{ParkHookStart, ParkedHookDisposition};
use super::{BusEvent, EmitResult, EventBus, SystemEvent, ThreadAppendEffect};
use crate::core::event_hooks::{
    armed_hooks, ArmedHook, EventHookAsker, HookArgs, HookAsk, HookChoice, HookInputCard,
    HookVerdict, PendingEvent, Refusal, RefusalCause, ASKED_EVENT_TYPES, FIRST_MESSAGE_EVENT_TYPE,
    FIRST_MESSAGE_KEY,
};
use crate::core::event_subscription::validate_emittable_event_type;
use crate::engine::thread_events::{EventChannel, EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::trigger_context::current_trigger_id;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
pub(super) struct HookGate {
    armed: RwLock<ArmedCache>,
    asker: OnceLock<Arc<dyn EventHookAsker>>,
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct HookRefusal {
    pub slug: Option<String>,
    pub cause: RefusalCause,
    pub reason: String,
    pub input: Option<Box<HookInputCard>>,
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
        Ok(armed.iter().any(|hook| hook.event_type == event_type))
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
            .find(|hook| hook.slug == slug)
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
        let armed = match self.hook_gate.armed(&self.pool).await {
            Ok(armed) => armed,
            Err(e) => {
                crate::log_legacy!(
                    "[ChangeHookShadow] {} {thread_id}: could not read armed hooks: {e}",
                    pending.event_type
                );
                return;
            }
        };
        for hook in armed
            .iter()
            .filter(|hook| hook.event_type == pending.event_type)
        {
            let Some(asker) = self.hook_gate.asker.get() else {
                crate::log_legacy!(
                    "[ChangeHookShadow] {} {thread_id}: runner unavailable",
                    pending.event_type
                );
                return;
            };
            let outcome = tokio::time::timeout(
                Duration::from_secs(crate::core::event_hooks::TIMEOUT_CEILING_SECS),
                asker.ask(HookAsk {
                    hook,
                    pending,
                    arguments: &HookArgs::new(),
                    chain_depth: 1,
                    can_answer: false,
                }),
            )
            .await;
            let hook_refused = match outcome {
                Ok(HookVerdict::Allowed { events, .. }) if events.is_empty() => Some(false),
                Ok(HookVerdict::Refused(refusal)) if refusal.cause == RefusalCause::Refused => {
                    Some(true)
                }
                Ok(HookVerdict::Skipped) => continue,
                _ => None,
            };
            crate::log_legacy!(
                "[ChangeHookShadow] {} {thread_id} {} {} built_in_refused={built_in_refused} hook_refused={hook_refused:?} matched={}",
                pending.event_type,
                hook.slug,
                hook.content_hash,
                hook_refused == Some(built_in_refused),
            );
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
            .judge_hooks(thread_id, event, meta, arguments, can_park)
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
    ) -> Result<Asked, HookRefusal> {
        let event_type = event.event_type();
        let is_start = matches!(event_type, FIRST_MESSAGE_EVENT_TYPE | "TriggerStarted");
        let can_park = can_park && is_start;
        let mut asked = Asked {
            event_type,
            thread_id,
            returned: Vec::new(),
            knowhow: Vec::new(),
        };
        let actor = actor_of(event, meta);
        if !ASKED_EVENT_TYPES.contains(&event_type)
            || matches!(actor, Some(MessageOrigin::EventHook { .. }))
        {
            return Ok(asked);
        }
        let refuse = |slug: Option<&str>, cause, reason: String| Refused {
            slug: slug.map(str::to_string),
            refusal: Refusal {
                cause,
                reason,
                detail: None,
            },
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
        let hooks: Vec<&ArmedHook> = armed
            .iter()
            .filter(|hook| hook.event_type == event_type)
            .collect();
        let Some(first) = hooks.first() else {
            return Ok(asked);
        };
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
                    let refused = refuse(
                        Some(&first.slug),
                        RefusalCause::Unavailable,
                        format!(
                            "whether this is the thread's first message could not be read: {e}"
                        ),
                    );
                    return Err(self.record(refused, event_type, thread_id, actor).await);
                }
            }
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
                    "Start this thread from the receiving workspace to run its event hooks.".into(),
                );
                return Err(self.record(refused, event_type, thread_id, actor).await);
            }
        }
        let Some(asker) = self.hook_gate.asker.get() else {
            let refused = refuse(
                Some(&first.slug),
                RefusalCause::Unavailable,
                "no event hook runner is installed".to_string(),
            );
            return Err(self.record(refused, event_type, thread_id, actor).await);
        };
        let chain_depth = super::thread_emit_depth(thread_id);
        for hook in hooks {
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
                HookVerdict::Allowed { events, knowhow } => {
                    if let Some(id) = knowhow.filter(|id| is_start && !asked.knowhow.contains(id)) {
                        if asked.knowhow.len() == 8 {
                            let refused = refuse(
                                Some(&hook.slug),
                                RefusalCause::InvalidAnswer,
                                "A start can load knowhow from up to eight distinct hook references.".into(),
                            );
                            return Err(self.record(refused, event_type, thread_id, actor).await);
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
                if let Err(e) = validate_emittable_event_type(&returned.event_type) {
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
        Ok(asked)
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
        asked: Asked,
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
        self.emit_hook_start(
            asked.returned,
            thread_id,
            event,
            EventMeta {
                start_hook_knowhow: asked.knowhow,
                ..meta
            },
            emitting_trigger_id,
            None,
        )
        .await
    }

    pub async fn emit_parked_hook_start(
        &self,
        asked: Asked,
        thread_id: Uuid,
        event: ThreadEvent,
        meta: EventMeta,
        card_id: Uuid,
    ) -> Result<Option<EmitResult>, BoxError> {
        if asked.event_type != event.event_type() || asked.thread_id != thread_id {
            return Err("Hook approval does not match the parked start.".into());
        }
        self.emit_hook_start(
            asked.returned,
            thread_id,
            event,
            EventMeta {
                start_hook_knowhow: asked.knowhow,
                ..meta
            },
            current_trigger_id(),
            Some(ParkedHookDisposition::RecordStarter(card_id)),
        )
        .await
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
        let Refused { slug, refusal } = refused;
        if let Some(slug) = &slug {
            let event = SystemEvent::EventHookRefused {
                slug: slug.clone(),
                event_type: event_type.to_string(),
                thread_id: Some(thread_id),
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
                "[EventHooks] {event_type} on {thread_id} refused: {}",
                refusal.reason
            );
        }
        HookRefusal {
            slug,
            cause: refusal.cause,
            reason: refusal.reason,
            input: None,
        }
    }
}

struct Refused {
    slug: Option<String>,
    refusal: Refusal,
}

#[cfg(test)]
#[path = "hook_gate_tests.rs"]
mod tests;
