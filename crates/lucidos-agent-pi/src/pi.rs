//! The Pi runtime: one `pi --mode rpc` process per session. [`PiTracker`]
//! decides what each record means, and this file owns the process around it.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::agent_runtime::{
    AgentEvent, AgentExitFacts, AgentInput, AgentRuntime, CodingAgent, ControlRequest,
    RunningAgent, SpawnArgs, WithdrawRequest,
};
use super::lucidos_cli::{
    lucidos_cli_dir, place_lucidos_cli_skill, LUCIDOS_BIN_NAME, LUCIDOS_CLI_SKILL,
};
use super::pi_gate::gate_command_value;
use super::pi_parse::{PiTracker, Step, TrackerSpawn};
use super::pi_profile::{
    argv, pi_env, write_profile, ArgvInputs, PiEnv, PiProfile, ProfileInputs, SessionArgs,
};
use super::pi_session_keys::{PiSessionKey, PiSessionKeys, PiWireFamily, RouteCall, RouteCalls};
use super::spawn_env::{
    apply_lucidos_env, apply_review_temp_env, command_secret_values,
    graceful_kill_child_process_group, spawn_below_engine, StderrTail,
};
use super::spawn_env::{format_exit_status, EXIT_AFTER_STDOUT_EOF_GRACE, GROUP_TEARDOWN_GRACE};
use crate::engine::event_bus::EventBus;
use crate::engine::start_failure::AgentStartFailure;
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::llm::model_registry::{ModelRegistry, ProviderKind};
use crate::llm::LlmProvider;
use crate::managed;
use crate::models::pi_model_options;

type LlmHandle = std::sync::Arc<std::sync::RwLock<std::sync::Arc<dyn LlmProvider>>>;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

const HANDSHAKE_TIMEOUT_ERROR: &str = "Pi did not complete its handshake";

/// INVARIANT: Bounded, so a pi that stopped reading cannot hold the loop past the
/// reach of its cancellation.
const STDIN_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long records a dead pi already wrote may still arrive.
const EXIT_DRAIN: Duration = Duration::from_millis(500);

use super::pi_session_keys::resolve_pi_wire_family;

fn skills_dir(
    worktree: &Path,
    kind: crate::engine::thread_events::CodingAgentKind,
) -> Option<std::path::PathBuf> {
    use crate::engine::thread_events::CodingAgentKind;
    let relative = match kind {
        CodingAgentKind::Lucidos => ".agents/skills",
        CodingAgentKind::App | CodingAgentKind::External => ".claude/skills",
    };
    let directory = worktree.join(relative);
    directory.is_dir().then_some(directory)
}

pub struct PiRuntime {
    bus: EventBus,
    keys: PiSessionKeys,
    registry: ModelRegistry,
    llm: LlmHandle,
}

impl PiRuntime {
    pub fn new(
        bus: EventBus,
        keys: PiSessionKeys,
        registry: ModelRegistry,
        llm: LlmHandle,
    ) -> Self {
        Self {
            bus,
            keys,
            registry,
            llm,
        }
    }
}

#[async_trait]
impl AgentRuntime for PiRuntime {
    fn kind(&self) -> CodingAgent {
        CodingAgent::Pi
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        // INVARIANT: Every error before pi runs is a start failure. A plain error
        // reads as a failed resume, and the retry drops the session.
        // INVARIANT: The gate is the Lucidos CLI. A pi without it would run ungated.
        let cli_dir = lucidos_cli_dir().ok_or_else(|| {
            AgentStartFailure::startup(
                "Pi needs the Lucidos CLI for its permission gate, and it was not found \
                 alongside the engine",
            )
        })?;
        let root = managed::root()
            .map_err(|e| AgentStartFailure::startup(managed::spec().error_message(&e)))?;
        let binary = managed::ensure_pinned_before_turn(&root, args.binary_override, &self.bus)
            .await
            .map_err(|e| AgentStartFailure::startup(managed::spec().error_message(&e)))?;
        place_lucidos_cli_skill(
            args.worktree_path,
            args.coding_agent_kind,
            LUCIDOS_CLI_SKILL,
        )
        .await;
        let skills = skills_dir(args.worktree_path, args.coding_agent_kind);
        let configured = self
            .llm
            .read()
            .ok()
            .and_then(|p| p.configured_providers())
            .unwrap_or_else(|| ProviderKind::ALL.to_vec());
        let wire_family = args
            .model
            .map(|m| resolve_pi_wire_family(&self.registry, &configured, m))
            .unwrap_or(PiWireFamily::Vertex);
        let (review_state, sandbox) = if args.read_only_review {
            let private = crate::runtime::agent_sandbox::Sandbox::prepare_review_tempdir(
                "lucidos-pi-review-",
                args.workspace_path,
                args.worktree_path,
            )
            .await
            .map_err(AgentStartFailure::startup)?;
            let sandbox = args
                .sandbox
                .for_review(&private)
                .await
                .map_err(AgentStartFailure::startup)?;
            (Some(private), sandbox)
        } else {
            (None, args.sandbox.clone())
        };
        let (key, calls) = self.keys.mint(args.thread_id);
        let Launched {
            child,
            secrets,
            profile,
            nonce,
        } = launch(
            &key,
            Launch {
                args: &args,
                sandbox: &sandbox,
                review_temp_dir: review_state.as_ref().map(|dir| dir.path()),
                managed_root: &root,
                binary: &binary.path,
                copy: None,
                wire_family,
                model_registry: &self.registry,
                configured_providers: &configured,
                session: SessionArgs::Own {
                    resume_session_id: args.resume_session_id,
                    skills_dir: skills.as_deref(),
                },
                gate_command: &gate_command_value(&cli_dir.join(LUCIDOS_BIN_NAME)),
            },
        )
        .map_err(AgentStartFailure::startup)?;

        let tracker = TrackerSpawn {
            nonce,
            gate_path: profile.gate_path,
            worktree: args.worktree_path.to_path_buf(),
            resume_session_id: args.resume_session_id.map(str::to_string),
            session_context: args.session_context.cloned(),
            agent_version: binary.version,
            read_only_review: args.read_only_review,
        };
        let recorder = CallRecorder {
            calls,
            reasoning_effort: args.reasoning_effort.map(str::to_string),
            last_provider: None,
        };
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let (withdraw_tx, withdraw_rx) = mpsc::unbounded_channel();
        let agent_run = args.agent_run.clone();
        tokio::spawn(async move {
            let channels = DriverChannels {
                events_tx,
                input_rx,
                control_rx,
                withdraw_rx,
                recorder,
            };
            driver_task(child, secrets, tracker, channels, cancel).await;
            drop(key);
            drop(review_state);
            agent_run.finish(GROUP_TEARDOWN_GRACE).await;
        });

        Ok(RunningAgent {
            kind: CodingAgent::Pi,
            events_rx,
            input_tx,
            control_tx,
            permission_rx: None,
            withdraw_tx,
        })
    }
}

/// What one pi process starts with: a session's own, or a side question's copy.
pub(super) struct Launch<'a> {
    pub args: &'a SpawnArgs<'a>,
    pub sandbox: &'a crate::runtime::agent_sandbox::Sandbox,
    pub review_temp_dir: Option<&'a Path>,
    pub managed_root: &'a Path,
    pub binary: &'a Path,
    pub copy: Option<uuid::Uuid>,
    pub wire_family: PiWireFamily,
    pub model_registry: &'a ModelRegistry,
    pub configured_providers: &'a [ProviderKind],
    pub session: SessionArgs<'a>,
    /// The gate command as JSON. An empty list makes the gate refuse every call.
    pub gate_command: &'a str,
}

pub(super) struct Launched {
    pub child: Child,
    pub secrets: Vec<String>,
    pub profile: PiProfile,
    pub nonce: String,
}

/// Write the profile and start pi on it with the supplied key.
pub(super) fn launch(
    key: &PiSessionKey,
    launch: Launch<'_>,
) -> Result<Launched, Box<dyn std::error::Error + Send + Sync>> {
    let args = launch.args;
    let model = args
        .model
        .filter(|model| pi_model_options().iter().any(|row| row.value == *model))
        .ok_or_else(|| match args.model {
            Some(model) => format!("Pi does not offer model '{model}'"),
            None => "A Pi session needs a model".to_string(),
        })?;
    let port = crate::core::base_path::api_port()
        .ok_or("Pi reaches its model through the engine, and LUCIDOS_API_PORT is not set")?;
    let api_v1_origin = format!(
        "{}{}",
        lucidos_local_token::client::engine_origin(crate::net_config::tls_scheme(), port),
        crate::net_config::API_V1_PREFIX,
    );
    let profile = write_profile(&ProfileInputs {
        managed_root: launch.managed_root,
        workspace: args.workspace_path,
        thread_id: args.thread_id,
        copy: launch.copy,
        state_dir_override: launch.review_temp_dir,
        api_v1_origin: &api_v1_origin,
        key: key.value(),
        system_prompt: args.system_prompt,
        model_registry: launch.model_registry,
        configured_providers: launch.configured_providers,
    })?;
    let nonce = uuid::Uuid::new_v4().simple().to_string();

    let cli_dir = lucidos_cli_dir();
    // INVARIANT: The sandbox hides every profile, since each holds a live session key.
    // This pi process is shown its own.
    let mut cmd = launch
        .sandbox
        .opening_read_only(&profile.dir)
        .command(launch.binary)?;
    cmd.args(argv(&ArgvInputs {
        profile: &profile,
        wire_family: launch.wire_family,
        model,
        reasoning_effort: args.reasoning_effort,
        session: launch.session,
        read_only_review: args.read_only_review,
    }))
    .current_dir(args.worktree_path)
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    apply_lucidos_env(
        &mut cmd,
        args,
        cli_dir,
        launch.sandbox.compile_cache(),
        "Pi",
    );
    if let Some(review_root) = launch.review_temp_dir {
        apply_review_temp_env(&mut cmd, review_root)?;
    }
    let mut session = PiEnv {
        set: Vec::new(),
        removed: Vec::new(),
    };
    for (name, value) in cmd.as_std().get_envs() {
        match value {
            Some(value) => session.set.push((name.to_owned(), value.to_owned())),
            None => session.removed.push(name.to_owned()),
        }
    }
    let inherited: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let env = pi_env(
        session,
        &inherited,
        launch.gate_command,
        &nonce,
        args.read_only_review && launch.copy.is_none(),
    );
    for name in &env.removed {
        cmd.env_remove(name);
    }
    for (name, value) in &env.set {
        cmd.env(name, value);
    }
    let mut secrets = command_secret_values(&cmd);
    secrets.push(key.value().to_string());
    let child = spawn_below_engine(&mut cmd).map_err(|e| {
        if launch.copy.is_some() {
            profile.remove();
        }
        AgentStartFailure::startup(format!(
            "Failed to start Pi ({}): {e}",
            launch.binary.display()
        ))
    })?;
    Ok(Launched {
        child,
        secrets,
        profile,
        nonce,
    })
}

pub(super) struct DriverChannels {
    pub events_tx: mpsc::UnboundedSender<AgentEvent>,
    pub input_rx: mpsc::UnboundedReceiver<AgentInput>,
    pub control_rx: mpsc::UnboundedReceiver<ControlRequest>,
    pub withdraw_rx: mpsc::UnboundedReceiver<WithdrawRequest>,
    pub recorder: CallRecorder,
}

/// Turns the model calls the route reports into the session's usage events.
pub(super) struct CallRecorder {
    pub calls: RouteCalls,
    pub reasoning_effort: Option<String>,
    pub(super) last_provider: Option<BillingProvider>,
}

impl CallRecorder {
    /// Emit one usage event for each call reported so far. The first takes
    /// `api_call_id`, which ties it to the tool calls of the same answer.
    async fn record(
        &mut self,
        api_call_id: Option<String>,
        events_tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        let calls = self.calls.settled().await;
        self.emit(calls, api_call_id, events_tx);
    }

    /// Emit the last usage events of a session whose pi process is dead.
    async fn record_last(&mut self, events_tx: &mpsc::UnboundedSender<AgentEvent>) {
        let calls = self.calls.closed().await;
        self.emit(calls, None, events_tx);
    }

    fn emit(
        &mut self,
        calls: Vec<RouteCall>,
        mut api_call_id: Option<String>,
        events_tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        for call in calls {
            if self.last_provider != Some(call.provider) {
                self.last_provider = Some(call.provider);
                let _ = events_tx.send(AgentEvent::BillingObserved {
                    attribution: crate::billing::routed(call.provider),
                });
            }
            let id = api_call_id
                .take()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let _ = events_tx.send(usage_event(call, id, self.reasoning_effort.clone()));
        }
    }
}

/// INVARIANT: `AgentEvent::Usage` counts cached input apart from fresh input, and the
/// route's `ApiUsage` counts it inside.
pub(super) fn usage_event(
    call: RouteCall,
    api_call_id: String,
    reasoning_effort: Option<String>,
) -> AgentEvent {
    AgentEvent::Usage {
        model: Some(call.model),
        input_tokens: call.usage.uncached_input_tokens(),
        output_tokens: call.usage.output_tokens,
        cache_read_tokens: call.usage.cache_read_tokens,
        cache_creation_tokens: call.usage.cache_creation_tokens,
        cache_creation_1h_tokens: call.usage.cache_creation_1h_tokens,
        parent_tool_use_id: None,
        api_call_id: Some(api_call_id),
        duration_ms: Some(call.duration_ms),
        reasoning_effort,
    }
}

/// INVARIANT: `read_line` inside a `select!` arm loses a half-read line when another
/// arm wins. This task never cancels mid-line, and `recv` on its channel is safe.
fn read_lines(stdout: ChildStdout) -> mpsc::UnboundedReceiver<String> {
    let (lines_tx, lines_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if lines_tx.send(std::mem::take(&mut line)).is_err() {
                        break;
                    }
                }
            }
        }
    });
    lines_rx
}

async fn write_command(stdin: &mut ChildStdin, command: &serde_json::Value) {
    let line = format!("{command}\n");
    let written = tokio::time::timeout(STDIN_WRITE_TIMEOUT, async {
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await
    })
    .await;
    match written {
        Ok(Ok(())) => {}
        Ok(Err(e)) => crate::log_legacy!("[Pi] a command could not be written: {}", e),
        Err(_) => crate::log_legacy!("[Pi] a command timed out: pi stopped reading"),
    }
}

/// Carry out `steps`. True when the tracker ended the session.
async fn apply(
    steps: Vec<Step>,
    events_tx: &mpsc::UnboundedSender<AgentEvent>,
    stdin: &mut ChildStdin,
    recorder: &mut CallRecorder,
) -> bool {
    let mut stop = false;
    for step in steps {
        match step {
            Step::Emit(event) => {
                let _ = events_tx.send(event);
            }
            Step::Send(command) => write_command(stdin, &command).await,
            Step::RecordCalls { api_call_id } => recorder.record(api_call_id, events_tx).await,
            Step::Stop => stop = true,
        }
    }
    stop
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

pub(super) async fn driver_task(
    mut child: Child,
    secrets: Vec<String>,
    spawn: TrackerSpawn,
    channels: DriverChannels,
    cancel: CancellationToken,
) {
    let DriverChannels {
        events_tx,
        mut input_rx,
        mut control_rx,
        mut withdraw_rx,
        mut recorder,
    } = channels;
    let child_pid = child.id();
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut lines_rx = read_lines(child.stdout.take().expect("piped stdout"));
    // INVARIANT: Read while pi runs. An undrained stderr pipe blocks pi mid-write.
    let stderr = StderrTail::spawn(child.stderr.take().expect("piped stderr"), secrets);

    let mut tracker = PiTracker::new(spawn);
    let mut steps = tracker.start();
    let handshake_deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    let mut cancelled = false;
    let mut stdout_closed = false;
    // INVARIANT: Set once `child.wait()` reaped pi. It gates the group kill below.
    let mut reaped = false;
    let mut natural_exit = None;
    let mut exit_drain = None;

    loop {
        if apply(
            std::mem::take(&mut steps),
            &events_tx,
            &mut stdin,
            &mut recorder,
        )
        .await
        {
            break;
        }
        tokio::select! {
            // INVARIANT: Inputs come before records, so a record that fails the session
            // still answers every input the engine already sent.
            biased;
            _ = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            input = input_rx.recv() => match input {
                Some(input) => steps = tracker.on_input(input),
                None => {
                    cancelled = true;
                    break;
                }
            },
            Some(ControlRequest::Interrupt) = control_rx.recv() => steps = tracker.on_interrupt(),
            Some(request) = withdraw_rx.recv() => steps = tracker.on_withdraw(request),
            line = lines_rx.recv() => match line {
                Some(line) => steps = tracker.on_line(&line),
                None => {
                    stdout_closed = true;
                    break;
                }
            },
            // INVARIANT: A process pi started can hold stdout open after pi died, so the
            // end of stdout cannot be the only sign of death.
            status = child.wait(), if exit_drain.is_none() => {
                crate::log_legacy!("[Pi] pi exited ({})", format_exit_status(&status));
                natural_exit = status.ok();
                reaped = true;
                exit_drain = Some(tokio::time::Instant::now() + EXIT_DRAIN);
            }
            _ = sleep_until(exit_drain) => break,
            _ = tokio::time::sleep_until(handshake_deadline), if !tracker.is_ready() => {
                steps = tracker.fail(HANDSHAKE_TIMEOUT_ERROR.to_string());
            }
        }
    }

    if stdout_closed && !reaped {
        if let Ok(Ok(status)) =
            tokio::time::timeout(EXIT_AFTER_STDOUT_EOF_GRACE, child.wait()).await
        {
            natural_exit = Some(status);
            reaped = true;
        }
    }
    // INVARIANT: Only while pi is unreaped. A reaped pid can be reused inside the grace,
    // and the kill would then land on another process group.
    if !reaped {
        if let Some(pid) = child_pid {
            graceful_kill_child_process_group(pid, GROUP_TEARDOWN_GRACE).await;
        }
    }
    let _ = child.start_kill();
    let wait_result = match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            child.wait().await
        }
    };
    let stderr_tail = stderr.finish().await;
    if !stderr_tail.is_empty() {
        crate::log_legacy!("[Pi] pi stderr: {}", stderr_tail);
    }

    // INVARIANT: pi is dead, so every call it made has ended and is recorded here. A
    // call another caller still holds open is recorded by the route itself.
    recorder.record_last(&events_tx).await;

    if !cancelled {
        while let Ok(input) = input_rx.try_recv() {
            tracker.accept(input);
        }
        let reason = if stderr_tail.is_empty() {
            format!(
                "Pi exited unexpectedly ({})",
                format_exit_status(&wait_result)
            )
        } else {
            stderr_tail.clone()
        };
        for step in tracker.fail(reason) {
            if let Step::Emit(event) = step {
                let _ = events_tx.send(event);
            }
        }
    }
    let _ = events_tx.send(AgentEvent::Exited {
        exit: AgentExitFacts {
            killed_by_signal: false,
            code: natural_exit.and_then(|status| status.code()),
            stderr_tail,
        },
    });
}

#[cfg(test)]
#[path = "pi_tests/driver.rs"]
mod tests;
