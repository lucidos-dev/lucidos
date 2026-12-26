//! Shared HTTP plumbing and DTOs owned by `lucidos-engine` (tier 4).
//!
//! Wave D crates share state, actor resolution, errors, and guards from here
//! without upward or sideways crate edges.

pub mod actor;
pub mod batch_query;
pub mod bootstrap_slice;
pub mod browser_origin;
pub mod changes;
pub mod error;
pub mod gateway_stamp;
pub mod internal_faults;
pub mod local_auth;
pub mod mutating_gate;
pub mod owner_door;
pub mod request_caller;
pub mod secret_reveal;
pub mod socket_ticket;
pub mod thread_reach;
pub mod workspace_operations;

use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use uuid::Uuid;

use crate::core::oauth::OAuthFlowResult;
use crate::core::{AppManager, EventStore};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::permission::{live_permission, spend, Action, PermissionRow, PermissionUser};
use crate::engine::thread_events::{
    resolve_thread_id_arg, EventMeta, MessageOrigin, RemoteStartAsk, ThreadEvent,
};
use crate::engine::SharedEngine;
use crate::memory::{EmbedderSlot, MemoryIndexHandle};
use crate::scheduler::SchedulerHandle;

pub use changes::{available_thread_actions_for, change_action_refusal, ChangeActionRefusal};
pub use error::ApiError;

pub const PERMISSION_REQUIRED: &str = "permission_required";
pub const COMPOSE_VERB: Action = Action::Control;

pub type PendingOAuthFlows =
    Arc<std::sync::Mutex<HashMap<String, tokio::sync::oneshot::Receiver<OAuthFlowResult>>>>;

fn empty_thread_router() -> axum::Router<AppState> {
    axum::Router::new()
}

/// Optional hooks registered by `lucidos-engine-bin` so `lucidos-api`'s
/// `/bootstrap` and `/workspace-operations` handlers can compose with
/// `lucidos-api-threads` without a sideways crate edge.
#[derive(Clone, Copy)]
pub struct ThreadApiSurface {
    pub bootstrap_slices: &'static [bootstrap_slice::SliceReader],
    pub workspace_op_receive_routes: fn() -> axum::Router<AppState>,
    pub workspace_op_act_routes: fn() -> axum::Router<AppState>,
}

impl Default for ThreadApiSurface {
    fn default() -> Self {
        Self {
            bootstrap_slices: &[],
            workspace_op_receive_routes: empty_thread_router,
            workspace_op_act_routes: empty_thread_router,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub engine: SharedEngine,
    pub pool: PgPool,
    pub event_store: EventStore,
    pub embedder: Arc<EmbedderSlot>,
    pub memory_index: Option<Arc<dyn MemoryIndexHandle>>,
    pub workspace_path: PathBuf,
    pub app_manager: Arc<AppManager>,
    pub scheduler: Arc<dyn SchedulerHandle>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub pending_oauth_flows: PendingOAuthFlows,
    pub reveal_tokens: secret_reveal::RevealTokens,
    pub socket_tickets: socket_ticket::SocketTickets,
    pub event_hooks: Arc<dyn crate::core::event_hooks::EventHooks>,
    pub thread_api_surface: ThreadApiSurface,
}

pub fn is_agent_caller(headers: &axum::http::HeaderMap, origin: Option<&MessageOrigin>) -> bool {
    matches!(
        crate::core::subprocess_origin::subprocess_origin(headers),
        crate::core::subprocess_origin::SubprocessOrigin::Subprocess { .. }
    ) || origin.is_some_and(|o| o.mode() == crate::engine::thread_events::ActorMode::Agent)
}

pub async fn refuse_off_ladder(
    state: &AppState,
    surface: crate::runtime::intelligence_ladder::LadderSurface,
    model: Option<&str>,
    effort: Option<&str>,
    provider: Option<&str>,
) -> Result<(), ApiError> {
    crate::runtime::intelligence_ladder::check_agent_pick_with_registry(
        &state.pool,
        &state.engine.model_routes(),
        &state.engine.agent_registry,
        surface,
        model,
        effort,
        provider,
    )
    .await
    .map_err(|e| {
        ApiError::bad_request(e).with_reason(crate::runtime::intelligence_ladder::OFF_LADDER_REASON)
    })
}

pub fn blob_refusal(e: crate::core::blobs::BlobError) -> ApiError {
    match e {
        crate::core::blobs::BlobError::UnsupportedMime(_)
        | crate::core::blobs::BlobError::UndecodableImage(_) => {
            ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, e.to_string())
        }
        crate::core::blobs::BlobError::BadEncoding(_) => ApiError::bad_request(e.to_string()),
        crate::core::blobs::BlobError::Io(e) => ApiError::internal(e.to_string()),
    }
}

pub async fn store_inline_images(
    workspace: &std::path::Path,
    images: Vec<crate::engine::types::ChatImage>,
) -> Result<Vec<String>, ApiError> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let workspace = workspace.to_path_buf();
    tokio::task::spawn_blocking(move || {
        crate::core::blobs::write_uploaded_blobs_from_base64(
            &workspace,
            images.iter().map(|image| image.base64.as_str()),
        )
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?
    .map_err(blob_refusal)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileContext {
    pub path: String,
    #[serde(default)]
    pub lines: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoFileContext {
    pub repo_id: String,
    pub path: String,
    #[serde(default)]
    pub lines: Option<(u32, u32)>,
}

/// INVARIANT: Chat Stop persists unread-input take-backs before canceling the live turn.
/// `canceled` describes the live cancellation only; an input taken back with
/// no live turn still needs an immediate client re-sync. Returned content lets
/// another device restore inputs absent from its local timeline.
#[derive(Serialize)]
pub struct ChatCancelResponse {
    pub canceled: bool,
    #[serde(flatten)]
    pub take_back: crate::engine::consumption_claim::TakeBackReport,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ModelProxyProtocol {
    AnthropicMessages,
    OpenaiResponses,
    OpenaiChatCompletions,
    VertexAnthropic,
    VertexGoogle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProxyInfo {
    pub name: String,
    pub protocol: ModelProxyProtocol,
    pub request_defaults: std::collections::BTreeMap<String, serde_json::Value>,
}

#[derive(Serialize)]
pub struct CronPreview {
    pub next_runs: Vec<String>,
    pub warnings: Vec<String>,
}

impl CronPreview {
    pub fn from_validated(validated: &crate::scheduler::cron_rules::ValidatedCron) -> Self {
        Self {
            next_runs: validated.next_runs_rfc3339(),
            warnings: validated.warnings.clone(),
        }
    }
}

#[derive(Serialize, Default)]
pub struct ApiResult {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_request: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cron_preview: Option<CronPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
}

impl ApiResult {
    pub fn ok() -> Json<Self> {
        Json(Self {
            success: true,
            ..Default::default()
        })
    }

    pub fn ok_for_trigger(preview: Option<CronPreview>, warnings: Vec<String>) -> Json<Self> {
        Json(Self {
            success: true,
            cron_preview: preview,
            warnings: (!warnings.is_empty()).then_some(warnings),
            ..Default::default()
        })
    }

    pub fn err(msg: impl Into<String>) -> Json<Self> {
        Json(Self {
            error: Some(msg.into()),
            ..Default::default()
        })
    }

    pub fn with_auth_url(url: String) -> Json<Self> {
        Json(Self {
            success: true,
            auth_url: Some(url),
            ..Default::default()
        })
    }

    pub fn needs_credentials(
        provider: &str,
        overrides: &crate::core::oauth::OAuthClientOverrides,
    ) -> Json<Self> {
        Json(Self {
            error: Some(format!(
                "OAuth client credentials required for {}",
                provider
            )),
            credential_request: Some(crate::core::oauth::oauth_client_request(
                provider, overrides,
            )),
            ..Default::default()
        })
    }

    pub fn needs_credential_repair(provider: &str, request: serde_json::Value) -> Json<Self> {
        Json(Self {
            error: Some(format!(
                "The OAuth client registration for {} is incomplete",
                provider
            )),
            credential_request: Some(request),
            ..Default::default()
        })
    }
}

pub fn parse_optional_uuid_trimmed(opt: Option<&str>) -> Result<Option<Uuid>, String> {
    match opt.map(str::trim) {
        None | Some("") => Ok(None),
        Some(s) => Uuid::parse_str(s).map(Some).map_err(|_| s.to_string()),
    }
}

pub fn parse_unix_ts(ts: f64) -> chrono::DateTime<chrono::Utc> {
    use chrono::TimeZone;
    let secs = ts as i64;
    let nanos = ((ts - secs as f64) * 1_000_000_000.0) as u32;
    chrono::Utc
        .timestamp_opt(secs, nanos)
        .single()
        .unwrap_or_else(chrono::Utc::now)
}

/// INVARIANT: Settle the `id` of a `NavigationRequested` payload that targets a thread.
///
/// Two surfaces emit that event and both come through here: the `navigate_ui`
/// LLM tool, which passes its calling thread, and the SDK's
/// `POST /api/v1/ui/navigate`, which passes `None` because an app iframe has no
/// thread. Sibling of `notifications::resolve_thread_tap_id`, which settles the
/// same id on the tap a notification stores.
///
/// Matched on the VALUE, never `as_str()`. Reading a non-string as absent is
/// what lets an `id` of `["<uuid>"]` ride the event unchecked, and the page
/// dereferences whatever arrives.
///
/// An ABSENT id is left alone, unlike the notification tap's. This event is
/// transient, so the page-side router reporting `Navigation target missing
/// thread id` reaches the same person in the same session.
pub fn resolve_thread_id_in_nav_payload(
    payload: &mut serde_json::Value,
    caller: Option<Uuid>,
) -> Result<(), String> {
    if payload.get("target").and_then(|v| v.as_str()) != Some("thread") {
        return Ok(());
    }
    let resolved = match payload.get("id") {
        None | Some(serde_json::Value::Null) => return Ok(()),
        Some(serde_json::Value::String(raw)) => resolve_thread_id_arg(raw, caller)?,
        Some(other) => {
            return Err(format!(
                "thread id must be a string, got {other}. Pass the thread's uuid."
            ))
        }
    };
    payload["id"] = serde_json::Value::String(resolved.to_string());
    Ok(())
}

/// INVARIANT: Settle the repository a `NavigationRequested` file locator names.
pub async fn resolve_repo_in_nav_payload(
    pool: &PgPool,
    payload: &mut serde_json::Value,
) -> Result<(), String> {
    if payload.get("target").and_then(|v| v.as_str()) != Some("file") {
        return Ok(());
    }
    let Some(file_path) = payload.get("file_path").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    let Some((repo, mode, path)) = split_repo_locator(file_path) else {
        return Ok(());
    };
    let repos = crate::core::repositories::RepositoryStore::list(pool)
        .await
        .map_err(|e| format!("could not list repositories for '{file_path}': {e}"))?;
    let id = match_repository(&repos, repo).map_err(|reason| {
        format!(
            "{reason} (in file_path '{file_path}'). manage_repositories 'list' shows each \
             one's name and id."
        )
    })?;
    payload["file_path"] = serde_json::Value::String(format!("repo:{id}:{mode}:{path}"));
    Ok(())
}

/// INVARIANT: The id of the one repository `reference` names: by id, then by exact name,
/// then by name in any case.
pub fn match_repository(
    repos: &[crate::core::repositories::Repository],
    reference: &str,
) -> Result<Uuid, String> {
    let id = Uuid::parse_str(reference).ok();
    let tiers: [&dyn Fn(&crate::core::repositories::Repository) -> bool; 3] =
        [&|r| Some(r.id) == id, &|r| r.name == reference, &|r| {
            r.name.to_lowercase() == reference.to_lowercase()
        }];
    for in_tier in tiers {
        let hits: Vec<_> = repos.iter().filter(|r| in_tier(r)).collect();
        match hits.as_slice() {
            [] => continue,
            [one] => return Ok(one.id),
            many => {
                return Err(format!(
                    "{} registered repositories share the name '{reference}', so name it by id",
                    many.len()
                ))
            }
        }
    }
    Err(format!(
        "no registered repository has the name or id '{reference}'"
    ))
}

pub fn split_repo_locator(file_path: &str) -> Option<(&str, &str, &str)> {
    let mut parts = file_path.strip_prefix("repo:")?.splitn(3, ':');
    let (repo, mode, path) = (parts.next()?, parts.next()?, parts.next()?);
    let (mode_name, qualifier) = mode
        .split_once('#')
        .map_or((mode, None), |(name, q)| (name, Some(q)));
    let well_formed = !repo.is_empty()
        && !path.is_empty()
        && qualifier != Some("")
        && matches!(mode_name, "file" | "diff");
    well_formed.then_some((repo, mode, path))
}

pub const DOCUMENT_SANDBOX_CSP: &str =
    "sandbox allow-scripts allow-forms allow-modals allow-popups allow-downloads";

pub const APP_DOCUMENT_SANDBOX_CSP: &str =
    "sandbox allow-scripts allow-forms allow-downloads allow-modals allow-popups allow-popups-to-escape-sandbox; object-src 'none'";

pub fn is_active_document(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence == "text/html"
        || essence == "text/xml"
        || essence == "application/xml"
        || essence.ends_with("+xml")
}

pub fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
}

/// Header attached by the Lucidos proxy to outbound upstream requests so no
/// engine route accepts a request forwarded back through a credentialed proxy.
pub const PROXY_ORIGIN_HEADER: &str = "x-lucidos-proxied";

pub async fn refuse_proxied_request(request: axum::extract::Request, next: Next) -> Response {
    if !request.headers().contains_key(PROXY_ORIGIN_HEADER) {
        return next.run(request).await;
    }
    crate::log_legacy!(
        "[Proxy] Refusing {} {}: it came through a credentialed proxy",
        request.method(),
        request.uri().path()
    );
    ApiError::new(
        StatusCode::FORBIDDEN,
        "A request forwarded by a Lucidos proxy may not call a Lucidos engine.",
    )
    .into_response()
}

pub static PROXY_VERTEX_TOKEN_CACHE: LazyLock<crate::llm::vertex_auth::TokenCache> =
    LazyLock::new(|| Arc::new(std::sync::Mutex::new(None)));

/// Verified routed-operation metadata scoped only by `workspace_operations`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedOrigin {
    pub caller_gateway: String,
    pub routing_gateway: String,
    pub remote_start: Option<Box<RemoteStartAsk>>,
}

tokio::task_local! {
    static ROUTED_ORIGIN: RoutedOrigin;
    static OWNING_AGENT: MessageOrigin;
}

pub fn routed_origin() -> Option<RoutedOrigin> {
    ROUTED_ORIGIN.try_with(Clone::clone).ok()
}

/// The owning agent a verified `Act` runs as. Only `workspace_operations::act`
/// scopes it, so no header or body can claim it.
pub fn owning_agent() -> Option<MessageOrigin> {
    OWNING_AGENT.try_with(Clone::clone).ok()
}

pub async fn scope_routed_origin<F, T>(origin: RoutedOrigin, fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    ROUTED_ORIGIN.scope(origin, fut).await
}

pub async fn scope_owning_agent<F, T>(origin: MessageOrigin, fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    OWNING_AGENT.scope(origin, fut).await
}

pub async fn spend_covering(
    bus: &EventBus,
    user: &PermissionUser,
    action: Action,
    breadth: &str,
) -> Option<PermissionRow> {
    match live_permission(bus.pool(), user, action, Some(breadth)).await {
        Ok(Some(permission)) if spend(bus, &permission).await => Some(permission),
        Ok(_) => None,
        Err(e) => {
            crate::log_legacy!(
                "[PermissionRequest] Could not read the permissions of {user:?}: {e}; \
                 treating it as holding none"
            );
            None
        }
    }
}

pub async fn spend_live(
    bus: &EventBus,
    user: &PermissionUser,
    action: Action,
    breadth: &str,
) -> bool {
    spend_covering(bus, user, action, breadth).await.is_some()
}

pub async fn spend_live_once(
    bus: &EventBus,
    user: &PermissionUser,
    action: Action,
    breadth: &str,
) -> Option<Option<Uuid>> {
    let permission = spend_covering(bus, user, action, breadth).await?;
    let once = permission.lifetime == crate::engine::permission::Lifetime::Once.wire();
    Some(once.then_some(permission.permission_id))
}

/// INVARIANT: Give `thread` back the once grant `spent`, because the act it paid for
/// was refused and changed nothing.
pub async fn restore_spent(bus: &EventBus, thread: Uuid, spent: Uuid) -> Result<(), ApiError> {
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::PermissionRestored {
            spent,
            restored: Uuid::new_v4(),
        },
        meta: EventMeta::NONE,
    })
    .await
    .map(|_| ())
    .map_err(|e| {
        ApiError::internal(format!(
            "The act was refused, but restoring its permission failed: {e}"
        ))
    })
}
