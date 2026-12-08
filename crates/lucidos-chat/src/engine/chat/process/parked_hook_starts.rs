use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::run::ChatTurnRunExt;
use crate::core::event_hooks::{
    hook_card_creation_key, hook_creation_key, hook_reply_key, HookArgs, HookInputCard,
    RefusalCause,
};
use crate::engine::chat::PreEmittedOrigin;
use crate::engine::event_bus::{ParkHookStart, SystemEvent};
use crate::engine::thread_events::{AnswerKind, EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::thread_queue::ThreadQueueRequest;
use crate::engine::LucidosEngine;
use crate::scheduler::user_tasks::{in_trigger_run, EVENT_TRIGGER_DEPTH, ORIGIN_THREAD_ID};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Serialize, Deserialize)]
pub(super) struct ParkedStart {
    starter: Value,
    request: ThreadQueueRequest,
    trigger: Option<super::TriggerContext>,
    voice_session_id: Option<Uuid>,
    trigger_digest: Option<String>,
}

impl ParkedStart {
    pub(super) fn new(
        starter: Value,
        request: ThreadQueueRequest,
        trigger: Option<super::TriggerContext>,
        voice_session_id: Option<Uuid>,
        trigger_digest: Option<String>,
    ) -> Self {
        Self {
            starter,
            request,
            trigger,
            voice_session_id,
            trigger_digest,
        }
    }

    fn hook_args(&mut self) -> &mut HookArgs {
        match &mut self.request {
            ThreadQueueRequest::AgentChat { hook_args, .. } => hook_args,
            _ => unreachable!("parked hook starts store a chat request"),
        }
    }

    pub(super) async fn park(
        self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        starter: ThreadEvent,
        meta: EventMeta,
        previous_card: Option<Uuid>,
        input: Box<HookInputCard>,
    ) -> Result<bool, BoxError> {
        let title = match &self.request {
            ThreadQueueRequest::AgentChat { title, .. } => title.clone(),
            _ => None,
        };
        engine
            .event_bus
            .park_hook_start(
                thread_id,
                ParkHookStart {
                    card_id: Uuid::new_v4(),
                    starter_id: meta
                        .event_id
                        .ok_or("A parked hook start needs a stable starter ID.")?,
                    previous_card,
                    starter,
                    meta,
                    state: serde_json::to_value(self)?,
                    title,
                },
                input,
            )
            .await
    }
}

pub(crate) fn spawn_answer(engine: Arc<LucidosEngine>, thread_id: Uuid) {
    tokio::spawn(async move {
        if let Err(error) = resume(&engine, thread_id).await {
            log_legacy!("[EventHooks] Could not resume start on {thread_id}: {error}");
        }
    });
}

pub async fn resume_answered_hook_starts_on_startup(engine: &Arc<LucidosEngine>) {
    let rows: Result<Vec<Uuid>, _> = sqlx::query_scalar(
        "SELECT p.thread_id FROM parked_hook_starts p
         WHERE EXISTS (SELECT FROM events a WHERE a.thread_id = p.thread_id
           AND a.event_type = 'UserQuestionAnswered' AND a.payload->>'tool_use_id' = p.card_id::text)",
    )
    .fetch_all(engine.pool())
    .await;
    match rows {
        Ok(threads) => {
            for thread_id in threads {
                spawn_answer(engine.clone(), thread_id);
            }
        }
        Err(error) => log_legacy!("[EventHooks] Could not recover answered starts: {error}"),
    }
}

#[derive(sqlx::FromRow)]
struct AnsweredHookStartRow {
    card_id: Uuid,
    starter_id: Uuid,
    starter_recorded: bool,
    state: Value,
    input: Value,
    answer: Value,
    actor: Option<Value>,
}

async fn resume(engine: &Arc<LucidosEngine>, thread_id: Uuid) -> Result<(), BoxError> {
    static RESUME_GATE: std::sync::LazyLock<crate::engine::turn_start_gate::TurnStartGate> =
        std::sync::LazyLock::new(Default::default);
    let _claim = RESUME_GATE.hold(thread_id).await;
    let row = sqlx::query_as(
        "SELECT p.card_id, p.starter_id, p.starter_recorded, p.start AS state,
                q.payload->'hook_input' AS input, a.payload->'answer' AS answer,
                a.payload->'actor' AS actor
         FROM parked_hook_starts p
         JOIN events q ON q.id = p.card_id
         JOIN events a ON a.thread_id = p.thread_id AND a.event_type = 'UserQuestionAnswered'
             AND a.payload->>'tool_use_id' = p.card_id::text
         WHERE p.thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(engine.pool())
    .await?;
    let Some(AnsweredHookStartRow {
        card_id,
        starter_id,
        starter_recorded,
        state,
        input,
        answer,
        actor,
    }) = row
    else {
        return Ok(());
    };
    let mut start: ParkedStart = serde_json::from_value(state)?;
    let input: HookInputCard = serde_json::from_value(input)?;
    let answer: AnswerKind = serde_json::from_value(answer)?;
    let actor: Option<MessageOrigin> = actor.map(serde_json::from_value).transpose()?;
    let event: ThreadEvent = serde_json::from_value(start.starter.clone())?;
    let originating_thread = match &event {
        ThreadEvent::TriggerStarted {
            invocation:
                Some(crate::engine::thread_events::TriggerInvocation::Event { thread_id, .. }),
            ..
        } => *thread_id,
        _ => None,
    };
    let meta = EventMeta {
        event_id: Some(starter_id),
        ..EventMeta::from_payload(&start.starter)
    };
    let channel = meta.channel;
    let depth = start.request.depth();
    let trigger_id = start
        .trigger
        .as_ref()
        .map(|trigger| trigger.trigger_id.clone());
    let trigger_name = start
        .trigger
        .as_ref()
        .map(|trigger| trigger.trigger_name.clone());
    let config = trigger_id.as_ref().and_then(|trigger_id| {
        engine
            .trigger_configs
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(trigger_id)
            .cloned()
    });
    let definition_changed = trigger_id.is_some()
        && !config.as_ref().is_some_and(|config| {
            start.trigger_digest.as_deref() == Some(config.definition_digest().as_str())
        });
    let work = EVENT_TRIGGER_DEPTH.scope(depth, async {
        let canceled = matches!(answer, AnswerKind::Canceled | AnswerKind::Superseded);
        if canceled || definition_changed {
            let (cause, reason) = if canceled {
                (
                    RefusalCause::MissingInput,
                    format!(
                        "The owner canceled the event hook's request for {}.",
                        input.label
                    ),
                )
            } else {
                (
                    RefusalCause::Changed,
                    "The trigger definition changed while its hook waited.".into(),
                )
            };
            if starter_recorded {
                finish_failed_dispatch(
                    engine,
                    thread_id,
                    card_id,
                    starter_id,
                    meta.channel,
                    &reason,
                )
                .await?;
            } else {
                let refusal = SystemEvent::EventHookRefused {
                    slug: input.hook,
                    event_type: event.event_type().into(),
                    thread_id: Some(thread_id),
                    cause,
                    reason: reason.clone(),
                    detail: None,
                    actor,
                };
                engine
                    .event_bus
                    .fail_parked_hook_start(
                        thread_id,
                        card_id,
                        starter_id,
                        meta.channel,
                        reason,
                        Some(refusal),
                    )
                    .await?;
            }
            return Ok::<_, BoxError>(None);
        }
        if starter_recorded {
            return Ok(Some((start, starter_id)));
        }
        apply_answer(start.hook_args(), &input, answer)?;
        match engine
            .event_bus
            .ask_start_hooks(thread_id, &event, &meta, start.hook_args(), true)
            .await
        {
            Ok(asked) => {
                let emitted = engine
                    .event_bus
                    .emit_parked_hook_start(asked, thread_id, event, meta, card_id)
                    .await?;
                Ok(emitted.map(|result| (start, result.event_id)))
            }
            Err(refusal) if refusal.input.is_some() => {
                start
                    .park(
                        engine,
                        thread_id,
                        event,
                        meta,
                        Some(card_id),
                        refusal.input.unwrap(),
                    )
                    .await?;
                Ok(None)
            }
            Err(refusal) => {
                engine
                    .event_bus
                    .fail_parked_hook_start(
                        thread_id,
                        card_id,
                        starter_id,
                        meta.channel,
                        refusal.to_string(),
                        None,
                    )
                    .await?;
                Ok(None)
            }
        }
    });
    // Restore the fire's provenance and definition-scoped grants before running its hook or turn.
    let settle = async {
        let next: Option<(ParkedStart, Uuid)> = work.await?;
        let Some((start, anchor)) = next else {
            if let Some(trigger_id) = trigger_id.as_deref() {
                let failed: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM events WHERE thread_id=$1 AND event_type='ResponseFailed'
                       AND (id=$2 OR payload->>'request_event_id'=$2::uuid::text))",
                )
                .bind(thread_id)
                .bind(starter_id)
                .fetch_one(engine.pool())
                .await?;
                if failed {
                    engine
                        .record_trigger_executed(
                            trigger_id,
                            crate::triggers::TriggerRunStatus::Failed,
                        )
                        .await;
                }
            }
            return Ok(());
        };
        let result = run_start(engine, start, anchor, card_id).await;
        let awaiting_dispatch: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM parked_hook_starts WHERE thread_id=$1 AND card_id=$2)",
        )
        .bind(thread_id)
        .bind(card_id)
        .fetch_one(engine.pool())
        .await?;
        if awaiting_dispatch {
            let reason = match &result {
                Ok(_) => "The answered hook start could not enter the turn.".to_owned(),
                Err(error) => format!("The answered hook start could not enter the turn: {error}"),
            };
            finish_failed_dispatch(engine, thread_id, card_id, starter_id, channel, &reason)
                .await?;
        }
        if let Some((id, name)) = trigger_id.as_deref().zip(trigger_name.as_deref()) {
            if let Ok(response) = &result {
                if !awaiting_dispatch {
                    let summary = response.chars().take(200).collect::<String>();
                    engine
                        .record_trigger_completed(id, name, &summary, Some(thread_id))
                        .await?;
                }
            }
            engine
                .record_trigger_executed(
                    id,
                    crate::triggers::TriggerRunStatus::from_success(
                        result.is_ok() && !awaiting_dispatch,
                    ),
                )
                .await;
        }
        result.map(|_| ())
    };
    let settle = EVENT_TRIGGER_DEPTH.scope(depth, settle);
    let settle = async {
        if let Some(config) = config.filter(|_| !definition_changed) {
            in_trigger_run(&config, Default::default(), settle).await
        } else {
            settle.await
        }
    };
    match originating_thread {
        Some(thread_id) => ORIGIN_THREAD_ID.scope(thread_id, settle).await,
        None => settle.await,
    }
}

async fn finish_failed_dispatch(
    engine: &LucidosEngine,
    thread_id: Uuid,
    card_id: Uuid,
    starter_id: Uuid,
    channel: Option<crate::engine::thread_events::EventChannel>,
    reason: &str,
) -> Result<(), BoxError> {
    let event = ThreadEvent::ResponseFailed {
        error: reason.to_string(),
        spend_cap: None,
        agent_exit: None,
        provider_error: None,
    };
    let meta = EventMeta {
        request_event_id: Some(starter_id),
        channel,
        ..EventMeta::NONE
    };
    engine
        .event_bus
        .emit_with_meta_and_mutation(thread_id, event, meta, move |tx| {
            Box::pin(async move {
                sqlx::query("DELETE FROM parked_hook_starts WHERE thread_id=$1 AND card_id=$2")
                    .bind(thread_id)
                    .bind(card_id)
                    .execute(tx)
                    .await?;
                Ok(())
            })
        })
        .await?;
    Ok(())
}

fn apply_answer(
    args: &mut HookArgs,
    input: &HookInputCard,
    answer: AnswerKind,
) -> Result<(), BoxError> {
    let creation = hook_card_creation_key(&input.hook, &input.argument);
    let reply = hook_reply_key(&input.hook, &input.argument);
    args.remove(&hook_creation_key(&input.hook, &input.argument));
    args.remove(&creation);
    args.remove(&reply);
    args.remove(&input.argument);
    match answer {
        AnswerKind::Selected { option_id }
            if option_id == crate::core::event_hooks::HOOK_CREATE_OPTION
                && input.create_label.is_some() =>
        {
            args.insert(creation, String::new());
        }
        AnswerKind::Selected { option_id } => {
            let choice = input
                .choice_for_option(&option_id)
                .ok_or("Unknown hook choice.")?;
            let key = if choice.create {
                creation
            } else {
                input.argument.clone()
            };
            args.insert(key, choice.value.clone());
        }
        AnswerKind::HookInput {
            value,
            create: true,
        } => {
            args.insert(creation, value.unwrap_or_default());
        }
        AnswerKind::HookInput {
            value: Some(value),
            create: false,
        } => {
            args.insert(input.argument.clone(), value);
        }
        AnswerKind::FreeText { text, .. } => {
            args.insert(reply, text);
        }
        _ => return Err("Invalid hook input answer.".into()),
    }
    Ok(())
}

async fn run_start(
    engine: &Arc<LucidosEngine>,
    start: ParkedStart,
    anchor: Uuid,
    card_id: Uuid,
) -> Result<String, BoxError> {
    let ParkedStart {
        request,
        trigger,
        voice_session_id,
        ..
    } = start;
    let ThreadQueueRequest::AgentChat {
        message,
        thread_id,
        image_hashes,
        device_id,
        app_context,
        file_context,
        url_context,
        conflict_change_id,
        model,
        reasoning_effort,
        provider,
        use_coding_agent,
        repo_id,
        cc_model,
        coding_agent,
        title,
        mode,
        origin,
        parent_thread_id,
        spawning_event_id,
        wake_mode,
        app_id,
        ..
    } = request
    else {
        return Err("Invalid parked thread request.".into());
    };
    let images = engine.resolve_message_image_hashes(&image_hashes)?;
    if let Some(app_id) = app_id {
        if let Ok(mut pending) = engine.pending_app_spawn.lock() {
            pending.insert(thread_id, app_id);
        }
    }
    if let Some(parent) = parent_thread_id {
        engine
            .mcp_manager()
            .inherit_enabled(parent, thread_id)
            .await;
    }
    if let Some(trigger) = &trigger {
        engine
            .copy_trigger_ceiling(thread_id, &trigger.trigger_id)
            .await;
    }
    let auto_apply_actor = origin
        .clone()
        .filter(|actor| matches!(actor, MessageOrigin::Device { .. }));
    let result = engine
        .process_message_with_steps_internal(
            &message,
            model.as_deref(),
            trigger,
            app_context,
            file_context,
            reasoning_effort.as_deref(),
            provider.as_deref(),
            images.as_deref(),
            device_id.as_deref(),
            use_coding_agent,
            None,
            Some(thread_id),
            conflict_change_id,
            repo_id.as_deref(),
            url_context.map(|context| *context),
            parent_thread_id,
            spawning_event_id,
            wake_mode,
            mode,
            cc_model.as_deref(),
            coding_agent,
            Some(PreEmittedOrigin::Message(anchor)),
            title.as_deref(),
            origin,
            voice_session_id,
            crate::engine::FollowUpUrgency::Normal,
            None,
            None,
            vec![],
            None,
            Some(card_id),
        )
        .await;
    let result = result?;
    if result.proposed_change {
        if result.auto_apply {
            if let Some(port) = engine.agent_loop_port() {
                port.auto_apply_proposed_change(engine, result.request_id, auto_apply_actor)
                    .await;
            }
        }
        engine.broadcast_changes_updated().await;
    }
    engine
        .agent_host()
        .process_orphan_chain(engine, thread_id, result.orphaned_injections)
        .await;
    Ok(result.response)
}

#[cfg(test)]
#[path = "parked_hook_starts_tests.rs"]
mod tests;
