use std::path::PathBuf;
use std::sync::Arc;

use lucidos_engine::engine::{self as kernel, LucidosEngine};
use uuid::Uuid;

pub fn start_spawn_dispatch(engine: &Arc<LucidosEngine>) {
    let (_dispatcher_handle, spawn_request_rx) =
        kernel::ports::agent_session::SpawnDispatcher::spawn(
            engine.pool().clone(),
            Arc::new(engine.event_bus.clone()),
        );
    start_spawn_request_consumer(engine, spawn_request_rx);
}

fn start_spawn_request_consumer(
    engine: &Arc<LucidosEngine>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<kernel::event_bus::SpawnRequest>,
) {
    let engine = engine.clone();
    tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let engine = engine.clone();
            tokio::spawn(async move {
                use kernel::event_bus::SpawnRequest;
                match req {
                    SpawnRequest::Continue {
                        thread_id,
                        event_id,
                    } => {
                        crate::log_legacy!(
                               "[SpawnConsumer] Continue thread={} event={} — invoking run_direct_agent (--resume + non-empty stdin placeholder)",
                               thread_id,
                               event_id
                           );

                        let (continue_actor, continue_reason, parked_attempt): (
                            Option<kernel::thread_events::MessageOrigin>,
                            Option<String>,
                            Option<uuid::Uuid>,
                        ) = match engine.event_store().get_event_by_id(event_id).await {
                            Ok(Some(row)) => {
                                let actor = row.payload.get("actor").and_then(|v| {
                                       match serde_json::from_value::<
                                           kernel::thread_events::MessageOrigin,
                                       >(v.clone())
                                       {
                                           Ok(o) => Some(o),
                                           Err(e) => {
                                               crate::log_legacy!(
                                                   "[SpawnConsumer] Continue event {} has malformed actor payload: {} — chip will fall back to engine",
                                                   event_id, e
                                               );
                                               None
                                           }
                                       }
                                   });
                                let reason = row
                                    .payload
                                    .get("reason")
                                    .and_then(|v| v.as_str())
                                    .map(String::from);
                                let parked_attempt = (reason.as_deref()
                                    == Some(
                                        kernel::continuation_reason::OWNER_ALLOWED_START_REASON,
                                    ))
                                .then(|| {
                                    kernel::thread_events::EventMeta::from_payload(&row.payload)
                                        .request_event_id
                                })
                                .flatten();
                                (actor, reason, parked_attempt)
                            }
                            Ok(None) => (None, None, None),
                            Err(e) => {
                                crate::log_legacy!(
                                       "[SpawnConsumer] Failed to load continue event {}: {} — chip will fall back to engine and the resume boundary will be skipped",
                                       event_id, e
                                   );
                                (None, None, None)
                            }
                        };

                        // INVARIANT: Check the owner's Stop before claiming or routing. A
                        // stopped thread takes no automatic turn and no live input.
                        if held_by_stop(&engine, thread_id, event_id).await {
                            return;
                        }

                        let is_lane_retry = continue_reason.as_deref()
                            == Some(kernel::continuation_reason::LANE_MODEL_RETRY_REASON);
                        let mut claim = loop {
                            let claim = if parked_attempt.is_some() {
                                engine.claim_thread_for_parked_start(thread_id).await
                            } else {
                                engine.claim_thread_for_spawn(thread_id, None).await
                            };
                            match claim {
                                Ok(Some(claim)) => break Ok(claim),
                                Err(e) => break Err(e),
                                // INVARIANT: A live run already took the thread. A parked
                                // start may only re-enter through the spawn gate.
                                Ok(None) if parked_attempt.is_some() => return,
                                // INVARIANT: A live run already works on the landing, and it
                                // reports its own end. The retry adds nothing to it.
                                Ok(None) if is_lane_retry => return,
                                Ok(None) => {
                                    // INVARIANT: Check the Stop before routing too. The claim
                                    // may have waited on a hold that passed to a live run.
                                    if held_by_stop(&engine, thread_id, event_id).await {
                                        return;
                                    }
                                    let input = engine
                                        .agent_host()
                                        .continue_input_for_reason(
                                            &engine,
                                            thread_id,
                                            continue_reason.as_deref(),
                                        )
                                        .await;
                                    let routed = engine
                                        .route_to_live_run(
                                            thread_id,
                                            kernel::AgentUserInput::continuation(input, event_id),
                                        )
                                        .await;
                                    if routed {
                                        crate::log_legacy!(
                                               "[SpawnConsumer] Continue thread={} event={} routed to the live run",
                                               thread_id,
                                               event_id
                                           );
                                        return;
                                    }
                                }
                            }
                        };

                        // INVARIANT: Check the Stop again once claimed. A Stop recorded while
                        // the claim waited on the prior session's teardown still holds it.
                        if claim.is_ok() && held_by_stop(&engine, thread_id, event_id).await {
                            return;
                        }

                        let parked_source = match parked_attempt {
                            Some(attempt_id) => kernel::undelivered_input::parked_start_source(
                                engine.pool(),
                                thread_id,
                                attempt_id,
                            )
                            .await
                            .map(Some),
                            None => Ok(None),
                        };
                        let input_reason = parked_source
                            .as_ref()
                            .ok()
                            .and_then(|source| source.as_ref())
                            .and_then(|source| source.reason.as_deref())
                            .or(continue_reason.as_deref());

                        // INVARIANT: Continue resumes the backend session with nonempty input.
                        // An `answered_after_idle` run carries its answer. Otherwise use the
                        // continue message unless unread input or the original review replaces it.
                        // Retry failed starts with the unread message and its images.
                        // The first read settles every input whose ID it carries.
                        let mut undelivered = match &parked_source {
                            Ok(Some(source)) => source.input.clone(),
                            Ok(None) => {
                                match kernel::undelivered_input::resume_input(
                                    engine.pool(),
                                    thread_id,
                                    input_reason,
                                )
                                .await
                                {
                                    Ok(input) => input,
                                    // INVARIANT: Start no run without the unread messages. The
                                    // lane's wait is still armed and asks again.
                                    Err(e) => {
                                        crate::log_legacy!(
                                            "[SpawnConsumer] Continue thread={} event={} starts nothing: unread messages could not be read: {}",
                                            thread_id,
                                            event_id,
                                            e
                                        );
                                        return;
                                    }
                                }
                            }
                            Err(_) => None,
                        };

                        if claim.is_ok()
                            && kernel::continuation_reason::continue_should_open_resume_exchange(
                                continue_reason.as_deref(),
                            )
                        {
                            engine
                                   .event_bus
                                   .emit_or_log(
                                       kernel::event_bus::BusEvent::Thread {
                                           thread_id,
                                           event: kernel::thread_events::ThreadEvent::ContinuationStarted {
                                               branch: String::new(),
                                               origin: None,
                                               reason: continue_reason.clone(),
                                               resumed_abort_id: None,
                                           },
                                           meta: kernel::thread_events::EventMeta {
                                               channel: Some(
                                                   kernel::thread_events::EventChannel::CODING_AGENT,
                                               ),
                                               actor: continue_actor.clone(),
                                               request_event_id: Some(event_id),
                                               ..kernel::thread_events::EventMeta::NONE
                                           },
                                       },
                                       "[SpawnConsumer] ContinuationStarted (continue)",
                                   )
                                   .await;
                        }

                        // INVARIANT: Re-attach an in-flight conflict-resolution duty.
                        // An interrupted merge leaves `MergeConflictDetected` unpaired.
                        // The next run must carry `conflict_change_id` and the merge worktree.
                        // Otherwise the pending apply never settles.
                        let conflict_duty =
                            resolve_continue_conflict_duty(&engine, thread_id, input_reason).await;
                        let conflict_claim = match conflict_duty.as_ref() {
                            Some((change, _)) => {
                                let claim = engine
                                       .claim_pending_change(change.id)
                                       .await
                                       .unwrap_or_else(|e| {
                                           crate::log_legacy!(
                                               "[SpawnConsumer] Could not claim change {} for its merge duty: {}",
                                               change.id,
                                               e
                                           );
                                           None
                                       });
                                if claim.is_none() {
                                    crate::log_legacy!(
                                           "[SpawnConsumer] Continue thread={} leaves the merge duty for change {} to the apply that holds it",
                                           thread_id,
                                           change.id
                                       );
                                }
                                claim
                            }
                            None => None,
                        };
                        let conflict_duty = conflict_duty.filter(|_| conflict_claim.is_some());
                        let conflict_worktree =
                            conflict_duty.as_ref().map(|(_, pair)| pair.clone());

                        let is_review =
                            crate::core::store::review::is_review_thread(engine.pool(), thread_id)
                                .await
                                .unwrap_or(false);
                        // INVARIANT: Review sub-threads use ephemeral per-session
                        // state across every driver, so no backend session survives
                        // a restart. Start fresh with the full original review prompt
                        // instead of passing a dead session id.
                        let resume_sid = if is_review {
                            None
                        } else {
                            kernel::session_queries::lookup_latest_cc_session_id(
                                engine.pool(),
                                thread_id,
                            )
                            .await
                        };
                        let request_id = uuid::Uuid::new_v4();
                        let cancel_token =
                            lucidos_engine::tokio_util::sync::CancellationToken::new();
                        let parked = parked_source.as_ref().ok().and_then(Option::as_ref);
                        let parked_model = parked.and_then(|source| source.model_override.clone());
                        let parked_reasoning_effort =
                            parked.and_then(|source| source.reasoning_effort_override.clone());
                        if is_lane_retry || (parked_attempt.is_some() && input_reason.is_some()) {
                            if let Some(input) = &mut undelivered {
                                let instruction = engine
                                    .agent_host()
                                    .continue_input_for_reason(&engine, thread_id, input_reason)
                                    .await;
                                if instruction
                                    != kernel::ports::agent_loop::CONTINUE_RESUME_USER_MESSAGE
                                {
                                    input.text = if input.text.is_empty() {
                                        instruction
                                    } else {
                                        format!("{instruction}\n\n{}", input.text)
                                    };
                                }
                            }
                        }
                        let carried_event_ids = undelivered
                            .as_ref()
                            .map_or(&[][..], |u| u.event_ids.as_slice());
                        let continue_images = undelivered
                            .as_ref()
                            .map(|u| engine.resolve_message_image_hashes(&u.image_hashes))
                            .unwrap_or(Ok(None));
                        let continue_input = if is_review {
                            match crate::core::store::review::review_prompt_text(
                                engine.pool(),
                                thread_id,
                            )
                            .await
                            .ok()
                            .flatten()
                            {
                                Some(prompt) => prompt,
                                None => match &undelivered {
                                    Some(u) => u.text.clone(),
                                    None => {
                                        engine
                                            .agent_host()
                                            .continue_retry_input(&engine, thread_id, input_reason)
                                            .await
                                    }
                                },
                            }
                        } else {
                            match &undelivered {
                                Some(u) => u.text.clone(),
                                None => {
                                    engine
                                        .agent_host()
                                        .continue_input_for_reason(&engine, thread_id, input_reason)
                                        .await
                                }
                            }
                        };
                        let mut result =
                            match (claim.as_mut(), continue_images.as_ref(), &parked_source) {
                                (_, _, Err(e)) => Err(e.to_string().into()),
                                (_, Err(e), _) => Err(e.to_string().into()),
                                (Err(e), _, _) => Err(e.to_string().into()),
                                (Ok(claim), Ok(images), Ok(_)) => {
                                    engine
                                        .agent_host()
                                        .run_direct_agent(
                                            &engine,
                                            claim,
                                            request_id,
                                            &continue_input,
                                            images.as_deref(),
                                            event_id,
                                            carried_event_ids,
                                            None,
                                            &cancel_token,
                                            conflict_claim.as_ref(),
                                            conflict_worktree.clone(),
                                            None,
                                            None,
                                            resume_sid,
                                            parked_model.clone(),
                                            parked_reasoning_effort.clone(),
                                            None,
                                        )
                                        .await
                                }
                            };

                        use kernel::continuation_reason::ContinueRecovery;
                        let mut retried = false;
                        let err_text = |r: &Result<_, Box<dyn std::error::Error + Send + Sync>>| {
                            r.as_ref().err().map(|e| e.to_string())
                        };

                        if kernel::continuation_reason::continue_recovery(
                            err_text(&result).as_deref(),
                            retried,
                        ) == ContinueRecovery::RetryFresh
                        {
                            crate::log_legacy!(
                                   "[SpawnConsumer] Stale resume on continuation thread={} — retrying with a fresh session",
                                   thread_id
                               );
                            retried = true;
                            let retry_text = match &undelivered {
                                Some(u) => {
                                    engine
                                        .agent_host()
                                        .resume_failed_input(&engine, thread_id, &u.text)
                                        .await
                                }
                                None => {
                                    engine
                                        .agent_host()
                                        .continue_retry_input(&engine, thread_id, input_reason)
                                        .await
                                }
                            };
                            result = match claim.as_mut() {
                                Err(e) => Err(e.to_string().into()),
                                Ok(claim) => engine
                                    .agent_host()
                                    .run_direct_agent(
                                        &engine,
                                        claim,
                                        request_id,
                                        &retry_text,
                                        continue_images
                                            .as_ref()
                                            .expect(
                                                "only a started session can request a fresh retry",
                                            )
                                            .as_deref(),
                                        event_id,
                                        carried_event_ids,
                                        None,
                                        &cancel_token,
                                        conflict_claim.as_ref(),
                                        conflict_worktree.clone(),
                                        None,
                                        None,
                                        None,
                                        parked_model.clone(),
                                        parked_reasoning_effort.clone(),
                                        None,
                                    )
                                    .await,
                            };
                        }

                        let final_err = err_text(&result);
                        let settle = matches!(
                            kernel::continuation_reason::continue_recovery(
                                final_err.as_deref(),
                                retried,
                            ),
                            ContinueRecovery::Settle
                        ) && !result.as_ref().is_err_and(|error| {
                            kernel::start_failure::awaits_owner(error.as_ref())
                        });
                        // INVARIANT: A turn this continuation owned says why it failed:
                        // a spawn refusal, or the CLI's own exit. Land that as
                        // the turn's failure while the claim still holds, so no
                        // new turn can start under it. A failed claim owned no
                        // turn, and another session may hold the thread. A run
                        // parked on the owner's card is waiting, not failed.
                        if let (true, Err(error), Ok(_)) = (settle, &result, &claim) {
                            kernel::failure_terminator::ensure_run_failure_terminator_emitted(
                                &engine.event_bus,
                                thread_id,
                                event_id,
                                Some(kernel::thread_events::EventChannel::CODING_AGENT),
                                error.as_ref(),
                            )
                            .await;
                        }
                        if let (true, Ok(_), Err(error)) = (is_lane_retry, &claim, &continue_images)
                        {
                            fail_unstarted_lane_turn(
                                &engine,
                                thread_id,
                                event_id,
                                &error.to_string(),
                            )
                            .await;
                        }
                        drop(claim);
                        if settle {
                            let e = final_err.as_deref().unwrap_or_default();
                            crate::log_legacy!(
                                "[SpawnConsumer] Continue thread={} event={} failed: {}",
                                thread_id,
                                event_id,
                                e
                            );
                            // INVARIANT: Fail-loud backstop for a re-attached duty:
                            // Without a terminal the user's apply hangs, including in a batch.
                            // Recheck the pairing first. The failed run might have closed it.
                            if let Some((change, wt)) = conflict_duty {
                                let still_open = engine
                                       .changes()
                                       .conflict_pairing_open(thread_id, change.id)
                                       .await
                                       .unwrap_or_else(|e| {
                                           crate::log_legacy!(
                                               "[SpawnConsumer] pairing re-check failed for change {}: {} — leaving duty as-is",
                                               change.id,
                                               e
                                           );
                                           false
                                       });
                                if still_open {
                                    close_stranded_conflict_duty(
                                        &engine,
                                        thread_id,
                                        &change,
                                        "continuation failed before settling the merge",
                                        Some(wt.0.as_path()),
                                    )
                                    .await;
                                }
                            }

                            // INVARIANT: Settle leftover `running` projections. The watchdog
                            // only sees live sessions, and the orphan sweep only runs at boot.
                            // The settlement rechecks status and skips a thread with a terminal.
                            // Attribute it to the triggering device. Use `StaleSettle` so
                            // recovery never treats it as a user-initiated switch.
                            // A newer run keeps the thread, so the settle writes nothing over it.
                            let settle_actor = continue_actor
                                .clone()
                                .unwrap_or_else(kernel::thread_events::MessageOrigin::system);
                            match kernel::ports::agent_session::settle_failed_continuation(
                                &engine,
                                thread_id,
                                settle_actor,
                                event_id,
                            )
                            .await
                            {
                                   Ok(true) => crate::log_legacy!(
                                       "[SpawnConsumer] Settled thread {} left `running` by a failed continuation",
                                       thread_id
                                   ),
                                   Ok(false) => {}
                                   Err(e) => crate::log_legacy!(
                                       "[SpawnConsumer] Failed to settle thread {} after a failed continuation: {}",
                                       thread_id,
                                       e
                                   ),
                               }
                        }
                        if let Ok(res) = result {
                            if !res.orphaned_injections.is_empty() {
                                engine
                                    .agent_host()
                                    .process_orphan_chain(
                                        &engine,
                                        thread_id,
                                        res.orphaned_injections,
                                    )
                                    .await;
                            }
                        }
                    }
                }
            });
        }
        crate::log_legacy!("[SpawnConsumer] channel closed — consumer exiting");
    });
}

/// INVARIANT: No run started, so no run tells the lane. An unreadable attachment stays
/// unreadable, so without this the lane would retry it for ever.
async fn fail_unstarted_lane_turn(
    engine: &LucidosEngine,
    thread_id: uuid::Uuid,
    event_id: uuid::Uuid,
    error: &str,
) {
    match engine
        .lane_duty_for_run(engine.repo_root(), thread_id, event_id)
        .await
    {
        Ok(Some(duty)) => engine.report_lane_thread_end(
            duty.batch_id,
            thread_id,
            kernel::ports::landing::LaneThreadEnd::of_unstarted_turn(error),
        ),
        Ok(None) => {}
        Err(e) => crate::log_legacy!(
            "[SpawnConsumer] could not find the lane batch of thread {}: {}",
            thread_id,
            e
        ),
    }
}

/// Settles a continuation over the owner's standing Stop. `true` means drop the request.
async fn held_by_stop(engine: &LucidosEngine, thread_id: Uuid, event_id: Uuid) -> bool {
    match kernel::ports::agent_session::settle_continuation_over_stop(
        engine.pool(),
        &engine.event_bus,
        thread_id,
    )
    .await
    {
        Ok(held) => {
            if held {
                crate::log_legacy!(
                    "[SpawnConsumer] Continue thread={} event={} dropped: the owner's Stop stands",
                    thread_id,
                    event_id
                );
            }
            held
        }
        Err(e) => {
            crate::log_legacy!(
                "[SpawnConsumer] Continue thread={} event={} dropped over a Stop, settle failed: {}",
                thread_id,
                event_id,
                e
            );
            true
        }
    }
}

/// INVARIANT: Only recovery can carry an open merge pairing. An answered
/// question must not let an unrelated turn merge the change without Apply.
/// Prefer the recorded temp worktree if it exists, then the branch worktree.
/// Close the duty when Git confirms absence. Leave it parked when Git cannot tell.
async fn resolve_continue_conflict_duty(
    engine: &LucidosEngine,
    thread_id: Uuid,
    continue_reason: Option<&str>,
) -> Option<(crate::core::changes::Change, (PathBuf, String))> {
    if !kernel::continuation_reason::continue_should_open_resume_exchange(continue_reason) {
        return None;
    }
    let change = match engine
        .changes()
        .pending_conflict_change_for_thread(thread_id)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(e) => {
            crate::log_legacy!(
                   "[SpawnConsumer] Continue thread={}: conflict-duty lookup failed: {} — resuming without re-attaching the merge",
                   thread_id,
                   e
               );
            return None;
        }
    };
    let recorded = match change.merge_worktree() {
        Some(merge) => {
            let p = PathBuf::from(&merge.path);
            if kernel::git_ops::is_live_worktree_at(&p).await {
                Some((p, merge.temp_branch.clone()))
            } else {
                None
            }
        }
        None => None,
    };
    let worktree = match recorded {
        Some(pair) => Some(pair),
        None => match kernel::git_ops::find_worktree_for_branch(
            std::path::Path::new(&change.repo_root),
            &change.branch_name,
        )
        .await
        {
            kernel::git_ops::WorktreeLookup::Found(p) => Some((p, change.branch_name.clone())),
            kernel::git_ops::WorktreeLookup::NotFound => None,
            // INVARIANT: Closing the duty runs `merge --abort`, `worktree remove
            // --force` and `branch -D` on the recorded temp pair, then
            // writes MergeResolutionCleared and ChangeApplyFailed. None of
            // that may ride on a probe that never ran. The duty stays
            // parked for the next boot instead.
            kernel::git_ops::WorktreeLookup::Unknown => {
                crate::log_legacy!(
                       "[SpawnConsumer] Continue thread={} could not locate the worktree for branch {} (git worktree list gave no answer); leaving the conflict duty parked",
                       thread_id,
                       change.branch_name
                   );
                return None;
            }
        },
    };
    match worktree {
        Some(pair) => {
            crate::log_legacy!(
                   "[SpawnConsumer] Continue thread={} re-attaching conflict resolution for change {} (branch {})",
                   thread_id,
                   change.id,
                   change.branch_name
               );
            Some((change, pair))
        }
        None => {
            close_stranded_conflict_duty(
                engine,
                thread_id,
                &change,
                "merge worktree no longer exists",
                None,
            )
            .await;
            None
        }
    }
}

async fn close_stranded_conflict_duty(
    engine: &LucidosEngine,
    thread_id: Uuid,
    change: &crate::core::changes::Change,
    why: &str,
    merge_worktree: Option<&std::path::Path>,
) {
    crate::log_legacy!(
           "[SpawnConsumer] Closing stranded conflict resolution for change {} ({}) — emitting the failure the hand-off deferred",
           change.id,
           why
       );
    let temp_pair = change.merge_worktree();
    if let Some(wt) = merge_worktree.filter(|wt| {
        temp_pair
            .as_ref()
            .is_none_or(|m| std::path::Path::new(&m.path) != *wt)
    }) {
        let _ = kernel::git_ops::git_cmd(&["merge", "--abort"], wt).await;
    }
    // INVARIANT: Clear Tier-3 temp state before `MergeResolutionCleared`.
    // Startup cleanup needs the merge columns to find the temp worktree and branch.
    if let Some(merge) = temp_pair {
        let repo = std::path::PathBuf::from(&change.repo_root);
        if let Err(e) = kernel::git_ops::clear_temp_merge_state(
            &repo,
            std::path::Path::new(&merge.path),
            &merge.temp_branch,
            &change.branch_name,
            "[SpawnConsumer]",
        )
        .await
        {
            log_legacy!(
                   "[SpawnConsumer] Temp merge state for change {} needs manual cleanup ({}): the merge columns are cleared below, so nothing points at it any more",
                   change.id,
                   e
               );
        }
    }
    let actor = engine.pending_apply_actors.take(change.id);
    let tid = change.thread_id.unwrap_or(thread_id);
    engine
        .emit_merge_resolution_cleared(
            tid,
            change.id,
            "[SpawnConsumer] MergeResolutionCleared (stranded duty)",
        )
        .await;
    engine.emit_apply_failed(
           tid,
           change.id,
           "Conflict resolution could not resume after recovery, so Lucidos stopped the merge. The change is still pending; try applying again.",
           actor,
           None,
       )
       .await;
}

#[cfg(test)]
#[path = "spawn_request_consumer_tests.rs"]
mod tests;
