use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

use crate::engine::cc_question_wait::QuestionWaitRegistry;
use crate::engine::continuation_reason::ANSWERED_AFTER_IDLE_REASON;
use crate::engine::event_bus::{BusEvent, EmitResult, EventBus};
use crate::engine::permission::prepare::PreparedQuestion;
use crate::engine::permission::Resolution;
use crate::engine::question_park_sql::{engine_raised_card_sql, CARD_EVENT_TYPES_SQL};
use crate::engine::question_parsing::synth_question_id;
use crate::engine::resume_anchor::ChatResumeAnchor;
use crate::engine::thread_events::{
    sanitize_tool_summary, AnswerKind, EventChannel, EventMeta, MessageOrigin, QuestionBatch,
    QuestionOption, ThreadEvent, ToolResultOutcome,
};
use crate::engine::trigger_writes::TriggerGrantDecision;
use crate::engine::{AgentSession, LucidosEngine, QuietPick};
use crate::service::EventWaitServiceImpl;

pub use crate::engine::ports::event_wait::{
    answer_kind_note, answer_pending_question, answer_pending_question_picked_by,
    answer_pending_question_placed, answer_pending_question_with_event_id,
    answer_releases_held_messages, answered_question_recap, build_hook_answers, card_message,
    lookup_active_question_tool_use_id, lookup_option_label, lookup_pending_question_tool_use_id,
    lookup_question_channel, parse_answer_images, resolve_pending_question_as_canceled,
    resolve_pending_question_as_superseded, try_lookup_pending_question_tool_use_id,
    unwrap_tool_use_id_row, with_answer_images, AnswerImages, AnswerResult, CardMessage,
    QuestionAsker, QuestionWalkError, QuestionWalkOutcome, ACTIVE_QUESTION_SQL,
    PENDING_QUESTION_SQL, SUPERSEDABLE_QUESTION_SQL, TYPED_REPLY_NOTE,
};

pub(crate) async fn resolve_pending_question_as_canceled_svc(
    service: &Arc<EventWaitServiceImpl>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) -> bool {
    resolve_pending_question_as(
        service,
        thread_id,
        &PENDING_QUESTION_SQL,
        AnswerKind::Canceled,
        actor,
        "canceled",
    )
    .await
}

pub(crate) async fn resolve_pending_question_as_superseded_svc(
    service: &Arc<EventWaitServiceImpl>,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) -> bool {
    resolve_pending_question_as(
        service,
        thread_id,
        &SUPERSEDABLE_QUESTION_SQL,
        AnswerKind::Superseded,
        actor,
        "superseded",
    )
    .await
}

/// Close any question that raced the router before the driver receives the follow-up.
pub(crate) async fn emit_superseding_follow_up_svc(
    service: &Arc<EventWaitServiceImpl>,
    thread_id: Uuid,
    event: ThreadEvent,
    meta: EventMeta,
) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
    let engine = service.engine();
    let Some(retirement) = engine
        .event_bus
        .emit_retiring_agent_questions(thread_id, event, meta)
        .await?
    else {
        return Ok(None);
    };
    if !retirement.tool_use_ids.is_empty() {
        arm_question_resume_if_live(&engine.agent_sessions, thread_id, &retirement.answer, None)
            .await;
        for id in retirement.tool_use_ids {
            notify_and_release_waiter(
                &service.state.question_wait_registry,
                thread_id,
                &id,
                &retirement.answer,
            )
            .await;
        }
        engine
            .agent_host()
            .spawn_held_message_release(&engine, thread_id);
    }
    Ok(Some(retirement.boundary))
}

async fn resolve_pending_question_as(
    service: &Arc<EventWaitServiceImpl>,
    thread_id: Uuid,
    lookup_sql: &str,
    kind: AnswerKind,
    actor: Option<MessageOrigin>,
    label: &str,
) -> bool {
    // INVARIANT: Retire the queued agent cards first, so the open card's close cannot
    // let the card queue post one.
    let mut resolved = false;
    for tool_use_id in waiting_queued_agent_cards(service.pool(), thread_id).await {
        resolved |= resolve_card_as(service, thread_id, tool_use_id, &kind, &actor, label).await;
    }
    let result = sqlx::query_as::<_, (String,)>(lookup_sql)
        .bind(thread_id)
        .fetch_optional(service.pool())
        .await;
    if let Some(tool_use_id) = unwrap_tool_use_id_row(result, thread_id) {
        resolved |= resolve_card_as(service, thread_id, tool_use_id, &kind, &actor, label).await;
    }
    resolved
}

async fn resolve_card_as(
    service: &Arc<EventWaitServiceImpl>,
    thread_id: Uuid,
    tool_use_id: String,
    kind: &AnswerKind,
    actor: &Option<MessageOrigin>,
    label: &str,
) -> bool {
    match answer_pending_question_placed_svc(
        service,
        thread_id,
        tool_use_id,
        kind.clone(),
        actor.clone(),
        None,
        None,
        crate::engine::permission::PickedBy::Tap,
    )
    .await
    {
        AnswerResult::Resumed => true,
        AnswerResult::Conflict(msg) => {
            log_legacy!("[CCQuestion] resolve_pending_question_as_{label}({thread_id}): {msg}");
            false
        }
    }
}

async fn waiting_queued_agent_cards(pool: &sqlx::PgPool, thread_id: Uuid) -> Vec<String> {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT q.payload->>'tool_use_id' FROM events q \
             WHERE q.aggregate_id = $1 AND {queued} AND NOT {engine_raised} \
             ORDER BY q.sequence",
            queued = crate::engine::question_park_sql::waiting_queued_card_sql("q"),
            engine_raised = engine_raised_card_sql("q"),
        )
    });
    sqlx::query_scalar::<_, String>(&SQL)
        .bind(thread_id.to_string())
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| {
            log_legacy!("[CCQuestion] Queued cards on {thread_id} unreadable: {e}");
            Vec::new()
        })
}

async fn find_pending_question(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<Option<bool>, sqlx::Error> {
    let row: Option<(bool,)> = sqlx::query_as(&format!(
        "SELECT EXISTS(\
             SELECT 1 FROM events a \
             WHERE a.thread_id = q.thread_id \
               AND a.event_type = 'UserQuestionAnswered' AND a.payload->>'tool_use_id' = $2 \
         ) \
         FROM events q \
         WHERE q.thread_id = $1 AND q.event_type IN ({CARD_EVENT_TYPES_SQL}) \
           AND q.payload->>'tool_use_id' = $2 \
         ORDER BY q.sequence DESC LIMIT 1",
    ))
    .bind(thread_id)
    .bind(tool_use_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(already_answered,)| already_answered))
}

/// INVARIANT: Shows a card's message as the agent's text. Emit it just before the card:
/// a `TextStreamed` after a card overtakes it and disables its buttons.
pub(crate) async fn emit_card_message(
    bus: &EventBus,
    thread_id: Uuid,
    message: &CardMessage<'_>,
) -> Result<(), QuestionWalkError> {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::TextStreamed {
            text: message.text.to_string(),
        },
        meta: message.meta.clone(),
    })
    .await
    .map(|_| ())
}

pub(crate) fn check_option_widgets(
    app_manager: &crate::core::AppManager,
    parsed: &[crate::engine::question_parsing::ParsedQuestion],
    thread_id: Uuid,
) -> Result<(), QuestionWalkError> {
    use crate::engine::widgets::{check_widget_embed, WidgetCheckFailed};
    for (idx, q) in parsed.iter().enumerate() {
        for option in &q.options {
            let refuse = |reason: String| -> QuestionWalkError {
                format!(
                    "Option '{}' in question {idx} cannot be asked: {reason}. Fix the \
                     embed, written ![label](app:<id>?params={{...}}), and re-ask.",
                    option.label
                )
                .into()
            };
            if let Some(problem) = crate::engine::question_parsing::option_embed_problem(option) {
                return Err(refuse(problem));
            }
            let Some(widget) = &option.widget else {
                continue;
            };
            match check_widget_embed(
                app_manager,
                &widget.app_id,
                widget.params.as_ref(),
                thread_id,
            ) {
                Ok(()) => {}
                Err(WidgetCheckFailed::Refused(reason)) => return Err(refuse(reason)),
                Err(e @ WidgetCheckFailed::ReadFailed(_)) => {
                    return Err(format!("Checking option '{}': {e}", option.label).into())
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn check_message_embeds(
    message: Option<&str>,
    parsed: &[crate::engine::question_parsing::ParsedQuestion],
) -> Result<(), QuestionWalkError> {
    let Some(message) = message else {
        return Ok(());
    };
    for found in crate::engine::widget_embed::scan(message) {
        let Some(label) = found.embed.ok().and_then(|embed| embed.label) else {
            continue;
        };
        let named = parsed
            .iter()
            .flat_map(|q| &q.options)
            .find(|option| option.label.trim().eq_ignore_ascii_case(&label));
        if let Some(option) = named {
            return Err(format!(
                "Option '{}' has its widget drawn in the card's message. Move that \
                 ![label](app:<id>?params={{...}}) embed into that option's description, \
                 drop it from the message, and re-ask.",
                option.label
            )
            .into());
        }
    }
    Ok(())
}

pub(crate) fn check_quiet_options(
    parsed: &[crate::engine::question_parsing::ParsedQuestion],
) -> Result<(), QuestionWalkError> {
    for (idx, q) in parsed.iter().enumerate() {
        if let Some(option) = q
            .options
            .iter()
            .find(|o| !o.quiet && o.quiet_reply.is_some())
        {
            return Err(format!(
                "Question {idx} cannot be asked: option \"{}\" has a quiet reply but is not \
                 quiet. A quiet reply is the fixed answer shown when a quiet option is \
                 picked. Mark the option quiet, or drop its quiet reply.",
                option.label
            )
            .into());
        }
        if !q.options.is_empty() && q.options.iter().all(|o| o.quiet) {
            return Err(format!(
                "Question {idx} cannot be asked: every option is quiet, so every pick \
                 ends your turn with no more work. Mark quiet only a pick that needs \
                 nothing from you. An option that promises work (save, write, commit) \
                 is never quiet. Re-ask with at least one option that is not quiet."
            )
            .into());
        }
        if let Some(option) = q
            .options
            .iter()
            .find(|o| o.quiet && o.quiet_reply.is_none())
        {
            return Err(format!(
                "Question {idx} cannot be asked: quiet option \"{}\" has no quiet_reply. \
                 Every quiet option must include a non-empty quiet_reply (or a \
                 `[quiet: <reply>]` label prefix) so the thread shows a final answer when \
                 it is picked.",
                option.label
            )
            .into());
        }
    }
    Ok(())
}

impl EventWaitServiceImpl {
    /// INVARIANT: Walk a batch of questions sequentially (one card on screen at a
    /// time), emit `UserQuestionAsked` for each, and block until each is
    /// answered. Crash-recovery fast-path: any prior `UserQuestionAnswered`
    /// from a pre-restart session is returned without re-emitting the
    /// `Asked`. Cancel short-circuits — the remaining questions get
    /// `UserQuestionAnswered { Canceled }` rows persisted so the next
    /// re-entry (e.g. CC's hook re-firing after restart) sees the cancel
    /// for every trailing sub_id and doesn't re-ask.
    ///
    /// `asker.channel` is stamped onto every emitted `UserQuestionAsked` and on
    /// the trailing Canceled padding answers so `answer_pending_question` can
    /// branch on the originating channel. Coding-agent threads ride
    /// `EventChannel::CODING_AGENT` and emit the resume marker plus
    /// `ContinuationRequested`. Chat threads skip both because the chat tool
    /// returns the answer directly as a tool result.
    ///
    /// The walk shows `message` once, just before it first asks the first card.
    pub async fn walk_question_batch(
        &self,
        thread_id: Uuid,
        outer_tool_use_id: &str,
        questions: &serde_json::Value,
        message: Option<CardMessage<'_>>,
        asker: QuestionAsker,
    ) -> Result<QuestionWalkOutcome, QuestionWalkError> {
        let engine = self.engine();
        if crate::core::store::review::is_review_thread(self.pool(), thread_id).await? {
            return Err(
                "Review sub-threads are read-only and cannot ask the user questions. \
                 Produce your JSON verdict directly."
                    .into(),
            );
        }
        let QuestionAsker {
            cc_session_id,
            channel,
            permission_request,
            prepared_card,
        } = asker;
        let parser_input = serde_json::json!({ "questions": questions });
        let mut parsed =
            crate::engine::question_parsing::parse_ask_user_question_inputs(&parser_input)?;
        for question in &parsed {
            crate::engine::event_bus::validate_question_option_events(&question.options)?;
        }
        let total = parsed.len();
        if total > 1 {
            for option in parsed.iter_mut().flat_map(|q| q.options.iter_mut()) {
                option.quiet = false;
                option.quiet_reply = None;
            }
        }
        if total == 0 {
            return Ok(QuestionWalkOutcome {
                answer_kinds: vec![],
                quiet: false,
                quiet_reply: None,
            });
        }

        // INVARIANT: Strict enforcement: every question MUST carry a non-empty
        // `question` field. The schema marks it `required`, but tool-call
        // schemas are advisory — the model can still omit it (that was the
        // "(no question text)" bug). Reject the batch up front — before any
        // `UserQuestionAsked` is persisted — so the caller surfaces a
        // tool-result error and the model re-asks with the full text filled
        // in, instead of the user seeing a blank card they can't act on. The
        // `header` chip-label is never accepted as a substitute.
        if let Some(idx) = parsed.iter().position(|q| q.question.is_empty()) {
            return Err(format!(
                "Question at index {idx} has no text — every question needs a non-empty \
                 `question` field (the `header` chip-label is not a substitute). Re-call \
                 ask_user_question with the full question text filled in."
            )
            .into());
        }
        let first_asked = prepared_card
            .as_ref()
            .is_some_and(|card| card.replay.is_some())
            || user_question_already_asked(
                self.pool(),
                thread_id,
                &synth_question_id(outer_tool_use_id, 0),
            )
            .await
            .map_err(|e| format!("DB lookup for question state failed: {e}"))?;
        if !first_asked {
            check_option_widgets(&engine.app_manager, &parsed, thread_id)?;
            check_message_embeds(message.as_ref().map(|m| m.text), &parsed)?;
            check_quiet_options(&parsed)?;
        }

        let mut answer_kinds: Vec<serde_json::Value> = Vec::with_capacity(total);
        let mut ended_at: Option<(usize, AnswerKind)> = None;
        let mut quiet = true;
        let mut quiet_reply = None;
        let headers = (total > 1).then(|| {
            parsed
                .iter_mut()
                .map(|question| question.header.take())
                .collect::<Vec<_>>()
        });
        for (i, q) in parsed.into_iter().enumerate() {
            let sub_id = synth_question_id(outer_tool_use_id, i);
            let options = q.options.clone();

            // INVARIANT: Register FIRST. If the lookup ran first and the user
            // answered between lookup and register, the broadcast send
            // would find no subscriber and we'd block forever on `recv`.
            // Registering first guarantees the wake either lands in the
            // channel buffer (caught by `recv`) or fires before we get
            // here (caught by the lookup below).
            let mut waiter = self
                .state
                .question_wait_registry
                .register(thread_id, &sub_id)
                .await;

            let (already_asked, prior) = match question_replay(
                self.pool(),
                thread_id,
                &sub_id,
                prepared_card.as_ref(),
            )
            .await
            {
                Ok(replay) => replay,
                Err(e) => {
                    drop(waiter);
                    self.state
                        .question_wait_registry
                        .forget_if_unsubscribed(thread_id, &sub_id)
                        .await;
                    return Err(e);
                }
            };
            if let Some(prior) = prior {
                drop(waiter);
                self.state
                    .question_wait_registry
                    .forget_if_unsubscribed(thread_id, &sub_id)
                    .await;
                let ending = batch_ending_answer(&prior);
                quiet &= answer_value_is_quiet(&prior, &options);
                quiet_reply = answer_value_quiet_reply(&prior, &options);
                answer_kinds.push(prior);
                if let Some(kind) = ending {
                    ended_at = Some((i, kind));
                    break;
                }
                continue;
            }
            if !already_asked {
                if let Some(message) = message.as_ref().filter(|_| i == 0) {
                    if let Err(e) = emit_card_message(&self.event_bus, thread_id, message).await {
                        drop(waiter);
                        self.state
                            .question_wait_registry
                            .forget_if_unsubscribed(thread_id, &sub_id)
                            .await;
                        log_legacy!(
                            "[QuestionWalk] emit card message failed {thread_id}/{sub_id}: {e}"
                        );
                        return Err(format!("Failed to persist the card's message: {e}").into());
                    }
                }
                if let Err(e) = self
                    .event_bus
                    .emit(BusEvent::Thread {
                        thread_id,
                        event: ThreadEvent::UserQuestionAsked {
                            tool_use_id: sub_id.clone(),
                            cc_session_id: cc_session_id.clone(),
                            question: engine.with_image_size_hints(&q.question),
                            batch: headers.as_ref().map(|headers| QuestionBatch {
                                index: i,
                                headers: headers.clone(),
                            }),
                            options: q
                                .options
                                .into_iter()
                                .map(|o| engine.option_with_image_size_hints(o))
                                .collect(),
                            worktree_path: None,
                            multi_select: q.multi_select,
                            owner_approval: None,
                            permission_request: permission_request.clone(),
                            prepared_card: prepared_card.as_ref().map(|card| card.card_id.clone()),
                            hook_input: None,
                        },
                        meta: EventMeta {
                            channel: Some(channel),
                            ..EventMeta::NONE
                        },
                    })
                    .await
                {
                    drop(waiter);
                    self.state
                        .question_wait_registry
                        .forget_if_unsubscribed(thread_id, &sub_id)
                        .await;
                    log_legacy!(
                        "[QuestionWalk] emit UserQuestionAsked failed {thread_id}/{sub_id}: {e}"
                    );
                    return Err(format!("Failed to persist UserQuestionAsked: {e}").into());
                }
            }

            let payload = waiter.recv().await;
            drop(waiter);
            self.state
                .question_wait_registry
                .forget_if_unsubscribed(thread_id, &sub_id)
                .await;
            let payload = payload.map_err(|_| "wait registry channel closed")?;

            let ending = batch_ending_answer(&payload.answers);
            quiet &= answer_value_is_quiet(&payload.answers, &options);
            quiet_reply = answer_value_quiet_reply(&payload.answers, &options);
            answer_kinds.push(payload.answers);
            if let Some(kind) = ending {
                ended_at = Some((i, kind));
                break;
            }
        }

        // INVARIANT: Pad the sub_ids the loop short-circuited past with the same kind that
        // ended it. Without this, an engine restart between that answer and the
        // caller's next re-entry would re-fire the walk, the per-question
        // crash-recovery lookup would see no answer for the trailing sub_ids,
        // and we'd re-emit `UserQuestionAsked` for cards the user is already
        // done with.
        if let Some((ended_index, ending_kind)) = ended_at {
            let padding = serde_json::to_value(&ending_kind).unwrap_or(serde_json::Value::Null);
            for j in (ended_index + 1)..total {
                let remaining_sub = synth_question_id(outer_tool_use_id, j);
                // INVARIANT: Carry the padding into the returned kinds too, so the agent
                // reads the same outcome the events record. Without it,
                // `build_hook_answers` fills the gap with its `(canceled)`
                // default, and a superseded batch tells the model its trailing
                // questions were canceled.
                answer_kinds.push(padding.clone());
                self.event_bus
                    .emit_or_log(
                        BusEvent::Thread {
                            thread_id,
                            event: ThreadEvent::UserQuestionAnswered {
                                compose: None,
                                tool_use_id: remaining_sub,
                                answer: ending_kind.clone(),
                                quiet: false,
                            },
                            meta: EventMeta {
                                channel: Some(channel),
                                ..EventMeta::NONE
                            },
                        },
                        "[QuestionWalk] padding for remaining sub_id",
                    )
                    .await;
            }
        }

        Ok(QuestionWalkOutcome {
            answer_kinds,
            quiet,
            quiet_reply: quiet_reply.filter(|_| quiet),
        })
    }
}

pub(crate) fn should_emit_cc_resume_side_effects(
    channel: Option<crate::engine::thread_events::EventChannel>,
) -> bool {
    use crate::engine::thread_events::EventChannel;
    match channel {
        Some(EventChannel::CODING_AGENT) | None => true,
        Some(EventChannel::Chat) | Some(EventChannel::Trigger) => false,
    }
}

pub(crate) fn batch_ending_answer(answer_kind: &serde_json::Value) -> Option<AnswerKind> {
    match answer_kind.get("kind").and_then(|k| k.as_str()) {
        Some("Canceled") => Some(AnswerKind::Canceled),
        Some("Superseded") => Some(AnswerKind::Superseded),
        _ => None,
    }
}

/// INVARIANT: True for the answer kinds that resolve a question with NO engine-driven
/// resume behind them. `Canceled` tears the thread down, so nothing follows.
/// `Superseded` is followed by the very message that replaced the question, and
/// that follow-up drives the next turn itself. Either way the engine must emit
/// neither a resume marker nor a `ContinuationRequested`. The first would strand
/// an empty Thinking step, the second would race the follow-up.
///
/// [`arm_question_resume_if_live`] deliberately does not use this. A superseded
/// session is alive and still finishing its turn, so it does need the flag.
fn answer_resolves_without_resume(answer: &AnswerKind) -> bool {
    matches!(answer, AnswerKind::Canceled | AnswerKind::Superseded)
}

fn answer_value_is_quiet(answer: &serde_json::Value, options: &[QuestionOption]) -> bool {
    serde_json::from_value::<AnswerKind>(answer.clone())
        .is_ok_and(|answer| answer_is_quiet(&answer, options))
}

fn answer_value_quiet_reply(
    answer: &serde_json::Value,
    options: &[QuestionOption],
) -> Option<String> {
    serde_json::from_value::<AnswerKind>(answer.clone())
        .ok()
        .and_then(|answer| quiet_reply(&answer, options))
}

pub(crate) fn quiet_reply(answer: &AnswerKind, options: &[QuestionOption]) -> Option<String> {
    if !answer_is_quiet(answer, options) {
        return None;
    }
    let picked = |id: &String| match answer {
        AnswerKind::Selected { option_id } => option_id == id,
        AnswerKind::MultiSelected { option_ids, .. } => option_ids.contains(id),
        AnswerKind::FreeText { .. }
        | AnswerKind::HookInput { .. }
        | AnswerKind::Canceled
        | AnswerKind::Superseded
        | AnswerKind::JudgeCleared { .. }
        | AnswerKind::ModelRetried { .. }
        | AnswerKind::GrantCovered { .. } => false,
    };
    let replies: Vec<&str> = options
        .iter()
        .filter(|o| picked(&o.id))
        .filter_map(|o| o.quiet_reply.as_deref())
        .collect();
    (!replies.is_empty()).then(|| replies.join("\n\n"))
}

pub(crate) fn answer_is_quiet(answer: &AnswerKind, options: &[QuestionOption]) -> bool {
    let is_quiet = |id: &String| options.iter().any(|o| &o.id == id && o.quiet);
    match answer {
        AnswerKind::Selected { option_id } => is_quiet(option_id),
        AnswerKind::MultiSelected {
            option_ids,
            text,
            image_hashes,
        } => {
            !option_ids.is_empty()
                && option_ids.iter().all(is_quiet)
                && text.as_deref().is_none_or(|t| t.trim().is_empty())
                && image_hashes.is_empty()
        }
        AnswerKind::FreeText { .. }
        | AnswerKind::HookInput { .. }
        | AnswerKind::Canceled
        | AnswerKind::Superseded
        | AnswerKind::JudgeCleared { .. }
        | AnswerKind::ModelRetried { .. }
        | AnswerKind::GrantCovered { .. } => false,
    }
}

/// True when answering a turn-holding trigger grant card grants permission and
/// resumes the parked intent run in `thread_id`.
fn resumes_parked_trigger_run(
    request: &crate::engine::permission::PermissionRequest,
    thread_id: Uuid,
    answer: &AnswerKind,
    actor: Option<&MessageOrigin>,
    picked_by: &crate::engine::permission::PickedBy,
) -> bool {
    use crate::engine::permission::{PermissionChoice, PickedBy};
    use crate::engine::thread_events::permission::batch::BatchItem;

    if request.prepared.is_some() || !request.holds_a_turn {
        return false;
    }
    if !matches!(actor, Some(MessageOrigin::Device { .. })) {
        return false;
    }
    let AnswerKind::Selected { option_id } = answer else {
        return false;
    };
    let Some(choice @ PermissionChoice::Grant { .. }) = request.choices.get(option_id) else {
        return false;
    };
    if matches!(picked_by, PickedBy::Batch { .. }) && !choice.batch_may_pick() {
        return false;
    }
    request.batch.as_ref().is_some_and(|batch| {
        batch.items.iter().any(|item| {
            matches!(
                item,
                BatchItem::TriggerProgramGrant {
                    queue_entry_id: None,
                    run_thread_id,
                    ..
                } | BatchItem::TriggerFolderGrant {
                    queue_entry_id: None,
                    run_thread_id,
                    ..
                } | BatchItem::TriggerCommandGrant { run_thread_id, .. }
                    | BatchItem::TriggerModelRetry { run_thread_id, .. }
                    if *run_thread_id == thread_id
            )
        })
    })
}

async fn question_replay(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
    prepared_card: Option<&PreparedQuestion>,
) -> Result<(bool, Option<serde_json::Value>), QuestionWalkError> {
    let (posted, mismatch, matched, answer): (bool, bool, bool, Option<serde_json::Value>) =
        sqlx::query_as(
            "WITH claim AS (
                SELECT event_type, payload->>'prepared_card' AS card FROM events
                WHERE thread_id = $1 AND event_type IN ('UserQuestionAsked', 'UserQuestionQueued')
                AND payload->>'tool_use_id' = $2
             ) SELECT EXISTS(SELECT 1 FROM claim WHERE event_type = 'UserQuestionAsked'),
                EXISTS(SELECT 1 FROM claim WHERE card IS DISTINCT FROM $3),
                EXISTS(SELECT 1 FROM claim WHERE card = $3),
                (SELECT payload->'answer' FROM events WHERE thread_id = $1
                 AND event_type = 'UserQuestionAnswered' AND payload->>'tool_use_id' = $2
                 ORDER BY sequence LIMIT 1)",
        )
        .bind(thread_id)
        .bind(tool_use_id)
        .bind(prepared_card.map(|card| &card.card_id))
        .fetch_one(pool)
        .await?;
    if mismatch || (answer.is_some() && prepared_card.is_some() && !matched) {
        return Err(crate::engine::permission::prepare::QUESTION_REPLAY_MISMATCH.into());
    }
    if let Some(prior) = prepared_card.and_then(|card| card.replay.as_ref()) {
        return Ok((true, Some(serde_json::to_value(prior)?)));
    }
    Ok((posted, answer.filter(|value| !value.is_null())))
}

pub(crate) async fn lookup_existing_answer(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    let row = sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT payload->'answer' FROM events
         WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered'
           AND payload->>'tool_use_id' = $2
         LIMIT 1",
    )
    .bind(thread_id)
    .bind(tool_use_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.filter(|v| !v.is_null()))
}

pub(crate) async fn user_question_already_asked(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
           SELECT 1 FROM events
           WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'
             AND payload->>'tool_use_id' = $2
         )",
    )
    .bind(thread_id)
    .bind(tool_use_id)
    .fetch_one(pool)
    .await
}

fn validate_hook_input(
    input: &crate::core::event_hooks::HookInputCard,
    answer: &AnswerKind,
) -> Result<(), &'static str> {
    use crate::core::event_hooks::{HOOK_CREATE_OPTION, HOOK_CREATION_VALUE_LIMIT};
    let valid = match answer {
        AnswerKind::Canceled => true,
        AnswerKind::Selected { option_id } => {
            (option_id == HOOK_CREATE_OPTION && input.create_label.is_some())
                || input.choice_for_option(option_id).is_some()
        }
        AnswerKind::FreeText { text, image_hashes } => {
            !text.trim().is_empty() && !text.contains('\0') && image_hashes.is_empty()
        }
        AnswerKind::HookInput { value, create } => {
            let valid_value = value.as_ref().is_some_and(|value| {
                !value.trim().is_empty()
                    && !value.contains('\0')
                    && (!create || value.len() <= HOOK_CREATION_VALUE_LIMIT)
            });
            if *create {
                (value.is_none() || valid_value)
                    && (input.create_label.is_some()
                        || input
                            .choices
                            .iter()
                            .any(|choice| choice.create && Some(&choice.value) == value.as_ref()))
            } else {
                valid_value
            }
        }
        _ => false,
    };
    valid
        .then_some(())
        .ok_or("Pick an option, enter a text reply, or cancel this hook card.")
}

pub(crate) fn validate_answer(
    answer: &AnswerKind,
    options: &[QuestionOption],
    multi_select: bool,
) -> Result<(), String> {
    let AnswerKind::MultiSelected {
        option_ids,
        text,
        image_hashes,
    } = answer
    else {
        return Ok(());
    };
    let has_text = text.as_deref().is_some_and(|t| !t.is_empty());
    if option_ids.is_empty() && !has_text && image_hashes.is_empty() {
        return Err(
            "MultiSelected requires at least one option_id, non-empty text or an image".into(),
        );
    }
    if !multi_select {
        return Err("MultiSelected answer for single-select question".into());
    }
    let known: std::collections::HashSet<&str> = options.iter().map(|o| o.id.as_str()).collect();
    for id in option_ids {
        if !known.contains(id.as_str()) {
            return Err(format!("MultiSelected contains unknown option_id: {id}"));
        }
    }
    Ok(())
}

pub(crate) fn check_answer_images(
    workspace: &std::path::Path,
    answer: &AnswerKind,
) -> Result<(), String> {
    match answer
        .image_hashes()
        .iter()
        .find(|hash| crate::core::blobs::resolve_blob(workspace, hash).is_none())
    {
        Some(hash) => Err(format!(
            "The answer names image {hash}, which was never uploaded to this workspace"
        )),
        None => Ok(()),
    }
}

#[derive(sqlx::FromRow)]
struct AnswerableQuestion {
    options: sqlx::types::Json<Vec<QuestionOption>>,
    multi_select: bool,
    batch: Option<sqlx::types::Json<QuestionBatch>>,
}

async fn lookup_answerable_question(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<Option<AnswerableQuestion>, sqlx::Error> {
    sqlx::query_as(&format!(
        "SELECT COALESCE(payload->'options', '[]'::jsonb) AS options, \
            COALESCE((payload->>'multi_select')::bool, false) AS multi_select, \
            NULLIF(payload->'batch', 'null'::jsonb) AS batch \
         FROM events \
         WHERE thread_id = $1 AND event_type IN ({CARD_EVENT_TYPES_SQL}) \
           AND payload->>'tool_use_id' = $2 \
         ORDER BY (event_type = 'UserQuestionAsked') DESC, sequence DESC LIMIT 1",
    ))
    .bind(thread_id)
    .bind(tool_use_id)
    .fetch_optional(pool)
    .await
}

pub use crate::engine::thread_events::composer_submission;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn answer_pending_question_placed_svc(
    service: &Arc<EventWaitServiceImpl>,
    thread_id: Uuid,
    tool_use_id: String,
    answer: AnswerKind,
    actor: Option<MessageOrigin>,
    event_id: Option<Uuid>,
    placement: Option<(Option<crate::engine::InputPosition>, Option<i64>)>,
    picked_by: crate::engine::permission::PickedBy,
) -> AnswerResult {
    let engine = service.engine();
    match find_pending_question(service.pool(), thread_id, &tool_use_id).await {
        Ok(Some(false)) => {}
        Ok(Some(true)) => {
            return AnswerResult::Conflict(format!(
                "Question {} on thread {} has already been answered",
                tool_use_id, thread_id
            ));
        }
        Ok(None) => {
            return AnswerResult::Conflict(format!(
                "No pending question for tool_use_id {} on thread {}",
                tool_use_id, thread_id
            ));
        }
        Err(e) => {
            log_legacy!(
                "[CCQuestion] DB lookup failed for {}/{}: {}",
                thread_id,
                tool_use_id,
                e
            );
            return AnswerResult::Conflict("Database lookup failed".into());
        }
    }

    // INVARIANT: Read the originating question's channel so we can propagate it onto
    // the answer (so the persisted pair shares a wire-channel) and decide
    // whether to fire the CC-specific resume side-effects below. Legacy
    // rows without a channel field default to today's CC behaviour, both
    // here and in `should_emit_cc_resume_side_effects`.
    let original_channel =
        match lookup_question_channel(engine.pool(), thread_id, &tool_use_id).await {
            Ok(ch) => ch,
            Err(e) => {
                log_legacy!(
                    "[CCQuestion] DB lookup for question channel failed {}/{}: {}",
                    thread_id,
                    tool_use_id,
                    e
                );
                return AnswerResult::Conflict("Database lookup failed".into());
            }
        };
    let answer_channel = original_channel.unwrap_or(EventChannel::CODING_AGENT);
    let pool = engine.pool();
    let hook_input =
        sqlx::query_scalar::<_, sqlx::types::Json<crate::core::event_hooks::HookInputCard>>(
            "SELECT payload->'hook_input' FROM events
         WHERE thread_id=$1 AND event_type='UserQuestionAsked'
           AND payload->>'tool_use_id'=$2 AND payload ? 'hook_input'",
        )
        .bind(thread_id)
        .bind(&tool_use_id)
        .fetch_optional(pool)
        .await;
    let hook_input = match hook_input {
        Ok(input) => input.map(|input| input.0),
        Err(error) => {
            log_legacy!("[EventHooks] Could not read the hook card: {error}");
            return AnswerResult::Conflict("The hook card could not be read.".into());
        }
    };
    let answer = if hook_input.is_some()
        && matches!(&answer, AnswerKind::Selected { option_id }
            if option_id == crate::core::event_hooks::HOOK_CANCEL_OPTION)
    {
        AnswerKind::Canceled
    } else {
        answer
    };
    if let Some(input) = &hook_input {
        if !matches!(actor, Some(MessageOrigin::Device { .. })) {
            return AnswerResult::Conflict("Only the owner's device can answer this card.".into());
        }
        if let Err(error) = validate_hook_input(input, &answer) {
            return AnswerResult::Conflict(error.into());
        }
    } else if matches!(answer, AnswerKind::HookInput { .. }) {
        return AnswerResult::Conflict("This card does not take hook input.".into());
    }
    let permission_request =
        match crate::engine::permission::card_request(pool, thread_id, &tool_use_id).await {
            Ok(request) => request,
            Err(e) => {
                log_legacy!(
                    "[CCQuestion] Card lookup failed {}/{}: {}",
                    thread_id,
                    tool_use_id,
                    e
                );
                return AnswerResult::Conflict("Database lookup failed".into());
            }
        };
    if answer.is_a_reply()
        && permission_request
            .as_ref()
            .is_some_and(|r| r.lines.is_some())
    {
        return AnswerResult::Conflict(
            "This grant review has been retired. Manage grants in Settings → Permissions.".into(),
        );
    }
    use crate::engine::permission::{
        Action, GrantBreadth, Holder, Lifetime, PermissionChoice, PickedBy,
    };
    let trigger_start = permission_request
        .as_ref()
        .filter(|request| request.action == Action::StartTriggerCodingAgent);
    let metered_billing = permission_request
        .as_ref()
        .filter(|request| request.action == Action::ContinueOnMeteredBilling);
    let engine_card = hook_input.is_some()
        || permission_request
            .as_ref()
            .is_some_and(|request| request.prepared.is_none());
    let wakes_thread = hook_input.is_none()
        && permission_request
            .as_ref()
            .is_some_and(|request| request.prepared.is_none() && request.wakes_thread)
        && !answer_resolves_without_resume(&answer);
    let resumes_parked_run = hook_input.is_none()
        && permission_request.as_ref().is_some_and(|request| {
            resumes_parked_trigger_run(request, thread_id, &answer, actor.as_ref(), &picked_by)
        });
    let trigger_grant = permission_request
        .as_ref()
        .filter(|request| request.action.is_trigger_grant());
    let start_card = permission_request
        .as_ref()
        .filter(|request| request.action == Action::StartRemoteThread);
    if start_card.is_some() || trigger_start.is_some() || metered_billing.is_some() {
        match answer {
            AnswerKind::Selected { .. }
                if !matches!(actor, Some(MessageOrigin::Device { .. }))
                    || picked_by != PickedBy::Tap =>
            {
                return AnswerResult::Conflict(
                    "Only the owner's device can answer this card".into(),
                );
            }
            AnswerKind::Selected { .. } | AnswerKind::Canceled => {}
            AnswerKind::Superseded
                if (trigger_start.is_some() || metered_billing.is_some()) && actor.is_none() => {}
            _ => {
                return AnswerResult::Conflict(
                    "Tap an option on the start card to answer it.".into(),
                );
            }
        }
    }
    const STALE_TRIGGER_GRANT: &str =
        "The trigger or folder changed. Dismiss this card and ask again to review current grants.";
    let mut trigger_proposal = None;
    if trigger_grant.is_some()
        && answer.is_a_reply()
        && (!matches!(actor, Some(MessageOrigin::Device { .. }))
            || picked_by != crate::engine::permission::PickedBy::Tap
            || !matches!(answer, AnswerKind::Selected { .. }))
    {
        return AnswerResult::Conflict(
            "Tap an option on the owner's device to answer this card".into(),
        );
    }
    if let (Some(request), AnswerKind::Selected { option_id }) = (trigger_grant, &answer) {
        let choice = request.choices.get(option_id);
        // INVARIANT: A card asked before Allow once left it still offers it. Saving the
        // grant would make it lasting, so the pick is refused instead.
        if choice.is_some_and(PermissionChoice::is_once) {
            return AnswerResult::Conflict(
                "Allow once cannot apply to a trigger grant: no run is waiting. \
                 Pick Always allow, Always deny or Cancel."
                    .into(),
            );
        }
        let decision = match choice {
            Some(PermissionChoice::Grant { .. }) => Some(TriggerGrantDecision::Allow),
            Some(PermissionChoice::RefuseStanding) => Some(TriggerGrantDecision::Deny),
            _ => None,
        };
        if let Some(decision) = decision {
            let proposal = request
                .breadth
                .as_deref()
                .and_then(|breadth| serde_json::from_str(breadth).ok());
            let Some(proposal) = proposal else {
                return AnswerResult::Conflict("The trigger grant proposal is unreadable".into());
            };
            trigger_proposal = Some((proposal, decision));
        }
    }
    let (option_quiet, quiet_reply, picked_label, option_events, batch_continues) =
        match lookup_answerable_question(engine.pool(), thread_id, &tool_use_id).await {
            Ok(Some(AnswerableQuestion {
                options,
                multi_select,
                batch,
            })) => {
                if let Err(msg) = validate_answer(&answer, &options, multi_select)
                    .and_then(|()| check_answer_images(engine.workspace_path(), &answer))
                {
                    return AnswerResult::Conflict(msg);
                }
                let picked_ids = match &answer {
                    AnswerKind::Selected { option_id } => std::slice::from_ref(option_id),
                    AnswerKind::MultiSelected { option_ids, .. } => option_ids.as_slice(),
                    _ => &[],
                };
                if let AnswerKind::Selected { option_id } = &answer {
                    if options.iter().any(|option| option.emits.is_some())
                        && !options.iter().any(|option| option.id == *option_id)
                    {
                        return AnswerResult::Conflict(format!("Unknown option_id: {option_id}"));
                    }
                }
                let option_events: Vec<_> = options
                    .iter()
                    .filter(|option| picked_ids.contains(&option.id))
                    .filter_map(|option| option.emits.clone())
                    .collect();
                let picked_label = match &answer {
                    AnswerKind::Selected { option_id } if wakes_thread => options
                        .iter()
                        .find(|option| option.id == *option_id)
                        .map(|option| option.label.clone()),
                    _ => None,
                };
                (
                    answer_is_quiet(&answer, &options),
                    quiet_reply(&answer, &options),
                    picked_label,
                    option_events,
                    batch.is_some_and(|b| b.index < b.headers.len().saturating_sub(1)),
                )
            }
            Ok(None) => {
                return AnswerResult::Conflict(format!(
                    "Question {} on thread {} disappeared before validation",
                    tool_use_id, thread_id
                ));
            }
            Err(e) => {
                log_legacy!(
                    "[CCQuestion] DB lookup for question options failed {}/{}: {}",
                    thread_id,
                    tool_use_id,
                    e
                );
                return AnswerResult::Conflict("Database lookup failed".into());
            }
        };

    let quiet = if engine_card {
        !wakes_thread && !resumes_parked_run
    } else {
        option_quiet
            && (should_emit_cc_resume_side_effects(original_channel)
                || !has_held_deliveries(&engine, thread_id, &tool_use_id).await)
    };

    // INVARIANT: Saved first: a pick whose setting did not save must not end the start.
    let start_choice = start_card.and_then(|request| match &answer {
        AnswerKind::Selected { option_id } => request.choices.get(option_id).cloned(),
        _ => None,
    });
    let _start_answer_guard = match start_card {
        Some(_) => Some(
            crate::engine::permission::remote_start::ANSWER_LOCK
                .lock()
                .await,
        ),
        None => None,
    };
    if start_card.is_some()
        && !matches!(
            find_pending_question(service.pool(), thread_id, &tool_use_id).await,
            Ok(Some(false))
        )
    {
        return AnswerResult::Conflict(format!(
            "Question {tool_use_id} on thread {thread_id} has already been answered"
        ));
    }
    if let Some(setting) = start_choice
        .as_ref()
        .and_then(crate::engine::permission::remote_start::remembered_setting)
    {
        if let Err(e) =
            crate::engine::permission::remote_start::remember(engine.pool(), thread_id, setting)
                .await
        {
            log_legacy!("[PermissionRequest] Could not save the remote start setting: {e}");
            return AnswerResult::Conflict(format!(
                "Lucidos could not save this choice on the gateway ({e}), so the card is still \
                 open. Pick it again, or pick an option that remembers nothing."
            ));
        }
    }

    let event = ThreadEvent::UserQuestionAnswered {
        compose: None,
        tool_use_id: tool_use_id.clone(),
        answer: answer.clone(),
        quiet,
    };
    let meta = EventMeta {
        event_id,
        channel: Some(answer_channel),
        actor: actor.clone(),
        ..EventMeta::NONE
    };
    let trigger_decision = trigger_proposal.as_ref().map(|(_, decision)| *decision);
    let trigger_start_choice = trigger_start.and_then(|request| match &answer {
        AnswerKind::Selected { option_id } => request.choices.get(option_id),
        _ => None,
    });
    let recorded = if let Some((request, choice)) = trigger_start
        .zip(trigger_start_choice)
        .filter(|(_, choice)| !matches!(choice, PermissionChoice::Refuse))
    {
        let Some(trigger_id) = request.breadth.clone() else {
            return AnswerResult::Conflict("The trigger start request is unreadable".into());
        };
        match choice {
            PermissionChoice::Grant {
                lifetime: Lifetime::ThisThread,
                holder: Holder::Thread { thread_id: holder },
                breadth: GrantBreadth::Asked,
            } if *holder == thread_id => {
                let definition_digest = request.choices.values().find_map(|choice| match choice {
                    PermissionChoice::GrantTriggerCodingAgent { definition_digest } => {
                        Some(definition_digest)
                    }
                    _ => None,
                });
                let _write = engine.trigger_write_lock().lock().await;
                let matches_definition = engine
                    .trigger_configs
                    .read()
                    .unwrap()
                    .get(&trigger_id)
                    .is_some_and(|config| {
                        definition_digest
                            .is_some_and(|digest| *digest == config.definition_digest())
                    });
                if !matches_definition {
                    return AnswerResult::Conflict(STALE_TRIGGER_GRANT.into());
                }
                let grant = ThreadEvent::PermissionGranted {
                    permission_id: Uuid::new_v4(),
                    action: Action::StartTriggerCodingAgent,
                    breadth: Some(trigger_id),
                    lifetime: Lifetime::ThisThread,
                    holder: Holder::Thread { thread_id },
                    request_tool_use_id: tool_use_id.clone(),
                    picked_by: PickedBy::Tap,
                    pattern: None,
                };
                engine
                    .event_bus
                    .emit_question_with_permission_grant(thread_id, (event, meta), placement, grant)
                    .await
            }
            PermissionChoice::GrantTriggerCodingAgent { definition_digest } => {
                engine
                    .trigger_registry_writer()
                    .record_coding_agent_grant_answer(
                        trigger_id,
                        definition_digest.clone(),
                        thread_id,
                        (event, meta),
                        placement,
                    )
                    .await
            }
            _ => return AnswerResult::Conflict("Invalid trigger start choice".into()),
        }
    } else if let Some((proposal, decision)) = trigger_proposal {
        engine
            .trigger_registry_writer()
            .record_grant_answer(proposal, decision, thread_id, (event, meta), placement)
            .await
    } else {
        engine
            .event_bus
            .emit_card_answer(thread_id, event, meta, placement, option_events)
            .await
    };
    if matches!(recorded, Ok(false)) && (trigger_decision.is_some() || trigger_start.is_some()) {
        return AnswerResult::Conflict(STALE_TRIGGER_GRANT.into());
    }
    let answer_persisted = matches!(recorded, Ok(true));
    if let Err(e) = recorded {
        if crate::engine::event_bus::violates_unique_index(
            &*e,
            "events_user_question_answered_unique",
        ) {
            return AnswerResult::Conflict(format!(
                "Question {} on thread {} was answered concurrently",
                tool_use_id, thread_id
            ));
        }
        log_legacy!(
            "[CCQuestion] Failed to emit UserQuestionAnswered for {}/{}: {}",
            thread_id,
            tool_use_id,
            e
        );
        return AnswerResult::Conflict(format!("Failed to persist answer: {}", e));
    }
    if hook_input.is_some() {
        engine
            .agent_host()
            .spawn_hook_input_answer(&engine, thread_id);
        return AnswerResult::Resumed;
    }
    let mut permission_outcome = match trigger_decision {
        Some(TriggerGrantDecision::Allow) => "Access was saved for future runs of the trigger.",
        Some(TriggerGrantDecision::Deny) => "Denial was saved for future runs of the trigger.",
        None if trigger_grant.is_some() => "The trigger's grants did not change.",
        None => "The card answer was recorded.",
    };
    if start_card.is_some() {
        engine.agent_host().spawn_remote_start_answer(
            &engine,
            thread_id,
            start_choice,
            actor.clone(),
        );
    } else if trigger_start.is_some() && engine_card && answer_channel == EventChannel::CODING_AGENT
    {
        if answer_persisted {
            if let Some(sessions) = engine.agent_session_port() {
                sessions
                    .settle_trigger_start_answer(&engine, thread_id, &tool_use_id)
                    .await;
            }
        }
    } else if metered_billing.is_some()
        && engine_card
        && answer_channel == EventChannel::CODING_AGENT
    {
        if answer_persisted {
            if let Some(sessions) = engine.agent_session_port() {
                sessions
                    .settle_metered_billing_answer(&engine, thread_id, &tool_use_id)
                    .await;
            }
        }
    } else if let Some(request) = permission_request.filter(|r| {
        !r.action.is_trigger_grant()
            && r.action != Action::StartTriggerCodingAgent
            && r.action != Action::ContinueOnMeteredBilling
    }) {
        match crate::engine::permission::resolve_answer(
            &engine.event_bus,
            thread_id,
            &tool_use_id,
            &request,
            &answer,
            actor.as_ref(),
            picked_by,
        )
        .await
        {
            Ok(resolution) => {
                permission_outcome = match resolution {
                    Resolution::Granted(_) | Resolution::RawCredentialGranted => {
                        "The permission was granted."
                    }
                    Resolution::Refused | Resolution::RefusedStanding => {
                        "The permission was not granted."
                    }
                    Resolution::Ignored => "The answer did not grant permission.",
                };
                // INVARIANT: A confirmed batch answers other cards, so it runs after this
                // answer returns rather than inside it.
                if request.batch.is_some() {
                    tokio::spawn(crate::engine::permission::batch::run_batch(
                        &engine,
                        thread_id,
                        request,
                        resolution,
                        actor.clone(),
                    ));
                }
            }
            Err(e) => {
                permission_outcome = "Lucidos could not apply the permission choice.";
                log_legacy!(
                    "[CCQuestion] Permission request {tool_use_id} on {thread_id} did not resolve: {e}"
                );
            }
        }
    }
    if engine_card {
        if wakes_thread && answer_persisted {
            let pick = picked_label.map_or_else(
                || "The owner replied without picking an option.".to_owned(),
                |label| format!("The owner picked {label:?}."),
            );
            let note =
                format!("[Engine note: permission card answered] {pick} {permission_outcome}");
            if let Err(e) = engine
                .agent_host()
                .spawn_chat_resume(
                    &engine,
                    thread_id,
                    note,
                    answer_channel,
                    actor,
                    ChatResumeAnchor::NewBoundary {
                        interrupted_turn: None,
                        resumed_abort: None,
                        reason: Some(
                            crate::engine::continuation_reason::PERMISSION_CARD_ANSWERED_REASON,
                        ),
                    },
                )
                .await
            {
                log_legacy!("[CCQuestion] Permission card wake failed for thread {thread_id}: {e}");
                engine
                    .event_bus
                    .emit_or_log(
                        BusEvent::Thread {
                            thread_id,
                            event: ThreadEvent::ResponseFailed {
                                error: "Permission choice recorded, but Lucidos could not start the follow-up turn.".into(),
                                spend_cap: None,
                                agent_exit: None,
                                provider_error: None,
                            },
                            meta: EventMeta {
                                channel: Some(answer_channel),
                                ..EventMeta::NONE
                            },
                        },
                        "[CCQuestion] ResponseFailed (permission card wake)",
                    )
                    .await;
            }
        }
        return AnswerResult::Resumed;
    }

    if let (Some(answerer), true) = (actor.as_ref(), answer.is_a_reply()) {
        use crate::engine::thread_users::{notify, take_on_answer, UserNotice};
        let snapshot = crate::gateway_users::current();
        let taken = match take_on_answer(
            engine.pool(),
            &engine.event_bus,
            thread_id,
            answerer,
            &snapshot,
        )
        .await
        {
            Ok(taken) => taken,
            Err(e) => {
                log_legacy!(
                    "[CCQuestion] Could not make the answerer of {}/{} the driver: {}",
                    thread_id,
                    tool_use_id,
                    e
                );
                None
            }
        };
        if let Some(takeover) = taken {
            let notified =
                match crate::engine::thread_family::family_root(engine.pool(), thread_id).await {
                    Ok(root) => {
                        notify(&engine, root, UserNotice::GateAnswered(takeover), &snapshot).await
                    }
                    Err(e) => Err(e.into()),
                };
            if let Err(e) = notified {
                log_legacy!(
                    "[CCQuestion] Could not tell the driver of {} about the answer: {}",
                    thread_id,
                    e
                );
            }
        }
    }

    if !should_emit_cc_resume_side_effects(original_channel) {
        let had_waiter = notify_and_release_waiter(
            &service.state.question_wait_registry,
            thread_id,
            &tool_use_id,
            &answer,
        )
        .await;
        // INVARIANT: No live in-process loop means the engine restarted while the card was
        // on screen (the chat `ask_user_question` blocks the loop on the wait
        // registry; a restart drops it). Re-enter the loop so answering RESUMES
        // the thread — the chat parity of CC's `--resume`. With a live loop the
        // notify already woke the blocked tool, which returns the answer on the
        // same turn. `Canceled` is a teardown sentinel (archive/stop), never a
        // resume, and `Superseded` is followed by the message that replaced the
        // question, which drives the next turn itself.
        if !had_waiter && quiet {
            end_restart_orphaned_turn_quietly(
                &engine,
                thread_id,
                &tool_use_id,
                answer_channel,
                quiet_reply,
            )
            .await;
        } else if !had_waiter && !answer_resolves_without_resume(&answer) {
            // INVARIANT: Resume on the ORIGINATING channel — this branch runs for both
            // `Chat` and `Trigger` questions (both skip CC side effects), so a
            // restart-preserved trigger question must resume as `Trigger`, not
            // be misclassified as chat. `answer_channel` is the persisted
            // question's channel (Chat or Trigger here; the CC/None case took
            // the branch below).
            resume_chat_after_answer(
                &engine,
                thread_id,
                &tool_use_id,
                answer_channel,
                actor.clone(),
            )
            .await;
        }
        return AnswerResult::Resumed;
    }

    if !quiet {
        match engine.thread_coding_agent(thread_id).await {
            Ok(coding_agent) => {
                emit_resume_marker_for_cc_answer(
                    &engine.event_bus,
                    thread_id,
                    &answer,
                    actor.clone(),
                    coding_agent,
                )
                .await;
            }
            Err(error) => {
                crate::log_legacy!("[AgentQuestion] Backend lookup for {thread_id}: {error}");
            }
        }
    }

    // INVARIANT: Arm the run-loop resume signal on a live subprocess BEFORE waking its hook.
    // The answer reaches CC through the PreToolUse hook (notify below), not via
    // `msg_tx`, so it never hits the `msg_rx` arm's `reset_per_turn_flags` — the
    // only place the run loop clears `emitted_terminal_event`. Without this the
    // continued turn's output is dropped as "post-terminal stragglers" (see
    // `AgentSession::question_resume_pending`). Set before notify so the flag is
    // visible before CC's first post-answer event reaches the loop.
    //
    // Only a waiting hook ends the live turn quietly. A card whose process died
    // must not mark the newer turn that now holds the session.
    // INVARIANT: Batch position comes from the admitted card, not from replay input.
    let batch_continues =
        batch_continues && !matches!(answer, AnswerKind::Canceled | AnswerKind::Superseded);
    let live_waiter = (batch_continues || quiet)
        && service
            .state
            .question_wait_registry
            .has_waiter(thread_id, &tool_use_id)
            .await;
    let quiet_pick = (quiet && live_waiter).then_some(QuietPick { reply: quiet_reply });
    arm_question_resume_if_live(&engine.agent_sessions, thread_id, &answer, quiet_pick).await;

    // INVARIANT: Wake the blocked hook (if any). No-op if nothing is registered:
    // - The subprocess died with the hook (teardown, restart, kill). Nothing
    //   re-runs that hook: the agent's transcript has already closed the tool
    //   call, so the answer travels instead as the body of the
    //   `answered_after_idle` resume message (`answered_question_recap`).
    // - User answered before the hook re-registered after a transient error.
    //   Here the subprocess IS alive and the tool call still open, so the hook
    //   really does re-fire and the endpoint's crash-recovery path reads the
    //   just-persisted UserQuestionAnswered from the DB. This is the one case
    //   that lookup still serves.
    notify_and_release_waiter(
        &service.state.question_wait_registry,
        thread_id,
        &tool_use_id,
        &answer,
    )
    .await;

    if !quiet {
        ensure_resume_after_answer(
            &engine.event_bus,
            &engine.agent_sessions,
            thread_id,
            &answer,
            actor.clone(),
        )
        .await;
    }

    if !(batch_continues && live_waiter) && answer_releases_held_messages(&answer) {
        engine
            .agent_host()
            .spawn_held_message_release(&engine, thread_id);
    }

    AnswerResult::Resumed
}

/// INVARIANT: Wake every waiter blocked on `tool_use_id`, then drop the registry
/// entry. The broadcast buffers the payload, so a waiter that registered
/// before the send still receives it after the forget; a waiter that
/// registers later hits the persisted `UserQuestionAnswered` via the
/// crash-recovery DB lookup instead. The forget is the registry's only
/// cleanup for waiters that died mid-question (agent killed while the card
/// was on screen — the dropped handler never reaches its own `forget`;
/// without this, every cancel-stamped question leaked one entry until
/// engine restart).
///
/// Returns whether a LIVE in-process waiter received the wake. The chat
/// answer path uses `false` (no live loop — the process restarted while the
/// card was on screen) to decide it must re-enter the agentic loop rather
/// than rely on the in-memory wake.
async fn notify_and_release_waiter(
    waiters: &QuestionWaitRegistry,
    thread_id: Uuid,
    tool_use_id: &str,
    answer: &AnswerKind,
) -> bool {
    let had_waiter = waiters
        .notify(
            thread_id,
            tool_use_id,
            crate::engine::cc_question_wait::AnswerPayload {
                answers: serde_json::to_value(answer).unwrap_or(serde_json::Value::Null),
            },
        )
        .await;
    waiters.forget(thread_id, tool_use_id).await;
    had_waiter
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct InterruptedAsk {
    #[sqlx(rename = "id")]
    pub(crate) call_event_id: Uuid,
    pub(crate) questions: serde_json::Value,
    pub(crate) request_event_id: Option<Uuid>,
}

pub(crate) async fn lookup_interrupted_ask(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Option<InterruptedAsk> {
    sqlx::query_as::<_, InterruptedAsk>(
        "SELECT id, \
                COALESCE(payload->'args'->'questions', '[]'::jsonb) AS questions, \
                NULLIF(payload->>'request_event_id','')::uuid AS request_event_id \
         FROM events \
         WHERE aggregate_id = $1 AND event_type = 'ToolCalled' \
           AND payload->>'name' = $2 \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id.to_string())
    .bind(crate::llm::tool_names::ASK_USER_QUESTION)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        log_legacy!("[CCQuestion] ask_user_question call lookup failed for {thread_id}: {e}");
        None
    })
}

/// INVARIANT: Where the answer-driven resume anchors: on the turn that asked the question
/// (so the restart stays invisible), falling back to a fresh Continue boundary
/// only when there is no turn to continue — a legacy `ToolCalled` with no
/// `request_event_id`, or no `ToolCalled` at all. Without an anchor the
/// resumed events would carry no `request_event_id` and strand outside every
/// exchange, which is worse than a redundant boundary panel.
///
/// The fallback carries `interrupted_turn: None` because that is the same
/// missing field. With no lower bound the queued-message recovery would sweep
/// the whole thread, so it is skipped instead
/// ([`ChatResumeAnchor::interrupted_turn`]).
pub(crate) fn resume_anchor_for_ask(
    ask: Option<&InterruptedAsk>,
    thread_id: Uuid,
) -> ChatResumeAnchor {
    match ask.and_then(|a| a.request_event_id) {
        Some(request_event_id) => ChatResumeAnchor::ExistingTurn(request_event_id),
        None => {
            log_legacy!(
                "[CCQuestion] no interrupted turn to continue for thread {} — resuming with a Continue boundary",
                thread_id
            );
            ChatResumeAnchor::NewBoundary {
                interrupted_turn: None,
                resumed_abort: None,
                reason: None,
            }
        }
    }
}

async fn resume_chat_after_answer(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    sub_tool_use_id: &str,
    channel: EventChannel,
    actor: Option<MessageOrigin>,
) {
    let held = crate::engine::held_deliveries::held_deliveries(
        engine.pool(),
        thread_id,
        &synth_question_id(outer_question_id(sub_tool_use_id), 0),
    )
    .await;
    let (anchor, result_recorded) =
        emit_restart_orphaned_ask_result(engine, thread_id, sub_tool_use_id, channel).await;
    let resume_note = if result_recorded {
        "[Engine note: resumed after restart] The user answered your question during restart. \
         Use the recorded tool result and do not ask the same question again."
    } else {
        "[Engine note: resumed after restart] The user answered your question during restart, \
         but Lucidos could not record the tool result. Do not assume what they answered."
    };
    let note = crate::engine::held_deliveries::resume_note_with_held_deliveries(resume_note, &held);
    if let Err(e) = engine
        .agent_host()
        .spawn_chat_resume(engine, thread_id, note, channel, actor, anchor)
        .await
    {
        log_legacy!(
            "[CCQuestion] chat resume-after-answer failed for thread {}: {}",
            thread_id,
            e
        );
    }
}

async fn has_held_deliveries(engine: &LucidosEngine, thread_id: Uuid, tool_use_id: &str) -> bool {
    let first = synth_question_id(outer_question_id(tool_use_id), 0);
    let held =
        crate::engine::held_deliveries::held_deliveries(engine.pool(), thread_id, &first).await;
    !held.wait_texts.is_empty() || held.child_reports > 0
}

async fn end_restart_orphaned_turn_quietly(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    sub_tool_use_id: &str,
    channel: EventChannel,
    quiet_reply: Option<String>,
) {
    let (anchor, _) =
        emit_restart_orphaned_ask_result(engine, thread_id, sub_tool_use_id, channel).await;
    let request_event_id = match anchor {
        ChatResumeAnchor::ExistingTurn(id) => Some(id),
        ChatResumeAnchor::NewBoundary { .. } => None,
    };
    engine
        .event_bus
        .emit_or_log(
            BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ResponseGenerated {
                    text: quiet_reply.unwrap_or_default(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
                meta: EventMeta {
                    channel: Some(channel),
                    request_event_id,
                    ..EventMeta::NONE
                }
                .authored_by(crate::engine::thread_events::AgentParticipant::LucidosAgent),
            },
            "[CCQuestion] ResponseGenerated (quiet answer after restart)",
        )
        .await;
}

fn outer_question_id(sub_tool_use_id: &str) -> &str {
    sub_tool_use_id
        .rsplit_once("#q")
        .map(|(o, _)| o)
        .unwrap_or(sub_tool_use_id)
}

async fn emit_restart_orphaned_ask_result(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    sub_tool_use_id: &str,
    channel: EventChannel,
) -> (ChatResumeAnchor, bool) {
    let outer = outer_question_id(sub_tool_use_id);
    let ask = lookup_interrupted_ask(engine.pool(), thread_id).await;
    let anchor = resume_anchor_for_ask(ask.as_ref(), thread_id);

    let result_recorded = if let Some(InterruptedAsk {
        call_event_id,
        mut questions,
        request_event_id,
    }) = ask
    {
        match sqlx::query_scalar(
            "SELECT jsonb_build_array(jsonb_build_object('question', payload->'question',
                'options', payload->'options', 'multiSelect', payload->'multi_select'))
             FROM events WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'
               AND payload->>'tool_use_id' = $2 AND payload->>'prepared_card' IS NOT NULL
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(thread_id)
        .bind(sub_tool_use_id)
        .fetch_optional(engine.pool())
        .await
        {
            Ok(Some(resolved)) => questions = resolved,
            Ok(None) => {}
            Err(e) => {
                log_legacy!(
                    "[Question] Posted card lookup failed for {thread_id}/{sub_tool_use_id}: {e}"
                );
                return (anchor, false);
            }
        }
        let mut answer_kinds: Vec<serde_json::Value> = Vec::new();
        let mut i = 0usize;
        let lookup_failed = loop {
            match lookup_existing_answer(engine.pool(), thread_id, &synth_question_id(outer, i))
                .await
            {
                Ok(Some(a)) => {
                    answer_kinds.push(a);
                    i += 1;
                }
                Ok(None) => break false,
                Err(e) => {
                    log_legacy!(
                        "[Question] Sub-answer lookup failed for {outer} at index {i}: {e}"
                    );
                    break true;
                }
            }
        };
        let (outcome, summary) = if lookup_failed {
            // INVARIANT: Do not let the answer builder mark unread answers as canceled.
            if let Some(questions) = questions.as_array_mut() {
                questions.truncate(answer_kinds.len());
            }
            let (outcome, reason) = if answer_kinds.is_empty() {
                (
                    ToolResultOutcome::Error,
                    "Could not load answers after restart",
                )
            } else {
                (
                    ToolResultOutcome::Partial,
                    "Could only load some answers after restart",
                )
            };
            (outcome, Some(sanitize_tool_summary(reason, &[])))
        } else {
            (ToolResultOutcome::Success, None)
        };
        let answers_map = build_hook_answers(&answer_kinds, &questions, AnswerImages::Unshown);
        let result_str =
            serde_json::to_string(&answers_map).unwrap_or_else(|_| answers_map.to_string());

        match engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ToolResult {
                    outcome: Some(outcome),
                    failure_kind: (outcome == ToolResultOutcome::Error)
                        .then_some(crate::engine::thread_events::ToolFailureKind::Actionable),
                    summary,
                    name: crate::llm::tool_names::ASK_USER_QUESTION.to_string(),
                    result: result_str,
                    images: vec![],
                    success: outcome.is_success(),
                    tool_called_event_id: Some(call_event_id),
                    retry_of_tool_called_event_id: None,
                },
                meta: EventMeta {
                    channel: Some(channel),
                    request_event_id,
                    ..EventMeta::NONE
                },
            })
            .await
        {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(e) => {
                log_legacy!("[CCQuestion] Could not record answer result after restart for {thread_id}: {e}");
                false
            }
        }
    } else {
        false
    };
    (anchor, result_recorded)
}

pub(crate) async fn emit_resume_marker_for_cc_answer(
    bus: &EventBus,
    thread_id: Uuid,
    answer: &AnswerKind,
    actor: Option<MessageOrigin>,
    // INVARIANT: Which backend is processing the answer (via a hook or the MCP
    // question tool). The marker must stamp the real backend so the Thinking
    // placeholder attributes the next turn accurately. The route does not
    // decide the backend, which is why this is a parameter.
    coding_agent: crate::runtime::CodingAgent,
) -> bool {
    if answer_resolves_without_resume(answer) {
        return false;
    }
    bus.emit_or_log(
        BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CodingAgentPromptSent {
                input_event_id: None,
                text: String::new(),
                coding_agent,
                origin: actor.clone(),
            },
            meta: EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                actor,
                ..EventMeta::NONE
            },
        },
        "[CCQuestion] CodingAgentPromptSent (resume marker)",
    )
    .await;
    true
}

/// INVARIANT: If no live Claude Code subprocess exists for `thread_id`, emit a `ContinuationRequested`
/// so the spawn dispatcher boots a fresh subprocess via `--resume`.
///
/// **The answer travels in that continuation's resume message**, built by
/// `agent_recovery::continue_input_for_reason` from
/// [`answered_question_recap`]. It does NOT travel by the resumed subprocess
/// re-running its `AskUserQuestion` hook: on teardown Claude Code closes the
/// pending tool call in its own transcript as rejected, so there is nothing
/// dangling to re-run, the hook never fires, and `walk_question_batch`'s
/// crash-recovery lookup never executes. This doc asserted that dead mechanism
/// until 2026-08-10; do not "simplify" the recap away on the strength of it.
///
/// `AnswerKind::Canceled` is the engine-internal sentinel used by
/// `archive_thread` to resolve a pending question card before tearing the
/// thread down — resuming there would race the subsequent `stop_agent`
/// call. `AnswerKind::Superseded` is excluded for the same class of reason: the
/// follow-up that superseded the question is itself mid-flight through
/// `process_message_with_steps_internal`, and it spawns its own `--resume` when
/// the subprocess is dead. A continuation here would race that.
///
/// Returns `true` when `ContinuationRequested` was emitted, `false` when a live
/// subprocess was found (`notify()` already woke the in-flight hook) or the
/// answer carried no resume of its own.
async fn ensure_resume_after_answer(
    event_bus: &EventBus,
    agent_sessions: &Arc<tokio::sync::Mutex<HashMap<Uuid, AgentSession>>>,
    thread_id: Uuid,
    answer: &AnswerKind,
    actor: Option<MessageOrigin>,
) -> bool {
    if answer_resolves_without_resume(answer) {
        return false;
    }
    let has_live_subprocess = {
        let sessions = agent_sessions.lock().await;
        sessions
            .get(&thread_id)
            .map(|s| s.is_live() && s.is_running())
            .unwrap_or(false)
    };
    if has_live_subprocess {
        return false;
    }
    crate::engine::thread_events::emit_continuation_requested_or_log(
        event_bus,
        thread_id,
        ANSWERED_AFTER_IDLE_REASON,
        actor,
        "[CCQuestion] ContinuationRequested (resume after idle answer)",
    )
    .await;
    true
}

/// INVARIANT: Arm the run-loop resume signal on a *live* coding-agent subprocess so the turn
/// it continues after a question answer re-arms event emission. The answer is
/// delivered to CC via its PreToolUse hook (`notify_and_release_waiter`), not via
/// `msg_tx`, so it never reaches the `msg_rx` arm's `reset_per_turn_flags` — the
/// only place the run loop clears `emitted_terminal_event`. Setting
/// `question_resume_pending` lets the loop self-heal: it reads-and-clears the flag
/// on the per-event lock it already takes and, if the turn was terminal-armed,
/// resets the per-turn flags before matching CC's first post-answer event instead
/// of dropping it as a "post-terminal straggler".
///
/// Must run BEFORE `notify_and_release_waiter` so the flag is visible before CC
/// resumes. No-op for `AnswerKind::Canceled` (the thread is being torn down) and
/// for a dead/absent subprocess (that path spawns a fresh `--resume` turn via
/// `ensure_resume_after_answer`, whose new run loop starts with clean flags).
/// Returns whether a live subprocess was armed.
///
/// `AnswerKind::Superseded` DOES arm, which is why this guard is not
/// [`answer_resolves_without_resume`] like its three neighbours. A superseded
/// session is not being torn down. It wakes, finishes the turn it was in, and
/// reads the follow-up only after that. Its post-answer events need the same
/// re-arming a real answer's do.
///
/// `quiet_pick` is recorded as `quiet_answer_pending`. The turn then ends on
/// the pick's *quiet reply*, and an empty reply must not read as a failure.
async fn arm_question_resume_if_live(
    agent_sessions: &Arc<tokio::sync::Mutex<HashMap<Uuid, AgentSession>>>,
    thread_id: Uuid,
    answer: &AnswerKind,
    quiet_pick: Option<QuietPick>,
) -> bool {
    if matches!(answer, AnswerKind::Canceled) {
        return false;
    }
    let mut sessions = agent_sessions.lock().await;
    match sessions.get_mut(&thread_id) {
        Some(s) if s.is_live() && s.is_running() => {
            s.question_resume_pending = true;
            s.quiet_answer_pending = quiet_pick;
            true
        }
        _ => false,
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "agent_question_tests/common.rs"]
pub mod aq_test_helpers;

#[cfg(test)]
#[path = "agent_question_tests/tests.rs"]
mod aq_tests;
