//! The Pi runtime: one `pi --mode rpc` process per session. [`PiTracker`]
//! decides what each record means, and this file owns the process around it.

use std::collections::VecDeque;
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
use crate::engine::start_failure::AgentStartFailure;
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::thread_events::{TurnEndFacts, TurnEndStatus};
use crate::engine::types::{ChatImage, ChatImageExt as _};
use crate::llm::model_registry::{self, ModelRegistry, ProviderKind};
use crate::llm::LlmProvider;
use crate::managed;
use crate::models::allowed_row;

type LlmHandle = std::sync::Arc<std::sync::RwLock<std::sync::Arc<dyn LlmProvider>>>;

pub(super) async fn fit_prompt_images(text: &mut String, images: Vec<ChatImage>) -> Vec<ChatImage> {
    let count = images.len();
    if count == 0 {
        return images;
    }
    let fitted = tokio::task::spawn_blocking(move || {
        images
            .into_iter()
            .filter_map(|image| image.try_fit_for_llm().ok())
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let omitted = count - fitted.len();
    if omitted > 0 {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!(
            "[{omitted} unreadable image attachment(s) omitted.]"
        ));
    }
    fitted
}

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
    keys: PiSessionKeys,
    registry: ModelRegistry,
    llm: LlmHandle,
}

impl PiRuntime {
    pub fn new(keys: PiSessionKeys, registry: ModelRegistry, llm: LlmHandle) -> Self {
        Self {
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
        // INVARIANT: Every error before pi runs is a start failure, which goes back
        // at once. The engine tries a plain error a second time. An exact-write
        // refusal keeps its own type for the review result.
        // INVARIANT: The gate is the Lucidos CLI. A pi without it would run ungated.
        let cli_dir = lucidos_cli_dir().ok_or_else(|| {
            AgentStartFailure::startup(
                "Pi needs the Lucidos CLI for its permission gate, and it was not found \
                 alongside the engine",
            )
        })?;
        let root = managed::root().map_err(|e| AgentStartFailure::startup(e.describe("Pi")))?;
        let binary = managed::resolve_for_turn(&root, args.binary_override)
            .map_err(|e| AgentStartFailure::startup(e.describe("Pi")))?;
        place_lucidos_cli_skill(
            args.workspace_path,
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
            let sandbox = args.sandbox.for_review(&private).await?;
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
        let clamped_effort = args
            .model
            .zip(args.reasoning_effort)
            .and_then(|(model, effort)| {
                crate::models::clamp_pi_effort(&self.registry, Some(&configured), model, effort)
            });
        let recorder = CallRecorder {
            calls,
            reasoning_effort: clamped_effort,
            model_registry: self.registry.clone(),
            configured_providers: configured,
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
            question_rx: None,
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
        .filter(|model| {
            allowed_row(launch.model_registry, model, Some(model))
                .and_then(|row| {
                    crate::models::pi_resolved_route_for(
                        model,
                        &row,
                        Some(launch.configured_providers),
                    )
                })
                .is_some()
        })
        .ok_or_else(|| match args.model {
            Some(model) => format!("Pi does not offer model '{model}'"),
            None => "A Pi session needs a model".to_string(),
        })?;
    key.pin_model(model);
    if let Some(provider) = args.approved_billing_provider {
        key.pin_billing_provider(provider);
    }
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
        pinned_model: Some(model),
    })?;
    let nonce = uuid::Uuid::new_v4().simple().to_string();

    let cli_dir = lucidos_cli_dir();
    // INVARIANT: The sandbox hides every profile, since each holds a live session key.
    // This pi process is shown its own.
    let mut cmd = launch
        .sandbox
        .opening_read_only(&profile.dir)
        .command(launch.binary)?;
    let clamped_effort = args.reasoning_effort.and_then(|effort| {
        crate::models::clamp_pi_effort(
            launch.model_registry,
            Some(launch.configured_providers),
            model,
            effort,
        )
    });
    cmd.args(argv(&ArgvInputs {
        profile: &profile,
        wire_family: launch.wire_family,
        model,
        reasoning_effort: clamped_effort.as_deref(),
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
    pub model_registry: ModelRegistry,
    pub configured_providers: Vec<ProviderKind>,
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

    pub(super) fn emit(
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
            let chosen = route_provider_kind(call.provider);
            let context_window = model_registry::resolve_route(
                &self.model_registry,
                &call.model,
                chosen,
                |provider| {
                    chosen == Some(provider) || self.configured_providers.contains(&provider)
                },
            )
            .ok()
            .map(|route| {
                route
                    .context_window
                    .unwrap_or_else(|| model_registry::context_window_from_prefix(&route.wire_id))
            });
            let id = api_call_id
                .take()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let _ = events_tx.send(usage_event(
                call,
                id,
                self.reasoning_effort.clone(),
                context_window,
            ));
        }
    }
}

fn route_provider_kind(provider: BillingProvider) -> Option<ProviderKind> {
    match provider {
        BillingProvider::Anthropic | BillingProvider::AnthropicSubscription => {
            Some(ProviderKind::Anthropic)
        }
        BillingProvider::Vertex => Some(ProviderKind::Vertex),
        BillingProvider::Openai => Some(ProviderKind::OpenAi),
        BillingProvider::ChatgptPlan => Some(ProviderKind::ChatGptPlan),
        BillingProvider::GithubCopilot => Some(ProviderKind::GitHubCopilot),
        BillingProvider::OpenRouter => Some(ProviderKind::OpenRouter),
        BillingProvider::XAi => Some(ProviderKind::XAi),
        BillingProvider::OpencodeFree => Some(ProviderKind::OpenCodeFree),
        BillingProvider::Local => Some(ProviderKind::Local),
        BillingProvider::ClaudeGateway => Some(ProviderKind::ClaudeGateway),
        BillingProvider::Bedrock
        | BillingProvider::Foundry
        | BillingProvider::Typesafe
        | BillingProvider::CloudflareWorkersAi
        | BillingProvider::SystemOneCustom
        | BillingProvider::GoogleAi => None,
    }
}

/// INVARIANT: `AgentEvent::Usage` counts cached input apart from fresh input, and the
/// route's `ApiUsage` counts it inside.
pub(super) fn usage_event(
    call: RouteCall,
    api_call_id: String,
    reasoning_effort: Option<String>,
    context_window: Option<usize>,
) -> AgentEvent {
    let model = call.served_model.unwrap_or(call.model);
    let Some(usage) = call.usage.api_usage() else {
        return AgentEvent::UsageUnknown {
            model,
            api_call_id,
            duration_ms: call.duration_ms,
            reasoning_effort,
            context_window,
        };
    };
    AgentEvent::Usage {
        model: Some(model),
        input_tokens: usage.uncached_input_tokens(),
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
        cache_creation_1h_tokens: usage.cache_creation_1h_tokens,
        parent_tool_use_id: None,
        api_call_id: Some(api_call_id),
        duration_ms: Some(call.duration_ms),
        reasoning_effort,
        reported_cost_micro_usd: usage.reported_cost_micro_usd,
        context_window,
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
    mut spawn: TrackerSpawn,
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

    let mut cancelled = false;
    let mut pending_context_fit = spawn
        .session_context
        .as_ref()
        .is_some_and(|context| !context.images.is_empty())
        .then(|| {
            let mut context = spawn.session_context.take().expect("checked is_some");
            tokio::spawn(async move {
                let images = std::mem::take(&mut context.images);
                context.images = fit_prompt_images(&mut context.text, images).await;
                context
            })
        });
    let mut pending_input_fit: Option<(uuid::Uuid, tokio::task::JoinHandle<AgentInput>)> = None;
    let mut queued_inputs: VecDeque<AgentInput> = VecDeque::new();

    let mut tracker = PiTracker::new(spawn);
    let mut steps = tracker.start();
    let handshake_deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    let mut stdout_closed = false;
    // INVARIANT: Set once `child.wait()` reaped pi. It gates the group kill below.
    let mut reaped = false;
    let mut natural_exit = None;
    let mut exit_drain = None;

    while !cancelled {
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
            // still answers every input the engine already sent. Stop comes before
            // background fit completions so a completed fit cannot overtake a pending
            // Stop while the handshake is still running.
            biased;
            _ = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            input = input_rx.recv() => match input {
                Some(input) => {
                    queued_inputs.push_back(input);
                    drain_queued_inputs(
                        &mut queued_inputs,
                        pending_context_fit.is_some(),
                        &mut pending_input_fit,
                        &mut tracker,
                        &mut steps,
                    );
                }
                None => {
                    cancelled = true;
                    break;
                }
            },
            Some(ControlRequest::Interrupt) = control_rx.recv() => {
                if pending_context_fit.is_some() {
                    while let Some(input) = queued_inputs.pop_front() {
                        let _ = events_tx.send(AgentEvent::InputRejected { input: input.uuid });
                    }
                    while let Ok(input) = input_rx.try_recv() {
                        let _ = events_tx.send(AgentEvent::InputRejected { input: input.uuid });
                    }
                    let _ = events_tx.send(AgentEvent::Result {
                        text: String::new(),
                        duration_ms: 0,
                        error: None,
                        provider_error: None,
                        turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Interrupted)),
                    });
                } else if tracker.is_idle() {
                    if pending_input_fit.is_some() || !queued_inputs.is_empty() {
                        if let Some((uuid, handle)) = pending_input_fit.take() {
                            handle.abort();
                            let _ = events_tx.send(AgentEvent::InputRejected { input: uuid });
                        }
                        while let Some(input) = queued_inputs.pop_front() {
                            let _ = events_tx.send(AgentEvent::InputRejected { input: input.uuid });
                        }
                        while let Ok(input) = input_rx.try_recv() {
                            let _ = events_tx.send(AgentEvent::InputRejected { input: input.uuid });
                        }
                        let _ = events_tx.send(AgentEvent::Result {
                            text: String::new(),
                            duration_ms: 0,
                            error: None,
                            provider_error: None,
                            turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Interrupted)),
                        });
                    } else {
                        steps = tracker.on_interrupt();
                    }
                } else {
                    // An active turn is running; interrupt it while preserving any
                    // follow-up still being prepared so it runs afterward, matching
                    // Pi's normal Stop path.
                    steps = tracker.on_interrupt();
                }
            }
            res = async { pending_context_fit.as_mut().expect("guarded").await }, if pending_context_fit.is_some() => {
                pending_context_fit = None;
                if let Ok(context) = res {
                    tracker.set_fitted_session_context(context);
                }
                drain_queued_inputs(
                    &mut queued_inputs,
                    false,
                    &mut pending_input_fit,
                    &mut tracker,
                    &mut steps,
                );
            }
            Some(request) = withdraw_rx.recv() => {
                while let Ok(input) = input_rx.try_recv() {
                    queued_inputs.push_back(input);
                }
                if pending_input_fit
                    .as_ref()
                    .is_some_and(|(uuid, _)| *uuid == request.input_uuid)
                {
                    if let Some((_, handle)) = pending_input_fit.take() {
                        handle.abort();
                    }
                    let _ = request.reply.send(
                        crate::runtime::agent_runtime::InputWithdrawal::Withdrawn,
                    );
                } else if let Some(at) = queued_inputs
                    .iter()
                    .position(|input| input.uuid == request.input_uuid)
                {
                    queued_inputs.remove(at);
                    let _ = request.reply.send(
                        crate::runtime::agent_runtime::InputWithdrawal::Withdrawn,
                    );
                } else {
                    steps.extend(tracker.on_withdraw(request));
                }
                drain_queued_inputs(
                    &mut queued_inputs,
                    pending_context_fit.is_some(),
                    &mut pending_input_fit,
                    &mut tracker,
                    &mut steps,
                );
            }
            res = async { (&mut pending_input_fit.as_mut().expect("guarded").1).await }, if pending_input_fit.is_some() => {
                let (uuid, _) = pending_input_fit.take().expect("guarded");
                let mut withdrawn = false;
                while let Ok(request) = withdraw_rx.try_recv() {
                    while let Ok(input) = input_rx.try_recv() {
                        queued_inputs.push_back(input);
                    }
                    if request.input_uuid == uuid {
                        withdrawn = true;
                        let _ = request.reply.send(
                            crate::runtime::agent_runtime::InputWithdrawal::Withdrawn,
                        );
                    } else if let Some(at) = queued_inputs
                        .iter()
                        .position(|input| input.uuid == request.input_uuid)
                    {
                        queued_inputs.remove(at);
                        let _ = request.reply.send(
                            crate::runtime::agent_runtime::InputWithdrawal::Withdrawn,
                        );
                    } else {
                        steps.extend(tracker.on_withdraw(request));
                    }
                }
                if !withdrawn {
                    match res {
                        Ok(input) => steps.extend(tracker.on_input(input)),
                        Err(_) => {
                            let _ = events_tx.send(AgentEvent::InputRejected { input: uuid });
                        }
                    }
                }
                drain_queued_inputs(
                    &mut queued_inputs,
                    pending_context_fit.is_some(),
                    &mut pending_input_fit,
                    &mut tracker,
                    &mut steps,
                );
            }
            line = lines_rx.recv() => match line {
                Some(line) => {
                    tracker.set_driver_pending_inputs(
                        pending_input_fit.is_some() || !queued_inputs.is_empty(),
                    );
                    steps = tracker.on_line(&line);
                }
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
                tracker.set_driver_pending_inputs(
                    pending_input_fit.is_some() || !queued_inputs.is_empty(),
                );
                if let Some((_, handle)) = pending_input_fit.take() {
                    handle.abort();
                }
                queued_inputs.clear();
                steps = tracker.fail(HANDSHAKE_TIMEOUT_ERROR.to_string());
            }
        }
    }
    let had_pending_inputs = pending_input_fit.is_some() || !queued_inputs.is_empty();
    if let Some(handle) = pending_context_fit.take() {
        handle.abort();
    }
    if let Some((_, handle)) = pending_input_fit.take() {
        handle.abort();
    }
    queued_inputs.clear();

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
        tracker.set_driver_pending_inputs(had_pending_inputs);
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

fn drain_queued_inputs(
    queued_inputs: &mut VecDeque<AgentInput>,
    fitting_context: bool,
    pending_input_fit: &mut Option<(uuid::Uuid, tokio::task::JoinHandle<AgentInput>)>,
    tracker: &mut PiTracker,
    steps: &mut Vec<Step>,
) {
    if fitting_context || pending_input_fit.is_some() {
        return;
    }
    while let Some(mut input) = queued_inputs.pop_front() {
        if input.images.is_empty() {
            steps.extend(tracker.on_input(input));
        } else {
            let uuid = input.uuid;
            *pending_input_fit = Some((
                uuid,
                tokio::spawn(async move {
                    let images = std::mem::take(&mut input.images);
                    input.images = fit_prompt_images(&mut input.text, images).await;
                    input
                }),
            ));
            break;
        }
    }
}

#[cfg(test)]
#[path = "pi_tests/driver.rs"]
mod tests;
