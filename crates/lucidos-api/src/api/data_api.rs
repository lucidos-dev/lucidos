use super::*;
use crate::core::data_access::pin_data_read;
use crate::core::data_prefixes::MUTABLE_PREFIXES;
use crate::core::keep_before_change::{CommittedChange, NotKept};
use crate::core::pinned_path::PinnedPath;
use crate::core::repository_lock::{WorkspaceRepoLock, MAIN_LOCKS};
use crate::engine::ports::tools::EditTarget;
use crate::engine::tools::files::DataFileEditExt;
use lucidos_gateway_constants::{DATA_MUTATION_REPO_WAIT, WORKSPACE_REPO_BUSY};
use std::sync::LazyLock;

static READ_PREFIX_ERR: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Path must start with one of: {}",
        crate::core::known_data_prefixes_text()
    )
});
static MUTATE_PREFIX_ERR: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Path must start with one of: {}",
        MUTABLE_PREFIXES.join(", ")
    )
});

fn is_noncanonical_path(path: &str) -> bool {
    path.split('/')
        .any(|segment| segment.is_empty() || segment == ".")
}

fn validate_path_basics(path: &str) -> Result<(), (StatusCode, String)> {
    if path.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Path is required".to_string()));
    }
    if is_path_traversal(path) {
        return Err((StatusCode::BAD_REQUEST, "Invalid path".to_string()));
    }
    if is_noncanonical_path(path) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Path must not contain empty or '.' segments".to_string(),
        ));
    }
    Ok(())
}

fn validate_data_path_read(path: &str) -> Result<(), (StatusCode, String)> {
    validate_path_basics(path)?;
    if !crate::core::is_known_data_prefix(path) {
        return Err((StatusCode::BAD_REQUEST, READ_PREFIX_ERR.to_string()));
    }
    Ok(())
}

fn validate_data_path_mutate(path: &str) -> Result<(), (StatusCode, String)> {
    validate_path_basics(path)?;
    if !MUTABLE_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return Err((StatusCode::BAD_REQUEST, MUTATE_PREFIX_ERR.to_string()));
    }
    Ok(())
}

/// INVARIANT: The rule judges the path that will be opened. Resolving `path`
/// again here could see a different file.
fn validate_resolved_read(
    data_dir: &std::path::Path,
    path: &str,
    pinned: &PinnedPath,
) -> Result<(), (StatusCode, String)> {
    let readable = data_dir
        .canonicalize()
        .ok()
        .and_then(|root| pinned.real().strip_prefix(root).ok()?.to_str())
        .is_some_and(|real| validate_data_path_read(real).is_ok());
    if readable {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        format!("'{path}' resolves outside the readable data tree through a symlink"),
    ))
}

fn validate_resolved_mutation(
    data_dir: &std::path::Path,
    path: &str,
) -> Result<(), (StatusCode, String)> {
    let real = crate::core::data_prefixes::resolved_data_path(data_dir, path)
        .map_err(|e| (StatusCode::FORBIDDEN, e))?;
    if real != path {
        return Err((
            StatusCode::FORBIDDEN,
            format!("'{path}' is stored as '{real}'. Name the file by that path."),
        ));
    }
    Ok(())
}

fn built_in_widget_refusal(state: &AppState, path: &str) -> Option<Response> {
    let reason = state.app_manager.app_path_write_refusal(path)?;
    Some(ApiError::with_code(403, format!("Cannot change '{path}': {reason}")).into_response())
}

fn data_mount_target(uri_path: &str) -> Option<String> {
    let decoded = urlencoding::decode(uri_path).ok()?;
    let rel = decoded.trim_start_matches('/').trim_end_matches('/');
    validate_data_path_read(rel).ok()?;
    Some(rel.to_string())
}

pub(super) fn static_mount(workspace: std::path::PathBuf) -> axum::routing::MethodRouter {
    get(move |uri: Uri, headers: HeaderMap| {
        let workspace = workspace.clone();
        async move { serve_workspace_data(&workspace, &uri, &headers).await }
    })
}

/// A link out of its tree reads as missing.
pub(super) fn resolve_data_read(
    workspace: &std::path::Path,
    path: &str,
) -> Result<PinnedPath, (StatusCode, String)> {
    validate_data_path_read(path)?;
    let pinned = pin_data_read(workspace, path).map_err(|e| {
        log_legacy!("[data] refused {path}: {e}");
        (StatusCode::NOT_FOUND, "File not found".to_string())
    })?;
    validate_resolved_read(&workspace.join(crate::core::DATA_DIR), path, &pinned)?;
    Ok(pinned)
}

async fn serve_workspace_data(
    workspace: &std::path::Path,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    let is_directory = uri.path().ends_with('/');
    let served = data_mount_target(uri.path()).and_then(|rel| {
        let file = if is_directory {
            format!("{rel}/index.html")
        } else {
            rel
        };
        resolve_data_read(workspace, &file).ok()
    });
    let Some(file) = served else {
        log_legacy!("[data] refused {} on the /data mount", uri.path());
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_directory && file.real().is_dir() {
        return redirect_into_folder(uri);
    }
    let content_type = mime_guess::from_path(file.named())
        .first_raw()
        .unwrap_or("application/octet-stream");
    super::file_response::sandbox_documents(
        super::file_response::serve_file(&file, content_type, headers).await,
        content_type,
    )
}

/// INVARIANT: The target is relative. This handler sees its URL without the
/// `/data` prefix, or the workspace prefix a gateway put before that.
fn redirect_into_folder(uri: &Uri) -> Response {
    let name = uri.path().rsplit('/').next().unwrap_or_default();
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    axum::response::Redirect::temporary(&format!("./{name}/{query}")).into_response()
}

fn make_artifact_manager(
    workspace_path: &std::path::Path,
) -> Result<ArtifactManager, Box<Response>> {
    ArtifactManager::new(workspace_path.to_path_buf()).map_err(|e| {
        Box::new(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response(),
        )
    })
}

#[derive(Deserialize)]
pub(super) struct DataListQuery {
    pub pattern: Option<String>,
}

pub(super) async fn list_data(
    State(state): State<AppState>,
    Query(query): Query<DataListQuery>,
) -> Response {
    let data_dir = state.workspace_path.join(crate::core::DATA_DIR);

    let pattern = match query.pattern.as_deref().map(glob::Pattern::new).transpose() {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("Invalid glob pattern: {}", e) })),
            )
                .into_response();
        }
    };

    let result =
        tokio::task::spawn_blocking(move || list_data_inner(&data_dir, pattern.as_ref())).await;

    match result {
        Ok(files) => Json(files).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to list data: {}", e) })),
        )
            .into_response(),
    }
}

fn list_data_inner(data_dir: &std::path::Path, pattern: Option<&glob::Pattern>) -> Vec<String> {
    let literal_dirs: Vec<_> = pattern
        .and_then(|p| p.as_str().split(['*', '?', '[', ']']).next())
        .and_then(|literal| literal.rsplit_once('/'))
        .map(|(dirs, _)| dirs.split('/').collect())
        .unwrap_or_default();
    if literal_dirs
        .iter()
        .any(|dir| dir.is_empty() || dir.starts_with('.'))
    {
        return Vec::new();
    }

    let mut files = Vec::new();
    for prefix in MUTABLE_PREFIXES {
        let top = prefix.trim_end_matches('/');
        let dirs = match literal_dirs.split_first() {
            Some((&first, rest)) if first == top => rest,
            Some(_) => continue,
            None => &[],
        };
        let subdir = data_dir.join(top);
        if !subdir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        match walkdir(data_dir, &subdir, dirs) {
            Ok(entries) => {
                for entry in entries {
                    if pattern.is_none_or(|p| p.matches(&entry)) {
                        files.push(entry);
                    }
                }
            }
            Err(e) => log_legacy!("[data_api] Failed to walk {}: {}", subdir.display(), e),
        }
    }
    files.sort();
    files
}

fn walkdir(
    root: &std::path::Path,
    dir: &std::path::Path,
    literal_dirs: &[&str],
) -> Result<Vec<String>, std::io::Error> {
    let mut result = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        // INVARIANT: Match the listed name, not a filesystem lookup that may fold case.
        let remaining = match literal_dirs.split_first() {
            Some((&segment, rest)) if name.to_string_lossy() == segment => rest,
            Some(_) => continue,
            None => &[],
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() && !name.as_encoded_bytes().starts_with(b".") {
            result.extend(walkdir(root, &entry.path(), remaining)?);
        } else if file_type.is_file() && literal_dirs.is_empty() {
            if let Ok(rel) = entry.path().strip_prefix(root) {
                result.push(rel.to_string_lossy().to_string());
            }
        }
    }
    Ok(result)
}

fn resolve_system_knowhow_read(
    state: &AppState,
    path: &str,
    rel: &str,
) -> Result<PinnedPath, (StatusCode, String)> {
    validate_data_path_read(path)?;
    let missing = |why: &str| (StatusCode::NOT_FOUND, why.to_string());
    let dir = state
        .engine
        .system_knowhow_dir()
        .ok_or_else(|| missing("System knowhow not available"))?;
    crate::core::contained_path::pin_contained(dir, rel).ok_or_else(|| missing("File not found"))
}

pub(super) async fn read_data(
    State(state): State<AppState>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Response {
    let served = match path.strip_prefix(crate::core::knowhow::SYSTEM_KNOWHOW_PREFIX) {
        Some(rel) => resolve_system_knowhow_read(&state, &path, rel),
        None => resolve_data_read(&state.workspace_path, &path),
    };
    let file = match served {
        Ok(file) => file,
        Err(refused) => return refused.into_response(),
    };
    let content_type = content_type_for_ext(&extension_of(&path));

    super::file_response::sandbox_documents(
        super::file_response::serve_file(&file, content_type, &headers).await,
        content_type,
    )
}

fn extension_of(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
}

/// `previous_version_kept` appears only when an old version was lost.
fn saved_reply(path: &str, saved: &CommittedChange) -> serde_json::Value {
    let mut reply = serde_json::json!({ "success": true, "path": path, "commit": saved.commit });
    say_what_was_not_kept(&mut reply, &saved.not_kept);
    reply
}

fn say_what_was_not_kept(reply: &mut serde_json::Value, not_kept: &NotKept) {
    if let Some(reply) = reply.as_object_mut() {
        reply.extend(not_kept.reply_fields());
    }
}

async fn write_artifact_data(
    held: &crate::engine::git_ops::WorkspaceRepoLock,
    am: &ArtifactManager,
    event_bus: &crate::engine::event_bus::EventBus,
    profile_cache: &crate::engine::user_profile::UserProfileCache,
    artifact_path: &str,
    body: &[u8],
    announcement: crate::core::WriteAnnouncement,
) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
    let saved = am
        .write_and_commit(
            held,
            event_bus,
            artifact_path,
            body,
            &format!("Update {}", artifact_path),
            announcement,
        )
        .await?;
    profile_cache.artifact_written(artifact_path, body).await;
    Ok(saved)
}

async fn delete_artifact_data(
    held: &crate::engine::git_ops::WorkspaceRepoLock,
    am: &ArtifactManager,
    event_bus: &crate::engine::event_bus::EventBus,
    profile_cache: &crate::engine::user_profile::UserProfileCache,
    artifact_path: &str,
) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
    let saved = am
        .delete_and_commit(
            held,
            event_bus,
            artifact_path,
            &format!("Delete {}", artifact_path),
        )
        .await?;
    profile_cache.artifact_deleted(artifact_path).await;
    Ok(saved)
}

fn workspace_repo_busy() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "Another commit or merge holds the workspace repository. Nothing was written. It is safe to retry.",
    )
    .with_reason(WORKSPACE_REPO_BUSY)
}

async fn lock_data_mutation() -> Result<WorkspaceRepoLock, ApiError> {
    MAIN_LOCKS
        .lock_repo_with_timeout(DATA_MUTATION_REPO_WAIT)
        .await
        .ok_or_else(workspace_repo_busy)
}

pub(super) async fn write_data(
    State(state): State<AppState>,
    Path(path): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Err((code, msg)) = validate_data_path_mutate(&path) {
        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
    }
    if let Some(resp) = built_in_widget_refusal(&state, &path) {
        return resp;
    }
    let data_dir = state.workspace_path.join(crate::core::DATA_DIR);
    if let Err((code, msg)) = validate_resolved_mutation(&data_dir, &path) {
        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
    }
    if let Err(msg) = crate::core::data_prefixes::validate_data_write(&data_dir, &path, &body) {
        return ApiError::with_code(422, msg).into_response();
    }

    // INVARIANT: Before the write, not before the emit. A refusal after the bytes reach
    // disk would be a mutation nobody is recorded as making.
    let actor = match crate::api::actor::require_user_actor_response(&headers, &state.pool).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let held = match lock_data_mutation().await {
        Ok(held) => held,
        Err(error) => return error.into_response(),
    };
    let am = match make_artifact_manager(&state.workspace_path) {
        Ok(am) => am,
        Err(resp) => return *resp,
    };

    let (commit_opt, response) = if let Some(artifact_path) = path.strip_prefix("artifacts/") {
        match write_artifact_data(
            &held,
            &am,
            &state.engine.event_bus,
            state.engine.user_profile_cache(),
            artifact_path,
            body.as_ref(),
            crate::core::WriteAnnouncement::Entity {
                writer_thread_id: actor.source_thread_id(),
                source: Some("data_api".into()),
                writer: crate::core::artifact_writer::ArtifactWriterOrigin::from_actor(
                    &actor,
                    headers
                        .get(crate::api::app_reach::APP_ID_HEADER)
                        .map(|h| String::from_utf8_lossy(h.as_bytes()))
                        .as_deref(),
                ),
            },
        )
        .await
        {
            Ok(saved) => {
                let reply = saved_reply(&path, &saved);
                (Some(saved.commit), Json(reply).into_response())
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response()
            }
        }
    } else {
        let new_app = crate::core::apps::manifest_app_id(&path)
            .filter(|id| !state.app_manager.app_exists(id));
        let refused = |e: std::io::Error| {
            let code = match e.kind() {
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::InvalidInput => {
                    StatusCode::FORBIDDEN
                }
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            let error = format!("Failed to write file: {}", e);
            (code, Json(serde_json::json!({ "error": error }))).into_response()
        };
        let target = match crate::core::data_access::pin_data_write(&state.workspace_path, &path) {
            Ok(target) => target,
            Err(e) => return refused(e),
        };
        let kept = match crate::core::keep_before_change::keep_before_change(
            &state.workspace_path,
            &held,
            std::slice::from_ref(&target),
            crate::core::keep_before_change::UpcomingChange::Replace,
        )
        .await
        {
            Ok(kept) => kept,
            Err(e) => return ApiError::internal(e.to_string()).into_response(),
        };
        let bytes = body.clone();
        let written = tokio::task::spawn_blocking(move || target.write(&bytes))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        if let Err(e) = written {
            return refused(e);
        }
        if let Some(app_id) = new_app {
            crate::core::apps::announce_app_created(
                &state.engine.event_bus,
                &state.workspace_path,
                app_id,
                Some(actor.clone()),
            )
            .await;
        }

        match am
            .commit_data_path(&held, &path, &format!("Update {}", path))
            .await
        {
            Ok(commit) => {
                let saved = kept.finish(commit);
                let mut reply = saved_reply(&path, &saved);
                with_knowhow_size_warning(&mut reply, &path, body.len() as u64);
                (Some(saved.commit), Json(reply).into_response())
            }
            // INVARIANT: The file is on disk but the git commit failed — that's a genuine
            // failure, not a no-op: `commit_index` creates an (even empty)
            // commit rather than erroring when there's nothing to commit, so an
            // `Err` here always means git itself failed. Surface it instead of
            // claiming `success: true` with a null commit, matching the
            // artifacts/delete branches. Returning early also skips the
            // `DataFileWritten` audit event, which would otherwise record a
            // commit that never happened.
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("File written to disk but git commit failed: {}", e)
                    })),
                )
                    .into_response();
            }
        }
    };

    state
        .engine
        .event_bus
        .emit_or_log(
            crate::engine::event_bus::BusEvent::System(
                crate::engine::event_bus::SystemEvent::DataFileWritten {
                    path: path.clone(),
                    commit: commit_opt,
                    actor: Some(actor),
                },
            ),
            "[DataApi] DataFileWritten",
        )
        .await;
    response
}

pub(super) async fn delete_data(
    State(state): State<AppState>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err((code, msg)) = validate_data_path_mutate(&path) {
        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
    }
    if let Some(resp) = built_in_widget_refusal(&state, &path) {
        return resp;
    }
    // INVARIANT: The directory only: removing a symlink itself removes the link, never
    // what it points at.
    let parent = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let data_dir = state.workspace_path.join(crate::core::DATA_DIR);
    if let Err((code, msg)) = validate_resolved_mutation(&data_dir, parent) {
        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
    }

    let actor = match crate::api::actor::require_user_actor_response(&headers, &state.pool).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let held = match lock_data_mutation().await {
        Ok(held) => held,
        Err(error) => return error.into_response(),
    };
    let am = match make_artifact_manager(&state.workspace_path) {
        Ok(am) => am,
        Err(resp) => return *resp,
    };

    let (commit_opt, response) = if let Some(artifact_path) = path.strip_prefix("artifacts/") {
        match delete_artifact_data(
            &held,
            &am,
            &state.engine.event_bus,
            state.engine.user_profile_cache(),
            artifact_path,
        )
        .await
        {
            Ok(saved) => {
                let reply = saved_reply(&path, &saved);
                (Some(saved.commit), Json(reply).into_response())
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response()
            }
        }
    } else {
        match am
            .delete_data_path_and_commit(
                &held,
                &state.engine.event_bus,
                &path,
                &format!("Delete {}", path),
            )
            .await
        {
            Ok(saved) => {
                let reply = saved_reply(&path, &saved);
                (Some(saved.commit), Json(reply).into_response())
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response()
            }
        }
    };

    state
        .engine
        .event_bus
        .emit_or_log(
            crate::engine::event_bus::BusEvent::System(
                crate::engine::event_bus::SystemEvent::DataFileDeleted {
                    path: path.clone(),
                    commit: commit_opt,
                    actor: Some(actor),
                },
            ),
            "[DataApi] DataFileDeleted",
        )
        .await;
    response
}

#[derive(Deserialize)]
pub(super) struct DataEditRequest {
    pub path: String,
    pub operations: Vec<DataEditOp>,
}

#[derive(Deserialize)]
pub(super) struct DataEditOp {
    pub json_path: Option<String>,
    pub json_value: Option<serde_json::Value>,
    pub find: Option<String>,
    pub replace: Option<String>,
}

pub(super) async fn edit_data(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<DataEditRequest>,
) -> Response {
    if let Err((code, msg)) = validate_data_path_mutate(&body.path) {
        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
    }
    if let Some(resp) = built_in_widget_refusal(&state, &body.path) {
        return resp;
    }
    let data_dir = state.workspace_path.join(crate::core::DATA_DIR);
    if let Err((code, msg)) = validate_resolved_mutation(&data_dir, &body.path) {
        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
    }
    if crate::core::themes::is_theme_path(&body.path) {
        return ApiError::bad_request(
            "a theme is written whole: PUT /api/v1/data/themes/<id>.json with the full theme",
        )
        .into_response();
    }
    if crate::core::workspace_fonts::is_font_path(&body.path) {
        return ApiError::bad_request(
            "a workspace font file is written whole: PUT /api/v1/data/fonts/<slug>/<file>",
        )
        .into_response();
    }

    if body.operations.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "operations must be a non-empty array of {json_path, json_value} or {find[, replace]} objects"
            })),
        )
            .into_response();
    }

    let actor = match crate::api::actor::require_user_actor_response(&headers, &state.pool).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    for (i, op) in body.operations.iter().enumerate() {
        let has_json = op.json_path.is_some() && op.json_value.is_some();
        let has_text = op.find.is_some();
        if !has_json && !has_text {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "operations[{}]: each operation must have {{json_path, json_value}} or {{find[, replace]}}",
                        i
                    )
                })),
            )
                .into_response();
        }
    }

    // INVARIANT: Emit `DataFileEdited` with the count of operations actually applied —
    // even on partial failure, the file has been mutated by ops 0..completed
    // and the audit log must reflect that. The error response still
    // surfaces the failed op to the caller.
    let mut completed: usize = 0;
    let mut failure: Option<(StatusCode, String)> = None;
    let mut not_kept = NotKept::default();
    let mut warning: Option<String> = None;
    for op in &body.operations {
        let edited = state
            .engine
            .edit_file_at_path(crate::engine::tools::files::EditFileArgs {
                raw_path: &body.path,
                authorship: crate::engine::tools::files::WriteAuthorship::ApiCaller,
                repo: None,
                json_path: op.json_path.as_deref(),
                new_value: op.json_value.clone(),
                old_string: op.find.as_deref(),
                new_string: op.replace.as_deref(),
                replace_all: false,
                writer_thread_id: actor.source_thread_id(),
                writer_origin: crate::core::artifact_writer::ArtifactWriterOrigin::from_actor(
                    &actor,
                    headers
                        .get(crate::api::app_reach::APP_ID_HEADER)
                        .map(|h| String::from_utf8_lossy(h.as_bytes()))
                        .as_deref(),
                ),
                commit: None,
                message: None,
            })
            .await;
        let e = match edited {
            Ok(edit) => {
                if let EditTarget::Workspace { not_kept: lost, .. } = edit.target {
                    not_kept = lost;
                }
                warning = edit.warning.or(warning);
                completed += 1;
                continue;
            }
            Err(e) => e,
        };
        let status = if e.starts_with("Failed to") {
            StatusCode::INTERNAL_SERVER_ERROR
        } else {
            StatusCode::BAD_REQUEST
        };
        failure = Some((status, e));
        break;
    }

    if completed > 0 {
        state
            .engine
            .event_bus
            .emit_or_log(
                crate::engine::event_bus::BusEvent::System(
                    crate::engine::event_bus::SystemEvent::DataFileEdited {
                        path: body.path.clone(),
                        operations_count: completed,
                        actor: Some(actor),
                    },
                ),
                "[DataApi] DataFileEdited",
            )
            .await;
    }

    if let Some((status, e)) = failure {
        let error = match warning {
            Some(warning) => format!("{e}. {warning}"),
            None => e,
        };
        let mut reply = serde_json::json!({ "error": error });
        say_what_was_not_kept(&mut reply, &not_kept);
        return (status, Json(reply)).into_response();
    }
    let mut reply = serde_json::json!({ "success": true });
    say_what_was_not_kept(&mut reply, &not_kept);
    if let Some(warning) = warning {
        reply["warning"] = serde_json::Value::String(warning);
    }
    if let Ok(meta) = tokio::fs::metadata(data_dir.join(&body.path)).await {
        with_knowhow_size_warning(&mut reply, &body.path, meta.len());
    }
    Json(reply).into_response()
}

fn with_knowhow_size_warning(reply: &mut serde_json::Value, data_path: &str, bytes: u64) {
    if let Some(warning) = crate::core::knowhow::knowhow_size_warning(data_path, bytes) {
        reply["warning"] = serde_json::Value::String(warning);
    }
}

pub(super) async fn upload_data(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> impl IntoResponse {
    super::artifacts::upload_file(State(state), headers, multipart).await
}

/// INVARIANT: Routes for the `/data*` surface. The wildcard `/data/*path` write route
/// relies on the 100 MiB `DefaultBodyLimit` that `create_router` layers over
/// the merged API router — larger binary writes (PNG, PDF) would otherwise
/// be rejected by axum's 2 MiB default with "Failed to buffer the request
/// body".
pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/media/shape", get(super::media_shape::shape))
        .route("/data", get(list_data))
        .route("/data/edit", post(edit_data))
        .route("/data/upload", post(upload_data))
        .route(
            "/data/*path",
            get(read_data).put(write_data).delete(delete_data),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::user_profile::UserProfileCache;

    #[tokio::test]
    async fn a_busy_workspace_repo_refuses_the_mutation_with_a_retryable_reason() {
        let response = workspace_repo_busy().into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["reason"], "workspace_repo_busy");
        let message = body["error"].as_str().unwrap();
        assert!(message.contains("workspace repository"));
        assert!(message.contains("Nothing was written"));
        assert!(message.contains("safe to retry"));
    }

    fn pat(p: &str) -> glob::Pattern {
        glob::Pattern::new(p).expect("valid pattern")
    }

    fn touch(dir: &std::path::Path, rel: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "x").unwrap();
    }

    fn data_dir_with_links(ws: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::symlink;
        let data = ws.join("data");
        touch(&data, "artifacts/real.md");
        touch(&data, "apps/todo/index.html");
        touch(&data, ".env");
        touch(ws, "outside/secret.txt");
        touch(ws, "outside/index.html");
        let artifacts = data.join("artifacts");
        symlink(artifacts.join("real.md"), artifacts.join("alias.md")).unwrap();
        symlink(data.join(".env"), artifacts.join("env")).unwrap();
        symlink(ws.join("outside/secret.txt"), artifacts.join("file-out")).unwrap();
        symlink(ws.join("outside"), artifacts.join("dir-out")).unwrap();
        data
    }

    #[test]
    fn a_read_through_a_symlink_must_land_on_a_readable_file() {
        let ws = tempfile::tempdir().unwrap();
        let data = data_dir_with_links(ws.path());
        let judge = |path: &str| {
            let pinned = PinnedPath::resolve(data.join(path)).unwrap();
            validate_resolved_read(&data, path, &pinned)
        };

        for path in [
            "artifacts/real.md",
            "artifacts/alias.md",
            "artifacts/new.md",
        ] {
            assert!(judge(path).is_ok(), "{path}");
        }
        for path in [
            "artifacts/env",
            "artifacts/file-out",
            "artifacts/dir-out/secret.txt",
        ] {
            let (code, _) = judge(path).unwrap_err();
            assert_eq!(code, StatusCode::FORBIDDEN, "{path}");
        }
    }

    #[test]
    fn a_mutation_must_name_the_file_itself() {
        let ws = tempfile::tempdir().unwrap();
        let data = data_dir_with_links(ws.path());

        for path in ["artifacts/real.md", "artifacts/new/deep.md", "artifacts"] {
            assert!(validate_resolved_mutation(&data, path).is_ok(), "{path}");
        }
        for path in [
            "artifacts/alias.md",
            "artifacts/env",
            "artifacts/file-out",
            "artifacts/dir-out/secret.txt",
            "artifacts/dir-out/new.md",
            "artifacts/dir-out",
        ] {
            let (code, _) = validate_resolved_mutation(&data, path).unwrap_err();
            assert_eq!(code, StatusCode::FORBIDDEN, "{path}");
        }
        assert_eq!(
            std::fs::read_to_string(ws.path().join("outside/secret.txt")).unwrap(),
            "x"
        );
    }

    #[test]
    fn a_mutation_in_another_letter_case_names_the_stored_path() {
        let ws = tempfile::tempdir().unwrap();
        let data = ws.path().join("data");
        touch(&data, "artifacts/notes.md");

        let result = validate_resolved_mutation(&data, "artifacts/NOTES.md");
        if data.join("artifacts/NOTES.md").exists() {
            let (code, msg) = result.unwrap_err();
            assert_eq!(code, StatusCode::FORBIDDEN);
            assert!(msg.contains("stored as 'artifacts/notes.md'"), "{msg}");
            assert!(!msg.contains("symlink"), "{msg}");
        } else {
            assert!(result.is_ok(), "a case-sensitive volume holds two files");
        }
    }

    #[test]
    fn list_data_inner_skips_symlinks() {
        let ws = tempfile::tempdir().unwrap();
        let data = data_dir_with_links(ws.path());
        std::os::unix::fs::symlink(&data, data.join("artifacts/loop")).unwrap();
        touch(ws.path(), "outside/knowhow/far.md");
        std::os::unix::fs::symlink(ws.path().join("outside/knowhow"), data.join("knowhow"))
            .unwrap();

        assert_eq!(
            list_data_inner(&data, None),
            vec!["apps/todo/index.html", "artifacts/real.md"]
        );
    }

    #[tokio::test]
    async fn the_mount_does_not_serve_through_a_symlink_out_of_the_tree() {
        use tower::ServiceExt;

        let ws = tempfile::tempdir().unwrap();
        data_dir_with_links(ws.path());
        let app = Router::new().nest_service("/data", static_mount(ws.path().to_path_buf()));

        let get_status = |path: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    axum::http::Request::builder()
                        .uri(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
            }
        };

        assert_eq!(get_status("/data/artifacts/alias.md").await, StatusCode::OK);
        assert_eq!(get_status("/data/apps/todo/").await, StatusCode::OK);
        for path in [
            "/data/artifacts/env",
            "/data/artifacts/file-out",
            "/data/artifacts/dir-out/secret.txt",
            "/data/artifacts/dir-out/",
        ] {
            assert_eq!(get_status(path).await, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[test]
    fn the_data_mount_serves_only_the_read_allowlist() {
        for allowed in [
            "/artifacts/report.pdf",
            "/apps/habit-tracker/index.html",
            "/apps/habit-tracker/",
            "/knowhow/how-to.md",
            "/triggers/nightly/trigger.toml",
            "/config/apis.json",
            "/auth-modules/binance-hmac.wasm",
            "/scripts/auth/login.py",
        ] {
            assert!(
                data_mount_target(allowed).is_some(),
                "{allowed} must still be served"
            );
        }
        for refused in [
            "/postgres/postgresql.conf",
            "/blobs/ab/abcdef.png",
            "/data/artifacts/nested.md",
            "/.backupignore",
            "/.lucidos/tmp/x",
            "/",
            "",
        ] {
            assert!(
                data_mount_target(refused).is_none(),
                "{refused:?} must not be served"
            );
        }
    }

    #[test]
    fn the_data_mount_decodes_before_it_validates() {
        assert!(data_mount_target("/artifacts/%2e%2e/postgres/x.conf").is_none());
        assert_eq!(
            data_mount_target("/artifacts/my%20report.pdf").as_deref(),
            Some("artifacts/my report.pdf"),
        );
    }

    #[tokio::test]
    async fn the_mount_gates_the_request_and_not_just_the_predicate() {
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        touch(tmp.path(), "data/artifacts/ok.md");
        touch(tmp.path(), "data/blobs/ab/secret.png");
        let app = Router::new().nest_service("/data", static_mount(tmp.path().to_path_buf()));

        let get_status = |path: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    axum::http::Request::builder()
                        .uri(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
            }
        };

        assert_eq!(get_status("/data/artifacts/ok.md").await, StatusCode::OK);
        assert_eq!(
            get_status("/data/blobs/ab/secret.png").await,
            StatusCode::NOT_FOUND,
            "a blob that exists on disk must not be served by the mount"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_mount_never_follows_a_symlink_out_of_its_tree() {
        use std::os::unix::fs::symlink;
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let data = &tmp.path().join("data");
        touch(outside.path(), "secret.txt");
        touch(outside.path(), "site/index.html");
        touch(data, ".env");
        touch(data, "artifacts/ok.md");
        symlink(
            outside.path().join("secret.txt"),
            data.join("artifacts/leak"),
        )
        .unwrap();
        symlink(outside.path().join("site"), data.join("artifacts/site")).unwrap();
        symlink(data.join(".env"), data.join("artifacts/env")).unwrap();
        symlink(
            data.join("artifacts/ok.md"),
            data.join("artifacts/alias.md"),
        )
        .unwrap();
        let app = Router::new().nest_service("/data", static_mount(tmp.path().to_path_buf()));

        for (path, expected) in [
            ("/data/artifacts/ok.md", StatusCode::OK),
            ("/data/artifacts/alias.md", StatusCode::OK),
            ("/data/artifacts/leak", StatusCode::NOT_FOUND),
            ("/data/artifacts/site/index.html", StatusCode::NOT_FOUND),
            ("/data/artifacts/site/", StatusCode::NOT_FOUND),
            ("/data/artifacts/env", StatusCode::NOT_FOUND),
        ] {
            let status = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status();
            assert_eq!(status, expected, "{path}");
        }
    }

    #[tokio::test]
    async fn the_mount_serves_an_html_file_sandboxed_and_a_note_untouched() {
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        touch(tmp.path(), "data/artifacts/page.html");
        touch(tmp.path(), "data/artifacts/note.md");
        let app = Router::new().nest_service("/data", static_mount(tmp.path().to_path_buf()));

        let csp_of = |path: &'static str| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        axum::http::Request::builder()
                            .uri(path)
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{path}");
                response
                    .headers()
                    .get(axum::http::header::CONTENT_SECURITY_POLICY)
                    .map(|v| v.to_str().unwrap().to_string())
            }
        };

        assert_eq!(
            csp_of("/data/artifacts/page.html").await.as_deref(),
            Some(super::super::file_response::DOCUMENT_SANDBOX_CSP),
        );
        assert_eq!(csp_of("/data/artifacts/note.md").await, None);
    }

    #[tokio::test]
    async fn a_not_modified_page_on_the_mount_is_sandboxed() {
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        touch(tmp.path(), "data/artifacts/page.html");
        touch(tmp.path(), "data/artifacts/site/index.html");
        let app = Router::new().nest_service("/data", static_mount(tmp.path().to_path_buf()));

        for path in ["/data/artifacts/page.html", "/data/artifacts/site/"] {
            let request = |validator: Option<&str>| {
                let mut builder = axum::http::Request::builder().uri(path);
                if let Some(v) = validator {
                    builder = builder.header(axum::http::header::IF_MODIFIED_SINCE, v);
                }
                builder.body(axum::body::Body::empty()).unwrap()
            };
            let first = app.clone().oneshot(request(None)).await.unwrap();
            let last_modified = first
                .headers()
                .get(axum::http::header::LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .expect("the mount stamps Last-Modified")
                .to_string();

            let revalidated = app
                .clone()
                .oneshot(request(Some(&last_modified)))
                .await
                .unwrap();
            assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED, "{path}");
            assert_eq!(
                revalidated
                    .headers()
                    .get(axum::http::header::CONTENT_SECURITY_POLICY)
                    .and_then(|v| v.to_str().ok()),
                Some(super::super::file_response::DOCUMENT_SANDBOX_CSP),
                "{path}"
            );
        }
    }

    #[test]
    fn list_data_inner_filters_by_single_segment_glob() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        for f in ["a.json", "b.json", "c.json", "d.json", "index.json"] {
            touch(data, &format!("artifacts/plans/{}", f));
        }
        touch(data, "artifacts/plans/notes.txt");
        touch(data, "artifacts/other/ignore.json");

        let result = list_data_inner(data, Some(&pat("artifacts/plans/*.json")));
        assert_eq!(
            result,
            vec![
                "artifacts/plans/a.json",
                "artifacts/plans/b.json",
                "artifacts/plans/c.json",
                "artifacts/plans/d.json",
                "artifacts/plans/index.json",
            ]
        );
    }

    #[test]
    fn list_data_inner_filters_by_double_star_recursive() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        touch(data, "artifacts/imported/foo.csv");
        touch(data, "artifacts/imported/a/bar.csv");
        touch(data, "artifacts/imported/a/b/baz.csv");
        touch(data, "artifacts/imported/skip.txt");
        touch(data, "artifacts/other/wrong.csv");

        let result = list_data_inner(data, Some(&pat("artifacts/imported/**/*.csv")));
        assert_eq!(
            result,
            vec![
                "artifacts/imported/a/b/baz.csv",
                "artifacts/imported/a/bar.csv",
                "artifacts/imported/foo.csv",
            ]
        );
    }

    #[test]
    fn list_data_inner_globs_match_the_sorted_full_tree() {
        let ws = tempfile::tempdir().unwrap();
        let data = ws.path().join("data");
        for path in [
            "fonts/custom.woff2",
            "fonts/family/regular.woff2",
            "artifacts/reports/z.md",
            "artifacts/reports/monthly/a.csv",
            "artifacts/reports-archive/a.md",
            "artifacts/reports.md",
            "artifacts/other/notes.md",
            "artifacts/other/.notes.md",
            "artifacts/.hidden/deep/hidden.md",
            "knowhow/setup.md",
        ] {
            touch(&data, path);
        }
        touch(ws.path(), "outside/deep/private.md");
        std::os::unix::fs::symlink(ws.path().join("outside"), data.join("artifacts/link")).unwrap();

        let full = list_data_inner(&data, None);
        for pattern in [
            "fonts/**",
            "artifacts/reports/**",
            "artifacts/reports*",
            "artifacts/report?/**",
            "artifacts/[r]eports/**",
            "artifacts/reports/monthly/a.csv",
            "artifacts/other/.notes.md",
            "artifacts/REPORTS/**",
            "**/*.md",
        ] {
            let pattern = pat(pattern);
            let expected: Vec<_> = full
                .iter()
                .filter(|entry| pattern.matches(entry))
                .cloned()
                .collect();
            assert_eq!(
                list_data_inner(&data, Some(&pattern)),
                expected,
                "{pattern}"
            );
        }
        for excluded in [
            "artifacts/../../etc/**",
            "artifacts/./reports/**",
            "artifacts//reports/**",
            "artifacts/.hidden/deep/**",
            "artifacts/link/deep/**",
        ] {
            assert!(
                list_data_inner(&data, Some(&pat(excluded))).is_empty(),
                "{excluded}"
            );
        }
    }

    #[test]
    fn list_data_inner_returns_all_when_no_pattern() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        touch(data, "artifacts/x.md");
        touch(data, "knowhow/y.md");
        touch(data, "config/apis.json");
        touch(data, "auth-modules/binance-hmac.wasm");
        touch(data, "scripts/foo.py");
        touch(data, "postgres/internal.bin");

        let result = list_data_inner(data, None);
        assert_eq!(
            result,
            vec![
                "artifacts/x.md",
                "auth-modules/binance-hmac.wasm",
                "config/apis.json",
                "knowhow/y.md",
                "scripts/foo.py",
            ]
        );
    }

    #[test]
    fn list_data_inner_excludes_system_knowhow() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        touch(data, "artifacts/x.md");
        touch(data, "system-knowhow/best-practices.md");

        let result = list_data_inner(data, None);
        assert_eq!(result, vec!["artifacts/x.md"]);
    }

    #[test]
    fn validate_rejects_traversal() {
        assert!(validate_data_path_read("../etc/passwd").is_err());
        assert!(validate_data_path_read("/etc/passwd").is_err());
        assert!(validate_data_path_mutate("../etc/passwd").is_err());
        assert!(validate_data_path_mutate("/etc/passwd").is_err());
    }

    #[test]
    fn validate_rejects_a_second_spelling_of_the_same_file() {
        for p in [
            "artifacts/./user_profile.md",
            "artifacts//user_profile.md",
            "artifacts/user_profile.md/",
            "artifacts/sub/./notes.md",
            "./artifacts/notes.md",
        ] {
            assert!(validate_data_path_read(p).is_err(), "read accepted {}", p);
            assert!(
                validate_data_path_mutate(p).is_err(),
                "mutate accepted {}",
                p
            );
        }
    }

    #[test]
    fn validate_rejects_unknown_prefix() {
        assert!(validate_data_path_read("postgres/data").is_err());
        assert!(validate_data_path_read("secret/file").is_err());
        assert!(validate_data_path_mutate("postgres/data").is_err());
        assert!(validate_data_path_mutate("secret/file").is_err());
    }

    #[test]
    fn read_accepts_system_knowhow_but_mutate_rejects() {
        assert!(validate_data_path_read("system-knowhow/best-practices.md").is_ok());
        assert!(validate_data_path_read("system-knowhow/scripts/list.sh").is_ok());
        assert!(validate_data_path_mutate("system-knowhow/best-practices.md").is_err());
        assert!(validate_data_path_mutate("system-knowhow/scripts/list.sh").is_err());
    }

    #[test]
    fn validate_accepts_allowed_paths() {
        for p in [
            "artifacts/report.md",
            "apps/myapp/index.html",
            "knowhow/guide.md",
            "triggers/daily/config.json",
            "config/apis.json",
            "auth-modules/binance-hmac.wasm",
            "auth-modules/binance-hmac.manifest.json",
            "scripts/foo.py",
            "themes/mine.json",
        ] {
            assert!(validate_data_path_read(p).is_ok());
            assert!(validate_data_path_mutate(p).is_ok());
        }
    }

    #[test]
    fn serde_rejects_operations_as_string() {
        let json = serde_json::json!({
            "path": "artifacts/test.json",
            "operations": "sections[0].title"
        });
        assert!(serde_json::from_value::<DataEditRequest>(json).is_err());
    }

    #[test]
    fn serde_rejects_operations_as_object() {
        let json = serde_json::json!({
            "path": "artifacts/test.json",
            "operations": { "json_path": "title", "json_value": "x" }
        });
        assert!(serde_json::from_value::<DataEditRequest>(json).is_err());
    }

    #[test]
    fn serde_accepts_valid_operations() {
        let json = serde_json::json!({
            "path": "artifacts/test.json",
            "operations": [{ "json_path": "title", "json_value": "x" }]
        });
        let req: DataEditRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.operations.len(), 1);
        assert_eq!(req.operations[0].json_path.as_deref(), Some("title"));
    }

    fn write_fixture(
        seeded_profile: Option<&str>,
    ) -> (tempfile::TempDir, ArtifactManager, UserProfileCache) {
        let dir = tempfile::tempdir().unwrap();
        let artifacts = dir.path().join(crate::core::ARTIFACTS_DIR);
        std::fs::create_dir_all(&artifacts).unwrap();
        if let Some(content) = seeded_profile {
            std::fs::write(artifacts.join("user_profile.md"), content).unwrap();
        }
        let am = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let cache = UserProfileCache::load_from_workspace(dir.path());
        (dir, am, cache)
    }

    fn profile_on_disk(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(
            dir.path()
                .join(crate::core::ARTIFACTS_DIR)
                .join("user_profile.md"),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn writing_the_profile_through_the_data_api_refreshes_the_engine_cache() {
        let (dir, am, cache) = write_fixture(None);
        let bus = crate::test_support::offline_event_bus();
        assert_eq!(cache.snapshot().await, "");

        write_artifact_data(
            &crate::engine::git_ops::lock_workspace_repo().await,
            &am,
            &bus,
            &cache,
            "user_profile.md",
            b"# Profile\n\nDrinks tea.\n",
            crate::core::WriteAnnouncement::Entity {
                writer_thread_id: None,
                source: Some("data_api".into()),
                writer: crate::core::artifact_writer::ArtifactWriterOrigin::Known(
                    crate::engine::event_bus::ArtifactWriter::Person,
                ),
            },
        )
        .await
        .expect("write must land");

        assert_eq!(cache.snapshot().await, "# Profile\n\nDrinks tea.\n");
        assert_eq!(profile_on_disk(&dir), "# Profile\n\nDrinks tea.\n");
    }

    #[tokio::test]
    async fn writing_another_artifact_through_the_data_api_leaves_the_profile_cache_alone() {
        let (_dir, am, cache) = write_fixture(Some("mine"));
        let bus = crate::test_support::offline_event_bus();

        for path in [
            "notes.md",
            "imported/user_profile.md",
            "old_user_profile.md",
        ] {
            write_artifact_data(
                &crate::engine::git_ops::lock_workspace_repo().await,
                &am,
                &bus,
                &cache,
                path,
                b"theirs",
                crate::core::WriteAnnouncement::Entity {
                    writer_thread_id: None,
                    source: Some("data_api".into()),
                    writer: crate::core::artifact_writer::ArtifactWriterOrigin::Known(
                        crate::engine::event_bus::ArtifactWriter::Person,
                    ),
                },
            )
            .await
            .expect("write must land");
            assert_eq!(cache.snapshot().await, "mine", "{} touched the cache", path);
        }
    }

    #[tokio::test]
    async fn deleting_the_profile_through_the_data_api_clears_the_engine_cache() {
        let (_dir, am, cache) = write_fixture(Some("mine"));
        let bus = crate::test_support::offline_event_bus();

        delete_artifact_data(
            &crate::engine::git_ops::lock_workspace_repo().await,
            &am,
            &bus,
            &cache,
            "user_profile.md",
        )
        .await
        .expect("delete must land");

        assert_eq!(cache.snapshot().await, "");
    }

    #[tokio::test]
    async fn deleting_another_artifact_leaves_the_profile_cache_alone() {
        let (dir, am, cache) = write_fixture(Some("mine"));
        let bus = crate::test_support::offline_event_bus();
        let imported = dir.path().join(crate::core::ARTIFACTS_DIR).join("imported");
        std::fs::create_dir_all(&imported).unwrap();
        std::fs::write(imported.join("user_profile.md"), "theirs").unwrap();

        delete_artifact_data(
            &crate::engine::git_ops::lock_workspace_repo().await,
            &am,
            &bus,
            &cache,
            "imported/user_profile.md",
        )
        .await
        .expect("delete must land");

        assert_eq!(cache.snapshot().await, "mine");
    }

    #[tokio::test]
    async fn a_failed_profile_write_leaves_the_cache_at_what_landed() {
        let (dir, am, cache) = write_fixture(Some("mine"));
        let bus = crate::test_support::offline_event_bus();

        let path = dir
            .path()
            .join(crate::core::ARTIFACTS_DIR)
            .join("user_profile.md");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        let result = write_artifact_data(
            &crate::engine::git_ops::lock_workspace_repo().await,
            &am,
            &bus,
            &cache,
            "user_profile.md",
            b"never landed",
            crate::core::WriteAnnouncement::Entity {
                writer_thread_id: None,
                source: Some("data_api".into()),
                writer: crate::core::artifact_writer::ArtifactWriterOrigin::Known(
                    crate::engine::event_bus::ArtifactWriter::Person,
                ),
            },
        )
        .await
        .err();

        assert!(result.is_some(), "the write must report failure");
        assert_eq!(cache.snapshot().await, "mine");
    }

    #[tokio::test]
    async fn a_binary_upload_is_stored_byte_for_byte() {
        let (dir, am, cache) = write_fixture(None);
        let bus = crate::test_support::offline_event_bus();
        let bytes: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0xff, 0xfe, 0x00, 0x80];

        write_artifact_data(
            &crate::engine::git_ops::lock_workspace_repo().await,
            &am,
            &bus,
            &cache,
            "pic.png",
            &bytes,
            crate::core::WriteAnnouncement::Entity {
                writer_thread_id: None,
                source: Some("data_api".into()),
                writer: crate::core::artifact_writer::ArtifactWriterOrigin::Known(
                    crate::engine::event_bus::ArtifactWriter::Person,
                ),
            },
        )
        .await
        .expect("write must land");

        let on_disk =
            std::fs::read(dir.path().join(crate::core::ARTIFACTS_DIR).join("pic.png")).unwrap();
        assert_eq!(on_disk, bytes);
    }

    /// Every route that serves a workspace file, against a folder swapped for a
    /// link between the check and the read.
    #[tokio::test]
    async fn no_served_file_follows_a_folder_swapped_for_a_link() {
        use crate::api::permission_requests::tests::permission_test_state;
        use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db};
        use tower::ServiceExt;
        if !in_engine_child(
            "api::data_api::tests::no_served_file_follows_a_folder_swapped_for_a_link",
        )
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let root = workspace.path().to_path_buf();
        let state = permission_test_state(engine, root.clone()).await;
        let app = Router::new()
            .nest_service("/data", static_mount(root.clone()))
            .nest("/api", router())
            .nest("/app", crate::api::apps::ui_router())
            .with_state(state);
        let get = |uri: &'static str| {
            let request = axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let app = app.clone();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (status, String::from_utf8_lossy(&bytes).into_owned())
            }
        };

        for (uri, folder, file) in [
            ("/data/artifacts/a/note.md", "artifacts/a", "note.md"),
            ("/data/artifacts/a/", "artifacts/a", "index.html"),
            ("/api/data/knowhow/a/note.md", "knowhow/a", "note.md"),
            (
                "/api/media/shape?path=artifacts/a/note.md",
                "artifacts/a",
                "note.md",
            ),
            ("/app/todo/", "apps/todo", "index.html"),
            ("/app/todo/note.md", "apps/todo", "note.md"),
            ("/app/todo/artifacts/a/note.md", "artifacts/a", "note.md"),
        ] {
            let folder = root.join("data").join(folder);
            let outside = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(&folder).unwrap();
            for name in ["note.md", "index.html"] {
                std::fs::write(folder.join(name), "ordinary words").unwrap();
                std::fs::write(outside.path().join(name), "hidden words").unwrap();
            }
            let (status, before) = get(uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {before}");

            let aside = root.join("aside");
            let (link, moved) = (folder.clone(), aside.clone());
            let target = outside.path().to_path_buf();
            crate::core::pinned_path::swap_hook::before_next_use(&folder.join(file), move || {
                std::fs::rename(&link, moved).unwrap();
                std::os::unix::fs::symlink(target, link).unwrap();
            });
            let (status, after) = get(uri).await;

            assert!(folder.is_symlink(), "{uri}: the swap never ran");
            assert!(!status.is_success(), "{uri}: {status}");
            assert!(!after.contains("hidden words"), "{uri} leaked: {after}");
            std::fs::remove_file(&folder).unwrap();
            std::fs::rename(&aside, &folder).unwrap();
        }
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_mount_types_ranges_and_redirects_as_a_file_server_does() {
        use axum::http::header;
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        for file in [
            "auth-modules/sign.wasm",
            "artifacts/note.md",
            "artifacts/raw",
        ] {
            touch(tmp.path(), &format!("data/{file}"));
        }
        touch(tmp.path(), "data/artifacts/my site/index.html");
        let app = Router::new().nest_service("/data", static_mount(tmp.path().to_path_buf()));
        let send = |method: &'static str, uri: &'static str, range: Option<&'static str>| {
            let mut request = axum::http::Request::builder().method(method).uri(uri);
            if let Some(range) = range {
                request = request.header(header::RANGE, range);
            }
            let request = request.body(axum::body::Body::empty()).unwrap();
            app.clone().oneshot(request)
        };
        let named = |response: &Response, name: header::HeaderName| {
            let value = response.headers().get(name)?;
            Some(value.to_str().unwrap().to_string())
        };

        for (uri, expected) in [
            ("/data/auth-modules/sign.wasm", "application/wasm"),
            ("/data/artifacts/note.md", "text/markdown"),
            ("/data/artifacts/raw", "application/octet-stream"),
            ("/data/artifacts/my%20site/", "text/html"),
        ] {
            let response = send("GET", uri, None).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            let content_type = named(&response, header::CONTENT_TYPE);
            assert_eq!(content_type.as_deref(), Some(expected), "{uri}");
        }

        let part = send("GET", "/data/artifacts/note.md", Some("bytes=0-0"));
        assert_eq!(part.await.unwrap().status(), StatusCode::PARTIAL_CONTENT);

        let head = send("HEAD", "/data/artifacts/note.md", None).await.unwrap();
        assert_eq!(named(&head, header::CONTENT_LENGTH).as_deref(), Some("1"));

        let folder = send("GET", "/data/artifacts/my%20site?v=2", None);
        let folder = folder.await.unwrap();
        assert_eq!(folder.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            named(&folder, header::LOCATION).as_deref(),
            Some("./my%20site/?v=2")
        );

        let below_a_file = send("GET", "/data/artifacts/note.md/", None).await.unwrap();
        assert_eq!(below_a_file.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn no_data_write_or_delete_reaches_inside_git() {
        use crate::api::permission_requests::tests::{agent_headers, permission_test_state};
        use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db};
        if !in_engine_child("api::data_api::tests::no_data_write_or_delete_reaches_inside_git")
            .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
        let repo = workspace.path().join("data/artifacts/repo");
        let config = repo.join(".git/config");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(&config, "[core]").unwrap();
        std::os::unix::fs::symlink(".git", repo.join("linked")).unwrap();

        for inside in ["artifacts/repo/.git/config", "artifacts/repo/linked/config"] {
            let path = || Path(inside.to_string());
            let body = axum::body::Bytes::from("planted");
            let headers = || agent_headers(None);
            let written = write_data(State(state.clone()), path(), headers(), body).await;
            assert!(!written.status().is_success(), "write {inside}");
            let deleted = delete_data(State(state.clone()), path(), headers()).await;
            assert!(!deleted.status().is_success(), "delete {inside}");
            assert_eq!(std::fs::read_to_string(&config).unwrap(), "[core]");
        }
        let body = axum::body::Bytes::from("target/");
        let ignore = Path("artifacts/repo/.gitignore".to_string());
        let written = write_data(State(state.clone()), ignore, agent_headers(None), body).await;
        assert_eq!(written.status(), StatusCode::OK);
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_put_that_makes_an_app_appear_announces_it_even_if_the_commit_fails() {
        use crate::api::permission_requests::tests::{agent_headers, permission_test_state};
        use crate::engine::event_bus::{BusEvent, SystemEvent};
        use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db};
        if !in_engine_child(
            "api::data_api::tests::a_put_that_makes_an_app_appear_announces_it_even_if_the_commit_fails",
        )
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let mut rx = engine.event_bus.subscribe();
        let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
        let put = |id: &str| {
            write_data(
                State(state.clone()),
                Path(format!("apps/{id}/manifest.json")),
                agent_headers(None),
                axum::body::Bytes::from(r#"{"name":"Clock","description":""}"#),
            )
        };
        assert_eq!(put("clock").await.status(), StatusCode::OK);
        assert_eq!(put("clock").await.status(), StatusCode::OK);
        std::fs::write(workspace.path().join(".git/index.lock"), "").unwrap();
        assert_eq!(
            put("timer").await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );

        let mut created = Vec::new();
        while let Ok(emitted) = rx.try_recv() {
            if let BusEvent::System(SystemEvent::AppCreated { app_id, .. }) = emitted.typed {
                created.push(app_id);
            }
        }
        assert_eq!(created, ["clock", "timer"], "an edit announces nothing");
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn no_data_write_or_delete_follows_a_folder_swapped_for_a_link() {
        use crate::api::permission_requests::tests::{agent_headers, permission_test_state};
        use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db};
        if !in_engine_child(
            "api::data_api::tests::no_data_write_or_delete_follows_a_folder_swapped_for_a_link",
        )
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
        let path = || Path("knowhow/sub/note.md".to_string());
        let write = |text: &'static str| {
            write_data(
                State(state.clone()),
                path(),
                agent_headers(None),
                axum::body::Bytes::from(text),
            )
        };
        assert_eq!(write("first").await.status(), StatusCode::OK);

        let folder = workspace.path().join("data/knowhow/sub");
        let aside = folder.with_extension("aside");
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("note.md");
        std::fs::write(&victim, "keep me").unwrap();
        for delete in [false, true] {
            let (link, moved) = (folder.clone(), aside.clone());
            let target = outside.path().to_path_buf();
            crate::core::pinned_path::swap_hook::before_next_use(
                &folder.join("note.md"),
                move || {
                    std::fs::rename(&link, moved).unwrap();
                    std::os::unix::fs::symlink(target, link).unwrap();
                },
            );
            let response = match delete {
                true => delete_data(State(state.clone()), path(), agent_headers(None)).await,
                false => write("planted").await,
            };

            assert!(folder.is_symlink(), "delete={delete}: the swap never ran");
            assert!(!response.status().is_success(), "delete={delete}");
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
            std::fs::remove_file(&folder).unwrap();
            std::fs::rename(&aside, &folder).unwrap();
        }
        crate::test_support::teardown_test_db(&db).await;
    }

    /// An app's files outside `artifacts/`, and one artifact.
    const KEPT_PATHS: [&str; 2] = ["knowhow/note.md", "artifacts/note.md"];

    async fn answer(response: Response) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn a_data_write_or_delete_keeps_the_old_version_or_changes_nothing() {
        use crate::api::permission_requests::tests::{agent_headers, permission_test_state};
        use crate::test_support::{
            boot_mock_engine, commit_count, git_history, in_engine_child, setup_test_db,
        };
        if !in_engine_child(
            "api::data_api::tests::a_data_write_or_delete_keeps_the_old_version_or_changes_nothing",
        )
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let ws = workspace.path();
        let state = permission_test_state(engine, ws.to_path_buf()).await;
        let act = |path: &str, delete: bool| {
            let (state, path) = (State(state.clone()), Path(path.to_string()));
            async move {
                let headers = agent_headers(None);
                answer(match delete {
                    true => delete_data(state, path, headers).await,
                    false => write_data(state, path, headers, "new".into()).await,
                })
                .await
            }
        };
        let edit = |path: &str, text: &str| {
            let file = ws.join("data").join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };

        for path in KEPT_PATHS {
            for delete in [false, true] {
                let text = format!("an uncommitted edit, delete={delete}");
                edit(path, &text);
                let (status, reply) = act(path, delete).await;
                assert_eq!(status, StatusCode::OK, "{reply}");
                assert!(reply.get("previous_version_kept").is_none(), "{reply}");
                let texts = git_history(ws, &format!("data/{path}"));
                assert!(texts.contains(&text), "{path} lost it: {texts:?}");
            }
            act(path, false).await;
            let before = commit_count(ws);
            act(path, false).await;
            assert_eq!(commit_count(ws), before + 1, "{path}");
        }

        std::fs::write(ws.join("data/.gitignore"), "*.secret.md\n").unwrap();
        for path in ["knowhow/a.secret.md", "artifacts/a.secret.md"] {
            for delete in [false, true] {
                edit(path, "the user's secret");
                let (status, reply) = act(path, delete).await;
                assert_eq!(status, StatusCode::OK, "{reply}");
                assert_eq!(reply["previous_version_kept"], false, "{reply}");
                assert!(reply["note"].as_str().unwrap().contains(path), "{reply}");
                assert!(git_history(ws, &format!("data/{path}")).is_empty());
            }
        }

        std::fs::write(ws.join(".git/index.lock"), "").unwrap();
        for path in KEPT_PATHS {
            edit(path, "still here");
            for delete in [false, true] {
                let (status, reply) = act(path, delete).await;
                assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
                assert!(
                    reply["error"].as_str().unwrap().contains("Nothing was "),
                    "{reply}"
                );
                let now = std::fs::read_to_string(ws.join("data").join(path)).unwrap();
                assert_eq!(now, "still here", "{path} delete={delete}");
            }
        }
        crate::test_support::teardown_test_db(&db).await;
    }
}
