use crate::log_legacy;
use crate::renewal_diagnostics::FailureObservation;
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::engine::start_failure::AgentStartFailure;
use crate::engine::thread_events::{TurnEndFacts, TurnEndStatus};
use crate::engine::types::{ChatImage, ChatImageExt as _};
use crate::notes::NotesReminderDue;
use crate::parse;
use crate::runtime::agent_runtime::{
    AccountPin, AgentEvent, AgentExitFacts, AgentInput, AgentRuntime, CodingAgent, ControlRequest,
    InputWithdrawal, RunningAgent, SessionContextDue, SpawnArgs, WithdrawRequest,
};
use crate::runtime::agent_sandbox::{Sandbox, SandboxedCommand};
use crate::runtime::lucidos_cli::{
    ensure_bin_symlink, lucidos_cli_dir, place_lucidos_cli_skill, LUCIDOS_BIN_NAME,
    LUCIDOS_CLI_SKILL,
};
use crate::runtime::spawn_env::{
    apply_lucidos_env, apply_review_temp_env, command_secret_values, format_exit_status,
    tear_down_cold_child, ColdProcessGroup, StderrTail, EXIT_AFTER_STDOUT_EOF_GRACE,
    GROUP_TEARDOWN_GRACE,
};
use crate::startup_instructions::{self, claude_version, StartupDecision, StartupFollowUp};

pub use crate::llm::coding_agent_models::CcMenuOption;
pub use crate::models::{
    cc_command_definitions, cc_model_base, cc_model_options, cc_reasoning_effort_options,
    normalize_cc_model_id, reconcile_cc_model, substituted_cc_model, CcSettingsScope,
};
#[cfg(test)]
pub(super) use crate::models::{cc_picker_rows, offered_cc_model_options};
#[cfg(test)]
pub(super) use crate::runtime::agent_commands::model_and_effort_options;
pub use crate::runtime::agent_runtime::{SessionCopyAsk, SessionCopyReply};
pub use parse::{parse_line, CcStreamState};

/// Serialize a `ControlRequest` to the JSON line that CC expects on stdin.
pub fn cc_control_request_to_json(request: &ControlRequest, request_id: &str) -> String {
    let body = match request {
        ControlRequest::Interrupt => serde_json::json!({ "subtype": "interrupt" }),
    };
    serde_json::to_string(&serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": body,
    }))
    .expect("ControlRequest serialization cannot fail")
}

/// The side question's text: its instructions, then the question.
fn side_question_text(question: &str) -> String {
    let instructions = crate::engine::side_question_policy::SIDE_QUESTION_INSTRUCTIONS;
    format!("<system-reminder>{instructions}</system-reminder>\n\n{question}")
}

async fn user_content(text: &str, images: &[ChatImage], always_blocks: bool) -> serde_json::Value {
    let count = images.len();
    let mut blocks = if count == 0 {
        Vec::new()
    } else {
        let images = images.to_vec();
        tokio::task::spawn_blocking(move || {
            images.into_iter().filter_map(|image| {
                let fitted = image.try_fit_for_llm().ok()?;
                Some(serde_json::json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": fitted.mime_type, "data": fitted.base64 },
                }))
            }).collect::<Vec<_>>()
        }).await.unwrap_or_default()
    };
    let omitted = count - blocks.len();
    let mut text = text.to_owned();
    if omitted > 0 && !crate::runtime::agent_runtime::forwards_verbatim(&text) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!(
            "[{omitted} unreadable image attachment(s) omitted.]"
        ));
    }
    if blocks.is_empty() && text.is_empty() {
        text = "[No message text or readable image attachments.]".into();
    }
    if blocks.is_empty() && !always_blocks {
        return text.into();
    }
    if !text.is_empty() {
        blocks.insert(0, serde_json::json!({ "type": "text", "text": text }));
    }
    serde_json::Value::Array(blocks)
}

async fn session_copy_message(text: &str, images: &[ChatImage]) -> String {
    let content = user_content(text, images, true).await;
    let mut line = serde_json::to_string(&serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": content },
    }))
    .expect("session copy message serialization cannot fail");
    line.push('\n');
    line
}

/// The model a stdout `init` line names. `None` for any other line.
fn init_model(line: &str) -> Option<String> {
    if !line.contains("\"init\"") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    (value.get("subtype")?.as_str()? == "init")
        .then(|| value.get("model")?.as_str().map(str::to_string))
        .flatten()
}

/// Whether a stdout line is Claude Code's replay of an input it read.
fn replays_an_input(line: &str) -> bool {
    line.contains("\"isReplay\"")
        && serde_json::from_str(line.trim()).is_ok_and(|value| parse::is_input_replay(&value))
}

/// The usage block of a `result` line.
fn result_usage(value: &serde_json::Value) -> Option<crate::engine::ApiUsage> {
    crate::llm::usage_wire::from_block(value.get("usage")?)
}

/// Read a stdout line as the copy's closing `result`: the answer or why there
/// is none, and the usage it reports. `None` for any other line.
fn session_copy_result(
    line: &str,
) -> Option<(Result<String, String>, Option<crate::engine::ApiUsage>)> {
    if !line.contains("\"result\"") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("type")?.as_str()? != "result" {
        return None;
    }
    let subtype = value.get("subtype").and_then(|s| s.as_str()).unwrap_or("");
    let text = value
        .get("result")
        .and_then(|r| r.as_str())
        .map(str::trim)
        .unwrap_or_default();
    let is_error = value.get("is_error").and_then(|e| e.as_bool()) == Some(true);
    let answer = match subtype {
        "success" if !is_error && !text.is_empty() => Ok(text.to_string()),
        "success" if !is_error => Err("Claude Code sent an empty side answer".to_string()),
        "error_max_turns" => {
            Err(crate::engine::side_question_policy::kept_reaching_for_tools("Claude Code"))
        }
        _ if !text.is_empty() => Err(text.to_string()),
        _ => Err(format!("Claude Code could not answer ({subtype})")),
    };
    Some((answer, result_usage(&value)))
}

/// The `cancel_async_message` control request: drop a user message still
/// waiting in CC's queue. CC answers `cancelled: false` once it has read it.
fn cc_cancel_async_message_json(input_uuid: uuid::Uuid, request_id: &str) -> String {
    let mut line = serde_json::to_string(&serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "cancel_async_message", "message_uuid": input_uuid },
    }))
    .expect("withdraw serialization cannot fail");
    line.push('\n');
    line
}

/// CC's response body, or its error text when it gave one.
type ControlBody = Result<serde_json::Value, Option<String>>;

/// Read a `control_response` line: its request id, then CC's response body or
/// its error. `None` for any other line.
fn control_reply(line: &str) -> Option<(String, ControlBody)> {
    if !line.contains("\"control_response\"") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("type")?.as_str()? != "control_response" {
        return None;
    }
    let response = value.get("response")?;
    let request_id = response.get("request_id")?.as_str()?.to_string();
    let body = if response.get("subtype").and_then(|s| s.as_str()) == Some("success") {
        Ok(response
            .get("response")
            .cloned()
            .unwrap_or(serde_json::Value::Null))
    } else {
        Err(response
            .get("error")
            .and_then(|e| e.as_str())
            .map(str::to_string))
    };
    Some((request_id, body))
}

fn withdrawal(body: ControlBody) -> InputWithdrawal {
    match body.map(|b| b.get("cancelled").and_then(|c| c.as_bool())) {
        Ok(Some(true)) => InputWithdrawal::Withdrawn,
        Ok(Some(false)) => InputWithdrawal::AlreadyRead,
        Ok(None) => InputWithdrawal::Refused("Claude Code sent no withdraw result".to_string()),
        Err(Some(e)) => InputWithdrawal::Refused(format!("Claude Code refused the withdraw: {e}")),
        Err(None) => InputWithdrawal::Refused("Claude Code refused the withdraw".to_string()),
    }
}

/// Tracks whether Claude Code has a running or queued turn that will emit a
/// `Result`, per ADR 0268. An interrupted image prep synthesizes `Interrupted`
/// only when this tracker reports idle.
#[derive(Default)]
pub(crate) struct CcTurnTracker {
    turn_active: bool,
    unread_inputs: std::collections::HashSet<uuid::Uuid>,
}

impl CcTurnTracker {
    pub(crate) fn on_input_written(&mut self, input_uuid: uuid::Uuid) {
        self.unread_inputs.insert(input_uuid);
    }

    pub(crate) fn on_withdrawn(&mut self, input_uuid: uuid::Uuid) {
        self.unread_inputs.remove(&input_uuid);
    }

    pub(crate) fn on_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::InputRead { input } => {
                if self.unread_inputs.remove(input) {
                    self.turn_active = true;
                }
            }
            AgentEvent::Message { .. }
            | AgentEvent::Thought { .. }
            | AgentEvent::ToolUse { .. }
            | AgentEvent::ToolResult { .. } => {
                self.turn_active = true;
            }
            AgentEvent::Result { .. } => {
                self.turn_active = false;
            }
            _ => {}
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.turn_active || !self.unread_inputs.is_empty()
    }
}

/// Withdraws the driver has written and CC has not answered yet, by request
/// id, with the input each names. Dropping one tells its caller the process
/// ended first.
type PendingReplies =
    std::collections::HashMap<String, (uuid::Uuid, tokio::sync::oneshot::Sender<InputWithdrawal>)>;

/// Parse one stdout line. A reply to a pending withdraw goes to its caller and
/// yields no event, so it never reaches the session's history. A dropped input
/// gives back the notes reminder it carried and clears its unread turn debt.
pub(crate) fn route_stdout_line(
    state: &mut CcStreamState,
    pending: &mut PendingReplies,
    notes_reminder: &mut NotesReminderDue,
    turn_tracker: &mut CcTurnTracker,
    line: &str,
) -> Vec<AgentEvent> {
    if let Some((request_id, body)) = control_reply(line) {
        if let Some((input_uuid, reply)) = pending.remove(&request_id) {
            let outcome = withdrawal(body);
            if outcome == InputWithdrawal::Withdrawn {
                notes_reminder.withdrawn(input_uuid);
                turn_tracker.on_withdrawn(input_uuid);
            }
            // A caller that gave up dropped its receiver; the reply has nowhere to go.
            let _ = reply.send(outcome);
            return Vec::new();
        }
    }
    let events = parse_line(state, line);
    for ev in &events {
        turn_tracker.on_event(ev);
    }
    events
}

async fn route_stdout_line_async(
    state: &mut CcStreamState,
    pending: &mut PendingReplies,
    notes_reminder: &mut NotesReminderDue,
    turn_tracker: &mut CcTurnTracker,
    line: &str,
) -> Vec<AgentEvent> {
    let mut events = route_stdout_line(state, pending, notes_reminder, turn_tracker, line);
    for flush in state.take_pending_transcript_flushes() {
        let wanted = flush.message_ids();
        let path = flush.output_file.clone();
        let upgrades = tokio::task::spawn_blocking(move || {
            parse::read_sub_agent_transcript_usage(&path, &wanted)
        })
        .await
        .unwrap_or_default();
        events.extend(state.complete_sub_agent_flush(flush, &upgrades));
    }
    events
}

/// A cold process group: a side question or a model probe. It is killed if
/// Answer a side question from a copy of the thread's session, under the
/// side question's turn cap. See [`ask_session_copy`].
pub async fn ask_side_question(
    args: SpawnArgs<'_>,
    question: &str,
    images: &[crate::engine::types::ChatImage],
    deadline: tokio::time::Instant,
) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
    use crate::engine::side_question_policy::{
        side_question_timeout_message, SIDE_QUESTION_MAX_TURNS,
    };
    let copy = SessionCopyAsk {
        max_turns: SIDE_QUESTION_MAX_TURNS,
        deadline,
        timeout_message: side_question_timeout_message("Claude Code"),
    };
    ask_session_copy(args, &side_question_text(question), images, copy).await
}

/// Ask a copy of the thread's session one message, and read its reply.
///
/// The copy is the session's own command resumed with `--no-session-persistence`,
/// so it reads the transcript and writes nothing back. It keeps the session's
/// tools, model and system prompt, so the transcript reads from the prompt
/// cache. Its settings refuse every tool. Its process group dies
/// once it answers, fails, passes its deadline or loses its asker.
/// `args.resume_session_id` names the session and is required.
pub async fn ask_session_copy(
    args: SpawnArgs<'_>,
    text: &str,
    images: &[crate::engine::types::ChatImage],
    copy: SessionCopyAsk,
) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
    if args.resume_session_id.is_none() {
        return Err("This thread has no Claude Code session to ask yet".into());
    }
    if let Some(path) = args.binary_override {
        crate::runtime::spawn_env::resolve_binary_override(
            path,
            "Claude Code (`claude`)",
            crate::prefs::CODING_AGENT_CLAUDE_PATH.key(),
        )?;
    }
    let settings = crate::cc_settings::write_cc_side_question_settings(args.workspace_path).await?;
    warm_claude_version(&args).await;
    let mut command =
        build_session_copy_command(&args, lucidos_cli_dir(), &settings, copy.max_turns)?;
    let message = tokio::time::timeout_at(copy.deadline, session_copy_message(text, images))
        .await
        .map_err(|_| copy.timeout_message.clone())?;
    let child = crate::runtime::spawn_env::spawn_below_engine(&mut command.cmd)?;
    ask_session_copy_of(child, &message, copy.deadline, &copy.timeout_message).await
}

/// A session copy's command: the session's own flags, resumed without
/// persisting, capped at `max_turns`, under the settings that refuse every tool.
fn build_session_copy_command(
    args: &SpawnArgs<'_>,
    cli_dir: Option<&Path>,
    settings: &Path,
    max_turns: usize,
) -> std::io::Result<CcCommand> {
    let mut command = build_command_with_settings(args, cli_dir, settings, &args.sandbox, None)?;
    command
        .cmd
        .arg("--no-session-persistence")
        .arg("--max-turns")
        .arg(max_turns.to_string());
    Ok(command)
}

/// Send the copy's `message` to `child` and wait for its `result`, then tear
/// the process group down whatever happened. `child` must lead its own group.
///
/// Only a `result` after the message's replay answers it. A resumed session
/// may first close older work with an empty `result`, such as a background
/// task it reports stopped.
async fn ask_session_copy_of(
    mut child: Child,
    message: &str,
    deadline: tokio::time::Instant,
    timeout_message: &str,
) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
    let group = ColdProcessGroup(child.id());
    let mut stdin = child.stdin.take().ok_or("Failed to capture stdin")?;
    let stdout = child.stdout.take().ok_or("Failed to capture stdout")?;
    // Input stays open until the teardown below. At end of input the copy
    // could exit on its own, and a reaped leader is one whose group is no
    // longer safe to signal.
    let exchange = async {
        stdin
            .write_all(cc_billing_requests_json().as_bytes())
            .await?;
        stdin.write_all(message.as_bytes()).await?;
        stdin.flush().await?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut model = None;
        let mut question_read = false;
        let mut stream = CcStreamState::default();
        let mut billing = crate::runtime::billing_provider::BillingAttribution::default();
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Err::<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>>(
                    "Claude Code exited before it answered".into(),
                );
            }
            if control_reply(&line).is_some() {
                for event in parse_line(&mut stream, &line) {
                    if let AgentEvent::BillingObserved { attribution } = event {
                        billing = attribution;
                    }
                }
            } else if let Some(named) = init_model(&line) {
                model = Some(named);
            } else if replays_an_input(&line) {
                question_read = true;
            } else if let Some((answer, usage)) =
                session_copy_result(&line).filter(|_| question_read)
            {
                return Ok(SessionCopyReply {
                    answer,
                    model,
                    cost: crate::runtime::agent_runtime::SessionCopyCost::Cli { usage, billing },
                });
            }
        }
    };
    let outcome = tokio::time::timeout_at(deadline, exchange).await;
    tear_down_cold_child(group, &mut child, "session copy").await;

    let reply = outcome.map_err(|_| timeout_message.to_string())?;
    let failure = match &reply {
        Err(e) => Some(e.to_string()),
        Ok(SessionCopyReply { answer: Err(e), .. }) => Some(e.clone()),
        Ok(_) => None,
    };
    if let (Some(e), Some(stderr)) = (failure, child.stderr.take()) {
        let tail = StderrTail::spawn(stderr, Vec::new()).finish().await;
        log_legacy!("[ClaudeCode] session copy failed: {} (stderr: {})", e, tail);
    }
    reply
}

/// How long a model probe may take. Claude Code runs the user's session-start
/// hooks before it answers, so a slow hook is the usual cause of a timeout.
pub const CC_MODEL_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The `initialize` control request: what the Agent SDK sends first, and the
/// one request whose reply lists the models Claude Code offers.
pub(crate) const BILLING_INITIALIZE_REQUEST_ID: &str = "lucidos-billing-initialize";
pub(crate) const BILLING_STATUS_REQUEST_ID: &str = "lucidos-billing-status";

/// Request the serving process's account and effective endpoint evidence.
fn cc_billing_requests_json() -> String {
    cc_initialize_request_json(BILLING_INITIALIZE_REQUEST_ID)
        + &serde_json::json!({
            "type": "control_request", "request_id": BILLING_STATUS_REQUEST_ID,
            "request": {"subtype": "get_status"},
        })
        .to_string()
        + "\n"
}

fn cc_initialize_request_json(request_id: &str) -> String {
    let mut line = serde_json::to_string(&serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "initialize" },
    }))
    .expect("initialize serialization cannot fail");
    line.push('\n');
    line
}

/// Ask Claude Code which models it offers, under the binary, env and settings
/// a session built from `args` would run with.
///
/// Sends only `initialize`, never a prompt, so it costs no tokens, and writes
/// no transcript. Pass no `resume_session_id`.
pub async fn probe_cc_models(
    args: SpawnArgs<'_>,
) -> Result<crate::model_discovery::CcModelCache, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(path) = args.binary_override {
        crate::runtime::spawn_env::resolve_binary_override(
            path,
            "Claude Code (`claude`)",
            crate::prefs::CODING_AGENT_CLAUDE_PATH.key(),
        )?;
    }
    // The session command names this file with --settings, and a fresh install
    // may probe before any session wrote it.
    if let Err(e) = crate::cc_settings::write_cc_settings(args.workspace_path).await {
        log_legacy!(
            "[ClaudeCode] model probe could not write cc-settings.json: {}",
            e
        );
    }
    let deadline = tokio::time::Instant::now() + CC_MODEL_PROBE_TIMEOUT;
    let mut command = build_command(&args, lucidos_cli_dir())?;
    command.cmd.arg("--no-session-persistence");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let binary = resolve_claude_binary(home.as_deref(), args.binary_override.map(Path::new))?;
    let cc_version = crate::runtime::probe_agent_version_in(
        CodingAgent::ClaudeCode.as_str(),
        Path::new(&binary),
        std::time::Duration::from_secs(10),
        &args.sandbox,
    )
    .await;
    let models = probe_models_of(
        crate::runtime::spawn_env::spawn_below_engine(&mut command.cmd)?,
        deadline,
    )
    .await?;
    let account = AccountPin::for_first_session(
        crate::engine::session_queries::live_claude_config_dir(args.user_env_vars),
        crate::engine::session_queries::default_claude_config_dir(),
    );
    Ok(crate::model_discovery::CcModelCache {
        cc_version,
        account,
        discovered_at: chrono::Utc::now(),
        models,
    })
}

/// Send `initialize` to `child` and read the model list out of its reply,
/// then tear the process group down whatever happened. `child` must lead its
/// own group.
async fn probe_models_of(
    mut child: Child,
    deadline: tokio::time::Instant,
) -> Result<Vec<crate::model_discovery::DiscoveredModel>, Box<dyn std::error::Error + Send + Sync>>
{
    let group = ColdProcessGroup(child.id());
    let mut stdin = child.stdin.take().ok_or("Failed to capture stdin")?;
    let stdout = child.stdout.take().ok_or("Failed to capture stdout")?;
    let request_id = uuid::Uuid::new_v4().to_string();
    let exchange = async {
        stdin
            .write_all(cc_initialize_request_json(&request_id).as_bytes())
            .await?;
        stdin.flush().await?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Err::<ControlBody, Box<dyn std::error::Error + Send + Sync>>(
                    "Claude Code exited before it answered".into(),
                );
            }
            if let Some((id, body)) = control_reply(&line) {
                if id == request_id {
                    return Ok(body);
                }
            }
        }
    };
    let outcome = tokio::time::timeout_at(deadline, exchange).await;
    tear_down_cold_child(group, &mut child, "model-probe").await;

    let models = match outcome {
        Err(_) => Err(format!(
            "Claude Code did not answer initialize within {} seconds",
            CC_MODEL_PROBE_TIMEOUT.as_secs()
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(body)) => body
            .map_err(|e| e.unwrap_or_else(|| "Claude Code refused initialize".to_string()))
            .and_then(|body| crate::model_discovery::parse_initialize_models(&body)),
    };
    if let (Err(e), Some(stderr)) = (&models, child.stderr.take()) {
        let tail = StderrTail::spawn(stderr, Vec::new()).finish().await;
        log_legacy!("[ClaudeCode] model probe failed: {} (stderr: {})", e, tail);
    }
    Ok(models?)
}

/// `AgentRuntime` implementation backed by the `claude` CLI.
#[derive(Debug, Clone)]
pub struct ClaudeCodeRuntime;

#[async_trait]
impl AgentRuntime for ClaudeCodeRuntime {
    fn kind(&self) -> CodingAgent {
        CodingAgent::ClaudeCode
    }

    async fn spawn(
        &self,
        args: SpawnArgs<'_>,
        cancel: CancellationToken,
    ) -> Result<RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        let cli_dir = lucidos_cli_dir();
        // Resolve the permission-prompt MCP server's binary up front so a
        // missing `lucidos` CLI fails the spawn rather than surfacing as
        // "Available MCP tools: none" mid-stream. See `resolve_lucidos_binary_in`.
        resolve_lucidos_binary(cli_dir)?;
        // A user-configured `claude` path must point at a real executable, so
        // fail the spawn naming the setting rather than probing past a typo.
        // See `spawn_env::resolve_binary_override`.
        if let Some(path) = args.binary_override {
            crate::runtime::spawn_env::resolve_binary_override(
                path,
                "Claude Code (`claude`)",
                crate::prefs::CODING_AGENT_CLAUDE_PATH.key(),
            )?;
        }
        place_lucidos_cli_skill(
            args.workspace_path,
            args.worktree_path,
            args.coding_agent_kind,
            LUCIDOS_CLI_SKILL,
        )
        .await;
        ensure_bin_symlink(args.workspace_path, args.worktree_path, cli_dir);

        // Materialize the config CC reads via --settings: the PreToolUse hooks
        // and the widened directory scope. Log-and-continue on failure: the
        // session then runs without its hooks and cards every reach into
        // `data/`, but the rest of it still works.
        let cc_settings_path =
            crate::cc_settings::cc_settings_path_for_workspace(args.workspace_path);
        if let Err(e) = crate::cc_settings::write_cc_settings(args.workspace_path).await {
            crate::log_legacy!(
                "[ClaudeCode] failed to write cc-settings.json at {}: {}. Hooks will not fire and data/ is not granted",
                cc_settings_path.display(),
                e
            );
        }

        let (review_state, sandbox) = if args.read_only_review {
            let private = Sandbox::prepare_review_tempdir(
                "lucidos-claude-review-",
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

        warm_claude_version(&args).await;
        let CcCommand {
            mut cmd,
            system_prompt_file,
            session_settings_file,
            startup_follow_up,
        } = build_command_with_settings(
            &args,
            cli_dir,
            &cc_settings_path,
            &sandbox,
            review_state.as_ref().map(|dir| dir.path()),
        )?;
        let observation = FailureObservation::from_command(&cmd, args.thread_id);
        let agent_run = args.agent_run.clone();
        let stream_state = CcStreamState::for_session(args.read_only_review);
        let secrets = command_secret_values(&cmd);
        let mut child = crate::runtime::spawn_env::spawn_below_engine(&mut cmd)?;
        let mut stdin = child.stdin.take().ok_or("Failed to capture stdin")?;
        let stdout = child.stdout.take().ok_or("Failed to capture stdout")?;
        let stderr = StderrTail::spawn(
            child.stderr.take().ok_or("Failed to capture stderr")?,
            secrets,
        );

        let (events_tx, events_rx) = mpsc::unbounded_channel::<AgentEvent>();
        let (input_tx, input_rx) = mpsc::unbounded_channel::<AgentInput>();
        let (control_tx, control_rx) = mpsc::unbounded_channel::<ControlRequest>();
        let (withdraw_tx, withdraw_rx) = mpsc::unbounded_channel::<WithdrawRequest>();

        let initial_session_id = args.resume_session_id.map(str::to_string);
        let session_context = args.owed_session_context();
        let notes_reminder = crate::notes::owed_notes_reminder(&args);
        // Ask the SAME process that will serve the session. Its effective
        // account includes managed policy and wrapper/container routing.
        // Older CLIs may not answer; usage remains explicitly unresolved.
        if !matches!(
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                stdin
                    .write_all(cc_billing_requests_json().as_bytes())
                    .await?;
                stdin.flush().await
            })
            .await,
            Ok(Ok(()))
        ) {
            log_legacy!("[ClaudeCode] billing initialize could not be written");
        }
        tokio::spawn(async move {
            driver_task(
                child,
                stdin,
                BufReader::new(stdout),
                stderr,
                events_tx,
                input_rx,
                control_rx,
                withdraw_rx,
                cancel,
                initial_session_id,
                session_context,
                notes_reminder,
                stream_state,
                startup_follow_up,
                observation,
            )
            .await;
            drop(system_prompt_file);
            drop(session_settings_file);
            drop(review_state);
            agent_run.finish(GROUP_TEARDOWN_GRACE).await;
        });

        Ok(RunningAgent {
            kind: CodingAgent::ClaudeCode,
            events_rx,
            input_tx,
            control_tx,
            // CC permissions flow out-of-band: its MCP permission-prompt
            // subprocess POSTs /api/v1/internal/permission-prompt directly.
            permission_rx: None,
            question_rx: None,
            withdraw_tx,
        })
    }
}

/// Resolve the `claude` executable for spawn. The user-configured override wins
/// outright (the spawn path already validated it, see
/// `spawn_env::resolve_binary_override`), then the common install locations,
/// then a bare PATH lookup.
///
/// Probing is needed because the CC native installer symlinks
/// `$HOME/.local/bin/claude`, and an engine launched by launchd or an IDE
/// inherits a PATH without `~/.local/bin`. A bare `Command::new("claude")` then
/// ENOENTs even though the binary is installed. The probe list mirrors
/// `resolve_codex_binary`: native installer, the older `~/.claude/local`
/// install, then the Homebrew prefixes. Bare `"claude"` is last, so
/// `Command::spawn` does its own PATH lookup for npm globals and custom
/// symlinks. `home` is injected to keep the function pure and testable.
pub(crate) use crate::models::resolve_claude_binary;

/// Resolve the absolute path to the `lucidos` CLI binary that backs the CC
/// permission-prompt MCP server (`lucidos mcp-permission-server`).
///
/// Prefer the bundled binary next to the engine (`cli_dir`, found by
/// `find_lucidos_cli_dir`), else a `PATH` lookup. Returns a descriptive `Err`
/// when neither has it, so the spawn fails at once instead of surfacing as a
/// silent "Available MCP tools: none" mid-stream abort. The most common cause
/// is a packaged build that bundles `lucidos-engine` but forgets the sibling
/// `lucidos` CLI.
///
/// `path_env` is injected to keep the lookup pure and testable.
fn resolve_lucidos_binary_in(
    cli_dir: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(dir) = cli_dir {
        let candidate = dir.join(LUCIDOS_BIN_NAME);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    if let Some(found) =
        crate::runtime::spawn_env::find_on_path(std::ffi::OsStr::new(LUCIDOS_BIN_NAME), path_env)
    {
        return Ok(found);
    }
    Err(format!(
        "the bundled `{bin}` CLI (required for the Claude Code permission-prompt \
         MCP server) was not found next to the engine binary nor on PATH — a \
         packaged build must ship `{bin}` alongside `lucidos-engine`",
        bin = LUCIDOS_BIN_NAME
    )
    .into())
}

fn resolve_lucidos_binary(
    cli_dir: Option<&Path>,
) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    resolve_lucidos_binary_in(cli_dir, std::env::var_os("PATH").as_deref())
}

/// Byte-idle deadline we hand Claude Code for its own streaming watchdog, in
/// milliseconds. 30 minutes, the maximum CC accepts (it clamps
/// `CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS` to `[10_000, 1_800_000]`).
///
/// CC aborts a turn when no bytes arrive on the SSE body for its deadline,
/// which defaults to 300_000 ms. It does not recover: no non-streaming
/// fallback, and at most one retry. A large cache-cold prompt can be silent
/// on the wire for longer than that.
///
/// The point is to push CC's deadline PAST the engine's own silence detectors
/// (`agent_session::lifecycle::WATCHDOG_INACTIVITY_LIMIT_MS` and
/// `agent_session::external_watchdog::EXTERNAL_WATCHDOG_LIMIT_MS`), whose
/// response is a non-destructive kill plus auto-resume. The shorter deadline
/// decides the outcome, so CC's must be the outer one. Disabling CC's
/// watchdog outright would remove the backstop it was shipped to be.
///
/// Temporary measure, see `docs/temporary-measures.md`
/// ("CC byte-idle deadline raised past the engine watchdog") and
/// `docs/investigations/2026-08-02-cc-stream-idle-timeout.md`.
const CC_BYTE_STREAM_IDLE_TIMEOUT_MS: u64 = 30 * 60 * 1000;

/// A `claude` command and the private files it names.
///
/// The prompt never rides on argv. Linux caps one argv string at 128 KiB, and
/// a long thread's history outgrows that, so every spawn would fail with
/// `E2BIG` for good. Argv is also world-readable in `/proc/<pid>/cmdline`.
/// Each file is 0600 and is deleted on drop, so hold this until the child exits.
struct CcCommand {
    cmd: SandboxedCommand,
    system_prompt_file: Option<tempfile::TempPath>,
    /// The settings that exclude the startup files, when they ride in the
    /// system prompt instead.
    session_settings_file: Option<tempfile::TempPath>,
    /// What the driver owes the startup ledger once the session id is known.
    startup_follow_up: Option<StartupFollowUp>,
}

/// Where a session's private files live: its system prompt and its settings.
/// Inside the workspace rather than the shared temp dir, so this engine's boot
/// sweep owns every file in it.
fn session_files_dir(workspace: &Path) -> PathBuf {
    workspace.join(".lucidos/cc-system-prompts")
}

/// Write `content` to a fresh file only its owner can read.
fn write_private_file(
    workspace: &Path,
    prefix: &str,
    suffix: &str,
    content: &str,
) -> std::io::Result<tempfile::TempPath> {
    let dir = session_files_dir(workspace);
    std::fs::create_dir_all(&dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(suffix)
        .tempfile_in(&dir)?;
    std::io::Write::write_all(&mut file, content.as_bytes())?;
    Ok(file.into_temp_path())
}

/// How a session handles Claude Code's startup instructions
/// (`startup_instructions`).
struct StartupPlan {
    /// The `--settings` file: the base file with the startup files excluded.
    /// `None` keeps the base file.
    settings_file: Option<tempfile::TempPath>,
    /// What follows the Lucidos prompt in the appended file.
    block: Option<String>,
    follow_up: Option<StartupFollowUp>,
}

impl StartupPlan {
    fn keep(follow_up: Option<StartupFollowUp>) -> Self {
        Self {
            settings_file: None,
            block: None,
            follow_up,
        }
    }
}

/// Read `claude --version` before building startup instructions so command
/// construction only needs the cached banner.
async fn warm_claude_version(args: &SpawnArgs<'_>) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let Ok(claude_bin) =
        resolve_claude_binary(home.as_deref(), args.binary_override.map(Path::new))
    else {
        return; // Command construction reports the install error.
    };
    startup_instructions::probe_claude_version(&claude_bin, &args.sandbox).await;
}

/// The directory Claude Code reads its user file and transcripts from.
fn session_config_dir(args: &SpawnArgs<'_>) -> Option<PathBuf> {
    use crate::engine::session_queries::{default_claude_config_dir, live_claude_config_dir};
    match args.account_pin {
        Some(pin) => Some(pin.dir().to_string()),
        None => live_claude_config_dir(args.user_env_vars).or_else(default_claude_config_dir),
    }
    .map(PathBuf::from)
}

/// Move the startup instructions into the system prompt when the ledger has
/// verified their key, else leave them to Claude Code. A move that cannot be
/// set up leaves them to Claude Code too, so no session runs without them.
///
/// A spawn with no Lucidos prompt, such as a model probe, has nothing for the
/// block to follow, and keeps Claude Code's loading.
///
/// Temporary: removable once Claude Code caches CLAUDE.md across sessions
/// (docs/temporary-measures.md, "Claude Code startup instructions ride the
/// system prompt").
fn plan_startup(
    args: &SpawnArgs<'_>,
    claude_bin: &std::ffi::OsStr,
    home: Option<&Path>,
    base_settings: &Path,
) -> StartupPlan {
    let (Some(_), Some(config_dir)) = (args.system_prompt, session_config_dir(args)) else {
        return StartupPlan::keep(None);
    };
    let version = claude_version(claude_bin);
    let decision = startup_instructions::decide(
        args.workspace_path,
        args.worktree_path,
        &config_dir,
        home,
        version.as_deref(),
        args.resume_session_id,
    );
    let moved = match decision {
        StartupDecision::Move(moved) => moved,
        StartupDecision::Keep(check) => {
            return StartupPlan::keep(check.map(StartupFollowUp::Check));
        }
    };
    match write_session_settings(args.workspace_path, base_settings, &moved.excluded) {
        Ok(file) => StartupPlan {
            settings_file: Some(file),
            block: Some(moved.block),
            follow_up: Some(StartupFollowUp::moved(args.workspace_path)),
        },
        Err(e) => {
            log_legacy!(
                "[ClaudeCode] could not exclude the startup files: {}. Claude Code loads them.",
                e
            );
            StartupPlan::keep(None)
        }
    }
}

/// The base settings plus `claudeMdExcludes`, in a private file.
fn write_session_settings(
    workspace: &Path,
    base: &Path,
    excluded: &[String],
) -> Result<tempfile::TempPath, Box<dyn std::error::Error + Send + Sync>> {
    let mut settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(base)?)?;
    settings
        .as_object_mut()
        .ok_or("the settings file is not a JSON object")?
        .insert("claudeMdExcludes".into(), excluded.into());
    Ok(write_private_file(
        workspace,
        "settings-",
        ".json",
        &settings.to_string(),
    )?)
}

/// Delete the session files an earlier engine left behind. An engine
/// that exits never drops its live sessions' file guards.
///
/// Call at boot, before any session spawns. A file younger than a minute may
/// already belong to this engine, so it waits for the next boot.
pub fn sweep_stale_session_files(workspace: &Path) {
    let Ok(entries) = std::fs::read_dir(session_files_dir(workspace)) else {
        return;
    };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|modified| modified < cutoff);
        if stale {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                log_legacy!(
                    "[ClaudeCode] failed to delete stale system prompt file {}: {}",
                    entry.path().display(),
                    e
                );
            }
        }
    }
}

/// Build the `claude` Command with all flags and env vars. Extracted so unit
/// tests can inspect args/env without spawning. `cli_dir` is the directory
/// containing the `lucidos` binary, prepended to PATH; pass `None` to skip.
fn build_command(args: &SpawnArgs<'_>, cli_dir: Option<&Path>) -> std::io::Result<CcCommand> {
    build_command_with_settings(
        args,
        cli_dir,
        &crate::cc_settings::cc_settings_path_for_workspace(args.workspace_path),
        &args.sandbox,
        None,
    )
}

/// [`build_command`] under a given `--settings` file. Only a side question
/// passes its own: settings hold hooks and directories, never the tool list,
/// so both commands keep one prompt prefix.
fn build_command_with_settings(
    args: &SpawnArgs<'_>,
    cli_dir: Option<&Path>,
    settings: &Path,
    sandbox: &Sandbox,
    review_temp_dir: Option<&Path>,
) -> std::io::Result<CcCommand> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let claude_bin = resolve_claude_binary(home.as_deref(), args.binary_override.map(Path::new))?;
    let mut startup = plan_startup(args, &claude_bin, home.as_deref(), settings);
    if args.coding_agent_kind == crate::engine::thread_events::CodingAgentKind::Lucidos
        && args.worktree_path.join(".git").is_file()
    {
        let project_settings =
            std::fs::read_to_string(args.worktree_path.join(".claude/settings.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .unwrap_or_default();
        let missing: Vec<_> = ["Edit", "Write"]
            .into_iter()
            .filter(|tool| !crate::cc_settings::has_plan_gate(&project_settings, tool))
            .collect();
        if !missing.is_empty() {
            let base = startup.settings_file.as_deref().unwrap_or(settings);
            let mut flags: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(base)?)?;
            let hooks = flags["hooks"]["PreToolUse"].as_array_mut().ok_or_else(|| {
                std::io::Error::other("managed settings lost their PreToolUse hooks")
            })?;
            for tool in missing {
                hooks.push(serde_json::json!({
                    "matcher": tool,
                    "hooks": [{"type": "command", "command": "lucidos cc-plan-gate"}],
                }));
            }
            startup.settings_file = Some(write_private_file(
                args.workspace_path,
                "settings-",
                ".json",
                &flags.to_string(),
            )?);
        }
    }
    if sandbox.is_enforced() && !args.read_only_review {
        prepare_config_folder(home.as_deref());
    }
    let managed_binary = crate::managed::is_managed(home.as_deref(), Path::new(&claude_bin));
    let mut cmd = sandbox.command(claude_bin)?;
    // The user's `coding_agent_claude_permission_mode`, defaulting to
    // acceptEdits: in-cwd writes auto-approve, and out-of-cwd writes plus Bash
    // route through --permission-prompt-tool to a PermissionCard. The flag is
    // passed unconditionally, and CC takes the CLI value over any settings
    // file. So this is the only place the mode can be chosen.
    let permission_mode = resolve_permission_mode(args.permission_mode);
    let permission_mode_flag = if args.read_only_review {
        "plan"
    } else {
        permission_mode.flag()
    };
    if let Some(sid) = args.resume_session_id {
        cmd.arg("--print").arg("--resume").arg(sid);
    }
    cmd.arg("--input-format")
        .arg("stream-json")
        .arg("--output-format")
        .arg("stream-json")
        .arg("--verbose")
        // Claude Code echoes each stdin input when it consumes it. That echo is
        // the only proof an input was read (ADR 0268).
        .arg("--replay-user-messages")
        .arg("--permission-mode")
        .arg(permission_mode_flag)
        .arg("--permission-prompt-tool")
        .arg(CC_PERMISSION_PROMPT_TOOL)
        // Normal sessions add the permission server alongside the owner's MCP
        // sources (ADR 0398). Reviews only load this managed server.
        .arg("--mcp-config")
        .arg(permission_mcp_config_json(cli_dir))
        .arg("--settings")
        .arg(startup.settings_file.as_deref().unwrap_or(settings));
    for dir in args.additional_directories {
        cmd.arg("--add-dir").arg(dir);
    }
    if args.additional_directories.is_empty() {
        cmd.env_remove(CC_ADDITIONAL_DIRECTORIES_ENV);
    } else {
        let dirs: Vec<_> = args
            .additional_directories
            .iter()
            .map(|dir| dir.to_string_lossy())
            .collect();
        cmd.env(
            CC_ADDITIONAL_DIRECTORIES_ENV,
            serde_json::Value::from(dirs).to_string(),
        );
    }
    cmd.current_dir(args.worktree_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env_remove("CLAUDECODE");
    // Always request partial-message streaming, on fresh AND resumed sessions.
    // The `stream_event` deltas become `AgentEvent::StreamActivity` liveness
    // pings that keep the watchdog's inactivity clock fresh through one long
    // step. Omit it on `--resume` and the heartbeat ticks only at step
    // boundaries, so the watchdog kills long unattended steps mid-work. The
    // flag is a streaming-output option, orthogonal to `--resume`.
    cmd.arg("--include-partial-messages");

    if args.read_only_review {
        cmd.arg("--setting-sources")
            .arg("")
            .arg("--strict-mcp-config")
            .arg("--no-session-persistence")
            .arg("--tools")
            .arg("Bash,Read,Glob,Grep")
            .arg("--json-schema")
            .arg(crate::engine::review_verdict::REVIEW_FINDINGS_SCHEMA_JSON);
    } else if let Some(tools) = args.allowed_tools {
        cmd.arg("--allowedTools").arg(tools);
    }
    cmd.arg("--disallowedTools").arg(DISALLOWED_TOOLS.join(","));
    if let Some(m) = args.model {
        cmd.arg("--model").arg(m);
    }
    let system_prompt_file = args
        .system_prompt
        .map(|prompt| {
            let appended = match &startup.block {
                Some(block) => format!("{prompt}\n\n{block}"),
                None => prompt.to_string(),
            };
            write_private_file(args.workspace_path, "system-prompt-", ".md", &appended)
        })
        .transpose()?;
    if let Some(file) = &system_prompt_file {
        cmd.arg("--append-system-prompt-file").arg(file);
    }
    // Agent-independent Lucidos env contract (workspace, host protection,
    // database handle, subprocess origin, spawn metadata, compile env, PATH), shared
    // with every other AgentRuntime via `spawn_env::apply_lucidos_env`.
    apply_lucidos_env(
        &mut cmd,
        args,
        cli_dir,
        sandbox.compile_cache(),
        "ClaudeCode",
    );
    if managed_binary {
        cmd.env(crate::managed::DISABLE_UPDATES_ENV, "1");
    }
    // Push CC's own byte-idle streaming deadline out past the engine's
    // inactivity watchdog, so a provider stall auto-resumes instead of killing
    // the turn. See `CC_BYTE_STREAM_IDLE_TIMEOUT_MS` for the full reasoning.
    //
    // A tunable default, not a contract, so a workspace env var of the same name
    // wins. Set AFTER `apply_lucidos_env`, which strips a deleted workspace var
    // and would take this default with it if it were written first.
    const IDLE_TIMEOUT_ENV: &str = "CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS";
    if !args
        .user_env_vars
        .iter()
        .any(|(k, _)| k == IDLE_TIMEOUT_ENV)
    {
        cmd.env(IDLE_TIMEOUT_ENV, CC_BYTE_STREAM_IDLE_TIMEOUT_MS.to_string());
    }
    // The auto-compact trial's window, after `apply_lucidos_env` for the same
    // reason. `auto_compact_trial::decide` already yields to a workspace value.
    // A temporary measure: docs/temporary-measures.md § "Auto-compact trial".
    if let Some(window) = args.auto_compact.and_then(|s| s.engine_window()) {
        cmd.env(
            crate::auto_compact_trial::AUTO_COMPACT_WINDOW_ENV,
            window.to_string(),
        );
    }
    // Replay the thread's account pin. Set AFTER `apply_lucidos_env`, which
    // applied any user-managed `CLAUDE_CONFIG_DIR` first, so the pin wins. An
    // unset pin must stay unset: Claude Code reads another keychain entry and
    // another `.claude.json` once the variable exists, even at its default
    // path, and then reports "Not logged in".
    apply_account_pin(&mut cmd, args.account_pin);
    if sandbox.is_enforced() {
        if args.read_only_review {
            point_review_at_config_folder(&mut cmd, home.as_deref());
        } else {
            move_config_into_a_folder(&mut cmd, home.as_deref());
        }
    }
    if let Some(review_root) = review_temp_dir {
        let review_root = apply_review_temp_env(&mut cmd, review_root)?;
        // Claude Code ignores TMPDIR/TEMP/TMP for its per-uid temp folder
        // (`/tmp/claude-<uid>/...`) and only respects `CLAUDE_CODE_TMPDIR`.
        // Without this, every Bash call fails with EPERM under `StrictReview`.
        cmd.env("CLAUDE_CODE_TMPDIR", review_root);
    }
    // The effort the thread records is the effort CC runs at. So it goes AFTER
    // `apply_lucidos_env`, where a workspace `CLAUDE_CODE_EFFORT_LEVEL` cannot
    // overwrite a pin.
    if let Some(effort) = args.reasoning_effort {
        cmd.env("CLAUDE_CODE_EFFORT_LEVEL", effort);
    }
    // Auto mode's opt-in, for the same reason and by the same rule as the pin
    // above: engine-owned, so it goes AFTER `apply_lucidos_env` and a stale
    // user-managed value cannot strand a session whose preference says auto.
    // Set ONLY for auto, so the variable stays an explicit opt-in.
    if permission_mode.needs_auto_opt_in() {
        cmd.env(AUTO_MODE_OPT_IN_ENV, "1");
    }
    // A background job dies with the turn, yet Claude Code promises the model
    // a notification for one. Engine-owned, so it also goes AFTER
    // `apply_lucidos_env` (ADR 0358).
    cmd.env(BACKGROUND_TASKS_OFF_ENV, "1");
    // The engine permission handler waits indefinitely for the user, matching
    // `AskUserQuestion`. CC has TWO separate MCP timeouts that both have to be
    // lifted, otherwise whichever is shorter forces a retry that surfaces a
    // duplicate prompt:
    //   * `MCP_TOOL_TIMEOUT`, the per-tool-call cap, defaulting to about 28h.
    //   * `MCP_TIMEOUT`, the per-RPC cap, defaulting to 30s.
    // The 30-second `MCP_TIMEOUT` default is what produced an infinite loop of
    // identical permission cards: CC's MCP client cancelled the permission RPC,
    // the engine gc'd the orphaned waiter, and CC's model retried the original
    // tool. Both are set to the user-answer wait, in milliseconds.
    let user_answer_wait_ms = (crate::cc_settings::USER_ANSWER_WAIT_SECS * 1000).to_string();
    cmd.env("MCP_TOOL_TIMEOUT", &user_answer_wait_ms);
    cmd.env("MCP_TIMEOUT", &user_answer_wait_ms);
    // No macOS TCC responsibility disclaim is attempted here, and adding one
    // back would be inert: a `pre_exec` hook forces the `fork()` path, where the
    // only effective knob is never consulted. See ADR 0075.
    Ok(CcCommand {
        cmd,
        system_prompt_file,
        session_settings_file: startup.settings_file,
        startup_follow_up: startup.follow_up,
    })
}

/// Keep a sandboxed session's config file in a folder, on Linux. With no
/// `CLAUDE_CONFIG_DIR`, Claude Code saves `~/.claude.json` by atomic rename
/// directly in `$HOME`, and Landlock refuses that (decision 11 of
/// `docs/plans/2026-11-10-os-sandbox-for-agent-subprocesses.md`).
///
/// `CLAUDE_CONFIG_DIR=~/.claude` moves the file into that folder. Linux keeps
/// the login and the transcripts there already, so neither moves. Lucidos
/// copies `~/.claude.json` across once.
#[cfg(target_os = "linux")]
fn move_config_into_a_folder(cmd: &mut SandboxedCommand, home: Option<&Path>) {
    const VAR: &str = "CLAUDE_CONFIG_DIR";
    let Some(home) = home else { return };
    let explicit = match cmd.as_std().get_envs().find(|(key, _)| *key == VAR) {
        Some((_, value)) => value.is_some_and(|value| !value.is_empty()),
        None => std::env::var_os(VAR).is_some_and(|value| !value.is_empty()),
    };
    if explicit {
        return;
    }
    let dir = home.join(".claude");
    let config = dir.join(".claude.json");
    let legacy = home.join(".claude.json");
    if !config.exists() && legacy.exists() {
        if let Err(e) = std::fs::copy(&legacy, &config) {
            crate::log_legacy!("[ClaudeCode] Could not copy ~/.claude.json into ~/.claude: {e}");
        }
    }
    cmd.env(VAR, dir);
}

#[cfg(target_os = "linux")]
fn point_review_at_config_folder(cmd: &mut SandboxedCommand, home: Option<&Path>) {
    const VAR: &str = "CLAUDE_CONFIG_DIR";
    let Some(home) = home else { return };
    let explicit = match cmd.as_std().get_envs().find(|(key, _)| *key == VAR) {
        Some((_, value)) => value.is_some_and(|value| !value.is_empty()),
        None => std::env::var_os(VAR).is_some_and(|value| !value.is_empty()),
    };
    if explicit {
        return;
    }
    let dir = home.join(".claude");
    if dir.join(".claude.json").exists() {
        cmd.env(VAR, dir);
    }
}

#[cfg(not(target_os = "linux"))]
fn point_review_at_config_folder(_cmd: &mut SandboxedCommand, _home: Option<&Path>) {}

/// Make `~/.claude` before the sandbox is built. Landlock grants a folder that
/// exists then, and one made later only inherits `$HOME`'s list right.
#[cfg(target_os = "linux")]
fn prepare_config_folder(home: Option<&Path>) {
    let Some(home) = home else { return };
    if let Err(e) = std::fs::create_dir_all(home.join(".claude")) {
        crate::log_legacy!("[ClaudeCode] Could not create ~/.claude for the sandbox: {e}");
    }
}

/// A seatbelt lets Claude Code save `~/.claude.json` where it is.
#[cfg(not(target_os = "linux"))]
fn move_config_into_a_folder(_cmd: &mut SandboxedCommand, _home: Option<&Path>) {}

#[cfg(not(target_os = "linux"))]
fn prepare_config_folder(_home: Option<&Path>) {}

pub(super) fn auth_command(
    args: &SpawnArgs<'_>,
) -> std::io::Result<crate::runtime::agent_sandbox::SandboxedCommand> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let binary = resolve_claude_binary(home.as_deref(), args.binary_override.map(Path::new))?;
    let cli_dir = crate::runtime::lucidos_cli::lucidos_cli_dir();
    let managed_binary = crate::managed::is_managed(home.as_deref(), Path::new(&binary));
    let mut cmd = args.sandbox.command(binary)?;
    apply_lucidos_env(
        &mut cmd,
        args,
        cli_dir,
        args.sandbox.compile_cache(),
        "ClaudeCodeAuth",
    );
    if managed_binary {
        cmd.env(crate::managed::DISABLE_UPDATES_ENV, "1");
    }
    apply_account_pin(&mut cmd, args.account_pin);
    if args.sandbox.is_enforced() {
        move_config_into_a_folder(&mut cmd, home.as_deref());
    }
    cmd.current_dir(args.worktree_path)
        .env_remove("CLAUDECODE")
        .kill_on_drop(true);
    Ok(cmd)
}

pub fn auth_status_command(
    args: &SpawnArgs<'_>,
) -> std::io::Result<crate::runtime::agent_sandbox::SandboxedCommand> {
    let mut cmd = auth_command(args)?;
    cmd.args(["auth", "status", "--json"])
        .stdout(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Ok(cmd)
}

/// Replay a thread's account pin onto `cmd`.
fn apply_account_pin(cmd: &mut SandboxedCommand, pin: Option<&AccountPin>) {
    match pin {
        Some(AccountPin::ExplicitConfigDir { dir }) => {
            cmd.env("CLAUDE_CONFIG_DIR", dir);
        }
        Some(AccountPin::DefaultConfigDir { .. }) => {
            cmd.env_remove("CLAUDE_CONFIG_DIR");
        }
        None => {}
    }
}

/// Which of Claude Code's own permission modes a session runs in, resolved
/// from the `coding_agent_claude_permission_mode` preference.
///
/// Only two of CC's six are offered. `bypassPermissions` removes the card
/// outright, `plan` cannot write, and `default` is strictly worse than
/// `acceptEdits` here because it stops auto-approving in-worktree writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CcPermissionMode {
    /// In-worktree writes auto-approve; everything else raises a card.
    AcceptEdits,
    /// CC's safety classifier approves routine actions instead of carding.
    Auto,
}

/// Env var CC requires before it will enter auto mode on any provider other
/// than Anthropic's first party, such as Vertex, Bedrock or a gateway. Without
/// it CC's gate drops the session to `default`, which cards MORE than
/// `acceptEdits` does.
const AUTO_MODE_OPT_IN_ENV: &str = "CLAUDE_CODE_ENABLE_AUTO_MODE";

/// Removes `run_in_background` from the `Bash` and `Agent` schemas, and makes a
/// timed-out command fail rather than move to the background.
const BACKGROUND_TASKS_OFF_ENV: &str = "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS";

/// Claude Code tools that run a shell command. The permission check judges each
/// as a command, and no saved line for one reaches Claude Code.
pub(crate) const SHELL_TOOLS: [&str; 3] = ["Bash", "Monitor", "PowerShell"];

/// Claude Code tools no session gets. Most promise later work, in a process the
/// engine ends with the turn. `PowerShell` is a shell the command check cannot
/// read. Every spawn disallows them, side questions included, so the tool list
/// and the prompt prefix stay shared (ADR 0535).
pub(crate) const DISALLOWED_TOOLS: [&str; 7] = [
    "Monitor",
    "PowerShell",
    "ScheduleWakeup",
    "Workflow",
    "CronCreate",
    "CronDelete",
    "CronList",
];

/// The session's `--add-dir` list as a JSON array of strings. Claude Code reads
/// agent definitions from those directories, and the hook payload does not
/// name them, so `lucidos cc-agent-guard` reads them here.
const CC_ADDITIONAL_DIRECTORIES_ENV: &str = "LUCIDOS_CC_ADDITIONAL_DIRECTORIES";

impl CcPermissionMode {
    /// CC's own spelling, for `--permission-mode`.
    pub(crate) fn flag(self) -> &'static str {
        match self {
            Self::AcceptEdits => "acceptEdits",
            Self::Auto => "auto",
        }
    }

    /// Whether this mode needs [`AUTO_MODE_OPT_IN_ENV`] set.
    pub(crate) fn needs_auto_opt_in(self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// Read the stored preference value as a mode.
///
/// The handle resolves an unset or unrecognised value to the catalog default,
/// `accept-edits`. Never to `auto`, which nobody asked for, and never to CC's
/// `default`, which cards more. Every arm names a catalog value, so a renamed
/// value cannot hide behind a catch-all.
pub(crate) fn resolve_permission_mode(preference: Option<&str>) -> CcPermissionMode {
    let mode = crate::prefs::CODING_AGENT_CLAUDE_PERMISSION_MODE.resolve(preference);
    match mode.as_str() {
        "accept-edits" => CcPermissionMode::AcceptEdits,
        "auto" => CcPermissionMode::Auto,
        // `every_catalogued_permission_mode_maps` walks the catalog's list.
        other => unreachable!("the catalog admits no permission mode {other:?}"),
    }
}

/// MCP server name Claude Code mounts `lucidos mcp-permission-server` under
/// (the `mcpServers` key in [`permission_mcp_config_json`]). CC prefixes every
/// MCP tool with `mcp__<server>__`, so this is also the first half of both wire
/// names below. Codex mounts the SAME binary under the name `lucidos`, so its
/// question tool ([`super::MCP_ASK_USER_QUESTION_TOOL`]) has a different wire
/// name for the same server-side tool.
const CC_PERMISSION_MCP_SERVER: &str = "lucidos_perm";

/// The tool CC is pointed at with `--permission-prompt-tool`: every gated tool
/// call arrives here and is forwarded to `/api/v1/internal/permission-prompt`.
pub use crate::runtime::agent_runtime::CC_PERMISSION_PROMPT_TOOL;

/// The question tool as CC sees it. Same server-side `ask_user_question` Codex
/// calls, under CC's mount name, so it is a THIRD wire name for one flow.
///
/// It is reachable because CC's `--mcp-config` advertises every tool the server
/// lists, and the server lists both `approve` and `ask_user_question`. So a CC
/// session can raise a QuestionCard through here rather than through its native
/// `AskUserQuestion`. Everything keyed on the name has to know that:
/// [`super::is_user_question_tool`] is the one place that decides.
pub use crate::runtime::agent_runtime::CC_MCP_ASK_USER_QUESTION_TOOL;

/// Claude Code's OWN built-in question tool, intercepted by the PreToolUse hook
/// in `crate::cc_settings` rather than routed over MCP. Not prefixed,
/// because it is not an MCP tool.
pub use crate::runtime::agent_runtime::CC_NATIVE_ASK_USER_QUESTION_TOOL;

/// Build the `--mcp-config` JSON for the lucidos permission server. CC spawns
/// `lucidos mcp-permission-server` over stdio; the server reads
/// `LUCIDOS_THREAD_ID` and `LUCIDOS_WORKSPACE` from the inherited env.
///
/// `--permission-only` narrows the server to its `approve` tool. The same
/// binary also serves Codex's `ask_user_question`, and CC has no per-server
/// tool filter. Without the flag, that tool lands in CC's list as a duplicate
/// of its native `AskUserQuestion`. Calling it then raises a permission card,
/// because CC routes every MCP tool through `--permission-prompt-tool`.
///
/// Asking the user a question is not a permission-worthy act: the tool does not
/// belong to this backend. See `mcp_permission_server::ToolSet` for the other
/// half of the split.
///
/// `command` is the ABSOLUTE path to the resolved `lucidos` binary, not the
/// bare name. The MCP server must not depend on the engine's modified `PATH`
/// surviving the spawn chain through `claude` into the server. `spawn()` has
/// already `?`-checked the same resolution, so the bare-name fallback here only
/// keeps this builder infallible.
fn permission_mcp_config_json(cli_dir: Option<&Path>) -> String {
    let command = resolve_lucidos_binary(cli_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| LUCIDOS_BIN_NAME.to_string());
    serde_json::json!({
        "mcpServers": {
            CC_PERMISSION_MCP_SERVER: {
                "command": command,
                "args": ["mcp-permission-server", "--permission-only"]
            }
        }
    })
    .to_string()
}

/// Format a user input as the JSON line CC expects on stdin. `session_id` is
/// the Claude Code session id (from the latest Init event, or the resumed id).
async fn format_user_input(input: &AgentInput, session_id: Option<&str>) -> String {
    let content = user_content(&input.text, &input.images, false).await;
    let msg = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content,
        },
        "session_id": session_id.unwrap_or("default"),
        "parent_tool_use_id": null,
        "uuid": input.uuid,
    });
    let mut line = serde_json::to_string(&msg).expect("user input serializes");
    line.push('\n');
    line
}

/// Write one line to CC's stdin and flush it. `false` means the pipe is gone
/// and the driver should stop; the failure is logged here.
async fn write_stdin_line(stdin: &mut ChildStdin, line: &str, what: &str) -> bool {
    if let Err(e) = stdin.write_all(line.as_bytes()).await {
        log_legacy!("[ClaudeCode] failed to write {} to stdin: {}", what, e);
        return false;
    }
    if let Err(e) = stdin.flush().await {
        log_legacy!("[ClaudeCode] failed to flush stdin after {}: {}", what, e);
        return false;
    }
    true
}

/// True when an exit status indicates the process was killed by a signal.
/// Either the kernel delivered it (`status.signal()` is set), or the child
/// followed the Node.js `128 + signum` convention after handling it.
/// Distinguishes a stray external kill (auto-resumable) from a clean exit.
/// Mirrors the case analysis in `format_exit_status`, and lives next to it so
/// the two stay in lockstep.
#[cfg(unix)]
pub(crate) fn exit_indicates_signal_kill(status: &std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    if status.signal().is_some() {
        return true;
    }
    matches!(status.code(), Some(code) if (129..=159).contains(&code))
}

#[cfg(not(unix))]
pub(crate) fn exit_indicates_signal_kill(_status: &std::process::ExitStatus) -> bool {
    false
}

/// Decode a `child.wait()` result into a debuggable string. `{:?}` on
/// `ExitStatus` prints `unix_wait_status(36608)`, useless when a
/// session-ending CC death lands in production logs. Three cases:
///
/// * `exit=N`: a clean exit with code `N` below the signal-convention range.
/// * `exit=N (probable SIGNAME)`: the Node.js convention, where a child with a
///   signal handler re-exits `128 + signum` after cleanup. The hint reads the
///   cryptic 143 and 137 codes back as SIGTERM and SIGKILL at log-read time.
/// * `signal=NAME (N)` / `signal=N`: the kernel delivered the signal as
///   cause-of-death, so the child never got to clean up.
///
/// `signal_name` falls through to bare numbers for anything unmapped, so the
/// Forward the events of one stdout line. Every path that reads stdout calls
/// this, so a line read while the child exits is treated like any other.
///
/// Init names the session id. The first turn's result settles what the session
/// owes the startup ledger: a verdict on its key, or a record that it moved.
/// That follow-up runs once and off the async workers. Its failure never
/// reaches the turn. Returns false once the consumer is gone.
fn forward_stdout_events(
    events: Vec<AgentEvent>,
    session_id: &mut Option<String>,
    startup_follow_up: &mut Option<StartupFollowUp>,
    events_tx: &mpsc::UnboundedSender<AgentEvent>,
    observation: FailureObservation,
) -> bool {
    for ev in events {
        if matches!(&ev, AgentEvent::Result { error: Some(_), .. }) {
            observation.record(true);
        }
        if let AgentEvent::Init {
            session_id: sid, ..
        } = &ev
        {
            *session_id = Some(sid.clone());
        }
        if let (AgentEvent::Result { .. }, Some(session_id)) = (&ev, session_id.clone()) {
            if let Some(follow_up) = startup_follow_up.take() {
                tokio::task::spawn_blocking(move || follow_up.run(&session_id));
            }
        }
        if events_tx.send(ev).is_err() {
            return false;
        }
    }
    true
}

enum PreparedInput {
    Ready { led: AgentInput, line: String },
    Interrupted,
    Cancelled,
}

fn emit_synthetic_interrupted(events_tx: &mpsc::UnboundedSender<AgentEvent>) {
    let _ = events_tx.send(AgentEvent::Result {
        text: String::new(),
        duration_ms: 0,
        error: None,
        provider_error: None,
        turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Interrupted)),
    });
}

/// Shape `input` behind owed leads and format it for CC's stdin while still
/// honoring cancellation and soft interrupts. Leads stay owed until the caller
/// writes the formatted line, so a rejected input never consumes them.
#[allow(clippy::too_many_arguments)]
async fn prepare_user_input(
    input: AgentInput,
    session_id: Option<&str>,
    session_context: &SessionContextDue,
    notes_reminder: &mut NotesReminderDue,
    stream_state: &mut CcStreamState,
    stdin: &mut ChildStdin,
    control_rx: &mut mpsc::UnboundedReceiver<ControlRequest>,
    events_tx: &mpsc::UnboundedSender<AgentEvent>,
    cancel: &CancellationToken,
) -> PreparedInput {
    if stream_state.take_promotion() {
        notes_reminder.promoted();
    }
    let led = session_context.led(notes_reminder.led(input));
    let ready_line = {
        let prep = format_user_input(&led, session_id);
        tokio::pin!(prep);
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    log_legacy!("[ClaudeCode] cancellation signalled during image preparation");
                    break Err(PreparedInput::Cancelled);
                }
                req = control_rx.recv() => {
                    let Some(req) = req else {
                        break Err(PreparedInput::Cancelled);
                    };
                    let request_id = uuid::Uuid::new_v4().to_string();
                    let mut ctrl_line = cc_control_request_to_json(&req, &request_id);
                    ctrl_line.push('\n');
                    if !write_stdin_line(stdin, &ctrl_line, "control_request").await {
                        break Err(PreparedInput::Cancelled);
                    }
                    if matches!(req, ControlRequest::Interrupt) {
                        let _ = events_tx.send(AgentEvent::InputRejected { input: led.uuid });
                        break Err(PreparedInput::Interrupted);
                    }
                }
                line = &mut prep => {
                    break Ok(line);
                }
            }
        }
    };
    match ready_line {
        Ok(line) => PreparedInput::Ready { led, line },
        Err(early) => early,
    }
}

/// Drive the CC process: forward stdout → events_tx, input/control → stdin,
/// and react to cancellation. Always emits `AgentEvent::Exited` (best-effort)
/// before returning so consumers can distinguish a clean close from a panic.
#[allow(clippy::too_many_arguments)]
async fn driver_task(
    mut child: Child,
    mut stdin: ChildStdin,
    mut stdout_reader: BufReader<ChildStdout>,
    stderr: StderrTail,
    events_tx: mpsc::UnboundedSender<AgentEvent>,
    mut input_rx: mpsc::UnboundedReceiver<AgentInput>,
    mut control_rx: mpsc::UnboundedReceiver<ControlRequest>,
    mut withdraw_rx: mpsc::UnboundedReceiver<WithdrawRequest>,
    cancel: CancellationToken,
    mut session_id: Option<String>,
    mut session_context: SessionContextDue,
    mut notes_reminder: NotesReminderDue,
    mut stream_state: CcStreamState,
    mut startup_follow_up: Option<StartupFollowUp>,
    mut observation: FailureObservation,
) {
    // Capture the child pid before the wait arm consumes the Child:
    // `tokio::process::Child::id()` returns `None` once `wait()` resolves, and
    // the diagnostic log line below is the one place that needs it.
    let child_pid = child.id();
    observation.pid = child_pid;
    // The process's NATURAL exit status, captured only when the OS reports the
    // child gone on its own, BEFORE any engine-side teardown kill. It drives
    // `killed_by_signal`, so a stray external SIGTERM (exit=143) is told apart
    // from a clean exit and from an engine-initiated cancel. `None` means the
    // engine tore the child down, which is not auto-resumable.
    let mut natural_exit_status: Option<std::process::ExitStatus> = None;
    // True once the child has been reaped (`wait()` resolved). Gates the
    // group-kill below: after reaping, the pid (hence the group id) may be
    // recycled, so signalling the group would risk unrelated processes.
    let mut child_reaped = false;
    // True when the loop ended on stdout EOF, where the child is usually exiting.
    let mut stdout_closed = false;
    // `stream_state` spans lines of THIS stream, and only this one. The driver
    // task owns it, so it lives and dies with the subprocess.
    //
    // Bytes, read with `read_until`, because that is the cancel-safe read. The
    // select below drops the read whenever another arm wins, and a large line
    // arrives in several chunks. `read_until` keeps the chunks already read in
    // `line_buf`. `read_line` holds them inside its future and loses them.
    let mut line_buf: Vec<u8> = Vec::new();
    let mut pending_replies = PendingReplies::new();
    let mut turn_tracker = CcTurnTracker::default();
    // Inputs drained during an interrupted withdraw flush that were not the
    // withdrawn message; kept in order for subsequent delivery.
    let mut deferred_inputs: std::collections::VecDeque<AgentInput> =
        std::collections::VecDeque::new();
    loop {
        tokio::select! {
            read_result = stdout_reader.read_until(b'\n', &mut line_buf) => {
                match read_result {
                    Ok(0) => {
                        // `read_until` counts only this call's bytes. A dropped
                        // read can leave a last line that EOF ends without a
                        // newline, so forward what `line_buf` still holds.
                        if !line_buf.is_empty() {
                            let events = route_stdout_line_async(
                                &mut stream_state,
                                &mut pending_replies,
                                &mut notes_reminder,
                                &mut turn_tracker,
                                &String::from_utf8_lossy(&line_buf),
                            )
                            .await;
                            forward_stdout_events(
                                events,
                                &mut session_id,
                                &mut startup_follow_up,
                                &events_tx,
                            observation,
                            );
                        }
                        log_legacy!("[ClaudeCode] driver stdout EOF — closing session");
                        stdout_closed = true;
                        break;
                    }
                    Ok(_) => {
                        let events = route_stdout_line_async(
                            &mut stream_state,
                            &mut pending_replies,
                            &mut notes_reminder,
                            &mut turn_tracker,
                            &String::from_utf8_lossy(&line_buf),
                        )
                        .await;
                        // A consumer that dropped stops the forwarding of this
                        // line only. Teardown is the `cancel` and `child.wait()`
                        // arms' job, and dropping the receiver goes hand in
                        // hand with cancelling.
                        forward_stdout_events(
                            events,
                            &mut session_id,
                            &mut startup_follow_up,
                            &events_tx,
                            observation,
                        );
                        line_buf.clear();
                    }
                    Err(e) => {
                        log_legacy!("[ClaudeCode] stdout read error: {}", e);
                        break;
                    }
                }
            }
            next = async {
                if !deferred_inputs.is_empty() {
                    Some(None)
                } else {
                    input_rx.recv().await.map(Some)
                }
            } => {
                let input = match next {
                    Some(Some(input)) => input,
                    Some(None) => deferred_inputs.pop_front().expect("guarded non-empty"),
                    None => break,
                };
                let input_uuid = input.uuid;
                match prepare_user_input(
                    input,
                    session_id.as_deref(),
                    &session_context,
                    &mut notes_reminder,
                    &mut stream_state,
                    &mut stdin,
                    &mut control_rx,
                    &events_tx,
                    &cancel,
                )
                .await
                {
                    PreparedInput::Ready { led, line } => {
                        if !write_stdin_line(&mut stdin, &line, "user input").await {
                            break;
                        }
                        notes_reminder.delivered(&led);
                        session_context.delivered(&led);
                        turn_tracker.on_input_written(input_uuid);
                    }
                    PreparedInput::Interrupted => {
                        if !turn_tracker.is_busy() {
                            emit_synthetic_interrupted(&events_tx);
                        }
                        continue;
                    }
                    PreparedInput::Cancelled => break,
                }
            }
            req = control_rx.recv() => {
                let Some(req) = req else { break };
                let request_id = uuid::Uuid::new_v4().to_string();
                let mut line = cc_control_request_to_json(&req, &request_id);
                line.push('\n');
                if !write_stdin_line(&mut stdin, &line, "control_request").await {
                    break;
                }
            }
            // A dropped sender only disables this arm: withdraws are optional.
            Some(withdraw) = withdraw_rx.recv() => {
                // Inputs and withdraws arrive on separate channels. Draining
                // every input already handed over first keeps a cancel from
                // overtaking the message it names.
                let mut flushed = true;
                let mut reply = Some(withdraw.reply);
                while let Some(input) = deferred_inputs
                    .pop_front()
                    .or_else(|| input_rx.try_recv().ok())
                {
                    let input_uuid = input.uuid;
                    match prepare_user_input(
                        input,
                        session_id.as_deref(),
                        &session_context,
                        &mut notes_reminder,
                        &mut stream_state,
                        &mut stdin,
                        &mut control_rx,
                        &events_tx,
                        &cancel,
                    )
                    .await
                    {
                        PreparedInput::Ready { led, line } => {
                            if !write_stdin_line(&mut stdin, &line, "user input").await {
                                flushed = false;
                                break;
                            }
                            notes_reminder.delivered(&led);
                            session_context.delivered(&led);
                            turn_tracker.on_input_written(input_uuid);
                        }
                        PreparedInput::Interrupted => {
                            if input_uuid == withdraw.input_uuid {
                                if let Some(tx) = reply.take() {
                                    let _ = tx.send(InputWithdrawal::Withdrawn);
                                }
                            }
                            while let Ok(later) = input_rx.try_recv() {
                                deferred_inputs.push_back(later);
                            }
                            if let Some(at) = deferred_inputs
                                .iter()
                                .position(|later| later.uuid == withdraw.input_uuid)
                            {
                                deferred_inputs.remove(at);
                                if let Some(tx) = reply.take() {
                                    let _ = tx.send(InputWithdrawal::Withdrawn);
                                }
                            }
                            if !turn_tracker.is_busy() {
                                emit_synthetic_interrupted(&events_tx);
                            }
                            break;
                        }
                        PreparedInput::Cancelled => {
                            flushed = false;
                            break;
                        }
                    }
                }
                if !flushed {
                    break;
                }
                let Some(tx) = reply.take() else {
                    continue;
                };
                let request_id = uuid::Uuid::new_v4().to_string();
                let line = cc_cancel_async_message_json(withdraw.input_uuid, &request_id);
                pending_replies.insert(request_id, (withdraw.input_uuid, tx));
                if !write_stdin_line(&mut stdin, &line, "withdraw").await {
                    break;
                }
            }
            _ = cancel.cancelled() => {
                log_legacy!("[ClaudeCode] cancellation signalled — terminating CC process");
                break;
            }
            wait_result = child.wait() => {
                // Always-on subprocess exit handler. Fires the instant the
                // OS reports the child is gone, regardless of stdout state.
                //
                // A grandchild that inherited stdout (rustc under cargo, a
                // backgrounded Bash tool) keeps the pipe open after CC's main
                // process dies. Polling `try_wait` on a timer instead is
                // starved by continuous grandchild noise, because
                // `tokio::select!` re-creates its futures each iteration. The
                // engine then wedges at status='running' forever.
                //
                // After the exit, drain remaining stdout with a bounded
                // timeout. A final `Result` line CC flushed before exiting is
                // still forwarded, without blocking on a noisy grandchild.
                log_legacy!(
                    "[ClaudeCode] CC process exited (pid={} status={}) — draining remaining stdout",
                    child_pid.map(|p| p.to_string()).unwrap_or_else(|| "?".to_string()),
                    format_exit_status(&wait_result),
                );
                // The child died on its own — record its true status before any
                // teardown so the safety net can auto-resume a stray-kill turn.
                natural_exit_status = wait_result.ok();
                child_reaped = true;
                // `line_buf` may hold the start of a line the dropped read had
                // begun. The drain below appends the rest to it.
                let drain_deadline = tokio::time::Instant::now()
                    + std::time::Duration::from_millis(500);
                loop {
                    match tokio::time::timeout_at(
                        drain_deadline,
                        stdout_reader.read_until(b'\n', &mut line_buf),
                    )
                    .await
                    {
                        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                        Ok(Ok(_)) => {
                            let events = route_stdout_line_async(
                                &mut stream_state,
                                &mut pending_replies,
                                &mut notes_reminder,
                                &mut turn_tracker,
                                &String::from_utf8_lossy(&line_buf),
                            )
                            .await;
                            forward_stdout_events(
                                events,
                                &mut session_id,
                                &mut startup_follow_up,
                                &events_tx,
                            observation,
                            );
                            line_buf.clear();
                        }
                    }
                }
                // A last line CC wrote with no newline before it exited.
                if !line_buf.is_empty() {
                    let events = route_stdout_line_async(
                        &mut stream_state,
                        &mut pending_replies,
                        &mut notes_reminder,
                        &mut turn_tracker,
                        &String::from_utf8_lossy(&line_buf),
                    )
                    .await;
                    forward_stdout_events(
                        events,
                        &mut session_id,
                        &mut startup_follow_up,
                        &events_tx,
                        observation,
                    );
                }
                break;
            }
        }
    }

    // A call cut off mid-stream still billed its prompt.
    if let Some(usage) = stream_state.close_open_call() {
        let _ = events_tx.send(usage);
    }
    for usage in stream_state.release_held_usage() {
        let _ = events_tx.send(usage);
    }
    let _ = events_tx.send(AgentEvent::OutputEnded);

    // An EOF is usually the child dying, but it can win the race against the
    // exit itself. Wait briefly, so the child's own status classifies its death.
    if stdout_closed && !child_reaped {
        if let Ok(Ok(status)) =
            tokio::time::timeout(EXIT_AFTER_STDOUT_EOF_GRACE, child.wait()).await
        {
            natural_exit_status = Some(status);
            child_reaped = true;
        }
    }

    // If the child already died on its own but a different select! arm won the
    // race, reap it here BEFORE any teardown kill. Its true exit status then
    // still classifies the death. A still-running child yields `None` and stays
    // unreaped.
    if !child_reaped {
        if let Ok(Some(status)) = child.try_wait() {
            natural_exit_status = Some(status);
            child_reaped = true;
        }
    }

    // Tear down the whole process group, so no descendant is left orphaned
    // holding the stdout pipe. Graceful-first: SIGTERM the group, wait out
    // `GROUP_TEARDOWN_GRACE`, then SIGKILL. Only while the child is unreaped,
    // see `signal_child_process_group`'s pid-recycle caveat. Bash calls run in
    // groups of their own; the launcher reaps those by agent run marker.
    #[cfg(unix)]
    if !child_reaped {
        if let Some(pid) = child_pid {
            crate::runtime::spawn_env::graceful_kill_child_process_group(pid, GROUP_TEARDOWN_GRACE)
                .await;
        }
    }

    // Make sure the child is gone before the tail settles, so the last of its
    // stderr is in.
    let _ = child.start_kill();
    if tokio::time::timeout(std::time::Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }

    let stderr_tail = stderr.finish().await;
    // INVARIANT: Keep the bounded tail for existing error transport only. CLI
    // output is never a diagnostic field, even when it contains an auth error.
    if natural_exit_status
        .as_ref()
        .is_some_and(|status| !status.success())
    {
        observation.record(false);
    }
    let killed_by_signal = natural_exit_status
        .as_ref()
        .map(exit_indicates_signal_kill)
        .unwrap_or(false);
    let _ = events_tx.send(AgentEvent::Exited {
        exit: AgentExitFacts {
            killed_by_signal,
            code: natural_exit_status.and_then(|status| status.code()),
            stderr_tail,
        },
    });
    // events_tx drops here — channel closes, consumer sees None.
}

#[cfg(test)]
#[path = "tests/parsing.rs"]
mod parsing_tests;

#[cfg(test)]
#[path = "tests/commands.rs"]
mod commands_tests;

#[cfg(test)]
#[path = "tests/driver.rs"]
mod driver_tests;

#[cfg(test)]
#[path = "tests/build_command.rs"]
mod build_command_tests;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod build_command_test_support {
    use super::*;

    pub fn byte_idle_deadline() -> i64 {
        let thread_id = uuid::Uuid::new_v4();
        let p = Path::new("/tmp");
        let cmd = build_command(&test_spawn_args(p, p, thread_id), None).unwrap();
        cmd.cmd.as_std().get_envs()
            .find_map(|(name, value)| {
                (name == "CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS").then_some(value).flatten()
            })
            .expect("CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS must be set, or CC kills a stalled turn at 300s")
            .to_string_lossy()
            .parse()
            .expect("CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS must be a number of milliseconds")
    }

    pub(super) fn test_spawn_args<'a>(
        worktree: &'a Path,
        workspace: &'a Path,
        thread_id: uuid::Uuid,
    ) -> SpawnArgs<'a> {
        SpawnArgs {
            restore_generation: None,
            worktree_path: worktree,
            coding_agent_kind: Default::default(),
            workspace_path: workspace,
            allowed_tools: None,
            system_prompt: None,
            session_context: None,
            resume_session_id: None,
            model: None,
            reasoning_effort: None,
            thread_id,
            spawning_event_id: None,
            repo_name: None,
            interactive: false,
            build_slot_class: lucidos_build_slot::SlotClass::Ordinary,
            user_env_vars: &[],
            account_pin: None,
            binary_override: None,
            permission_mode: None,
            additional_directories: &[],
            auto_compact: None,
            keep_alive: false,
            agent_run: crate::runtime::agent_run_marker::AgentRun::unrecorded(),
            sandbox: crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
            read_only_review: false,
            approved_billing_provider: None,
        }
    }
}
