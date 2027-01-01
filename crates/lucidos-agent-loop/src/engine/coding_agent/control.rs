use super::*;
use crate::engine::agent_recovery::orphaned_branch_work::OrphanedBranchWorkExt;
use crate::engine::agent_recovery::recovery::AgentRecoveryExt;
pub use crate::engine::ports::agent_loop::{RungPick, RungPickOutcome};
use crate::engine::ports::agent_session::settle_unclaimed_running_thread;
use crate::engine::CcCommandsResult;

pub fn turn_open(status: crate::engine::thread_lifecycle::ThreadStatus) -> bool {
    use crate::engine::thread_lifecycle::ThreadStatus;
    matches!(
        status,
        ThreadStatus::Running | ThreadStatus::WaitingForUserAnswer | ThreadStatus::Paused
    )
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
                    session.cancel_actor = actor.clone();
                    Some(session.stop.clone())
                }
                None => None,
            },
            None => None,
        };

        if let Some(tid) = thread_id.filter(|_| reason.abandons_background_tasks()) {
            self.agent_host()
                .abandon_background_tasks(self, tid, &format!("{reason:?}"))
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
                let settled = settle_unclaimed_running_thread(
                    self,
                    tid,
                    actor,
                    SettleTerminal::StuckProjection,
                )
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
                let settled =
                    settle_unclaimed_running_thread(self, tid, actor.clone(), terminal).await?;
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
        let _pick = self.turn_start_gate.picks.lock().await;
        let _hold = self.turn_start_gate.hold(thread_id).await;
        let (model, reasoning_effort) = match pick {
            RungPick::SetModel { model, effort } => (Some(model), effort),
            RungPick::SetReasoningEffort { effort } => (None, Some(effort)),
        };
        let picked_model = model.clone();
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
                    channel: Some(crate::engine::thread_events::EventChannel::CODING_AGENT),
                    actor: actor.clone(),
                    ..crate::engine::thread_events::EventMeta::NONE
                },
            })
            .await?;
        if let Some(new_model) = picked_model.as_deref() {
            if let Some(sessions) = self.agent_session_port() {
                sessions
                    .retire_open_metered_billing_card(self, thread_id, new_model, actor)
                    .await?;
            }
        }
        let snapshot = self.cc_settings_snapshot(thread_id).await;
        let options = self
            .agent_registry()
            .model_options(&coding_agent.agent_id());
        let mut sessions = self.agent_sessions.lock().await;
        if let Some(session) = sessions
            .get_mut(&thread_id)
            .filter(|s| s.is_live() && !s.keep_alive)
        {
            let running = (
                session.current_model.clone(),
                session.current_reasoning_effort.clone(),
            );
            session.respawn_for_rung_change = snapshot
                .pending_against_options(&running, &options)
                .is_some();
        }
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
            let starting = session_pair.is_some() && s.is_starting();
            let repo_key = s
                .repo_root
                .as_ref()
                .map(|r| r.to_string_lossy().to_string());
            drop(guard);
            if info.builtin_commands.is_empty() && info.skill_commands.is_empty() {
                if let Some(repo_key) = repo_key {
                    info = self
                        .cached_or_discovered_commands(Path::new(&repo_key), agent_id)
                        .await;
                }
            }
            let ((model, effort), (pending_model, pending_effort)) =
                resolve_commands_pair(self, thread_id, agent_id, session_pair, starting).await;
            return CcCommandsResult {
                info,
                has_active_session: has_active,
                current_model: model,
                current_reasoning_effort: effort,
                pending_model,
                pending_reasoning_effort: pending_effort,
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
                "[CodingAgent] Failed to look up repo_root for {}: {}",
                thread_id,
                e
            );
            e
        })
        .ok()
        .flatten();
        let info = if let Some(repo_key) = repo_root {
            self.cached_or_discovered_commands(Path::new(&repo_key), agent_id)
                .await
        } else {
            // INVARIANT: Thread has no recorded repo (no `changes` row yet) — return
            // empty rather than leaking another repo's skills.
            CcCommandsInfo::default()
        };
        let ((model, effort), (pending_model, pending_effort)) =
            resolve_commands_pair(self, thread_id, agent_id, None, false).await;
        CcCommandsResult {
            info,
            has_active_session: false,
            current_model: model,
            current_reasoning_effort: effort,
            pending_model,
            pending_reasoning_effort: pending_effort,
        }
    }

    async fn cc_commands_for_repo(
        &self,
        repo_path: &Path,
        agent_id: &crate::runtime::AgentId,
    ) -> CcCommandsResult {
        CcCommandsResult {
            info: self
                .cached_or_discovered_commands(repo_path, agent_id)
                .await,
            has_active_session: false,
            current_model: None,
            current_reasoning_effort: None,
            pending_model: None,
            pending_reasoning_effort: None,
        }
    }

    async fn cached_or_discovered_commands(
        &self,
        repo_path: &Path,
        agent_id: &crate::runtime::AgentId,
    ) -> CcCommandsInfo {
        let cached = {
            let cache = self.cc_commands_cache.read().await;
            lookup_repo_commands_in_cache(&cache, &repo_path.to_string_lossy(), agent_id)
        };
        if !cached.builtin_commands.is_empty() || !cached.skill_commands.is_empty() {
            return cached;
        }

        let registry = self.agent_registry.clone();
        let root = repo_path.to_path_buf();
        let agent = agent_id.clone();
        match tokio::task::spawn_blocking(move || registry.discover_repo_commands(&agent, &root))
            .await
        {
            Ok(info) => info.unwrap_or_default(),
            Err(e) => {
                log_legacy!(
                    "[CodingAgent] Failed to discover commands for {} in {}: {}",
                    agent_id.as_str(),
                    repo_path.display(),
                    e
                );
                CcCommandsInfo::default()
            }
        }
    }
}

async fn resolve_commands_pair(
    engine: &LucidosEngine,
    thread_id: Uuid,
    agent_id: &crate::runtime::AgentId,
    session_pair: Option<(Option<String>, Option<String>)>,
    session_starting: bool,
) -> (
    (Option<String>, Option<String>),
    (Option<String>, Option<String>),
) {
    let snapshot = engine.cc_settings_snapshot(thread_id).await;
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(engine.pool())
            .await
            .ok()
            .flatten();
    let status =
        crate::engine::thread_lifecycle::ThreadStatus::parse(status.as_deref().unwrap_or_default());
    // INVARIANT: A starting session runs its claimed rung before the turn projects
    // as open, so the commands route reports that rung from the claim onward.
    if session_starting || turn_open(status) {
        let running = session_pair.unwrap_or_else(|| snapshot.applied.clone());
        let options = engine.agent_registry().model_options(agent_id);
        let pending = snapshot
            .pending_against_options(&running, &options)
            .unwrap_or((None, None));
        (running, pending)
    } else {
        (snapshot.desired, (None, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cc_categorized_commands_offloads_repo_discovery_and_keeps_order() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (pool, db) = crate::test_support::setup_test_db().await;
            let (engine, workspace) = lucidos_engine::test_support::boot_mock_engine(&db).await;
            let repo = workspace.path();
            for file in [
                ".agents/commands/zebra.md",
                ".agents/commands/alpha.md",
                ".claude/commands/alpha.md",
                ".claude/skills/example/SKILL.md",
            ] {
                let path = repo.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "# Example").unwrap();
            }
            let agent = crate::runtime::CodingAgent::Codex.agent_id();
            let (release, hold) = tokio::sync::oneshot::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || hold.blocking_recv());
            let (queued, info) = {
                let mut commands = std::pin::pin!(engine.cc_commands_for_repo(repo, &agent));
                let queued = futures::poll!(&mut commands).is_pending();
                release.send(()).unwrap();
                blocker.await.unwrap().unwrap();
                (queued, commands.await.info)
            };
            drop(engine);
            pool.close().await;
            crate::test_support::teardown_test_db(&db).await;
            assert!(queued, "command discovery must wait for the blocking pool");
            assert_eq!(info.builtin_commands, ["alpha", "zebra"]);
            assert_eq!(info.skill_commands, ["example"]);
        });
    }
}
