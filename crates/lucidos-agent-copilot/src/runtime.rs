//! The Copilot coding-agent runtime driven via `copilot-sdk` over stdio JSON-RPC
//! inside Lucidos's OS sandbox (ADR 0645, ADR 0881).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use copilot_sdk::session::Session;
use copilot_sdk::session_events::{
    AssistantMessageData, AssistantMessageDeltaData, AssistantReasoningData,
    AssistantReasoningDeltaData, AssistantUsageData, SessionCompactionCompleteData,
    SessionErrorData, SessionEventType, SessionModelChangeData, SessionUsageInfoData,
    ToolExecutionCompleteData, ToolExecutionStartData,
};
use copilot_sdk::subscription::RecvErrorKind;
use copilot_sdk::{
    Attachment, CapiSessionOptions, Client, ClientMode, CreateSessionOptions, DeliveryMode,
    FusionTier, MessageOptions, ResumeSessionOptions, SessionEvent, SessionId, SystemMessageConfig,
};
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::auth::{load_copilot_auth, LucidosGitHubTokenProvider};
use crate::engine::event_bus::EventBus;
use crate::engine::start_failure::{AgentStartFailure, ResumeFailed};
use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider,
};
use crate::engine::thread_events::{ProviderError, TurnEndFacts, TurnEndStatus};
use crate::engine::types::{ChatImage, ChatImageExt as _};
use crate::llm::model_registry::ModelRegistry;
use crate::managed;
use crate::models::{self, FUSION_MODEL_ID};
use crate::permissions::{CopilotQuestionHandler, CopilotToolGate};
use crate::profile::{
    build_spawn_command, deterministic_session_id, disabled_copilot_sandbox, CopilotProfile,
};
use crate::runtime::agent_runtime::{
    AgentEvent, AgentExitFacts, AgentInput, AgentRuntime, CodingAgent, ControlRequest,
    InputWithdrawal, RunningAgent, SessionContextDue, SpawnArgs, ToolCallStatus, WithdrawRequest,
};
use crate::runtime::lucidos_cli::{place_lucidos_cli_skill, LUCIDOS_CLI_SKILL};
use crate::runtime::spawn_env::{
    format_exit_status, graceful_kill_child_process_group, spawn_below_engine, StderrTail,
    GROUP_TEARDOWN_GRACE,
};
use crate::usage;

/// Per-step budget for the startup handshake (`verify_protocol_version`,
/// `create_session`, `resume_session`). Cold-cache sessions fetch managed
/// settings and policy over HTTPS and spawn `git`/`tgrep`. Under concurrent
/// fan-out load, that can exceed 30s. Matches Codex's `HANDSHAKE_STEP_TIMEOUT`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(90);

/// Per-step startup budgets: the protocol handshake, then the session
/// create or resume. Separate so a test can time out one step only.
#[derive(Clone, Copy)]
pub(crate) struct StartupBudget {
    handshake: Duration,
    session: Duration,
}

impl StartupBudget {
    pub(crate) const STANDARD: Self = Self {
        handshake: HANDSHAKE_TIMEOUT,
        session: HANDSHAKE_TIMEOUT,
    };

    #[cfg(test)]
    pub(crate) const fn with_session(session: Duration) -> Self {
        Self {
            session,
            ..Self::STANDARD
        }
    }
}
const EXIT_DRAIN: Duration = Duration::from_millis(500);
const PROCESS_LOG_TAIL_BYTES: usize = 2048;
const PROCESS_LOG_READ_WINDOW: u64 = 16 * 1024;

/// Map a Lucidos effort wire value onto a Copilot Fusion tier.
/// Refuses unknown values loudly without silently downgrading.
pub fn fusion_tier_for_effort(effort: Option<&str>) -> Result<FusionTier, String> {
    match effort.map(str::trim).filter(|e| !e.is_empty()) {
        None | Some("medium") | Some("standard") => Ok(FusionTier::Standard),
        Some("high") => Ok(FusionTier::High),
        Some("max") => Ok(FusionTier::Max),
        Some(other) => Err(format!(
            "Copilot Fusion does not support tier '{other}'. Valid tiers are Standard (medium), High (high), and Max (max)."
        )),
    }
}

pub(super) async fn prepare_message(mut text: String, images: Vec<ChatImage>) -> MessageOptions {
    let count = images.len();
    let attachments = if count == 0 {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || {
            images
                .into_iter()
                .filter_map(|image| {
                    let fitted = image.try_fit_for_llm().ok()?;
                    Some(Attachment::Blob {
                        data: fitted.base64,
                        mime_type: fitted.mime_type,
                        display_name: None,
                    })
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default()
    };
    let omitted = count - attachments.len();
    if omitted > 0 {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!(
            "[{omitted} unreadable image attachment(s) omitted.]"
        ));
    }
    if attachments.is_empty() && text.is_empty() {
        text = "[No message text or readable image attachments.]".into();
    }
    let mut msg = MessageOptions::new(text);
    msg.attachments = (!attachments.is_empty()).then_some(attachments);
    msg
}

pub struct CopilotRuntime {
    bus: EventBus,
    model_registry: ModelRegistry,
}

impl CopilotRuntime {
    pub fn new(bus: EventBus, model_registry: ModelRegistry) -> Self {
        Self {
            bus,
            model_registry,
        }
    }

    pub(crate) async fn spawn_with_budget(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
        budget: StartupBudget,
        managed_root: Option<&std::path::Path>,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        // INVARIANT: Every error here is a start failure, which goes back at once. The
        // one exception is a refused resume, which is `ResumeFailed`. An exact-write
        // refusal keeps its own type for the review result.
        let root = match managed_root {
            Some(path) => path.to_path_buf(),
            None => managed::root()
                .map_err(|error| AgentStartFailure::startup(error.describe("Copilot")))?,
        };
        let binary = managed::resolve_for_turn(&root, args.binary_override)
            .map_err(|error| AgentStartFailure::startup(error.describe("Copilot")))?;

        let pool = self.bus.pool().clone();
        let auth = load_copilot_auth(&pool)
            .await
            .map_err(AgentStartFailure::startup)?;

        let model = args
            .model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(FUSION_MODEL_ID)
            .to_string();
        let (sdk_model, effort) = models::session_model(
            &self.model_registry,
            Some(&model),
            args.reasoning_effort,
            args.resume_session_id.is_some(),
        )
        .map_err(AgentStartFailure::startup)?;
        let fusion_tier = if model == FUSION_MODEL_ID {
            Some(fusion_tier_for_effort(effort.as_deref()).map_err(AgentStartFailure::startup)?)
        } else {
            None
        };

        place_lucidos_cli_skill(
            args.workspace_path,
            args.worktree_path,
            args.coding_agent_kind,
            LUCIDOS_CLI_SKILL,
        )
        .await;

        let (review_state, sandbox) = if args.read_only_review {
            let private = crate::runtime::agent_sandbox::Sandbox::prepare_review_tempdir(
                args.thread_id,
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

        let profile = CopilotProfile::prepare(
            &root,
            args.workspace_path,
            args.thread_id,
            None,
            review_state.as_ref().map(|dir| dir.path()),
        )
        .map_err(|e| {
            AgentStartFailure::startup(format!("Failed to prepare Copilot profile: {e}"))
        })?;

        let (mut cmd, secrets) = build_spawn_command(
            &binary.path,
            &profile,
            &args,
            &sandbox,
            review_state.as_ref().map(|dir| dir.path()),
            auth.enterprise_domain.as_deref(),
            &auth.oauth_token,
        )
        .map_err(|e| AgentStartFailure::startup(format!("Failed to build Copilot command: {e}")))?;

        let mut child = spawn_below_engine(&mut cmd).map_err(|e| {
            AgentStartFailure::startup(format!(
                "Failed to start Copilot ({}): {e}",
                binary.path.display()
            ))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AgentStartFailure::startup("Copilot stdin pipe unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AgentStartFailure::startup("Copilot stdout pipe unavailable"))?;
        let stderr_pipe = child
            .stderr
            .take()
            .ok_or_else(|| AgentStartFailure::startup("Copilot stderr pipe unavailable"))?;
        let stderr = StderrTail::spawn(stderr_pipe, secrets.clone());

        let client = Client::from_streams(
            ClientMode::CodingAgent,
            stdout,
            stdin,
            args.worktree_path.to_path_buf(),
        )
        .map_err(|e| {
            AgentStartFailure::startup(format!("Failed to attach Copilot stdio client: {e}"))
        })?;

        let verify_started = Instant::now();
        match await_startup_step(budget.handshake, &cancel, client.verify_protocol_version()).await
        {
            StartupStepOutcome::Done(Ok(())) => {}
            StartupStepOutcome::Done(Err(e)) => {
                let tail = tear_down_child_on_error(child, stderr).await;
                log_startup_failure_diagnostics(
                    args.thread_id,
                    "verify_protocol_version",
                    verify_started.elapsed(),
                    &profile.state_dir,
                    &secrets,
                )
                .await;
                return Err(AgentStartFailure::startup(format_startup_error(
                    &format!("Copilot protocol handshake failed: {e}"),
                    &tail,
                )));
            }
            StartupStepOutcome::TimedOut => {
                let tail = tear_down_child_on_error(child, stderr).await;
                log_startup_failure_diagnostics(
                    args.thread_id,
                    "verify_protocol_version",
                    verify_started.elapsed(),
                    &profile.state_dir,
                    &secrets,
                )
                .await;
                return Err(AgentStartFailure::startup(format_startup_error(
                    &format!(
                        "Copilot did not complete protocol handshake within {}s",
                        budget.handshake.as_secs()
                    ),
                    &tail,
                )));
            }
            StartupStepOutcome::Cancelled => {
                let _ = tear_down_child_on_error(child, stderr).await;
                return Err(AgentStartFailure::startup("Copilot startup cancelled"));
            }
        }

        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let (permission_tx, permission_rx) = mpsc::unbounded_channel();
        let (question_tx, question_rx) = mpsc::unbounded_channel();
        let (withdraw_tx, withdraw_rx) = mpsc::unbounded_channel();

        let token_provider = Arc::new(LucidosGitHubTokenProvider::new(pool.clone()));
        let tool_gate = Arc::new(
            CopilotToolGate::new(
                pool.clone(),
                args.thread_id,
                args.worktree_path.to_path_buf(),
                args.read_only_review,
                permission_tx,
                cancel.clone(),
            )
            .explaining(sandbox.other_workspaces()),
        );
        let question_handler = Arc::new(CopilotQuestionHandler::new(question_tx, cancel.clone()));

        let session_id = args
            .resume_session_id
            .map(SessionId::new)
            .unwrap_or_else(|| deterministic_session_id(args.thread_id));

        let has_fusion_tier = fusion_tier.is_some();
        let capi_opts = match fusion_tier {
            Some(tier) => CapiSessionOptions::new()
                .with_enabled(true)
                .with_fusion_tier(tier),
            None => CapiSessionOptions::new().with_enabled(true),
        };

        let session_step = if args.resume_session_id.is_some() {
            "resume_session"
        } else {
            "create_session"
        };
        let session_started = Instant::now();
        let session_res = if args.resume_session_id.is_some() {
            let mut opts = ResumeSessionOptions::new(session_id.clone())
                .with_model(&sdk_model)
                .with_working_directory(args.worktree_path)
                .with_config_directory(&profile.state_dir)
                .with_enable_config_discovery(false)
                .with_github(|g| g.with_token_provider(token_provider).with_capi(capi_opts))
                .with_hooks(|h| {
                    h.with_enable_repository_hooks(false)
                        .with_enable_host_hooks(false)
                        .with_handlers(tool_gate.clone())
                })
                .with_permissions(|p| {
                    p.with_sandbox(disabled_copilot_sandbox())
                        .with_on_request(tool_gate.clone())
                })
                .with_interaction(|i| i.with_on_user_input_request(question_handler));
            if let Some(sys) = args.system_prompt {
                opts = opts.with_system_message(
                    SystemMessageConfig::new()
                        .with_mode("append")
                        .with_content(sys),
                );
            }
            if !has_fusion_tier {
                if let Some(ref eff) = effort {
                    opts = opts.with_inference(|inf| inf.with_reasoning_effort(eff.clone()));
                }
            }
            await_startup_step(budget.session, &cancel, client.resume_session(opts)).await
        } else {
            let mut opts = CreateSessionOptions::default()
                .with_session_id(session_id.clone())
                .with_model(&sdk_model)
                .with_working_directory(args.worktree_path)
                .with_config_directory(&profile.state_dir)
                .with_enable_config_discovery(false)
                .with_github(|g| g.with_token_provider(token_provider).with_capi(capi_opts))
                .with_hooks(|h| {
                    h.with_enable_repository_hooks(false)
                        .with_enable_host_hooks(false)
                        .with_handlers(tool_gate.clone())
                })
                .with_permissions(|p| {
                    p.with_sandbox(disabled_copilot_sandbox())
                        .with_on_request(tool_gate.clone())
                })
                .with_interaction(|i| i.with_on_user_input_request(question_handler));
            if let Some(sys) = args.system_prompt {
                opts = opts.with_system_message(
                    SystemMessageConfig::new()
                        .with_mode("append")
                        .with_content(sys),
                );
            }
            if !has_fusion_tier {
                if let Some(ref eff) = effort {
                    opts = opts.with_inference(|inf| inf.with_reasoning_effort(eff.clone()));
                }
            }
            await_startup_step(budget.session, &cancel, client.create_session(opts)).await
        };

        let session = match session_res {
            StartupStepOutcome::Done(Ok(s)) => s,
            StartupStepOutcome::Done(Err(e)) => {
                let tail = tear_down_child_on_error(child, stderr).await;
                log_startup_failure_diagnostics(
                    args.thread_id,
                    session_step,
                    session_started.elapsed(),
                    &profile.state_dir,
                    &secrets,
                )
                .await;
                let msg = format_startup_error(&format!("Copilot session failed: {e}"), &tail);
                // INVARIANT: Only `ResumeFailed` lets agent_session start a fresh session.
                if args.resume_session_id.is_some() {
                    return Err(Box::new(ResumeFailed(msg)));
                } else {
                    return Err(AgentStartFailure::startup(msg));
                }
            }
            StartupStepOutcome::TimedOut => {
                let tail = tear_down_child_on_error(child, stderr).await;
                log_startup_failure_diagnostics(
                    args.thread_id,
                    session_step,
                    session_started.elapsed(),
                    &profile.state_dir,
                    &secrets,
                )
                .await;
                let msg = format_startup_error(
                    &format!(
                        "Copilot session did not start within {}s",
                        budget.session.as_secs()
                    ),
                    &tail,
                );
                return Err(AgentStartFailure::startup(msg));
            }
            StartupStepOutcome::Cancelled => {
                let _ = tear_down_child_on_error(child, stderr).await;
                return Err(AgentStartFailure::startup("Copilot startup cancelled"));
            }
        };

        let slash_commands = crate::runtime::agent_commands::scan_repo_commands(args.worktree_path);
        let skills = crate::runtime::agent_commands::scan_repo_skills(args.worktree_path);

        let _ = events_tx.send(AgentEvent::Init {
            session_id: session.id().as_str().to_string(),
            model: Some(model.clone()),
            slash_commands,
            skills,
            mcp_servers: None,
            agent_version: binary.version.clone(),
            can_steer: true,
        });
        let _ = events_tx.send(AgentEvent::BillingObserved {
            attribution: BillingAttribution::known(
                BillingProvider::GithubCopilot,
                BillingEvidenceSource::CopilotAccount,
            ),
        });

        let owed_context = args.owed_session_context();
        let agent_run = args.agent_run.clone();
        tokio::spawn(async move {
            driver_task(
                child,
                stderr,
                client,
                session,
                DriverConfig {
                    model,
                    effort,
                    owed_context,
                },
                DriverChannels {
                    events_tx,
                    input_rx,
                    control_rx,
                    withdraw_rx,
                },
                cancel,
            )
            .await;
            drop(review_state);
            agent_run.finish(GROUP_TEARDOWN_GRACE).await;
        });

        Ok(RunningAgent {
            kind: CodingAgent::Copilot,
            events_rx,
            input_tx,
            control_tx,
            permission_rx: Some(permission_rx),
            question_rx: Some(question_rx),
            withdraw_tx,
        })
    }
}

#[async_trait]
impl AgentRuntime for CopilotRuntime {
    fn kind(&self) -> CodingAgent {
        CodingAgent::Copilot
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        self.spawn_with_budget(args, cancel, StartupBudget::STANDARD, None)
            .await
    }
}

enum StartupStepOutcome<T> {
    Done(T),
    TimedOut,
    Cancelled,
}

async fn await_startup_step<F>(
    timeout: Duration,
    cancel: &CancellationToken,
    fut: F,
) -> StartupStepOutcome<F::Output>
where
    F: std::future::Future,
{
    tokio::select! {
        biased;
        _ = cancel.cancelled() => StartupStepOutcome::Cancelled,
        res = tokio::time::timeout(timeout, fut) => match res {
            Ok(output) => StartupStepOutcome::Done(output),
            Err(_) => StartupStepOutcome::TimedOut,
        },
    }
}

async fn tear_down_child_on_error(mut child: Child, stderr: StderrTail) -> String {
    if let Some(pid) = child.id() {
        graceful_kill_child_process_group(pid, Duration::from_secs(1)).await;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
    stderr.finish().await
}

#[cfg(unix)]
fn open_newest_process_log(state_dir: &std::path::Path) -> Option<std::fs::File> {
    use std::ffi::CStr;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;

    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `libc::fdopendir` and is closed once here.
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
    }

    let state_file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(state_dir)
        .ok()?;

    // SAFETY: `state_file` is an open directory fd and `"logs\0"` is a valid NUL-terminated string.
    let logs_raw = unsafe {
        libc::openat(
            state_file.as_raw_fd(),
            c"logs".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if logs_raw < 0 {
        return None;
    }
    // SAFETY: `logs_raw >= 0` is a freshly opened owned file descriptor.
    let logs_fd = unsafe { OwnedFd::from_raw_fd(logs_raw) };

    // SAFETY: `logs_fd` is valid; `F_DUPFD_CLOEXEC` duplicates it with close-on-exec set atomically.
    let dir_raw = unsafe { libc::fcntl(logs_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dir_raw < 0 {
        return None;
    }
    // SAFETY: `dir_raw >= 0` is a valid directory fd; on failure we close it ourselves.
    let dir_ptr = unsafe { libc::fdopendir(dir_raw) };
    if dir_ptr.is_null() {
        unsafe {
            libc::close(dir_raw);
        }
        return None;
    }
    let dir = DirGuard(dir_ptr);

    let mut newest: Option<(std::fs::File, std::time::SystemTime)> = None;
    loop {
        // SAFETY: `dir.0` is a valid non-null `DIR*` owned by `dir`.
        let entry = unsafe { libc::readdir(dir.0) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `d_name` in a non-null `dirent` is a NUL-terminated C string; `addr_of!` avoids borrowing the full array.
        let c_name =
            unsafe { CStr::from_ptr(std::ptr::addr_of!((*entry).d_name).cast::<libc::c_char>()) };
        let Ok(name) = c_name.to_str() else {
            continue;
        };
        if !(name.starts_with("process-") && name.ends_with(".log")) {
            continue;
        }
        // SAFETY: `logs_fd` is an open directory fd and `c_name` is a NUL-terminated filename.
        let file_raw = unsafe {
            libc::openat(
                logs_fd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if file_raw < 0 {
            continue;
        }
        // SAFETY: `file_raw >= 0` is a freshly opened owned file descriptor.
        let file = unsafe { std::fs::File::from_raw_fd(file_raw) };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(_, prev)| modified > *prev) {
            newest = Some((file, modified));
        }
    }

    newest.map(|(file, _)| file)
}

#[cfg(not(unix))]
fn open_newest_process_log(state_dir: &std::path::Path) -> Option<std::fs::File> {
    if !std::fs::symlink_metadata(state_dir).ok()?.is_dir() {
        return None;
    }
    let logs_dir = state_dir.join("logs");
    if !std::fs::symlink_metadata(&logs_dir).ok()?.is_dir() {
        return None;
    }
    let newest = std::fs::read_dir(&logs_dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !(name.starts_with("process-") && name.ends_with(".log")) {
                return None;
            }
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((path, modified))
        })
        .max_by_key(|(_, modified)| *modified)?;
    let file = std::fs::File::open(&newest.0).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    Some(file)
}

/// Read a bounded, redacted tail of Copilot's newest `logs/process-*.log`.
/// Rejects symlinks and non-regular files so agent-writable state cannot
/// disclose arbitrary host files or stall startup failure cleanup.
fn read_copilot_process_log_tail(
    state_dir: &std::path::Path,
    secrets: &[String],
) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = open_newest_process_log(state_dir)?;
    let open_meta = file.metadata().ok()?;
    if !open_meta.is_file() {
        return None;
    }

    let file_len = open_meta.len();
    let start = file_len.saturating_sub(PROCESS_LOG_READ_WINDOW);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::with_capacity((file_len - start).min(PROCESS_LOG_READ_WINDOW) as usize);
    file.take(PROCESS_LOG_READ_WINDOW)
        .read_to_end(&mut buf)
        .ok()?;
    let raw = String::from_utf8_lossy(&buf);
    let masked = crate::core::redact_subprocess_output(&raw, secrets);
    let mut cut = masked.len().saturating_sub(PROCESS_LOG_TAIL_BYTES);
    while !masked.is_char_boundary(cut) {
        cut += 1;
    }
    let trimmed = masked[cut..].trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

async fn log_startup_failure_diagnostics(
    thread_id: uuid::Uuid,
    step: &str,
    elapsed: Duration,
    state_dir: &std::path::Path,
    secrets: &[String],
) {
    let state_dir = state_dir.to_path_buf();
    let secrets = secrets.to_vec();
    let tail =
        tokio::task::spawn_blocking(move || read_copilot_process_log_tail(&state_dir, &secrets))
            .await
            .ok()
            .flatten();
    match tail {
        Some(tail) => crate::log_legacy!(
            "[Copilot] startup step={step} failed thread={thread_id} elapsed={elapsed:?}; process log tail:\n{tail}"
        ),
        None => crate::log_legacy!(
            "[Copilot] startup step={step} failed thread={thread_id} elapsed={elapsed:?} (no process log)"
        ),
    }
}

fn format_startup_error(primary: &str, stderr_tail: &str) -> String {
    let tail = stderr_tail.trim();
    if tail.is_empty() {
        primary.to_string()
    } else {
        format!("{primary}\n{tail}")
    }
}

struct DriverConfig {
    model: String,
    effort: Option<String>,
    owed_context: SessionContextDue,
}

struct DriverChannels {
    events_tx: mpsc::UnboundedSender<AgentEvent>,
    input_rx: mpsc::UnboundedReceiver<AgentInput>,
    control_rx: mpsc::UnboundedReceiver<ControlRequest>,
    withdraw_rx: mpsc::UnboundedReceiver<WithdrawRequest>,
}

/// Pure event-translation state machine for one Copilot session turn stream.
#[derive(Default)]
pub(crate) struct CopilotStreamState {
    pub(crate) active_turn: bool,
    turn_started: Option<Instant>,
    turn_text: String,
    turn_error: Option<String>,
    turn_provider_error: Option<ProviderError>,
    streamed_message_ids: HashSet<String>,
    streamed_reasoning_ids: HashSet<String>,
    open_tools: HashMap<String, String>,
    last_block_was_text: bool,
    pub(crate) active_effort: Option<String>,
    session_model: Option<String>,
    session_token_limit: Option<usize>,
    model_token_limits: HashMap<String, usize>,
}

impl CopilotStreamState {
    pub(crate) fn new(model: Option<String>, effort: Option<String>) -> Self {
        let session_model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        Self {
            active_effort: effort,
            session_model,
            ..Default::default()
        }
    }

    pub(crate) fn mark_turn_started(&mut self) {
        if !self.active_turn {
            self.active_turn = true;
            self.turn_started = Some(Instant::now());
            self.turn_text.clear();
            self.turn_error = None;
            self.turn_provider_error = None;
            self.streamed_message_ids.clear();
            self.streamed_reasoning_ids.clear();
            self.last_block_was_text = false;
        }
    }

    pub(crate) fn on_event(&mut self, event: &SessionEvent) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        match event.parsed_type() {
            SessionEventType::AssistantMessageDelta => {
                if let Some(d) = event.typed_data::<AssistantMessageDeltaData>() {
                    if !d.delta_content.is_empty() {
                        let opens_block = !self.last_block_was_text;
                        self.last_block_was_text = true;
                        self.streamed_message_ids.insert(d.message_id);
                        self.turn_text.push_str(&d.delta_content);
                        out.push(AgentEvent::Message {
                            role: "assistant".to_string(),
                            text: d.delta_content,
                            opens_block,
                        });
                    }
                }
            }
            SessionEventType::AssistantMessage => {
                if let Some(m) = event.typed_data::<AssistantMessageData>() {
                    if !m.content.is_empty() && !self.streamed_message_ids.contains(&m.message_id) {
                        let opens_block = !self.last_block_was_text;
                        self.last_block_was_text = true;
                        self.turn_text.push_str(&m.content);
                        out.push(AgentEvent::Message {
                            role: "assistant".to_string(),
                            text: m.content,
                            opens_block,
                        });
                    }
                }
            }
            SessionEventType::AssistantReasoningDelta => {
                if let Some(d) = event.typed_data::<AssistantReasoningDeltaData>() {
                    if !d.delta_content.is_empty() {
                        self.last_block_was_text = false;
                        self.streamed_reasoning_ids.insert(d.reasoning_id);
                        out.push(AgentEvent::Thought {
                            text: d.delta_content,
                        });
                    }
                }
            }
            SessionEventType::AssistantReasoning => {
                if let Some(r) = event.typed_data::<AssistantReasoningData>() {
                    if !r.content.is_empty()
                        && !self.streamed_reasoning_ids.contains(&r.reasoning_id)
                    {
                        self.last_block_was_text = false;
                        out.push(AgentEvent::Thought { text: r.content });
                    }
                }
            }
            SessionEventType::ToolExecutionStart => {
                if let Some(t) = event.typed_data::<ToolExecutionStartData>() {
                    self.last_block_was_text = false;
                    self.open_tools
                        .insert(t.tool_call_id.clone(), t.tool_name.clone());
                    out.push(AgentEvent::ToolUse {
                        name: t.tool_name,
                        input: t.arguments.unwrap_or_else(|| serde_json::json!({})),
                        id: t.tool_call_id,
                        parent_tool_use_id: None,
                        api_call_id: None,
                    });
                }
            }
            SessionEventType::ToolExecutionComplete => {
                if let Some(t) = event.typed_data::<ToolExecutionCompleteData>() {
                    self.last_block_was_text = false;
                    self.open_tools.remove(&t.tool_call_id);
                    let output = format_tool_result(&t);
                    out.push(AgentEvent::ToolResult {
                        output,
                        status: ToolCallStatus::from_is_error(!t.success),
                        id: t.tool_call_id,
                        parent_tool_use_id: None,
                    });
                }
            }
            SessionEventType::ToolExecutionProgress
            | SessionEventType::ToolShellOutput
            | SessionEventType::SessionFusionResolved
            | SessionEventType::SessionFusionRouteStarted
            | SessionEventType::SessionFusionRouteFailed
            | SessionEventType::SessionFusionCompleted => {
                out.push(AgentEvent::StreamActivity);
            }
            SessionEventType::SessionModelChange => {
                if let Some(mc) = event.typed_data::<SessionModelChangeData>() {
                    let next = mc.new_model.trim();
                    self.session_model = (!next.is_empty()).then(|| next.to_string());
                    self.session_token_limit = None;
                }
            }
            SessionEventType::SessionUsageInfo => {
                if let Some(info) = event.typed_data::<SessionUsageInfoData>() {
                    if let Some(limit) = usize::try_from(info.token_limit).ok().filter(|&n| n > 0) {
                        self.session_token_limit = Some(limit);
                    }
                }
            }
            SessionEventType::AssistantUsage => {
                if let Some(u) = event.typed_data::<AssistantUsageData>() {
                    let usage_model = usage::usage_model_name(&u);
                    if let (Some(m), Some(limit)) = (
                        usage_model.as_ref(),
                        u.max_prompt_tokens
                            .and_then(|n| usize::try_from(n).ok())
                            .filter(|&n| n > 0),
                    ) {
                        self.model_token_limits.insert(m.clone(), limit);
                    }
                    let fallback_context_window = match usage_model.as_deref() {
                        Some(m) => self.model_token_limits.get(m).copied().or_else(|| {
                            (self.session_model.as_deref() == Some(m))
                                .then_some(self.session_token_limit)
                                .flatten()
                        }),
                        None => self.session_token_limit,
                    };
                    out.push(usage::to_agent_event(
                        &u,
                        self.active_effort.as_deref(),
                        fallback_context_window,
                    ));
                }
            }
            SessionEventType::SessionCompactionComplete => {
                if let Some(c) = event.typed_data::<SessionCompactionCompleteData>() {
                    let trigger = if c.custom_instructions.is_some() {
                        "manual".to_string()
                    } else {
                        "auto".to_string()
                    };
                    out.push(AgentEvent::Compacted {
                        trigger,
                        pre_tokens: c.pre_compaction_tokens.and_then(|v| u64::try_from(v).ok()),
                        post_tokens: c.post_compaction_tokens.and_then(|v| u64::try_from(v).ok()),
                    });
                }
            }
            SessionEventType::SessionError => {
                if let Some(err) = event.typed_data::<SessionErrorData>() {
                    self.turn_error = Some(err.message.clone());
                    self.turn_provider_error = map_provider_error(&err);
                }
            }
            SessionEventType::SessionIdle => {
                if self.active_turn {
                    let duration_ms = self
                        .turn_started
                        .take()
                        .map(|s| s.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    let text = std::mem::take(&mut self.turn_text);
                    let error = self.turn_error.take();
                    let provider_error = self.turn_provider_error.take();
                    self.active_turn = false;
                    self.last_block_was_text = false;
                    out.push(AgentEvent::Result {
                        text,
                        duration_ms,
                        error,
                        provider_error,
                        turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Completed)),
                    });
                }
            }
            _ => {}
        }
        out
    }

    pub(crate) fn fail_turn_or_start(&mut self, reason: String) -> Vec<AgentEvent> {
        if !self.active_turn {
            self.mark_turn_started();
        }
        self.fail_open_turn(reason)
    }

    pub(crate) fn fail_open_turn(&mut self, reason: String) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        for (id, _) in self.open_tools.drain() {
            out.push(AgentEvent::ToolResult {
                output: reason.clone(),
                status: ToolCallStatus::Error,
                id,
                parent_tool_use_id: None,
            });
        }
        if self.active_turn {
            let duration_ms = self
                .turn_started
                .take()
                .map(|s| s.elapsed().as_millis() as u64)
                .unwrap_or(0);
            let text = std::mem::take(&mut self.turn_text);
            self.active_turn = false;
            out.push(AgentEvent::Result {
                text,
                duration_ms,
                error: Some(reason),
                provider_error: self.turn_provider_error.take(),
                turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Synthesized)),
            });
        }
        out
    }
}

fn format_tool_result(t: &ToolExecutionCompleteData) -> String {
    if let Some(ref res) = t.result {
        if let Some(ref detailed) = res.detailed_content {
            if !detailed.is_empty() {
                return detailed.clone();
            }
        }
        if !res.content.is_empty() {
            return res.content.clone();
        }
    }
    if let Some(ref err) = t.error {
        return err.message.clone();
    }
    String::new()
}

fn map_provider_error(err: &SessionErrorData) -> Option<ProviderError> {
    let code = err
        .error_code
        .as_deref()
        .or(err.provider_error_code.as_deref())
        .or_else(|| (!err.error_type.is_empty()).then_some(err.error_type.as_str()))?;
    Some(ProviderError {
        code: code.to_string(),
        detail: Some(err.message.clone()),
        status: err
            .status_code
            .and_then(|status| u16::try_from(status).ok()),
    })
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn driver_task(
    mut child: Child,
    stderr: StderrTail,
    _client: Client,
    session: Session,
    mut cfg: DriverConfig,
    channels: DriverChannels,
    cancel: CancellationToken,
) {
    let DriverChannels {
        events_tx,
        mut input_rx,
        mut control_rx,
        mut withdraw_rx,
    } = channels;
    let child_pid = child.id();
    let mut sub = session.subscribe();
    let mut state = CopilotStreamState::new(Some(cfg.model.clone()), cfg.effort.take());

    let mut cancelled = false;
    let mut reaped = false;
    let mut natural_exit: Option<std::process::ExitStatus> = None;
    let mut exit_drain: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancelled = true;
                let _ = tokio::time::timeout(Duration::from_secs(1), session.abort()).await;
                break;
            }
            input = input_rx.recv() => {
                let Some(raw_input) = input else {
                    cancelled = true;
                    break;
                };
                let mut input = cfg.owed_context.led(raw_input);
                let images = std::mem::take(&mut input.images);
                let mut msg = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        cancelled = true;
                        let _ = tokio::time::timeout(Duration::from_secs(1), session.abort()).await;
                        break;
                    }
                    req = control_rx.recv() => match req {
                        Some(ControlRequest::Interrupt) => {
                            let _ = session.abort().await;
                            let _ = events_tx.send(AgentEvent::InputRejected { input: input.uuid });
                            if !state.active_turn {
                                let _ = events_tx.send(AgentEvent::Result {
                                    text: String::new(),
                                    duration_ms: 0,
                                    error: None,
                                    provider_error: None,
                                    turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Interrupted)),
                                });
                            }
                            continue;
                        }
                        None => {
                            cancelled = true;
                            let _ = tokio::time::timeout(Duration::from_secs(1), session.abort()).await;
                            break;
                        }
                    },
                    msg = prepare_message(input.text.clone(), images) => msg,
                };
                let steering = state.active_turn;
                if steering {
                    msg.mode = Some(if input.defer_on_steer_failure {
                        DeliveryMode::Enqueue
                    } else {
                        DeliveryMode::Immediate
                    });
                }
                let fallback = (steering && !input.defer_on_steer_failure).then(|| {
                    let mut fallback = msg.clone();
                    fallback.mode = Some(DeliveryMode::Enqueue);
                    fallback
                });
                match (session.send(msg).await, fallback) {
                    (Ok(_), _) => {
                        cfg.owed_context.delivered(&input);
                        state.mark_turn_started();
                        let _ = events_tx.send(AgentEvent::InputRead { input: input.uuid });
                    }
                    (Err(e), Some(fallback)) => {
                        // Immediate steer failed: fall back to enqueue without losing the input.
                        let _ = events_tx.send(AgentEvent::SteerFallback {
                            can_steer: false,
                            interrupting: false,
                        });
                        match session.send(fallback).await {
                            Ok(_) => {
                                cfg.owed_context.delivered(&input);
                                let _ = events_tx.send(AgentEvent::InputRead { input: input.uuid });
                            }
                            Err(e2) => {
                                let _ = events_tx.send(AgentEvent::InputRejected { input: input.uuid });
                                for ev in state.fail_open_turn(format!("Copilot failed to accept input ({e}; enqueue fallback: {e2})")) {
                                    let _ = events_tx.send(ev);
                                }
                            }
                        }
                    }
                    (Err(e), None) => {
                        let _ = events_tx.send(AgentEvent::InputRejected { input: input.uuid });
                        for ev in state.fail_turn_or_start(format!("Copilot failed to accept input: {e}")) {
                            let _ = events_tx.send(ev);
                        }
                    }
                }
            }
            Some(ControlRequest::Interrupt) = control_rx.recv() => {
                if let Err(e) = session.abort().await {
                    crate::log_legacy!("[Copilot] session.abort failed: {e}");
                }
            }
            Some(req) = withdraw_rx.recv() => {
                let _ = req.reply.send(InputWithdrawal::AlreadyRead);
            }
            ev = sub.recv() => {
                match ev {
                    Ok(session_event) => {
                        for agent_ev in state.on_event(&session_event) {
                            let _ = events_tx.send(agent_ev);
                        }
                    }
                    Err(err) => match err.kind() {
                        RecvErrorKind::Lagged(skipped) => {
                            crate::log_legacy!(
                                "[Copilot] event subscriber lagged by {skipped} events"
                            );
                        }
                        _ => break,
                    },
                }
            }
            status = child.wait(), if exit_drain.is_none() => {
                crate::log_legacy!("[Copilot] copilot exited ({})", format_exit_status(&status));
                natural_exit = status.ok();
                reaped = true;
                exit_drain = Some(tokio::time::Instant::now() + EXIT_DRAIN);
            }
            _ = sleep_until(exit_drain) => break,
        }
    }

    drop(session);
    drop(_client);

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
        crate::log_legacy!("[Copilot] copilot stderr: {}", stderr_tail);
    }

    if !cancelled {
        let reason = if stderr_tail.is_empty() {
            format!(
                "Copilot exited unexpectedly ({})",
                format_exit_status(&wait_result)
            )
        } else {
            stderr_tail.clone()
        };
        for ev in state.fail_open_turn(reason) {
            let _ = events_tx.send(ev);
        }
    }

    let killed_by_signal = !cancelled
        && natural_exit.is_some_and(|s| {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                s.signal().is_some()
            }
            #[cfg(not(unix))]
            {
                let _ = s;
                false
            }
        });

    let _ = events_tx.send(AgentEvent::Exited {
        exit: AgentExitFacts {
            killed_by_signal,
            code: natural_exit.and_then(|s| s.code()),
            stderr_tail,
        },
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn attachment_payload_keeps_only_readable_images_with_supported_mime() {
        let images = vec![
            ChatImage {
                base64: "Qk06AAAAAAAAADYAAAAoAAAAAQAAAAEAAAABABgAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAA/wAAAA==".into(),
                mime_type: "image/bmp".into(),
            },
            ChatImage { base64: "AAAA".into(), mime_type: "image/heic".into() },
        ];
        let unreadable = images[1].clone();
        let mixed = prepare_message("Describe this".into(), images).await;
        assert!(mixed.prompt.contains("Describe this") && mixed.prompt.contains("omitted"));
        assert!(
            matches!(mixed.attachments.as_deref(), Some([Attachment::Blob { mime_type, .. }]) if mime_type == "image/jpeg")
        );
        let unreadable_only = prepare_message(String::new(), vec![unreadable]).await;
        assert!(unreadable_only.prompt.contains("omitted"));
        assert!(unreadable_only.attachments.is_none());
    }

    #[test]
    fn fusion_tier_mapping_handles_standard_high_max_and_refuses_unknown() {
        assert_eq!(fusion_tier_for_effort(None), Ok(FusionTier::Standard));
        assert_eq!(
            fusion_tier_for_effort(Some("medium")),
            Ok(FusionTier::Standard)
        );
        assert_eq!(
            fusion_tier_for_effort(Some("standard")),
            Ok(FusionTier::Standard)
        );
        assert_eq!(fusion_tier_for_effort(Some("high")), Ok(FusionTier::High));
        assert_eq!(fusion_tier_for_effort(Some("max")), Ok(FusionTier::Max));
        assert!(fusion_tier_for_effort(Some("low")).is_err());
        assert!(fusion_tier_for_effort(Some("xhigh")).is_err());
    }

    #[test]
    fn stream_state_translates_deltas_thoughts_tools_usage_and_idle_without_duplicating_text() {
        let mut state = CopilotStreamState::new(Some("MAI-Code-2".into()), Some("high".into()));
        state.mark_turn_started();

        let make_event = |event_type: &str, data: serde_json::Value| -> SessionEvent {
            serde_json::from_value(json!({
                "id": "ev-1",
                "timestamp": "2026-12-09T00:00:00Z",
                "type": event_type,
                "data": data,
            }))
            .expect("valid session event")
        };

        // Reasoning delta -> Thought
        let evs = state.on_event(&make_event(
            "assistant.reasoning_delta",
            json!({ "reasoningId": "r1", "deltaContent": "thinking..." }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Thought { text }] if text == "thinking..."
        ));

        // Duplicate final assistant.reasoning for same reasoningId is suppressed
        let evs = state.on_event(&make_event(
            "assistant.reasoning",
            json!({ "reasoningId": "r1", "content": "thinking..." }),
        ));
        assert!(evs.is_empty());

        // Text delta -> Message with opens_block=true, then opens_block=false
        let evs = state.on_event(&make_event(
            "assistant.message_delta",
            json!({ "messageId": "m1", "deltaContent": "Hello " }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Message { text, opens_block: true, .. }] if text == "Hello "
        ));
        let evs = state.on_event(&make_event(
            "assistant.message_delta",
            json!({ "messageId": "m1", "deltaContent": "world" }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Message { text, opens_block: false, .. }] if text == "world"
        ));

        // Final assistant.message for m1 does not duplicate already-streamed deltas
        let evs = state.on_event(&make_event(
            "assistant.message",
            json!({ "messageId": "m1", "content": "Hello world" }),
        ));
        assert!(evs.is_empty());

        // Tool start + complete
        let evs = state.on_event(&make_event(
            "tool.execution_start",
            json!({ "toolCallId": "tc1", "toolName": "bash", "arguments": { "command": "ls" } }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::ToolUse { name, id, .. }] if name == "bash" && id == "tc1"
        ));
        let evs = state.on_event(&make_event(
            "tool.execution_complete",
            json!({ "toolCallId": "tc1", "success": true, "result": { "content": "Cargo.toml" } }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::ToolResult { output, status: ToolCallStatus::Success, id, .. }]
            if output == "Cargo.toml" && id == "tc1"
        ));

        // SessionUsageInfo updates the live token limit for subsequent usage events
        let evs = state.on_event(&make_event(
            "session.usage_info",
            json!({
                "tokenLimit": 272000,
                "currentTokens": 42000,
                "messagesLength": 5
            }),
        ));
        assert!(evs.is_empty());

        // Usage sub-call without maxPromptTokens inherits session.usage_info.tokenLimit
        let evs = state.on_event(&make_event(
            "assistant.usage",
            json!({
                "model": "MAI-Code-2",
                "inputTokens": 500,
                "outputTokens": 50,
                "cacheReadTokens": 200,
                "cacheWriteTokens": 100,
                "copilotUsage": { "totalNanoAiu": 1000000000.0 }
            }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Usage {
                model: Some(ref m),
                input_tokens: 200,
                output_tokens: 50,
                cache_read_tokens: 200,
                cache_creation_tokens: 100,
                reported_cost_micro_usd: Some(10_000),
                context_window: Some(272_000),
                ..
            }] if m == "MAI-Code-2"
        ));

        // Per-call maxPromptTokens overrides the session limit (e.g. when Fusion switches models)
        let evs = state.on_event(&make_event(
            "assistant.usage",
            json!({
                "model": "claude-opus-5-5",
                "inputTokens": 400,
                "outputTokens": 40,
                "maxPromptTokens": 168000
            }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Usage {
                model: Some(ref m),
                context_window: Some(168_000),
                ..
            }] if m == "claude-opus-5-5"
        ));

        // SessionIdle -> Result
        let evs = state.on_event(&make_event("session.idle", json!({})));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Result { text, error: None, .. }] if text == "Hello world"
        ));
        assert!(!state.active_turn);
    }

    #[test]
    fn session_token_limit_is_scoped_to_matching_model_and_resets_on_model_change() {
        let make_event = |event_type: &str, data: serde_json::Value| -> SessionEvent {
            serde_json::from_value(json!({
                "id": "ev-1",
                "timestamp": "2026-12-09T00:00:00Z",
                "type": event_type,
                "data": data,
            }))
            .expect("valid session event")
        };

        // Fusion session: session.usage_info must not bleed into routed models without maxPromptTokens.
        let mut fusion = CopilotStreamState::new(Some("fusion".into()), None);
        let _ = fusion.on_event(&make_event(
            "session.usage_info",
            json!({ "tokenLimit": 272000, "currentTokens": 42000, "messagesLength": 5 }),
        ));
        let evs = fusion.on_event(&make_event(
            "assistant.usage",
            json!({ "model": "claude-opus-5-5", "inputTokens": 400, "outputTokens": 40 }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Usage {
                context_window: None,
                ..
            }]
        ));

        // Once a routed model reports its own maxPromptTokens, later calls on that route
        // omitting maxPromptTokens keep that model's limit instead of the session limit.
        let evs = fusion.on_event(&make_event(
            "assistant.usage",
            json!({
                "model": "gpt-6.1-terra",
                "inputTokens": 120000,
                "outputTokens": 100,
                "maxPromptTokens": 168000
            }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Usage {
                context_window: Some(168_000),
                ..
            }]
        ));
        let evs = fusion.on_event(&make_event(
            "assistant.usage",
            json!({ "model": "gpt-6.1-terra", "inputTokens": 130000, "outputTokens": 100 }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Usage {
                context_window: Some(168_000),
                ..
            }]
        ));

        // Single-model session: session.model_change clears the old session_token_limit.
        let mut single = CopilotStreamState::new(Some("gpt-6-luna".into()), None);
        let _ = single.on_event(&make_event(
            "session.usage_info",
            json!({ "tokenLimit": 272000, "currentTokens": 1000, "messagesLength": 2 }),
        ));
        let _ = single.on_event(&make_event(
            "session.model_change",
            json!({ "previousModel": "gpt-6-luna", "newModel": "claude-opus-5-5" }),
        ));
        let evs = single.on_event(&make_event(
            "assistant.usage",
            json!({ "model": "claude-opus-5-5", "inputTokens": 500, "outputTokens": 50 }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Usage {
                context_window: None,
                ..
            }]
        ));
        let _ = single.on_event(&make_event(
            "session.usage_info",
            json!({ "tokenLimit": 200000, "currentTokens": 1500, "messagesLength": 3 }),
        ));
        let evs = single.on_event(&make_event(
            "assistant.usage",
            json!({ "model": "claude-opus-5-5", "inputTokens": 600, "outputTokens": 60 }),
        ));
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Usage {
                context_window: Some(200_000),
                ..
            }]
        ));
    }

    #[test]
    fn fail_open_turn_closes_pending_tools_and_emits_synthesized_result() {
        let mut state = CopilotStreamState::new(None, None);
        state.mark_turn_started();
        let start_ev: SessionEvent = serde_json::from_value(json!({
            "id": "ev-1",
            "timestamp": "2026-12-09T00:00:00Z",
            "type": "tool.execution_start",
            "data": { "toolCallId": "tc-hang", "toolName": "bash", "arguments": { "command": "sleep 60" } },
        }))
        .unwrap();
        let _ = state.on_event(&start_ev);

        let evs = state.fail_open_turn("copilot crashed".into());
        assert!(matches!(
            evs.as_slice(),
            [
                AgentEvent::ToolResult { status: ToolCallStatus::Error, id, .. },
                AgentEvent::Result { error: Some(ref err), turn_end: Some(ref facts), .. }
            ] if id == "tc-hang" && err == "copilot crashed" && facts.status == TurnEndStatus::Synthesized
        ));
    }

    #[test]
    fn fail_turn_or_start_emits_result_even_before_turn_started() {
        let mut state = CopilotStreamState::new(None, None);
        assert!(!state.active_turn);
        let evs = state.fail_turn_or_start("Copilot failed to accept input: closed".into());
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Result {
                error: Some(ref err),
                turn_end: Some(ref facts),
                ..
            }] if err.contains("closed") && facts.status == TurnEndStatus::Synthesized
        ));
        assert!(!state.active_turn);
    }

    #[test]
    fn read_copilot_process_log_tail_picks_newest_file_and_redacts_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();

        let older = logs.join("process-1000-1.log");
        std::fs::write(&older, "older log entry\n").unwrap();
        // Ensure distinct mtimes so max_by_key deterministically picks the newer file.
        std::thread::sleep(Duration::from_millis(20));
        let newer = logs.join("process-2000-2.log");
        std::fs::write(
            &newer,
            "2026-12-09T08:12:50Z [INFO] Server started\n\
             2026-12-09T08:12:52Z [INFO] token=gho_super_secret_startup_token\n",
        )
        .unwrap();

        let secrets = vec!["gho_super_secret_startup_token".to_string()];
        let tail = read_copilot_process_log_tail(dir.path(), &secrets)
            .expect("should read newest process log");
        assert!(tail.contains("Server started"), "{tail}");
        assert!(
            !tail.contains("gho_super_secret_startup_token"),
            "secret must be redacted: {tail}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_copilot_process_log_tail_rejects_symlinks() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        let secret_file = outside.path().join("private.txt");
        std::fs::write(&secret_file, "private host secret\n").unwrap();

        // Case 1: symlinked log file inside a real logs/ directory.
        let state_dir = tempfile::tempdir().unwrap();
        let logs = state_dir.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        symlink(&secret_file, logs.join("process-9999-1.log")).unwrap();
        assert!(read_copilot_process_log_tail(state_dir.path(), &[]).is_none());

        // Case 2: symlinked logs/ directory pointing outside state_dir.
        let outside_logs = outside.path().join("real-logs");
        std::fs::create_dir_all(&outside_logs).unwrap();
        std::fs::write(outside_logs.join("process-9999-2.log"), "leaked\n").unwrap();
        let state_dir2 = tempfile::tempdir().unwrap();
        symlink(&outside_logs, state_dir2.path().join("logs")).unwrap();
        assert!(read_copilot_process_log_tail(state_dir2.path(), &[]).is_none());

        // Case 3: FIFO named process-*.log must not block and must be rejected.
        let state_dir3 = tempfile::tempdir().unwrap();
        let logs3 = state_dir3.path().join("logs");
        std::fs::create_dir_all(&logs3).unwrap();
        let fifo_path = logs3.join("process-9999-fifo.log");
        let c_fifo = std::ffi::CString::new(fifo_path.to_str().unwrap()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(read_copilot_process_log_tail(state_dir3.path(), &[]).is_none());
    }

    #[test]
    fn read_copilot_process_log_tail_bounds_large_files_to_tail() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();

        let log = logs.join("process-3000-1.log");
        let mut content = String::from("HEAD_MARKER\n");
        content.push_str(&"x".repeat((PROCESS_LOG_READ_WINDOW as usize) * 3));
        content.push_str("\nTAIL_MARKER token=gho_tail_secret\n");
        std::fs::write(&log, content).unwrap();

        let secrets = vec!["gho_tail_secret".to_string()];
        let tail = read_copilot_process_log_tail(dir.path(), &secrets).expect("tail");
        assert!(tail.len() <= PROCESS_LOG_TAIL_BYTES);
        assert!(!tail.contains("HEAD_MARKER"));
        assert!(tail.contains("TAIL_MARKER"), "{tail}");
        assert!(!tail.contains("gho_tail_secret"), "{tail}");
    }
}
