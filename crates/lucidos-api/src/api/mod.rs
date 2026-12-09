pub mod actor;
pub(crate) mod app_reach;
mod app_ui;
mod apps;
mod artifacts;
mod background_models;
pub(crate) mod backup;
mod blobs;
pub(crate) mod bootstrap;
mod bootstrap_slice;
pub(crate) use lucidos_engine::api_shared::browser_origin;
mod chatgpt_plan;
mod claude_gateway;
pub mod coding_agent;
mod coding_agent_updates;
mod command_checkpoint;
mod command_permission;
pub(crate) mod credential_reveal;
mod data_api;
mod diagnostic_bundles;
mod diagnostic_snapshot;
pub(crate) mod diff;
mod disk_usage;
pub mod engine_socket;
mod github_copilot;
pub use gateway_signals::{announce_renamed_devices, announce_users_if_changed};
pub(crate) use lucidos_engine::api_shared::error;
mod file_response;
mod fonts;
mod form_requests;
mod frame_capability;
mod frame_file_cors;
mod frontend_preview;
use crate::engine::frontend_snapshot;
mod gateway_signals;
pub use lucidos_engine::api_shared::gateway_stamp;
pub(crate) mod handshake_scripts;
pub(crate) mod hooks;
mod intelligence_ladder;
pub(crate) use lucidos_engine::api_shared::internal_faults;
pub(crate) mod raw_credential_grants;
mod snapshots;
#[cfg(feature = "test-support")]
pub use snapshots::assert_restore_slot_busy;
mod config_changes;
mod images;
pub(crate) mod internal;
mod knowhow;
pub(crate) use lucidos_engine::api_shared::local_auth;
mod mailbox;
mod main_check;
mod mcp;
#[cfg(any(test, feature = "test-support"))]
pub use mcp::approve_launch_by_owner_click;
mod mcp_permission;
mod memory;
mod model_prices;
pub(crate) mod mutating_gate;
mod notifications;
mod onepassword;
mod recall;
pub(crate) use lucidos_engine::api_shared::request_caller;
mod restore_generation;
pub(crate) mod review;
mod review_policy;
#[cfg(test)]
pub(crate) mod route_scan;
mod side_questions;
mod spend_cap_holds;
mod themes;
mod users;

mod gateway_requests;
mod host_log_transfer;
pub(crate) mod owner_door;
pub(crate) mod permission_requests;
#[cfg(feature = "test-support")]
pub use permission_requests::{
    host_log_ask, prepare as prepare_permission_request, test_fixtures as permission_test_fixtures,
    workspace_ask,
};
mod permissions;
mod plugin_media;
mod plugins;
mod presence;
pub mod presence_pong;
pub use crate::engine::sse_connections;
mod release_notices;
mod repositories;
mod sdk;
mod sdk_prefs;
mod search;
pub(crate) mod secret_reveal;
pub(crate) mod settings;
pub(crate) use lucidos_engine::api_shared::socket_ticket;
pub(crate) mod target_workspace;
mod terminal;
mod terminal_socket;
pub(crate) mod thread_reach;
mod thread_users;
mod trigger_groups;
mod triggers;
mod voice;
pub(crate) mod voice_ticket;
mod webhooks;
mod widgets;
pub(crate) mod workspace_broker;
mod workspace_calls;
mod workspace_label;
mod workspace_list;
pub(crate) mod workspace_operations;
mod workspace_prompt_footprint;
mod ws_echo;

use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use tower::ServiceExt;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;
use uuid::Uuid;

use crate::core::{base_path, is_path_traversal};
use crate::core::{ArtifactManager, CredentialInfo, EventStore, OAuthAccountInfo, Route};
use crate::engine::thread_events::resolve_thread_id_arg;
use crate::engine::{CaptureResult, SharedEngine};
use crate::memory::{EmbedderSlot, MemoryIndexHandle};
use crate::net_config::API_V1_PREFIX;
use crate::scheduler::{Notification, PushSubscription, SchedulerHandle};

pub use lucidos_engine::api_shared::{
    match_repository, parse_optional_uuid_trimmed, parse_unix_ts, resolve_repo_in_nav_payload,
    resolve_thread_id_in_nav_payload, split_repo_locator, ApiError, ApiResult, AppState,
    ChatCancelResponse, CronPreview, FileContext, ModelProxyInfo, ModelProxyProtocol,
    PendingOAuthFlows, RepoFileContext,
};

pub(super) fn sanitize_leaf_filename(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return None;
    }
    Some(trimmed.to_string())
}

pub(super) fn parse_optional_uuid(opt: Option<&str>) -> Result<Option<Uuid>, StatusCode> {
    opt.map(Uuid::parse_str)
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)
}

pub(super) fn is_dangerous_git_ref(s: &str) -> bool {
    s.is_empty() || s.starts_with('-') || s.contains("..") || s.contains(';') || s.contains('|')
}

fn content_type_for_ext(ext: &str) -> &'static str {
    match ext {
        "html" | "htm" => "text/html",
        "xhtml" => "application/xhtml+xml",
        "css" => "text/css",
        "js" | "mjs" => "application/javascript",
        "json" => "application/json",
        "txt" | "md" | "log" | "csv" => "text/plain",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "application/octet-stream",
    }
}

#[cfg(feature = "test-support")]
pub mod threads {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::OnceLock;

    use axum::Router;
    use lucidos_engine::api_shared::{AppState, ThreadApiSurface};
    use lucidos_engine::engine::SharedEngine;

    type RoutesFn = fn() -> Router<AppState>;
    type SurfaceFn = fn() -> ThreadApiSurface;
    type VerifyDraftFn = fn(SharedEngine) -> Pin<Box<dyn Future<Output = ()> + Send>>;

    static ROUTES: OnceLock<RoutesFn> = OnceLock::new();
    static SURFACE: OnceLock<SurfaceFn> = OnceLock::new();
    static VERIFY_DRAFT: OnceLock<VerifyDraftFn> = OnceLock::new();

    pub fn install_test_support(
        routes: RoutesFn,
        surface: SurfaceFn,
        verify_submit_draft: VerifyDraftFn,
    ) {
        let _ = ROUTES.set(routes);
        let _ = SURFACE.set(surface);
        let _ = VERIFY_DRAFT.set(verify_submit_draft);
    }

    pub fn router() -> Router<AppState> {
        ROUTES.get().map_or_else(Router::new, |f| f())
    }

    pub fn default_surface() -> ThreadApiSurface {
        SURFACE
            .get()
            .map_or_else(ThreadApiSurface::default, |f| f())
    }

    pub async fn verify_submit_draft_transports(engine: SharedEngine) {
        let f = VERIFY_DRAFT.get().expect(
            "lucidos_api::api::threads::install_test_support must be called before verify_submit_draft_transports",
        );
        f(engine).await;
    }
}

pub(super) fn effective_thread_surface(
    state: &AppState,
) -> lucidos_engine::api_shared::ThreadApiSurface {
    if !state.thread_api_surface.bootstrap_slices.is_empty() {
        return state.thread_api_surface;
    }
    #[cfg(feature = "test-support")]
    {
        threads::default_surface()
    }
    #[cfg(not(feature = "test-support"))]
    {
        state.thread_api_surface
    }
}

pub(crate) const HEADER_CHILD_REPORTS_WAITING: &str = "lucidos-child-reports-waiting";

type ChildReportsCarried =
    std::marker::PhantomData<crate::engine::child_report_channel::ChildReport>;

async fn note_waiting_child_reports(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let caller_thread = match crate::core::subprocess_origin::subprocess_origin(request.headers()) {
        crate::core::subprocess_origin::SubprocessOrigin::Subprocess {
            source_thread_id: Some(thread_id),
            ..
        } => Some(thread_id),
        _ => None,
    };
    let mut response = next.run(request).await;
    let Some(thread_id) = caller_thread else {
        return response;
    };
    if response.extensions().get::<ChildReportsCarried>().is_some() {
        return response;
    }
    let waiting = match state.engine.child_reports_waiting(thread_id).await {
        Some(waiting) => *waiting.borrow(),
        None => 0,
    };
    if waiting > 0 {
        response
            .headers_mut()
            .insert(HEADER_CHILD_REPORTS_WAITING, HeaderValue::from(waiting));
    }
    response
}

#[derive(Debug, Deserialize)]
pub struct AppCaptureRequest {
    pub request_id: String,
    #[serde(default)]
    pub device_id: Option<String>,
    pub screenshot: String,
    pub dom: String,
}

#[derive(Serialize)]
pub struct CancelResponse {
    pub canceled: bool,
}

#[derive(Serialize)]
pub struct NotificationsResponse {
    pub notifications: Vec<Notification>,
    pub unread_count: i64,
    pub has_more: bool,
}

#[derive(Serialize)]
pub struct MarkReadResponse {
    pub success: bool,
}

#[derive(Serialize)]
pub struct UploadResponse {
    pub success: bool,
    pub filename: Option<String>,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct CredentialsListResponse {
    pub credentials: Vec<CredentialInfo>,
}

#[derive(Deserialize, Default)]
pub struct RequestedScope {
    #[serde(default)]
    pub base_urls: Option<Vec<String>>,
    #[serde(default)]
    pub base_url: Option<String>,
}

impl RequestedScope {
    /// INVARIANT: Every base URL the body asked for, or `None` when it named NEITHER
    /// field.
    ///
    /// The distinction is load-bearing on the update verb, where absence has to
    /// mean "leave the scope alone". Both fields are optional, so the two
    /// spellings can coexist. An absent scope therefore deserializes as an
    /// empty one, and an empty one CLEARS the credential. A `PUT` that only
    /// meant to change the auth header would silently have emptied the set.
    pub fn declared(&self) -> Option<Vec<String>> {
        if self.base_urls.is_none() && self.base_url.is_none() {
            return None;
        }
        let mut out = self.base_urls.clone().unwrap_or_default();
        out.extend(self.base_url.clone());
        Some(out)
    }
}

#[derive(Deserialize)]
pub struct CreateCredentialRequest {
    pub service_name: String,
    #[serde(flatten)]
    pub scope: RequestedScope,
    pub auth_type: String,
    pub auth_value: String,
    #[serde(default)]
    pub auth_header: Option<String>,
    #[serde(default)]
    pub env_var_name: Option<String>,
    #[serde(default)]
    pub form_request_id: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
pub struct SetCredentialBaseUrlsRequest {
    pub base_urls: Vec<String>,
}

#[derive(Deserialize)]
pub struct UpdateCredentialRequest {
    #[serde(flatten)]
    pub scope: RequestedScope,
    pub auth_type: String,
    #[serde(default)]
    pub auth_header: Option<String>,
    #[serde(default)]
    pub auth_value: Option<String>,
    /// INVARIANT: Editable email server settings, present only when editing an
    /// `email_password` credential. The credential's `email_accounts` row is
    /// the source of truth for IMAP/SMTP, so it must be kept in sync here.
    #[serde(default)]
    pub email: Option<EmailAccountSettings>,
    #[serde(default)]
    pub env_var_name: Option<String>,
    #[serde(default)]
    pub form_request_id: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
pub struct EmailAccountSettings {
    pub email_address: String,
    pub imap_host: String,
    pub imap_port: i32,
    pub smtp_host: String,
    pub smtp_port: i32,
    pub username: String,
    pub use_tls: bool,
    pub require_send_confirmation: bool,
}

pub fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::deserialize(deserializer).map(Some)
}

#[derive(Serialize)]
pub struct RouteInfo {
    pub provider: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i32>,
    pub reasoning_efforts: &'static [&'static str],
    pub configured: Option<bool>,
    pub proxy: Option<ModelProxyInfo>,
}

/// INVARIANT: A registry row as the API serves it: its own fields, with `routes` replaced
/// by the derived [`RouteInfo`] list.
///
/// Spelled out rather than flattened over `Model`, because the served `routes`
/// carry a field the stored ones do not. A flatten would emit the key twice.
#[derive(Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    pub routes: Vec<RouteInfo>,
    pub preferred_provider: Option<String>,
    pub vision: bool,
    pub default_effort: Option<String>,
    pub successor: Option<String>,
    pub sort_order: i32,
    pub source: String,
    pub on_chat_ladder: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
pub struct ModelsListResponse {
    pub models: Vec<ModelInfo>,
}

/// INVARIANT: The merged *style library*, shipped rows first. Read-only: the library is
/// written through `PUT /api/v1/preferences` on `response_styles`, so that the
/// one write chokepoint bounds-checks every edit.
#[derive(Serialize)]
pub struct ResponseStylesListResponse {
    pub styles: Vec<crate::core::response_style::Style>,
}

#[derive(Deserialize)]
pub struct CreateModelRequest {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub sort_order: Option<i32>,
    #[serde(default)]
    pub context_window: Option<i32>,
    #[serde(default)]
    pub routes: Option<Vec<Route>>,
    #[serde(default)]
    pub vision: bool,
}

#[derive(Deserialize)]
pub struct UpdateModelRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub sort_order: Option<i32>,
    #[serde(default)]
    pub on_chat_ladder: Option<bool>,
    #[serde(default, deserialize_with = "crate::api::deserialize_some")]
    pub context_window: Option<Option<i32>>,
    #[serde(default)]
    pub routes: Option<Vec<Route>>,
    /// INVARIANT: The provider to remember for this model. Absent keeps the stored pick;
    /// an explicit `null` clears it back to the first configured route. Must
    /// name one of the row's routes.
    ///
    /// This is the model picker's write path, so it is accepted on a builtin.
    /// Refusing it there would leave every seeded model stuck on one backend.
    #[serde(default, deserialize_with = "crate::api::deserialize_some")]
    pub preferred_provider: Option<Option<String>>,
    #[serde(default)]
    pub vision: Option<bool>,
    #[serde(default)]
    pub reason: String,
}

#[derive(Serialize)]
pub struct OAuthAccountsListResponse {
    pub accounts: Vec<OAuthAccountInfo>,
}

#[derive(Deserialize)]
pub struct OAuthAccountQuery {
    pub id: String,
}

#[derive(Deserialize)]
pub struct DeviceRegisterRequest {
    pub device_id: String,
    pub user_agent: Option<String>,
}

#[derive(Deserialize)]
pub struct DeviceRenameRequest {
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub struct DevicePushRequest {
    pub push_enabled: bool,
}

#[derive(Deserialize)]
pub struct DeviceHandOverRequest {
    pub old_device_id: String,
    pub device_id: String,
}

#[derive(Serialize)]
pub struct DevicesListResponse {
    pub devices: Vec<crate::core::devices::DeviceListing>,
}

#[derive(Serialize)]
pub struct PreferencesResponse {
    pub preferences: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub struct SetPreferenceRequest {
    pub value: String,
    #[serde(default)]
    pub device_id: Option<String>,
}

#[derive(Deserialize)]
struct PreferencesQuery {
    #[serde(default)]
    device_id: Option<String>,
}

#[derive(Serialize)]
pub struct VapidKeyResponse {
    pub public_key: String,
}

#[derive(Deserialize)]
pub struct PushSubscribeRequest {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub device_id: Option<String>,
    #[serde(default)]
    pub scope_url: Option<String>,
}

#[derive(Deserialize)]
pub struct PushUnsubscribeRequest {
    pub endpoint: String,
}

#[derive(Deserialize)]
struct CredentialIdQuery {
    id: uuid::Uuid,
}

#[derive(Deserialize)]
struct KeyQuery {
    key: String,
}

#[derive(Deserialize)]
struct NameQuery {
    name: String,
}

#[derive(Deserialize)]
struct ProviderQuery {
    provider: String,
}

#[derive(Deserialize)]
pub(super) struct ModelIdQuery {
    pub id: String,
}

#[derive(Deserialize)]
pub(super) struct DeleteModelQuery {
    pub id: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Deserialize)]
struct NotificationQuery {
    id: Uuid,
}

#[derive(Deserialize)]
struct BeforeTimestampQuery {
    before: i64,
}

fn default_notif_limit() -> i64 {
    50
}

#[derive(Deserialize)]
struct NotificationsListQuery {
    #[serde(default = "default_notif_limit")]
    limit: i64,
    before: Option<f64>,
    #[serde(default)]
    filter: Option<String>,
}

#[derive(Serialize)]
struct GitVersion {
    commit: String,
    message: String,
    timestamp: i64,
    author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<Vec<String>>,
}

fn should_log_api_path(uri_path: &str) -> bool {
    match uri_path {
        "/api/v1/health" => false,
        p => p.starts_with("/api/v1/") || p.starts_with("/app/"),
    }
}

fn format_request_log_line(
    method: request_caller::ShareableMethod,
    path: String,
    caller: request_caller::CallerClass,
    status: u16,
    elapsed: std::time::Duration,
) -> lucidos_diagnostic_log::Line {
    lucidos_diagnostic_log::line!(
        "[API] {} {} caller={} → {} ({:.0?})",
        method,
        lucidos_diagnostic_log::private(path),
        caller,
        status,
        elapsed
    )
}

async fn request_logger(req: axum::extract::Request, next: Next) -> Response {
    log_request_with(req, next, |line| {
        crate::typed_log_line(crate::module_label(module_path!()), line);
    })
    .await
}

async fn log_request_with<F>(req: axum::extract::Request, next: Next, sink: F) -> Response
where
    F: FnOnce(lucidos_diagnostic_log::Line),
{
    let uri_path = req.uri().path();
    if !should_log_api_path(uri_path) {
        return next.run(req).await;
    }

    let method = request_caller::ShareableMethod::from_method(req.method());
    let path = uri_path.to_string();
    let via_engine_socket = req
        .extensions()
        .get::<engine_socket::ViaEngineSocket>()
        .is_some();
    let caller = request_caller::classify_caller(req.headers(), via_engine_socket);
    let start = std::time::Instant::now();
    let response = next.run(req).await;
    let status = response.status().as_u16();
    let elapsed = start.elapsed();

    sink(format_request_log_line(
        method, path, caller, status, elapsed,
    ));

    response
}

async fn serve_frontend(static_dir: PathBuf, req: axum::extract::Request) -> Response {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }

    let prefix = base_path::forwarded_prefix(req.headers());
    let path = req.uri().path().to_string();

    if path.starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }

    if path == "/" || path == "/index.html" {
        return serve_shell(&static_dir, &prefix);
    }

    let service = ServeDir::new(&static_dir);
    match service.oneshot(req).await {
        Ok(resp) if resp.status() != StatusCode::NOT_FOUND => resp.map(axum::body::Body::new),
        _ if path.starts_with("/assets/") => StatusCode::NOT_FOUND.into_response(),
        _ => serve_shell(&static_dir, &prefix),
    }
}

fn serve_shell(static_dir: &std::path::Path, prefix: &str) -> Response {
    let index = static_dir.join("index.html");
    match std::fs::read_to_string(&index) {
        Ok(html) => {
            let stamped = base_path::inject_base_href(&html, prefix);
            let stamped =
                base_path::inject_gateway_port(&stamped, base_path::gateway_port().as_deref());
            let stamped =
                base_path::inject_workspace_id(&stamped, base_path::workspace_id().as_deref());
            (
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                stamped,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "frontend not built").into_response(),
    }
}

pub(crate) const API_BODY_LIMIT: usize = 100 * 1024 * 1024;

fn driver_routes(state: &AppState) -> Router<AppState> {
    use crate::runtime::agent_driver::AgentRouteContext;
    use axum::response::IntoResponse;

    fn attest_owner(
        headers: &axum::http::HeaderMap,
        message: &'static str,
    ) -> Result<(), Box<axum::response::Response>> {
        actor::require_attested_owner(headers, message)
            .map_err(|error| Box::new(error.into_response()))
    }

    let pool = state.pool.clone();
    let context = AgentRouteContext {
        engine: state.engine.clone(),
        pool: state.pool.clone(),
        attest_owner,
        owner_actor: std::sync::Arc::new(move |headers, message| {
            let pool = pool.clone();
            Box::pin(async move {
                attest_owner(&headers, message).map_err(|response| *response)?;
                actor::require_user_actor(&headers, &pool, None)
                    .await
                    .map_err(IntoResponse::into_response)
            })
        }),
        vertex_fallback_cache: crate::api_shared::PROXY_VERTEX_TOKEN_CACHE.clone(),
    };
    state
        .engine
        .agent_registry()
        .iter()
        .fold(Router::new(), |router, driver| {
            router.merge(
                driver
                    .extra_routes(context.clone())
                    .with_state::<AppState>(()),
            )
        })
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn api_routes(state: &AppState) -> Router {
    api_routes_with_extra(state, Router::new())
}

fn api_routes_with_extra(state: &AppState, extra_api_routes: Router<AppState>) -> Router {
    // INVARIANT: ALL routes live under `/api/v1/`: see `.claude/rules/rust.md`
    // § API URL Conventions.
    // Convention: query params for identifiers, path segments only for file paths.
    //
    // Route registration lives with the domain module that owns each URL
    // surface (`<module>::router()`); this merge is the single mount point.
    // Routes whose handler lives in a different module than their path prefix
    // (e.g. `/changes/:id/diff` → `repositories::get_change_diff`) register in
    // the router of the module that owns the path, so a reader looking for a
    // path finds it under the path's domain.
    //
    // The fallback is load-bearing: without it, an unmatched `/api/v1/*`
    // request would fall through the nest to the outer router's static
    // frontend fallback instead of returning 404.
    #[cfg(feature = "test-support")]
    let test_thread_routes = if state.thread_api_surface.bootstrap_slices.is_empty() {
        threads::router()
    } else {
        Router::new()
    };
    #[cfg(not(feature = "test-support"))]
    let test_thread_routes = Router::new();

    Router::new()
        .merge(hooks::router())
        .merge(coding_agent::router())
        .merge(coding_agent_updates::router())
        .merge(extra_api_routes)
        .merge(test_thread_routes)
        .merge(driver_routes(state))
        .merge(claude_gateway::router())
        .merge(chatgpt_plan::router())
        .merge(github_copilot::router())
        .merge(intelligence_ladder::router())
        .merge(model_prices::router())
        .merge(spend_cap_holds::router())
        .merge(side_questions::router())
        .merge(permission_requests::router())
        .merge(permissions::router())
        .merge(main_check::router())
        .merge(gateway_signals::router())
        .merge(notifications::router())
        .merge(artifacts::router())
        .merge(settings::router())
        .merge(background_models::router())
        .merge(credential_reveal::router())
        .merge(onepassword::router())
        .merge(triggers::router())
        .merge(trigger_groups::router())
        .merge(knowhow::router())
        .merge(presence::router())
        .merge(presence_pong::router())
        .merge(memory::router())
        .merge(recall::router())
        .merge(apps::router())
        .merge(widgets::router())
        .merge(command_permission::router())
        .merge(command_checkpoint::router())
        .merge(mcp::router())
        .merge(mcp_permission::router())
        .merge(form_requests::router())
        .merge(internal::router())
        .merge(backup::router())
        .merge(snapshots::router())
        .merge(disk_usage::router())
        .merge(terminal::router())
        .merge(terminal_socket::router())
        .merge(voice::router())
        .merge(voice_ticket::router())
        .merge(ws_echo::router())
        .merge(frontend_preview::router())
        .merge(search::router())
        .merge(release_notices::router())
        .merge(repositories::router())
        .merge(images::router())
        .merge(review::router())
        .merge(sdk::router())
        .merge(fonts::router())
        .merge(sdk_prefs::router())
        .merge(data_api::router())
        .merge(blobs::router())
        .merge(bootstrap::router())
        .merge(themes::router())
        .merge(plugins::router())
        .merge(plugin_media::router())
        .merge(webhooks::router())
        .merge(thread_users::router())
        .merge(config_changes::router())
        .merge(users::router())
        .merge(workspace_calls::router())
        .merge(workspace_operations::router())
        .merge(diagnostic_bundles::router())
        .merge(diagnostic_snapshot::router())
        .merge(workspace_label::router())
        .merge(workspace_list::router())
        .merge(workspace_broker::router())
        .merge(host_log_transfer::router())
        .merge(gateway_requests::router())
        .merge(workspace_prompt_footprint::router())
        .merge(handshake_scripts::router())
        .merge(raw_credential_grants::router())
        .merge(mailbox::router())
        .fallback(|| async { axum::http::StatusCode::NOT_FOUND })
        // INVARIANT: Axum's 2 MiB default rejects mobile screenshots in chat/app-capture
        // bodies — and large `PUT /api/v1/data/*path` binary writes — with
        // "Failed to buffer the request body". `Router::layer` only covers
        // routes registered before the call, so this is applied after every
        // domain merge to guarantee it reaches all routes.
        .layer(DefaultBodyLimit::max(API_BODY_LIMIT))
        .layer(CompressionLayer::new().compress_when(compression_predicate()))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            mutating_gate::enforce_caller_identified,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            restore_generation::enforce,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            note_waiting_child_reports,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.engine.agent_registry().clone(),
            app_reach::enforce_app_reach,
        ))
        .layer(axum::middleware::from_fn(
            crate::core::oauth_callback::note_browser_context,
        ))
        // INVARIANT: Refuse a request that named a DIFFERENT workspace than this engine
        // serves (409). Layered here rather than per-handler because a
        // mis-aimed write is a hazard on every mutating endpoint, and a
        // per-handler check is one a new endpoint can forget. Applied after
        // every domain merge for the same reason `DefaultBodyLimit` is:
        // `Router::layer` only covers routes registered before the call.
        // See `api::target_workspace`.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            target_workspace::enforce_target_workspace,
        ))
        // INVARIANT: Read a gateway stamp's age before any body arrives
        // (`api::gateway_stamp::note_arrival`).
        .layer(axum::middleware::from_fn(gateway_stamp::note_arrival))
        .layer(axum::middleware::from_fn_with_state(
            lucidos_diagnostic_log::fault::Inbox::new(&state.workspace_path),
            internal_faults::observe,
        ))
        .with_state(state.clone())
}

#[allow(clippy::too_many_arguments)]
pub fn create_router(
    engine: SharedEngine,
    pool: PgPool,
    event_store: EventStore,
    embedder: Arc<EmbedderSlot>,
    memory_index: Option<Arc<dyn MemoryIndexHandle>>,
    workspace_path: PathBuf,
    scheduler: Arc<dyn SchedulerHandle>,
    started_at: chrono::DateTime<chrono::Utc>,
    event_hooks: Arc<dyn crate::core::event_hooks::EventHooks>,
) -> Router {
    create_router_with_extra_api_routes(
        engine,
        pool,
        event_store,
        embedder,
        memory_index,
        workspace_path,
        scheduler,
        started_at,
        event_hooks,
        Router::new(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn create_router_with_extra_api_routes(
    engine: SharedEngine,
    pool: PgPool,
    event_store: EventStore,
    embedder: Arc<EmbedderSlot>,
    memory_index: Option<Arc<dyn MemoryIndexHandle>>,
    workspace_path: PathBuf,
    scheduler: Arc<dyn SchedulerHandle>,
    started_at: chrono::DateTime<chrono::Utc>,
    event_hooks: Arc<dyn crate::core::event_hooks::EventHooks>,
    extra_api_routes: Router<AppState>,
) -> Router {
    create_router_with_api_surface(
        engine,
        pool,
        event_store,
        embedder,
        memory_index,
        workspace_path,
        scheduler,
        started_at,
        event_hooks,
        extra_api_routes,
        lucidos_engine::api_shared::ThreadApiSurface::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn create_router_with_api_surface(
    engine: SharedEngine,
    pool: PgPool,
    event_store: EventStore,
    embedder: Arc<EmbedderSlot>,
    memory_index: Option<Arc<dyn MemoryIndexHandle>>,
    workspace_path: PathBuf,
    scheduler: Arc<dyn SchedulerHandle>,
    started_at: chrono::DateTime<chrono::Utc>,
    event_hooks: Arc<dyn crate::core::event_hooks::EventHooks>,
    extra_api_routes: Router<AppState>,
    thread_api_surface: lucidos_engine::api_shared::ThreadApiSurface,
) -> Router {
    let app_manager = engine.shared_app_manager();

    let served_frontend_handle: Option<Arc<std::sync::RwLock<PathBuf>>> =
        std::env::var_os("LUCIDOS_STATIC_DIR").map(|static_dir| {
            // INVARIANT: Dev pins a private snapshot of `dist/`. The running engine then
            // serves only the client it was built against, even on a hard
            // reload, never a newer and possibly incompatible one. Packaged
            // serves the bundled Resources dir unchanged. See `frontend_snapshot`.
            let source = PathBuf::from(&static_dir);
            let served = frontend_snapshot::resolve_served_dir(source.clone(), &workspace_path);
            let handle = Arc::new(std::sync::RwLock::new(served));
            engine.init_served_frontend(handle.clone(), source);
            handle
        });

    let state = AppState {
        engine,
        pool,
        event_store,
        embedder,
        memory_index,
        workspace_path: workspace_path.clone(),
        app_manager,
        scheduler,
        started_at,
        pending_oauth_flows: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        reveal_tokens: secret_reveal::RevealTokens::new(),
        socket_tickets: socket_ticket::SocketTickets::new(),
        event_hooks,
        thread_api_surface,
    };

    // INVARIANT: Serve static files from the data/ tree. One mount covers every
    // subdirectory, gated by the same read allowlist `GET /api/v1/data/*path`
    // applies. See `data_api::serve_workspace_data`.
    let serve_data = data_api::static_mount(workspace_path.join(crate::core::DATA_DIR));

    let app_ui_state = state.clone();

    let api_routes = api_routes_with_extra(&state, extra_api_routes);
    state.engine.set_api_router(api_routes.clone());

    // INVARIANT: Refuse a browser request that came from another origin (403), in front of
    // everything. An engine binds loopback, so its remaining browser-shaped
    // exposure is a page on some other origin driving this port out of the
    // user's own browser. Layered last, which makes it OUTERMOST, so it runs
    // before routing and before any handler resolves a credential.
    //
    // `LUCIDOS_PERMISSIVE_CORS` skips it: that variable already declares this
    // deployment wants cross-origin browser access, and a gate refusing exactly
    // what the CORS layer below allows would answer to nobody. `/proxy/*` keeps
    // its own copy of the check for that case, since a credentialed route must
    // refuse even then. See `api::browser_origin`.
    let api_routes = if permissive_cors_enabled() {
        crate::log_legacy!("[API] permissive CORS is on, so the same-origin gate is off with it");
        api_routes
    } else {
        api_routes.layer(axum::middleware::from_fn(browser_origin::enforce))
    };

    let frame_files = Router::new()
        .nest("/app", apps::ui_router().with_state(app_ui_state))
        .nest_service("/data", serve_data)
        .layer(axum::middleware::from_fn(
            frame_file_cors::grant_font_and_script_loads,
        ));

    let router = Router::new()
        .nest(API_V1_PREFIX, api_routes)
        .merge(frame_files);

    let router = if let Some(handle) = served_frontend_handle {
        router.fallback(move |req: axum::extract::Request| {
            let static_dir = handle.read().unwrap().clone();
            serve_frontend(static_dir, req)
        })
    } else {
        router
    };

    local_auth::publish_this_engines_local_token();
    let router = router
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        // INVARIANT: Who is calling. Layered out here rather than inside the `/api/v1`
        // nest. `/app`, `/data` and the frontend fallback are siblings of that
        // nest, so a gate inside it would miss all three. `/data` serves the
        // workspace's files straight off disk, which would be the whole leak.
        //
        // The engine binds loopback only, so it admits only a loopback Host,
        // which shuts out a DNS-rebound page.
        //
        // Deliberately NOT skipped for `LUCIDOS_PERMISSIVE_CORS`, unlike the
        // origin gate below. That variable says this deployment wants
        // cross-origin browser access. It does not say it wants no
        // authentication, and reading it that way would make an escape hatch
        // for one concern silently open another.
        .layer(axum::middleware::from_fn(local_auth::enforce))
        // INVARIANT: A request the credentialed proxy forwarded is never the shell, so
        // it is refused before any credential is read. See
        // `crate::api_shared::refuse_proxied_request`.
        .layer(axum::middleware::from_fn(
            crate::api_shared::refuse_proxied_request,
        ))
        .layer(axum::middleware::from_fn(request_logger));

    if permissive_cors_enabled() {
        router.layer(CorsLayer::permissive())
    } else {
        router
    }
}

/// INVARIANT: Compress text-shaped payloads only. Already-compressed media gains nothing
/// and loses two headers it needs.
///
/// tower-http strips `Accept-Ranges` from every response it compresses, and
/// drops `Content-Length` with it. So compressing a video is on its own enough
/// to stop a `<video>` element seeking, however the handler answers. A `206` is
/// already safe, since tower-http never compresses a response carrying
/// `Content-Range`; the full `200` is the exposure. Curl hides this, because it
/// sends no `accept-encoding` unless asked; every browser does.
///
/// `DefaultPredicate` covers `image/`, gRPC and SSE. Added here: video and audio
/// (both are compressed containers, and both want seeking), woff/woff2 (already
/// deflated), and the archive types.
fn compression_predicate() -> impl Predicate {
    DefaultPredicate::new()
        .and(NotForContentType::const_new("video/"))
        .and(NotForContentType::const_new("audio/"))
        .and(NotForContentType::const_new("font/"))
        .and(NotForContentType::const_new("application/pdf"))
        .and(NotForContentType::const_new("application/zip"))
        .and(NotForContentType::const_new("application/gzip"))
}

fn permissive_cors_enabled() -> bool {
    permissive_cors_enabled_value(std::env::var("LUCIDOS_PERMISSIVE_CORS").ok().as_deref())
}

fn permissive_cors_enabled_value(value: Option<&str>) -> bool {
    value.is_some_and(crate::core::prefs::env_switch_is_on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{ChatImageExt as _, MAX_IMAGE_BASE64_BYTES, MAX_IMAGE_DIMENSION};
    use crate::engine::ChatImage;
    use base64::Engine as _;
    use image::{ImageBuffer, Rgba};

    fn make_test_image(width: u32, height: u32) -> ChatImage {
        let img_buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_fn(width, height, |x, y| {
                Rgba([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255])
            });
        let mut png_buf = std::io::Cursor::new(Vec::new());
        img_buf
            .write_to(&mut png_buf, image::ImageFormat::Png)
            .unwrap();
        let base64_data = base64::engine::general_purpose::STANDARD.encode(png_buf.into_inner());
        ChatImage {
            base64: base64_data,
            mime_type: "image/png".to_string(),
        }
    }

    #[test]
    fn a_body_naming_no_scope_is_told_apart_from_one_naming_an_empty_scope() {
        let parse = |body: &str| {
            serde_json::from_str::<RequestedScope>(body)
                .expect("the body parses")
                .declared()
        };

        assert_eq!(
            parse("{}"),
            None,
            "neither field named: keep what is stored"
        );
        assert_eq!(
            parse(r#"{"base_urls":[]}"#),
            Some(vec![]),
            "an empty list is a real answer and clears the scope"
        );
        assert_eq!(
            parse(r#"{"base_urls":["https://api.binance.com"]}"#),
            Some(vec!["https://api.binance.com".to_string()])
        );
    }

    #[test]
    fn the_old_singular_field_joins_the_set() {
        let both: RequestedScope = serde_json::from_str(
            r#"{"base_urls":["https://api.binance.com"],"base_url":"https://fapi.binance.com"}"#,
        )
        .expect("the body parses");
        assert_eq!(
            both.declared(),
            Some(vec![
                "https://api.binance.com".to_string(),
                "https://fapi.binance.com".to_string(),
            ])
        );

        let singular: RequestedScope =
            serde_json::from_str(r#"{"base_url":"https://api.binance.com"}"#)
                .expect("the body parses");
        assert_eq!(
            singular.declared(),
            Some(vec!["https://api.binance.com".to_string()]),
            "the singular alone still names a scope"
        );
    }

    #[test]
    fn compression_skips_media_and_still_covers_json() {
        let probe = |content_type: &str| {
            let body = axum::body::Body::from(vec![b'x'; 4096]);
            let response = Response::builder()
                .header(header::CONTENT_TYPE, content_type)
                .header(header::CONTENT_LENGTH, "4096")
                .body(body)
                .unwrap();
            compression_predicate().should_compress(&response)
        };

        for compressible in [
            "application/json",
            "text/plain",
            "text/html",
            "application/javascript",
            "image/svg+xml",
        ] {
            assert!(probe(compressible), "{compressible} should compress");
        }
        for skipped in [
            "video/mp4",
            "video/webm",
            "audio/mpeg",
            "audio/wav",
            "font/woff2",
            "application/pdf",
            "application/zip",
            "application/gzip",
            "image/png",
        ] {
            assert!(!probe(skipped), "{skipped} should not compress");
        }
    }

    #[test]
    fn permissive_cors_is_disabled_unless_explicitly_enabled() {
        for value in [None, Some(""), Some("0"), Some("false"), Some("off")] {
            assert!(!permissive_cors_enabled_value(value), "value: {value:?}");
        }
        for &value in crate::core::prefs::FLAG_ON_VALUES {
            assert!(
                permissive_cors_enabled_value(Some(value)),
                "value: {value:?}"
            );
        }
    }

    #[tokio::test]
    async fn missing_hashed_frontend_asset_is_404_not_html_shell() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("index.html"),
            "<!doctype html><html><head></head><body>shell</body></html>",
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();

        let request = axum::extract::Request::builder()
            .uri("/assets/index-oldhash.js")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = serve_frontend(dir.path().to_path_buf(), request).await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_ne!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("text/html; charset=utf-8")),
            "a missing module must never receive index.html as JavaScript"
        );
    }

    #[test]
    fn small_image_compressed_to_jpeg() {
        let img = make_test_image(100, 100);
        let result = img.compress();
        assert_eq!(result.mime_type, "image/jpeg");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&result.base64)
            .unwrap();
        assert!(decoded.starts_with(&[0xFF, 0xD8]), "must be valid JPEG");
    }

    #[test]
    fn large_dimensions_capped() {
        let img = make_test_image(4000, 3000);
        let result = img.compress();
        assert!(
            result.base64.len() <= MAX_IMAGE_BASE64_BYTES,
            "must be under limit: {} bytes",
            result.base64.len()
        );
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&result.base64)
            .unwrap();
        let loaded = image::load_from_memory(&decoded).unwrap();
        let (w, h) = image::GenericImageView::dimensions(&loaded);
        assert!(
            w <= MAX_IMAGE_DIMENSION && h <= MAX_IMAGE_DIMENSION,
            "dimensions {}x{} must be <= {}",
            w,
            h,
            MAX_IMAGE_DIMENSION
        );
    }

    #[test]
    fn is_path_traversal_pins_security_contract() {
        assert!(!is_path_traversal("scripts/auth/handshake.py"));
        assert!(!is_path_traversal("foo.py"));
        assert!(!is_path_traversal("a/b/c/d.txt"));

        assert!(is_path_traversal("../escape"));
        assert!(is_path_traversal("../../etc/passwd"));

        assert!(is_path_traversal("/etc/passwd"));
        assert!(is_path_traversal("\\windows\\system32"));

        assert!(is_path_traversal("foo/../bar"));

        assert!(is_path_traversal("weird..name.txt"));

        assert!(!is_path_traversal("%2e%2e/escape"));
    }

    #[test]
    fn oversized_image_compressed_under_limit() {
        let img = make_test_image(5000, 4000);
        assert!(
            img.base64.len() > MAX_IMAGE_BASE64_BYTES,
            "Test image must exceed limit: {} bytes",
            img.base64.len()
        );

        let result = img.compress();
        assert!(
            result.base64.len() <= MAX_IMAGE_BASE64_BYTES,
            "Compressed image must be under limit: {} bytes",
            result.base64.len()
        );
        assert_eq!(result.mime_type, "image/jpeg");
    }

    #[test]
    fn invalid_base64_returns_unchanged() {
        let img = ChatImage {
            base64: "not-valid-base64!!!".to_string(),
            mime_type: "image/png".to_string(),
        };
        let result = img.compress();
        assert_eq!(result.base64, "not-valid-base64!!!");
    }

    #[test]
    fn fit_for_llm_passes_small_image_through_untouched() {
        let img = ChatImage {
            base64: "AAAA".to_string(),
            mime_type: "image/png".to_string(),
        };
        let result = img.fit_for_llm();
        assert_eq!(result.base64, "AAAA");
        assert_eq!(result.mime_type, "image/png");
    }

    fn make_flat_png(width: u32, height: u32) -> ChatImage {
        let flat: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(width, height, Rgba([240, 240, 240, 255]));
        let mut png_buf = std::io::Cursor::new(Vec::new());
        flat.write_to(&mut png_buf, image::ImageFormat::Png)
            .unwrap();
        let img = ChatImage {
            base64: base64::engine::general_purpose::STANDARD.encode(png_buf.into_inner()),
            mime_type: "image/png".to_string(),
        };
        assert!(img.base64.len() <= MAX_IMAGE_BASE64_BYTES);
        img
    }

    #[test]
    fn fit_for_llm_keeps_an_image_the_provider_accepts_byte_identical() {
        let img = make_flat_png(3000, 7900);
        let original = img.base64.clone();
        let result = img.fit_for_llm();
        assert_eq!(result.base64, original);
        assert_eq!(result.mime_type, "image/png");
    }

    #[test]
    fn fit_for_llm_downscales_a_tall_image_that_is_small_in_bytes() {
        let img = make_flat_png(1485, 8420);

        let result = img.fit_for_llm();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&result.base64)
            .unwrap();
        let loaded = image::load_from_memory(&decoded).unwrap();
        let (w, h) = image::GenericImageView::dimensions(&loaded);
        assert!(
            w <= MAX_IMAGE_DIMENSION && h <= MAX_IMAGE_DIMENSION,
            "dimensions {w}x{h} must be <= {MAX_IMAGE_DIMENSION}"
        );
    }

    #[test]
    fn fit_for_llm_compresses_oversized_image() {
        let img_buf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(1400, 1400, |x, y| {
            let mut h = x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(2_246_822_519);
            h ^= h >> 15;
            h = h.wrapping_mul(0x85EB_CA6B);
            h ^= h >> 13;
            let b = h.to_le_bytes();
            Rgba([b[0], b[1], b[2], 255])
        });
        let mut png_buf = std::io::Cursor::new(Vec::new());
        img_buf
            .write_to(&mut png_buf, image::ImageFormat::Png)
            .unwrap();
        let img = ChatImage {
            base64: base64::engine::general_purpose::STANDARD.encode(png_buf.into_inner()),
            mime_type: "image/png".to_string(),
        };
        assert!(
            img.base64.len() > MAX_IMAGE_BASE64_BYTES,
            "fixture must start over the target, got {} bytes",
            img.base64.len()
        );
        let result = img.fit_for_llm();
        assert!(
            result.base64.len() <= MAX_IMAGE_BASE64_BYTES,
            "fitted payload must be within target, got {} bytes",
            result.base64.len()
        );
        assert_eq!(result.mime_type, "image/jpeg");
    }

    fn make_jpeg_with_exif_orientation(width: u32, height: u32, orientation: u16) -> Vec<u8> {
        let img_buf: ImageBuffer<image::Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(width, height, |x, y| {
                image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
            });
        let mut jpeg_buf = std::io::Cursor::new(Vec::new());
        img_buf
            .write_to(&mut jpeg_buf, image::ImageFormat::Jpeg)
            .unwrap();
        let jpeg_bytes = jpeg_buf.into_inner();

        let orient_lo = (orientation & 0xFF) as u8;
        let orient_hi = ((orientation >> 8) & 0xFF) as u8;
        #[rustfmt::skip]
        let exif_payload: Vec<u8> = vec![
            0x45, 0x78, 0x69, 0x66, 0x00, 0x00,
            0x49, 0x49,
            0x2A, 0x00,
            0x08, 0x00, 0x00, 0x00,
            0x01, 0x00,
            0x12, 0x01,
            0x03, 0x00,
            0x01, 0x00, 0x00, 0x00,
            orient_lo, orient_hi, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00,
        ];

        let app1_len = (exif_payload.len() + 2) as u16;
        let mut result = Vec::new();
        result.extend_from_slice(&[0xFF, 0xD8]);
        result.push(0xFF);
        result.push(0xE1);
        result.push((app1_len >> 8) as u8);
        result.push((app1_len & 0xFF) as u8);
        result.extend_from_slice(&exif_payload);
        result.extend_from_slice(&jpeg_bytes[2..]);
        result
    }

    fn assert_compressed_dimensions(img: ChatImage, expected_w: u32, expected_h: u32, label: &str) {
        let result = img.compress();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&result.base64)
            .unwrap();
        let loaded = image::load_from_memory(&decoded).unwrap();
        let (w, h) = image::GenericImageView::dimensions(&loaded);
        assert_eq!(
            (w, h),
            (expected_w, expected_h),
            "{}: expected {}×{}, got {}×{}",
            label,
            expected_w,
            expected_h,
            w,
            h
        );
    }

    fn make_exif_chat_image(width: u32, height: u32, orientation: u16) -> ChatImage {
        let jpeg_bytes = make_jpeg_with_exif_orientation(width, height, orientation);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg_bytes);
        ChatImage {
            base64: b64,
            mime_type: "image/jpeg".to_string(),
        }
    }

    #[test]
    fn compress_applies_exif_orientation() {
        assert_compressed_dimensions(
            make_exif_chat_image(200, 100, 6),
            100,
            200,
            "EXIF orientation 6",
        );
        assert_compressed_dimensions(
            make_exif_chat_image(200, 100, 8),
            100,
            200,
            "EXIF orientation 8",
        );
        assert_compressed_dimensions(
            make_exif_chat_image(200, 100, 3),
            200,
            100,
            "EXIF orientation 3",
        );
    }

    #[test]
    fn compress_no_exif_preserves_dimensions() {
        assert_compressed_dimensions(make_test_image(200, 100), 200, 100, "no EXIF (PNG)");
    }

    #[test]
    fn sanitize_leaf_filename_rejects_traversal_and_separators() {
        assert!(super::sanitize_leaf_filename("../escape.txt").is_none());
        assert!(super::sanitize_leaf_filename("foo/../bar.txt").is_none());
        assert!(super::sanitize_leaf_filename("..").is_none());
        assert!(super::sanitize_leaf_filename(".").is_none());
        assert!(super::sanitize_leaf_filename("/etc/passwd").is_none());
        assert!(super::sanitize_leaf_filename("\\windows\\system32").is_none());
        assert!(super::sanitize_leaf_filename("foo/bar").is_none());
        assert!(super::sanitize_leaf_filename("foo\\bar").is_none());
        assert!(super::sanitize_leaf_filename("nul\0byte").is_none());
        assert!(super::sanitize_leaf_filename("").is_none());
        assert!(super::sanitize_leaf_filename("   ").is_none());
    }

    #[test]
    fn sanitize_leaf_filename_accepts_normal_names() {
        assert_eq!(
            super::sanitize_leaf_filename("report.pdf"),
            Some("report.pdf".to_string())
        );
        assert_eq!(
            super::sanitize_leaf_filename("My Document v1.docx"),
            Some("My Document v1.docx".to_string())
        );
        assert_eq!(
            super::sanitize_leaf_filename("  padded.txt  "),
            Some("padded.txt".to_string())
        );
        assert_eq!(
            super::sanitize_leaf_filename("plugin-1.0.lucidos-plugin"),
            Some("plugin-1.0.lucidos-plugin".to_string())
        );
    }

    fn nav(target: &str, id: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "target": target, "id": id })
    }

    #[test]
    fn a_nav_payload_alias_resolves_to_the_calling_thread() {
        let caller = Uuid::new_v4();
        for alias in ["current", "this", " Current "] {
            let mut payload = nav("thread", serde_json::json!(alias));
            super::resolve_thread_id_in_nav_payload(&mut payload, Some(caller))
                .unwrap_or_else(|e| panic!("{alias} must resolve, got: {e}"));
            assert_eq!(payload["id"], serde_json::json!(caller.to_string()));
        }
    }

    #[test]
    fn a_nav_payload_alias_is_refused_without_a_caller() {
        let mut payload = nav("thread", serde_json::json!("current"));
        let err = super::resolve_thread_id_in_nav_payload(&mut payload, None).expect_err("refused");
        assert!(err.contains("surface has none"), "got: {err}");
    }

    #[test]
    fn a_non_string_nav_thread_id_is_refused_rather_than_read_as_absent() {
        for bad in [
            serde_json::json!([Uuid::new_v4().to_string()]),
            serde_json::json!({ "id": "current" }),
            serde_json::json!(7),
        ] {
            let mut payload = nav("thread", bad.clone());
            let err = super::resolve_thread_id_in_nav_payload(&mut payload, Some(Uuid::new_v4()))
                .expect_err("a non-string must be refused");
            assert!(err.contains("must be a string"), "{bad} gave: {err}");
        }
    }

    #[test]
    fn a_repo_locator_splits_at_the_first_two_colons() {
        assert_eq!(
            super::split_repo_locator("repo:example-repo:file#feature/x:docs/a:b.md"),
            Some(("example-repo", "file#feature/x", "docs/a:b.md"))
        );
        assert_eq!(
            super::split_repo_locator("repo:r:diff#change-1:src/main.rs"),
            Some(("r", "diff#change-1", "src/main.rs"))
        );
    }

    fn repo(name: &str) -> crate::core::repositories::Repository {
        crate::core::repositories::Repository {
            id: Uuid::new_v4(),
            name: name.to_string(),
            path: format!("/home/user/src/{name}"),
            description: None,
            root_commit_sha: None,
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn a_repository_matches_by_id_then_exact_name_then_any_case() {
        let (exact, folded) = (repo("Example-Repo"), repo("example-repo-two"));
        let repos = [exact.clone(), folded.clone()];
        assert_eq!(
            super::match_repository(&repos, &exact.id.to_string()),
            Ok(exact.id)
        );
        assert_eq!(
            super::match_repository(&repos, "Example-Repo"),
            Ok(exact.id)
        );
        assert_eq!(
            super::match_repository(&repos, "EXAMPLE-REPO-TWO"),
            Ok(folded.id)
        );
    }

    #[test]
    fn a_name_two_repositories_share_is_refused_but_an_exact_match_wins() {
        let (upper, lower) = (repo("App"), repo("app"));
        let repos = [upper.clone(), lower.clone()];
        assert_eq!(super::match_repository(&repos, "app"), Ok(lower.id));
        let err = super::match_repository(&repos, "APP").expect_err("ambiguous");
        assert!(err.contains("2 registered repositories"), "{err}");
        let err = super::match_repository(&repos, "unregistered-repo").expect_err("missing");
        assert!(err.contains("no registered repository"), "{err}");
    }

    #[test]
    fn a_malformed_repo_locator_is_not_one() {
        for not_one in [
            "artifacts/notes.md",
            "repo:example-repo",
            "repo::file:x.md",
            "repo:example-repo:file:",
            "repo:example-repo:file#:x.md",
            "repo:example-repo:docs/x.md",
            "repo:example-repo:blob:x.md",
        ] {
            assert_eq!(super::split_repo_locator(not_one), None, "{not_one}");
        }
    }

    #[test]
    fn a_nav_payload_leaves_other_targets_and_an_absent_id_alone() {
        let mut idless = serde_json::json!({ "target": "thread" });
        super::resolve_thread_id_in_nav_payload(&mut idless, Some(Uuid::new_v4())).unwrap();
        assert!(idless.get("id").is_none());

        let mut trigger = nav("trigger", serde_json::json!("not-a-uuid"));
        super::resolve_thread_id_in_nav_payload(&mut trigger, None).unwrap();
        assert_eq!(trigger["id"], serde_json::json!("not-a-uuid"));

        let mut settings = serde_json::json!({ "target": "settings", "settings_view": "models" });
        super::resolve_thread_id_in_nav_payload(&mut settings, None).unwrap();
        assert_eq!(settings["settings_view"], serde_json::json!("models"));
    }

    #[test]
    fn a_malformed_optional_uuid_is_refused_not_read_as_absent() {
        assert_eq!(parse_optional_uuid(None), Ok(None));
        let id = Uuid::new_v4();
        assert_eq!(parse_optional_uuid(Some(&id.to_string())), Ok(Some(id)));
        assert_eq!(
            parse_optional_uuid(Some("cancel-one")),
            Err(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn a_git_ref_git_reads_as_a_flag_or_a_shell_token_is_refused() {
        for dangerous in [
            "",
            "--upload-pack=evil",
            "-f",
            "main..feature",
            "a;rm",
            "a|b",
        ] {
            assert!(
                is_dangerous_git_ref(dangerous),
                "{dangerous:?} must be refused"
            );
        }
        for safe in ["main", "feature/x", "v1.2.3"] {
            assert!(!is_dangerous_git_ref(safe), "{safe} must pass");
        }
    }

    #[test]
    fn request_logger_path_filter_skips_health_and_logs_events() {
        assert!(!should_log_api_path("/api/v1/health"));
        assert!(should_log_api_path("/api/v1/events"));
        assert!(should_log_api_path("/api/v1/notifications"));
        assert!(should_log_api_path("/api/v1/backup/last-successful"));
        assert!(should_log_api_path("/app/demo/index.html"));
        assert!(!should_log_api_path("/assets/index.js"));
        assert!(!should_log_api_path("/"));
    }

    #[test]
    fn request_logger_line_tags_caller_redacts_path_for_maintainer_and_omits_secrets() {
        let line = format_request_log_line(
            request_caller::ShareableMethod::from_method(&Method::GET),
            "/api/v1/notifications".to_string(),
            request_caller::CallerClass::Gateway,
            200,
            std::time::Duration::from_millis(2),
        );
        let owner = line.render(lucidos_diagnostic_log::Destination::Owner);
        assert_eq!(
            owner,
            "[API] GET /api/v1/notifications caller=gateway → 200 (2ms)"
        );

        let maintainer = line.render(lucidos_diagnostic_log::Destination::Maintainer);
        assert!(maintainer.contains("GET "), "{maintainer}");
        assert!(maintainer.contains("caller=gateway"), "{maintainer}");
        assert!(maintainer.contains("→ 200"), "{maintainer}");
        assert!(
            !maintainer.contains("/api/v1/notifications"),
            "{maintainer}"
        );
    }

    #[tokio::test]
    async fn request_logger_over_engine_socket_tags_gateway_and_omits_query_values() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let logged = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let logged_sink = logged.clone();
        let app =
            Router::new()
                .fallback(|| async { StatusCode::OK })
                .layer(axum::middleware::from_fn(
                    move |req: axum::extract::Request, next: Next| {
                        let sink = logged_sink.clone();
                        async move {
                            log_request_with(req, next, |line| {
                                sink.lock()
                                    .unwrap()
                                    .push(line.render(lucidos_diagnostic_log::Destination::Owner));
                            })
                            .await
                        }
                    },
                ));

        let dir = tempfile::Builder::new()
            .prefix("reqlog-")
            .tempdir_in("/tmp")
            .expect("scratch dir");
        let socket = dir.path().join("run").join("engine.sock");
        let listener = lucidos_engine_socket::bind(&socket).expect("bind socket");
        let (drain_tx, drain_rx) = tokio::sync::watch::channel(false);
        let server = tokio::spawn(engine_socket::serve(
            listener,
            socket.clone(),
            app,
            drain_rx,
            std::time::Duration::from_secs(1),
        ));

        for raw_req in [
            "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:5173\r\n",
            "GET /api/v1/notifications?limit=0&ticket=top-secret-val HTTP/1.1\r\nHost: 127.0.0.1:5173\r\n",
            "GET /api/v1/events?aggregates=notification HTTP/1.1\r\nHost: 127.0.0.1:5173\r\n",
        ] {
            let mut stream = lucidos_engine_socket::connect(&socket)
                .await
                .expect("connect");
            let full = format!(
                "{raw_req}{}: {}\r\nConnection: close\r\n\r\n",
                lucidos_engine_socket::CREDENTIAL_HEADER,
                stream.credential()
            );
            stream.write_all(full.as_bytes()).await.expect("write");
            let mut buf = String::new();
            stream.read_to_string(&mut buf).await.expect("read");
            assert!(buf.starts_with("HTTP/1.1 200 OK"), "{buf}");
        }

        let _ = drain_tx.send(true);
        let _ = server.await;

        let lines = logged.lock().unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with("[API] GET /api/v1/notifications caller=gateway → 200 ("),
            "{lines:?}"
        );
        assert!(!lines[0].contains("top-secret-val"), "{lines:?}");
        assert!(!lines[0].contains("limit=0"), "{lines:?}");
        assert!(
            lines[1].starts_with("[API] GET /api/v1/events caller=gateway → 200 ("),
            "{lines:?}"
        );
    }
}
