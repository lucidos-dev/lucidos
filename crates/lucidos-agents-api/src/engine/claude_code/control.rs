use super::*;
use crate::engine::agent_recovery::orphaned_branch_work::OrphanedBranchWorkExt;
use crate::engine::agent_recovery::recovery::AgentRecoveryExt;
use crate::engine::agent_session::background_task::BackgroundTaskExt;
use crate::engine::agent_session::spawn_claim::SpawnClaimExt;
use crate::engine::CcCommandsResult;

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum RungPick {
    SetModel {
        model: String,
        #[serde(default)]
        effort: Option<String>,
    },
    SetReasoningEffort {
        effort: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RungPickOutcome {
    Recorded,
    TurnRunning,
}

const IDLE_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
const IDLE_EXIT_POLL: std::time::Duration = std::time::Duration::from_millis(250);

fn turn_open(status: crate::engine::thread_lifecycle::ThreadStatus) -> bool {
    use crate::engine::thread_lifecycle::ThreadStatus;
    matches!(
        status,
        ThreadStatus::Running | ThreadStatus::WaitingForUserAnswer | ThreadStatus::Paused
    )
}

pub(crate) fn rung_locked(
    status: crate::engine::thread_lifecycle::ThreadStatus,
    session: Option<&crate::engine::AgentSession>,
) -> bool {
    turn_open(status) || session.is_some_and(|s| s.is_live() && !s.keep_alive)
}

/// INVARIANT: A live process a pick waits on before it refuses. The client frees the
/// rung at the turn's Result, but the run loop still finishes the turn and
/// then runs the idle exit. Only that exit may end the process: it keeps it
/// for an input the agent still owes. An apply holds the process, so no exit
/// comes.
pub(crate) fn awaits_idle_exit(session: &crate::engine::AgentSession) -> bool {
    session.is_live() && !session.keep_alive && session.change_claim.is_none()
}

pub(crate) fn stop_every_session(
    sessions: &mut HashMap<Uuid, crate::engine::AgentSession>,
    reason: StopReason,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if sessions.is_empty() {
        return Err("No Claude Code process is running".into());
    }
    let mut refusal = None;
    let mut stopped_any = false;
    for session in sessions.values_mut() {
        if let Some(why) = stop_refusal(session) {
            refusal = Some(why);
            continue;
        }
        session.pending_stop = Some(reason);
        session.stop.notify_one();
        stopped_any = true;
    }
    match refusal {
        Some(why) if !stopped_any => Err(why.into()),
        _ => Ok(()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InterruptRoute {
    Interrupt,
    AlreadyWaiting,
    NoLoop,
}

pub(crate) fn interrupt_route(session: &crate::engine::AgentSession) -> InterruptRoute {
    if matches!(session.phase, crate::engine::SessionPhase::Applying) {
        return InterruptRoute::AlreadyWaiting;
    }
    if session.is_in_flight() {
        InterruptRoute::Interrupt
    } else if session.is_waiting {
        InterruptRoute::AlreadyWaiting
    } else {
        InterruptRoute::NoLoop
    }
}

#[easy_ext::ext(ControlExt)]
pub(crate) impl LucidosEngine {
    async fn stop_agent(
        self: &Arc<Self>,
        reason: StopReason,
        thread_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let reserved = match thread_id {
            Some(tid) => match self.agent_sessions.lock().await.get_mut(&tid) {
                Some(session) => {
                    if let Some(refusal) = stop_refusal(session) {
                        return Err(refusal.into());
                    }
                    session.pending_stop = Some(reason);
                    Some(session.stop.clone())
                }
                None => None,
            },
            None => None,
        };

        if let Some(tid) = thread_id.filter(|_| reason.abandons_background_tasks()) {
            self.abandon_background_tasks(tid, &format!("{reason:?}"))
                .await;
        }

        if let Some(tid) = thread_id {
            if let Some(stop) = reserved {
                stop.notify_one();
                Ok(())
            } else {
                if self.cancel_thread(tid, actor.clone()) {
                    return Ok(());
                }
                let discard = matches!(reason, StopReason::Discard);
                let stale_result = self
                    .end_stale_waiting_session(tid, discard, actor.clone())
                    .await;
                let settled = self
                    .settle_unclaimed_running_thread(tid, actor, SettleTerminal::StuckProjection)
                    .await?;
                if settled {
                    Ok(())
                } else {
                    stale_result
                }
            }
        } else {
            stop_every_session(&mut *self.agent_sessions.lock().await, reason)
        }
    }

    async fn pending_stop_reason(&self, thread_id: Uuid) -> Option<StopReason> {
        self.agent_sessions
            .lock()
            .await
            .get(&thread_id)
            .and_then(|s| s.pending_stop)
    }

    async fn question_flushes(
        &self,
        thread_id: Uuid,
    ) -> Option<std::sync::Arc<crate::engine::question_flushes::QuestionFlushes>> {
        self.agent_sessions
            .lock()
            .await
            .get(&thread_id)
            .map(|s| s.question_flushes.clone())
    }

    async fn take_session_cancel_actor(&self, thread_id: Uuid) -> Option<MessageOrigin> {
        self.agent_sessions
            .lock()
            .await
            .get_mut(&thread_id)
            .and_then(|s| s.cancel_actor.take())
    }

    async fn take_session_redirect_cause(
        &self,
        thread_id: Uuid,
    ) -> Option<crate::engine::thread_events::CancelCause> {
        self.agent_sessions
            .lock()
            .await
            .get_mut(&thread_id)
            .and_then(|s| s.redirect_cause.take())
    }

    async fn interrupt_agent(
        &self,
        thread_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
        terminal: SettleTerminal,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let mut guard = self.agent_sessions.lock().await;

        if let Some(tid) = thread_id {
            if let Some(session) = guard
                .get_mut(&tid)
                .filter(|s| interrupt_route(s) != InterruptRoute::NoLoop)
            {
                if interrupt_route(session) == InterruptRoute::AlreadyWaiting {
                    return Err(SESSION_ALREADY_WAITING.into());
                }
                // INVARIANT: Record who clicked Cancel BEFORE the signal so the interrupt
                // arm, or the canceled startup, can stamp `ResponseCanceled.actor`
                // with the originating device (the popover's Device row).
                session.cancel_actor = actor;
                session.interrupt_or_cancel_startup();
                Ok(true)
            } else {
                drop(guard);
                if self.cancel_thread(tid, actor.clone()) {
                    return Ok(true);
                }
                let terminal = match terminal {
                    SettleTerminal::StuckProjection => SettleTerminal::UserStop,
                    terminal => terminal,
                };
                let settled = self
                    .settle_unclaimed_running_thread(tid, actor.clone(), terminal)
                    .await?;
                if settled && terminal == SettleTerminal::CanceledQuestion {
                    self.withhold_stopped_work(tid, actor).await;
                }
                Ok(settled)
            }
        } else {
            if guard.is_empty() {
                return Err("No Claude Code process is running".into());
            }
            let mut any = false;
            for session in guard.values() {
                if interrupt_route(session) == InterruptRoute::Interrupt {
                    session.interrupt_or_cancel_startup();
                    any = true;
                }
            }
            Ok(any)
        }
    }

    async fn stop_turn_for_hold(&self, thread_id: Uuid, actor: Option<MessageOrigin>) -> bool {
        let mut guard = self.agent_sessions.lock().await;
        if let Some(session) = guard
            .get_mut(&thread_id)
            .filter(|s| interrupt_route(s) == InterruptRoute::Interrupt)
        {
            session.cancel_actor = actor;
            session.redirect_cause = Some(crate::engine::thread_events::CancelCause::Hold);
            session.interrupt_or_cancel_startup();
            return true;
        }
        drop(guard);
        self.cancel_thread_for_hold(thread_id, actor)
    }

    async fn record_rung_pick(
        &self,
        thread_id: Uuid,
        pick: RungPick,
        actor: Option<MessageOrigin>,
    ) -> Result<RungPickOutcome, Box<dyn std::error::Error + Send + Sync>> {
        let coding_agent = self.thread_coding_agent(thread_id).await?;
        let deadline = tokio::time::Instant::now() + IDLE_EXIT_WAIT;
        let sessions = loop {
            let status: Option<String> =
                sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
                    .bind(thread_id)
                    .fetch_optional(self.pool())
                    .await?;
            let status = crate::engine::thread_lifecycle::ThreadStatus::parse(
                status.as_deref().unwrap_or_default(),
            );
            let sessions = self.agent_sessions.lock().await;
            let exiting = sessions
                .get(&thread_id)
                .filter(|s| awaits_idle_exit(s))
                .map(|s| s.idle_notify.clone());
            let parked = matches!(
                status,
                crate::engine::thread_lifecycle::ThreadStatus::WaitingForUserAnswer
                    | crate::engine::thread_lifecycle::ThreadStatus::Paused
            );
            match exiting {
                Some(idle_notify) if !parked && tokio::time::Instant::now() < deadline => {
                    let woken = idle_notify.notified();
                    drop(sessions);
                    _ = tokio::time::timeout(IDLE_EXIT_POLL, woken).await;
                }
                _ if rung_locked(status, sessions.get(&thread_id)) => {
                    return Ok(RungPickOutcome::TurnRunning);
                }
                _ => break sessions,
            }
        };
        let (model, reasoning_effort) = match pick {
            RungPick::SetModel { model, effort } => (Some(model), effort),
            RungPick::SetReasoningEffort { effort } => (None, Some(effort)),
        };
        self.event_bus
            .emit(crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: crate::engine::thread_events::ThreadEvent::CodingAgentSettingsChanged {
                    model,
                    reasoning_effort,
                    coding_agent,
                    cc_session_id: None,
                    claude_config_dir: None,
                    claude_config_dir_explicit: None,
                },
                meta: crate::engine::thread_events::EventMeta {
                    channel: Some(crate::engine::thread_events::EventChannel::ClaudeCode),
                    actor,
                    ..crate::engine::thread_events::EventMeta::NONE
                },
            })
            .await?;
        drop(sessions);
        Ok(RungPickOutcome::Recorded)
    }

    async fn cc_categorized_commands(
        &self,
        thread_id: Uuid,
        agent_id: &crate::runtime::AgentId,
    ) -> CcCommandsResult {
        let guard = self.agent_sessions.lock().await;
        if let Some(s) = guard.get(&thread_id) {
            let has_active = s.is_live();
            let mut info = s.to_commands_info();
            let session_pair = (has_active && !s.keep_alive)
                .then(|| (s.current_model.clone(), s.current_reasoning_effort.clone()));
            let repo_key = s
                .repo_root
                .as_ref()
                .map(|r| r.to_string_lossy().to_string());
            drop(guard);
            if info.builtin_commands.is_empty() && info.skill_commands.is_empty() {
                if let Some(repo_key) = repo_key {
                    let cached = {
                        let cache = self.cc_commands_cache.read().await;
                        lookup_repo_commands_in_cache(&cache, &repo_key, agent_id)
                    };
                    if !cached.builtin_commands.is_empty() || !cached.skill_commands.is_empty() {
                        info = cached;
                    } else if let Some(discovered) = self
                        .agent_registry
                        .discover_repo_commands(agent_id, Path::new(&repo_key))
                    {
                        info = discovered;
                    }
                }
            }
            let (model, effort) = match session_pair {
                Some(pair) => pair,
                None => self.cc_thread_settings(thread_id).await,
            };
            return CcCommandsResult {
                info,
                has_active_session: has_active,
                current_model: model,
                current_reasoning_effort: effort,
            };
        }
        drop(guard);
        let repo_root: Option<String> = sqlx::query_scalar(
            "SELECT repo_root FROM changes WHERE thread_id = $1 \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(thread_id)
        .fetch_optional(self.pool())
        .await
        .map_err(|e| {
            log_legacy!(
                "[ClaudeCode] Failed to look up repo_root for {}: {}",
                thread_id,
                e
            );
            e
        })
        .ok()
        .flatten();
        let info = if let Some(repo_key) = repo_root {
            let cached = {
                let cache = self.cc_commands_cache.read().await;
                lookup_repo_commands_in_cache(&cache, &repo_key, agent_id)
            };
            if !cached.builtin_commands.is_empty() || !cached.skill_commands.is_empty() {
                cached
            } else {
                self.agent_registry
                    .discover_repo_commands(agent_id, Path::new(&repo_key))
                    .unwrap_or_default()
            }
        } else {
            // INVARIANT: Thread has no recorded repo (no `changes` row yet) — return
            // empty rather than leaking another repo's skills.
            CcCommandsInfo::default()
        };
        let (model, effort) = self.cc_thread_settings(thread_id).await;
        CcCommandsResult {
            info,
            has_active_session: false,
            current_model: model,
            current_reasoning_effort: effort,
        }
    }

    async fn cc_commands_for_repo(
        &self,
        repo_path: &Path,
        agent_id: &crate::runtime::AgentId,
    ) -> CcCommandsResult {
        let cached = {
            let cache = self.cc_commands_cache.read().await;
            lookup_repo_commands_in_cache(&cache, &repo_path.to_string_lossy(), agent_id)
        };
        let info = if !cached.builtin_commands.is_empty() || !cached.skill_commands.is_empty() {
            cached
        } else {
            self.agent_registry
                .discover_repo_commands(agent_id, repo_path)
                .unwrap_or_default()
        };
        CcCommandsResult {
            info,
            has_active_session: false,
            current_model: None,
            current_reasoning_effort: None,
        }
    }
}
