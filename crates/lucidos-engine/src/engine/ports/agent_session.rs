//! Tier-4 port for `lucidos-agent-session` (Wave D).
//!
//! Registered once at boot by `lucidos-engine-bin/src/wiring/agent_session.rs`.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::api_shared::actor::NOT_ATTESTED_AS_OWNER;
use crate::core::apps::is_valid_app_id;
use crate::core::db_retry::retry_transient_read;
use crate::core::EventRow;
use crate::engine::agent_host::SettleTerminal;
use crate::engine::bash_background::CompletionDelivery;
use crate::engine::change_ops::apply_claim::ApplyClaim;
use crate::engine::change_ops::LiveSessionInfo;
use crate::engine::child_report_channel::ChildReport;
use crate::engine::continuation_queries::{
    continuation_superseded_events_sql, CC_LIFECYCLE_EVENTS_SQL,
};
use crate::engine::event_bus::late_failure::RunStart;
use crate::engine::event_bus::{EventBus, SpawnRequest};
use crate::engine::handoff_state::between_successor_sessions;
use crate::engine::pending_handoff::Implementer;
use crate::engine::permission::menu::{
    ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL, DONT_ALLOW_LABEL,
};
use crate::engine::permission::remote_start::thread_start;
use crate::engine::permission::{
    raise_turn_holding_request, Action, Holder, Lifetime, PermissionCardText, PermissionChoice,
    PermissionRequest, RequestCard, RequestOption,
};
use crate::engine::ports::agent_loop::{settle_stuck_running_thread, stuck_settle_event};
use crate::engine::ports::chat::images_for_row;
use crate::engine::replay_inputs::{rebuilt_inputs, RebuiltInput};
use crate::engine::session_claim::SpawnClaim;
use crate::engine::session_copy::{SessionCopy, SideQuestionFailure};
use crate::engine::session_queries::{default_claude_config_dir, live_claude_config_dir};
use crate::engine::start_failure::StartAwaitsOwner;
use crate::engine::thread_events::{
    ActorMode, AnswerKind, EngineReason, EventChannel, MessageOrigin, RemoteStartAsk, SpawnVerdict,
    ThreadDirection, CACHE_KEEP_ALIVE_REASON_KIND,
};
use crate::engine::thread_lifecycle::ThreadStatus;
use crate::engine::thread_stop::{
    canonical_event_id_sql, NOT_TAKEN_SQL, OWED_ROW_COLUMNS, UNSETTLED_INPUT_SQL,
};
use crate::engine::types::{
    AgentSession, AgentUserInput, ChatImage, InputAnswered, ProcessResult, RedeliveredInput,
};
use crate::engine::{release_change_claim, BuildRequest, LucidosEngine};
use crate::runtime::InputWithdrawal;
use crate::triggers::TriggerConfig;
pub use lucidos_core::engine::permission::trigger_start::{
    trigger_start_card, ALWAYS_ALLOW_TRIGGER_START_LABEL,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub fn ended_waits_note(ended_with_others: &[String]) -> String {
    if ended_with_others.is_empty() {
        return String::new();
    }
    format!(
        " It also ended your wait for {}, which watched more than this task. Re-arm it \
         if you still need the rest.",
        ended_with_others.join("; ")
    )
}

pub fn mark_turn_boundary(s: &mut AgentSession) {
    s.is_waiting = true;
    s.redirect_cause = None;
    s.cancel_actor = None;
    s.in_ceiling_reentry = false;
    if futures::FutureExt::now_or_never(s.interrupt.notified()).is_some() {
        crate::log_legacy!(
            "[AgentSession] Retired an interrupt that arrived after its turn's Result"
        );
    }
}

pub struct ChangeClaimGuard {
    sessions: Option<Arc<Mutex<HashMap<Uuid, AgentSession>>>>,
    thread_id: Uuid,
    claimant: UnboundedSender<AgentUserInput>,
}

impl ChangeClaimGuard {
    pub fn new(
        sessions: Arc<Mutex<HashMap<Uuid, AgentSession>>>,
        thread_id: Uuid,
        claimant: UnboundedSender<AgentUserInput>,
    ) -> Self {
        Self {
            sessions: Some(sessions),
            thread_id,
            claimant,
        }
    }

    pub async fn release(mut self) {
        let Some(sessions) = self.sessions.clone() else {
            return;
        };
        let mut map = sessions.lock().await;
        self.sessions = None;
        release_change_claim(&mut map, self.thread_id, &self.claimant);
    }
}

impl Drop for ChangeClaimGuard {
    fn drop(&mut self) {
        let Some(sessions) = self.sessions.take() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (thread_id, claimant) = (self.thread_id, self.claimant.clone());
        handle.spawn(async move {
            release_change_claim(&mut *sessions.lock().await, thread_id, &claimant);
            crate::log_legacy!(
                "[AgentSession] A change claim on thread {} outlived its work and was released on drop",
                thread_id
            );
        });
    }
}

pub async fn wait_for_prompt_turn(
    answered: tokio::sync::oneshot::Receiver<InputAnswered>,
    context: &str,
) -> Result<(), BoxError> {
    match answered.await {
        Ok(InputAnswered::TurnEnded) => Ok(()),
        Ok(InputAnswered::Rejected) => {
            Err(format!("The coding agent rejected the prompt while {}", context).into())
        }
        Err(_) => Err(format!("Coding agent session ended while {}", context).into()),
    }
}

pub async fn probe_merge_conflicts(worktree_path: &Path) -> Vec<String> {
    crate::engine::git_ops::probe_merge(worktree_path, "HEAD", "main")
        .await
        .into_conflicts()
}

pub const CC_TURN_CLOSER_EVENTS: &str =
    "'CodingAgentIdled', 'SessionEnded', 'ChangeApplied', 'ChangeDiscarded'";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleAnchor {
    Found(String),
    Absent,
    Unknown,
}

impl IdleAnchor {
    pub fn found(&self) -> Option<&str> {
        match self {
            Self::Found(sha) => Some(sha.as_str()),
            Self::Absent | Self::Unknown => None,
        }
    }
}

pub async fn lookup_latest_worktree_head_sha(pool: &PgPool, thread_id: Uuid) -> IdleAnchor {
    match sqlx::query_scalar::<_, Option<String>>(
        "SELECT payload->>'worktree_head_sha' FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentIdled' \
           AND payload->>'worktree_head_sha' IS NOT NULL \
           AND payload->>'worktree_head_sha' != '' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => match row.flatten().filter(|s| !s.is_empty()) {
            Some(sha) => IdleAnchor::Found(sha),
            None => IdleAnchor::Absent,
        },
        Err(e) => {
            crate::log_legacy!(
                "[AgentSession] Failed to look up latest worktree_head_sha for {}: {}",
                thread_id,
                e
            );
            IdleAnchor::Unknown
        }
    }
}

pub async fn blocking_policy(pool: &PgPool, thread_id: Uuid) -> Option<&'static str> {
    let provider_error = sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT payload->'provider_error' FROM events \
         WHERE thread_id = $1 AND event_type = 'ResponseFailed' \
           AND jsonb_typeof(payload->'provider_error') = 'object' \
           AND sequence > COALESCE(( \
                 SELECT MAX(sequence) FROM events \
                 WHERE thread_id = $1 AND event_type = 'SessionStarted'), 0) \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[AgentSession] Failed to look up a provider block for {}: {}",
            thread_id,
            e
        );
        None
    })
    .flatten()?;
    serde_json::from_value::<crate::engine::thread_events::ProviderError>(provider_error)
        .ok()?
        .policy_name()
}

pub async fn lookup_latest_session_repo_and_branch(
    pool: &PgPool,
    thread_id: Uuid,
) -> Option<(String, String)> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT payload->>'repo_id', payload->>'branch' FROM events \
         WHERE thread_id = $1 AND event_type = 'SessionStarted' \
           AND payload->>'repo_id' IS NOT NULL AND payload->>'repo_id' <> '' \
           AND payload->>'branch' IS NOT NULL AND payload->>'branch' <> '' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        crate::log_legacy!(
            "[AgentSession] Failed to look up session repo+branch for {}: {}",
            thread_id,
            e
        );
        e
    })
    .ok()
    .flatten()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAccountPin {
    pub dir: String,
    pub explicit: Option<bool>,
}

impl RecordedAccountPin {
    pub fn resolve(&self, user_env_vars: &[(String, String)]) -> crate::runtime::AccountPin {
        crate::runtime::AccountPin::from_recorded(
            self.dir.clone(),
            self.explicit,
            live_claude_config_dir(user_env_vars).as_deref(),
            default_claude_config_dir().as_deref(),
        )
    }
}

pub async fn lookup_pinned_cc_config_dir(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<RecordedAccountPin>, sqlx::Error> {
    let pinned = sqlx::query_as::<_, (String, Option<bool>)>(
        "SELECT payload->>'claude_config_dir', \
                (payload->>'claude_config_dir_explicit')::boolean FROM events \
         WHERE thread_id = $1 \
           AND event_type IN ('CodingAgentIdled', 'CodingAgentSettingsChanged') \
           AND payload->>'claude_config_dir' IS NOT NULL \
           AND payload->>'claude_config_dir' <> '' \
         ORDER BY sequence ASC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    Ok(pinned.map(|(dir, explicit)| RecordedAccountPin { dir, explicit }))
}

#[derive(Debug)]
pub struct AgentWaitAnswer {
    pub output: String,
    pub child_reports: Vec<ChildReport>,
    pub duplicate_in_turn: bool,
}

#[derive(Debug)]
pub enum BackgroundTaskStart {
    Watched { task_id: String, timeout_secs: u64 },
    Unwatched { task_id: String, timeout_secs: u64 },
    Polled { task_id: String, timeout_secs: u64 },
    Finished { task_id: String, output: String },
}

pub const CONFINEMENT_COMMAND: &str = "./scripts/confinement-tests.sh --here";

#[derive(Debug, PartialEq, Eq)]
pub struct CertifiedRun {
    pub task_id: String,
    pub revision: String,
}

#[derive(Debug, Clone, Copy)]
pub enum Asking<'a> {
    Owner,
    Nobody,
    Waiting { card_id: &'a str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeState {
    Clean { head: String },
    Dirty,
    Unknown,
}

impl TreeState {
    pub fn head(&self) -> Option<&str> {
        match self {
            TreeState::Clean { head } => Some(head),
            TreeState::Dirty | TreeState::Unknown => None,
        }
    }
}

#[derive(Debug)]
pub enum ConfinementRun {
    Started {
        task_id: String,
        timeout_secs: u64,
        tree: TreeState,
    },
    Passed(CertifiedRun),
    Asked {
        card_id: String,
    },
    Closed {
        card_id: String,
    },
    Unpermitted,
    Refused {
        reason: String,
    },
}

pub async fn settle_unclaimed_running_thread(
    engine: &LucidosEngine,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
    terminal: SettleTerminal,
) -> Result<bool, BoxError> {
    let Some(_claim) = engine.claim_thread_for_spawn(thread_id, None).await? else {
        return Ok(false);
    };
    let terminal = if terminal == SettleTerminal::UserStop
        && !between_successor_sessions(&engine.pool, thread_id).await?
    {
        SettleTerminal::StuckProjection
    } else {
        terminal
    };
    settle_stuck_running_thread(&engine.pool, &engine.event_bus, thread_id, actor, terminal).await
}

/// Settle a thread that a failed continuation left `running`. `Ok(false)` means nothing
/// was left to settle, or a newer run was asked for since `started_by`.
///
/// INVARIANT: It holds the thread without a backend. A continuation whose own claim was
/// refused, because its backend is not registered, still settles here.
pub async fn settle_failed_continuation(
    engine: &LucidosEngine,
    thread_id: Uuid,
    actor: MessageOrigin,
    started_by: Uuid,
) -> Result<bool, BoxError> {
    let Some(_hold) = engine.hold_thread_for_worktree_reset(thread_id).await? else {
        return Ok(false);
    };
    let Some((event, meta)) = stuck_settle_event(
        &engine.pool,
        thread_id,
        Some(actor),
        SettleTerminal::StuckProjection,
    )
    .await?
    else {
        return Ok(false);
    };
    engine
        .event_bus
        .emit_unless_newer_run(thread_id, event, meta, RunStart::stored(started_by))
        .await
}

/// INVARIANT: A continuation over the owner's standing Stop starts no turn and sends no
/// live input. Only a device continuation lifts a Stop, so this holds only automatic ones.
///
/// Its `ContinuationRequested` already set the thread `running`, and a run drops automatic
/// input while stopped. So it settles here with `ResponseCanceled { UserStop }`. The
/// system actor leaves the Stop fold untouched, and the parent hears "stopped".
///
/// The spawn consumer calls it before and after claiming, and boot recovery before its
/// restart abort. Returns `Ok(true)` when the caller must drop the request. An unreadable
/// Stop state is an error, never a durable "stopped" settle.
///
/// The settle re-reads the Stop under the append lock. A device Continue that lifted it
/// meanwhile wins: nothing is written, and `Ok(false)` lets the request proceed.
pub async fn settle_continuation_over_stop(
    pool: &PgPool,
    bus: &EventBus,
    thread_id: Uuid,
) -> Result<bool, BoxError> {
    let mut connection = pool.acquire().await?;
    if !crate::core::store::thread_stop::stopped_before(&mut connection, thread_id, i64::MAX)
        .await?
    {
        return Ok(false);
    }
    drop(connection);
    let Some((event, meta)) = stuck_settle_event(
        pool,
        thread_id,
        Some(MessageOrigin::system()),
        SettleTerminal::UserStop,
    )
    .await?
    else {
        return Ok(true);
    };
    bus.emit_while_stopped(thread_id, event, meta).await
}

pub type FolderResolutionError = BoxError;

fn err_not_found(path: &str) -> FolderResolutionError {
    format!(
        "Folder does not exist: {path}. \
         Pass an absolute path, a workspace-relative path \
         (`data/apps/<id>`), or a registered repo name from \
         `manage_repositories`."
    )
    .into()
}

fn err_inside_lucidos_state(path: &Path) -> FolderResolutionError {
    format!(
        "Folder `{}` is inside the engine's `.lucidos/` state directory \
         and cannot be edited by a coding-agent thread. Pick a real source \
         folder.",
        crate::core::home_path::abbreviate(path)
    )
    .into()
}

fn err_forbidden_system_path(path: &Path) -> FolderResolutionError {
    format!(
        "Folder `{}` is a system path and cannot be edited by a coding-agent thread.",
        crate::core::home_path::abbreviate(path)
    )
    .into()
}

fn err_non_app_data_path(path: &Path, workspace_root: &Path) -> FolderResolutionError {
    format!(
        "Folder `{}` is under `{}/data/` but is not exactly \
         `data/apps/<app_id>/`. Coding-agent threads on workspace data are \
         only supported for whole app folders. For knowhow / triggers / \
         artifacts / config / scripts, use the chat path: file tools + the \
         `lucidos` CLI.",
        crate::core::home_path::abbreviate(path),
        crate::core::home_path::abbreviate(workspace_root)
    )
    .into()
}

fn err_unrecognised_path(path: &Path, workspace_root: &Path) -> FolderResolutionError {
    format!(
        "Folder `{}` is not the Lucidos source repo, not under \
         `{}/data/apps/`, and not a registered external repo. Coding-agent \
         threads on unregistered folders or non-git directories are not \
         supported in v1. Register the repo with \
         `manage_repositories action='add'` if it's a git repo, otherwise \
         use the chat path.",
        crate::core::home_path::abbreviate(path),
        crate::core::home_path::abbreviate(workspace_root)
    )
    .into()
}

fn err_repo_lookup(msg: String) -> FolderResolutionError {
    format!("Repository lookup failed: {msg}").into()
}

pub fn err_no_lucidos_source() -> FolderResolutionError {
    "This Lucidos install has no source checkout — the engine was not launched \
     from a Lucidos source tree, so there is no platform source here to edit and \
     no coding-agent thread can be started against it ON THIS INSTALL. Do NOT \
     claim you can change Lucidos itself here, and do not tell the user to Apply \
     or restart for such a change. What DOES work: `folder=\"data/apps/<id>\"` to \
     edit an installed app, or `folder=<repo name>` for a repository registered \
     via `manage_repositories`. To edit Lucidos, find a known source workspace \
     and its pairing in knowhow or the outgoing list from `lucidos workspaces targets`. \
     Use `run_coding_agent(workspace=\"<workspace>@<pairing>\", relation=\"top\", \
     coding_agent=..., model=...)` with the user's picks."
        .into()
}

const FORBIDDEN_SYSTEM_ROOTS: &[&str] = &[
    "/etc", "/System", "/usr", "/bin", "/sbin", "/var", "/private", "/dev", "/Library",
];

pub fn match_app_id(path_under_data: &Path) -> Option<String> {
    let mut comps = path_under_data.components();
    let first = comps.next()?.as_os_str().to_str()?;
    if first != "apps" {
        return None;
    }
    let id = comps.next()?.as_os_str().to_str()?;
    if id.is_empty() || id == "." || id == ".." {
        return None;
    }
    if comps.next().is_some() {
        return None;
    }
    Some(id.to_string())
}

pub fn looks_like_repo_name(s: &str) -> bool {
    !s.contains('/') && !s.contains('\\') && !s.contains('~') && !s.contains('.') && !s.is_empty()
}

pub fn resolve_folder_input<F>(
    folder_in: &str,
    workspace_root: &Path,
    lookup_repo_path: F,
) -> Result<PathBuf, FolderResolutionError>
where
    F: FnOnce(&str) -> Result<Option<PathBuf>, String>,
{
    let trimmed = folder_in.trim();
    if trimmed.is_empty() {
        return Err(err_not_found(trimmed));
    }
    let expanded = crate::core::home_path::expand(trimmed);
    let trimmed = expanded.as_str();
    let candidate: PathBuf = if trimmed.starts_with('/') {
        PathBuf::from(trimmed)
    } else if looks_like_repo_name(trimmed) {
        match lookup_repo_path(trimmed).map_err(err_repo_lookup)? {
            Some(p) => p,
            None => return Err(err_not_found(trimmed)),
        }
    } else {
        workspace_root.join(trimmed)
    };

    let canonical = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());

    if !canonical.exists() {
        let shown = crate::core::home_path::abbreviate(&candidate);
        return Err(err_not_found(&shown));
    }
    Ok(canonical)
}

pub enum FolderClassification {
    Lucidos {
        repo_root: PathBuf,
    },
    App {
        workspace_root: PathBuf,
        app_id: String,
    },
    External {
        repo_root: PathBuf,
    },
}

pub fn classify_resolved_folder<F>(
    folder_abs: &Path,
    workspace_root: &Path,
    lucidos_repo_root: Option<&Path>,
    external_repo_match: F,
) -> Result<FolderClassification, FolderResolutionError>
where
    F: FnOnce(&Path) -> Option<PathBuf>,
{
    let ws_lucidos_state = workspace_root.join(".lucidos");
    if folder_abs.starts_with(&ws_lucidos_state) {
        return Err(err_inside_lucidos_state(folder_abs));
    }
    let external_repo_root_for_path = external_repo_match(folder_abs);
    if external_repo_root_for_path.is_none()
        && !folder_abs.starts_with(workspace_root)
        && !lucidos_repo_root.is_some_and(|root| folder_abs.starts_with(root))
    {
        let folder_str = folder_abs.to_string_lossy();
        for root in FORBIDDEN_SYSTEM_ROOTS {
            if folder_str == *root || folder_str.starts_with(&format!("{root}/")) {
                return Err(err_forbidden_system_path(folder_abs));
            }
        }
    }

    let ws_data = workspace_root.join("data");
    if folder_abs.starts_with(&ws_data) {
        let under_data = folder_abs.strip_prefix(&ws_data).unwrap_or(folder_abs);
        if let Some(app_id) = match_app_id(under_data) {
            if !is_valid_app_id(&app_id) {
                return Err(err_non_app_data_path(folder_abs, workspace_root));
            }
            return Ok(FolderClassification::App {
                workspace_root: workspace_root.to_path_buf(),
                app_id,
            });
        }
        return Err(err_non_app_data_path(folder_abs, workspace_root));
    }

    if let Some(lucidos_repo_root) = lucidos_repo_root {
        if folder_abs == lucidos_repo_root || folder_abs.starts_with(lucidos_repo_root) {
            return Ok(FolderClassification::Lucidos {
                repo_root: lucidos_repo_root.to_path_buf(),
            });
        }
    }

    if let Some(ext_root) = external_repo_root_for_path {
        return Ok(FolderClassification::External {
            repo_root: ext_root,
        });
    }

    Err(err_unrecognised_path(folder_abs, workspace_root))
}

impl std::fmt::Debug for FolderClassification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lucidos { repo_root } => f
                .debug_struct("Lucidos")
                .field("repo_root", repo_root)
                .finish(),
            Self::App {
                workspace_root,
                app_id,
            } => f
                .debug_struct("App")
                .field("workspace_root", workspace_root)
                .field("app_id", app_id)
                .finish(),
            Self::External { repo_root } => f
                .debug_struct("External")
                .field("repo_root", repo_root)
                .finish(),
        }
    }
}

pub const RECONSTRUCT_MAX_CHARS: usize = 50_000;

pub const RECONSTRUCT_HEADER: &str =
    "[Reconstructed conversation summary — your prior session was lost]";
pub const RECONSTRUCT_FOOTER: &str = "[End of summary. Continue assisting the user.]";
pub const PER_EVENT_MAX: usize = 1500;

pub async fn reconstruct_summary(pool: &PgPool, thread_id: Uuid, max_chars: usize) -> String {
    let rows = match fetch_relevant_events(pool, thread_id).await {
        Ok(rows) => rows,
        Err(e) => {
            crate::log_legacy!(
                "[Reconstruct] Failed to fetch events for thread {}: {}",
                thread_id,
                e
            );
            return String::new();
        }
    };
    if rows.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = rows
        .iter()
        .filter_map(|(event_type, payload)| project_reconstruct_event(event_type, payload))
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    assemble_reconstruct_with_budget(lines, max_chars)
}

async fn fetch_relevant_events(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Vec<(String, serde_json::Value)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT event_type, payload FROM events \
         WHERE aggregate_id = $1 \
           AND event_type IN ( \
                'MessageReceived', \
                'CodingAgentTextStreamed', \
                'CodingAgentToolCalled', \
                'CodingAgentToolResult', \
                'CodingAgentUserMessageSent', \
                'ResponseGenerated', \
                'ResponseFailed' \
           ) \
         ORDER BY sequence ASC",
    )
    .bind(thread_id.to_string())
    .fetch_all(pool)
    .await
}

fn project_reconstruct_event(event_type: &str, payload: &serde_json::Value) -> Option<String> {
    let text_field = |key: &str| -> Option<String> {
        payload
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_reconstruct(s, PER_EVENT_MAX))
    };
    match event_type {
        "MessageReceived" | "CodingAgentUserMessageSent" => {
            Some(format!("User: {}", text_field("text")?))
        }
        "CodingAgentTextStreamed" => Some(format!("You (assistant): {}", text_field("text")?)),
        "ResponseGenerated" => match text_field("text") {
            Some(text) => Some(format!("You (assistant): {}", text)),
            None => Some("You (assistant): (no text response)".to_string()),
        },
        "ResponseFailed" => {
            let reason = text_field("error").unwrap_or_else(|| "no response".to_string());
            Some(format!("You (assistant): (failed: {})", reason))
        }
        "CodingAgentToolCalled" => {
            let name = payload
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("<unknown tool>");
            let desc = payload
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            Some(match desc {
                Some(d) => format!(
                    "You called tool: {} — {}",
                    name,
                    truncate_reconstruct(d, PER_EVENT_MAX)
                ),
                None => format!("You called tool: {}", name),
            })
        }
        "CodingAgentToolResult" => Some(format!("Tool result: {}", text_field("result")?)),
        _ => None,
    }
}

fn assemble_reconstruct_with_budget(lines: Vec<String>, max_chars: usize) -> String {
    let header_len = RECONSTRUCT_HEADER.len() + 2;
    let footer_len = RECONSTRUCT_FOOTER.len() + 2;
    let elision_template = "… [{} earlier turn(s) elided]\n";
    let elision_reserve = elision_template.len() + 16;
    if max_chars <= header_len + footer_len + elision_reserve {
        return format!("{}\n\n{}", RECONSTRUCT_HEADER, RECONSTRUCT_FOOTER);
    }
    let body_budget = max_chars - header_len - footer_len;
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    let mut running = 0usize;
    let mut elided = 0usize;
    for line in lines.iter().rev() {
        let cost = line.len() + 1;
        if running + cost + elision_reserve > body_budget {
            elided = lines.len() - kept.len();
            break;
        }
        kept.push(line.as_str());
        running += cost;
    }
    kept.reverse();
    let mut out = String::with_capacity(max_chars);
    out.push_str(RECONSTRUCT_HEADER);
    out.push_str("\n\n");
    if elided > 0 {
        out.push_str(&format!("… [{} earlier turn(s) elided]\n", elided));
    }
    for line in kept {
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out.push_str(RECONSTRUCT_FOOTER);
    out
}

fn truncate_reconstruct(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub async fn prepend_reconstruction(pool: &PgPool, thread_id: Uuid, message: &str) -> String {
    let reconstruction = reconstruct_summary(pool, thread_id, RECONSTRUCT_MAX_CHARS).await;
    if reconstruction.is_empty() {
        message.to_string()
    } else {
        format!("{}\n\n{}", reconstruction, message)
    }
}

pub struct SpawnDispatcher {
    pool: PgPool,
    spawn_tx: UnboundedSender<SpawnRequest>,
    spawned_for_event: Arc<Mutex<HashSet<Uuid>>>,
}

impl SpawnDispatcher {
    pub fn new(pool: PgPool, spawn_tx: UnboundedSender<SpawnRequest>) -> Self {
        Self {
            pool,
            spawn_tx,
            spawned_for_event: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn spawn(
        pool: PgPool,
        bus: Arc<EventBus>,
    ) -> (tokio::task::JoinHandle<()>, UnboundedReceiver<SpawnRequest>) {
        let requests = bus
            .take_spawn_requests()
            .expect("one spawn dispatcher per event bus");
        let (spawn_tx, spawn_rx) = tokio::sync::mpsc::unbounded_channel();
        let dispatcher = Self::new(pool, spawn_tx);
        let handle = tokio::spawn(async move {
            if let Err(e) = dispatcher
                .redispatch_orphaned_continuations_on_startup()
                .await
            {
                crate::log_legacy!(
                    "[SpawnDispatcher] redispatch_orphaned_continuations_on_startup failed: {}",
                    e
                );
            }
            dispatcher.run(requests).await;
        });
        (handle, spawn_rx)
    }

    pub async fn run(self, mut requests: UnboundedReceiver<SpawnRequest>) {
        crate::log_legacy!("[SpawnDispatcher] starting");
        while let Some(request) = requests.recv().await {
            let SpawnRequest::Continue { event_id, .. } = request;
            if self.already_spawned(event_id).await {
                continue;
            }
            self.dispatch_spawn(request).await;
        }
        crate::log_legacy!("[SpawnDispatcher] request channel closed");
    }

    pub async fn already_spawned(&self, event_id: Uuid) -> bool {
        if self.spawned_for_event.lock().await.contains(&event_id) {
            return true;
        }
        match has_cc_event_after(&self.pool, event_id).await {
            Ok(true) => {
                self.spawned_for_event.lock().await.insert(event_id);
                true
            }
            Ok(false) => false,
            Err(e) => {
                crate::log_legacy!(
                    "[SpawnDispatcher] already_spawned DB lookup failed for {}: {}",
                    event_id,
                    e
                );
                false
            }
        }
    }

    pub async fn dispatch_spawn(&self, request: SpawnRequest) {
        let SpawnRequest::Continue {
            thread_id,
            event_id,
        } = request;
        if !self.spawned_for_event.lock().await.insert(event_id) {
            return;
        }
        if let Err(e) = self.spawn_tx.send(request) {
            crate::log_legacy!(
                "[SpawnDispatcher] failed to send Continue spawn request for thread={} event={}: {}",
                thread_id, event_id, e
            );
        } else {
            crate::log_legacy!(
                "[SpawnDispatcher] dispatched Continue spawn thread={} event={}",
                thread_id,
                event_id
            );
        }
    }

    pub async fn redispatch_orphaned_continuations_on_startup(&self) -> Result<(), BoxError> {
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(&format!(
            "SELECT e.id, e.aggregate_id::uuid FROM events e \
             JOIN thread_summaries t ON t.thread_id = e.aggregate_id::uuid \
             WHERE e.event_type = 'ContinuationRequested' \
               AND e.aggregate = 'thread' \
               AND t.source IN ('coding_agent', 'claude_code') \
               AND t.status = {} \
               AND NOT EXISTS ( \
                   SELECT 1 FROM events e2 \
                   WHERE e2.aggregate_id = e.aggregate_id \
                     AND e2.sequence > e.sequence \
                     AND e2.event_type IN ({}) \
               ) \
             ORDER BY e.sequence ASC",
            ThreadStatus::Running.sql_literal(),
            continuation_superseded_events_sql()
        ))
        .fetch_all(&self.pool)
        .await?;

        if rows.is_empty() {
            return Ok(());
        }
        crate::log_legacy!(
            "[SpawnDispatcher] re-dispatching {} orphaned ContinuationRequested event(s)",
            rows.len()
        );
        for (event_id, thread_id) in rows {
            self.dispatch_spawn(SpawnRequest::Continue {
                thread_id,
                event_id,
            })
            .await;
        }
        Ok(())
    }
}

async fn has_cc_event_after(pool: &PgPool, trigger_event_id: Uuid) -> Result<bool, sqlx::Error> {
    let row: Option<(bool,)> = sqlx::query_as(&format!(
        "SELECT EXISTS ( \
             SELECT 1 FROM events e2 \
             JOIN events trig ON trig.id = $1 \
             WHERE e2.aggregate_id = trig.aggregate_id \
               AND e2.sequence > trig.sequence \
               AND e2.event_type IN ({CC_LIFECYCLE_EVENTS_SQL}) \
               AND COALESCE(e2.payload->>'request_event_id', $1::text) = $1::text \
         )"
    ))
    .bind(trigger_event_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(b,)| b).unwrap_or(false))
}

pub static STRANDED_FOLLOW_UPS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        r#"
WITH last_session AS (
    SELECT COALESCE((
        SELECT s.sequence FROM events s
         WHERE s.thread_id = $1 AND s.event_type = 'SessionStarted'
           AND NOT EXISTS (
               SELECT 1 FROM events k
                WHERE k.id = {request_id}
                  AND k.thread_id = $1 AND k.event_type = 'PromptInjected'
                  AND k.payload->'origin'->'reason'->>'kind' = $3
           )
         ORDER BY s.sequence DESC LIMIT 1
    ), 0) AS sequence
), candidates AS (
    SELECT p.payload->>'input_event_id' AS reference, 'forwarded' AS source
      FROM events p
     WHERE p.thread_id = $1 AND p.event_type = 'CodingAgentPromptSent'
       AND (p.payload->>'input_event_id') IS NOT NULL
       AND p.sequence > (SELECT sequence FROM last_session)
     UNION ALL
    SELECT d.payload->>'input_event_id', 'discarded'
      FROM events d
     WHERE d.thread_id = $1 AND d.event_type = 'CodingAgentInputDiscarded'
       AND (d.payload->>'input_event_id') IS NOT NULL
     UNION ALL
    SELECT o.payload->>'input_event_id', 'offered'
      FROM events o
     WHERE o.thread_id = $1 AND o.event_type = 'ChildReportTakeOffered'
       AND (o.payload->>'input_event_id') IS NOT NULL
), by_input AS (
    SELECT {input_id} AS input_id,
           bool_or(source = 'forwarded') AS is_forwarded,
           bool_or(source = 'discarded') AS is_discarded,
           bool_or(source = 'offered') AS is_offered
      FROM candidates GROUP BY input_id
)
SELECT {OWED_ROW_COLUMNS}
  FROM by_input c JOIN events m ON m.id = c.input_id
 WHERE m.thread_id = $1
   AND m.id <> ALL($2)
   AND {UNSETTLED_INPUT_SQL}
   AND (
       (c.is_forwarded AND m.event_type = 'MessageReceived'
        AND COALESCE(m.payload->>'mode', 'human') = 'human')
       OR (
           (c.is_discarded OR (c.is_offered AND m.event_type = 'ChildThreadCompleted'))
           AND (m.event_type IN ('MessageReceived', 'ChildThreadCompleted', 'ChildReportFiled',
                                 'CodingAgentPromptSent')
                OR (m.event_type = 'PromptInjected'
                    AND COALESCE(m.payload->'origin'->'reason'->>'kind', '') <> $3))
           AND {NOT_TAKEN_SQL}
       )
   )
 ORDER BY m.sequence ASC"#,
        request_id = canonical_event_id_sql("s.payload->>'request_event_id'"),
        input_id = canonical_event_id_sql("reference"),
    )
});

#[derive(Debug, Clone)]
pub struct StrandedFollowUp {
    pub event_id: Uuid,
    pub input: RedeliveredInput,
    pub text: String,
    pub images: Option<Vec<ChatImage>>,
    pub sent_at: DateTime<Utc>,
}

pub async fn stranded_follow_ups(
    pool: &PgPool,
    workspace: &Path,
    thread_id: Uuid,
    first_prompt: &[Uuid],
) -> Result<Vec<StrandedFollowUp>, sqlx::Error> {
    let rows: Vec<EventRow> = retry_transient_read("The stranded follow-ups check", || {
        sqlx::query_as(STRANDED_FOLLOW_UPS_SQL.as_str())
            .bind(thread_id)
            .bind(first_prompt)
            .bind(CACHE_KEEP_ALIVE_REASON_KIND)
            .fetch_all(pool)
    })
    .await?;
    Ok(rebuilt_inputs(pool, rows)
        .await
        .into_iter()
        .map(|RebuiltInput { row, input, text }| StrandedFollowUp {
            event_id: row.id,
            input,
            text,
            images: images_for_row(workspace, &row.payload),
            sent_at: row.created,
        })
        .collect())
}

pub const START_REFUSED_ERROR: &str =
    "This workspace's owner did not allow this remote start, so the thread does not run.";

const START_CARD_HEADER: &str = "Remote start";

#[derive(Debug, PartialEq)]
pub enum StartState {
    NotAsked,
    Unasked(RemoteStartAsk),
    Open,
    Allowed,
    Closed,
}

async fn start_card(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<(PermissionRequest, Option<AnswerKind>)>, BoxError> {
    let row: Option<(serde_json::Value, Option<serde_json::Value>)> = sqlx::query_as(&format!(
        "SELECT q.payload->'permission_request', a.payload->'answer' FROM events q \
         LEFT JOIN events a ON a.aggregate_id = q.aggregate_id \
              AND a.event_type = 'UserQuestionAnswered' \
              AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id' \
         WHERE q.aggregate_id = $1 AND q.event_type IN ({}) \
           AND q.payload->'permission_request'->>'action' = 'start-remote-thread' \
         ORDER BY q.sequence ASC LIMIT 1",
        crate::engine::question_park_sql::CARD_EVENT_TYPES_SQL,
    ))
    .bind(thread_id.to_string())
    .fetch_optional(pool)
    .await?;
    let Some((request, answer)) = row else {
        return Ok(None);
    };
    Ok(Some((
        serde_json::from_value(request)?,
        answer.map(serde_json::from_value).transpose()?,
    )))
}

fn chosen_start_choice(
    request: &PermissionRequest,
    answer: &AnswerKind,
) -> Option<PermissionChoice> {
    match answer {
        AnswerKind::Selected { option_id } => request.choices.get(option_id).cloned(),
        _ => None,
    }
}

pub async fn remote_start_state(pool: &PgPool, thread_id: Uuid) -> Result<StartState, BoxError> {
    let Some(pairing) = thread_start(pool, thread_id)
        .await?
        .and_then(|start| start.pairing())
    else {
        return Ok(StartState::NotAsked);
    };
    Ok(match start_card(pool, thread_id).await? {
        None => StartState::Unasked(pairing),
        Some((_, None)) => StartState::Open,
        Some((request, Some(answer))) => match chosen_start_choice(&request, &answer) {
            Some(PermissionChoice::Grant { .. }) => StartState::Allowed,
            _ => StartState::Closed,
        },
    })
}

pub fn remote_start_card(thread_id: Uuid, pairing: &RemoteStartAsk) -> RequestCard {
    let label = &pairing.pairing_label;
    let setting = "under Thread starts in Settings → Access → Paired gateways";
    RequestCard {
        question: PermissionCardText::new(&format!(
            "Let an agent on \u{201c}{}\u{201d} start this thread here?",
            crate::engine::permission::one_line(label)
        ))
        .paragraph("The thread runs once you allow it.")
        .finish(None),
        header: START_CARD_HEADER,
        action: Action::StartRemoteThread,
        breadth: Some(label.clone()),
        options: vec![
            RequestOption {
                label: ALLOW_ONCE_LABEL.into(),
                description: format!(
                    "Run this thread now. Later starts from \"{label}\" still ask."
                ),
                choice: PermissionChoice::grant(Lifetime::Once, Holder::Thread { thread_id }),
            },
            RequestOption {
                label: ALWAYS_ALLOW_LABEL.into(),
                description: format!(
                    "Run this thread now, and let agents on \"{label}\" start threads here \
                     without asking. You can change this {setting}."
                ),
                choice: PermissionChoice::grant(Lifetime::Standing, Holder::Workspace),
            },
            RequestOption {
                label: ALWAYS_DENY_LABEL.into(),
                description: format!(
                    "End this thread unstarted, and refuse later starts from \"{label}\". You \
                     can change this {setting}."
                ),
                choice: PermissionChoice::RefuseStanding,
            },
            RequestOption {
                label: DONT_ALLOW_LABEL.into(),
                description: format!(
                    "End this thread unstarted. Later starts from \"{label}\" still ask."
                ),
                choice: PermissionChoice::Refuse,
            },
        ],
        batch: None,
    }
}

pub async fn gate_remote_start(
    bus: &EventBus,
    thread_id: Uuid,
    channel: EventChannel,
) -> Result<(), BoxError> {
    match remote_start_state(bus.pool(), thread_id).await? {
        StartState::NotAsked | StartState::Allowed => Ok(()),
        StartState::Unasked(pairing) => {
            raise_turn_holding_request(
                bus,
                thread_id,
                remote_start_card(thread_id, &pairing),
                channel,
            )
            .await?;
            crate::log_legacy!(
                "[SpawnGate] Thread {thread_id} waits for the owner to allow its remote start"
            );
            Err(Box::new(StartAwaitsOwner))
        }
        StartState::Open => Err(Box::new(StartAwaitsOwner)),
        StartState::Closed => Err(START_REFUSED_ERROR.into()),
    }
}

pub async fn spend_is_held(pool: &PgPool, thread_id: Uuid, origin: Option<&MessageOrigin>) -> bool {
    let asks = |origin: &MessageOrigin| {
        matches!(
            origin,
            MessageOrigin::Workspace {
                remote_start: Some(_),
                ..
            }
        )
    };
    match remote_start_state(pool, thread_id).await {
        Ok(StartState::Allowed) => false,
        Ok(StartState::NotAsked) => {
            origin.is_some_and(asks) && !matches!(thread_start(pool, thread_id).await, Ok(Some(_)))
        }
        Ok(_) => true,
        Err(e) => {
            crate::log_legacy!(
                "[SpawnGate] Could not read the start of thread {thread_id}, so it spends nothing: {e}"
            );
            true
        }
    }
}

const MAX_ANCESTRY_HOPS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub enum SpawnRoot {
    Owner,
    Trigger {
        trigger_id: String,
        trigger_name: Option<String>,
    },
    Unattested(MessageOrigin),
    Refused(RefusedOrigin),
    RefusedByCaller {
        workspace: String,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedOrigin {
    Webhook,
    EventHook,
    System,
    Agent,
    Untraceable,
}

pub type FiredTrigger = (String, Option<String>);

#[derive(Debug, Clone, PartialEq)]
pub struct Provenance {
    pub root: SpawnRoot,
    pub fired_triggers: Vec<FiredTrigger>,
    thread_ids: HashSet<Uuid>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SpawnRefusal {
    UngrantedTrigger {
        trigger_id: String,
        trigger_name: String,
    },
    DeletedTrigger {
        trigger_id: String,
        trigger_name: Option<String>,
    },
    Origin(RefusedOrigin),
    Unattested(MessageOrigin),
    CallerWorkspace {
        workspace: String,
        reason: String,
    },
}

impl std::fmt::Display for SpawnRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UngrantedTrigger { trigger_name, .. } => write!(
                f,
                "The trigger \"{trigger_name}\" started or fed this coding agent, but it has \
                 no coding-agent grant, so the run was refused. To allow it, open the trigger \
                 and tick \"Allow coding agents\"."
            ),
            Self::DeletedTrigger { trigger_name, .. } => {
                f.write_str("This coding agent run was refused because it received input from ")?;
                match trigger_name {
                    Some(name) => write!(f, "the deleted trigger \"{name}\".")?,
                    None => f.write_str("a trigger that was since deleted.")?,
                }
                f.write_str(" The workspace owner can start the work again in a new thread.")
            }
            Self::Origin(origin) => {
                let cause = match origin {
                    RefusedOrigin::Webhook => "a webhook",
                    RefusedOrigin::EventHook => "an event hook",
                    RefusedOrigin::System => "the host system",
                    RefusedOrigin::Agent => "an agent with no thread to trace it to",
                    RefusedOrigin::Untraceable => "a cause the engine could not trace",
                };
                write!(
                    f,
                    "This coding agent was started by {cause}, which can never start a \
                     coding agent, so the run was refused."
                )
            }
            Self::Unattested(_) => f.write_str(NOT_ATTESTED_AS_OWNER),
            Self::CallerWorkspace { workspace, reason } => write!(
                f,
                "The workspace \"{workspace}\" started this coding agent, and its own gate \
                 refused the thread that asked, so the run was refused here too. It said: \
                 {reason}"
            ),
        }
    }
}

async fn fetch_thread_origin_and_linkage(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Option<(MessageOrigin, Option<Uuid>)>, BoxError> {
    let row: Option<(serde_json::Value, Option<Uuid>)> = sqlx::query_as(
        "SELECT payload->'origin', (payload->>'parent_thread_id')::uuid FROM events \
         WHERE thread_id = $1 \
           AND event_type IN ('TriggerStarted', 'MessageReceived') \
           AND payload ? 'origin' \
           AND payload->'origin' != 'null'::jsonb \
         ORDER BY sequence ASC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    let Some((v, parent_thread_id)) = row else {
        return Ok(None);
    };
    Ok(Some((serde_json::from_value(v)?, parent_thread_id)))
}

async fn fetch_fired_triggers(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<Vec<FiredTrigger>, sqlx::Error> {
    sqlx::query_as(
        "SELECT DISTINCT ON (o->'reason'->>'trigger_id') \
                o->'reason'->>'trigger_id', o->'reason'->>'trigger_name' FROM ( \
           SELECT COALESCE(payload->'origin', payload->'actor') AS o FROM events \
           WHERE thread_id = $1 AND event_type IN \
             ('TriggerStarted', 'MessageReceived', 'PromptInjected', 'UserQuestionAnswered') \
         ) e \
         WHERE o->>'kind' = 'engine' AND o->'reason'->>'kind' = 'scheduler' \
           AND o->'reason'->>'trigger_id' IS NOT NULL",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
}

enum ProvenanceStep {
    Root(SpawnRoot),
    Hop(Uuid),
}

fn provenance_step(origin: MessageOrigin, linkage: Option<Uuid>) -> ProvenanceStep {
    match origin {
        MessageOrigin::SavedDraft {
            submitted_by_thread_id,
            ..
        } => ProvenanceStep::Hop(submitted_by_thread_id),
        MessageOrigin::Device { .. } => ProvenanceStep::Root(SpawnRoot::Owner),
        MessageOrigin::Api {
            mode,
            source_thread_id,
            emitting_trigger_id,
            ..
        } => match (mode, source_thread_id, emitting_trigger_id) {
            (ActorMode::Human, _, _) => ProvenanceStep::Root(SpawnRoot::Owner),
            (_, Some(source), _) => ProvenanceStep::Hop(source),
            (_, None, Some(trigger_id)) => ProvenanceStep::Root(SpawnRoot::Trigger {
                trigger_id,
                trigger_name: None,
            }),
            (ActorMode::Engine, None, None) => ProvenanceStep::Root(SpawnRoot::Owner),
            (ActorMode::Agent, None, None) => {
                ProvenanceStep::Root(SpawnRoot::Refused(RefusedOrigin::Agent))
            }
        },
        MessageOrigin::Workspace {
            verdict: Some(ref verdict),
            ref workspace,
            ..
        } => ProvenanceStep::Root(match verdict {
            SpawnVerdict::Allowed => SpawnRoot::Owner,
            SpawnVerdict::Refused { reason } => SpawnRoot::RefusedByCaller {
                workspace: workspace.clone(),
                reason: reason.clone(),
            },
            SpawnVerdict::Unattested => SpawnRoot::Unattested(origin.clone()),
        }),
        MessageOrigin::Workspace {
            verdict: None,
            thread_id,
            ..
        } => match thread_id {
            Some(caller) => ProvenanceStep::Hop(caller),
            None => ProvenanceStep::Root(SpawnRoot::Owner),
        },
        MessageOrigin::ThreadLink {
            thread_id,
            direction,
            ..
        } => match direction {
            ThreadDirection::Parent => ProvenanceStep::Hop(linkage.unwrap_or(thread_id)),
            ThreadDirection::Child => {
                ProvenanceStep::Root(SpawnRoot::Refused(RefusedOrigin::Agent))
            }
        },
        MessageOrigin::Engine { reason } => ProvenanceStep::Root(root_of_engine_reason(reason)),
        MessageOrigin::Agent { .. } | MessageOrigin::OwningAgent { .. } => {
            ProvenanceStep::Root(SpawnRoot::Refused(RefusedOrigin::Agent))
        }
        MessageOrigin::Webhook { .. } => {
            ProvenanceStep::Root(SpawnRoot::Refused(RefusedOrigin::Webhook))
        }
        MessageOrigin::EventHook { .. } => {
            ProvenanceStep::Root(SpawnRoot::Refused(RefusedOrigin::EventHook))
        }
        caller @ MessageOrigin::UnattestedCaller { .. } => {
            ProvenanceStep::Root(SpawnRoot::Unattested(caller))
        }
        MessageOrigin::System => ProvenanceStep::Root(SpawnRoot::Refused(RefusedOrigin::System)),
    }
}

fn root_of_engine_reason(reason: EngineReason) -> SpawnRoot {
    match reason {
        EngineReason::Scheduler {
            trigger_id,
            trigger_name,
            ..
        } => SpawnRoot::Trigger {
            trigger_id,
            trigger_name,
        },
        EngineReason::MergeConflict
        | EngineReason::MainCheckRed
        | EngineReason::MainCheckFlaky
        | EngineReason::PluginAutoUpdate { .. }
        | EngineReason::HardenRetrigger
        | EngineReason::MissingHardening
        | EngineReason::MissingPlan
        | EngineReason::ApprovedPlanUnstarted
        | EngineReason::ModelSubstituted
        | EngineReason::ContextCeiling
        | EngineReason::SuccessorSession
        | EngineReason::PluginSetup { .. }
        | EngineReason::PluginUpstreamProposal { .. }
        | EngineReason::StaleSession
        | EngineReason::ArchivedBranchWork
        | EngineReason::UnmergedIntegratedWork
        | EngineReason::SuccessorResidue
        | EngineReason::ContinuationStarted
        | EngineReason::OrphanRecovery
        | EngineReason::EventWait { .. }
        | EngineReason::CacheKeepAlive => SpawnRoot::Owner,
    }
}

fn note_fired(fired: &mut Vec<FiredTrigger>, trigger: FiredTrigger) {
    if !fired.iter().any(|(id, _)| *id == trigger.0) {
        fired.push(trigger);
    }
}

async fn walk_provenance(
    pool: &PgPool,
    thread_id: Uuid,
    depth: usize,
    fired: &mut Vec<FiredTrigger>,
    pending: &mut BinaryHeap<Reverse<(usize, Uuid)>>,
    thread_ids: &mut HashSet<Uuid>,
) -> SpawnRoot {
    let mut current = thread_id;
    let mut require_origin = depth > 0;
    let mut seen: HashSet<Uuid> = HashSet::new();
    for hop in depth..MAX_ANCESTRY_HOPS {
        if !seen.insert(current) {
            break;
        }
        thread_ids.insert(current);
        let read = match fetch_fired_triggers(pool, current).await {
            Ok(triggers) => {
                for trigger in triggers {
                    if !fired.iter().any(|(id, _)| *id == trigger.0) {
                        fired.push(trigger);
                    }
                }
                let submitters: Result<Vec<Uuid>, sqlx::Error> = sqlx::query_scalar(
                    "SELECT DISTINCT (payload->'origin'->>'submitted_by_thread_id')::uuid FROM events \
                     WHERE thread_id=$1 AND event_type IN ('MessageReceived','PromptInjected') \
                     AND payload->'origin'->>'kind'='saved_draft'",
                )
                .bind(current)
                .fetch_all(pool)
                .await;
                match submitters {
                    Ok(submitters) => {
                        pending.extend(submitters.into_iter().map(|id| Reverse((hop + 1, id))));
                        fetch_thread_origin_and_linkage(pool, current).await
                    }
                    Err(error) => Err(error.into()),
                }
            }
            Err(e) => Err(e.into()),
        };
        let (origin, linkage) = match read {
            Ok(Some(found)) => found,
            Ok(None) if require_origin => return SpawnRoot::Refused(RefusedOrigin::Untraceable),
            Ok(None) => return SpawnRoot::Owner,
            Err(e) => {
                crate::log_legacy!("[SpawnGate] Could not read the provenance of {current}: {e}");
                return SpawnRoot::Refused(RefusedOrigin::Untraceable);
            }
        };
        require_origin |= matches!(origin, MessageOrigin::SavedDraft { .. });
        match provenance_step(origin, linkage) {
            ProvenanceStep::Root(root) => return root,
            ProvenanceStep::Hop(next) => current = next,
        }
    }
    SpawnRoot::Refused(RefusedOrigin::Untraceable)
}

pub async fn spawn_provenance(pool: &PgPool, thread_id: Uuid) -> Provenance {
    let mut fired_triggers: Vec<FiredTrigger> = Vec::new();
    let mut pending = BinaryHeap::from([Reverse((0, thread_id))]);
    let mut seen = HashSet::new();
    let mut root = SpawnRoot::Refused(RefusedOrigin::Untraceable);
    let mut unattested_submitter = None;
    let mut thread_ids = HashSet::new();
    while let Some(Reverse((depth, source))) = pending.pop() {
        if !seen.insert(source) {
            continue;
        }
        let source_root = walk_provenance(
            pool,
            source,
            depth,
            &mut fired_triggers,
            &mut pending,
            &mut thread_ids,
        )
        .await;
        if matches!(
            source_root,
            SpawnRoot::Refused(_) | SpawnRoot::RefusedByCaller { .. }
        ) {
            return Provenance {
                root: source_root,
                fired_triggers,
                thread_ids,
            };
        }
        if source == thread_id {
            root = source_root;
            continue;
        }
        match source_root {
            SpawnRoot::Trigger {
                trigger_id,
                trigger_name,
            } => note_fired(&mut fired_triggers, (trigger_id, trigger_name)),
            SpawnRoot::Unattested(caller) => {
                unattested_submitter.get_or_insert(caller);
            }
            _ => {}
        }
    }
    if let Some(caller) = unattested_submitter {
        match std::mem::replace(&mut root, SpawnRoot::Unattested(caller)) {
            SpawnRoot::Trigger {
                trigger_id,
                trigger_name,
            } => note_fired(&mut fired_triggers, (trigger_id, trigger_name)),
            SpawnRoot::Unattested(own) => root = SpawnRoot::Unattested(own),
            _ => {}
        }
    }
    Provenance {
        root,
        fired_triggers,
        thread_ids,
    }
}

fn spawn_refusal(
    provenance: &Provenance,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
    granted_triggers: &HashSet<(String, String)>,
) -> Option<SpawnRefusal> {
    let (root_trigger, unattested) = match provenance.root.clone() {
        SpawnRoot::Owner => (None, None),
        SpawnRoot::Unattested(caller) => (None, Some(caller)),
        SpawnRoot::Refused(origin) => return Some(SpawnRefusal::Origin(origin)),
        SpawnRoot::RefusedByCaller { workspace, reason } => {
            return Some(SpawnRefusal::CallerWorkspace { workspace, reason })
        }
        SpawnRoot::Trigger {
            trigger_id,
            trigger_name,
        } => (Some((trigger_id, trigger_name)), None),
    };
    let configs = trigger_configs.read().unwrap();
    let mut missing_grant = None;
    for (trigger_id, recorded_name) in root_trigger.iter().chain(&provenance.fired_triggers) {
        let Some(config) = configs.get(trigger_id) else {
            return Some(SpawnRefusal::DeletedTrigger {
                trigger_id: trigger_id.clone(),
                trigger_name: recorded_name
                    .as_ref()
                    .filter(|name| !name.trim().is_empty() && name.trim() != trigger_id)
                    .cloned(),
            });
        };
        if !config.coding_agent_grant
            && !granted_triggers.contains(&(trigger_id.clone(), config.definition_digest()))
        {
            missing_grant.get_or_insert_with(|| SpawnRefusal::UngrantedTrigger {
                trigger_id: trigger_id.clone(),
                trigger_name: config.name.clone(),
            });
        }
    }
    unattested.map(SpawnRefusal::Unattested).or(missing_grant)
}

async fn live_trigger_start_grants(
    pool: &PgPool,
    thread_ids: &HashSet<Uuid>,
) -> Result<HashSet<(String, String)>, BoxError> {
    use crate::engine::permission::{action_wire, LIVE_SQL};
    let holders: Vec<String> = thread_ids.iter().map(Uuid::to_string).collect();
    let grants = sqlx::query_as(&format!(
        "SELECT DISTINCT p.breadth, choice.value->>'definition_digest'
         FROM permissions p
         JOIN events q ON q.thread_id = p.granted_in_thread_id
              AND q.event_type = 'UserQuestionAsked'
              AND q.payload->>'tool_use_id' = p.request_tool_use_id
         CROSS JOIN LATERAL jsonb_each(q.payload->'permission_request'->'choices') choice
         WHERE {live} AND action = $1 AND lifetime = $2 AND holder_kind = 'thread'
           AND holder_id = ANY($3) AND holder_id = granted_in_thread_id::text
           AND breadth IS NOT NULL AND pattern IS NULL
           AND q.payload->'permission_request'->>'action' = $1
           AND choice.value->>'definition_digest' IS NOT NULL",
        live = *LIVE_SQL,
    ))
    .bind(action_wire(Action::StartTriggerCodingAgent)?)
    .bind(Lifetime::ThisThread.wire())
    .bind(holders)
    .fetch_all(pool)
    .await?;
    Ok(grants.into_iter().collect())
}

pub async fn describe_spawn_refusal(
    pool: &PgPool,
    provenance: Provenance,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
) -> Option<SpawnRefusal> {
    let mut refusal = spawn_refusal(&provenance, trigger_configs, &HashSet::new())?;
    if matches!(refusal, SpawnRefusal::UngrantedTrigger { .. }) && !provenance.thread_ids.is_empty()
    {
        match live_trigger_start_grants(pool, &provenance.thread_ids).await {
            Ok(granted) => refusal = spawn_refusal(&provenance, trigger_configs, &granted)?,
            Err(error) => {
                crate::log_legacy!("[SpawnGate] Could not read trigger start grants: {error}");
                return Some(SpawnRefusal::Origin(RefusedOrigin::Untraceable));
            }
        }
    }
    if let SpawnRefusal::DeletedTrigger {
        trigger_id,
        trigger_name,
    } = &mut refusal
    {
        if trigger_name.is_none() {
            *trigger_name = recorded_trigger_name(pool, trigger_id).await;
        }
    }
    Some(refusal)
}

async fn recorded_trigger_name(pool: &PgPool, trigger_id: &str) -> Option<String> {
    // Prefer matching trigger events; older runs may only retain a name in
    // the originating thread's summary.
    let name = sqlx::query_scalar(
        "SELECT COALESCE((
            SELECT name FROM (
                SELECT sequence, COALESCE(NULLIF(payload->>'trigger_name', ''),
                    NULLIF(payload#>>'{data,trigger_name}', ''),
                    NULLIF(payload->>'task_name', ''), payload->>'name') AS name
                FROM events
                WHERE aggregate = 'trigger' AND aggregate_id = $1
                  AND event_type IN ('TriggerStarted', 'TriggerExecuted', 'TriggerCompleted',
                      'TriggerCreated', 'TriggerUpdated', 'ScheduledTriggerStarted',
                      'ScheduledTriggerExecuted', 'ScheduledTriggerCreated',
                      'ScheduledTriggerUpdated')
            ) history
            WHERE btrim(name) NOT IN ('', $1)
            ORDER BY sequence DESC LIMIT 1
        ), (
            SELECT trigger_name FROM thread_summaries
            WHERE trigger_id = $1 AND btrim(trigger_name) NOT IN ('', $1)
            ORDER BY last_activity DESC LIMIT 1
        ))",
    )
    .bind(trigger_id)
    .fetch_one(pool)
    .await;
    match name {
        Ok(name) => name,
        Err(e) => {
            crate::log_legacy!("[SpawnGate] Could not recover trigger name for {trigger_id}: {e}");
            None
        }
    }
}

async fn verdict_of(
    pool: &PgPool,
    provenance: Provenance,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
) -> SpawnVerdict {
    match describe_spawn_refusal(pool, provenance, trigger_configs).await {
        None => SpawnVerdict::Allowed,
        Some(SpawnRefusal::Unattested(_)) => SpawnVerdict::Unattested,
        Some(refusal) => SpawnVerdict::Refused {
            reason: refusal.to_string(),
        },
    }
}

pub async fn spawn_verdict(
    pool: &PgPool,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
    origin: MessageOrigin,
) -> SpawnVerdict {
    let provenance = match provenance_step(origin, None) {
        ProvenanceStep::Root(root) => Provenance {
            root,
            fired_triggers: Vec::new(),
            thread_ids: HashSet::new(),
        },
        ProvenanceStep::Hop(thread_id) => spawn_provenance(pool, thread_id).await,
    };
    verdict_of(pool, provenance, trigger_configs).await
}

pub async fn thread_spawn_verdict(
    pool: &PgPool,
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
    thread_id: Uuid,
) -> SpawnVerdict {
    verdict_of(
        pool,
        spawn_provenance(pool, thread_id).await,
        trigger_configs,
    )
    .await
}

#[async_trait]
pub trait AgentSessionPort: Send + Sync {
    async fn apply_now(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<i64>, BoxError>;

    #[allow(clippy::too_many_arguments)]
    fn spawn_in_place_conflict_recovery(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        claim: ApplyClaim,
        session: LiveSessionInfo,
        branch_name: String,
        repo_root: PathBuf,
        requires_restart: bool,
        client_update: bool,
        actor: Option<MessageOrigin>,
    );

    #[allow(clippy::too_many_arguments)]
    async fn apply_now_success(
        &self,
        engine: &Arc<LucidosEngine>,
        claim: &ApplyClaim,
        thread_id: Uuid,
        requires_restart: bool,
        client_update: bool,
        pre_sha: &str,
        post_sha: &str,
        worktree_path: &Path,
        repo_root: &Path,
        branch_name: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(Vec<String>, BuildRequest), BoxError>;

    async fn reset_worktree_and_idle(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        worktree_path: &Path,
        session_branch: &str,
    );

    #[allow(clippy::too_many_arguments)]
    async fn start_background_task_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        command: &str,
        description: Option<&str>,
        timeout_secs: Option<u64>,
        delivery: CompletionDelivery,
    ) -> Result<BackgroundTaskStart, String>;

    async fn background_task_output_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        task_id: &str,
    ) -> Result<String, String>;

    async fn background_task_wait_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        task_id: &str,
        max_secs: Option<u64>,
        actor: Option<MessageOrigin>,
    ) -> Result<AgentWaitAnswer, String>;

    async fn stop_background_task_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        task_id: &str,
    ) -> Result<String, String>;

    async fn abandon_background_tasks(&self, engine: &LucidosEngine, thread_id: Uuid, why: &str);

    fn start_background_task_reaper(&self, engine: &Arc<LucidosEngine>);

    async fn run_confinement_tests_for_agent(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        asking: Asking<'_>,
    ) -> Result<ConfinementRun, String>;

    #[allow(clippy::too_many_arguments)]
    async fn run_direct_agent(
        &self,
        engine: &LucidosEngine,
        claim: &mut SpawnClaim,
        request_id: Uuid,
        user_message: &str,
        user_images: Option<&[ChatImage]>,
        origin_id: Uuid,
        carried_event_ids: &[Uuid],
        spawning_event_id: Option<Uuid>,
        cancel_token: &CancellationToken,
        conflict: Option<&ApplyClaim>,
        recovery_worktree: Option<(PathBuf, String)>,
        repo_id: Option<String>,
        system_prompt_override: Option<String>,
        resume_session_id: Option<String>,
        cc_model: Option<String>,
        cc_reasoning_effort: Option<String>,
        resume_worktree_path: Option<PathBuf>,
    ) -> Result<ProcessResult, BoxError>;

    async fn emit_automated_prompt(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        prompt: &str,
        reason: EngineReason,
    ) -> Result<Uuid, BoxError>;

    #[allow(clippy::too_many_arguments)]
    fn spawn_engine_coding_turn_or_else(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        prompt: String,
        title: Option<String>,
        reason: EngineReason,
        on_failure: Box<dyn FnOnce(&str) + Send + 'static>,
    );

    #[allow(clippy::too_many_arguments)]
    fn spawn_engine_coding_turn_as(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        prompt: String,
        title: Option<String>,
        origin: MessageOrigin,
        implementer: Implementer,
        on_failure: Box<dyn FnOnce(&str) + Send + 'static>,
    );

    async fn ask_side_question(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        side_question_id: Uuid,
        question: &str,
        image_hashes: &[String],
        actor: MessageOrigin,
    ) -> Result<String, SideQuestionFailure>;

    async fn dismiss_side_question(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        side_question_id: Uuid,
        actor: MessageOrigin,
    ) -> Result<(), SideQuestionFailure>;

    async fn recover_unsettled_side_questions(&self, engine: &LucidosEngine);

    async fn session_copy(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Result<SessionCopy, SideQuestionFailure>;

    fn spawn_remote_start_answer(
        &self,
        engine: &Arc<LucidosEngine>,
        thread_id: Uuid,
        choice: Option<PermissionChoice>,
        actor: Option<MessageOrigin>,
    );

    async fn begin_allowed_starts_on_startup(&self, engine: &Arc<LucidosEngine>);

    async fn settle_trigger_start_answer(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        card_id: &str,
    );

    async fn settle_metered_billing_answer(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        card_id: &str,
    );

    #[allow(clippy::too_many_arguments)]
    async fn gate_metered_billing_admission(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        origin_id: Uuid,
        coding_agent: crate::runtime::CodingAgent,
        model: Option<&str>,
        explicit_effort: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    async fn retire_open_metered_billing_card(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        new_model: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>;

    async fn withdraw_coding_agent_input(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        input_event_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> InputWithdrawal;

    fn spawn_external_watchdog(&self, engine: &LucidosEngine) -> tokio::task::JoinHandle<()>;

    async fn worktree_serves_branch(
        &self,
        repo_root: &Path,
        worktree_path: &Path,
        tracked_branch: &str,
        anchor: &IdleAnchor,
    ) -> bool;

    async fn external_edits_for_recovery_head_sha(&self, worktree_path: &Path) -> Option<String>;
}

impl LucidosEngine {
    pub fn register_agent_session_port(&self, port: Arc<dyn AgentSessionPort>) {
        let _ = self.agent_session_port.set(port);
    }

    pub fn agent_session_port(&self) -> Option<&Arc<dyn AgentSessionPort>> {
        self.agent_session_port.get()
    }
}
