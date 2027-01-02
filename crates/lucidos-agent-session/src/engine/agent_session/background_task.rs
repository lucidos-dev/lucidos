use std::path::PathBuf;

use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::engine::bash_background::{BackgroundBashRegistry, CompletionDelivery, TaskSpec};
use crate::engine::event_bus::{BusEvent, EmittedEvent, LagReplay, ReplayScope};
use crate::engine::event_wait::{OwnerTurn, StoppedTask};
use crate::engine::permission::standing_deny::CommandKind;
pub use crate::engine::ports::agent_session::{AgentWaitAnswer, BackgroundTaskStart};
use crate::engine::thread_events::MessageOrigin;
use crate::engine::LucidosEngine;

pub(crate) const AGENT_BG_MAX_TIMEOUT_SECS: u64 = 14_400;

pub(crate) const AGENT_BG_DEFAULT_TIMEOUT_SECS: u64 = 3_600;

fn agent_task_timeout_secs(asked: Option<u64>) -> u64 {
    asked
        .unwrap_or(AGENT_BG_DEFAULT_TIMEOUT_SECS)
        .clamp(1, AGENT_BG_MAX_TIMEOUT_SECS)
}

fn background_floor_refusal(found: crate::engine::command_guard::Catastrophe) -> String {
    use crate::engine::command_guard::Catastrophe;
    use crate::engine::thread_events::may_delete_note;
    match found {
        Catastrophe::Proven(reason) => format!("Refused: the command is {reason}."),
        Catastrophe::MayDelete(target) => format!(
            "Refused: {} Run it in the foreground instead, where the owner can allow it once \
             after reviewing it.",
            may_delete_note(&target)
        ),
    }
}

pub(crate) const AGENT_WAIT_MAX_SECS: u64 = 230;

#[derive(Debug, PartialEq, Eq)]
enum Settled {
    Watched,
    Unwatched,
    AlreadyFinished,
}

fn settle_start(task_id: &str, covered: &[String], still_running: bool) -> Settled {
    if covered.iter().any(|id| id == task_id) {
        Settled::Watched
    } else if still_running {
        Settled::Unwatched
    } else {
        Settled::AlreadyFinished
    }
}

fn agent_wait_secs(max_secs: Option<u64>) -> u64 {
    max_secs
        .unwrap_or(AGENT_WAIT_MAX_SECS)
        .min(AGENT_WAIT_MAX_SECS)
}

pub(crate) fn stopped_message(stopped: &StoppedTask) -> String {
    let mut message = format!(
        "Stopped background task {} ({}). Its completion will not re-open this thread.",
        stopped.task_id, stopped.label
    );
    message.push_str(&ended_waits_note(&stopped.ended_with_others));
    message
}

pub(crate) use crate::engine::ports::agent_session::ended_waits_note;

async fn kill_threads_tasks(registry: &BackgroundBashRegistry, thread_id: Uuid, why: &str) {
    let killed = registry.kill_for_thread(thread_id).await;
    if killed > 0 {
        crate::log_legacy!(
            "[BackgroundTask] {why} killed {killed} background task(s) of thread {thread_id}"
        );
    }
}

pub const WORK_ENDING_EVENT_TYPES: [&str; 2] = ["ThreadArchived", "ThreadDiscarded"];

pub async fn reap_ended_work(
    received: Result<EmittedEvent, RecvError>,
    replay: &mut LagReplay,
    registry: &BackgroundBashRegistry,
    pool: &sqlx::PgPool,
) -> bool {
    let Some(frames) = replay.read(received, pool).await else {
        return false;
    };
    for emitted in frames {
        if let BusEvent::Thread {
            thread_id, event, ..
        } = &emitted.typed
        {
            if ends_the_threads_work(event) {
                kill_threads_tasks(registry, *thread_id, event.event_type()).await;
            }
        }
    }
    true
}

fn ends_the_threads_work(event: &crate::engine::thread_events::ThreadEvent) -> bool {
    use crate::engine::thread_events::ThreadEvent;
    matches!(
        event,
        ThreadEvent::ThreadArchived | ThreadEvent::ThreadDiscarded { .. }
    )
}

pub fn start_background_task_reaper(engine: &std::sync::Arc<LucidosEngine>) {
    engine.start_background_task_reaper();
}

#[easy_ext::ext(BackgroundTaskExt)]
pub(crate) impl LucidosEngine {
    async fn start_background_task_for_agent(
        &self,
        thread_id: Uuid,
        command: &str,
        description: Option<&str>,
        timeout_secs: Option<u64>,
        delivery: CompletionDelivery,
    ) -> Result<BackgroundTaskStart, String> {
        let command = command.trim();
        if command.is_empty() {
            return Err("A background task needs a command.".to_string());
        }
        let cwd = self.agent_worktree(thread_id).await?;
        let guard = self.guard_service().ok_or_else(|| {
            "Refused: the command guard is unavailable. The command was not run.".to_string()
        })?;
        if let Some(reason) = guard.coding_agent_temp_refusal(command, &cwd).await {
            return Err(reason);
        }
        if let Some(found) = guard.catastrophic_reason_for_command(command) {
            return Err(background_floor_refusal(found));
        }
        if let Some(refusal) = guard
            .standing_deny_refusal_for(CommandKind::Shell, command)
            .await
        {
            return Err(refusal);
        }
        if guard.command_reads_secret(command).await {
            return Err("Refused: background tasks cannot read Lucidos secrets.".to_string());
        }
        let timeout_secs = agent_task_timeout_secs(timeout_secs);

        let sandbox = crate::runtime::agent_sandbox::Sandbox::for_thread(
            self.pool(),
            self.workspace_path(),
            &cwd,
            thread_id,
        )
        .await
        .map_err(|e| e.to_string())?
        .for_worktree(self.workspace_path(), &cwd);
        let sandbox = crate::runtime::docker_relay::for_thread(sandbox, thread_id);
        crate::runtime::compile_server::ensure(self.pool(), &sandbox, self.workspace_path()).await;
        let env_vars = self
            .build_agent_task_env_vars(thread_id, &cwd, &sandbox)
            .await?;
        let spec = TaskSpec {
            timeout_secs,
            description,
            delivery,
            inherited: crate::core::InheritedSecrets::Keep,
        };
        let (task_id, _started_at) = self
            .tool_registry_port()
            .expect("ToolRegistryPort is not registered on LucidosEngine")
            .start_background_task(self, &sandbox, thread_id, command, &cwd, &env_vars, spec)
            .await?;
        if delivery == CompletionDelivery::Poll {
            return Ok(BackgroundTaskStart::Polled {
                task_id,
                timeout_secs,
            });
        }

        let covered = self
            .arm_wait_for_running_background_tasks(thread_id, OwnerTurn::Running)
            .await;
        let still_running = self.bash_background.is_running(&task_id).await;
        match settle_start(&task_id, &covered, still_running) {
            Settled::Watched => Ok(BackgroundTaskStart::Watched {
                task_id,
                timeout_secs,
            }),
            Settled::Unwatched => Ok(BackgroundTaskStart::Unwatched {
                task_id,
                timeout_secs,
            }),
            Settled::AlreadyFinished => {
                let output = self
                    .background_task_output_for_agent(thread_id, &task_id)
                    .await?;
                Ok(BackgroundTaskStart::Finished { task_id, output })
            }
        }
    }

    async fn agent_worktree(&self, thread_id: Uuid) -> Result<PathBuf, String> {
        let sessions = self.agent_sessions.lock().await;
        sessions
            .get(&thread_id)
            .and_then(|s| s.worktree_path.clone())
            .ok_or_else(|| {
                "This thread has no live coding-agent session with a worktree, so there is \
                 nowhere to run a background task. Run it in the foreground instead."
                    .to_string()
            })
    }

    async fn background_task_output_for_agent(
        &self,
        thread_id: Uuid,
        task_id: &str,
    ) -> Result<String, String> {
        self.refuse_another_threads_task(thread_id, task_id).await?;
        self.tool_registry_port()
            .expect("ToolRegistryPort is not registered on LucidosEngine")
            .execute_bash_output_tool(self, &serde_json::json!({ "task_id": task_id }), thread_id)
            .await
    }

    async fn background_task_wait_for_agent(
        &self,
        thread_id: Uuid,
        task_id: &str,
        max_secs: Option<u64>,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentWaitAnswer, String> {
        const BACKGROUND_WAIT_STEP_GRACE: std::time::Duration =
            std::time::Duration::from_millis(500);

        self.refuse_another_threads_task(thread_id, task_id).await?;
        let wait_secs = agent_wait_secs(max_secs);
        let wait_budget = std::time::Duration::from_secs(wait_secs);
        let wait_started = tokio::time::Instant::now();
        let (_wait_guard, duplicate_in_turn) = if wait_secs == 0 {
            (None, false)
        } else {
            let wait_gate = {
                let sessions = self.agent_sessions.lock().await;
                sessions
                    .get(&thread_id)
                    .map(|s| s.background_wait_gate.clone())
            };
            match wait_gate {
                Some(gate) => match gate
                    .enter_wait_or_await_step(BACKGROUND_WAIT_STEP_GRACE.min(wait_budget))
                    .await
                {
                    Some(guard) => (Some(guard), false),
                    None => (None, true),
                },
                None => (None, false),
            }
        };
        let remaining_wait = wait_budget.saturating_sub(wait_started.elapsed());
        let waiting = self.child_reports_waiting(thread_id).await;
        let tools = self
            .tool_registry_port()
            .expect("ToolRegistryPort is not registered on LucidosEngine");
        let output = if duplicate_in_turn || remaining_wait.is_zero() {
            tools
                .drain_background_output(self, task_id, std::time::Duration::ZERO, thread_id)
                .await
        } else {
            let wait = remaining_wait;
            match waiting.clone() {
                Some(mut waiting) => {
                    let report_arrived = async {
                        if waiting.wait_for(|n| *n > 0).await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    };
                    tokio::select! {
                        biased;
                        output = tools.drain_background_output(self, task_id, wait, thread_id) => output,
                        () = report_arrived => {
                            tools
                                .drain_background_output(self, task_id, std::time::Duration::ZERO, thread_id)
                                .await
                        }
                    }
                }
                None => {
                    tools
                        .drain_background_output(self, task_id, wait, thread_id)
                        .await
                }
            }
        }?;
        let output = if duplicate_in_turn {
            output
        } else {
            overwrite_waited_secs(output, wait_started.elapsed().as_secs())
        };
        let child_reports = match waiting {
            Some(waiting) if *waiting.borrow() > 0 => {
                self.take_child_reports(thread_id, actor).await
            }
            _ => Vec::new(),
        };
        Ok(AgentWaitAnswer {
            output,
            child_reports,
            duplicate_in_turn,
        })
    }

    async fn stop_background_task_for_agent(
        &self,
        thread_id: Uuid,
        task_id: &str,
    ) -> Result<String, String> {
        self.refuse_another_threads_task(thread_id, task_id).await?;
        match self.stop_background_task_as(thread_id, task_id).await {
            Some(stopped) => Ok(stopped_message(&stopped)),
            None => Err(format!(
                "Background task {task_id} is not running on this thread, or a stop is \
                 already on its way. It may have finished: read its output instead."
            )),
        }
    }

    async fn abandon_background_tasks(&self, thread_id: Uuid, why: &str) {
        kill_threads_tasks(&self.bash_background, thread_id, why).await;
    }

    fn start_background_task_reaper(self: &std::sync::Arc<Self>) {
        let (mut rx, mut replay) = LagReplay::subscribe(
            &self.event_bus,
            ReplayScope::Workspace,
            Some(WORK_ENDING_EVENT_TYPES.to_vec()),
        );
        let engine = self.clone();
        tokio::spawn(async move {
            while reap_ended_work(
                rx.recv().await,
                &mut replay,
                &engine.bash_background,
                engine.pool(),
            )
            .await
            {}
        });
    }

    /// INVARIANT: A task id is an address, and this thread may only use its own. A task
    /// the registry no longer holds passes: the event-store fallback in
    /// `execute_bash_output_tool` is already scoped to this thread.
    async fn refuse_another_threads_task(
        &self,
        thread_id: Uuid,
        task_id: &str,
    ) -> Result<(), String> {
        match self.bash_background.spawned_by(task_id, thread_id).await {
            Some(false) => Err(format!("No background task {task_id} on this thread.")),
            Some(true) | None => Ok(()),
        }
    }
}

fn overwrite_waited_secs(output: String, waited_secs: u64) -> String {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&output) else {
        return output;
    };
    if let Some(obj) = value.as_object_mut() {
        obj.insert("waited_secs".to_string(), serde_json::json!(waited_secs));
        return value.to_string();
    }
    output
}

#[cfg(feature = "test-support")]
pub async fn start_background_task_for_agent_for_test(
    engine: &LucidosEngine,
    thread_id: Uuid,
    command: &str,
    description: Option<&str>,
    timeout_secs: Option<u64>,
    delivery: CompletionDelivery,
) -> Result<(), String> {
    engine
        .start_background_task_for_agent(thread_id, command, description, timeout_secs, delivery)
        .await
        .map(|_| ())
}

#[cfg(test)]
#[path = "background_task_tests.rs"]
mod tests;
