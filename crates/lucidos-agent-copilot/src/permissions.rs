//! In-process permission and question callbacks bridging `copilot-sdk` into
//! Lucidos's unified permission core (ADR 0571, ADR 0641, ADR 0881).
//!
//! INVARIANT: Every tool call is gated fail-closed through `preToolUse` and
//! `onPermissionRequest` before execution. Any error, cancellation, or closed
//! channel denies execution.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use copilot_sdk::handler::{
    PermissionHandler, PermissionResult, UserInputHandler, UserInputResponse,
};
use copilot_sdk::hooks::{
    HookActor, HookEvent, HookOutput, PreToolUseInput, PreToolUseOutput, SessionHooks,
};
use copilot_sdk::{PermissionRequestData, PermissionRequestKind, RequestId, SessionId};
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::engine::git_ops::{plan_marker_state, PlanMarkerState};
use crate::prompt::QUESTION_TOOL;
use crate::runtime::{
    AgentPermissionRequest, AgentQuestionOption, AgentQuestionReply, AgentQuestionRequest,
};
use lucidos_core::ports::guard::open_question_refusal;

const APPROVAL_TTL: Duration = Duration::from_secs(30);
const DENIED_BY_LUCIDOS: &str = "Denied by Lucidos permission policy.";

/// One-shot ledger linking a `preToolUse` approval to the following
/// `onPermissionRequest` callback for the same call. Prevents double cards
/// while keeping standalone `onPermissionRequest` calls fail-closed.
#[derive(Default)]
struct ApprovalLedger {
    by_call_id: HashMap<String, Instant>,
    /// Unkeyed approvals bind both `(kind_key, target_fingerprint)` so a
    /// leftover token can never authorize an unrelated path or command.
    unkeyed: VecDeque<(String, String, Instant)>,
}

impl ApprovalLedger {
    fn prune(&mut self, now: Instant) {
        self.by_call_id
            .retain(|_, exp| exp.saturating_duration_since(now) > Duration::ZERO);
        while let Some((_, _, exp)) = self.unkeyed.front() {
            if exp.saturating_duration_since(now) == Duration::ZERO {
                self.unkeyed.pop_front();
            } else {
                break;
            }
        }
    }

    fn record(&mut self, tool_call_id: Option<&str>, kind_key: &str, fingerprint: Option<&str>) {
        let now = Instant::now();
        self.prune(now);
        let exp = now + APPROVAL_TTL;
        if let Some(id) = tool_call_id.filter(|s| !s.is_empty()) {
            self.by_call_id.insert(id.to_string(), exp);
        } else if let Some(fp) = fingerprint.filter(|s| !s.is_empty()) {
            self.unkeyed
                .push_back((kind_key.to_string(), fp.to_string(), exp));
        }
    }

    fn consume(
        &mut self,
        tool_call_id: Option<&str>,
        kind_key: &str,
        fingerprint: Option<&str>,
    ) -> bool {
        let now = Instant::now();
        self.prune(now);
        if let Some(id) = tool_call_id.filter(|s| !s.is_empty()) {
            return self.by_call_id.remove(id).is_some();
        }
        let Some(fp) = fingerprint.filter(|s| !s.is_empty()) else {
            return false;
        };
        if let Some(pos) = self
            .unkeyed
            .iter()
            .position(|(k, f, _)| k == kind_key && f == fp)
        {
            self.unkeyed.remove(pos);
            return true;
        }
        false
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
        }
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

        let category = classify_tool(tool_name);
        match category {
            ToolCategory::Command => {
                let normalized = normalize_command_args(&input.tool_args, &self.worktree);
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
                        self.record_approval(raw_call_id.as_deref(), "shell", Some(command));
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
                    // The hook reports where the tool actually runs. A relative
                    // working directory cannot establish an absolute target.
                    let body = patch_body(&input.tool_args);
                    let targets: Vec<_> = body
                        .and_then(extract_patch_paths)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|path| resolve_against_worktree(path, &input.working_directory))
                        .collect();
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
                        if targets
                            .iter()
                            .all(|path| path.is_absolute() && !path_is_protected_marker(path))
                        {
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
                    let resolved_path = raw_path
                        .as_deref()
                        .map(|p| resolve_against_worktree(p, &self.worktree));
                    let normalized = normalize_file_args(
                        &input.tool_args,
                        resolved_path.as_deref(),
                        raw_path.as_deref(),
                    );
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
                        self.record_approval(
                            raw_call_id.as_deref(),
                            "write",
                            fingerprint.as_deref(),
                        );
                        allow()
                    }
                    Ok(false) => deny(DENIED_BY_LUCIDOS),
                    Err(reason) => deny(reason),
                }
            }
            ToolCategory::FileRead => {
                let raw_path = extract_file_path(&input.tool_args);
                let target = match raw_path.as_deref() {
                    Some(p) if !p.trim().is_empty() => resolve_against_worktree(p, &self.worktree),
                    // Directory search tools (`grep`, `glob`, `rg`, `list_dir`) default to worktree.
                    _ if matches!(tool_name, "grep" | "glob" | "rg" | "list_dir") => {
                        self.worktree.clone()
                    }
                    _ => return deny("File read tool call is missing a path."),
                };
                let fingerprint = canonical_fingerprint(&target);
                if resolves_inside(&target, &self.worktree) && !path_is_protected_marker(&target) {
                    self.record_approval(raw_call_id.as_deref(), "read", Some(&fingerprint));
                    return allow();
                }
                let normalized =
                    normalize_file_args(&input.tool_args, Some(&target), raw_path.as_deref());
                match self
                    .ask_engine_permission(call_id, tool_name.to_string(), normalized)
                    .await
                {
                    Ok(true) => {
                        self.record_approval(raw_call_id.as_deref(), "read", Some(&fingerprint));
                        allow()
                    }
                    Ok(false) => deny(DENIED_BY_LUCIDOS),
                    Err(reason) => deny(reason),
                }
            }
            ToolCategory::Other => {
                match self
                    .ask_engine_permission(call_id, tool_name.to_string(), input.tool_args)
                    .await
                {
                    Ok(true) => {
                        self.record_approval(raw_call_id.as_deref(), "other", None);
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

    fn record_approval(
        &self,
        tool_call_id: Option<&str>,
        kind_key: &str,
        fingerprint: Option<&str>,
    ) {
        if let Ok(mut ledger) = self.approvals.lock() {
            ledger.record(tool_call_id, kind_key, fingerprint);
        }
    }

    fn consume_approval(
        &self,
        tool_call_id: Option<&str>,
        kind_key: &str,
        fingerprint: Option<&str>,
    ) -> bool {
        self.approvals
            .lock()
            .map(|mut ledger| ledger.consume(tool_call_id, kind_key, fingerprint))
            .unwrap_or(false)
    }
}

#[async_trait]
impl SessionHooks for CopilotToolGate {
    async fn on_hook_with_actor(&self, event: HookEvent, actor: HookActor) -> HookOutput {
        match event {
            HookEvent::PreToolUse { input, .. } => {
                HookOutput::PreToolUse(self.handle_pre_tool_use(input, &actor).await)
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
        let kind_key = permission_kind_key(data.kind.as_ref());
        let (tool_name, input) = map_permission_request(&data, &self.worktree);
        let fingerprint =
            permission_request_fingerprint(data.kind.as_ref(), &input, &self.worktree);
        if self.consume_approval(
            data.tool_call_id.as_deref(),
            kind_key,
            fingerprint.as_deref(),
        ) {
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

        if matches!(data.kind, Some(PermissionRequestKind::Write)) {
            let targets: Vec<_> = extract_file_path(&input)
                .map(|path| resolve_against_worktree(&path, &self.worktree))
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

fn map_permission_request(data: &PermissionRequestData, worktree: &Path) -> (String, Value) {
    let payload = Value::from(data);
    match data.kind {
        Some(PermissionRequestKind::Shell) => {
            let cmd = payload
                .get("fullCommandText")
                .or_else(|| payload.get("command"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            (
                "bash".to_string(),
                json!({
                    "command": cmd,
                    "cwd": worktree.to_string_lossy(),
                }),
            )
        }
        Some(PermissionRequestKind::Write) => {
            let raw = extract_file_path(&payload);
            let resolved = raw
                .as_deref()
                .map(|p| resolve_against_worktree(p, worktree));
            (
                "edit".to_string(),
                normalize_file_args(&payload, resolved.as_deref(), raw.as_deref()),
            )
        }
        Some(PermissionRequestKind::Read) => {
            let raw = extract_file_path(&payload);
            let resolved = raw
                .as_deref()
                .map(|p| resolve_against_worktree(p, worktree));
            (
                "view".to_string(),
                normalize_file_args(&payload, resolved.as_deref(), raw.as_deref()),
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
    }
}

fn normalize_command_args(args: &Value, worktree: &Path) -> Value {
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
    if !obj.contains_key("cwd") {
        obj.insert(
            "cwd".to_string(),
            Value::String(worktree.to_string_lossy().into_owned()),
        );
    }
    Value::Object(obj)
}

fn extract_file_path(args: &Value) -> Option<String> {
    for key in ["file_path", "path", "filePath", "target_file", "fileName"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn resolve_against_worktree(raw: &str, worktree: &Path) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        worktree.join(p)
    }
}

fn normalize_file_args(args: &Value, resolved: Option<&Path>, raw: Option<&str>) -> Value {
    let mut obj = args.as_object().cloned().unwrap_or_default();
    if let Some(path) = resolved {
        obj.insert(
            "file_path".to_string(),
            Value::String(path.to_string_lossy().into_owned()),
        );
    } else if let Some(raw) = raw {
        obj.insert("file_path".to_string(), Value::String(raw.to_string()));
    }
    Value::Object(obj)
}

fn permission_request_fingerprint(
    kind: Option<&PermissionRequestKind>,
    input: &Value,
    worktree: &Path,
) -> Option<String> {
    match kind {
        Some(PermissionRequestKind::Shell) => input
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        Some(PermissionRequestKind::Write | PermissionRequestKind::Read) => {
            extract_file_path(input)
                .map(|p| canonical_fingerprint(&resolve_against_worktree(&p, worktree)))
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
    let abs = resolve_against_worktree(file_path, worktree);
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
    let branch_out = tokio::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(worktree)
        .output()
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

    let common_out = tokio::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(worktree)
        .output()
        .await
        .ok()?;
    let repo_root = if common_out.status.success() {
        let common = PathBuf::from(String::from_utf8_lossy(&common_out.stdout).trim());
        common.parent().map(Path::to_path_buf).unwrap_or(common)
    } else {
        worktree.to_path_buf()
    };
    Some((repo_root, branch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_ops::PlanMarkerKind;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use copilot_sdk::hooks::HookContext;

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
        ledger.record(None, "read", Some("/wt/hello.txt"));

        // Distinct keyed request MUST NOT consume the unkeyed token.
        assert!(!ledger.consume(Some("call-99"), "read", Some("/etc/passwd")));
        assert!(!ledger.consume(Some("call-99"), "read", Some("/wt/hello.txt")));
        // Unkeyed request for a different path MUST NOT steal the token.
        assert!(!ledger.consume(None, "read", Some("/etc/passwd")));
        assert!(!ledger.consume(None, "read", Some("/wt/.copilot/config.json")));
        assert!(!ledger.consume(None, "read", None));
        // Exact unkeyed (kind, fingerprint) matches once and is consumed.
        assert!(ledger.consume(None, "read", Some("/wt/hello.txt")));
        assert!(!ledger.consume(None, "read", Some("/wt/hello.txt")));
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
}
