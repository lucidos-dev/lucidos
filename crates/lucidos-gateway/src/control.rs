//! The gateway control plane — `/~/api/v1/control/*`.
//!
//! Lives behind the reserved sigil namespace (ADR 0014 §2) so it can never
//! collide with a workspace slug. Serves the workspace picker's CRUD: list (with
//! per-workspace health), create (provision a stack), rename (registry-only
//! edit), delete-to-trash, and a manual restart for an unhealthy stack.

use crate::gateway_hop::HopCaller;
use crate::net_config;
use crate::peers;
use crate::server::{GatewayState, RestoreStatus};
use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, head, post, put};
use axum::{Extension, Json, Router};
use lucidos_gateway_base::auth;
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_releases::release_check::ConfigWriteError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

async fn diagnostic_log_query(
    State(state): State<GatewayState>,
    local: Option<Extension<auth::AuthenticatedLocalProcess>>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Result<impl IntoResponse, ApiError> {
    use lucidos_diagnostic_log::query::{self, QueryResult, Source, SourceStatus};

    static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

    if local.is_none() {
        return Err(ApiError::forbidden(
            "diagnostic log queries require the local token",
        ));
    }
    let query = query::parse(raw.as_deref(), chrono::Utc::now()).map_err(ApiError::bad_request)?;
    if query.engine_only() {
        return Err(ApiError::bad_request(
            "the gateway serves only gateway and client logs",
        ));
    }

    let allow_client = query.includes(Source::Client) && state.allows_client_diagnostics();
    let client_status = || QueryResult::unavailable(Source::Client, SourceStatus::TeamGateway);
    let result = if !allow_client && !query.includes(Source::Gateway) {
        query::merge(&query, [client_status()])
    } else if let Ok(permit) = SCANS.try_acquire() {
        let gateway_data = state.app_data().clone();
        let has_desktop_client = state.has_desktop_client();
        let filter = query.clone();
        let (gateway, client) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let gateway = filter.includes(Source::Gateway).then(|| {
                query::run_source(
                    &lucidos_gateway_base::diagnostic_log::dir_for(&gateway_data),
                    &filter,
                    Source::Gateway,
                )
            });
            let client = allow_client.then(|| {
                lucidos_gateway_base::diagnostic_log::query_client(
                    &filter,
                    &gateway_data,
                    has_desktop_client,
                )
            });
            (gateway, client)
        })
        .await
        .map_err(|_| ApiError::internal("diagnostic log scan failed"))?;
        let client = query.includes(Source::Client).then(|| {
            client
                .filter(|_| state.allows_client_diagnostics())
                .unwrap_or_else(client_status)
        });
        query::merge(&query, gateway.into_iter().chain(client))
    } else {
        query::merge(
            &query,
            query.machine_sources().map(|source| {
                if source == Source::Client && !allow_client {
                    client_status()
                } else {
                    QueryResult::unavailable(source, SourceStatus::Busy)
                }
            }),
        )
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

/// The routes the control hop shares with this gateway's own picker: restore
/// and the workspace lifecycle (ADR 0811).
fn shared_routes() -> Router<GatewayState> {
    Router::new()
        // Restore a backup into a new workspace: stage the archive as a
        // resumable tus upload, then commit it by naming the session (ADR 0810).
        // A chunk streams to disk, so no body limit applies to it.
        .route("/restore-uploads", post(crate::restore_upload::create))
        .route(
            "/restore-uploads/:id",
            head(crate::restore_upload::head)
                .patch(crate::restore_upload::patch)
                .delete(crate::restore_upload::delete),
        )
        .route("/workspaces/restore", post(restore))
        .route("/restore-status", get(restore_status).delete(clear_restore))
        .route("/workspaces/:id/start", post(start))
        .route("/workspaces/:id/stop", post(stop))
}

/// The control hop's allow-list, nested on B behind its control grant (ADR
/// 0811). A workspace row takes the gateway-protocol shape, so no directory
/// or port leaves this machine.
pub fn hop_routes() -> Router<GatewayState> {
    shared_routes().route(
        "/workspaces",
        get(crate::gateway_protocol::list_workspaces).post(create_listed),
    )
}

/// The admin hop's share of this router: the gateway's own status, updates
/// and network settings, as the Settings Gateway group shows them (design
/// decision 3). No workspace route: those are the control hop's.
pub fn admin_hop_routes() -> Router<GatewayState> {
    Router::new()
        // Gateway self-update: is a rebuilt binary waiting, and adopt it (re-exec).
        .route("/gateway/status", get(gateway_status))
        .route("/gateway/reload", post(gateway_reload))
        // Ask the release check to poll now (ADR 0108). Kept off
        // `/gateway/status`, which the picker hits every 2s and which must
        // never wait on an outbound request.
        .route("/gateway/check-updates", post(gateway_check_updates))
        // Write the machine-global release-check preference. The matching READ
        // is the `release_check` field on `/gateway/status`, so there is one
        // place the frontend gets the whole answer.
        .route("/release-check", put(set_release_check_config))
        // Every Lucidos install on this machine. Kept off `/gateway/status`,
        // because this one walks directories.
        .route("/installs", get(list_installs))
        // The machine-global gateway bind. The picker's Network access control
        // writes ~/.lucidos/network.toml here.
        .route(
            "/network-config",
            get(network_config).put(set_network_config),
        )
        // The external address (ADR 0550), stored in that same file. A save
        // probes the address, and only "another gateway answered" refuses it.
        .route(
            "/external-address",
            get(external_address).put(set_external_address),
        )
        // Which engine build each workspace runs, and adopt the newest on the
        // running ones (ADR 0824). Stopped workspaces are never started.
        .route("/engine-builds", get(engine_builds))
        .route("/engine-builds/switch-running", post(switch_running_builds))
        // What the gateway serves over HTTPS, and why not when it does not.
        .route("/tls", get(tls_status))
        // This machine's tailnet name and verified `tailscale serve` origin.
        .route(
            "/tailnet-status",
            get(crate::tailnet_status::tailnet_status),
        )
}

pub fn router() -> Router<GatewayState> {
    shared_routes()
        .merge(admin_hop_routes())
        .route("/workspaces", get(list).post(create))
        .route("/workspace-order", put(set_workspace_order))
        .route("/cleanup", get(cleanup_review))
        .route("/workspace-delete-batches", post(freeze_workspace_deletion))
        .route("/cleanup/batches", post(freeze_cleanup))
        .route("/cleanup/batches/:id/confirm", post(confirm_cleanup))
        .route("/trash", get(trash_list))
        .route("/trash/empty-batches", post(freeze_empty_trash))
        .route(
            "/trash/empty-batches/:id/confirm",
            post(confirm_empty_trash),
        )
        .route("/trash/:id/restore", post(trash_restore))
        .route("/trash/:id/abandon-staging", post(trash_abandon_staging))
        .route("/trash/:id/finish-delete", post(trash_finish_delete))
        // Register a directory that already exists, without provisioning or
        // starting anything. `create`'s sibling for a tree somebody else owns.
        .route("/workspaces/adopt", post(adopt))
        // The unread total across running workspaces. The desktop dock badge
        // reads it on its nudge and its periodic tick. That local read sums
        // what each row subscription holds. A device's own total asks engines.
        .route("/unread-total", get(unread_total))
        .route(
            crate::badge_events::BADGE_EVENTS_PATH,
            get(crate::badge_events::client_stream),
        )
        .route("/diagnostic-log", get(diagnostic_log_query))
        // The update relay (ADR 0338). The desktop client beats here, and a
        // session that cannot install asks it to.
        .route("/desktop-client/heartbeat", post(desktop_client_heartbeat))
        .route(
            "/desktop-client/restart-intent",
            post(desktop_restart_intent),
        )
        .route("/update-relay", post(request_update_relay))
        // An engine pushed to `origin`, so the remote gateways follow now.
        .route(
            crate::nudge::MAIN_LANDED_PATH,
            post(crate::nudge::main_landed),
        )
        // Does this gateway hold a pairing? Its engines land origin-first only
        // while it does.
        .route(
            crate::nudge::GATEWAY_PAIRINGS_PATH,
            get(crate::nudge::gateway_pairings),
        )
        // Is Lucidos slow, and why (ADRs 0274, 0283)? The cached answer only,
        // since every workspace window polls it.
        .route("/slowness", get(slowness_status))
        // Where one named workspace lives when THIS gateway does not serve it.
        // A lookup, never a listing: see `crate::peers`.
        .route("/workspace-location", get(workspace_location))
        .route("/workspaces/:id/snapshot-restore", post(snapshot_restore))
        .route(
            "/workspaces/:id/snapshot-restore-caller",
            post(snapshot_restore_caller),
        )
        .route(
            "/workspaces/:id/snapshot-restore-status",
            get(snapshot_restore_status),
        )
        .route("/workspaces/:id/rename", post(rename))
        .route("/workspaces/:id/restart", post(restart))
        .route("/workspaces/:id/relocation", post(retry_relocation))
        .route("/workspaces/:id/autostart", post(set_autostart))
        // A booting engine reports its current phase here (best-effort) so the
        // boot splash can narrate the wait. Called by the engine during its own
        // startup, before its HTTP server is up — see the engine's
        // `report_boot_phase`.
        .route("/workspaces/:id/boot-phase", post(set_boot_phase))
        // ...and reports here when that startup DIES in a way no retry can fix
        // (chiefly a database migrated by a newer Lucidos). Unlike the phase
        // report this one is awaited by the engine, because the process exits
        // immediately after — see the engine's `boot_failure`.
        .route("/workspaces/:id/boot-failure", post(set_boot_failure))
        .route("/workspaces/:id", delete(delete_workspace))
        // The workspace broker: an engine acting for one of its agent threads.
        .nest("/broker", crate::broker::router())
        // Request-level authorization for the whole destructive control plane.
        .layer(middleware::from_fn(control_authz))
}

#[derive(Deserialize)]
struct FreezeCleanupBody {
    members: Vec<lucidos_gateway_storage::cleanup_actions::Selection>,
}
#[derive(Deserialize)]
struct ConfirmCleanupBody {
    confirm: String,
}
fn cleanup_device(
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: &HeaderMap,
) -> Result<auth::AuthenticatedDevice, ApiError> {
    paired_owner_device(device, headers, "cleanup requires a paired device")
}

fn paired_owner_device(
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: &HeaderMap,
    why: &'static str,
) -> Result<auth::AuthenticatedDevice, ApiError> {
    match device {
        Some(Extension(device)) if !headers.contains_key(auth::HEADER_AGENT_ORIGIN_TOKEN) => {
            Ok(device)
        }
        _ => Err(ApiError::forbidden(why)),
    }
}

async fn freeze_cleanup(
    State(state): State<GatewayState>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
    Json(body): Json<FreezeCleanupBody>,
) -> Result<Json<lucidos_gateway_storage::cleanup_actions::Batch>, ApiError> {
    cleanup_device(device, &headers)?;
    tokio::task::spawn_blocking(move || state.freeze_cleanup(body.members))
        .await
        .map_err(|e| ApiError::conflict(format!("cleanup freeze failed: {e}")))?
        .map(|batch| Json(batch.public()))
}
#[derive(Deserialize)]
struct FreezeWorkspaceDeletionBody {
    workspaces: Vec<String>,
}

async fn freeze_workspace_deletion(
    State(state): State<GatewayState>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
    Json(body): Json<FreezeWorkspaceDeletionBody>,
) -> Result<Json<lucidos_gateway_storage::cleanup_actions::WorkspaceDeletionBatch>, ApiError> {
    cleanup_device(device, &headers)?;
    state
        .freeze_workspace_deletion(body.workspaces)
        .await
        .map(Json)
}

async fn confirm_cleanup(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
    Json(body): Json<ConfirmCleanupBody>,
) -> Result<crate::control_jobs::JobOutcome, ApiError> {
    let actor = cleanup_device(device, &headers)?;
    let key = format!("cleanup-confirm:{id}:{}", body.confirm);
    let job = state.clone();
    Ok(state
        .run_control_job(key, move || async move {
            let batch = job.confirm_cleanup(&id, &body.confirm, &actor.id).await?;
            job_json(batch.public())
        })
        .await)
}

fn job_json(body: impl Serialize) -> Result<crate::control_jobs::JobBody, ApiError> {
    serde_json::to_value(body)
        .map(Some)
        .map_err(|e| ApiError::internal(e.to_string()))
}

async fn cleanup_review(
    State(state): State<GatewayState>,
) -> Json<lucidos_gateway_storage::cleanup::Review> {
    Json(state.cleanup_review())
}

async fn trash_list(
    State(state): State<GatewayState>,
) -> Result<Json<Vec<lucidos_gateway_storage::trash::Listing>>, ApiError> {
    state.list_trash().await.map(Json)
}

async fn trash_restore(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
) -> Result<crate::control_jobs::JobOutcome, ApiError> {
    cleanup_device(device, &headers)?;
    let job = state.clone();
    Ok(state
        .run_control_job(format!("trash-restore:{id}"), move || async move {
            job.restore_trash(&id).await.map(|()| None)
        })
        .await)
}

async fn trash_finish_delete(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
) -> Result<crate::control_jobs::JobOutcome, ApiError> {
    let actor = cleanup_device(device, &headers)?;
    let job = state.clone();
    Ok(state
        .run_control_job(format!("trash-finish-delete:{id}"), move || async move {
            job.finish_trash_delete(&id, &actor.id).await.map(|()| None)
        })
        .await)
}

async fn trash_abandon_staging(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    cleanup_device(device, &headers)?;
    state.rotate_trash_restore(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn freeze_empty_trash(
    State(state): State<GatewayState>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
) -> Result<Json<lucidos_gateway_storage::trash_actions::EmptyBatch>, ApiError> {
    cleanup_device(device, &headers)?;
    state.freeze_empty_trash().await.map(Json)
}

async fn confirm_empty_trash(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
    Json(body): Json<ConfirmCleanupBody>,
) -> Result<crate::control_jobs::JobOutcome, ApiError> {
    cleanup_device(device, &headers)?;
    let key = format!("empty-trash-confirm:{id}:{}", body.confirm);
    let job = state.clone();
    Ok(state
        .run_control_job(key, move || async move {
            job_json(job.confirm_empty_trash(&id, &body.confirm).await?)
        })
        .await)
}

// ── Control-plane CSRF defense ─────────────────────────────────────────────
//
// This is a CSRF gate, NOT an authenticator. Browser metadata is a CSRF signal,
// and the absence of it proves nothing about a caller: any curl can omit every
// header. Read this module as answering one question only: *which document sent
// this request*.
//
// WHO the caller is was already decided, upstream, by
// [`crate::auth_api::enforce`] (ADR 0094). It wraps the entire gateway router,
// so a control request arrives here only after it presented the machine-local
// token or a paired device's credential. `auth_api::is_public_path` is the whole
// exemption list, and no control route is on it. That is why the header-less
// arm below allows: not because such a caller is trusted, but because it has
// already proved a credential.
//
// The bind is not what protects this plane, and never should be read as doing
// so. The default IS loopback, but `~/.lucidos/network.toml` and
// `LUCIDOS_GATEWAY_BIND_ALL` both open it, and remote access is a shipped
// feature. A gateway on a tailnet address refuses an uncredentialed control
// request exactly as a loopback one does, which
// `an_uncredentialed_control_request_is_refused` pins against the real router.
//
// What this gate adds on top. App UIs are served at `/<slug>/app/<id>/`, and a
// document opened there runs with whatever credential the browser holds.
// Without this, its JS could
// `fetch('/~/api/v1/control/workspaces/<slug>/stop', {method:'POST'})` and stop
// the workspace it runs in, carrying the user's own cookie. Three arms:
//
//   * Non-browser clients (the dev launcher / `stop.sh` curl, the engine→gateway
//     boot-phase report, the packaged smoke test) send NO fetch metadata. They
//     are not driving a document, so there is no CSRF to defend against, and
//     `enforce` has already authenticated them.
//   * Cross-site / cross-origin browser requests are rejected via the
//     forge-proof `Sec-Fetch-Site` + `Origin`/`Host` checks (a page cannot set
//     these via `fetch()`). This fully closes the classic CSRF vector.
//   * A same-origin browser request must carry a `Referer` naming the picker
//     (`/~/...`) or the workspace shell (`/<slug>/...`, no `app` segment). An
//     app document (`/<slug>/app/...`) is refused, and so is NO `Referer`:
//     page script can suppress the header, so its absence proves nothing.
//     `Sec-Fetch-Site: none` alone passes without one, as a user action.
//
// An app FRAME inside the shell is now an opaque origin (ADR 0227). The second
// arm catches it on the forge-proof headers alone, and the third never has to.
// What the third still carries is the app opened in its own TAB, a top-level
// document on this origin.
//
// RESIDUAL: such a tab can name a shell URL as its `referrer`, since the fetch
// option accepts same-origin URLs. So for it the Referer rule is strong
// defense-in-depth rather than an absolute boundary. ADR 0144 records why no
// same-origin signal can close that, and ADR 0014 the distinct-origin fix.
//
// A second RESIDUAL: Safari before 16.4 sends no `Sec-Fetch-*`, and no `Origin`
// on a same-origin GET. Such a GET with its Referer suppressed carries no
// browser metadata, so it reads as a CLI call and passes. Mutations still
// refuse, because they carry `Origin`.
//
// The auth plane's credentialed routes sit behind this same gate. They mint a
// pairing code and list and revoke devices, which is worse in an app's hands
// than stopping a workspace.

/// Axum middleware: reject a control-plane or auth-plane request that an app
/// document (or a cross-site page) originated. Allows non-browser clients and
/// same-origin picker / workspace-shell requests. See the module note above.
pub(crate) async fn control_authz(req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()));
    if control_request_allowed(req.headers(), host.as_deref()) {
        next.run(req).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "the gateway API is not reachable from app documents or cross-origin requests",
        )
            .into_response()
    }
}

/// Read a header as a trimmed, non-empty `&str`.
fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Pure authorization decision for a control-plane request (extracted so the
/// policy is exhaustively unit-tested). See the module note for the full model.
fn control_request_allowed(headers: &HeaderMap, host: Option<&str>) -> bool {
    let sec_fetch_site = header_str(headers, "sec-fetch-site");
    let origin = header_str(headers, "origin");
    let referer = header_str(headers, "referer");

    // Non-browser client (CLI launcher, engine→gateway report, curl): no fetch
    // metadata at all → allow. It is driving no document, so there is no CSRF
    // here to defend against, and `auth_api::enforce` already authenticated it.
    if sec_fetch_site.is_none() && origin.is_none() && referer.is_none() {
        return true;
    }

    // Browser-originated. Require same-origin (forge-proof: `fetch()` cannot set
    // `Sec-Fetch-*` or `Origin`). Reject cross-site / same-site.
    if let Some(site) = sec_fetch_site {
        if !matches!(site, "same-origin" | "none") {
            return false;
        }
    }
    // When Origin is present, its authority must match the request Host (covers
    // browsers without Sec-Fetch metadata; another CSRF guard).
    if let (Some(origin), Some(host)) = (origin, host) {
        if !origin_matches_host(origin, host) {
            return false;
        }
    }

    // No cross-site signal here, and only the Referer tells the shell from an
    // app tab. A browser request without one is unattributable and fails closed.
    // `none` is the exception: the user typed or bookmarked it, and no page
    // script can produce it.
    match referer {
        Some(referer) => !referer_is_app_iframe(referer),
        None => sec_fetch_site == Some("none"),
    }
}

/// Whether `origin` (e.g. `https://localhost:5251`) has the same authority as
/// the request `host` (e.g. `localhost:5251`). Compares the host:port only.
fn origin_matches_host(origin: &str, host: &str) -> bool {
    let origin_authority = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin)
        .trim_end_matches('/');
    origin_authority.eq_ignore_ascii_case(host)
}

/// Whether a `Referer` URL points at an app-iframe document. App UIs are served
/// at `/<slug>/app/<id>/…`, so the second path segment is `app`. The picker
/// (`/~/…`) and the workspace shell (`/<slug>/…`, no `app` segment) are not.
fn referer_is_app_iframe(referer: &str) -> bool {
    // Strip scheme://authority to get the path; tolerate a bare path too.
    let after_scheme = referer.split_once("://").map(|(_, r)| r).unwrap_or(referer);
    let path = match after_scheme.find('/') {
        // Referer had an authority — path starts at the first '/'.
        Some(idx) if referer.contains("://") => &after_scheme[idx..],
        // No authority (already a path) — use as-is.
        _ if referer.starts_with('/') => referer,
        _ => return false,
    };
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    let _slug = segments.next();
    matches!(segments.next(), Some("app"))
}

/// Reject a malformed workspace id (defense in depth — the path-segment lookup
/// already only matches registered slugs, but a clean 400 beats a 404 for a
/// non-slug input, and guards the trash-path construction in delete).
fn reject_invalid_id(id: &str) -> Result<(), ApiError> {
    if lucidos_gateway_base::registry::is_valid_id(id) {
        Ok(())
    } else {
        Err(ApiError::bad_request("invalid workspace id"))
    }
}

#[derive(Deserialize)]
struct CreateBody {
    name: String,
}

#[derive(Deserialize)]
struct AdoptBody {
    #[serde(flatten)]
    cleanup: lucidos_gateway_base::registry::CleanupRegistration,
    /// Absolute path to an existing directory. Its basename slugifies to the
    /// workspace address.
    dir: String,
    /// Display name. Absent leaves an existing entry's name alone, and names a
    /// new one after its directory.
    #[serde(default)]
    name: Option<String>,
    /// Absent means false for a NEW entry and unchanged for an existing one.
    /// The picker owns this toggle exactly as it owns the display name, so a
    /// re-adopt must not silently undo it.
    #[serde(default)]
    autostart: Option<bool>,
    /// The engine's loopback port, for a caller that allocates ports itself
    /// (the dev launcher). Absent lets the registry pick one for a new entry,
    /// and leaves an existing entry's port alone.
    #[serde(default)]
    port: Option<u16>,
}

#[derive(Deserialize)]
struct RenameBody {
    name: String,
}

#[derive(Deserialize)]
struct AutostartBody {
    enabled: bool,
}

#[derive(Deserialize)]
struct BootPhaseBody {
    /// Kebab-case phase name (see [`lucidos_gateway_base::boot_phase::BootPhase::from_wire`]).
    /// An unrecognized value is accepted and ignored (forward-compatible).
    phase: String,
}

#[derive(Deserialize)]
struct BootFailureBody {
    /// The engine's user-facing explanation of why this boot cannot succeed,
    /// rendered verbatim (HTML-escaped) on the splash. The gateway deliberately
    /// does not classify it — the engine is the only side that knows which
    /// migrations it carries.
    message: String,
}

#[derive(Deserialize, Default)]
struct DeleteBody {
    /// Mandatory typed confirmation of the current display name.
    #[serde(default)]
    confirm: Option<String>,
    #[serde(default)]
    owner_token: Option<String>,
}

async fn list(
    State(state): State<GatewayState>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
) -> Json<Value> {
    Json(json!({
        "workspaces": state.list_status_for_device(device.as_ref().map(|d| &d.0), true).await,
        "order": state.workspace_order().keys(),
    }))
}

#[derive(Deserialize)]
struct WorkspaceOrderBody {
    order: Vec<String>,
}

/// PUT /~/api/v1/control/workspace-order: replace the workspace order. Keys
/// for workspaces that no longer exist are kept: the list skips them.
async fn set_workspace_order(
    State(state): State<GatewayState>,
    Json(body): Json<WorkspaceOrderBody>,
) -> Result<StatusCode, ApiError> {
    let order =
        crate::workspace_order::WorkspaceOrder::new(body.order).map_err(ApiError::bad_request)?;
    state
        .workspace_order()
        .replace(order)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Default, Serialize, Deserialize)]
struct UnreadTotalQuery {
    #[serde(rename = "recipient-device-id")]
    recipient_device_id: Option<String>,
    #[serde(default)]
    relayed: bool,
}

/// Background callers can select a paired recipient. Browser callers can only
/// read their own inbox total; the desktop keeps its machine-wide aggregate.
async fn unread_total(
    State(state): State<GatewayState>,
    Query(query): Query<UnreadTotalQuery>,
    local: Option<Extension<auth::AuthenticatedLocalProcess>>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
) -> Result<Json<Value>, ApiError> {
    let recipient = if let Some(id) = query.recipient_device_id {
        if local.is_none() {
            return Err(ApiError::forbidden(
                "recipient selection requires a local process",
            ));
        }
        if query.relayed {
            let total = crate::badge_return::unread_total(&state, &id).await;
            return Ok(Json(json!({ "total": total })));
        }
        let Some(device) = paired_badge_device(&state, &id) else {
            return Ok(Json(json!({ "total": null })));
        };
        Some(device)
    } else if let Some(Extension(device)) = device {
        Some(device)
    } else if local.is_some() {
        return Ok(Json(json!({ "total": state.shared_unread_total().await })));
    } else {
        return Err(ApiError::forbidden("an authenticated reader is required"));
    };
    let total =
        unread_total_for_device(&state, recipient.as_ref(), REMOTE_UNREAD_TOTAL_TIMEOUT).await;
    Ok(Json(json!({ "total": total })))
}

pub(crate) fn paired_badge_device(
    state: &GatewayState,
    id: &str,
) -> Option<auth::AuthenticatedDevice> {
    state
        .paired_devices()
        .devices
        .into_iter()
        .find(|device| device.id == id)
        .map(|device| auth::AuthenticatedDevice {
            id: device.id,
            label: device.label,
        })
}

/// Bound peer lookups so slow or offline peers do not drop local unreads.
const REMOTE_UNREAD_TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(800);

/// One shared gateway total for a device: local healthy workspaces plus
/// reachable paired remote workspaces for that same device.
pub(crate) async fn unread_total_for_device(
    state: &GatewayState,
    device: Option<&auth::AuthenticatedDevice>,
    remote_timeout: std::time::Duration,
) -> Option<u64> {
    let (local_rows, remote_listings) =
        futures::future::join(state.list_status_for_device(device, false), async {
            if device.is_some() {
                crate::remote_workspaces::list_for_device_with_timeout(
                    state,
                    device,
                    remote_timeout.min(REMOTE_UNREAD_TOTAL_TIMEOUT),
                )
                .await
            } else {
                Vec::new()
            }
        })
        .await;
    let mut total = local_rows
        .iter()
        .filter(|row| row.health == crate::stack::Health::Healthy)
        .try_fold(0u64, |sum, row| sum.checked_add(row.unread_count?))?;
    for listing in remote_listings {
        if let crate::remote_workspaces::Listing::Reachable { workspaces } = listing.listing {
            for w in workspaces {
                if let Some(count) = w.unread_count {
                    total = total.checked_add(count)?;
                }
            }
        }
    }
    Some(total)
}

async fn create(
    State(state): State<GatewayState>,
    Json(body): Json<CreateBody>,
) -> Result<Json<Value>, ApiError> {
    let status = create_named(&state, &body).await?;
    Ok(Json(json!({ "workspace": status })))
}

/// [`create`] through the control hop, answering the gateway-protocol row.
async fn create_listed(
    State(state): State<GatewayState>,
    Json(body): Json<CreateBody>,
) -> Result<Json<Value>, ApiError> {
    let status = create_named(&state, &body).await?;
    let row = crate::gateway_protocol::ListedWorkspace::from(status);
    Ok(Json(json!({ "workspace": row })))
}

async fn create_named(
    state: &GatewayState,
    body: &CreateBody,
) -> Result<crate::stack::WorkspaceStatus, ApiError> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("workspace name must not be empty"));
    }
    // Picker "+ New": auto-start off by default; the user opens it now. Whether
    // it auto-starts on a future gateway boot is their per-workspace toggle.
    // A duplicate display name is a typed 409 the user can act on, not a 500.
    state.create_workspace(name).await
}

/// Register an existing directory as a workspace, and start nothing.
///
/// The response carries the registry entry, the allocated `port` included, so
/// the caller can boot its own engine there. The gateway adopts that engine on
/// its next supervise tick, and from then on the workspace is a regular one:
/// healthy in the picker, proxied, stoppable and restartable.
///
/// Deliberately NOT a `WorkspaceStatus` like [`create`]'s. That shape carries
/// `health`, and at this instant nothing is running yet, whatever the caller is
/// about to boot. Reporting health here would describe the gap rather than the
/// registration that worked.
async fn adopt(
    State(state): State<GatewayState>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    headers: HeaderMap,
    Json(body): Json<AdoptBody>,
) -> Result<Json<Value>, ApiError> {
    let device = device.is_some() && !headers.contains_key(auth::HEADER_AGENT_ORIGIN_TOKEN);
    let (ws, owner_token) = state
        .adopt_workspace_with_cleanup(
            std::path::Path::new(body.dir.trim()),
            body.name.as_deref(),
            body.autostart,
            body.port,
            &body.cleanup,
            device,
        )
        .await?;
    Ok(Json(json!({ "workspace": ws, "owner_token": owner_token })))
}

#[derive(Deserialize)]
struct RestoreBody {
    /// The id of a complete restore upload session.
    upload: String,
    key: String,
    /// Sent only when the name parsed from the archive collides or is absent.
    #[serde(default)]
    name: Option<String>,
}

/// Restore a staged backup archive into a NEW workspace. The archive arrived
/// through `/restore-uploads`; this commit names the session and carries the
/// key, which never touches disk. Answers `{id, name}` once the background
/// restore has started, and the picker polls `GET /restore-status`.
async fn restore(
    State(state): State<GatewayState>,
    Json(body): Json<RestoreBody>,
) -> Result<Json<Value>, ApiError> {
    if matches!(state.restore_status(), RestoreStatus::Running { .. }) {
        return Err(ApiError::conflict("A restore is already in progress"));
    }
    let key = body.key.trim().to_string();
    if key.is_empty() {
        return Err(ApiError::bad_request("missing backup key"));
    }
    let uploads = state.restore_uploads();
    let claim = uploads.claim_complete(&body.upload, crate::restore_upload::now_secs())?;
    let filename = claim.record().filename.clone();
    let (id, ws_name) = state
        .restore_workspace(&filename, key, body.name, || claim.take())
        .await?;
    lucidos_gateway_base::log_legacy!(
        "[Gateway] restore upload {} committed into '{id}'",
        body.upload
    );
    Ok(Json(json!({ "id": id, "name": ws_name })))
}

/// Current restore-flow state for the picker's poll (idle / running+phase /
/// completed / failed).
async fn restore_status(State(state): State<GatewayState>) -> Json<RestoreStatus> {
    Json(state.restore_status())
}

/// Gateway self-update status for the picker's reload control: this process's
/// build id, whether a newer gateway binary is on disk waiting to be adopted, and
/// whether this is a packaged build (the picker hides the dev-only self-reload
/// control when `packaged`).
///
/// It also carries `release_check`, the machine's answer to "is a newer Lucidos
/// PUBLISHED" (ADR 0108). That is the last known answer only: this route is
/// polled every 2s and must never wait on the origin. An older gateway omits
/// the field, and the frontend reads that as no offer.
async fn gateway_status(
    State(state): State<GatewayState>,
) -> ([(header::HeaderName, &'static str); 1], Json<Value>) {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "build_id": state.build_id(),
            "update_available": state.gateway_update_available().await,
            "packaged": state.packaged(),
            "release_check": state.release_check().snapshot(),
            "update_relay": state.update_relay().snapshot(std::time::Instant::now()),
        })),
    )
}

/// GET /~/api/v1/control/engine-builds: the newest engine build, and the one
/// each workspace runs.
async fn engine_builds(
    State(state): State<GatewayState>,
) -> Json<crate::engine_builds::EngineBuilds> {
    Json(crate::engine_builds::list(&state).await)
}

/// POST /~/api/v1/control/engine-builds/switch-running: restart every running
/// workspace that is behind, as its own Switch would. The caller's device
/// rides along, so in-flight coding threads resume as after a Switch.
async fn switch_running_builds(
    State(state): State<GatewayState>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    hop_caller: Option<Extension<HopCaller>>,
) -> Json<crate::engine_builds::SwitchOutcome> {
    let requested_by = requesting_device(device.as_deref(), hop_caller.as_deref());
    Json(crate::engine_builds::switch_all_running(&state, requested_by).await)
}

/// POST /~/api/v1/control/desktop-client/heartbeat: the desktop client says it
/// is running, and learns of a pending update request.
///
/// The machine-local token only. A paired device holds full control-plane
/// authority, but posing as the client would let it fake an attached client.
async fn desktop_client_heartbeat(
    State(state): State<GatewayState>,
    local: Option<Extension<auth::AuthenticatedLocalProcess>>,
    Json(beat): Json<lucidos_gateway_releases::update_relay::Heartbeat>,
) -> Result<Json<Value>, ApiError> {
    if local.is_none() {
        return Err(ApiError::forbidden(
            "only the desktop app on this machine can send a heartbeat",
        ));
    }
    let request = state
        .update_relay()
        .heartbeat(beat, std::time::Instant::now());
    Ok(Json(json!({ "request": request })))
}

#[derive(Deserialize)]
struct DesktopRestartIntent {
    devices: BTreeMap<String, String>,
}

/// Record a user-requested teardown before the desktop stops its service.
async fn desktop_restart_intent(
    State(state): State<GatewayState>,
    local: Option<Extension<auth::AuthenticatedLocalProcess>>,
    Json(intent): Json<DesktopRestartIntent>,
) -> Result<Json<Value>, ApiError> {
    if local.is_none() {
        return Err(ApiError::forbidden(
            "only the desktop app on this machine can announce a service restart",
        ));
    }
    let announced = state.announce_restart_intent(&intent.devices).await;
    Ok(Json(json!({ "announced": announced })))
}

#[derive(Default, Deserialize)]
struct UpdateRelayRequest {
    client_request_id: Option<String>,
}

/// POST /~/api/v1/control/update-relay: ask the desktop client to install the
/// newest published release. 200 with the ticket, or 409 saying why not.
///
/// Not 202, though the run is asynchronous: the frontend's control client
/// reads every 202 as bodyless, and the requester needs the ticket.
///
/// Any caller the control plane already admits may ask, a paired phone
/// included: it can already restart and delete workspaces (ADR 0338).
async fn request_update_relay(
    State(state): State<GatewayState>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    body: Bytes,
) -> Result<Json<lucidos_gateway_releases::update_relay::Ticket>, ApiError> {
    let payload: UpdateRelayRequest = if body.is_empty() {
        UpdateRelayRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| ApiError::bad_request("expected an update relay request object"))?
    };
    let ticket = state
        .update_relay()
        .request_refreshing(
            state.release_check(),
            std::time::Instant::now(),
            payload.client_request_id.as_deref(),
        )
        .await
        .map_err(|refusal| ApiError::conflict(refusal.message()))?;
    let by = device
        .as_deref()
        .map_or("a local process", |d| d.label.as_str());
    lucidos_gateway_base::log_legacy!(
        "[Gateway] desktop update {} to {} requested by {by}",
        ticket.id,
        ticket.version
    );
    Ok(Json(ticket))
}

/// GET /~/api/v1/control/slowness: the sampler's last answer. It never
/// samples here, so it answers at once however starved the machine is.
async fn slowness_status(
    State(state): State<GatewayState>,
) -> Json<lucidos_gateway_diagnostics::slowness::SlownessStatus> {
    Json(state.slowness().snapshot())
}

/// GET /~/api/v1/control/installs: every Lucidos install on this machine, and
/// which of them are configured for one port.
///
/// The answer is what Settings, System, Overview renders. It is also the only
/// way a headless install learns that a second one is shadowing it, having no
/// client to raise a dialog.
async fn list_installs(State(state): State<GatewayState>) -> Json<lucidos_installs::Inventory> {
    Json(state.install_inventory())
}

/// Query for [`workspace_location`]: the workspace name a thread link carried.
#[derive(Deserialize)]
struct WorkspaceLocationQuery {
    name: String,
}

/// Where a workspace this gateway does not serve lives, and how to reach it.
///
/// The shape the client acts on. It carries no scheme: every gateway follows
/// one scheme rule per address, so the client keeps the scheme it arrived on.
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
enum WorkspaceLocation {
    /// A peer gateway answered. This is the whole address the client needs.
    Reachable {
        install: String,
        gateway_port: u16,
        slug: String,
    },
    /// An install carries the workspace, and its gateway answered nothing.
    /// Reported rather than started: that launch agent is not ours to run.
    InstallNotRunning {
        install: String,
        gateway_port: u16,
        slug: String,
    },
    /// Several installs carry the name. Picking one would be a guess.
    Ambiguous { installs: Vec<String> },
}

/// GET /~/api/v1/control/workspace-location?name=…: locate a workspace that
/// belongs to another install on this machine.
///
/// This is what turns a cross-gateway thread link from a lie ("not available")
/// into a destination. The client navigates to the peer gateway's own origin;
/// nothing is proxied and no workspace data crosses. See `crate::peers`.
///
/// A name no other install carries is a 404, so the caller learns nothing about
/// a peer's other workspaces. The answer names exactly the one they asked for.
async fn workspace_location(
    State(state): State<GatewayState>,
    Query(query): Query<WorkspaceLocationQuery>,
) -> Result<Json<WorkspaceLocation>, ApiError> {
    let name = query.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("workspace name must not be empty"));
    }
    match peers::locate(&state.install_inventory(), state.gateway_port(), name) {
        peers::Located::Nowhere => Err(ApiError::not_found(format!(
            "no other Lucidos install on this machine serves a workspace called '{name}'"
        ))),
        peers::Located::Ambiguous(found) => Ok(Json(WorkspaceLocation::Ambiguous {
            installs: found.into_iter().map(|peer| peer.install).collect(),
        })),
        peers::Located::One(peer) => {
            let running =
                peers::answers_as_gateway(&peers::probe_client(), peer.gateway_port).await;
            Ok(Json(if running {
                WorkspaceLocation::Reachable {
                    install: peer.install,
                    gateway_port: peer.gateway_port,
                    slug: peer.slug,
                }
            } else {
                WorkspaceLocation::InstallNotRunning {
                    install: peer.install,
                    gateway_port: peer.gateway_port,
                    slug: peer.slug,
                }
            }))
        }
    }
}

/// Body for a release-check poll request. Absent means an ordinary refresh,
/// which the staleness gate may answer from the last known result.
#[derive(Deserialize, Default)]
struct CheckUpdatesBody {
    /// The Settings button, which asks for a poll now. Still floored at one a
    /// minute, so the button cannot be mashed into a burst.
    #[serde(default)]
    force: bool,
}

/// POST /~/api/v1/control/gateway/check-updates: poll if the answer is stale,
/// then return the fresh `release_check` object.
///
/// Concurrent callers coalesce inside the check, so N open windows asking at
/// once still produce one outbound request.
async fn gateway_check_updates(
    State(state): State<GatewayState>,
    body: Option<Json<CheckUpdatesBody>>,
) -> Json<Value> {
    let force = body.map(|Json(b)| b.force).unwrap_or_default();
    Json(state.release_check().refresh(force).await)
}

/// Body for the release-check preference write. Each field is optional, so a
/// body that names nothing settles on the stored value rather than erroring.
#[derive(Deserialize)]
struct ReleaseCheckBody {
    enabled: Option<bool>,
    /// A `latest.json` URL under the shared rule, or `""` for the default.
    update_address: Option<String>,
    channel: Option<String>,
    custom_upsert: Option<lucidos_gateway_releases::release_check::CustomSlot>,
    custom_remove: Option<String>,
}

/// PUT /~/api/v1/control/release-check: write `~/.lucidos/updates.toml` and
/// return the resulting state. The check re-reads the file on every tick, so a
/// change takes effect with no gateway restart.
async fn set_release_check_config(
    State(state): State<GatewayState>,
    Json(body): Json<ReleaseCheckBody>,
) -> Result<Json<Value>, ApiError> {
    let check = state.release_check();
    // The merge belongs to the writer, not here. It re-reads the file, so an
    // absent field settles on what is stored rather than on what this handler
    // last happened to see.
    if body.update_address.is_some()
        && (body.channel.is_some() || body.custom_upsert.is_some() || body.custom_remove.is_some())
    {
        return Err(ApiError::bad_request(
            "use channel fields or update_address, not both",
        ));
    }
    let result = if body.update_address.is_some() {
        check.update_config(body.enabled, body.update_address.as_deref())
    } else {
        check.update_channels(
            body.enabled,
            body.channel.as_deref(),
            body.custom_upsert.as_ref(),
            body.custom_remove.as_deref(),
        )
    };
    result.map_err(|e| match e {
        ConfigWriteError::InvalidAddress(msg) => ApiError::bad_request(msg),
        ConfigWriteError::Io(e) => ApiError::internal(e.to_string()),
    })?;
    Ok(Json(check.snapshot()))
}

/// Adopt the on-disk gateway binary by re-exec'ing this process onto it (same
/// PID, supervisor untouched, running engines re-adopted on boot). Returns 202
/// before the re-exec so the picker's request resolves; the gateway then briefly
/// drops while the new image binds, and the picker's poll reconnects.
async fn gateway_reload(State(state): State<GatewayState>) -> Result<StatusCode, ApiError> {
    state
        .reload_gateway(None)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::ACCEPTED)
}

/// Body for the machine-global network bind write.
#[derive(Deserialize)]
struct NetworkConfigBody {
    /// `loopback` | `all` | a literal IP. Validated server-side.
    gateway_bind: String,
}

/// GET /~/api/v1/control/network-config: the machine-global gateway bind
/// (from `~/.lucidos/network.toml`) plus a best-effort Tailscale `100.x` hint,
/// for the picker's Network access control.
async fn network_config() -> Json<Value> {
    let net = net_config::read_network_toml();
    Json(json!({
        "gateway_bind": net.gateway_bind.unwrap_or_else(|| "loopback".to_string()),
        "detected_tailscale_ip": net_config::detect_tailscale_ipv4().await,
    }))
}

/// PUT /~/api/v1/control/network-config — write the machine-global config.
/// Validated server-side (loopback / all / a parseable IP); takes effect only
/// after a gateway restart (a live socket cannot be re-bound).
async fn set_network_config(Json(body): Json<NetworkConfigBody>) -> Result<StatusCode, ApiError> {
    net_config::validate_bind_input(&body.gateway_bind).map_err(ApiError::bad_request)?;
    // Normalize keyword case so the stored value is canonical.
    let gateway_bind = match body.gateway_bind.trim().to_ascii_lowercase().as_str() {
        "loopback" => "loopback".to_string(),
        "all" => "all".to_string(),
        _ => body.gateway_bind.trim().to_string(),
    };
    // Only the bind changes, so the external addresses stored beside it stay.
    net_config::update_network_toml(|net| {
        net.gateway_bind = Some(gateway_bind);
    })
    .map_err(|e| ApiError::internal(format!("failed to write network.toml: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Body for the external address write.
#[derive(Deserialize)]
struct ExternalAddressBody {
    /// An origin, or `""` / `null` to clear it.
    external_address: Option<String>,
}

/// The external address in effect, for the Access page and the CLI. Every
/// field is read live, so a write shows at once.
fn external_address_json(
    state: &GatewayState,
    probe: Option<&crate::external_address::ProbeVerdict>,
) -> Value {
    let resolved = net_config::external_address(state.gateway_port());
    // A managed certificate covers its name, not an address. So an address
    // suggestion stays plain HTTP there, and its `308` lands on the name.
    let scheme =
        if state.certs().state().source == lucidos_gateway_tls::managed::TlsSource::Operator {
            net_config::SCHEME_HTTPS
        } else {
            net_config::SCHEME_HTTP
        };
    json!({
        "external_address": resolved.origin,
        "source": resolved.source,
        "locked": resolved.locked(),
        "env_var": net_config::EXTERNAL_ADDRESS_ENV,
        "suggestions": crate::external_address::suggestions(
            scheme,
            state.gateway_port(),
            state.bind_choice(),
        ),
        "probe": probe,
        // Where a tunnel or reverse proxy on this machine should point. Every
        // request there is public, so a typed pairing code is refused there.
        "public_port": state.public_port(),
    })
}

/// GET /~/api/v1/control/tls: the certificate source, its name and expiry, the
/// origin it serves, and the last error.
async fn tls_status(
    State(state): State<GatewayState>,
) -> Json<lucidos_gateway_tls::managed::TlsReport> {
    Json(state.certs().state().report(state.gateway_port()))
}

/// GET /~/api/v1/control/external-address: the address, who set it, and the
/// one-tap suggestions. `probe` is null, since only a save probes.
async fn external_address(State(state): State<GatewayState>) -> Json<Value> {
    Json(external_address_json(&state, None))
}

/// PUT /~/api/v1/control/external-address: set or clear this gateway's.
///
/// Refused when the environment variable owns it (409), when it is not an
/// origin (400), or when another gateway answers there (409). Otherwise saved,
/// and the answer carries the probe verdict for the caller to show.
async fn set_external_address(
    State(state): State<GatewayState>,
    Json(body): Json<ExternalAddressBody>,
) -> Result<Json<Value>, ApiError> {
    let port = state.gateway_port();
    if net_config::external_address(port).locked() {
        return Err(ApiError::conflict(format!(
            "{} sets the external address, so it cannot be changed here",
            net_config::EXTERNAL_ADDRESS_ENV
        )));
    }
    let requested = body.external_address.unwrap_or_default();
    let (origin, probe) = if requested.trim().is_empty() {
        (None, None)
    } else {
        let origin =
            net_config::valid_external_address(&requested).map_err(ApiError::bad_request)?;
        let verdict = crate::external_address::probe(&origin).await;
        lucidos_gateway_base::log_legacy!(
            "[NetConfig] external address probe: {}",
            crate::external_address::describe(&origin, &verdict)
        );
        if verdict.refuses() {
            return Err(ApiError::conflict(format!(
                "{origin} reaches a different Lucidos gateway, so a pairing code from this \
                 one would not work there. Check the host and port"
            )));
        }
        (Some(origin), Some(verdict))
    };
    // Only this gateway's entry changes: another gateway on this machine keeps
    // its own.
    net_config::update_network_toml(|net| {
        match origin {
            Some(origin) => net.external_addresses.insert(port, origin),
            None => net.external_addresses.remove(&port),
        };
    })
    .map_err(|e| ApiError::internal(format!("failed to write network.toml: {e}")))?;
    Ok(Json(external_address_json(&state, probe.as_ref())))
}

#[derive(Deserialize)]
struct RestoreDismissal {
    result_id: Option<String>,
}

/// Dismiss a matching terminal result. 409 while a restore is running.
async fn clear_restore(
    State(state): State<GatewayState>,
    Query(dismissal): Query<RestoreDismissal>,
) -> Result<StatusCode, ApiError> {
    let result_id = dismissal
        .result_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("Update the picker to dismiss this restore result.")
        })?;
    state.clear_restore_status(result_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rename(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    Json(body): Json<RenameBody>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id).map_err(ApiError::unchanged)?;
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("workspace name must not be empty").unchanged());
    }
    state.rename_workspace(&id, name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The device the caller is on, as `enforce` AUTHENTICATED it, or a hop
/// caller's device as `require_grant` verified it from the signed claim.
/// Absent for every non-browser client (the dev launcher, `stop.sh`, the
/// packaged smoke test), which is what keeps those teardowns unattributed.
///
/// Read from the request extension, never from the inbound header, for the same
/// reason [`crate::proxy`] re-injects rather than forwards. This value reaches
/// the engine's restart-intent endpoint, where it is the device-actor half of
/// `switch_was_user_initiated`. A client-chosen one would let any paired caller
/// attribute a restart, and the auto-resume it authorizes, to any device it
/// cared to name.
fn requesting_device<'a>(
    device: Option<&'a auth::AuthenticatedDevice>,
    hop_caller: Option<&'a HopCaller>,
) -> Option<&'a str> {
    device
        .map(|d| d.id.as_str())
        .or(hop_caller.map(|c| c.device_id.as_str()))
}

async fn restart(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id)?;
    let received_at_ms = chrono::Utc::now().timestamp_millis();
    state
        .restart_workspace(&id, requesting_device(device.as_deref(), None))
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let accepted_at_ms = chrono::Utc::now().timestamp_millis();
    state.note_restart_accepted(&id, accepted_at_ms);
    lucidos_gateway_base::log_legacy!(
        "[Gateway] restart of '{id}' returning 202 (request {received_at_ms}, accepted {accepted_at_ms})"
    );
    Ok(StatusCode::ACCEPTED)
}

/// Run a stopped legacy workspace's move again, for the app's "Retry move".
async fn retry_relocation(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id)?;
    state.retry_workspace_relocation(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Start a registered workspace that is not running. The window of a stopped
/// workspace calls this from its Start button.
///
/// 202 whether the workspace starts or already runs, 404 for a slug this gateway
/// does not know. Never respawns a running engine. See
/// [`GatewayState::start_workspace`].
async fn start(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id).map_err(ApiError::unchanged)?;
    state.start_workspace(&id)?;
    Ok(StatusCode::ACCEPTED)
}

/// Stop a workspace's engine but keep its registry entry (it stays listed in the
/// picker as stopped). The dev `stop.sh` calls this so the shared gateway forgets
/// the stack and its supervisor stops respawning the engine.
///
/// 202 for a workspace this gateway knows, running or not. 404 for one it does
/// not, which is how `stop.sh` tells the owning gateway from a peer on another
/// port. See [`GatewayState::stop_workspace`].
async fn stop(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    device: Option<Extension<auth::AuthenticatedDevice>>,
    hop_caller: Option<Extension<HopCaller>>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id).map_err(ApiError::unchanged)?;
    state
        .stop_workspace(
            &id,
            requesting_device(device.as_deref(), hop_caller.as_deref()),
        )
        .await?;
    Ok(StatusCode::ACCEPTED)
}

/// Accept best-effort boot telemetry for an open boot window. An unrecognized
/// phase or a report that arrives outside a boot window is a no-op.
async fn set_boot_phase(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    Json(body): Json<BootPhaseBody>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id)?;
    if let Some(phase) = lucidos_gateway_base::boot_phase::BootPhase::from_wire(&body.phase) {
        state.update_boot_phase(&id, phase);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Record a TERMINAL boot failure for `id`: the engine has determined this boot
/// cannot succeed and is exiting. Unlike [`set_boot_phase`] this is not telemetry
/// — it changes behavior. The gateway renders the message on the splash instead of
/// "Workspace starting…" and stops auto-respawning the engine, because the
/// canonical cause (a database migrated by a newer Lucidos) is not something a
/// restart can resolve.
///
/// An empty message is ignored rather than rendered as a blank splash. 204 on
/// success; 400 only for a malformed id, which the engine never sends.
async fn set_boot_failure(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    Json(body): Json<BootFailureBody>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id)?;
    let message = body.message.trim();
    if !message.is_empty() {
        // Always TERMINAL: the engine only reports what it has classified as
        // unfixable (its `boot_failure.rs` stays silent when in doubt, so the
        // supervisor keeps retrying). The gateway's own provisioning failures are
        // the ones that can be merely retrying.
        state.set_boot_failure(
            &id,
            lucidos_gateway_base::boot_failure::BootFailure::terminal(message),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Flip a workspace's auto-start flag (registry only; does not start/stop the
/// engine). Drives the picker's per-workspace auto-start toggle.
async fn set_autostart(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    Json(body): Json<AutostartBody>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id).map_err(ApiError::unchanged)?;
    state.set_autostart(&id, body.enabled).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_workspace(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Option<Json<DeleteBody>>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id)?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if headers.contains_key(auth::HEADER_AGENT_ORIGIN_TOKEN) {
        return Err(ApiError::forbidden("agents cannot delete workspaces"));
    }
    if body.owner_token.is_none() {
        return Err(ApiError::forbidden(
            "manual workspace deletion requires a frozen cleanup batch; direct deletion requires its harness owner token",
        ));
    }
    state
        .delete_workspace_authorized(&id, body.confirm.as_deref(), body.owner_token.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod authz_tests {
    use super::*;

    #[tokio::test]
    async fn workspace_delete_batches_require_a_device_without_agent_credentials() {
        use tower::ServiceExt as _;

        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let device = auth::AuthenticatedDevice {
            id: "device".into(),
            label: "Device".into(),
        };
        for (device, headers) in [
            (None, HeaderMap::new()),
            (
                Some(Extension(device)),
                headers(&[(auth::HEADER_AGENT_ORIGIN_TOKEN, "agent")]),
            ),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/workspace-delete-batches")
                .body(axum::body::Body::from(r#"{"workspaces":["sample"]}"#))
                .unwrap();
            *request.headers_mut() = headers;
            request
                .headers_mut()
                .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
            if let Some(Extension(device)) = device {
                request.extensions_mut().insert(device);
            }
            let response = router()
                .with_state(state.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        assert!(!state.app_data().join("cleanup-batches").exists());
    }

    #[tokio::test]
    async fn abandon_staging_requires_device_before_reading_or_writing_trash() {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        for caller in [
            HeaderMap::new(),
            headers(&[(auth::HEADER_AGENT_ORIGIN_TOKEN, "agent")]),
        ] {
            let result = trash_abandon_staging(
                State(state.clone()),
                Path("workspace-missing".into()),
                None,
                caller,
            )
            .await;
            assert_eq!(
                result.unwrap_err().into_response().status(),
                StatusCode::FORBIDDEN
            );
        }
        assert!(!temp.path().join("deleted").exists());
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    const HOST: &str = "localhost:5251";

    #[test]
    fn no_fetch_metadata_is_allowed() {
        // The dev launcher / stop.sh curl, the engine→gateway boot-phase report,
        // the packaged smoke test: no Origin/Sec-Fetch/Referer → allowed. This
        // function is the CSRF half only. Such a caller reached it because
        // `auth_api::enforce` authenticated it, which
        // `an_uncredentialed_control_request_is_refused` pins.
        assert!(control_request_allowed(&headers(&[]), Some(HOST)));
        assert!(control_request_allowed(
            &headers(&[("user-agent", "curl/8.0")]),
            Some(HOST)
        ));
    }

    #[test]
    fn picker_same_origin_request_is_allowed() {
        let h = headers(&[
            ("sec-fetch-site", "same-origin"),
            ("origin", "https://localhost:5251"),
            ("referer", "https://localhost:5251/~/"),
        ]);
        assert!(control_request_allowed(&h, Some(HOST)));
    }

    #[test]
    fn workspace_shell_request_is_allowed() {
        // The shell at /<slug>/ (e.g. the workspace switcher hitting gateway
        // status/reload) — no `app` segment → allowed.
        let h = headers(&[
            ("sec-fetch-site", "same-origin"),
            ("origin", "https://localhost:5251"),
            ("referer", "https://localhost:5251/dev/"),
        ]);
        assert!(control_request_allowed(&h, Some(HOST)));
    }

    #[test]
    fn app_iframe_request_is_rejected() {
        // The core finding: an app at /<slug>/app/<id>/ must not drive control.
        for referer in [
            "https://localhost:5251/dev/app/habit-tracker/",
            "https://localhost:5251/dev/app/habit-tracker/index.html",
            "https://localhost:5251/myws/app/demo-director/sub/page?x=1",
        ] {
            let h = headers(&[
                ("sec-fetch-site", "same-origin"),
                ("origin", "https://localhost:5251"),
                ("referer", referer),
            ]);
            assert!(
                !control_request_allowed(&h, Some(HOST)),
                "app-iframe referer must be rejected: {referer}"
            );
        }
    }

    #[test]
    fn a_browser_request_that_hides_its_referer_is_refused() {
        // An app tab's own `fetch` with `referrerPolicy: 'no-referrer'`. The
        // forge-proof headers read as the shell's, so the missing Referer is
        // the only tell, and it must refuse rather than pass.
        for pairs in [
            &[
                ("sec-fetch-site", "same-origin"),
                ("origin", "https://localhost:5251"),
            ][..],
            &[("sec-fetch-site", "same-origin")][..],
            &[("origin", "https://localhost:5251")][..],
        ] {
            assert!(
                !control_request_allowed(&headers(pairs), Some(HOST)),
                "a browser request with no Referer must be refused: {pairs:?}"
            );
        }
    }

    #[test]
    fn a_navigation_the_user_typed_is_allowed() {
        // `Sec-Fetch-Site: none` is a user action (the address bar, a
        // bookmark). No document sent it, and no page script can produce it.
        let h = headers(&[("sec-fetch-site", "none")]);
        assert!(control_request_allowed(&h, Some(HOST)));
    }

    #[test]
    fn cross_site_browser_request_is_rejected() {
        for site in ["cross-site", "same-site"] {
            let h = headers(&[
                ("sec-fetch-site", site),
                ("origin", "https://evil.example"),
                ("referer", "https://evil.example/"),
            ]);
            assert!(
                !control_request_allowed(&h, Some(HOST)),
                "Sec-Fetch-Site {site} must be rejected"
            );
        }
    }

    #[test]
    fn origin_host_mismatch_is_rejected() {
        // A browser without Sec-Fetch metadata but a foreign Origin → CSRF.
        let h = headers(&[("origin", "https://attacker.example")]);
        assert!(!control_request_allowed(&h, Some(HOST)));
    }

    #[test]
    fn origin_matches_host_compares_authority() {
        assert!(origin_matches_host(
            "https://localhost:5251",
            "localhost:5251"
        ));
        assert!(origin_matches_host(
            "http://Localhost:5251/",
            "localhost:5251"
        ));
        assert!(!origin_matches_host(
            "https://localhost:5252",
            "localhost:5251"
        ));
        assert!(!origin_matches_host(
            "https://evil.example",
            "localhost:5251"
        ));
    }

    #[test]
    fn referer_is_app_iframe_detects_app_segment_only() {
        assert!(referer_is_app_iframe("https://h/dev/app/x/"));
        assert!(referer_is_app_iframe(
            "https://h:5251/myws/app/demo/index.html?a=1"
        ));
        assert!(referer_is_app_iframe("/dev/app/x")); // bare path tolerated
                                                      // Not app-iframe documents:
        assert!(!referer_is_app_iframe("https://h/~/")); // picker
        assert!(!referer_is_app_iframe("https://h/dev/")); // workspace shell
        assert!(!referer_is_app_iframe("https://h/dev/api/v1/threads")); // shell API
        assert!(!referer_is_app_iframe("https://h/")); // root
        assert!(!referer_is_app_iframe("https://h/appworkspace/")); // slug literally "appworkspace"
    }

    #[test]
    fn requesting_device_names_only_an_authenticated_caller() {
        // The value reaches the engine's restart-intent route, where it is the
        // device-actor half of `switch_was_user_initiated`. It comes from the
        // extension `enforce` stamps, so a client cannot choose it.
        let device = auth::AuthenticatedDevice {
            id: "device-1".into(),
            label: "My iPhone".into(),
        };
        assert_eq!(requesting_device(Some(&device), None), Some("device-1"));
    }

    #[test]
    fn requesting_device_is_absent_for_a_caller_that_proved_no_device() {
        // The dev launcher, `stop.sh` and the packaged smoke test all land here.
        // Their teardowns stay unattributed rather than borrowing a name.
        assert_eq!(requesting_device(None, None), None);
    }

    #[test]
    fn requesting_device_names_a_hop_caller_by_its_namespaced_id() {
        // ADR 0824: a switch through the admin hop resumes coding threads too.
        let caller = HopCaller {
            device_id: "pairing-1:device-1".into(),
            device: "My iPhone".into(),
            gateway: "Gateway A".into(),
            diagnostic_owner: false,
        };
        assert_eq!(
            requesting_device(None, Some(&caller)),
            Some("pairing-1:device-1")
        );
    }

    // ── The plane behind the real router ────────────────────────────────────
    //
    // Everything above tests the CSRF half in isolation, which is what let a
    // false claim about the loopback bind survive three security reviews. These
    // drive `server::gateway_router`, so they answer the question a reviewer
    // actually asks: can a caller with no credential reach this plane?

    /// Every destructive route the plane exposes, as (method, path).
    ///
    /// Listed rather than derived, so adding a route to `router()` without
    /// adding it here is the only way to miss one. The refusal happens before
    /// routing, so a path that no longer exists still asserts the same 401.
    const DESTRUCTIVE_ROUTES: &[(&str, &str)] = &[
        ("GET", "/~/api/v1/control/workspaces"),
        ("POST", "/~/api/v1/control/workspaces"),
        ("POST", "/~/api/v1/control/workspaces/adopt"),
        ("POST", "/~/api/v1/control/workspaces/restore"),
        // Stages a backup archive on this machine's disk (ADR 0810).
        ("POST", "/~/api/v1/control/restore-uploads"),
        (
            "PATCH",
            "/~/api/v1/control/restore-uploads/00000000000000000000000000000000",
        ),
        (
            "DELETE",
            "/~/api/v1/control/restore-uploads/00000000000000000000000000000000",
        ),
        ("POST", "/~/api/v1/control/trash/workspace-test/restore"),
        (
            "POST",
            "/~/api/v1/control/trash/workspace-test/abandon-staging",
        ),
        ("POST", "/~/api/v1/control/workspaces/dev/snapshot-restore"),
        (
            "POST",
            "/~/api/v1/control/workspaces/dev/snapshot-restore-caller",
        ),
        (
            "GET",
            "/~/api/v1/control/workspaces/dev/snapshot-restore-status",
        ),
        ("POST", "/~/api/v1/control/workspaces/dev/start"),
        ("POST", "/~/api/v1/control/workspaces/dev/stop"),
        ("POST", "/~/api/v1/control/workspaces/dev/restart"),
        ("POST", "/~/api/v1/control/workspaces/dev/rename"),
        ("DELETE", "/~/api/v1/control/workspaces/dev"),
        // Rewrites the list every paired device draws.
        ("PUT", "/~/api/v1/control/workspace-order"),
        ("POST", "/~/api/v1/control/gateway/reload"),
        ("GET", "/~/api/v1/control/network-config"),
        ("PUT", "/~/api/v1/control/network-config"),
        // A read that names this machine's addresses, and a write that changes
        // where every pairing QR points.
        ("GET", "/~/api/v1/control/external-address"),
        ("PUT", "/~/api/v1/control/external-address"),
        // A read whose error can name this machine's tailnet and data path.
        ("GET", "/~/api/v1/control/tls"),
        // A read that names this machine's tailnet.
        ("GET", "/~/api/v1/control/tailnet-status"),
        // A read, and still behind the credential: it enumerates this user's
        // install paths, launch agents and data directories.
        ("GET", "/~/api/v1/control/installs"),
        // A read too, and it names another install's port and slug.
        ("GET", "/~/api/v1/control/workspace-location?name=dev"),
        // A read that names the apps this user runs.
        ("GET", "/~/api/v1/control/slowness"),
        // The update relay (ADR 0338). A fake heartbeat would fake a client.
        ("POST", "/~/api/v1/control/desktop-client/heartbeat"),
        ("POST", "/~/api/v1/control/desktop-client/restart-intent"),
        ("POST", "/~/api/v1/control/update-relay"),
    ];

    /// Every route that deletes a workspace or empties the trash, as (method,
    /// path, body). Each body passes the route's own parsing.
    const DELETION_ROUTES: &[(&str, &str, &str)] = &[
        ("DELETE", "/~/api/v1/control/workspaces/dev", "{}"),
        (
            "POST",
            "/~/api/v1/control/workspace-delete-batches",
            r#"{"workspaces":["dev"]}"#,
        ),
        (
            "POST",
            "/~/api/v1/control/cleanup/batches",
            r#"{"members":[]}"#,
        ),
        (
            "POST",
            "/~/api/v1/control/cleanup/batches/batch/confirm",
            r#"{"confirm":"x"}"#,
        ),
        ("POST", "/~/api/v1/control/trash/empty-batches", "{}"),
        (
            "POST",
            "/~/api/v1/control/trash/empty-batches/batch/confirm",
            r#"{"confirm":"x"}"#,
        ),
        (
            "POST",
            "/~/api/v1/control/trash/workspace-test/finish-delete",
            "{}",
        ),
        (
            "POST",
            "/~/api/v1/control/broker/workspaces/dev/delete",
            r#"{"caller":{"workspace_id":"dev","thread_id":"t"}}"#,
        ),
    ];

    async fn control_call(
        state: &crate::server::GatewayState,
        method: &str,
        path: &str,
        hdrs: &[(&str, &str)],
    ) -> StatusCode {
        control_call_with(state, method, path, hdrs, "").await
    }

    async fn control_call_with(
        state: &crate::server::GatewayState,
        method: &str,
        path: &str,
        hdrs: &[(&str, &str)],
        body: &'static str,
    ) -> StatusCode {
        use tower::ServiceExt as _;
        let mut builder = axum::extract::Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        for (k, v) in hdrs {
            builder = builder.header(*k, *v);
        }
        crate::server::gateway_router(state.clone())
            .oneshot(builder.body(axum::body::Body::from(body)).unwrap())
            .await
            .unwrap()
            .status()
    }

    /// An agent holds its origin token and never the local token, whose file
    /// the sandbox hides. Even with both it deletes nothing.
    #[tokio::test]
    async fn an_agent_can_delete_no_workspace_through_the_control_plane() {
        let state = crate::server::GatewayState::for_tests();
        let origin = (auth::HEADER_AGENT_ORIGIN_TOKEN, "agent");
        let local = (auth::HEADER_LOCAL_TOKEN, "test-local-token");
        for (method, path, body) in DELETION_ROUTES {
            for (headers, refusal) in [
                (&[][..], StatusCode::UNAUTHORIZED),
                (&[origin][..], StatusCode::UNAUTHORIZED),
                (&[origin, local][..], StatusCode::FORBIDDEN),
            ] {
                assert_eq!(
                    control_call_with(&state, method, path, headers, body).await,
                    refusal,
                    "{method} {path} with {headers:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn an_uncredentialed_control_request_is_refused() {
        // The reported attack: no Origin, no Referer, no Sec-Fetch-Site, which
        // `control_request_allowed` reads as a trusted non-browser client. It
        // never gets that far, because `auth_api::enforce` wraps the router.
        let state = crate::server::GatewayState::for_tests();
        for (method, path) in DESTRUCTIVE_ROUTES {
            assert_eq!(
                control_call(&state, method, path, &[]).await,
                StatusCode::UNAUTHORIZED,
                "{method} {path} must refuse a caller that proved nothing"
            );
        }
    }

    #[tokio::test]
    async fn the_bind_is_not_what_protects_the_control_plane() {
        // A gateway on a tailnet address answers exactly as a loopback one
        // does. Auth here is bind-independent on purpose (ADR 0094): a
        // `tailscale serve` hop arrives with a loopback peer address, so
        // trusting the bind would trust the whole tailnet.
        let state = crate::server::GatewayState::for_tests();
        for host in ["127.0.0.1:5251", "100.64.0.1:5251", "[::1]:5251"] {
            assert_eq!(
                control_call(
                    &state,
                    "POST",
                    "/~/api/v1/control/workspaces/dev/stop",
                    &[("host", host)]
                )
                .await,
                StatusCode::UNAUTHORIZED,
                "a caller reaching us on {host} must still prove a credential"
            );
        }
    }

    #[tokio::test]
    async fn the_machine_local_token_reaches_the_control_plane() {
        // The other half of the contract. `stop.sh`, the dev launcher, the
        // engine's boot report and `lucidos` all authenticate this way. A gate
        // that refused them would break every local caller.
        //
        // A read, deliberately: an authenticated POST here would create or stop
        // something for real.
        let state = crate::server::GatewayState::for_tests();
        let status = control_call(
            &state,
            "GET",
            "/~/api/v1/control/workspaces",
            &[(auth::HEADER_LOCAL_TOKEN, "test-local-token")],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_wrong_local_token_is_refused() {
        let state = crate::server::GatewayState::for_tests();
        for token in ["", "   ", "not-the-token"] {
            assert_eq!(
                control_call(
                    &state,
                    "GET",
                    "/~/api/v1/control/workspaces",
                    &[(auth::HEADER_LOCAL_TOKEN, token)]
                )
                .await,
                StatusCode::UNAUTHORIZED,
                "token {token:?} must not authenticate"
            );
        }
    }

    async fn put_workspace_order(state: &crate::server::GatewayState, body: Value) -> StatusCode {
        use tower::ServiceExt as _;
        crate::server::gateway_router(state.clone())
            .oneshot(
                axum::extract::Request::builder()
                    .method("PUT")
                    .uri("/~/api/v1/control/workspace-order")
                    .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    /// A gateway with its own order file: bare fixtures share one scratch dir.
    fn state_with_own_order() -> (tempfile::TempDir, crate::server::GatewayState) {
        let dir = tempfile::tempdir().unwrap();
        let state =
            crate::server::GatewayState::for_tests_with_static_dir(Some(dir.path().to_owned()));
        (dir, state)
    }

    #[tokio::test]
    async fn the_list_carries_an_empty_order_until_one_is_stored() {
        let (_dir, state) = state_with_own_order();
        let body = get_json(&state, "/~/api/v1/control/workspaces", true).await;
        assert_eq!(body["order"], json!([]));
    }

    #[tokio::test]
    async fn a_stored_order_rides_the_list() {
        let (_dir, state) = state_with_own_order();
        let order = json!(["notes", "home@cloud", "dev"]);
        assert_eq!(
            put_workspace_order(&state, json!({ "order": order })).await,
            StatusCode::NO_CONTENT
        );
        let body = get_json(&state, "/~/api/v1/control/workspaces", true).await;
        assert_eq!(body["order"], order);
    }

    #[tokio::test]
    async fn a_malformed_order_is_refused_and_the_stored_one_kept() {
        let (_dir, state) = state_with_own_order();
        put_workspace_order(&state, json!({ "order": ["dev"] })).await;
        let too_many: Vec<String> = (0..=crate::workspace_order::MAX_KEYS)
            .map(|i| format!("w{i}"))
            .collect();
        for (bad, status) in [
            (json!({ "order": ["../etc"] }), StatusCode::BAD_REQUEST),
            (json!({ "order": ["dev", "dev"] }), StatusCode::BAD_REQUEST),
            (json!({ "order": too_many }), StatusCode::BAD_REQUEST),
            (json!({ "order": [1, 2] }), StatusCode::UNPROCESSABLE_ENTITY),
            (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            assert_eq!(
                put_workspace_order(&state, bad.clone()).await,
                status,
                "{bad}"
            );
        }
        let body = get_json(&state, "/~/api/v1/control/workspaces", true).await;
        assert_eq!(body["order"], json!(["dev"]));
    }

    #[tokio::test]
    async fn an_external_address_that_is_not_a_reachable_origin_is_a_bad_request() {
        use tower::ServiceExt as _;
        for bad in [
            "https://lucidos.example.com/lucidos",
            "http://127.0.0.1:5252",
        ] {
            let state = crate::server::GatewayState::for_tests();
            let response = crate::server::gateway_router(state)
                .oneshot(
                    axum::extract::Request::builder()
                        .method("PUT")
                        .uri("/~/api/v1/control/external-address")
                        .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(axum::body::Body::from(
                            json!({ "external_address": bad }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            // Refused before the probe and before any write.
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    async fn get_json(state: &crate::server::GatewayState, path: &str, token: bool) -> Value {
        use tower::ServiceExt as _;
        let mut request = axum::extract::Request::builder().uri(path);
        if token {
            request = request.header(auth::HEADER_LOCAL_TOKEN, "test-local-token");
        }
        let response = crate::server::gateway_router(state.clone())
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn the_tls_read_says_why_there_is_no_https() {
        let state = crate::server::GatewayState::for_tests();
        state.certs().record(lucidos_gateway_tls::TlsState::none(
            "The tailnet issues none.",
        ));
        let body = get_json(&state, "/~/api/v1/control/tls", true).await;
        assert_eq!(body["source"], "none");
        assert_eq!(body["error"], "The tailnet issues none.");
        assert_eq!(body["https_origin"], Value::Null);
    }

    #[tokio::test]
    async fn health_publishes_the_https_origin_but_never_the_error() {
        let state = crate::server::GatewayState::for_tests();
        state
            .certs()
            .record(lucidos_gateway_tls::TlsState::none("a private reason"));
        let body = get_json(&state, crate::peers::GATEWAY_HEALTH_PATH, false).await;
        assert_eq!(body["tls"]["source"], "none");
        assert_eq!(body["tls"]["https_origin"], Value::Null);
        assert!(!body.to_string().contains("a private reason"));
    }

    #[tokio::test]
    async fn the_external_address_read_names_its_source_and_suggestions() {
        use tower::ServiceExt as _;
        let state = crate::server::GatewayState::for_tests();
        let response = crate::server::gateway_router(state)
            .oneshot(
                axum::extract::Request::builder()
                    .uri("/~/api/v1/control/external-address")
                    .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        for key in [
            "external_address",
            "source",
            "locked",
            "env_var",
            "suggestions",
            "probe",
            "public_port",
        ] {
            assert!(body.get(key).is_some(), "missing {key}: {body}");
        }
        assert!(body["suggestions"].is_array(), "{body}");
        assert!(body["probe"].is_null(), "a read never probes: {body}");
        assert!(
            body["public_port"].is_null(),
            "only a bound public listener is advertised: {body}"
        );
    }

    #[tokio::test]
    async fn a_refused_update_address_is_a_bad_request() {
        use tower::ServiceExt as _;
        let state = crate::server::GatewayState::for_tests();
        let response = crate::server::gateway_router(state)
            .oneshot(
                axum::extract::Request::builder()
                    .method("PUT")
                    .uri("/~/api/v1/control/release-check")
                    .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(
                        r#"{"update_address":"http://example.com/latest.json"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        // A 400, not the 500 a write without HOME would give: nothing was written.
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains(lucidos_update_channel::RULE), "{text}");
    }

    #[tokio::test]
    async fn slowness_answers_normal_before_the_first_sample() {
        use tower::ServiceExt as _;
        let state = crate::server::GatewayState::for_tests();
        let response = crate::server::gateway_router(state)
            .oneshot(
                axum::extract::Request::builder()
                    .uri("/~/api/v1/control/slowness")
                    .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json, json!({ "state": "normal" }));
    }

    #[tokio::test]
    async fn the_install_inventory_is_not_on_the_two_second_poll() {
        // The picker refetches `gateway/status` every two seconds. This scan
        // walks directories and reads a plist, so it lives on its own route and
        // is fetched when somebody opens Settings.
        let state = crate::server::GatewayState::for_tests();

        let (_, Json(status)) = gateway_status(State(state.clone())).await;
        assert!(
            status.get("installs").is_none(),
            "an install scan must never ride the picker's poll"
        );

        // Shape only. What this machine actually carries is not the subject:
        // `lucidos-installs` owns the enumeration, against fixture trees.
        let Json(inventory) = list_installs(State(state)).await;
        let body = serde_json::to_value(&inventory).unwrap();
        assert!(body["installs"].is_array());
        assert!(body["conflicts"].is_array());
    }

    #[tokio::test]
    async fn locating_a_workspace_nothing_carries_is_a_404() {
        // The name is deliberately one no registry on any machine holds, so
        // this asserts the route's own answer rather than the developer's
        // install set. What a real hit looks like is `peers`' subject, against
        // fixture trees.
        let state = crate::server::GatewayState::for_tests();
        let status = control_call(
            &state,
            "GET",
            "/~/api/v1/control/workspace-location?name=no-install-carries-this-name",
            &[(auth::HEADER_LOCAL_TOKEN, "test-local-token")],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn locating_a_blank_workspace_name_is_refused() {
        let state = crate::server::GatewayState::for_tests();
        for query in ["name=", "name=%20%20"] {
            assert_eq!(
                control_call(
                    &state,
                    "GET",
                    &format!("/~/api/v1/control/workspace-location?{query}"),
                    &[(auth::HEADER_LOCAL_TOKEN, "test-local-token")],
                )
                .await,
                StatusCode::BAD_REQUEST,
                "{query} names no workspace"
            );
        }
    }

    #[tokio::test]
    async fn an_app_iframe_holding_a_real_credential_is_still_refused() {
        // Both halves at once, which is the case neither half covers alone. The
        // caller authenticates, so `enforce` passes it, and `control_authz`
        // then refuses it for the document it came from.
        let state = crate::server::GatewayState::for_tests();
        for verb in ["start", "stop"] {
            let status = control_call(
                &state,
                "POST",
                &format!("/~/api/v1/control/workspaces/dev/{verb}"),
                &[
                    (auth::HEADER_LOCAL_TOKEN, "test-local-token"),
                    ("sec-fetch-site", "same-origin"),
                    ("referer", "https://localhost:5251/dev/app/habit-tracker/"),
                ],
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{verb}");
        }
    }

    #[tokio::test]
    async fn the_shell_holding_a_real_credential_reaches_the_control_plane() {
        // The shell's real request shape: same-origin, a matching Origin, and
        // the default Referer policy's full shell URL.
        let state = crate::server::GatewayState::for_tests();
        let status = control_call(
            &state,
            "GET",
            "/~/api/v1/control/restore-status",
            &[
                (auth::HEADER_LOCAL_TOKEN, "test-local-token"),
                ("host", "localhost:5251"),
                ("sec-fetch-site", "same-origin"),
                ("origin", "https://localhost:5251"),
                ("referer", "https://localhost:5251/dev/"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn an_app_tab_that_suppresses_its_referer_is_refused_with_a_real_credential() {
        // The same caller as above, minus its Referer. `enforce` passes it on
        // the credential, and the gate must still refuse it.
        let state = crate::server::GatewayState::for_tests();
        let status = control_call(
            &state,
            "POST",
            "/~/api/v1/control/workspaces/dev/stop",
            &[
                (auth::HEADER_LOCAL_TOKEN, "test-local-token"),
                ("host", "localhost:5251"),
                ("sec-fetch-site", "same-origin"),
                ("origin", "https://localhost:5251"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    // ── The update relay (ADR 0338) ─────────────────────────────────────────

    /// A state holding one paired phone, and the cookie that proves it.
    fn state_with_phone(dir: &std::path::Path) -> (crate::server::GatewayState, String) {
        let state = crate::server::GatewayState::for_tests_with_static_dir(Some(dir.to_path_buf()));
        state
            .seed_device_for_test(auth::PairedDevice {
                id: "device-1".into(),
                label: "My iPhone".into(),
                credential_digest: auth::digest("cred-phone"),
                paired_at: "2020-01-01T00:00:00Z".into(),
                last_seen_at: None,
            })
            .unwrap();
        let cookie = format!("{}=cred-phone", state.device_cookie_name());
        (state, cookie)
    }

    async fn relay_call(
        state: &crate::server::GatewayState,
        path: &str,
        hdrs: &[(&str, &str)],
        body: Value,
    ) -> (StatusCode, Value) {
        use tower::ServiceExt as _;
        let mut builder = Request::builder().method("POST").uri(path);
        for (k, v) in hdrs {
            builder = builder.header(*k, *v);
        }
        let body = if body.is_null() {
            axum::body::Body::empty()
        } else {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            axum::body::Body::from(body.to_string())
        };
        let response = crate::server::gateway_router(state.clone())
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    const HEARTBEAT: &str = "/~/api/v1/control/desktop-client/heartbeat";
    const DESKTOP_RESTART: &str = "/~/api/v1/control/desktop-client/restart-intent";
    const REQUEST: &str = "/~/api/v1/control/update-relay";

    #[tokio::test]
    async fn gateway_status_is_not_stored_by_caches() {
        use tower::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (state, cookie) = state_with_phone(dir.path());
        let response = crate::server::gateway_router(state)
            .oneshot(
                Request::builder()
                    .uri("/~/api/v1/control/gateway/status")
                    .header(header::COOKIE, cookie)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }

    #[tokio::test]
    async fn only_the_local_token_can_send_a_heartbeat() {
        let dir = tempfile::tempdir().unwrap();
        let (state, cookie) = state_with_phone(dir.path());
        let beat = json!({ "version": "1.0.0" });

        let (status, _) = relay_call(&state, HEARTBEAT, &[("cookie", &cookie)], beat.clone()).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "a phone must not pose as the client"
        );
        assert_eq!(
            state.update_relay().snapshot(std::time::Instant::now())["client"],
            Value::Null
        );

        let local = [(auth::HEADER_LOCAL_TOKEN, "test-local-token")];
        let (status, body) = relay_call(&state, HEARTBEAT, &local, beat).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "request": null }));
        assert_eq!(
            state.update_relay().snapshot(std::time::Instant::now())["client"]["version"],
            "1.0.0"
        );
    }

    #[tokio::test]
    async fn only_a_local_process_can_announce_desktop_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (state, cookie) = state_with_phone(dir.path());
        let payload = json!({ "devices": {} });
        let local = [(auth::HEADER_LOCAL_TOKEN, "test-local-token")];

        for (headers, expected) in [
            (&[][..], StatusCode::UNAUTHORIZED),
            (&[("cookie", cookie.as_str())][..], StatusCode::FORBIDDEN),
            (&local[..], StatusCode::OK),
        ] {
            let (status, body) =
                relay_call(&state, DESKTOP_RESTART, headers, payload.clone()).await;
            assert_eq!(status, expected);
            if status == StatusCode::OK {
                assert_eq!(body, json!({ "announced": 0 }));
            }
        }
    }

    #[tokio::test]
    async fn desktop_restart_delivers_only_resolvable_stamped_device_claims() {
        use lucidos_gateway_base::engine_hop::test_engine;
        use lucidos_gateway_stamp::{Claim, StampKey, HEADER_GATEWAY_STAMP};

        let dir = test_engine::scratch();
        let (state, _) = state_with_phone(dir.path());
        let mut verifiers = Vec::new();
        for (slug, expected_device) in [("dev", "desktop-local"), ("other", "device-1")] {
            let workspace = dir.path().join(slug);
            std::fs::create_dir(&workspace).unwrap();
            state
                .install_notification_stack_named_for_test(slug, &workspace)
                .await;
            state.set_stamp_key_for_test(slug, StampKey::generate().unwrap());
            let key = state.stamp_key(slug).unwrap();
            let listener = test_engine::bind_for_workspace(&workspace);
            let app = Router::new().route(
                "/api/v1/internal/restart-intent",
                post(move |headers: HeaderMap| async move {
                    let device = headers[lucidos_gateway_base::auth::HEADER_DEVICE_ID]
                        .to_str()
                        .unwrap();
                    let stamp = headers[HEADER_GATEWAY_STAMP].to_str().unwrap();
                    assert_eq!(device, expected_device);
                    assert!(key.verify_now(
                        stamp,
                        Claim::Device {
                            workspace_id: slug,
                            device_id: device
                        }
                    ));
                    StatusCode::NO_CONTENT
                }),
            );
            verifiers.push(tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(
                        hyper_util::rt::TokioIo::new(stream),
                        hyper_util::service::TowerToHyperService::new(app),
                    )
                    .await;
            }));
        }

        let local = [(auth::HEADER_LOCAL_TOKEN, "test-local-token")];
        for (devices, expected) in [
            (json!({}), 0),
            (
                json!({"dev": "  ", "other": "unsafe\r\nid", "unused": "unregistered"}),
                0,
            ),
            (
                json!({"dev": " desktop-local ", "other": "unsafe\r\nid", "unused": "device-1"}),
                2,
            ),
        ] {
            let (status, body) = relay_call(
                &state,
                DESKTOP_RESTART,
                &local,
                json!({ "devices": devices }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body, json!({ "announced": expected }));
        }
        for task in verifiers {
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_paired_phone_needs_nothing_more_to_ask() {
        // The phone already holds full control-plane authority, so the request
        // reaches the relay. With no client attached, the relay says so.
        let dir = tempfile::tempdir().unwrap();
        let (state, cookie) = state_with_phone(dir.path());
        let headers = [
            ("cookie", cookie.as_str()),
            ("sec-fetch-site", "same-origin"),
            ("origin", "https://localhost:5251"),
            ("referer", "https://localhost:5251/dev/"),
            ("host", "localhost:5251"),
        ];
        for payload in [Value::Null, json!({ "client_request_id": "browser-1" })] {
            let (status, body) = relay_call(&state, REQUEST, &headers, payload).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(
                body["error"],
                "the desktop app is not running on this machine"
            );
        }
        let (status, _) =
            relay_call(&state, REQUEST, &headers, json!({ "client_request_id": 1 })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_cross_origin_page_cannot_ask_for_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let (state, cookie) = state_with_phone(dir.path());
        let (status, _) = relay_call(
            &state,
            REQUEST,
            &[
                ("cookie", &cookie),
                ("sec-fetch-site", "cross-site"),
                ("origin", "https://evil.example"),
                ("host", "localhost:5251"),
            ],
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

#[derive(serde::Deserialize)]
struct SnapshotRestoreRequest {
    restore_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotCallerRequest {
    origin_token: String,
    /// The workspace the restore lands in, sent by the target engine on the
    /// verify call. The approval names it again on the spend call.
    #[serde(default)]
    target_workspace_id: Option<String>,
    #[serde(default)]
    approval: Option<SnapshotApprovalTarget>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SnapshotApprovalTarget {
    target_workspace_id: String,
    snapshot_handle: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SnapshotCaller {
    workspace_id: String,
    // Opaque to the lightweight gateway; the target engine decodes its UUID.
    source_thread_id: String,
}

/// Verify source authority BEFORE the target publishes a restore journal.
/// Neither the shared local token nor a source workspace supplied in a body
/// proves which workspace spawned an agent. Route to that workspace's engine
/// and let its private MAC key answer instead. Never start a stopped source.
///
/// Two callers: a target engine holding the local token, and a sandboxed agent
/// admitted as an [`auth::AgentRestoreCaller`]. Neither stamp proves the source.
async fn snapshot_restore_caller(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    local: Option<Extension<auth::AuthenticatedLocalProcess>>,
    agent: Option<Extension<auth::AgentRestoreCaller>>,
    Json(request): Json<SnapshotCallerRequest>,
) -> Result<Json<SnapshotCaller>, ApiError> {
    reject_invalid_id(&id)?;
    let refuse = || ApiError::forbidden("snapshot_restore_caller_unverified");
    if (local.is_none() && agent.is_none())
        || request.origin_token.is_empty()
        || request.origin_token.len() > 4096
    {
        return Err(refuse());
    }
    // An agent restores only into a machine-made workspace (ADR 0671).
    let target = request
        .approval
        .as_ref()
        .map(|approval| &approval.target_workspace_id)
        .or(request.target_workspace_id.as_ref());
    if let Some(target) = target {
        if !lucidos_gateway_constants::is_valid_workspace_id(target) {
            return Err(refuse());
        }
        state
            .refuse_agent_unless_machine_made(target, "snapshot-restore into")
            .map_err(|_| ApiError::forbidden("snapshot_restore_target_protected"))?;
    }
    let engine = state.engine_address(&id).ok_or_else(refuse)?;
    let mut origin_token =
        axum::http::HeaderValue::from_str(&request.origin_token).map_err(|_| refuse())?;
    origin_token.set_sensitive(true);
    let (builder, body) = if let Some(approval) = request.approval {
        if approval.target_workspace_id == id
            || !lucidos_gateway_constants::is_valid_workspace_id(&approval.target_workspace_id)
            || approval.snapshot_handle.len() > 128
        {
            return Err(refuse());
        }
        (
            axum::http::Request::post("/api/v1/snapshots/restore-caller"),
            axum::body::Body::from(serde_json::to_vec(&approval).map_err(|_| refuse())?),
        )
    } else {
        (
            axum::http::Request::get("/api/v1/snapshots/restore-caller"),
            axum::body::Body::empty(),
        )
    };
    let request = builder
        .header(header::CONTENT_TYPE, "application/json")
        .header(auth::HEADER_AGENT_ORIGIN_TOKEN, origin_token)
        .body(body)
        .map_err(|_| refuse())?;
    let verify = async {
        let response = lucidos_gateway_base::engine_hop::send(
            &engine,
            request,
            lucidos_gateway_base::engine_hop::Credential::Local(state.local_token()),
        )
        .await
        .map_err(|_| refuse())?;
        if response.status() != StatusCode::OK {
            return Err(refuse());
        }
        let bytes = axum::body::to_bytes(axum::body::Body::new(response.into_body()), 4096)
            .await
            .map_err(|_| refuse())?;
        let caller: SnapshotCaller = serde_json::from_slice(&bytes).map_err(|_| refuse())?;
        if caller.workspace_id != id || caller.source_thread_id.is_empty() {
            return Err(refuse());
        }
        Ok(Json(caller))
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), verify)
        .await
        .map_err(|_| refuse())?
}

#[cfg(test)]
mod snapshot_caller_tests {
    use super::*;
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn approval_is_spent_at_the_source_with_both_exact_target_dimensions() {
        let dir = lucidos_gateway_base::engine_hop::test_engine::scratch();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = calls.clone();
        let app = Router::new().route(
            "/api/v1/snapshots/restore-caller",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let observed = observed.clone();
                async move {
                    assert_eq!(headers[auth::HEADER_LOCAL_TOKEN], "test-local-token");
                    assert_eq!(
                        headers[auth::HEADER_AGENT_ORIGIN_TOKEN],
                        "source-signed-token"
                    );
                    assert_eq!(
                        body,
                        json!({"target_workspace_id":"target", "snapshot_handle":"exact-handle"})
                    );
                    if observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 0 {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    Json(json!({"workspace_id":"source", "source_thread_id":"thread"}))
                        .into_response()
                }
            }),
        );
        let engine = lucidos_gateway_base::engine_hop::test_engine::serve(&dir, app);
        let state = GatewayState::for_tests();
        state.set_route_for_test("source", engine);
        let mut target = lucidos_gateway_base::registry::Workspace::gateway_provisioned(
            "target".into(),
            "Target".into(),
            9101,
        );
        target.cleanup.origin = lucidos_gateway_base::registry::WorkspaceOrigin::E2e;
        state.register_for_test(target);
        let call =
            |target: &str, local: bool| {
                let mut builder = Request::builder()
                    .method("POST")
                    .uri("/~/api/v1/control/workspaces/source/snapshot-restore-caller")
                    .header(header::CONTENT_TYPE, "application/json");
                if local {
                    builder = builder.header(auth::HEADER_LOCAL_TOKEN, "test-local-token");
                }
                let request = builder.body(axum::body::Body::from(json!({
                "origin_token":"source-signed-token",
                "approval":{"target_workspace_id":target,"snapshot_handle":"exact-handle"}
            }).to_string())).unwrap();
                crate::server::gateway_router(state.clone()).oneshot(request)
            };
        assert_eq!(
            call("target", false).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        for target in ["source", "../target", "database:target"] {
            assert_eq!(
                call(target, true).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(call("target", true).await.unwrap().status(), StatusCode::OK);
        assert_eq!(
            call("target", true).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// ADR 0671: an agent restores a snapshot only into a machine-made
    /// workspace, whether the target arrives on the verify or the spend call.
    #[tokio::test]
    async fn a_user_or_unknown_target_is_refused_before_the_source_is_asked() {
        let dir = lucidos_gateway_base::engine_hop::test_engine::scratch();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = calls.clone();
        let app = Router::new().route(
            "/api/v1/snapshots/restore-caller",
            get(move || {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Json(json!({"workspace_id":"source", "source_thread_id":"thread"})) }
            }),
        );
        let engine = lucidos_gateway_base::engine_hop::test_engine::serve(&dir, app);
        let state = GatewayState::for_tests();
        state.set_route_for_test("source", engine);
        for (id, origin) in [
            (
                "mine",
                lucidos_gateway_base::registry::WorkspaceOrigin::User,
            ),
            (
                "legacy",
                lucidos_gateway_base::registry::WorkspaceOrigin::Unknown,
            ),
        ] {
            let mut ws = lucidos_gateway_base::registry::Workspace::gateway_provisioned(
                id.into(),
                id.into(),
                9102,
            );
            ws.cleanup.origin = origin;
            state.register_for_test(ws);
        }
        for body in [
            json!({"origin_token":"t", "target_workspace_id":"mine"}),
            json!({"origin_token":"t", "target_workspace_id":"legacy"}),
            json!({"origin_token":"t",
                   "approval":{"target_workspace_id":"mine","snapshot_handle":"h"}}),
        ] {
            let request = Request::builder()
                .method("POST")
                .uri("/~/api/v1/control/workspaces/source/snapshot-restore-caller")
                .header(header::CONTENT_TYPE, "application/json")
                .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap();
            let response = crate::server::gateway_router(state.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{body}");
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&bytes).contains("snapshot_restore_target_protected"));
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    async fn verify(state: GatewayState, local: bool, token: &str) -> Response {
        let mut request = Request::builder()
            .method("POST")
            .uri("/~/api/v1/control/workspaces/source/snapshot-restore-caller")
            .header(header::CONTENT_TYPE, "application/json");
        if local {
            request = request.header(auth::HEADER_LOCAL_TOKEN, "test-local-token");
        }
        crate::server::gateway_router(state)
            .oneshot(
                request
                    .body(axum::body::Body::from(
                        json!({"origin_token":token}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn verifies_only_through_the_registered_source_socket() {
        let dir = lucidos_gateway_base::engine_hop::test_engine::scratch();
        let thread = "00000000-0000-4000-8000-000000000001";
        let app = Router::new().route(
            "/api/v1/snapshots/restore-caller",
            get(move |headers: HeaderMap| async move {
                assert_eq!(headers[auth::HEADER_LOCAL_TOKEN], "test-local-token");
                if headers
                    .get(auth::HEADER_AGENT_ORIGIN_TOKEN)
                    .and_then(|v| v.to_str().ok())
                    != Some("source-signed-token")
                {
                    return StatusCode::FORBIDDEN.into_response();
                }
                Json(json!({"workspace_id":"source", "source_thread_id": thread})).into_response()
            }),
        );
        let engine = lucidos_gateway_base::engine_hop::test_engine::serve(&dir, app);
        let state = GatewayState::for_tests();
        state.set_route_for_test("source", engine);
        assert_eq!(
            verify(state.clone(), false, "source-signed-token")
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            verify(state.clone(), true, "forged").await.status(),
            StatusCode::FORBIDDEN
        );
        let response = verify(state.clone(), true, "source-signed-token").await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value,
            json!({"workspace_id":"source", "source_thread_id": thread})
        );
        assert_eq!(
            verify(GatewayState::for_tests(), true, "source-signed-token")
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        for token in [String::new(), "x".repeat(4097), "bad\nheader".to_owned()] {
            assert_eq!(
                verify(state.clone(), true, &token).await.status(),
                StatusCode::FORBIDDEN
            );
        }
        state.set_route_for_test(
            "source",
            lucidos_gateway_base::engine_hop::test_engine::unreachable(&dir),
        );
        assert_eq!(
            verify(state, true, "source-signed-token").await.status(),
            StatusCode::FORBIDDEN
        );
    }

    fn peer(remote: &str, public_listener: bool) -> crate::pairing::Peer {
        crate::pairing::Peer {
            remote: remote.parse().unwrap(),
            local: "127.0.0.1:5252".parse().unwrap(),
            public_listener,
        }
    }

    /// A sandboxed agent holds no local token. It reaches exactly the three
    /// restore routes from loopback with its origin token, and nothing else.
    #[tokio::test]
    async fn an_agent_restore_caller_needs_loopback_an_origin_token_and_a_restore_route() {
        let (source_dir, target_dir) = (
            lucidos_gateway_base::engine_hop::test_engine::scratch(),
            lucidos_gateway_base::engine_hop::test_engine::scratch(),
        );
        let source = Router::new().route(
            "/api/v1/snapshots/restore-caller",
            get(|headers: HeaderMap| async move {
                if headers[auth::HEADER_AGENT_ORIGIN_TOKEN] != "source-signed-token" {
                    return StatusCode::FORBIDDEN.into_response();
                }
                Json(json!({"workspace_id":"source", "source_thread_id":"thread"})).into_response()
            }),
        );
        let target = Router::new().route(
            "/api/v1/snapshots/:handle/restore",
            post(|headers: HeaderMap| async move {
                assert_eq!(
                    headers[auth::HEADER_AGENT_ORIGIN_TOKEN],
                    "source-signed-token"
                );
                assert_eq!(headers["x-lucidos-caller-kind"], "local-process");
                StatusCode::ACCEPTED
            }),
        );
        let state = GatewayState::for_tests();
        state.set_route_for_test(
            "source",
            lucidos_gateway_base::engine_hop::test_engine::serve(&source_dir, source),
        );
        state.set_route_for_test(
            "target",
            lucidos_gateway_base::engine_hop::test_engine::serve(&target_dir, target),
        );
        let caller = "/~/api/v1/control/workspaces/source/snapshot-restore-caller";
        let status = "/~/api/v1/control/workspaces/target/snapshot-restore-status";
        let restore = "/target/api/v1/snapshots/snap_0123/restore";
        let call = |method: &str,
                    uri: &str,
                    peer: Option<crate::pairing::Peer>,
                    extra: &[(&str, &str)],
                    token: &str| {
            let mut builder = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json");
            for (name, value) in extra {
                builder = builder.header(*name, *value);
            }
            let mut request = builder
                .body(axum::body::Body::from(
                    json!({"origin_token": token}).to_string(),
                ))
                .unwrap();
            if let Some(peer) = peer {
                request.extensions_mut().insert(peer);
            }
            crate::server::gateway_router(state.clone()).oneshot(request)
        };
        let origin = [(auth::HEADER_AGENT_ORIGIN_TOKEN, "source-signed-token")];
        let v4 = Some(peer("127.0.0.1:40000", false));
        let v6 = Some(peer("[::1]:40000", false));
        for loopback in [v4, v6] {
            let ok = call("POST", caller, loopback, &origin, "source-signed-token").await;
            assert_eq!(ok.unwrap().status(), StatusCode::OK);
            // The handler answers. This registry holds no journal, so it says 404.
            let one = format!("{status}?restore_id=0b6e2a3c-5d4f-4a1b-9c8d-7e6f5a4b3c2d");
            let read = call("GET", &one, loopback, &origin, "").await;
            assert_eq!(read.unwrap().status(), StatusCode::NOT_FOUND);
            // Without a restore id it would read whichever restore is latest.
            let latest = call("GET", status, loopback, &origin, "").await;
            assert_eq!(latest.unwrap().status(), StatusCode::FORBIDDEN);
            let sent = call("POST", restore, loopback, &origin, "").await;
            assert_eq!(sent.unwrap().status(), StatusCode::ACCEPTED);
        }
        // Admitted, yet the gateway never trusts the token: the source decides.
        let forged = call("POST", caller, v4, &origin, "forged").await;
        assert_eq!(forged.unwrap().status(), StatusCode::FORBIDDEN);
        let forwarded = [origin[0], ("x-forwarded-for", "203.0.113.9")];
        type Headers<'a> = &'a [(&'a str, &'a str)];
        let refused: [(&str, &str, Option<crate::pairing::Peer>, Headers); 10] = [
            ("POST", caller, v4, &[]),
            ("POST", caller, None, &origin),
            (
                "POST",
                caller,
                Some(peer("192.168.1.5:40000", false)),
                &origin,
            ),
            ("POST", caller, Some(peer("127.0.0.1:40000", true)), &origin),
            ("POST", caller, v4, &forwarded),
            ("GET", caller, v4, &origin),
            (
                "POST",
                "/~/api/v1/control/workspaces/target/snapshot-restore",
                v4,
                &origin,
            ),
            ("GET", "/target/api/v1/threads/list", v4, &origin),
            (
                "POST",
                "/target/api/v1/snapshots/snap_0123/check",
                v4,
                &origin,
            ),
            (
                "POST",
                "/target/api/v1/snapshots/%2e%2e/restore",
                v4,
                &origin,
            ),
        ];
        for (method, uri, peer, extra) in refused {
            let response = call(method, uri, peer, extra, "source-signed-token").await;
            assert_eq!(
                response.unwrap().status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri} {peer:?} {extra:?}"
            );
        }
    }

    #[tokio::test]
    async fn wrong_workspace_and_unreadable_proof_refuse_without_leaking_response() {
        for body in [
            json!({"workspace_id":"another", "source_thread_id":"00000000-0000-4000-8000-000000000001"}).to_string(),
            "private primitive error".to_owned(),
            "x".repeat(4097),
        ] {
            let dir = lucidos_gateway_base::engine_hop::test_engine::scratch();
            let app = Router::new().route(
                "/api/v1/snapshots/restore-caller",
                get(move || {
                    let body = body.clone();
                    async move { body }
                }),
            );
            let engine = lucidos_gateway_base::engine_hop::test_engine::serve(&dir, app);
            let state = GatewayState::for_tests();
            state.set_route_for_test("source", engine);
            let response = verify(state, true, "source-signed-token").await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("private"));
        }
    }
}

async fn snapshot_restore(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    local: Option<Extension<auth::AuthenticatedLocalProcess>>,
    Json(request): Json<SnapshotRestoreRequest>,
) -> Result<StatusCode, ApiError> {
    reject_invalid_id(&id)?;
    if local.is_none() {
        return Err(ApiError::forbidden(
            "only the local engine can submit a restore",
        ));
    }
    state
        .begin_snapshot_restore(&id, &request.restore_id)
        .await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
struct SnapshotRestoreStatusQuery {
    restore_id: Option<String>,
}

/// An [`auth::AgentRestoreCaller`] proved nothing, so it reads only the restore
/// it names. The engine mints each restore id at random and hands it to the
/// requester alone, so the id is the capability.
async fn snapshot_restore_status(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    agent: Option<Extension<auth::AgentRestoreCaller>>,
    Query(query): Query<SnapshotRestoreStatusQuery>,
) -> Result<Json<Value>, ApiError> {
    reject_invalid_id(&id)?;
    if agent.is_some() && query.restore_id.is_none() {
        return Err(ApiError::forbidden("snapshot_restore_id_required"));
    }
    Ok(Json(
        json!({"restore": state.snapshot_restore_status_for(&id, query.restore_id.as_deref())?}),
    ))
}

#[cfg(test)]
mod channel_control_tests {
    use super::*;
    use tower::ServiceExt;

    #[tokio::test]
    async fn channel_writes_merge_and_bad_requests_leave_the_file_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().into()));
        let app = crate::server::gateway_router(state.clone());
        for body in [
            json!({"custom_upsert":{"name":"Test","url":"https://example.com/latest.json"},"channel":"custom:Test"}),
            json!({"enabled":false}),
            json!({"channel":"stable"}),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri("/~/api/v1/control/release-check")
                        .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(axum::body::Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }
        let before = state.release_check().config();
        assert!(!before.enabled);
        assert_eq!(before.custom.len(), 1);
        for body in [
            json!({"channel":"custom:Missing"}),
            json!({"channel":"nightly"}),
            json!({"custom_upsert":{"name":"Test","url":"http://example.com/latest.json"},"enabled":true}),
            json!({"custom_remove":"Missing"}),
            json!({"custom_upsert":{"name":"bad/name","url":"https://example.com/latest.json"}}),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri("/~/api/v1/control/release-check")
                        .header(auth::HEADER_LOCAL_TOKEN, "test-local-token")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(axum::body::Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(state.release_check().config(), before);
        }
    }
}
