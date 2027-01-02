//! In-process permission and question callbacks bridging `copilot-sdk` into
//! Lucidos's unified permission core (ADR 0571, ADR 0641, ADR 0881).
//!
//! INVARIANT: Every tool call is gated fail-closed through `preToolUse` and
//! `onPermissionRequest` before execution. Any error, cancellation, or closed
//! channel denies execution.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use copilot_sdk::handler::{
    PermissionHandler, PermissionResult, UserInputHandler, UserInputResponse,
};
use copilot_sdk::hooks::{
    HookActor, HookEvent, HookOutput, PostToolUseFailureOutput, PostToolUseOutput, PreToolUseInput,
    PreToolUseOutput, SessionHooks,
};
use copilot_sdk::{PermissionRequestData, PermissionRequestKind, RequestId, SessionId};
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::engine::git_ops::{git_cmd, git_common_dir, plan_marker_state, PlanMarkerState};
use crate::prompt::QUESTION_TOOL;
use crate::runtime::agent_sandbox::OtherWorkspaces;
use crate::runtime::{
    AgentPermissionRequest, AgentQuestionOption, AgentQuestionReply, AgentQuestionRequest,
};
use lucidos_core::ports::guard::open_question_refusal;

mod fixed_parts;
mod read_request;
use read_request::{pattern_args, same_patterns, ReadRequest};

const APPROVAL_TTL: Duration = Duration::from_secs(30);
const DENIED_BY_LUCIDOS: &str = "Denied by Lucidos permission policy.";
const HOME_SHORTHAND_REFUSAL: &str = "Lucidos can't tell which folder `~` means here. \
    Try again with the full path, starting with `/`.";
const UNKNOWN_FOLDER_REFUSAL: &str = "Lucidos can't tell which folder this tool call runs in. \
    Try again, with full paths.";

/// What a `preToolUse` hook approved, and the folder that hook reported.
struct Approval {
    call_id: Option<String>,
    kind_key: &'static str,
    /// The path or command. Without a call id, only this links the approval to
    /// its call, so an approval with neither never matches.
    fingerprint: Option<String>,
    /// What a search looks for, from [`read_request::pattern_args`].
    patterns: Value,
    /// `None` when the hook reported no absolute folder.
    folder: Option<PathBuf>,
    expires: Instant,
}

/// One-shot ledger linking a `preToolUse` approval to the following
/// `onPermissionRequest` callback for the same call. Prevents double cards
/// while keeping standalone `onPermissionRequest` calls fail-closed.
#[derive(Default)]
struct ApprovalLedger {
    approvals: Vec<Approval>,
    last_reported_folder: Option<PathBuf>,
}

impl ApprovalLedger {
    fn prune(&mut self) {
        let now = Instant::now();
        self.approvals.retain(|approval| approval.expires > now);
    }

    fn record(
        &mut self,
        call_id: Option<&str>,
        kind_key: &'static str,
        fingerprint: Option<&str>,
        patterns: Value,
        folder: Option<&Path>,
    ) {
        self.prune();
        let non_empty = |text: Option<&str>| text.filter(|s| !s.is_empty()).map(str::to_string);
        let call_id = non_empty(call_id);
        if call_id.is_some() {
            self.approvals.retain(|a| a.call_id != call_id);
        }
        self.approvals.push(Approval {
            call_id,
            kind_key,
            fingerprint: non_empty(fingerprint),
            patterns,
            folder: folder.map(Path::to_path_buf),
            expires: Instant::now() + APPROVAL_TTL,
        });
    }

    /// Uses up the approval for a call. A call with no id must match the kind,
    /// the target and every pattern it names. So a leftover approval never
    /// authorizes another path, command or search. `fingerprint_in` reads the
    /// call's target in the folder of the approval it is compared with.
    fn consume(
        &mut self,
        call_id: Option<&str>,
        kind_key: &str,
        patterns: &Value,
        fingerprint_in: impl Fn(Option<&Path>) -> Option<String>,
    ) -> bool {
        self.prune();
        let found = match call_id.filter(|s| !s.is_empty()) {
            Some(id) => self
                .approvals
                .iter()
                .position(|a| a.call_id.as_deref() == Some(id)),
            None => self.approvals.iter().position(|a| {
                a.call_id.is_none()
                    && a.kind_key == kind_key
                    && a.fingerprint.is_some()
                    && same_patterns(patterns, &a.patterns)
                    && a.fingerprint == fingerprint_in(a.folder.as_deref())
            }),
        };
        found.map(|at| self.approvals.remove(at)).is_some()
    }

    /// Drops the approvals a denied call with no id could be mistaken for.
    fn forget(&mut self, kind_key: &str, fingerprint: &str) {
        self.approvals.retain(|a| {
            a.call_id.is_some()
                || a.kind_key != kind_key
                || a.fingerprint.as_deref() != Some(fingerprint)
        });
    }

    /// The folder a call with no approval runs in. `None` when the hooks still
    /// in the ledger reported different ones, or one reported none. `started_in`
    /// holds until a hook has reported a folder.
    fn folder(&mut self, started_in: &Path) -> Option<PathBuf> {
        self.prune();
        let mut folders = self.approvals.iter().map(|a| a.folder.as_ref());
        let Some(first) = folders.next() else {
            let last = self.last_reported_folder.as_deref();
            return Some(last.unwrap_or(started_in).to_path_buf());
        };
        folders
            .all(|folder| folder == first)
            .then(|| first.cloned())?
    }
}

/// Shared callback handler implementing both `SessionHooks` (`preToolUse`) and
/// `PermissionHandler` (`onPermissionRequest`).
pub struct CopilotToolGate {
    pool: PgPool,
    thread_id: Uuid,
    worktree: PathBuf,
    read_only_review: bool,
    permission_tx: mpsc::UnboundedSender<AgentPermissionRequest>,
    cancel: CancellationToken,
    approvals: Arc<Mutex<ApprovalLedger>>,
    other_workspaces: OtherWorkspaces,
}

impl CopilotToolGate {
    pub fn new(
        pool: PgPool,
        thread_id: Uuid,
        worktree: PathBuf,
        read_only_review: bool,
        permission_tx: mpsc::UnboundedSender<AgentPermissionRequest>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            pool,
            thread_id,
            worktree,
            read_only_review,
            permission_tx,
            cancel,
            approvals: Arc::new(Mutex::new(ApprovalLedger::default())),
            other_workspaces: OtherWorkspaces::default(),
        }
    }

    /// Explains a refused write in one of these to the agent.
    pub fn explaining(mut self, other_workspaces: OtherWorkspaces) -> Self {
        self.other_workspaces = other_workspaces;
        self
    }

    async fn ask_engine_permission(
        &self,
        id: String,
        tool_name: String,
        input: Value,
    ) -> Result<bool, &'static str> {
        let (tx, rx) = oneshot::channel();
        self.permission_tx
            .send(AgentPermissionRequest {
                id,
                tool_name,
                input,
                respond: tx,
            })
            .map_err(|_| "Lucidos permission channel is closed.")?;
        tokio::select! {
            res = rx => res.map_err(|_| "Lucidos permission request was abandoned."),
            _ = self.cancel.cancelled() => Err("Session cancelled while awaiting permission."),
        }
    }

    async fn handle_pre_tool_use(
        &self,
        input: PreToolUseInput,
        actor: &HookActor,
    ) -> PreToolUseOutput {
        let tool_name = input.tool_name.as_str();
        let raw_call_id = actor.tool_call_id().map(str::to_string);
        let call_id = raw_call_id
            .clone()
            .unwrap_or_else(|| format!("copilot-tool-{}", Uuid::new_v4()));

        // `ask_user` is handled by `onUserInputRequest` -> `question_tx`.
        if tool_name == crate::runtime::COPILOT_ASK_USER_TOOL {
            if self.read_only_review {
                return deny(
                    "Review sub-threads are read-only and cannot ask interactive questions.",
                );
            }
            if let Some(reason) = open_question_refusal(&self.pool, self.thread_id).await {
                return deny(reason);
            }
            return allow();
        }

        if let Some(reason) = open_question_refusal(&self.pool, self.thread_id).await {
            return deny(reason);
        }

        // INVARIANT: The hook reports where the tool runs. The worktree is only
        // where the session started, so it never stands in for this folder.
        let folder = Some(input.working_directory.as_path()).filter(|f| f.is_absolute());
        if let (Some(folder), Ok(mut ledger)) = (folder, self.approvals.lock()) {
            ledger.last_reported_folder = Some(folder.to_path_buf());
        }
        let record_approval = |kind_key: &'static str, fingerprint: Option<&str>| {
            if let Ok(mut ledger) = self.approvals.lock() {
                ledger.record(
                    raw_call_id.as_deref(),
                    kind_key,
                    fingerprint,
                    pattern_args(&input.tool_args),
                    folder,
                );
            }
        };

        let category = classify_tool(tool_name);
        match category {
            ToolCategory::Command => {
                let normalized = match normalize_command_args(&input.tool_args, folder) {
                    Ok(normalized) => normalized,
                    Err(reason) => return deny(reason),
                };
                let command = normalized
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if command.trim().is_empty() {
                    return deny("Shell tool call is missing a command.");
                }
                if let Some(reason) = check_broad_kill(command) {
                    return deny(reason);
                }
                match self
                    .ask_engine_permission(call_id, tool_name.to_string(), normalized.clone())
                    .await
                {
                    Ok(true) => {
                        record_approval("shell", Some(command));
                        allow()
                    }
                    Ok(false) => deny(DENIED_BY_LUCIDOS),
                    Err(reason) => deny(reason),
                }
            }
            ToolCategory::FileWrite => {
                if self.read_only_review {
                    return deny("Review sub-threads are read-only and cannot modify files.");
                }
                let (normalized, targets, fingerprint) = if tool_name == "apply_patch" {
                    let body = patch_body(&input.tool_args);
                    let targets: Result<Vec<_>, _> = body
                        .and_then(extract_patch_paths)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|path| place_path(path, folder))
                        .collect();
                    let targets = match targets {
                        Ok(targets) => targets,
                        Err(reason) => return deny(reason),
                    };
                    // Build this from scratch. Neither `changes` nor a fallback
                    // single-file path in the original args is guard evidence.
                    // Include a one-way digest so distinct patches never share a
                    // guard dedup key without persisting raw patch text or secrets.
                    let mut normalized = json!({
                        "patch_digest": patch_request_digest(
                            &input.working_directory,
                            &input.tool_args,
                        ),
                    });
                    // The generic worktree shortcut checks containment, not Copilot's
                    // protected directories. Keep those patches on explicit approval,
                    // while surfacing parsed targets in `reason` for the card.
                    if !targets.is_empty() {
                        if !targets.iter().any(|path| path_is_protected_marker(path)) {
                            normalized["changes"] = json!(targets
                                .iter()
                                .map(|path| json!({ "path": path }))
                                .collect::<Vec<_>>());
                        } else {
                            let summary = targets
                                .iter()
                                .map(|path| path.to_string_lossy())
                                .collect::<Vec<_>>()
                                .join(", ");
                            normalized["reason"] = json!(summary);
                        }
                    }
                    (normalized, targets, None)
                } else {
                    let raw_path = extract_file_path(&input.tool_args);
                    let resolved_path = raw_path.as_deref().map(|p| place_path(p, folder));
                    let resolved_path = match resolved_path.transpose() {
                        Ok(resolved_path) => resolved_path,
                        Err(reason) => return deny(reason),
                    };
                    let normalized =
                        normalize_file_args(&input.tool_args, path_text(&resolved_path).as_deref());
                    let fingerprint = resolved_path.as_deref().map(canonical_fingerprint);
                    (normalized, resolved_path.into_iter().collect(), fingerprint)
                };
                if let Some(reason) = self.enforce_plan_gate_for_write(tool_name, &targets).await {
                    return deny(reason);
                }
                match self
                    .ask_engine_permission(call_id, tool_name.to_string(), normalized)
                    .await
                {
                    Ok(true) => {
                        record_approval("write", fingerprint.as_deref());
                        allow()
                    }
                    Ok(false) => deny(DENIED_BY_LUCIDOS),
                    Err(reason) => deny(reason),
                }
            }
            ToolCategory::FileRead => {
                // These search the folder they run in when no path is given.
                let request = match tool_name {
                    "grep" | "rg" | "Grep" => {
                        ReadRequest::text_search(&input.tool_args, folder).map(Some)
                    }
                    "glob" | "list_dir" | "Glob" => {
                        ReadRequest::file_search(&input.tool_args, folder).map(Some)
                    }
                    _ => ReadRequest::read(&input.tool_args, folder),
                };
                let request = match request {
                    Ok(Some(request)) => request,
                    Ok(None) => return deny("File read tool call is missing a path."),
                    Err(reason) => return deny(reason),
                };
                let fingerprint = request.fingerprint();
                if request.stays_in(&self.worktree) {
                    record_approval("read", Some(&fingerprint));
                    return allow();
                }
                let normalized = normalize_file_args(&input.tool_args, Some(&request.shown()));
                let answer = self
                    .ask_engine_permission(call_id, tool_name.to_string(), normalized)
                    .await;
                if answer == Ok(true) {
                    record_approval("read", Some(&fingerprint));
                    return allow();
                }
                if let (None, Ok(mut ledger)) = (&raw_call_id, self.approvals.lock()) {
                    ledger.forget("read", &fingerprint);
                }
                deny(answer.err().unwrap_or(DENIED_BY_LUCIDOS))
            }
            ToolCategory::Other => {
                match self
                    .ask_engine_permission(call_id, tool_name.to_string(), input.tool_args.clone())
                    .await
                {
                    Ok(true) => {
                        record_approval("other", None);
                        allow()
                    }
                    Ok(false) => deny(DENIED_BY_LUCIDOS),
                    Err(reason) => deny(reason),
                }
            }
        }
    }

    async fn enforce_plan_gate_for_write(
        &self,
        tool_name: &str,
        targets: &[PathBuf],
    ) -> Option<String> {
        if !self
            .worktree
            .join(".claude/skills/implementation-plan/SKILL.md")
            .is_file()
        {
            return None;
        }
        let gated_target = if targets.is_empty() || targets.iter().any(|path| !path.is_absolute()) {
            // Pathless writes fail closed against the implementation-plan gate.
            tool_name.to_string().into()
        } else {
            targets
                .iter()
                .map(|path| path.to_string_lossy())
                .find(|display| plan_gate_applies(display, &self.worktree))?
        };
        check_plan_gate(&self.pool, &self.worktree, &gated_target).await
    }

    fn consume_approval(&self, data: &PermissionRequestData) -> bool {
        let payload = Value::from(data);
        let fingerprint_in = |folder: Option<&Path>| {
            // A command needs no folder to match, so a hook that reported none
            // still links to its callback.
            if matches!(data.kind, Some(PermissionRequestKind::Shell)) {
                let command = shell_command_text(&payload);
                return (!command.is_empty()).then(|| command.to_string());
            }
            if matches!(data.kind, Some(PermissionRequestKind::Read)) {
                let request = ReadRequest::callback(&payload, folder).ok()??;
                return Some(request.fingerprint());
            }
            let (_, input) = map_permission_request(data, folder).ok()?;
            permission_request_fingerprint(data.kind.as_ref(), &input)
        };
        self.approvals
            .lock()
            .map(|mut ledger| {
                ledger.consume(
                    data.tool_call_id.as_deref(),
                    permission_kind_key(data.kind.as_ref()),
                    &pattern_args(&payload),
                    fingerprint_in,
                )
            })
            .unwrap_or(false)
    }

    fn folder_without_approval(&self) -> Option<PathBuf> {
        self.approvals.lock().ok()?.folder(&self.worktree)
    }
}

#[async_trait]
impl SessionHooks for CopilotToolGate {
    async fn on_hook_with_actor(&self, event: HookEvent, actor: HookActor) -> HookOutput {
        match event {
            HookEvent::PreToolUse { input, .. } => {
                HookOutput::PreToolUse(self.handle_pre_tool_use(input, &actor).await)
            }
            // A shell command that caught the refusal can still count as a success.
            HookEvent::PostToolUse { input, .. } => {
                match input.tool_result["textResultForLlm"]
                    .as_str()
                    .and_then(|text| self.other_workspaces.note(text))
                {
                    Some(note) => HookOutput::PostToolUse(PostToolUseOutput {
                        additional_context: Some(note.to_string()),
                        ..Default::default()
                    }),
                    None => HookOutput::None,
                }
            }
            HookEvent::PostToolUseFailure { input, .. } => {
                match self.other_workspaces.note(&input.error) {
                    Some(note) => HookOutput::PostToolUseFailure(PostToolUseFailureOutput {
                        additional_context: Some(note.to_string()),
                    }),
                    None => HookOutput::None,
                }
            }
            _ => HookOutput::None,
        }
    }
}

#[async_trait]
impl PermissionHandler for CopilotToolGate {
    async fn handle(
        &self,
        _session_id: SessionId,
        request_id: RequestId,
        data: PermissionRequestData,
    ) -> PermissionResult {
        if self.consume_approval(&data) {
            return PermissionResult::approve_once();
        }

        if let Some(reason) = open_question_refusal(&self.pool, self.thread_id).await {
            return PermissionResult::reject(Some(reason.to_string()));
        }

        if self.read_only_review
            && matches!(
                data.kind,
                Some(PermissionRequestKind::Write | PermissionRequestKind::Memory)
            )
        {
            return PermissionResult::reject(Some(
                "Review sub-threads are read-only and cannot modify files.".to_string(),
            ));
        }

        let folder = self.folder_without_approval();
        let (tool_name, input) = match map_permission_request(&data, folder.as_deref()) {
            Ok(request) => request,
            Err(reason) => return PermissionResult::reject(Some(reason.to_string())),
        };

        if matches!(data.kind, Some(PermissionRequestKind::Write)) {
            let targets: Vec<_> = extract_file_path(&input)
                .map(PathBuf::from)
                .into_iter()
                .collect();
            if let Some(reason) = self.enforce_plan_gate_for_write(&tool_name, &targets).await {
                return PermissionResult::reject(Some(reason));
            }
        }

        if classify_tool(&tool_name) == ToolCategory::Command {
            if let Some(cmd) = input.get("command").and_then(Value::as_str) {
                if let Some(reason) = check_broad_kill(cmd) {
                    return PermissionResult::reject(Some(reason.to_string()));
                }
            }
        }

        let id = data
            .tool_call_id
            .clone()
            .unwrap_or_else(|| request_id.to_string());
        match self.ask_engine_permission(id, tool_name, input).await {
            Ok(true) => PermissionResult::approve_once(),
            Ok(false) => PermissionResult::reject(Some(DENIED_BY_LUCIDOS.to_string())),
            Err(reason) => PermissionResult::reject(Some(reason.to_string())),
        }
    }
}

/// Bridges Copilot's `ask_user` (`onUserInputRequest`) into Lucidos's in-band
/// `RunningAgent::question_rx` and canonical `UserQuestionAsked` cards.
pub struct CopilotQuestionHandler {
    question_tx: mpsc::UnboundedSender<AgentQuestionRequest>,
    cancel: CancellationToken,
}

impl CopilotQuestionHandler {
    pub fn new(
        question_tx: mpsc::UnboundedSender<AgentQuestionRequest>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            question_tx,
            cancel,
        }
    }
}

#[async_trait]
impl UserInputHandler for CopilotQuestionHandler {
    async fn handle(
        &self,
        _session_id: SessionId,
        request_id: Option<RequestId>,
        question: String,
        choices: Option<Vec<String>>,
        _allow_freeform: Option<bool>,
    ) -> Option<UserInputResponse> {
        let id = request_id
            .map(|r| r.to_string())
            .unwrap_or_else(|| format!("copilot-q-{}", Uuid::new_v4()));
        let options = choices
            .unwrap_or_default()
            .into_iter()
            .map(|label| AgentQuestionOption {
                label,
                description: None,
            })
            .collect();
        let (tx, rx) = oneshot::channel();
        if self
            .question_tx
            .send(AgentQuestionRequest {
                id,
                question,
                options,
                multi_select: false,
                respond: tx,
            })
            .is_err()
        {
            return None;
        }
        let reply = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return None,
            res = rx => res.ok()?,
        };
        match reply {
            AgentQuestionReply::Answered {
                answer,
                was_freeform,
            } => Some(UserInputResponse {
                answer,
                was_freeform,
            }),
            // Copilot CLI turns `None` (`noResponse: true`) into the generic
            // "User responded: The user was unable to respond due to an error",
            // hiding both user dismissals and actionable Lucidos card refusals.
            // Forward `"(canceled)"` and the verbatim refusal text instead so
            // the model sees the real outcome and `question_card_gate` still
            // sees its `REFUSAL_MARKER` in `CodingAgentToolResult`.
            AgentQuestionReply::Canceled => Some(UserInputResponse {
                answer: crate::runtime::USER_QUESTION_CANCELED_ANSWER.to_string(),
                was_freeform: true,
            }),
            AgentQuestionReply::Refused(reason) => Some(UserInputResponse {
                answer: reason,
                was_freeform: true,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolCategory {
    Command,
    FileWrite,
    FileRead,
    Other,
}

fn classify_tool(name: &str) -> ToolCategory {
    match name {
        "bash" | "shell" | "run_shell_command" | "powershell" | "command_execution" => {
            ToolCategory::Command
        }
        "edit" | "create" | "write" | "apply_patch" | "str_replace_editor" | "Edit" | "Write" => {
            ToolCategory::FileWrite
        }
        "view" | "read" | "grep" | "glob" | "rg" | "list_dir" | "Read" | "Grep" | "Glob" => {
            ToolCategory::FileRead
        }
        _ => ToolCategory::Other,
    }
}

fn allow() -> PreToolUseOutput {
    PreToolUseOutput {
        permission_decision: Some("allow".to_string()),
        ..Default::default()
    }
}

fn deny(reason: impl Into<String>) -> PreToolUseOutput {
    PreToolUseOutput {
        permission_decision: Some("deny".to_string()),
        permission_decision_reason: Some(reason.into()),
        ..Default::default()
    }
}

fn permission_kind_key(kind: Option<&PermissionRequestKind>) -> &'static str {
    match kind {
        Some(PermissionRequestKind::Shell) => "shell",
        Some(PermissionRequestKind::Write) => "write",
        Some(PermissionRequestKind::Read) => "read",
        _ => "other",
    }
}

/// The tool name and input the engine judges for `data`, with its paths placed
/// in `folder`. `None` is a folder nobody reported.
fn map_permission_request(
    data: &PermissionRequestData,
    folder: Option<&Path>,
) -> Result<(String, Value), &'static str> {
    let payload = Value::from(data);
    Ok(match data.kind {
        Some(PermissionRequestKind::Shell) => {
            let cmd = shell_command_text(&payload);
            (
                "bash".to_string(),
                json!({
                    "command": cmd,
                    "cwd": folder.ok_or(UNKNOWN_FOLDER_REFUSAL)?.to_string_lossy(),
                }),
            )
        }
        Some(PermissionRequestKind::Write) => {
            let path = extract_file_path(&payload)
                .map(|path| place_path(&path, folder))
                .transpose()?;
            let shown = path_text(&path);
            (
                "edit".to_string(),
                normalize_file_args(&payload, shown.as_deref()),
            )
        }
        Some(PermissionRequestKind::Read) => {
            let shown = ReadRequest::callback(&payload, folder)?.map(|request| request.shown());
            (
                "view".to_string(),
                normalize_file_args(&payload, shown.as_deref()),
            )
        }
        Some(PermissionRequestKind::Url) => ("web_fetch".to_string(), payload),
        Some(PermissionRequestKind::Mcp) => {
            let name = payload
                .get("toolName")
                .or_else(|| payload.get("serverName"))
                .and_then(Value::as_str)
                .unwrap_or("mcp")
                .to_string();
            (name, payload)
        }
        _ => ("copilot_permission".to_string(), payload),
    })
}

fn shell_command_text(payload: &Value) -> &str {
    payload
        .get("fullCommandText")
        .or_else(|| payload.get("command"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn normalize_command_args(args: &Value, folder: Option<&Path>) -> Result<Value, &'static str> {
    let mut obj = args.as_object().cloned().unwrap_or_default();
    if !obj.contains_key("command") {
        if let Some(cmd) = obj
            .get("cmd")
            .or_else(|| obj.get("fullCommandText"))
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            obj.insert("command".to_string(), Value::String(cmd));
        }
    }
    let cwd = match obj.get("cwd").and_then(Value::as_str) {
        Some(named) if !named.trim().is_empty() => place_path(named, folder)?,
        _ => folder.ok_or(UNKNOWN_FOLDER_REFUSAL)?.to_path_buf(),
    };
    obj.insert(
        "cwd".to_string(),
        Value::String(cwd.to_string_lossy().into_owned()),
    );
    Ok(Value::Object(obj))
}

const FILE_PATH_KEYS: [&str; 5] = ["file_path", "path", "filePath", "target_file", "fileName"];

fn extract_file_path(args: &Value) -> Option<String> {
    for key in FILE_PATH_KEYS {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// The absolute path `raw` names for a tool that runs in `folder`.
///
/// INVARIANT: Copilot does not document how it reads `~`. The card would show a
/// guess, so such a path is refused and the agent spells it out.
fn place_path(raw: &str, folder: Option<&Path>) -> Result<PathBuf, &'static str> {
    if raw.trim_start().starts_with('~') {
        return Err(HOME_SHORTHAND_REFUSAL);
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    folder
        .map(|folder| folder.join(path))
        .ok_or(UNKNOWN_FOLDER_REFUSAL)
}

fn path_text(path: &Option<PathBuf>) -> Option<String> {
    path.as_ref()
        .map(|path| path.to_string_lossy().into_owned())
}

/// The input the engine judges and the card shows. `target` is what the call
/// touches: a path, or the text of a [`ReadRequest`].
fn normalize_file_args(args: &Value, target: Option<&str>) -> Value {
    let mut obj = args.as_object().cloned().unwrap_or_default();
    if let Some(target) = target {
        obj.insert("file_path".to_string(), Value::String(target.to_string()));
    }
    Value::Object(obj)
}

fn permission_request_fingerprint(
    kind: Option<&PermissionRequestKind>,
    input: &Value,
) -> Option<String> {
    match kind {
        Some(PermissionRequestKind::Shell) => input
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        Some(PermissionRequestKind::Write) => {
            extract_file_path(input).map(|path| canonical_fingerprint(Path::new(&path)))
        }
        _ => None,
    }
}

fn patch_request_digest(working_directory: &Path, tool_args: &Value) -> String {
    let cwd_bytes = working_directory.as_os_str().as_encoded_bytes();
    let args_bytes = serde_json::to_vec(tool_args).expect("Value serializes to JSON");
    let mut payload = Vec::with_capacity(8 + cwd_bytes.len() + args_bytes.len());
    payload.extend_from_slice(&(cwd_bytes.len() as u64).to_le_bytes());
    payload.extend_from_slice(cwd_bytes);
    payload.extend_from_slice(&args_bytes);
    let digest =
        lucidos_core::engine::proxy_auth_layer::body_hash(&axum::body::Bytes::from(payload));
    crate::core::hex::hex_lower(&digest)
}

fn patch_body(args: &Value) -> Option<&str> {
    if let Some(body) = args.as_str() {
        return Some(body);
    }
    let mut fields = ["patch", "input", "diff", "content"]
        .into_iter()
        .filter_map(|key| args.get(key));
    let body = fields.next()?.as_str()?;
    fields.next().is_none().then_some(body)
}

fn valid_patch_path(path: &str) -> Option<&str> {
    (!path.is_empty() && path == path.trim() && !path.chars().any(char::is_control)).then_some(path)
}

fn is_patch_header_line(trimmed: &str) -> bool {
    [
        "*** Begin Patch",
        "*** End Patch",
        "*** Update File:",
        "*** Add File:",
        "*** Delete File:",
        "*** Move to:",
    ]
    .iter()
    .any(|prefix| trimmed.starts_with(prefix))
}

// Extract a complete target set, not a best-effort list of recognized headers.
// Unsupported or ambiguous syntax must still go through explicit approval.
fn extract_patch_paths(body: &str) -> Option<Vec<&str>> {
    let mut lines = body.trim_matches(['\n', '\r']).lines();
    let first = lines.next()?;
    let mut paths = Vec::new();
    if first == "*** Begin Patch" {
        if lines.next_back()? != "*** End Patch" {
            return None;
        }
        let mut may_move = false;
        for line in lines {
            if let Some(path) = line.strip_prefix("*** Update File: ") {
                paths.push(valid_patch_path(path)?);
                may_move = true;
                continue;
            }
            let path = line
                .strip_prefix("*** Add File: ")
                .or_else(|| line.strip_prefix("*** Delete File: "))
                .or_else(|| {
                    may_move
                        .then(|| line.strip_prefix("*** Move to: "))
                        .flatten()
                });
            if let Some(path) = path {
                paths.push(valid_patch_path(path)?);
            } else if paths.is_empty()
                || !(line.is_empty()
                    || line == "*** End of File"
                    || line == "@@"
                    || line.starts_with("@@ ")
                    || (line.starts_with([' ', '+', '-'])
                        && !is_patch_header_line(line.trim_start())))
            {
                return None;
            }
            may_move = false;
        }
    } else {
        // Plain unified diffs can name both a source and a destination. Do not
        // infer targets from quoted filenames, git metadata, or extra sections.
        for (header, prefix, null) in [
            (first, "--- a/", "--- /dev/null"),
            (lines.next()?, "+++ b/", "+++ /dev/null"),
        ] {
            if header != null {
                paths.push(valid_patch_path(header.strip_prefix(prefix)?)?);
            }
        }
        let hunk = lines.next()?;
        if !hunk.starts_with("@@ ")
            || !lines.all(|line| {
                !line.starts_with("--- ")
                    && !line.starts_with("+++ ")
                    && (line.is_empty()
                        || line.starts_with([' ', '+', '-'])
                        || line.starts_with("@@ ")
                        || line == "\\ No newline at end of file")
            })
        {
            return None;
        }
    }
    (!paths.is_empty()).then_some(paths)
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let mut existing = path;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => {
                if let Some(name) = existing.file_name() {
                    tail.push(name.to_os_string());
                }
                match existing.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => existing = parent,
                    _ => return path.to_path_buf(),
                }
            }
            Err(_) => return path.to_path_buf(),
        }
    }
    let mut out = match std::fs::canonicalize(existing) {
        Ok(canon) => canon,
        Err(_) => existing.to_path_buf(),
    };
    for part in tail.into_iter().rev() {
        out.push(part);
    }
    out
}

fn canonical_fingerprint(path: &Path) -> String {
    canonicalize_best_effort(path)
        .to_string_lossy()
        .into_owned()
}

/// True if `path` stays in `root` both as the OS follows it and as its text
/// reads. A tool may remove `..` from the text before it opens the path.
fn stays_inside(path: &Path, root: &Path) -> bool {
    resolves_inside(path, root) && resolves_inside(&fold_parent_steps(path), root)
}

fn fold_parent_steps(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            folded.pop();
        } else {
            folded.push(part);
        }
    }
    folded
}

/// True if `path` (following symlinks up to its deepest existing ancestor)
/// resolves inside `cwd`. Mirrors `lucidos-cli/src/pi_gate.rs::resolves_inside`.
fn resolves_inside(path: &Path, cwd: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let mut existing = path;
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => match existing.parent() {
                Some(parent) => existing = parent,
                None => return false,
            },
            Err(_) => return false,
        }
    }
    match (std::fs::canonicalize(existing), std::fs::canonicalize(cwd)) {
        (Ok(existing), Ok(cwd)) => existing.starts_with(cwd),
        _ => false,
    }
}

fn has_protected_marker_component(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(
            c,
            std::path::Component::Normal(name)
                if matches!(name.to_str(), Some(".copilot" | ".claude" | ".codex" | ".pi"))
        )
    })
}

fn path_is_protected_marker(path: &Path) -> bool {
    has_protected_marker_component(path)
        || has_protected_marker_component(&canonicalize_best_effort(path))
}

/// Broad process-kill guard mirroring `lucidos-cli/src/cc_bash_guard.rs::decide_kill`
/// plus Copilot and `lucidos-engine` targets.
pub(crate) fn check_broad_kill(command: &str) -> Option<&'static str> {
    let joined = command.replace("\\\n", " ");
    let lower = joined.to_ascii_lowercase();

    // `pkill -f` or `pgrep -f` feeding `kill`
    if has_flag_after_cmd(&lower, "pkill", "-f")
        || (has_flag_after_cmd(&lower, "pgrep", "-f") && mentions_word(&lower, "kill"))
    {
        return Some(
            "Refusing `pkill -f` or `pgrep -f` feeding `kill`. Full-command-line matching \
             can terminate unrelated coding-agent or workspace engine processes. Use \
             `pkill -x <name>` or capture the PID at launch.",
        );
    }

    // `ps`/`pgrep` piped or substituted into `kill`
    if (mentions_word(&lower, "ps") || mentions_word(&lower, "pgrep"))
        && mentions_word(&lower, "kill")
        && (lower.contains("| xargs")
            || lower.contains("|xargs")
            || lower.contains("$(pgrep")
            || lower.contains("$(ps ")
            || lower.contains("`pgrep")
            || lower.contains("`ps "))
    {
        return Some(
            "Refusing `ps`/`pgrep` output fed to `kill`. Capture the specific PID at launch \
             instead of scanning the shared host process table.",
        );
    }

    // Broad kills targeting managed agent / engine process names
    if mentions_word(&lower, "pkill") || mentions_word(&lower, "killall") {
        for target in ["lucidos-engine", "claude", "copilot", "pi"] {
            if mentions_word(&lower, target) {
                return Some(
                    "Refusing broad kill targeting a Lucidos-managed engine or coding-agent \
                     process name. Stop a session in the Lucidos UI instead.",
                );
            }
        }
    }

    None
}

fn mentions_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let wbytes = word.as_bytes();
    if wbytes.is_empty() || bytes.len() < wbytes.len() {
        return false;
    }
    let is_word_char = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_word_char(bytes[abs - 1]);
        let after_idx = abs + wbytes.len();
        let after_ok = after_idx == bytes.len() || !is_word_char(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn has_flag_after_cmd(lower: &str, cmd: &str, flag: &str) -> bool {
    if !mentions_word(lower, cmd) {
        return false;
    }
    let mut in_cmd = false;
    for tok in lower.split_whitespace() {
        let stripped = tok.trim_matches(|c| matches!(c, ';' | '|' | '&' | '(' | ')' | '"' | '\''));
        if stripped == cmd {
            in_cmd = true;
            continue;
        }
        if matches!(tok, ";" | "|" | "&&" | "||") {
            in_cmd = false;
            continue;
        }
        if in_cmd
            && (stripped == flag || (stripped.starts_with('-') && stripped.contains(&flag[1..])))
        {
            return true;
        }
    }
    false
}

/// Whether the implementation-plan gate applies to editing `file_path` in `worktree`.
/// Mirrors `crates/lucidos-cli/src/cc_plan_gate.rs::applies`.
pub(crate) fn plan_gate_applies(file_path: &str, worktree: &Path) -> bool {
    if file_path.is_empty() {
        return false;
    }
    if is_plan_artifact(file_path, worktree) {
        return false;
    }
    if is_handoff_narrative(file_path, worktree) {
        return false;
    }
    worktree
        .join(".claude/skills/implementation-plan/SKILL.md")
        .is_file()
}

fn is_plan_artifact(file_path: &str, worktree: &Path) -> bool {
    let raw = Path::new(file_path);
    if raw
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    let abs = worktree.join(raw);
    let canon_wt = canonicalize_best_effort(worktree);
    let Ok(rel) = abs
        .strip_prefix(worktree)
        .or_else(|_| abs.strip_prefix(&canon_wt))
    else {
        return false;
    };
    let mut check = worktree.to_path_buf();
    for comp in rel.components() {
        check.push(comp);
        if std::fs::symlink_metadata(&check)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false)
        {
            return false;
        }
    }
    let canon_target = canonicalize_best_effort(&abs);
    let canon_plans = canon_wt.join("docs/plans");
    canon_target.starts_with(&canon_plans) && canon_target != canon_plans
}

fn is_handoff_narrative(file_path: &str, cwd: &Path) -> bool {
    let target = Path::new(".lucidos/handoff.md");
    let path = Path::new(file_path);
    let normalized = path.strip_prefix(".").unwrap_or(path);
    let matches_path = normalized == target
        || path == cwd.join(target)
        || std::fs::canonicalize(cwd)
            .ok()
            .is_some_and(|canon| path == canon.join(target));
    if !matches_path {
        return false;
    }
    let is_symlink = |p: &Path| {
        std::fs::symlink_metadata(p)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    };
    !is_symlink(&cwd.join(".lucidos")) && !is_symlink(&cwd.join(target))
}

async fn check_plan_gate(pool: &PgPool, worktree: &Path, file_path: &str) -> Option<String> {
    let Some((repo_root, branch)) = resolve_git_repo_and_branch(worktree).await else {
        return Some(
            "Edit blocked: Lucidos could not verify the git branch for the implementation-plan \
             gate. Check the worktree and retry."
                .to_string(),
        );
    };
    let state = plan_marker_state(pool, &repo_root, &branch).await;
    plan_state_refusal(state, file_path)
}

pub(crate) fn plan_state_refusal(state: PlanMarkerState, file_path: &str) -> Option<String> {
    match state {
        PlanMarkerState::Present(kind) if kind.satisfies_gate() => None,
        PlanMarkerState::Present(_) => Some(format!(
            "Edit blocked: the implementation plan on this branch is awaiting the user's \
             approval. Ask for approval with the {QUESTION_TOOL}, then run \
             `lucidos planned approve` before editing `{file_path}`."
        )),
        PlanMarkerState::Missing => Some(format!(
            "Edit blocked: this branch has no implementation-plan marker yet. Write a plan \
             via the `implementation-plan` skill or acknowledge a local fix with \
             `lucidos planned mark --simple \"<one-line reason>\"`, then retry editing `{file_path}`."
        )),
        PlanMarkerState::Changed => Some(
            "Edit blocked: the plan changed after approval. Restore and commit the approved \
             plan text or re-mark and ask for a new approval."
                .to_string(),
        ),
        PlanMarkerState::Unreadable => Some(
            "Edit blocked: Lucidos could not verify the implementation plan. Check the branch \
             and committed plan file, then retry."
                .to_string(),
        ),
    }
}

async fn resolve_git_repo_and_branch(worktree: &Path) -> Option<(PathBuf, String)> {
    let branch_out = git_cmd(&["rev-parse", "--abbrev-ref", "HEAD"], worktree)
        .await
        .ok()?;
    if !branch_out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&branch_out.stdout)
        .trim()
        .to_string();
    if branch.is_empty() {
        return None;
    }

    let common = git_common_dir(worktree).await.ok()?;
    let repo_root = common.parent().map(Path::to_path_buf).unwrap_or(common);
    Some((repo_root, branch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_ops::PlanMarkerKind;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use copilot_sdk::hooks::{HookContext, PostToolUseFailureInput, PostToolUseInput};

    #[test]
    fn broad_kill_guard_blocks_unsafe_kills_and_allows_safe_commands() {
        assert!(check_broad_kill("pkill -f cargo").is_some());
        assert!(check_broad_kill("killall lucidos-engine").is_some());
        assert!(check_broad_kill("pkill copilot").is_some());
        assert!(check_broad_kill("pkill claude").is_some());
        assert!(check_broad_kill("killall pi").is_some());
        assert!(check_broad_kill("ps aux | grep foo | xargs kill").is_some());
        assert!(check_broad_kill("kill $(pgrep -f test)").is_some());

        assert_eq!(
            check_broad_kill("cargo test -p lucidos-agent-copilot"),
            None
        );
        assert_eq!(check_broad_kill("kill 12345"), None);
        assert_eq!(check_broad_kill("echo pill"), None);
    }

    #[test]
    fn plan_gate_applies_only_when_skill_exists_and_skips_plan_and_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        assert!(!plan_gate_applies("src/lib.rs", wt));

        std::fs::create_dir_all(wt.join(".claude/skills/implementation-plan")).unwrap();
        std::fs::write(
            wt.join(".claude/skills/implementation-plan/SKILL.md"),
            "# plan",
        )
        .unwrap();

        assert!(plan_gate_applies("src/lib.rs", wt));
        assert!(!plan_gate_applies("docs/plans/2026-12-09-foo.md", wt));
        assert!(!plan_gate_applies(
            &wt.join("docs/plans/2026-12-09-foo.md").to_string_lossy(),
            wt
        ));
        assert!(plan_gate_applies("docs/plans/../../src/lib.rs", wt));
        #[cfg(unix)]
        {
            std::fs::create_dir_all(wt.join("docs/plans")).unwrap();
            std::fs::create_dir_all(wt.join("src")).unwrap();
            std::os::unix::fs::symlink(wt.join("src"), wt.join("docs/plans/link")).unwrap();
            assert!(plan_gate_applies("docs/plans/link/lib.rs", wt));
            assert!(plan_gate_applies(
                &wt.join("docs/plans/link/lib.rs").to_string_lossy(),
                wt
            ));
        }
        assert!(!plan_gate_applies(".lucidos/handoff.md", wt));
        assert!(!plan_gate_applies(
            &wt.join(".lucidos/handoff.md").to_string_lossy(),
            wt
        ));
    }

    #[test]
    fn plan_state_refusal_names_ask_user_for_proposed_and_allows_satisfied() {
        assert_eq!(
            plan_state_refusal(
                PlanMarkerState::Present(PlanMarkerKind::Planned),
                "src/a.rs"
            ),
            None
        );
        assert_eq!(
            plan_state_refusal(
                PlanMarkerState::Present(PlanMarkerKind::AcknowledgedSimple),
                "src/a.rs"
            ),
            None
        );
        let proposed = plan_state_refusal(
            PlanMarkerState::Present(PlanMarkerKind::Proposed),
            "src/a.rs",
        )
        .unwrap();
        assert!(proposed.contains("ask_user"), "{proposed}");
        assert!(plan_state_refusal(PlanMarkerState::Missing, "src/a.rs").is_some());
        assert!(plan_state_refusal(PlanMarkerState::Changed, "src/a.rs").is_some());
        assert!(plan_state_refusal(PlanMarkerState::Unreadable, "src/a.rs").is_some());
    }

    #[tokio::test]
    async fn a_refused_write_in_another_workspace_is_explained_after_the_call() {
        let (pool, db) = setup_test_db().await;
        let gate = CopilotToolGate::new(
            pool.clone(),
            Uuid::new_v4(),
            "/w/own".into(),
            false,
            mpsc::unbounded_channel().0,
            CancellationToken::new(),
        )
        .explaining(OtherWorkspaces::from_env(Some("/w/other".into()), None));
        let refusal = "rm: cannot remove '/w/other/data': Permission denied";
        let ctx = || HookContext {
            session_id: SessionId::new("s1"),
        };
        let failed = |error: &str| HookEvent::PostToolUseFailure {
            input: PostToolUseFailureInput {
                session_id: "s1".into(),
                timestamp: 0.0,
                working_directory: "/w/own".into(),
                tool_name: "bash".into(),
                tool_args: json!({}),
                error: error.into(),
            },
            ctx: ctx(),
        };
        let caught = HookEvent::PostToolUse {
            input: PostToolUseInput {
                session_id: "s1".into(),
                timestamp: 0.0,
                working_directory: "/w/own".into(),
                tool_name: "bash".into(),
                tool_args: json!({}),
                tool_result: json!({ "textResultForLlm": refusal }),
            },
            ctx: ctx(),
        };
        let run = |event| gate.on_hook_with_actor(event, HookActor::default());
        assert!(matches!(
            run(failed(refusal)).await,
            HookOutput::PostToolUseFailure(PostToolUseFailureOutput {
                additional_context: Some(_)
            })
        ));
        assert!(matches!(
            run(caught).await,
            HookOutput::PostToolUse(PostToolUseOutput {
                additional_context: Some(_),
                modified_result: None,
                ..
            })
        ));
        assert!(matches!(
            run(failed("exit status 1")).await,
            HookOutput::None
        ));
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn pre_tool_use_gates_commands_writes_and_avoids_double_prompt_on_permission_request() {
        let (pool, db) = setup_test_db().await;
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join("hello.txt"), "hi").unwrap();

        let (perm_tx, mut perm_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let gate = Arc::new(CopilotToolGate::new(
            pool.clone(),
            Uuid::new_v4(),
            wt.clone(),
            false,
            perm_tx,
            cancel,
        ));

        // 1. Read inside worktree fast-paths without prompting permission_tx.
        let out = gate
            .on_hook_with_actor(
                HookEvent::PreToolUse {
                    input: PreToolUseInput {
                        session_id: "s1".into(),
                        timestamp: 0.0,
                        working_directory: wt.clone(),
                        tool_name: "view".into(),
                        tool_args: json!({ "path": "hello.txt" }),
                    },
                    ctx: HookContext {
                        session_id: SessionId::new("s1"),
                    },
                },
                HookActor::default(),
            )
            .await;
        assert!(matches!(
            out,
            HookOutput::PreToolUse(PreToolUseOutput {
                permission_decision: Some(ref d),
                ..
            }) if d == "allow"
        ));
        assert!(perm_rx.try_recv().is_err());

        // 2. Shell command goes through permission_tx; approval avoids double prompt on onPermissionRequest.
        let gate_clone = gate.clone();
        let hook_task = tokio::spawn(async move {
            let actor: HookActor =
                serde_json::from_value(json!({ "toolCallId": "call-42" })).unwrap();
            gate_clone
                .on_hook_with_actor(
                    HookEvent::PreToolUse {
                        input: PreToolUseInput {
                            session_id: "s1".into(),
                            timestamp: 0.0,
                            working_directory: wt,
                            tool_name: "bash".into(),
                            tool_args: json!({ "command": "echo ok" }),
                        },
                        ctx: HookContext {
                            session_id: SessionId::new("s1"),
                        },
                    },
                    actor,
                )
                .await
        });
        let req = perm_rx.recv().await.expect("expected permission request");
        assert_eq!(req.id, "call-42");
        assert_eq!(req.tool_name, "bash");
        assert_eq!(req.input["command"], "echo ok");
        let _ = req.respond.send(true);
        let hook_out = hook_task.await.unwrap();
        assert!(matches!(
            hook_out,
            HookOutput::PreToolUse(PreToolUseOutput {
                permission_decision: Some(ref d),
                ..
            }) if d == "allow"
        ));

        // Follow-up onPermissionRequest for same toolCallId approves without prompting again.
        let perm_res = gate
            .handle(
                SessionId::new("s1"),
                RequestId::new("req-1"),
                PermissionRequestData {
                    kind: Some(PermissionRequestKind::Shell),
                    tool_call_id: Some("call-42".into()),
                    ..Default::default()
                },
            )
            .await;
        assert!(matches!(perm_res, PermissionResult::Decision { .. }));
        assert!(perm_rx.try_recv().is_err());

        // 3. Standalone onPermissionRequest without prior preToolUse prompts and fails closed on deny.
        let gate_clone = gate.clone();
        let perm_task = tokio::spawn(async move {
            gate_clone
                .handle(
                    SessionId::new("s1"),
                    RequestId::new("req-2"),
                    PermissionRequestData {
                        kind: Some(PermissionRequestKind::Shell),
                        tool_call_id: Some("call-99".into()),
                        extra: json!({ "command": "rm -rf /tmp/foo" }),
                        ..Default::default()
                    },
                )
                .await
        });
        let req2 = perm_rx.recv().await.expect("expected standalone perm req");
        assert_eq!(req2.id, "call-99");
        let _ = req2.respond.send(false);
        let res2 = perm_task.await.unwrap();
        assert!(format!("{res2:?}").contains("Reject"), "{res2:?}");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn question_handler_bridges_choices_and_handles_cancel() {
        let (q_tx, mut q_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let handler = CopilotQuestionHandler::new(q_tx, cancel);

        let ask = tokio::spawn(async move {
            handler
                .handle(
                    SessionId::new("s1"),
                    Some(RequestId::new("q-1")),
                    "Pick a tier?".into(),
                    Some(vec!["Standard".into(), "High".into()]),
                    Some(true),
                )
                .await
        });

        let req = q_rx.recv().await.expect("expected question request");
        assert_eq!(req.id, "q-1");
        assert_eq!(req.question, "Pick a tier?");
        assert_eq!(req.options.len(), 2);
        assert_eq!(req.options[0].label, "Standard");
        let _ = req.respond.send(AgentQuestionReply::Answered {
            answer: "High".into(),
            was_freeform: false,
        });

        let resp = ask.await.unwrap().expect("expected user input response");
        assert_eq!(resp.answer, "High");
        assert!(!resp.was_freeform);
    }

    #[tokio::test]
    async fn question_handler_forwards_refusal_and_cancel_instead_of_no_response() {
        let (q_tx, mut q_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let handler = Arc::new(CopilotQuestionHandler::new(q_tx, cancel.clone()));

        // Refusal forwards the verbatim Lucidos refusal reason so the model
        // sees why the card was not shown.
        let h_refuse = handler.clone();
        let ask_refuse = tokio::spawn(async move {
            h_refuse
                .handle(
                    SessionId::new("s1"),
                    Some(RequestId::new("q-refuse")),
                    "Record it?".into(),
                    Some(vec!["Yes".into(), "No".into()]),
                    Some(true),
                )
                .await
        });
        let req = q_rx.recv().await.expect("expected refusal request");
        let refusal = "Question card not shown. Send the same question again unchanged.";
        let _ = req
            .respond
            .send(AgentQuestionReply::Refused(refusal.into()));
        let resp = ask_refuse
            .await
            .unwrap()
            .expect("refusal must return Some, not None/noResponse");
        assert_eq!(resp.answer, refusal);
        assert!(resp.was_freeform);

        // User cancel forwards "(canceled)" matching the prompt contract.
        let h_cancel = handler.clone();
        let ask_cancel = tokio::spawn(async move {
            h_cancel
                .handle(
                    SessionId::new("s1"),
                    Some(RequestId::new("q-cancel")),
                    "Proceed?".into(),
                    None,
                    Some(true),
                )
                .await
        });
        let req = q_rx.recv().await.expect("expected cancel request");
        let _ = req.respond.send(AgentQuestionReply::Canceled);
        let resp = ask_cancel
            .await
            .unwrap()
            .expect("cancel must return Some(\"(canceled)\")");
        assert_eq!(resp.answer, "(canceled)");
        assert!(resp.was_freeform);

        // Session teardown returns None even if the bridge also sends Canceled.
        let h_abort = handler.clone();
        let ask_abort = tokio::spawn(async move {
            h_abort
                .handle(
                    SessionId::new("s1"),
                    Some(RequestId::new("q-abort")),
                    "Still there?".into(),
                    None,
                    Some(true),
                )
                .await
        });
        let req = q_rx.recv().await.expect("expected abort request");
        cancel.cancel();
        let _ = req.respond.send(AgentQuestionReply::Canceled);
        assert!(ask_abort.await.unwrap().is_none());
    }

    #[test]
    fn approval_ledger_never_falls_through_from_keyed_or_steals_unrelated_target() {
        let mut ledger = ApprovalLedger::default();
        // Fast-path unkeyed read of hello.txt.
        ledger.record(
            None,
            "read",
            Some("/wt/hello.txt"),
            json!({}),
            Some(Path::new("/wt")),
        );

        // Distinct keyed request MUST NOT consume the unkeyed token.
        assert!(
            !ledger.consume(Some("call-99"), "read", &json!({}), |_| Some(
                "/etc/passwd".into()
            ))
        );
        assert!(
            !ledger.consume(Some("call-99"), "read", &json!({}), |_| Some(
                "/wt/hello.txt".into()
            ))
        );
        // Unkeyed request for a different path MUST NOT steal the token.
        assert!(!ledger.consume(None, "read", &json!({}), |_| Some("/etc/passwd".into())));
        assert!(!ledger.consume(None, "read", &json!({}), |_| Some(
            "/wt/.copilot/config.json".into()
        )));
        assert!(!ledger.consume(None, "read", &json!({}), |_| None));
        // Exact unkeyed (kind, fingerprint) matches once and is consumed.
        assert!(ledger.consume(None, "read", &json!({}), |_| Some("/wt/hello.txt".into())));
        assert!(!ledger.consume(None, "read", &json!({}), |_| Some("/wt/hello.txt".into())));
    }

    #[tokio::test]
    async fn apply_patch_sends_all_resolved_targets_to_the_guard() {
        let (pool, db) = setup_test_db().await;
        let worktree = tempfile::tempdir().unwrap();
        let root = worktree.path();
        let (perm_tx, mut perm_rx) = mpsc::unbounded_channel();
        let gate = CopilotToolGate::new(
            pool.clone(),
            Uuid::new_v4(),
            root.to_path_buf(),
            false,
            perm_tx,
            CancellationToken::new(),
        );
        let text = "*** Begin Patch\n*** Update File: first.txt\n*** Move to: second.txt\n@@\n+line\n*** End Patch";
        let blank_and_hr =
            "*** Begin Patch\n*** Update File: docs/readme.md\n@@\n ***\n\n+updated\n*** End Patch";
        let protected =
            "*** Begin Patch\n*** Add File: first.txt\n+line\n*** Delete File: .copilot/config.json\n*** End Patch";
        for (args, expected, expected_reason) in [
            (json!(text), vec!["first.txt", "second.txt"], None),
            (json!({"patch": text}), vec!["first.txt", "second.txt"], None),
            (json!(blank_and_hr), vec!["docs/readme.md"], None),
            (
                json!({"diff": "--- a/old.txt\n+++ b/new.txt\n@@ -1,2 +1,2 @@\n\n-old\n+new"}),
                vec!["old.txt", "new.txt"],
                None,
            ),
            (
                json!("*** Begin Patch\n*** Add File: first.txt\n+line\n*** Delete File: ../outside.txt\n*** End Patch"),
                vec!["first.txt", "../outside.txt"],
                None,
            ),
            (
                json!(protected),
                vec![],
                Some(format!(
                    "{}, {}",
                    root.join("first.txt").display(),
                    root.join(".copilot/config.json").display()
                )),
            ),
            (
                json!("*** Begin Patch\n*** Update File: first.txt\n@@\n *** Update File: ../outside.txt\n+line\n*** End Patch"),
                vec![],
                None,
            ),
            (
                json!({"file_path": "first.txt", "changes": [{"path": root.join("first.txt") }]}),
                vec![],
                None,
            ),
            (
                json!("*** Begin Patch\n*** Add File: first.txt\n+line\n*** Delete File:\n*** End Patch"),
                vec![],
                None,
            ),
        ] {
            let actor = HookActor::default();
            let hook = gate.handle_pre_tool_use(
                PreToolUseInput {
                    session_id: "s1".into(),
                    timestamp: 0.0,
                    working_directory: root.to_path_buf(),
                    tool_name: "apply_patch".into(),
                    tool_args: args,
                },
                &actor,
            );
            let guard = async {
                let request = perm_rx.recv().await.unwrap();
                assert_eq!(request.tool_name, "apply_patch");
                if expected.is_empty() {
                    assert!(request.input.get("changes").is_none());
                    assert!(extract_file_path(&request.input).is_none());
                    assert_eq!(
                        request.input.get("reason").and_then(Value::as_str),
                        expected_reason.as_deref()
                    );
                } else {
                    let changes: Vec<_> = expected
                        .iter()
                        .map(|path| json!({"path": root.join(path)}))
                        .collect();
                    assert_eq!(request.input["changes"], json!(changes));
                }
                request.respond.send(false).unwrap();
            };
            let (out, ()) = tokio::join!(hook, guard);
            assert_eq!(out.permission_decision.as_deref(), Some("deny"));
        }

        // Distinct patches to the same target must produce distinct normalized inputs
        // without leaking raw patch contents or secrets into the permission event.
        let mut seen = Vec::new();
        for patch in [
            "*** Begin Patch\n*** Update File: ../outside.txt\n@@\n+workspace-secret-alpha\n*** End Patch",
            "*** Begin Patch\n*** Update File: ../outside.txt\n@@\n+workspace-secret-beta\n*** End Patch",
        ] {
            let actor = HookActor::default();
            let hook = gate.handle_pre_tool_use(
                PreToolUseInput {
                    session_id: "s1".into(),
                    timestamp: 0.0,
                    working_directory: root.to_path_buf(),
                    tool_name: "apply_patch".into(),
                    tool_args: json!(patch),
                },
                &actor,
            );
            let guard = async {
                let request = perm_rx.recv().await.unwrap();
                let payload = request.input.clone();
                request.respond.send(false).unwrap();
                payload
            };
            let (_out, payload) = tokio::join!(hook, guard);
            let serialized = payload.to_string();
            assert!(!serialized.contains("workspace-secret-alpha"));
            assert!(!serialized.contains("workspace-secret-beta"));
            assert_eq!(
                payload
                    .get("patch_digest")
                    .and_then(Value::as_str)
                    .map(str::len),
                Some(64)
            );
            seen.push(payload);
        }
        assert_ne!(seen[0], seen[1]);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn plan_gate_blocks_apply_patch_and_standalone_write_permission_requests() {
        let (pool, db) = setup_test_db().await;
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(wt.join(".claude/skills/implementation-plan")).unwrap();
        std::fs::write(
            wt.join(".claude/skills/implementation-plan/SKILL.md"),
            "# plan",
        )
        .unwrap();
        // Initialize a real git repo on a branch with no plan marker.
        assert!(std::process::Command::new("git")
            .args(["init", "-q", "-b", "feature/no-plan"])
            .current_dir(&wt)
            .status()
            .unwrap()
            .success());

        let (perm_tx, mut perm_rx) = mpsc::unbounded_channel();
        let gate = CopilotToolGate::new(
            pool.clone(),
            Uuid::new_v4(),
            wt.clone(),
            false,
            perm_tx,
            CancellationToken::new(),
        );

        // 1. apply_patch targeting src/lib.rs (no file_path key) is blocked by plan gate.
        let out = gate
            .on_hook_with_actor(
                HookEvent::PreToolUse {
                    input: PreToolUseInput {
                        session_id: "s1".into(),
                        timestamp: 0.0,
                        working_directory: wt.clone(),
                        tool_name: "apply_patch".into(),
                        tool_args: json!(
                            "*** Begin Patch\n*** Add File: docs/plans/2026-12-09-foo.md\n+# Plan\n*** Update File: src/lib.rs\n@@\n+fn x() {}\n*** End Patch"
                        ),
                    },
                    ctx: HookContext {
                        session_id: SessionId::new("s1"),
                    },
                },
                HookActor::default(),
            )
            .await;
        assert!(
            matches!(
                out,
                HookOutput::PreToolUse(PreToolUseOutput {
                    permission_decision: Some(ref d),
                    permission_decision_reason: Some(ref reason),
                    ..
                }) if d == "deny" && reason.contains("implementation-plan")
            ),
            "{out:?}"
        );
        assert!(perm_rx.try_recv().is_err());

        // 2. Pathless apply_patch fails closed against the plan gate.
        let out = gate
            .on_hook_with_actor(
                HookEvent::PreToolUse {
                    input: PreToolUseInput {
                        session_id: "s1".into(),
                        timestamp: 0.0,
                        working_directory: wt.clone(),
                        tool_name: "apply_patch".into(),
                        tool_args: json!({}),
                    },
                    ctx: HookContext {
                        session_id: SessionId::new("s1"),
                    },
                },
                HookActor::default(),
            )
            .await;
        assert!(
            matches!(
                out,
                HookOutput::PreToolUse(PreToolUseOutput {
                    permission_decision: Some(ref d),
                    ..
                }) if d == "deny"
            ),
            "{out:?}"
        );

        // 3. Standalone PermissionRequestKind::Write also enforces the plan gate.
        let perm_res = gate
            .handle(
                SessionId::new("s1"),
                RequestId::new("req-write-1"),
                PermissionRequestData {
                    kind: Some(PermissionRequestKind::Write),
                    tool_call_id: Some("call-write-1".into()),
                    extra: json!({ "fileName": "src/lib.rs" }),
                    ..Default::default()
                },
            )
            .await;
        assert!(
            format!("{perm_res:?}").contains("implementation-plan"),
            "{perm_res:?}"
        );
        assert!(perm_rx.try_recv().is_err());

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn protected_marker_check_blocks_bare_dir_and_symlink_read_fast_path() {
        use std::os::unix::fs::symlink;

        let (pool, db) = setup_test_db().await;
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(wt.join(".copilot")).unwrap();
        std::fs::write(wt.join(".copilot/config.json"), "{}").unwrap();
        symlink(wt.join(".copilot/config.json"), wt.join("safe_alias.json")).unwrap();

        let (perm_tx, mut perm_rx) = mpsc::unbounded_channel();
        let gate = Arc::new(CopilotToolGate::new(
            pool.clone(),
            Uuid::new_v4(),
            wt.clone(),
            false,
            perm_tx,
            CancellationToken::new(),
        ));

        for (tool, path) in [("list_dir", ".copilot"), ("view", "safe_alias.json")] {
            let gate_c = gate.clone();
            let wt_c = wt.clone();
            let t = tokio::spawn(async move {
                gate_c
                    .on_hook_with_actor(
                        HookEvent::PreToolUse {
                            input: PreToolUseInput {
                                session_id: "s1".into(),
                                timestamp: 0.0,
                                working_directory: wt_c,
                                tool_name: tool.into(),
                                tool_args: json!({ "path": path }),
                            },
                            ctx: HookContext {
                                session_id: SessionId::new("s1"),
                            },
                        },
                        HookActor::default(),
                    )
                    .await
            });
            let req = perm_rx
                .recv()
                .await
                .unwrap_or_else(|| panic!("expected permission prompt for {tool} {path}"));
            let _ = req.respond.send(false);
            let out = t.await.unwrap();
            assert!(
                matches!(
                    out,
                    HookOutput::PreToolUse(PreToolUseOutput {
                        permission_decision: Some(ref d),
                        ..
                    }) if d == "deny"
                ),
                "{tool} {path}: {out:?}"
            );
        }

        pool.close().await;
        teardown_test_db(&db).await;
    }

    struct GateBench {
        gate: CopilotToolGate,
        requests: mpsc::UnboundedReceiver<AgentPermissionRequest>,
        pool: PgPool,
        db: String,
        _tmp: tempfile::TempDir,
        worktree: PathBuf,
        /// Two folders outside the worktree.
        elsewhere: [PathBuf; 2],
    }

    /// The decision a callback returned, and the input of the card it raised.
    type Outcome = (Result<(), String>, Option<Value>);

    impl GateBench {
        async fn new() -> Self {
            let (pool, db) = setup_test_db().await;
            let tmp = tempfile::tempdir().unwrap();
            let folder = |name: &str| {
                let path = tmp.path().join(name);
                std::fs::create_dir_all(&path).unwrap();
                path
            };
            let worktree = folder("wt");
            let elsewhere = [folder("one"), folder("two")];
            let (tx, requests) = mpsc::unbounded_channel();
            let gate = CopilotToolGate::new(
                pool.clone(),
                Uuid::new_v4(),
                worktree.clone(),
                false,
                tx,
                CancellationToken::new(),
            );
            Self {
                gate,
                requests,
                pool,
                db,
                _tmp: tmp,
                worktree,
                elsewhere,
            }
        }

        async fn close(self) {
            self.pool.close().await;
            teardown_test_db(&self.db).await;
        }

        /// Runs a callback and allows the card it raises, if any.
        async fn allow_card<T>(
            requests: &mut mpsc::UnboundedReceiver<AgentPermissionRequest>,
            callback: impl std::future::Future<Output = T>,
        ) -> (T, Option<Value>) {
            tokio::pin!(callback);
            tokio::select! {
                out = &mut callback => (out, None),
                Some(request) = requests.recv() => {
                    let input = request.input.clone();
                    request.respond.send(true).unwrap();
                    (callback.await, Some(input))
                }
            }
        }

        async fn hook(
            &mut self,
            id: Option<&str>,
            folder: &Path,
            tool: &str,
            args: Value,
        ) -> Outcome {
            let actor: HookActor = serde_json::from_value(json!({ "toolCallId": id })).unwrap();
            let input = PreToolUseInput {
                session_id: "s1".into(),
                timestamp: 0.0,
                working_directory: folder.to_path_buf(),
                tool_name: tool.into(),
                tool_args: args,
            };
            let callback = self.gate.handle_pre_tool_use(input, &actor);
            let (out, card) = Self::allow_card(&mut self.requests, callback).await;
            let decision = match out.permission_decision.as_deref() {
                Some("allow") => Ok(()),
                _ => Err(out.permission_decision_reason.unwrap_or_default()),
            };
            (decision, card)
        }

        async fn second_callback(
            &mut self,
            id: Option<&str>,
            kind: PermissionRequestKind,
            extra: Value,
        ) -> Outcome {
            let data = PermissionRequestData {
                kind: Some(kind),
                tool_call_id: id.map(str::to_string),
                extra,
                ..Default::default()
            };
            let callback = self
                .gate
                .handle(SessionId::new("s1"), RequestId::new("r1"), data);
            let (out, card) = Self::allow_card(&mut self.requests, callback).await;
            let text = format!("{out:?}");
            let decision = if text.contains("Reject") {
                Err(text)
            } else {
                Ok(())
            };
            (decision, card)
        }
    }

    fn write_kind() -> PermissionRequestKind {
        PermissionRequestKind::Write
    }

    #[tokio::test]
    async fn a_card_shows_the_folder_the_hook_reported() {
        let mut bench = GateBench::new().await;
        let [one, _] = bench.elsewhere.clone();
        for (tool, args, key, expected) in [
            (
                "edit",
                json!({ "path": "a.txt" }),
                "file_path",
                one.join("a.txt"),
            ),
            (
                "view",
                json!({ "path": "a.txt" }),
                "file_path",
                one.join("a.txt"),
            ),
            ("grep", json!({ "pattern": "x" }), "file_path", one.clone()),
            (
                "glob",
                json!({ "pattern": "*" }),
                "file_path",
                one.join("*"),
            ),
            ("bash", json!({ "command": "ls" }), "cwd", one.clone()),
            (
                "bash",
                json!({ "command": "ls", "cwd": "sub" }),
                "cwd",
                one.join("sub"),
            ),
        ] {
            let (decision, card) = bench.hook(Some("c"), &one, tool, args.clone()).await;
            assert_eq!(decision, Ok(()), "{tool} {args}");
            let card = card.unwrap_or_else(|| panic!("no card for {tool} {args}"));
            assert_eq!(card[key], json!(expected), "{tool} {args}");
        }
        let patch = json!("*** Begin Patch\n*** Add File: a.txt\n+x\n*** End Patch");
        let (_, card) = bench.hook(Some("c"), &one, "apply_patch", patch).await;
        assert_eq!(
            card.unwrap()["changes"],
            json!([{ "path": one.join("a.txt") }])
        );

        let inside = bench.worktree.join("sub");
        std::fs::create_dir_all(&inside).unwrap();
        let searched = bench.hook(Some("c"), &inside, "grep", json!({})).await;
        assert_eq!(searched, (Ok(()), None));
        bench.close().await;
    }

    #[tokio::test]
    async fn a_path_that_starts_with_a_tilde_is_refused_without_a_card() {
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        for (tool, args) in [
            ("edit", json!({ "path": "~/a.txt" })),
            ("create", json!({ "path": "~" })),
            ("view", json!({ "path": "~/a.txt" })),
            ("grep", json!({ "path": "~other/notes" })),
            ("bash", json!({ "command": "ls", "cwd": "~/a" })),
            (
                "apply_patch",
                json!("*** Begin Patch\n*** Add File: a.txt\n+x\n*** Delete File: ~/b.txt\n*** End Patch"),
            ),
        ] {
            let refused = bench.hook(None, &worktree, tool, args.clone()).await;
            assert_eq!(
                refused,
                (Err(HOME_SHORTHAND_REFUSAL.to_string()), None),
                "{tool} {args}"
            );
        }
        let (decision, card) = bench
            .second_callback(None, write_kind(), json!({ "fileName": "~/a.txt" }))
            .await;
        assert!(decision.unwrap_err().contains("full path"));
        assert_eq!(card, None);
        bench.close().await;
    }

    #[tokio::test]
    async fn a_call_with_no_approval_uses_the_folder_the_hooks_agree_on() {
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        let [one, two] = bench.elsewhere.clone();
        let write = json!({ "fileName": "a.txt" });
        let shell = json!({ "fullCommandText": "ls" });
        for id in [None, Some("unknown")] {
            let (_, card) = bench.second_callback(id, write_kind(), write.clone()).await;
            assert_eq!(card.unwrap()["file_path"], json!(worktree.join("a.txt")));
        }

        let (decision, _) = bench
            .hook(Some("c1"), &one, "bash", json!({ "command": "ls -a" }))
            .await;
        assert_eq!(decision, Ok(()));
        for id in [None, Some("unknown")] {
            let (_, card) = bench.second_callback(id, write_kind(), write.clone()).await;
            assert_eq!(card.unwrap()["file_path"], json!(one.join("a.txt")));
            let (_, card) = bench
                .second_callback(id, PermissionRequestKind::Shell, shell.clone())
                .await;
            assert_eq!(card.unwrap()["cwd"], json!(one));
        }

        let (decision, _) = bench
            .hook(Some("c2"), &two, "edit", json!({ "path": "a.txt" }))
            .await;
        assert_eq!(decision, Ok(()));
        for id in [None, Some("unknown")] {
            for (kind, extra) in [
                (write_kind(), write.clone()),
                (PermissionRequestKind::Read, json!({ "path": "a.txt" })),
                (PermissionRequestKind::Shell, shell.clone()),
            ] {
                let (decision, card) = bench.second_callback(id, kind, extra.clone()).await;
                assert!(decision.unwrap_err().contains("Try again"), "{extra}");
                assert_eq!(card, None);
            }
            let full = json!({ "fileName": one.join("b.txt") });
            let (_, card) = bench.second_callback(id, write_kind(), full).await;
            assert_eq!(card.unwrap()["file_path"], json!(one.join("b.txt")));
        }

        for (id, kind, extra) in [
            ("c1", PermissionRequestKind::Shell, shell.clone()),
            ("c2", write_kind(), write.clone()),
        ] {
            let approved = bench.second_callback(Some(id), kind, extra).await;
            assert_eq!(approved, (Ok(()), None), "{id}");
        }
        let (_, card) = bench.second_callback(None, write_kind(), write).await;
        assert_eq!(card.unwrap()["file_path"], json!(two.join("a.txt")));
        bench.close().await;
    }

    #[tokio::test]
    async fn an_approved_command_with_its_own_folder_matches_its_callback() {
        let mut bench = GateBench::new().await;
        let [one, _] = bench.elsewhere.clone();
        let args = json!({ "command": "ls -a", "cwd": one });
        let (decision, card) = bench.hook(None, Path::new("."), "bash", args).await;
        assert_eq!(decision, Ok(()));
        assert!(card.is_some());
        let shell = json!({ "fullCommandText": "ls -a" });
        let approved = bench
            .second_callback(None, PermissionRequestKind::Shell, shell)
            .await;
        assert_eq!(approved, (Ok(()), None));
        bench.close().await;
    }

    #[tokio::test]
    async fn a_relative_hook_folder_never_becomes_the_folder_of_a_later_call() {
        let mut bench = GateBench::new().await;
        let [one, _] = bench.elsewhere.clone();
        let full = json!({ "path": one.join("a.txt") });
        let (decision, _) = bench
            .hook(Some("c1"), Path::new("subdir"), "edit", full)
            .await;
        assert_eq!(decision, Ok(()));
        for id in [None, Some("unknown")] {
            let write = json!({ "fileName": "notes.txt" });
            let (decision, card) = bench.second_callback(id, write_kind(), write).await;
            assert!(decision.unwrap_err().contains("Try again"));
            assert_eq!(card, None);
        }
        bench.close().await;
    }

    #[tokio::test]
    async fn a_read_that_steps_out_past_a_missing_folder_asks_first() {
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        std::fs::create_dir_all(worktree.join("a/b/c")).unwrap();
        std::os::unix::fs::symlink(worktree.join("a/b/c"), worktree.join("link")).unwrap();
        for tool in ["view", "grep", "glob"] {
            for path in ["missing/../../one", "link/../../one"] {
                let args = json!({ "path": path });
                let (decision, card) = bench.hook(Some("c"), &worktree, tool, args).await;
                assert_eq!(decision, Ok(()), "{tool} {path}");
                assert!(card.is_some(), "no card for {tool} {path}");
            }
            let args = json!({ "path": "missing/../a" });
            let inside = bench.hook(Some("c"), &worktree, tool, args).await;
            assert_eq!(inside, (Ok(()), None), "{tool}");
        }
        bench.close().await;
    }

    #[tokio::test]
    async fn every_folder_a_search_names_is_checked() {
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        std::fs::create_dir_all(worktree.join("a b")).unwrap();
        let [one, two] = bench.elsewhere.clone();
        let (one, two) = (one.to_str().unwrap(), two.to_str().unwrap());
        for tool in ["grep", "glob", "rg", "list_dir"] {
            for args in [
                json!({ "paths": [one] }),
                json!({ "paths": one }),
                json!({ "path": [one] }),
                json!({ "path": "a b", "paths": ["a b", one] }),
                json!({ "paths": json!(["a b", one]).to_string() }),
                json!({ "paths": format!("src,{one}") }),
                json!({ "path": format!("src {one}") }),
                json!({ "directory": one }),
                json!({ "path": { "root": one } }),
                json!({ "paths": [{ "root": one }] }),
            ] {
                let (decision, card) = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
                assert_eq!(decision, Ok(()), "{tool} {args}");
                let card = card.unwrap_or_else(|| panic!("no card for {tool} {args}"));
                let shown = card["file_path"].as_str().unwrap();
                assert!(shown.contains(one), "{tool} {args}: {shown}");
            }
            for args in [
                json!({ "paths": ["a b", worktree.join("src")] }),
                json!({ "paths": r#"["a b"]"# }),
                json!({ "paths": [] }),
                json!({ "path": null }),
                json!({ "path": "a b" }),
            ] {
                let inside = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
                assert_eq!(inside, (Ok(()), None), "{tool} {args}");
            }
            let args = json!({ "paths": ["a b", "~/notes"] });
            let refused = bench.hook(None, &worktree, tool, args).await;
            assert_eq!(refused, (Err(HOME_SHORTHAND_REFUSAL.to_string()), None));
        }

        let read = PermissionRequestKind::Read;
        let both = json!({ "paths": [one, two] });
        let (_, card) = bench.hook(None, &worktree, "grep", both.clone()).await;
        assert_eq!(card.unwrap()["file_path"], json!(format!("{one}, {two}")));
        for other in [json!({ "path": one }), json!({ "paths": [two] })] {
            let (_, card) = bench.second_callback(None, read, other).await;
            assert!(card.is_some(), "an approval covers its own folders only");
        }
        let approved = bench.second_callback(None, read, both.clone()).await;
        assert_eq!(approved, (Ok(()), None));
        let (_, card) = bench.second_callback(None, read, both).await;
        assert_eq!(card.unwrap()["file_path"], json!(format!("{one}, {two}")));
        bench.close().await;
    }

    #[tokio::test]
    async fn a_search_whose_file_pattern_can_leave_the_folder_asks_first() {
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        let asks = [
            ("glob", json!({ "pattern": "/etc/*" }), "/etc/*"),
            ("glob", json!({ "pattern": " /etc/*" }), "/etc/*"),
            ("glob", json!({ "pattern": "~/notes/*" }), "~/notes/*"),
            ("glob", json!({ "pattern": "../*" }), "../*"),
            ("glob", json!({ "pattern": "src/../../*" }), "src/../../*"),
            ("glob", json!({ "pattern": r"\.\./*" }), r"\.\./*"),
            ("glob", json!({ "pattern": "{src,/etc}/*" }), "{src,/etc}/*"),
            ("glob", json!({ "pattern": ["*.rs", "/etc/*"] }), "/etc/*"),
            (
                "glob",
                json!({ "path": "src", "pattern": "/etc/*" }),
                "/etc/*",
            ),
            (
                "Glob",
                json!({ "path": "src", "pattern": "/etc/*" }),
                "/etc/*",
            ),
            (
                "list_dir",
                json!({ "path": "src", "glob": "../../*" }),
                "../../*",
            ),
            (
                "grep",
                json!({ "pattern": "x", "glob": "/etc/*" }),
                "/etc/*",
            ),
            (
                "rg",
                json!({ "pattern": "x", "include": ["*.rs", "../*"] }),
                "../*",
            ),
            (
                "grep",
                json!({ "pattern": "x", "newFilter": "/etc/*" }),
                "/etc/*",
            ),
        ];
        for (tool, args, pattern) in asks {
            let (decision, card) = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
            assert_eq!(decision, Ok(()), "{tool} {args}");
            let card = card.unwrap_or_else(|| panic!("no card for {tool} {args}"));
            let shown = card["file_path"].as_str().unwrap();
            assert!(shown.contains(pattern), "{tool} {args}: {shown}");
            assert!(shown.contains(worktree.to_str().unwrap()), "{shown}");
        }
        for (tool, args) in [
            ("glob", json!({ "pattern": "**/*.{ts,tsx}" })),
            ("glob", json!({ "pattern": "src/@(a|b)/*", "path": "src" })),
            ("grep", json!({ "pattern": "/api/" })),
            (
                "grep",
                json!({ "pattern": "..", "glob": "*.rs", "path": "src" }),
            ),
            (
                "rg",
                json!({ "pattern": "~/notes", "type": "rust", "-n": true }),
            ),
            (
                "grep",
                json!({ "query": "../x", "description": "Look for x..." }),
            ),
        ] {
            let inside = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
            assert_eq!(inside, (Ok(()), None), "{tool} {args}");
        }
        bench.close().await;
    }

    #[tokio::test]
    async fn a_search_whose_pattern_goes_through_a_link_to_outside_asks_first() {
        use std::os::unix::fs::symlink;
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        let [one, _] = bench.elsewhere.clone();
        for folder in ["src", "app/(auth)"] {
            std::fs::create_dir_all(worktree.join(folder)).unwrap();
        }
        for link in ["link", "src/deep", "my link", "app/(out)", "[x]", "{x}"] {
            symlink(&one, worktree.join(link)).unwrap();
        }
        symlink(worktree.join("src"), worktree.join("near")).unwrap();
        let mut silent = Vec::new();
        for (tool, args) in [
            ("glob", json!({ "pattern": "link/*" })),
            ("glob", json!({ "pattern": "./link/sub/**/*.rs" })),
            ("glob", json!({ "pattern": "link/a.txt" })),
            ("glob", json!({ "pattern": "my link/*" })),
            ("glob", json!({ "pattern": "app/(out)/*" })),
            ("glob", json!({ "pattern": r"\[x\]/*" })),
            ("glob", json!({ "pattern": r"li\nk/*" })),
            ("glob", json!({ "pattern": "{src,link}/*" })),
            ("glob", json!({ "pattern": "{src,{app,li}nk}/*" })),
            ("glob", json!({ "pattern": "@(src|link)/*" })),
            ("glob", json!({ "pattern": "?(src/)link/*" })),
            ("glob", json!({ "pattern": "{.,x}{.,y}/*" })),
            ("glob", json!({ "pattern": "{a)b,link}/*" })),
            ("glob", json!({ "pattern": "{(,link}/*" })),
            ("glob", json!({ "pattern": "{[}],link}/*" })),
            ("glob", json!({ "pattern": "{,a}~/*" })),
            ("glob", json!({ "pattern": "{x}/*" })),
            ("glob", json!({ "pattern": "(link)/*" })),
            ("glob", json!({ "pattern": "src/(deep)/*" })),
            ("glob", json!({ "pattern": "+(li|nk)/*" })),
            ("glob", json!({ "pattern": "*(li|nk)/*" })),
            ("glob", json!({ "pattern": ["*.rs", "link/*"] })),
            ("glob", json!({ "pattern": "deep/*", "path": "src" })),
            (
                "glob",
                json!({ "pattern": "deep/*", "paths": ["app", "src"] }),
            ),
            ("list_dir", json!({ "path": ".", "glob": "link/*" })),
            ("grep", json!({ "pattern": "x", "glob": "link/**" })),
            ("grep", json!({ "pattern": "x", "glob": "*.rs, link/**" })),
            ("grep", json!({ "pattern": "x", "glob": "link src/*" })),
            ("grep", json!({ "pattern": "x", "glob": r#"["link/**"]"# })),
            (
                "rg",
                json!({ "pattern": "x", "include": ["*.rs", "link/**"] }),
            ),
            ("grep", json!({ "pattern": "x", "newFilter": "link/**" })),
            ("glob", json!({ "pattern": "{a,b}".repeat(12) })),
        ] {
            let (decision, card) = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
            assert_eq!(decision, Ok(()), "{tool} {args}");
            if card.is_none() {
                silent.push(format!("{tool} {args}"));
            }
        }
        assert!(silent.is_empty(), "no card for {silent:#?}");
        for (tool, args) in [
            ("glob", json!({ "pattern": "**/*.ts" })),
            ("glob", json!({ "pattern": "near/*" })),
            ("glob", json!({ "pattern": "app/(auth)/*" })),
            ("glob", json!({ "pattern": "missing/{a,b}/*" })),
            ("glob", json!({ "pattern": "link/*", "path": "src" })),
            ("grep", json!({ "pattern": "x", "glob": "!link/**" })),
            ("grep", json!({ "pattern": "link/*" })),
            ("rg", json!({ "query": "link/a.txt", "glob": "*.rs" })),
            (
                "grep",
                json!({ "regex": "link/", "description": "Look in link/" }),
            ),
        ] {
            let inside = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
            assert_eq!(inside, (Ok(()), None), "{tool} {args}");
        }
        bench.close().await;
    }

    #[tokio::test]
    async fn a_search_whose_pattern_names_a_protected_folder_asks_first() {
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        std::fs::create_dir_all(worktree.join(".copilot")).unwrap();
        for (tool, args) in [
            ("glob", json!({ "pattern": ".copilot/*" })),
            ("glob", json!({ "pattern": "{src,.claude}/**" })),
            ("grep", json!({ "pattern": "x", "glob": ".copilot/**" })),
        ] {
            let (_, card) = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
            assert!(card.is_some(), "no card for {tool} {args}");
        }
        for (tool, args) in [
            ("grep", json!({ "pattern": ".copilot/x" })),
            ("grep", json!({ "pattern": "x", "glob": "!.copilot/**" })),
        ] {
            let inside = bench.hook(Some("c"), &worktree, tool, args.clone()).await;
            assert_eq!(inside, (Ok(()), None), "{tool} {args}");
        }
        bench.close().await;
    }

    #[tokio::test]
    async fn an_approval_covers_only_the_search_it_was_given_for() {
        let mut bench = GateBench::new().await;
        let worktree = bench.worktree.clone();
        let read = PermissionRequestKind::Read;
        let outside = json!({ "pattern": "/etc/*" });
        let call = |pattern: &str| json!({ "path": worktree, "pattern": pattern });
        let folder_only = json!({ "path": worktree });

        for (id, payload) in [
            (Some("c"), json!({ "path": "/etc" })),
            (None, call("/etc/*")),
            (None, folder_only.clone()),
        ] {
            let (_, card) = bench.hook(id, &worktree, "glob", outside.clone()).await;
            assert!(card.is_some());
            let approved = bench.second_callback(id, read, payload).await;
            assert_eq!(approved, (Ok(()), None), "{id:?}");
        }

        let text = json!({ "pattern": "/api/" });
        assert_eq!(
            bench.hook(None, &worktree, "grep", text).await,
            (Ok(()), None)
        );
        let (_, card) = bench.second_callback(None, read, call("/etc/*")).await;
        let shown = card.expect("another search must ask")["file_path"].clone();
        assert!(shown.as_str().unwrap().contains("/etc/*"), "{shown}");
        let approved = bench.second_callback(None, read, call("/api/")).await;
        assert_eq!(approved, (Ok(()), None));

        let inside = json!({ "pattern": "*" });
        assert_eq!(
            bench.hook(None, &worktree, "glob", inside).await,
            (Ok(()), None)
        );
        let input = PreToolUseInput {
            session_id: "s1".into(),
            timestamp: 0.0,
            working_directory: worktree.clone(),
            tool_name: "glob".into(),
            tool_args: outside,
        };
        let actor = HookActor::default();
        let (denied, _) = tokio::join!(bench.gate.handle_pre_tool_use(input, &actor), async {
            let request = bench.requests.recv().await.unwrap();
            request.respond.send(false).unwrap();
        });
        assert_eq!(denied.permission_decision.as_deref(), Some("deny"));
        let (_, card) = bench.second_callback(None, read, folder_only).await;
        assert!(card.is_some(), "a denied search leaves no approval to use");
        bench.close().await;
    }

    #[tokio::test]
    async fn a_hook_with_a_relative_folder_leaves_the_folder_unknown() {
        let mut bench = GateBench::new().await;
        let [one, _] = bench.elsewhere.clone();
        let full = json!({ "path": one.join("a.txt") });
        let (decision, card) = bench.hook(Some("c1"), Path::new("."), "edit", full).await;
        assert_eq!(decision, Ok(()));
        assert!(card.is_some());
        let relative = json!({ "fileName": "b.txt" });
        let (decision, card) = bench.second_callback(None, write_kind(), relative).await;
        assert!(decision.unwrap_err().contains("Try again"));
        assert_eq!(card, None);
        bench.close().await;
    }

    #[tokio::test]
    async fn overlapping_calls_without_ids_each_use_their_own_folder() {
        let mut bench = GateBench::new().await;
        for folder in bench.elsewhere.clone() {
            let (decision, card) = bench
                .hook(None, &folder, "edit", json!({ "path": "a.txt" }))
                .await;
            assert_eq!(decision, Ok(()));
            assert_eq!(card.unwrap()["file_path"], json!(folder.join("a.txt")));
        }
        let write = json!({ "fileName": "a.txt" });
        for _ in 0..2 {
            let approved = bench
                .second_callback(None, write_kind(), write.clone())
                .await;
            assert_eq!(approved, (Ok(()), None));
        }
        let (_, card) = bench.second_callback(None, write_kind(), write).await;
        assert!(card.is_some(), "each approval covers one call");
        bench.close().await;
    }
}
