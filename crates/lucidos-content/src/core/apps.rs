use git2::Repository;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::core::keep_before_change::{
    keep_before_change_blocking, CommittedChange, KeptBefore, NotKept, UpcomingChange,
};
use crate::core::pinned_path::PinnedPath;
use crate::core::repository_lock::WorkspaceRepoLock;
use crate::core::system_widgets::{built_in_widget_prefix, has_built_in_prefix};
use crate::engine::event_bus::{BusEvent, EventBusEmitter, EventEmitter, SystemEvent};
use crate::engine::thread_events::MessageOrigin;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppManifest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// INVARIANT: Kept verbatim, so a metadata rewrite never alters what the author
    /// wrote. `AppReveal::from_manifest` reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reveal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reusable: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, AppParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transparent: bool,
}

pub use lucidos_events::core::apps::{AppKind, TileSize, WidgetOrigin, WidgetSize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetTile {
    pub sizes: Vec<WidgetSize>,
    pub transparent: bool,
}

pub fn check_widget_manifest(kind: AppKind, manifest: &AppManifest) -> Result<WidgetTile, String> {
    if kind != AppKind::Widget {
        if manifest.sizes.is_some() {
            return Err("only a widget takes \"sizes\"".into());
        }
        if manifest.transparent {
            return Err("only a widget takes \"transparent\"".into());
        }
        return Ok(WidgetTile {
            sizes: Vec::new(),
            transparent: false,
        });
    }
    let sizes = match &manifest.sizes {
        None => WidgetSize::UNDECLARED.to_vec(),
        Some(names) => parse_widget_sizes(names)?,
    };
    Ok(WidgetTile {
        sizes,
        transparent: manifest.transparent,
    })
}

pub fn parse_widget_sizes(names: &[String]) -> Result<Vec<WidgetSize>, String> {
    if names.is_empty() {
        return Err("\"sizes\" must name at least one size".into());
    }
    let mut sizes = Vec::with_capacity(names.len());
    for name in names {
        let size = WidgetSize::parse(name).ok_or_else(|| {
            format!(
                "\"{name}\" is not a widget size. Use {}",
                WidgetSize::choices()
            )
        })?;
        if sizes.contains(&size) {
            return Err(format!("\"sizes\" names \"{name}\" twice"));
        }
        sizes.push(size);
    }
    Ok(sizes)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaKind {
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppParam {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaKind>,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

fn widget_origin_from_manifest(
    app_id: &str,
    manifest: &AppManifest,
) -> Result<Option<WidgetOrigin>, String> {
    match (&manifest.origin_thread_id, &manifest.origin_plugin_id) {
        (Some(_), Some(_)) => Err(format!(
            "app {app_id} names both an origin thread and an origin plugin"
        )),
        (None, Some(plugin)) => Ok(Some(WidgetOrigin::Plugin {
            origin_plugin_id: plugin.clone(),
        })),
        (Some(raw), None) => Ok(match uuid::Uuid::parse_str(raw) {
            Ok(id) => Some(WidgetOrigin::Thread {
                origin_thread_id: id,
            }),
            Err(_) => {
                log_legacy!(
                    "[Apps] {}: origin_thread_id {:?} is not a uuid",
                    app_id,
                    raw
                );
                None
            }
        }),
        (None, None) => Ok(None),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewAppKind {
    App,
    Widget {
        origin_thread_id: uuid::Uuid,
        sizes: Option<Vec<WidgetSize>>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppReveal {
    #[default]
    OnLoad,
    OnReady,
}

impl AppReveal {
    fn from_manifest(app_id: &str, value: Option<&str>) -> Self {
        match value {
            None | Some("on-load") => Self::OnLoad,
            Some("on-ready") => Self::OnReady,
            Some(other) => {
                log_legacy!(
                    "[Apps] {}: unrecognised manifest reveal {:?}, using on-load",
                    app_id,
                    other
                );
                Self::OnLoad
            }
        }
    }
}

pub const APP_ICON_EXTENSIONS: [&str; 3] = ["svg", "png", "webp"];
pub const APP_ICON_MAX_BYTES: u64 = 512 * 1024;
pub use lucidos_events::core::apps::APP_ICON_DEFAULT_PATH;

/// INVARIANT: The manifest's `icon` when it names a usable image inside `app_dir`, else
/// `None`, and the monogram tile stands in. Usable means a relative path to a
/// regular file with an icon extension, under the size cap. It must resolve
/// inside the folder, even through a symlinked directory.
pub(crate) fn resolve_app_icon(app_dir: &Path, value: Option<&str>) -> Option<String> {
    let raw = value?;
    let relative = Path::new(raw);
    let only_names = relative
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    if raw.is_empty() || crate::core::is_path_traversal(raw) || !only_names {
        return None;
    }
    let extension = relative.extension()?.to_str()?.to_ascii_lowercase();
    if !APP_ICON_EXTENSIONS.contains(&extension.as_str()) {
        return None;
    }
    let path = app_dir.join(relative);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > APP_ICON_MAX_BYTES {
        return None;
    }
    let inside = path
        .canonicalize()
        .ok()?
        .starts_with(app_dir.canonicalize().ok()?);
    inside.then(|| raw.to_string())
}

pub struct AppFiles<'a> {
    pub html: &'a str,
    pub icon_svg: Option<&'a str>,
}

impl<'a> From<&'a str> for AppFiles<'a> {
    fn from(html: &'a str) -> Self {
        Self {
            html,
            icon_svg: None,
        }
    }
}

fn check_icon_svg(svg: &str) -> Result<(), String> {
    if !svg.contains("<svg") {
        return Err("icon_svg must be an SVG document with an <svg> element".to_string());
    }
    if svg.len() as u64 > APP_ICON_MAX_BYTES {
        return Err(format!(
            "icon_svg is {} bytes, over the {} byte cap for an app icon",
            svg.len(),
            APP_ICON_MAX_BYTES
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub reveal: AppReveal,
    pub kind: AppKind,
    #[serde(flatten)]
    pub origin: Option<WidgetOrigin>,
    pub reusable: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, AppParam>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub built_in: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<WidgetSize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transparent: bool,
}

impl App {
    pub fn default_size(&self) -> WidgetSize {
        WidgetSize::default_of(&self.sizes)
    }

    pub fn is_widget(&self) -> bool {
        self.kind == AppKind::Widget
    }

    pub fn origin_thread(&self) -> Option<uuid::Uuid> {
        self.origin.as_ref().and_then(WidgetOrigin::thread)
    }

    pub fn origin_plugin(&self) -> Option<&str> {
        self.origin.as_ref().and_then(WidgetOrigin::plugin)
    }
}

/// The app whose manifest `data_path`, relative to `data/`, is.
pub fn manifest_app_id(data_path: &str) -> Option<&str> {
    let (id, file) = data_path.strip_prefix("apps/")?.split_once('/')?;
    (!id.is_empty() && file == "manifest.json").then_some(id)
}

pub fn app_name_on_disk(workspace_path: &Path, app_id: &str) -> Option<String> {
    let manifest = format!("apps/{app_id}/manifest.json");
    let raw = crate::core::data_access::pin_data_read(workspace_path, &manifest)
        .and_then(|path| path.read_to_string())
        .ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some(manifest.get("name")?.as_str()?.to_string())
}

/// INVARIANT: An engine write that makes an app's manifest appear calls this once
/// the file is on disk, whatever its git commit then does. The app is live from
/// that moment, and the event ends a token grant an earlier app left behind.
pub async fn announce_app_created(
    event_bus: &(impl EventBusEmitter + ?Sized),
    workspace_path: &Path,
    app_id: &str,
    actor: Option<MessageOrigin>,
) {
    let event = SystemEvent::AppCreated {
        app_id: app_id.to_string(),
        name: app_name_on_disk(workspace_path, app_id),
        actor,
    };
    if let Err(e) = event_bus.emit(BusEvent::System(event)).await {
        log_legacy!("[Apps] AppCreated for '{app_id}' failed: {e}");
    }
}

/// INVARIANT: Defence-in-depth: API handlers validate app ids at the boundary
/// (`is_valid_id` in `api/apps.rs`), but `AppManager` is also reached from LLM
/// tool handlers (`engine/tools/apps.rs` passes the model-provided `id`
/// straight through). A `..` segment or absolute path would let the joined
/// path escape `data/apps/` — mirror of the guard in
/// `ArtifactManager::write_artifact`.
fn reject_path_traversal(p: &str) -> Result<(), std::io::Error> {
    if crate::core::is_path_traversal(p) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Path traversal not allowed: {}", p),
        ));
    }
    Ok(())
}

pub struct AppManager {
    workspace_path: PathBuf,
    apps_path: PathBuf,
    system_widgets_path: Option<PathBuf>,
    repo: Mutex<Repository>,
}

pub const RESERVED_APP_ID: &str = concat!(
    "app ids starting '",
    built_in_widget_prefix!(),
    "' are reserved for built-in widgets. Pick another id"
);

pub const BUILT_IN_READ_ONLY: &str = "built-in widgets ship with Lucidos and are read-only. \
     To change one, make a widget or an app of your own from its files";

impl AppManager {
    /// Prepare the repository of a throwaway workspace and open it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn create_for_test(workspace_path: &Path) -> Result<Self, git2::Error> {
        let held = crate::core::repository_lock::held_for_test();
        crate::core::ArtifactManager::prepare_repository(workspace_path, &held)?;
        Self::new(workspace_path)
    }

    /// Open the repository of a workspace. This never creates one, as
    /// [`crate::core::ArtifactManager::new`] explains.
    pub fn new(workspace_path: &Path) -> Result<Self, git2::Error> {
        let apps_path = workspace_path.join("data/apps");
        if let Err(e) = std::fs::create_dir_all(&apps_path) {
            log_legacy!(
                "[Apps] Failed to create apps directory {}: {}",
                apps_path.display(),
                e
            );
        }

        let repo = Repository::open(workspace_path)?;

        Ok(Self {
            workspace_path: workspace_path.to_path_buf(),
            apps_path,
            system_widgets_path: None,
            repo: Mutex::new(repo),
        })
    }

    pub fn with_system_widgets(mut self, dir: Option<PathBuf>) -> Self {
        self.system_widgets_path = dir;
        self
    }

    fn built_in_dir(&self, app_id: &str) -> Option<PathBuf> {
        if !has_built_in_prefix(app_id)
            || crate::core::is_path_traversal(app_id)
            || app_id.contains('/')
        {
            return None;
        }
        let dir = self.system_widgets_path.as_ref()?.join(app_id);
        dir.join("manifest.json").is_file().then_some(dir)
    }

    pub fn is_built_in(&self, app_id: &str) -> bool {
        self.built_in_dir(app_id).is_some()
    }

    pub fn refuse_built_in(&self, app_id: &str) -> Result<(), String> {
        if self.is_built_in(app_id) {
            return Err(format!(
                "Cannot change '{}': {}",
                app_id, BUILT_IN_READ_ONLY
            ));
        }
        Ok(())
    }

    pub fn built_in_data_path(&self, data_path: &str) -> Option<std::io::Result<PinnedPath>> {
        let (app_id, rest) = data_path.strip_prefix("apps/")?.split_once('/')?;
        Some(PinnedPath::resolve(self.built_in_dir(app_id)?.join(rest)))
    }

    /// INVARIANT: Why a write to this data path must be refused, if it must: it is inside
    /// a built-in widget, or it would start a new workspace app under the
    /// reserved `lucidos-` prefix. A workspace app that already holds such an
    /// id stays writable.
    pub fn app_path_write_refusal(&self, data_path: &str) -> Option<&'static str> {
        let app_id = data_path
            .strip_prefix("apps/")
            .map(|rest| rest.split('/').next().unwrap_or(rest))?;
        if self.is_built_in(app_id) {
            return Some(BUILT_IN_READ_ONLY);
        }
        (has_built_in_prefix(app_id) && !self.app_exists(app_id)).then_some(RESERVED_APP_ID)
    }

    fn app_dir(&self, app_id: &str) -> PathBuf {
        self.built_in_dir(app_id)
            .unwrap_or_else(|| self.apps_path.join(app_id))
    }

    pub fn contained_app_dir(&self, app_id: &str) -> Option<PathBuf> {
        self.pin_app_dir(app_id)
            .map(|dir| dir.named().to_path_buf())
    }

    pub fn pin_app_dir(&self, app_id: &str) -> Option<PinnedPath> {
        match self.built_in_dir(app_id) {
            Some(dir) => PinnedPath::resolve(dir).ok(),
            None => crate::core::contained_path::pin_data_contained(
                self.apps_path.parent()?,
                format!("apps/{app_id}"),
            ),
        }
    }

    fn app_write_path(&self, app_id: &str, name: &str) -> Result<PinnedPath, String> {
        let refused =
            |why: &dyn std::fmt::Display| format!("Cannot write 'apps/{app_id}/{name}': {why}");
        let path = self
            .pin_app_dir(app_id)
            .and_then(|dir| crate::core::contained_path::pin_under(&dir, name))
            .ok_or_else(|| refused(&"it leaves the app through a symlink."))?;
        crate::core::data_access::check_data_write(&self.workspace_path, &path)
            .map_err(|e| refused(&e))?;
        Ok(path)
    }

    /// INVARIANT: Runs one write with the workspace repo lock held across its existence
    /// check, its read, its file change and its commit. A merge's
    /// `checkout -f main` runs under the same lock, so it cannot rewrite the
    /// file between the save and the commit.
    async fn under_repo_lock<T>(&self, write: impl FnOnce(&WorkspaceRepoLock) -> T) -> T {
        let held = crate::core::repository_lock::lock_workspace_repo().await;
        write(&held)
    }

    fn keep_before<'held>(
        &self,
        held: &'held WorkspaceRepoLock,
        targets: &[PinnedPath],
        change: UpcomingChange,
    ) -> Result<KeptBefore<'held>, Box<dyn std::error::Error + Send + Sync>> {
        keep_before_change_blocking(&self.workspace_path, held, targets, change)
    }

    fn write_manifest(
        &self,
        held: &WorkspaceRepoLock,
        app_id: &str,
        manifest_path: &PinnedPath,
        manifest: &AppManifest,
        message: &str,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        let text = serde_json::to_string_pretty(manifest)?;
        let targets = std::slice::from_ref(manifest_path);
        let kept = self.keep_before(held, targets, UpcomingChange::Replace)?;
        manifest_path.write(text)?;
        let commit = self.commit(held, &format!("{app_id}/manifest.json"), message)?;
        Ok(kept.finish(commit))
    }

    /// INVARIANT: Stage a single app file and commit.
    /// `app_path` is relative to data/apps/ (e.g., "my-app/index.html").
    ///
    /// The repo lock excludes the engine's other writers. A coding agent's `git`
    /// CLI still races it, so the staging plus commit runs inside
    /// `retry_while_repo_contended`. The repo handle is taken INSIDE the closure
    /// so a retry re-stages onto a freshly reset index.
    pub fn commit(
        &self,
        _held: &WorkspaceRepoLock,
        app_path: &str,
        message: &str,
    ) -> Result<String, git2::Error> {
        super::retry_while_repo_contended(|| {
            let repo = self.repo.lock().unwrap();
            let mut index = repo.index()?;
            let base = super::reset_index_to_head(&repo, &mut index)?;
            let repo_path = format!("data/apps/{}", app_path);
            super::add_path_unless_ignored(&repo, &mut index, &repo_path)?;
            index.write()?;
            super::commit_index(&repo, message, base)
        })
    }

    fn commit_batch(
        &self,
        _held: &WorkspaceRepoLock,
        app_paths: &[String],
        message: &str,
    ) -> Result<String, git2::Error> {
        super::retry_while_repo_contended(|| {
            let repo = self.repo.lock().unwrap();
            let mut index = repo.index()?;
            let base = super::reset_index_to_head(&repo, &mut index)?;
            for p in app_paths {
                let repo_path = format!("data/apps/{}", p);
                super::add_path_unless_ignored(&repo, &mut index, &repo_path)?;
            }
            index.write()?;
            super::commit_index(&repo, message, base)
        })
    }

    fn load_app(&self, app_dir: &Path, built_in: bool) -> Result<App, std::io::Error> {
        let id = app_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        let manifest_path = if built_in {
            PinnedPath::resolve(app_dir.join("manifest.json"))?
        } else {
            crate::core::data_access::pin_data_read(
                &self.workspace_path,
                &format!("apps/{id}/manifest.json"),
            )?
        };
        let content = manifest_path.read_to_string().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                std::io::Error::new(e.kind(), format!("No manifest.json in app: {id}"))
            }
            _ => e,
        })?;
        let manifest: AppManifest = serde_json::from_str(&content).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Invalid manifest.json in app {}: {}", id, e),
            )
        })?;

        let origin = widget_origin_from_manifest(&id, &manifest)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let kind = AppKind::from_manifest(&id, manifest.kind.as_deref());
        let tile = check_widget_manifest(kind, &manifest).unwrap_or_else(|e| {
            log_legacy!("[Apps] {}: {}, using the default tile", id, e);
            WidgetTile {
                sizes: match kind {
                    AppKind::Widget => WidgetSize::UNDECLARED.to_vec(),
                    AppKind::App => Vec::new(),
                },
                transparent: false,
            }
        });
        Ok(App {
            reveal: AppReveal::from_manifest(&id, manifest.reveal.as_deref()),
            kind,
            sizes: tile.sizes,
            transparent: tile.transparent,
            origin,
            reusable: manifest.reusable,
            params: manifest.params,
            built_in,
            id,
            icon: resolve_app_icon(app_dir, manifest.icon.as_deref()),
            name: manifest.name,
            description: manifest.description,
        })
    }

    async fn scan_on_blocking_pool<T, E>(
        self: &Arc<Self>,
        scan: impl FnOnce(&Self) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<std::io::Error> + Send + 'static,
    {
        let manager = Arc::clone(self);
        tokio::task::spawn_blocking(move || scan(&manager))
            .await
            .map_err(std::io::Error::other)?
    }

    pub async fn list_apps_async(self: &Arc<Self>) -> std::io::Result<Vec<App>> {
        self.scan_on_blocking_pool(Self::list_apps).await
    }

    pub async fn list_reusable_widgets_async(self: &Arc<Self>) -> std::io::Result<Vec<App>> {
        self.scan_on_blocking_pool(Self::list_reusable_widgets)
            .await
    }

    pub async fn apps_and_reusable_widgets_async(
        self: &Arc<Self>,
    ) -> std::io::Result<(Vec<App>, Vec<App>)> {
        self.scan_on_blocking_pool(Self::apps_and_reusable_widgets)
            .await
    }

    pub async fn widgets_owned_by_async(
        self: &Arc<Self>,
        thread_ids: &[uuid::Uuid],
    ) -> std::io::Result<Vec<String>> {
        let thread_ids = thread_ids.to_vec();
        self.scan_on_blocking_pool(move |manager| manager.widgets_owned_by(&thread_ids))
            .await
    }

    pub fn list_apps(&self) -> Result<Vec<App>, std::io::Error> {
        Ok(self.apps_and_reusable_widgets()?.0)
    }

    pub fn list_reusable_widgets(&self) -> Result<Vec<App>, std::io::Error> {
        Ok(self.apps_and_reusable_widgets()?.1)
    }

    pub fn apps_and_reusable_widgets(&self) -> Result<(Vec<App>, Vec<App>), std::io::Error> {
        let (widgets, apps): (Vec<App>, Vec<App>) =
            self.list_all()?.into_iter().partition(App::is_widget);
        let reusable: Vec<App> = widgets.into_iter().filter(|w| w.reusable).collect();
        Ok((apps, reusable))
    }

    pub fn widgets_owned_by(
        &self,
        thread_ids: &[uuid::Uuid],
    ) -> Result<Vec<String>, std::io::Error> {
        Ok(self
            .list_all()?
            .into_iter()
            .filter(|app| {
                app.is_widget()
                    && !app.reusable
                    && app.origin_thread().is_some_and(|t| thread_ids.contains(&t))
            })
            .map(|app| app.id)
            .collect())
    }

    /// INVARIANT: Every app folder with a readable manifest, apps and widgets alike, and
    /// every built-in widget, by name and then id. A workspace folder a
    /// built-in shadows is skipped. `read_dir` promises no order, and the apps
    /// list rides the cached system prompt, so an unsorted scan could rewrite
    /// that cache.
    fn list_all(&self) -> Result<Vec<App>, std::io::Error> {
        let mut apps = Vec::new();
        if self.apps_path.exists() {
            self.load_dir(&self.apps_path, false, &mut apps)?;
            apps.retain(|app| !self.is_built_in(&app.id));
        }
        if let Some(dir) = &self.system_widgets_path {
            let mut built_ins = Vec::new();
            self.load_dir(dir, true, &mut built_ins)?;
            apps.extend(
                built_ins
                    .into_iter()
                    .filter(|app| has_built_in_prefix(&app.id)),
            );
        }
        apps.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        Ok(apps)
    }

    fn load_dir(&self, dir: &Path, built_in: bool, apps: &mut Vec<App>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                match self.load_app(&path, built_in) {
                    Ok(app) => apps.push(app),
                    Err(e) => log_legacy!("[Apps] Skipping {}: {}", path.display(), e),
                }
            }
        }
        Ok(())
    }

    pub fn get_app(&self, app_id: &str) -> Result<App, std::io::Error> {
        reject_path_traversal(app_id)?;
        if let Some(dir) = self.built_in_dir(app_id) {
            return self.load_app(&dir, true);
        }
        let app_dir = self.apps_path.join(app_id);
        if !app_dir.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("App not found: {}", app_id),
            ));
        }
        self.load_app(&app_dir, false)
    }

    pub fn app_exists(&self, app_id: &str) -> bool {
        if reject_path_traversal(app_id).is_err() {
            return false;
        }
        self.apps_path.join(app_id).join("manifest.json").exists()
    }

    /// INVARIANT: The app's display name from its manifest, or `None` if it can't be read.
    /// Used to populate the `name` field on `AppCreated`/`AppUpdated`.
    pub fn app_name(&self, app_id: &str) -> Option<String> {
        self.get_app(app_id).ok().map(|a| a.name)
    }

    pub fn app_kind(&self, app_id: &str) -> Option<AppKind> {
        self.get_app(app_id).ok().map(|a| a.kind)
    }

    /// INVARIANT: Create an app on disk (manifest.json, index.html and an optional icon),
    /// commit it to git, and announce it.
    ///
    /// `AppCreated` is what puts the app in every client's list; the emit lives
    /// here rather than at the call site so a second creation path cannot ship
    /// an app nothing can see.
    ///
    /// **Creating is not overwriting.** An id that already exists is refused,
    /// because this call writes only the starting files. A second `create_app`
    /// for a live app would rewrite `index.html` and orphan everything else it
    /// grew: the extra pages, the scripts, the knowhow. That loss is silent, and
    /// most users cannot reach git history to undo it. `ArtifactManager` makes
    /// the same decision in its write path.
    pub async fn create_app<'a>(
        &self,
        event_bus: &dyn EventEmitter,
        app_id: &str,
        name: &str,
        description: &str,
        files: impl Into<AppFiles<'a>>,
        kind: NewAppKind,
    ) -> Result<(PathBuf, CommittedChange), Box<dyn std::error::Error + Send + Sync>> {
        let files = files.into();
        reject_path_traversal(app_id)?;
        if has_built_in_prefix(app_id) {
            return Err(format!("Cannot create '{app_id}': {RESERVED_APP_ID}.").into());
        }
        if let Some(svg) = files.icon_svg {
            check_icon_svg(svg)?;
        }
        let (app_dir, commit) = self
            .under_repo_lock(|held| {
                self.create_app_files(held, app_id, name, description, files, kind)
            })
            .await?;
        announce_app_created(event_bus, &self.workspace_path, app_id, None).await;
        Ok((app_dir, commit?))
    }

    /// The outer error means no app was written, the inner one that its commit failed.
    fn create_app_files(
        &self,
        held: &WorkspaceRepoLock,
        app_id: &str,
        name: &str,
        description: &str,
        files: AppFiles<'_>,
        kind: NewAppKind,
    ) -> Result<
        (PathBuf, Result<CommittedChange, git2::Error>),
        Box<dyn std::error::Error + Send + Sync>,
    > {
        if self.app_exists(app_id) {
            return Err(format!(
                "App '{}' already exists. Creating it again would rewrite index.html and \
                 orphan every other file in it. To change the app, edit its files with \
                 edit_file or write_file under data/apps/{}/ instead.",
                app_id, app_id
            )
            .into());
        }
        let index_path = self.app_write_path(app_id, "index.html")?;
        let manifest_path = self.app_write_path(app_id, "manifest.json")?;
        let icon = files
            .icon_svg
            .map(|svg| {
                self.app_write_path(app_id, APP_ICON_DEFAULT_PATH)
                    .map(|path| (path, svg))
            })
            .transpose()?;
        let app_dir = self.apps_path.join(app_id);
        let (kind, origin_thread_id, sizes) = match kind {
            NewAppKind::App => (AppKind::App, None, None),
            NewAppKind::Widget {
                origin_thread_id,
                sizes,
            } => (
                AppKind::Widget,
                Some(origin_thread_id.to_string()),
                sizes.map(|s| s.iter().map(|s| s.as_str().to_string()).collect()),
            ),
        };
        let manifest = AppManifest {
            name: name.to_string(),
            description: description.to_string(),
            icon: files.icon_svg.map(|_| APP_ICON_DEFAULT_PATH.to_string()),
            reveal: None,
            kind: kind.manifest_value(),
            origin_thread_id,
            origin_plugin_id: None,
            reusable: false,
            params: BTreeMap::new(),
            sizes,
            transparent: false,
        };
        check_widget_manifest(kind, &manifest)?;
        // INVARIANT: The manifest lands LAST, because its presence is what `app_exists`
        // reads and what the guard above refuses on. A create that dies partway
        // leaves a directory that is not an app yet. The next attempt then
        // finishes it, instead of hitting "already exists".
        let manifest_text = serde_json::to_string_pretty(&manifest)?;
        let mut targets = vec![index_path.clone(), manifest_path.clone()];
        targets.extend(icon.iter().map(|(path, _)| path.clone()));
        let kept = self.keep_before(held, &targets, UpcomingChange::Replace)?;
        index_path.write(files.html)?;
        let mut written = vec![format!("{}/index.html", app_id)];
        if let Some((icon_path, svg)) = icon {
            icon_path.write(svg)?;
            written.push(format!("{}/{}", app_id, APP_ICON_DEFAULT_PATH));
        }
        manifest_path.write(manifest_text)?;
        written.push(format!("{}/manifest.json", app_id));

        let commit = self.commit_batch(
            held,
            &written,
            &format!(
                "Create {}: {}",
                match kind {
                    AppKind::App => "app",
                    AppKind::Widget => "widget",
                },
                name
            ),
        );
        Ok((app_dir, commit.map(|commit| kept.finish(commit))))
    }

    pub async fn delete_app(
        &self,
        event_bus: &dyn EventEmitter,
        app_id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        reject_path_traversal(app_id)?;
        self.refuse_built_in(app_id)?;
        let (kind, deleted) = self
            .under_repo_lock(|held| self.remove_app_dir(held, app_id))
            .await?;
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::AppDeleted {
                    app_id: app_id.to_string(),
                    kind,
                    actor,
                }),
                "[Apps] AppDeleted",
            )
            .await;
        Ok(deleted)
    }

    fn remove_app_dir(
        &self,
        held: &WorkspaceRepoLock,
        app_id: &str,
    ) -> Result<(Option<AppKind>, CommittedChange), Box<dyn std::error::Error + Send + Sync>> {
        let app_dir = self.apps_path.join(app_id);
        let is_app_entry = std::fs::symlink_metadata(&app_dir)
            .is_ok_and(|meta| meta.is_dir() || meta.file_type().is_symlink());
        if !is_app_entry || !app_dir.exists() {
            return Err(format!("App not found: {}", app_id).into());
        }
        let kind = self.load_app(&app_dir, false).ok().map(|app| app.kind);
        let folder = self.pin_app_removal(app_id)?;
        let targets = std::slice::from_ref(&folder);
        let kept = self.keep_before(held, targets, UpcomingChange::Delete)?;
        folder.remove_all()?;
        let paths = [format!("data/apps/{}", app_id)];
        let commit = self.commit_removals(held, &paths, &format!("Delete app: {}", app_id))?;
        Ok((kind, kept.finish(commit)))
    }

    fn pin_app_removal(&self, app_path: &str) -> std::io::Result<PinnedPath> {
        crate::core::data_access::pin_data_removal(
            &self.workspace_path,
            &format!("apps/{app_path}"),
        )
    }

    fn commit_removals(
        &self,
        _held: &WorkspaceRepoLock,
        repo_dirs: &[String],
        message: &str,
    ) -> Result<String, git2::Error> {
        super::retry_while_repo_contended(|| {
            let repo = self.repo.lock().unwrap();
            let mut index = repo.index()?;
            let base = super::reset_index_to_head(&repo, &mut index)?;
            for dir in repo_dirs {
                let dir = Path::new(dir);
                if index.get_path(dir, 0).is_some() {
                    index.remove_path(dir)?;
                }
                index.remove_dir(dir, 0)?;
            }
            index.write()?;
            super::commit_index_unless_unchanged(&repo, message, base)
        })
    }

    pub async fn update_app_metadata(
        &self,
        event_bus: &dyn EventEmitter,
        app_id: &str,
        name: &str,
        description: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        reject_path_traversal(app_id)?;
        self.refuse_built_in(app_id)?;
        let saved = self
            .under_repo_lock(
                |held| -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
                    let manifest_path = self.app_write_path(app_id, "manifest.json")?;
                    if !manifest_path.real().exists() {
                        return Err(format!("App not found: {}", app_id).into());
                    }
                    let existing: AppManifest =
                        serde_json::from_str(&manifest_path.read_to_string()?)?;
                    let manifest = AppManifest {
                        name: name.to_string(),
                        description: description.to_string(),
                        ..existing
                    };
                    let message = format!("Update app metadata: {}", name);
                    self.write_manifest(held, app_id, &manifest_path, &manifest, &message)
                },
            )
            .await?;
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::AppUpdated {
                    app_id: app_id.to_string(),
                    name: Some(name.to_string()),
                    actor,
                }),
                "[Apps] AppUpdated",
            )
            .await;
        Ok(saved)
    }

    pub async fn set_widget_reusable(
        &self,
        event_bus: &dyn EventEmitter,
        app_id: &str,
        reusable: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        self.refuse_built_in(app_id)?;
        let (name, saved) = self
            .under_repo_lock(|held| self.write_widget_reusable(held, app_id, reusable))
            .await?;
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::AppUpdated {
                    app_id: app_id.to_string(),
                    name: Some(name),
                    actor,
                }),
                "[Apps] AppUpdated",
            )
            .await;
        Ok(saved)
    }

    fn write_widget_reusable(
        &self,
        held: &WorkspaceRepoLock,
        app_id: &str,
        reusable: bool,
    ) -> Result<(String, CommittedChange), Box<dyn std::error::Error + Send + Sync>> {
        let app = self.get_app(app_id)?;
        if !app.is_widget() {
            return Err(format!("'{}' is an app, not a widget", app_id).into());
        }
        let manifest_path = self.app_write_path(app_id, "manifest.json")?;
        let existing: AppManifest = serde_json::from_str(&manifest_path.read_to_string()?)?;
        if existing.reusable == reusable {
            return Err(format!(
                "Widget '{}' is already {}",
                app_id,
                if reusable { "reusable" } else { "not reusable" }
            )
            .into());
        }
        let manifest = AppManifest {
            reusable,
            ..existing
        };
        let message = format!(
            "{} widget: {}",
            if reusable { "Reuse" } else { "Stop reusing" },
            app.name
        );
        let saved = self.write_manifest(held, app_id, &manifest_path, &manifest, &message)?;
        Ok((app.name, saved))
    }

    /// INVARIANT: Remove the widgets Delete (a thread) takes with it, in one commit, and
    /// announce each one. Returns the ids removed. Only widgets are accepted,
    /// so this can never remove an app. A widget made reusable since the caller
    /// listed it is kept. A folder that fails to go stops the run, but what
    /// already went is still committed and announced.
    pub async fn delete_widgets(
        &self,
        event_bus: &dyn EventEmitter,
        app_ids: &[String],
        actor: Option<MessageOrigin>,
    ) -> Result<(Vec<String>, NotKept), Box<dyn std::error::Error + Send + Sync>> {
        let (removed, not_kept, failure) = self
            .under_repo_lock(|held| self.remove_widget_dirs(held, app_ids))
            .await?;
        for app_id in &removed {
            event_bus
                .emit_or_log(
                    BusEvent::System(SystemEvent::AppDeleted {
                        app_id: app_id.clone(),
                        kind: Some(AppKind::Widget),
                        actor: actor.clone(),
                    }),
                    "[Apps] AppDeleted",
                )
                .await;
        }
        match failure {
            Some(e) => Err(format!(
                "removed {} of {} widgets, then failed: {}",
                removed.len(),
                app_ids.len(),
                e
            )
            .into()),
            None => Ok((removed, not_kept)),
        }
    }

    fn remove_widget_dirs(
        &self,
        held: &WorkspaceRepoLock,
        app_ids: &[String],
    ) -> Result<RemovedWidgets, Box<dyn std::error::Error + Send + Sync>> {
        let mut targets: Vec<&String> = Vec::new();
        for app_id in app_ids {
            self.refuse_built_in(app_id)?;
            let app = self.get_app(app_id)?;
            if !app.is_widget() {
                return Err(format!("'{}' is an app, not a widget", app_id).into());
            }
            if !app.reusable {
                targets.push(app_id);
            }
        }
        let mut removed: Vec<String> = Vec::new();
        let mut failure: Option<std::io::Error> = None;
        let mut folders: Vec<PinnedPath> = Vec::new();
        for app_id in &targets {
            match self.pin_app_removal(app_id) {
                Ok(folder) => folders.push(folder),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        let kept = self.keep_before(held, &folders, UpcomingChange::Delete)?;
        for (app_id, folder) in targets.into_iter().zip(&folders) {
            if let Err(e) = folder.remove_all() {
                failure = Some(e);
                break;
            }
            removed.push(app_id.clone());
        }
        if !removed.is_empty() {
            let dirs: Vec<String> = removed.iter().map(|id| format!("data/apps/{id}")).collect();
            let message = format!("Delete widgets with their thread: {}", removed.join(", "));
            let commit = self.commit_removals(held, &dirs, &message)?;
            log_legacy!("[Apps] Removed widgets {:?} in {}", removed, commit);
        }
        Ok((removed, kept.into_not_kept(), failure))
    }

    pub async fn read_app_source_async(
        self: &Arc<Self>,
        app_id: String,
    ) -> Result<Vec<(String, String)>, Box<dyn std::error::Error + Send + Sync>> {
        self.scan_on_blocking_pool(move |manager| manager.read_app_source(&app_id))
            .await
    }

    pub fn read_app_source(
        &self,
        app_id: &str,
    ) -> Result<Vec<(String, String)>, Box<dyn std::error::Error + Send + Sync>> {
        reject_path_traversal(app_id)?;
        let escapes = || format!("App '{app_id}' resolves outside apps/ through a symlink");
        let app_dir = self.pin_app_dir(app_id).ok_or_else(escapes)?;
        if !app_dir.real().exists() {
            return Err(format!("App not found: {}", app_id).into());
        }

        let file_names = self.list_app_files(app_id);
        let mut result = Vec::new();
        for name in file_names {
            if name == "manifest.json" {
                continue;
            }
            let ext = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if !matches!(
                ext,
                "html" | "htm" | "css" | "js" | "ts" | "json" | "md" | "txt" | "svg"
            ) {
                continue;
            }
            let file =
                crate::core::contained_path::pin_under(&app_dir, &name).ok_or_else(escapes)?;
            if !self.is_built_in(app_id) {
                crate::core::data_access::check_data_read(&self.workspace_path, &file)?;
            }
            let content = file.read_to_string()?;
            result.push((name, content));
        }
        result.sort_by(|a, b| {
            if a.0 == "index.html" {
                std::cmp::Ordering::Less
            } else if b.0 == "index.html" {
                std::cmp::Ordering::Greater
            } else {
                a.0.cmp(&b.0)
            }
        });
        Ok(result)
    }

    pub async fn write_app_source(
        &self,
        event_bus: &dyn EventEmitter,
        app_id: &str,
        files: &[(String, String)],
        actor: Option<MessageOrigin>,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        reject_path_traversal(app_id)?;
        self.refuse_built_in(app_id)?;
        let mut created = false;
        let saved = self
            .under_repo_lock(
                |held| -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
                    let app_dir = self.apps_path.join(app_id);
                    if !app_dir.exists() {
                        return Err(format!("App not found: {}", app_id).into());
                    }
                    let mut writes = Vec::new();
                    for (name, content) in files {
                        if crate::core::is_path_traversal(name) {
                            return Err(format!("Invalid filename: {}", name).into());
                        }
                        writes.push((name, self.app_write_path(app_id, name)?, content));
                    }
                    let targets: Vec<PinnedPath> =
                        writes.iter().map(|(_, path, _)| path.clone()).collect();
                    let kept = self.keep_before(held, &targets, UpcomingChange::Replace)?;
                    let mut git_paths = Vec::new();
                    let had_manifest = self.app_exists(app_id);
                    for (name, file_path, content) in writes {
                        file_path.write(content)?;
                        created |= !had_manifest && self.app_exists(app_id);
                        git_paths.push(format!("{}/{}", app_id, name));
                    }
                    let message = format!("Edit app: {}", app_id);
                    Ok(kept.finish(self.commit_batch(held, &git_paths, &message)?))
                },
            )
            .await;
        if created {
            announce_app_created(event_bus, &self.workspace_path, app_id, actor.clone()).await;
        }
        let saved = saved?;
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::AppUpdated {
                    app_id: app_id.to_string(),
                    name: self.app_name(app_id),
                    actor,
                }),
                "[Apps] AppUpdated",
            )
            .await;
        Ok(saved)
    }

    pub fn manifest_path(&self, app_id: &str) -> PathBuf {
        self.apps_path.join(app_id).join("manifest.json")
    }

    pub fn get_app_path(&self, app_id: &str) -> PathBuf {
        self.app_dir(app_id).join("index.html")
    }

    /// INVARIANT: Recursively list the plain files in an app directory. A symlink is
    /// skipped: a link out of the folder would name host files.
    pub fn list_app_files(&self, app_id: &str) -> Vec<String> {
        let mut files = Vec::new();
        let Some(app_dir) = self.contained_app_dir(app_id) else {
            return files;
        };
        if !app_dir.exists() {
            return files;
        }

        fn walk(dir: &Path, base: &Path, files: &mut Vec<String>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let Ok(file_type) = entry.file_type() else {
                        continue;
                    };
                    let path = entry.path();
                    if file_type.is_dir() {
                        walk(&path, base, files);
                    } else if !file_type.is_file() {
                        continue;
                    } else if let Ok(relative) = path.strip_prefix(base) {
                        files.push(relative.to_string_lossy().to_string());
                    }
                }
            }
        }

        walk(&app_dir, &app_dir, &mut files);
        files
    }

    /// INVARIANT: Delete a single file from an app and commit.
    /// `app_path` is relative to data/apps/ (e.g., "my-app/old-file.js").
    ///
    /// Deliberately silent, and registered as an exemption in
    /// `core::announced_surfaces`: removing one file is not an app lifecycle
    /// change. The caller (`engine/tools/files.rs`) decides whether the deletion
    /// killed the app, by checking whether it took `manifest.json` with it.
    pub fn delete_file_and_commit(
        &self,
        held: &WorkspaceRepoLock,
        app_path: &str,
        message: &str,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        reject_path_traversal(app_path)?;
        if let Some(reason) = self.app_path_write_refusal(&format!("apps/{app_path}")) {
            return Err(reason.into());
        }
        let file = self.pin_app_removal(app_path)?;
        let targets = std::slice::from_ref(&file);
        let kept = self.keep_before(held, targets, UpcomingChange::Delete)?;
        file.remove_file()?;

        // INVARIANT: The file removal above stays outside the retry closure, so a retried
        // attempt only re-stages an already-absent path onto the winner's head.
        // Staging is tolerant and the commit goes through
        // `commit_index_unless_unchanged`, because the writer that won the race
        // may have committed this deletion already.
        let commit = super::retry_while_repo_contended(|| {
            let repo = self.repo.lock().unwrap();
            let mut index = repo.index()?;
            let base = super::reset_index_to_head(&repo, &mut index)?;
            let repo_path = format!("data/apps/{}", app_path);
            let _ = index.remove_path(Path::new(&repo_path));
            index.write()?;
            super::commit_index_unless_unchanged(&repo, message, base)
        })?;
        Ok(kept.finish(commit))
    }
}

/// The ids that went, what was not kept, and what stopped the rest.
type RemovedWidgets = (Vec<String>, NotKept, Option<std::io::Error>);

impl crate::core::store::AppLookup for AppManager {
    fn app_exists(&self, id: &str) -> bool {
        AppManager::app_exists(self, id)
    }

    fn app_summary(&self, id: &str) -> Option<(String, AppKind)> {
        self.get_app(id).ok().map(|app| (app.name, app.kind))
    }
}

pub fn is_valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains("..")
        && !id.contains('/')
        && !id.contains('\\')
        && !id.starts_with('.')
}

#[cfg(test)]
#[path = "apps_keep_tests.rs"]
mod keep_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    #[test]
    fn app_manifest_deserializes() {
        let json = r#"{
            "name": "Varmepumpe Dashboard",
            "description": "Heat pump monitoring and control",
            "icon": "assets/icon.svg"
        }"#;
        let manifest: AppManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.name, "Varmepumpe Dashboard");
        assert_eq!(manifest.description, "Heat pump monitoring and control");
        assert_eq!(manifest.icon.as_deref(), Some("assets/icon.svg"));
    }

    #[test]
    fn app_manifest_ignores_legacy_knowhow_field() {
        let json = r#"{
            "name": "Legacy App",
            "description": "Has a stamped knowhow array",
            "knowhow": ["oura/api-ref", "browser-learning/observation"]
        }"#;
        let manifest: AppManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.name, "Legacy App");
        assert_eq!(manifest.description, "Has a stamped knowhow array");
    }

    #[test]
    fn app_manifest_defaults() {
        let json = r#"{"name": "Minimal App"}"#;
        let manifest: AppManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.name, "Minimal App");
        assert_eq!(manifest.description, "");
        assert!(manifest.icon.is_none());
    }

    #[test]
    fn app_manifest_round_trip() {
        let manifest = AppManifest {
            name: "Test App".to_string(),
            description: "A test application".to_string(),
            icon: Some("assets/icon.png".to_string()),
            reveal: Some("on-ready".to_string()),
            kind: Some("widget".to_string()),
            origin_thread_id: Some(uuid::Uuid::nil().to_string()),
            origin_plugin_id: None,
            reusable: true,
            params: BTreeMap::from([(
                "clip".to_string(),
                AppParam {
                    media: Some(MediaKind::Video),
                    description: "The clip to play".to_string(),
                    required: true,
                },
            )]),
            sizes: Some(vec!["small".to_string(), "medium".to_string()]),
            transparent: true,
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let deserialized: AppManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.params, manifest.params);
        assert_eq!(deserialized.name, manifest.name);
        assert_eq!(deserialized.description, manifest.description);
        assert_eq!(deserialized.icon, manifest.icon);
        assert_eq!(deserialized.reveal, manifest.reveal);
        assert_eq!(deserialized.kind, manifest.kind);
        assert_eq!(deserialized.origin_thread_id, manifest.origin_thread_id);
        assert!(deserialized.reusable);
    }

    #[test]
    fn declared_params_reach_the_app_and_absent_ones_stay_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        write_manifest(
            tmp.path(),
            "player",
            r#"{"name": "Player", "kind": "widget",
                "params": {"clip": {"description": "What to play", "required": true, "media": "video"},
                           "loop": {"description": "Play again at the end"}}}"#,
        );
        write_manifest(tmp.path(), "plain", r#"{"name": "Plain"}"#);

        let player = manager.get_app("player").unwrap();
        assert!(player.params["clip"].required);
        assert_eq!(player.params["clip"].media, Some(MediaKind::Video));
        assert!(serde_json::from_str::<AppParam>(r#"{"media":"other"}"#).is_err());
        assert!(!player.params["loop"].required);
        assert_eq!(player.params["loop"].description, "Play again at the end");

        let plain = serde_json::to_value(manager.get_app("plain").unwrap()).unwrap();
        assert!(plain.get("params").is_none());
    }

    #[cfg(test)]
    fn manifest(json: &str) -> AppManifest {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn the_widget_manifest_check_refuses_every_bad_sizes_shape() {
        let widget = |json: &str| check_widget_manifest(AppKind::Widget, &manifest(json));
        let ok = widget(r#"{"name": "W", "sizes": ["large", "small"], "transparent": true}"#);
        assert_eq!(
            ok,
            Ok(WidgetTile {
                sizes: vec![WidgetSize::Large, WidgetSize::Small],
                transparent: true,
            })
        );
        assert_eq!(
            widget(r#"{"name": "W"}"#).unwrap().sizes,
            WidgetSize::UNDECLARED.to_vec()
        );
        for (json, needle) in [
            (r#"{"name": "W", "sizes": ["huge"]}"#, "not a widget size"),
            (r#"{"name": "W", "sizes": ["small", "small"]}"#, "twice"),
            (r#"{"name": "W", "sizes": []}"#, "at least one"),
        ] {
            let err = widget(json).unwrap_err();
            assert!(err.contains(needle), "{json}: {err}");
        }
        for json in [
            r#"{"name": "A", "sizes": ["small"]}"#,
            r#"{"name": "A", "transparent": true}"#,
        ] {
            let err = check_widget_manifest(AppKind::App, &manifest(json)).unwrap_err();
            assert!(err.contains("only a widget"), "{json}: {err}");
        }
    }

    #[test]
    fn an_undeclared_widget_takes_three_sizes_without_tall_or_xl_and_starts_medium() {
        use WidgetSize::*;
        let mut undeclared = WidgetSize::UNDECLARED.to_vec();
        assert_eq!(WidgetSize::default_of(&undeclared), Medium);
        assert_eq!(WidgetSize::default_of(&[]), Medium);
        undeclared.sort();
        assert_eq!(undeclared, vec![Small, Medium, Large]);
        assert!(!WidgetSize::UNDECLARED.contains(&Tall));
        assert!(!WidgetSize::UNDECLARED.contains(&Xl));
        assert_eq!(WidgetSize::default_of(&[Large, Small]), Large);
    }

    #[test]
    fn a_size_error_names_every_size() {
        assert_eq!(WidgetSize::choices(), "small, medium, large, tall or xl");
    }

    #[test]
    fn tall_fits_after_large_and_before_xl() {
        use WidgetSize::*;
        assert_eq!(Tall.fit(&[Large, Medium, Small]), Large);
        assert_eq!(Tall.fit(&[Xl, Large]), Large);
        assert_eq!(Tall.fit(&[Xl, Tall, Small]), Tall);
        assert_eq!(Large.fit(&[Medium, Tall, Xl]), Medium);
    }

    #[test]
    fn a_manifest_may_declare_tall_and_xl() {
        let names = |sizes: &[&str]| sizes.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_widget_sizes(&names(&["medium", "tall", "xl"])).unwrap(),
            vec![WidgetSize::Medium, WidgetSize::Tall, WidgetSize::Xl]
        );
        let err = parse_widget_sizes(&names(&["huge"])).unwrap_err();
        assert!(err.contains("xl"), "{err}");
        for size in WidgetSize::ALL {
            assert_eq!(TileSize::from(size).widget_size(), Some(size));
            assert_eq!(WidgetSize::parse(size.as_str()), Some(size));
        }
    }

    #[test]
    fn a_widget_loads_its_sizes_and_a_bad_list_falls_back_to_the_undeclared_three() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        write_manifest(
            tmp.path(),
            "clock",
            r#"{"name": "Clock", "kind": "widget", "sizes": ["small", "large"], "transparent": true}"#,
        );
        write_manifest(
            tmp.path(),
            "legacy",
            r#"{"name": "Legacy", "kind": "widget"}"#,
        );
        write_manifest(
            tmp.path(),
            "typo",
            r#"{"name": "Typo", "kind": "widget", "sizes": ["smal"]}"#,
        );
        write_manifest(tmp.path(), "plain", r#"{"name": "Plain"}"#);

        let clock = manager.get_app("clock").unwrap();
        assert_eq!(clock.sizes, vec![WidgetSize::Small, WidgetSize::Large]);
        assert_eq!(clock.default_size(), WidgetSize::Small);
        assert!(clock.transparent);
        let legacy = manager.get_app("legacy").unwrap();
        assert_eq!(legacy.sizes, WidgetSize::UNDECLARED.to_vec());
        assert_eq!(legacy.default_size(), WidgetSize::Medium);
        assert_eq!(
            manager.get_app("typo").unwrap().sizes,
            WidgetSize::UNDECLARED.to_vec()
        );
        let plain = serde_json::to_value(manager.get_app("plain").unwrap()).unwrap();
        assert!(plain.get("sizes").is_none() && plain.get("transparent").is_none());
    }

    #[test]
    fn an_undeclared_size_fits_the_nearest_smaller_then_larger() {
        use WidgetSize::*;
        assert_eq!(Medium.fit(&[Small, Medium]), Medium);
        assert_eq!(Large.fit(&[Small, Medium]), Medium);
        assert_eq!(Medium.fit(&[Small, Large]), Small);
        assert_eq!(Small.fit(&[Medium, Large]), Medium);
        assert_eq!(Medium.fit(&[Large]), Large);
        assert_eq!(Xl.fit(&[Small, Medium, Large]), Large);
        assert_eq!(Xl.fit(&[Small, Medium]), Medium);
        assert_eq!(Large.fit(&[Small, Xl]), Small);
        assert_eq!(Small.fit(&[Xl]), Xl);
    }

    #[tokio::test]
    async fn create_app_writes_a_widgets_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let bus = crate::test_support::MockEventEmitter::new();
        manager
            .create_app(
                &bus,
                "clock",
                "Clock",
                "",
                "<h1>c",
                NewAppKind::Widget {
                    origin_thread_id: uuid::Uuid::nil(),
                    sizes: Some(vec![WidgetSize::Small, WidgetSize::Medium]),
                },
            )
            .await
            .unwrap();
        let clock = manager.get_app("clock").unwrap();
        assert_eq!(clock.sizes, vec![WidgetSize::Small, WidgetSize::Medium]);
    }

    #[cfg(test)]
    fn write_manifest(ws: &Path, app_id: &str, json: &str) {
        let dir = ws.join("data/apps").join(app_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.json"), json).unwrap();
    }

    #[test]
    fn apps_list_by_name_whatever_order_their_folders_were_made_in() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        for (id, name) in [("zeta", "Zeta"), ("alpha", "Alpha"), ("mid", "Mid")] {
            write_manifest(tmp.path(), id, &format!(r#"{{"name": "{name}"}}"#));
        }
        let names: Vec<String> = manager
            .list_apps()
            .unwrap()
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, ["Alpha", "Mid", "Zeta"]);
    }

    #[test]
    fn reveal_reads_from_the_manifest_and_defaults_to_on_load() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        write_manifest(tmp.path(), "plain", r#"{"name": "Plain"}"#);
        write_manifest(
            tmp.path(),
            "waits",
            r#"{"name": "Waits", "reveal": "on-ready"}"#,
        );
        write_manifest(
            tmp.path(),
            "explicit",
            r#"{"name": "Explicit", "reveal": "on-load"}"#,
        );

        assert_eq!(manager.get_app("plain").unwrap().reveal, AppReveal::OnLoad);
        assert_eq!(manager.get_app("waits").unwrap().reveal, AppReveal::OnReady);
        assert_eq!(
            manager.get_app("explicit").unwrap().reveal,
            AppReveal::OnLoad
        );
    }

    #[test]
    fn an_unrecognised_reveal_still_lists_the_app_as_on_load() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        write_manifest(
            tmp.path(),
            "typo",
            r#"{"name": "Typo", "reveal": "onready"}"#,
        );

        let apps = manager.list_apps().unwrap();
        let typo = apps.iter().find(|a| a.id == "typo").expect("still listed");
        assert_eq!(typo.reveal, AppReveal::OnLoad);
    }

    #[test]
    fn the_api_shape_carries_reveal_in_kebab_case() {
        let app = App {
            id: "waits".to_string(),
            name: "Waits".to_string(),
            description: String::new(),
            icon: None,
            reveal: AppReveal::OnReady,
            kind: AppKind::App,
            origin: None,
            reusable: false,
            params: BTreeMap::new(),
            built_in: false,
            sizes: Vec::new(),
            transparent: false,
        };
        let json = serde_json::to_value(&app).unwrap();
        assert_eq!(json["reveal"], "on-ready");
    }

    #[test]
    fn a_widget_has_exactly_one_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let thread = uuid::Uuid::new_v4();
        write_manifest(
            tmp.path(),
            "board",
            r#"{"name": "Board", "kind": "widget", "reusable": true, "origin_plugin_id": "habit-tracker"}"#,
        );
        write_manifest(
            tmp.path(),
            "both",
            &serde_json::json!({
                "name": "Both", "kind": "widget",
                "origin_thread_id": thread.to_string(), "origin_plugin_id": "habit-tracker",
            })
            .to_string(),
        );

        let board = manager.get_app("board").unwrap();
        assert_eq!(board.origin_plugin(), Some("habit-tracker"));
        assert_eq!(board.origin_thread(), None);
        let wire = serde_json::to_value(&board).unwrap();
        assert_eq!(wire["origin_plugin_id"], "habit-tracker");
        assert!(wire.get("origin_thread_id").is_none());

        let both = manager.get_app("both").unwrap_err();
        assert_eq!(both.kind(), std::io::ErrorKind::InvalidData);
        assert!(manager.widgets_owned_by(&[thread]).unwrap().is_empty());
    }

    #[test]
    fn only_a_usable_image_path_in_the_folder_becomes_the_icon() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let outside = tmp.path().join("outside.svg");
        std::fs::write(&outside, "<svg/>").unwrap();
        let oversize = vec![b'x'; APP_ICON_MAX_BYTES as usize + 1];
        let cases: [(&str, Option<&str>); 9] = [
            ("\u{1F321}", None),
            ("thermometer", None),
            ("../outside.svg", None),
            (outside.to_str().unwrap(), None),
            ("assets/missing.svg", None),
            ("assets/big.png", None),
            ("assets/anim.gif", None),
            ("assets", None),
            ("assets/icon.svg", Some("assets/icon.svg")),
        ];
        for (n, (value, expected)) in cases.iter().enumerate() {
            let id = format!("app-{n}");
            write_manifest(
                tmp.path(),
                &id,
                &serde_json::json!({ "name": "A", "icon": value }).to_string(),
            );
            let assets = tmp.path().join("data/apps").join(&id).join("assets");
            std::fs::create_dir_all(&assets).unwrap();
            std::fs::write(assets.join("icon.svg"), "<svg/>").unwrap();
            std::fs::write(assets.join("anim.gif"), "GIF89a").unwrap();
            std::fs::write(assets.join("big.png"), &oversize).unwrap();
            let icon = manager.get_app(&id).unwrap().icon;
            assert_eq!(icon.as_deref(), *expected, "icon {value:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_folder_is_never_the_icon() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let secret_dir = tmp.path().join("secret");
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::write(secret_dir.join("key.svg"), "<svg/>").unwrap();

        write_manifest(
            tmp.path(),
            "file-link",
            r#"{"name": "F", "icon": "key.svg"}"#,
        );
        symlink(
            secret_dir.join("key.svg"),
            tmp.path().join("data/apps/file-link/key.svg"),
        )
        .unwrap();
        write_manifest(
            tmp.path(),
            "dir-link",
            r#"{"name": "D", "icon": "assets/key.svg"}"#,
        );
        symlink(&secret_dir, tmp.path().join("data/apps/dir-link/assets")).unwrap();

        assert_eq!(manager.get_app("file-link").unwrap().icon, None);
        assert_eq!(manager.get_app("dir-link").unwrap().icon, None);
    }

    #[cfg(unix)]
    #[test]
    fn app_source_never_reads_through_a_symlink() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();

        write_manifest(tmp.path(), "linked", r#"{"name": "L"}"#);
        let app = tmp.path().join("data/apps/linked");
        std::fs::write(app.join("index.html"), "<p>").unwrap();
        symlink(outside.path().join("secret.txt"), app.join("leak.txt")).unwrap();
        symlink(outside.path(), app.join("notes")).unwrap();
        symlink(outside.path(), tmp.path().join("data/apps/whole")).unwrap();

        let names: Vec<String> = manager
            .read_app_source("linked")
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, vec!["index.html"]);
        assert!(manager.read_app_source("whole").is_err());
        assert!(manager.list_app_files("whole").is_empty());
        assert_eq!(manager.contained_app_dir("whole"), None);
    }

    #[cfg(unix)]
    #[test]
    fn no_manifest_or_source_is_read_from_outside_the_app() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("manifest.json"),
            r#"{"name": "Secret"}"#,
        )
        .unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("data/apps/linked")).unwrap();
        assert!(manager.get_app("linked").is_err());
        assert!(manager.list_all().unwrap().is_empty());

        for (id, file) in [("one", "manifest.json"), ("two", "index.html")] {
            write_manifest(tmp.path(), id, r#"{"name": "Mine"}"#);
            std::fs::write(
                tmp.path().join("data/apps").join(id).join("index.html"),
                "<p>",
            )
            .unwrap();
            let app = SwappedApp::arm(tmp.path(), id, &format!("{id}/{file}"), 0);
            let refused = match file {
                "manifest.json" => manager.get_app(id).is_err(),
                _ => manager.read_app_source(id).is_err(),
            };
            assert!(refused, "{file} was read through the link");
            app.assert_untouched(file);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_apps_folder_holds_no_contained_app() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(outside.path().join("todo")).unwrap();
        std::fs::create_dir_all(tmp.path().join("data")).unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("data/apps")).unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();

        assert_eq!(manager.contained_app_dir("todo"), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_app_never_writes_through_a_planted_link() {
        use std::os::unix::fs::symlink;
        for (link, target) in [
            ("index.html", "victim.txt"),
            ("assets/icon.svg", "victim.txt"),
            ("assets", ""),
            ("manifest.json", "missing.json"),
        ] {
            let bus = crate::test_support::MockEventEmitter::new();
            let tmp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("victim.txt"), "keep me").unwrap();
            std::fs::write(outside.path().join("icon.svg"), "keep me").unwrap();
            let manager = AppManager::create_for_test(tmp.path()).unwrap();
            let app_dir = tmp.path().join("data/apps/planted");
            let link_path = app_dir.join(link);
            std::fs::create_dir_all(link_path.parent().unwrap()).unwrap();
            symlink(outside.path().join(target), &link_path).unwrap();

            let files = AppFiles {
                html: "<h1>planted",
                icon_svg: Some("<svg viewBox=\"0 0 1 1\"/>"),
            };
            let result = manager
                .create_app(&bus, "planted", "Planted", "", files, NewAppKind::App)
                .await;

            for file in ["victim.txt", "icon.svg"] {
                assert_eq!(
                    std::fs::read_to_string(outside.path().join(file)).unwrap(),
                    "keep me",
                    "{link}: wrote through the link"
                );
            }
            assert!(
                !outside.path().join("missing.json").exists(),
                "{link}: created the link's target"
            );
            assert!(result.is_err(), "{link}: the create must be refused");
            assert!(app_created_ids(&bus).is_empty(), "{link}: announced an app");
            if link != "index.html" {
                assert!(
                    !app_dir.join("index.html").exists(),
                    "{link}: a refused create wrote part of the app"
                );
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_app_refuses_a_linked_app_folder() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("data/apps/planted")).unwrap();

        let result = manager
            .create_app(
                &bus,
                "planted",
                "Planted",
                "",
                "<h1>planted",
                NewAppKind::App,
            )
            .await;

        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            0,
            "the app landed outside data/apps"
        );
        assert!(result.is_err(), "the create must be refused");
        assert!(app_created_ids(&bus).is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_app_source_edit_never_writes_through_a_planted_link() {
        use std::os::unix::fs::symlink;
        for linked in ["linked.txt", "notes/victim.txt"] {
            let bus = crate::test_support::MockEventEmitter::new();
            let tmp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let victim = outside.path().join("victim.txt");
            std::fs::write(&victim, "keep me").unwrap();
            let manager = AppManager::create_for_test(tmp.path()).unwrap();
            write_manifest(tmp.path(), "todo", r#"{"name": "Todo"}"#);
            let app_dir = tmp.path().join("data/apps/todo");
            std::fs::write(app_dir.join("index.html"), "before").unwrap();
            symlink(&victim, app_dir.join("linked.txt")).unwrap();
            symlink(outside.path(), app_dir.join("notes")).unwrap();

            let files = vec![
                ("index.html".to_string(), "after".to_string()),
                (linked.to_string(), "planted".to_string()),
            ];
            let result = manager.write_app_source(&bus, "todo", &files, None).await;

            assert_eq!(
                std::fs::read_to_string(&victim).unwrap(),
                "keep me",
                "{linked}: wrote through the link"
            );
            assert!(result.is_err(), "{linked}: the edit must be refused");
            assert_eq!(
                std::fs::read_to_string(app_dir.join("index.html")).unwrap(),
                "before",
                "{linked}: a refused edit wrote part of its files"
            );
            assert!(bus.emitted().is_empty(), "{linked}: announced an edit");
        }
    }

    #[cfg(all(test, unix))]
    fn clock_with_a_linked_manifest(ws: &Path, target: &Path) -> String {
        let manifest = format!(
            r#"{{"name": "Clock", "kind": "widget", "origin_thread_id": "{}"}}"#,
            uuid::Uuid::nil()
        );
        std::fs::write(target, &manifest).unwrap();
        let app_dir = ws.join("data/apps/clock");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::os::unix::fs::symlink(target, app_dir.join("manifest.json")).unwrap();
        manifest
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_metadata_update_never_writes_through_a_linked_manifest() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("manifest.json");
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let before = clock_with_a_linked_manifest(tmp.path(), &target);

        let result = manager
            .update_app_metadata(&bus, "clock", "Renamed", "", None)
            .await;

        assert_eq!(std::fs::read_to_string(&target).unwrap(), before);
        assert!(result.is_err(), "the rename must be refused");
        assert!(bus.emitted().is_empty(), "announced a refused rename");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_reuse_switch_never_writes_through_a_linked_manifest() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("manifest.json");
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let before = clock_with_a_linked_manifest(tmp.path(), &target);

        let result = manager.set_widget_reusable(&bus, "clock", true, None).await;

        assert_eq!(std::fs::read_to_string(&target).unwrap(), before);
        assert!(result.is_err(), "the switch must be refused");
        assert!(bus.emitted().is_empty(), "announced a refused switch");
    }

    /// The app folder `id`, swapped for a link to a copy of it once checked.
    #[cfg(test)]
    struct SwappedApp {
        folder: PathBuf,
        outside: tempfile::TempDir,
    }

    #[cfg(test)]
    impl SwappedApp {
        fn arm(ws: &Path, id: &str, used: &str, nth: usize) -> Self {
            let folder = ws.join("data/apps").join(id);
            let outside = tempfile::tempdir().unwrap();
            for name in ["index.html", "manifest.json"] {
                if let Ok(bytes) = std::fs::read(folder.join(name)) {
                    std::fs::write(outside.path().join(name), bytes).unwrap();
                }
            }
            let (link, target) = (folder.clone(), outside.path().to_path_buf());
            let used = ws.join("data/apps").join(used);
            crate::core::pinned_path::swap_hook::before_use(&used, nth, move || {
                std::fs::rename(&link, link.with_extension("aside")).unwrap();
                std::os::unix::fs::symlink(target, link).unwrap();
            });
            Self { folder, outside }
        }

        fn assert_untouched(&self, what: &str) {
            let aside = self.folder.with_extension("aside");
            assert!(aside.is_dir(), "{what}: the swap never ran");
            for name in ["index.html", "manifest.json"] {
                assert_eq!(
                    std::fs::read(self.outside.path().join(name)).ok(),
                    std::fs::read(aside.join(name)).ok(),
                    "{what} changed {name} through the link"
                );
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_app_write_or_file_delete_follows_a_swapped_app_folder() {
        for what in ["create", "edit", "rename", "reuse", "delete file"] {
            let bus = crate::test_support::MockEventEmitter::new();
            let tmp = tempfile::tempdir().unwrap();
            let manager = AppManager::create_for_test(tmp.path()).unwrap();
            app_and_widget(&manager, &bus).await;
            std::fs::create_dir_all(tmp.path().join("data/apps/fresh")).unwrap();
            let announced = bus.emitted().len();
            let arm = |id: &str, file: &str| {
                let after_the_listing = usize::from(what == "reuse");
                SwappedApp::arm(tmp.path(), id, &format!("{id}/{file}"), after_the_listing)
            };

            let (app, refused) = match what {
                "create" => {
                    let app = arm("fresh", "index.html");
                    let made = manager
                        .create_app(&bus, "fresh", "Fresh", "", "<h1>new", NewAppKind::App)
                        .await;
                    (app, made.is_err())
                }
                "edit" => {
                    let app = arm("fare-grid", "index.html");
                    let files = [("index.html".to_string(), "planted".to_string())];
                    let saved = manager
                        .write_app_source(&bus, "fare-grid", &files, None)
                        .await;
                    (app, saved.is_err())
                }
                "rename" => {
                    let app = arm("fare-grid", "manifest.json");
                    let renamed = manager
                        .update_app_metadata(&bus, "fare-grid", "New", "", None)
                        .await;
                    (app, renamed.is_err())
                }
                "reuse" => {
                    let app = arm("fare-grid", "manifest.json");
                    let switched = manager
                        .set_widget_reusable(&bus, "fare-grid", true, None)
                        .await;
                    (app, switched.is_err())
                }
                _ => {
                    let app = arm("habit-tracker", "index.html");
                    let held = crate::core::repository_lock::lock_workspace_repo().await;
                    let gone =
                        manager.delete_file_and_commit(&held, "habit-tracker/index.html", "delete");
                    (app, gone.is_err())
                }
            };

            assert!(refused, "{what} must be refused");
            app.assert_untouched(what);
            assert_eq!(bus.emitted().len(), announced, "{what} was announced");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deleting_an_app_or_widget_never_follows_a_swapped_folder() {
        for widget in [false, true] {
            let bus = crate::test_support::MockEventEmitter::new();
            let tmp = tempfile::tempdir().unwrap();
            let manager = AppManager::create_for_test(tmp.path()).unwrap();
            app_and_widget(&manager, &bus).await;
            let id = if widget { "fare-grid" } else { "habit-tracker" };

            let app = SwappedApp::arm(tmp.path(), id, id, 0);
            let deleted = if widget {
                let ids = [id.to_string()];
                manager.delete_widgets(&bus, &ids, None).await.map(drop)
            } else {
                manager.delete_app(&bus, id, None).await.map(drop)
            };

            deleted.expect("the link itself is what goes");
            app.assert_untouched(id);
            assert!(!app.folder.is_symlink(), "{id}: the link must be gone");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deleting_an_app_never_follows_a_swapped_apps_folder() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        app_and_widget(&manager, &bus).await;
        let outside = tempfile::tempdir().unwrap();
        let kept = outside.path().join("habit-tracker");
        std::fs::create_dir(&kept).unwrap();
        std::fs::write(kept.join("keep.txt"), "keep me").unwrap();
        let (apps, target) = (tmp.path().join("data/apps"), outside.path().to_path_buf());
        let link = apps.clone();
        crate::core::pinned_path::swap_hook::before_next_use(
            &apps.join("habit-tracker"),
            move || {
                std::fs::rename(&link, link.with_extension("aside")).unwrap();
                std::os::unix::fs::symlink(target, link).unwrap();
            },
        );

        let deleted = manager.delete_app(&bus, "habit-tracker", None).await;

        assert!(apps.is_symlink(), "the swap never ran");
        assert!(deleted.is_err(), "the delete must be refused");
        assert!(kept.join("keep.txt").exists(), "deleted through the link");
    }

    #[tokio::test]
    async fn create_app_writes_the_icon_and_names_it_in_the_manifest() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let files = AppFiles {
            html: "<h1>hi",
            icon_svg: Some("<svg viewBox=\"0 0 1 1\"/>"),
        };
        manager
            .create_app(&bus, "drawn", "Drawn", "", files, NewAppKind::App)
            .await
            .unwrap();

        let app = manager.get_app("drawn").unwrap();
        assert_eq!(app.icon.as_deref(), Some(APP_ICON_DEFAULT_PATH));
        let repo = Repository::open(tmp.path()).unwrap();
        let tree = repo.head().unwrap().peel_to_tree().unwrap();
        assert!(tree
            .get_path(Path::new("data/apps/drawn/assets/icon.svg"))
            .is_ok());
    }

    #[tokio::test]
    async fn create_app_refuses_an_icon_it_could_never_show() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let oversize = format!("<svg>{}</svg>", "x".repeat(APP_ICON_MAX_BYTES as usize));
        for svg in ["\u{1F321}", oversize.as_str()] {
            let files = AppFiles {
                html: "<h1>hi",
                icon_svg: Some(svg),
            };
            let result = manager
                .create_app(&bus, "refused", "R", "", files, NewAppKind::App)
                .await;
            assert!(result.is_err());
            assert!(!manager.app_exists("refused"));
        }
    }

    /// INVARIANT: The rewrite rebuilds the manifest from its known fields, so a field it
    /// forgot would be dropped by a rename.
    #[tokio::test]
    async fn a_metadata_update_keeps_the_reveal_opt_in() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        manager
            .create_app(&bus, "waits", "Waits", "", "<h1>hi", NewAppKind::App)
            .await
            .unwrap();
        write_manifest(
            tmp.path(),
            "waits",
            r#"{"name": "Waits", "reveal": "on-ready"}"#,
        );

        manager
            .update_app_metadata(&bus, "waits", "Waits Renamed", "New", None)
            .await
            .unwrap();

        let app = manager.get_app("waits").unwrap();
        assert_eq!(app.name, "Waits Renamed");
        assert_eq!(app.reveal, AppReveal::OnReady);
    }

    #[tokio::test]
    async fn path_validation_rejects_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let manager = AppManager::create_for_test(ws).unwrap();

        let app_dir = ws.join("data/apps/test-app");
        std::fs::create_dir_all(&app_dir).unwrap();

        let bus = crate::test_support::MockEventEmitter::new();
        let files = vec![("../etc/passwd".to_string(), "bad".to_string())];
        let result = manager
            .write_app_source(&bus, "test-app", &files, None)
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid filename"));

        let files = vec![("foo/../../etc/passwd".to_string(), "bad".to_string())];
        let result = manager
            .write_app_source(&bus, "test-app", &files, None)
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid filename"));
    }

    #[tokio::test]
    async fn path_validation_rejects_traversal_in_app_id() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();

        let bus = crate::test_support::MockEventEmitter::new();
        let result = manager
            .create_app(
                &bus,
                "../escaped",
                "Evil",
                "",
                "<html></html>",
                NewAppKind::App,
            )
            .await;
        assert!(result.is_err());
        assert!(!tmp.path().join("data/escaped").exists());

        assert!(manager.delete_app(&bus, "../..", None).await.is_err());
        assert!(manager.get_app("../..").is_err());
        assert!(!manager.app_exists("../.."));
    }

    #[tokio::test]
    async fn path_validation_rejects_absolute() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let manager = AppManager::create_for_test(ws).unwrap();

        let app_dir = ws.join("data/apps/test-app");
        std::fs::create_dir_all(&app_dir).unwrap();

        let bus = crate::test_support::MockEventEmitter::new();
        let files = vec![("/etc/passwd".to_string(), "bad".to_string())];
        let result = manager
            .write_app_source(&bus, "test-app", &files, None)
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid filename"));

        let files = vec![(
            "\\Windows\\System32\\evil.dll".to_string(),
            "bad".to_string(),
        )];
        let result = manager
            .write_app_source(&bus, "test-app", &files, None)
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid filename"));
    }

    #[cfg(test)]
    fn app_created_ids(bus: &crate::test_support::MockEventEmitter) -> Vec<String> {
        let mut ids = Vec::new();
        for event in bus.emitted() {
            if let BusEvent::System(SystemEvent::AppCreated { app_id, .. }) = event {
                ids.push(app_id);
            }
        }
        ids
    }

    #[cfg(test)]
    fn block_commits(workspace: &Path) {
        std::fs::write(workspace.join(".git/index.lock"), "").unwrap();
    }

    #[tokio::test]
    async fn an_app_whose_commit_fails_is_still_announced() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        std::fs::create_dir_all(tmp.path().join("data/apps/bare")).unwrap();
        block_commits(tmp.path());

        manager
            .create_app(&bus, "clock", "Clock", "Time", "<h1>", NewAppKind::App)
            .await
            .expect_err("the commit is blocked");
        assert!(manager.app_exists("clock"));
        assert_eq!(app_created_ids(&bus), ["clock"]);

        let manifest = r#"{"name":"Bare","description":""}"#.to_string();
        manager
            .write_app_source(&bus, "bare", &[("manifest.json".into(), manifest)], None)
            .await
            .expect_err("the commit is blocked");
        assert_eq!(app_created_ids(&bus), ["clock", "bare"]);
    }

    #[test]
    fn a_manifest_linked_out_of_the_workspace_gives_no_name() {
        let (tmp, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let app = tmp.path().join("data/apps/clock");
        std::fs::create_dir_all(&app).unwrap();
        let manifest = app.join("manifest.json");
        std::fs::write(&manifest, r#"{"name":"Clock"}"#).unwrap();
        assert_eq!(
            app_name_on_disk(tmp.path(), "clock").as_deref(),
            Some("Clock")
        );

        let private = outside.path().join("private.json");
        std::fs::write(&private, r#"{"name":"Private"}"#).unwrap();
        std::fs::remove_file(&manifest).unwrap();
        std::os::unix::fs::symlink(&private, &manifest).unwrap();
        assert_eq!(app_name_on_disk(tmp.path(), "clock"), None);
    }

    #[tokio::test]
    async fn create_app_refuses_an_id_that_already_exists() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();

        manager
            .create_app(
                &bus,
                "habit-tracker",
                "Habit Tracker",
                "Habits",
                "<h1>v1",
                NewAppKind::App,
            )
            .await
            .expect("first create");

        let app_dir = tmp.path().join("data/apps/habit-tracker");
        let sibling = app_dir.join("stats.html");
        std::fs::write(&sibling, "<h1>stats").unwrap();

        let err = manager
            .create_app(
                &bus,
                "habit-tracker",
                "Habit Tracker",
                "Habits",
                "<h1>v2",
                NewAppKind::App,
            )
            .await
            .expect_err("re-creating a live app must be refused");
        let err = err.to_string();
        assert!(err.contains("habit-tracker"), "names the id: {err}");
        assert!(err.contains("already exists"), "got: {err}");
        assert!(err.contains("edit_file"), "names the recovery: {err}");

        assert_eq!(
            std::fs::read_to_string(app_dir.join("index.html")).unwrap(),
            "<h1>v1",
            "the live index.html must survive"
        );
        assert_eq!(
            std::fs::read_to_string(&sibling).unwrap(),
            "<h1>stats",
            "the sibling page must survive"
        );
        assert_eq!(
            app_created_ids(&bus),
            vec!["habit-tracker".to_string()],
            "the refusal path must not announce a second creation"
        );
    }

    #[tokio::test]
    async fn create_app_still_finishes_a_manifest_less_directory() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();

        let app_dir = tmp.path().join("data/apps/half-built");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("notes.md"), "scaffolding").unwrap();
        assert!(!manager.app_exists("half-built"));

        manager
            .create_app(
                &bus,
                "half-built",
                "Half Built",
                "",
                "<h1>done",
                NewAppKind::App,
            )
            .await
            .expect("a directory without a manifest is not an app yet");

        assert!(manager.app_exists("half-built"));
        assert_eq!(app_created_ids(&bus), vec!["half-built".to_string()]);
        assert!(app_dir.join("notes.md").exists(), "scaffolding survives");
    }

    #[tokio::test]
    async fn create_app_can_be_retried_after_a_failed_attempt() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();

        let app_dir = tmp.path().join("data/apps/habit-tracker");
        std::fs::create_dir_all(app_dir.join("index.html")).unwrap();

        manager
            .create_app(
                &bus,
                "habit-tracker",
                "Habit Tracker",
                "Habits",
                "<h1>v1",
                NewAppKind::App,
            )
            .await
            .expect_err("writing index.html over a directory must fail");
        assert!(
            !manager.app_exists("habit-tracker"),
            "a failed create must not mark the app as existing"
        );

        std::fs::remove_dir(app_dir.join("index.html")).unwrap();
        manager
            .create_app(
                &bus,
                "habit-tracker",
                "Habit Tracker",
                "Habits",
                "<h1>v1",
                NewAppKind::App,
            )
            .await
            .expect("the retry must finish the app");
        assert!(manager.app_exists("habit-tracker"));
    }

    fn thread(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    pub async fn app_and_widget(manager: &AppManager, bus: &dyn EventEmitter) -> uuid::Uuid {
        let origin = thread(1);
        manager
            .create_app(
                bus,
                "habit-tracker",
                "Habit Tracker",
                "Habits",
                "<h1>app",
                NewAppKind::App,
            )
            .await
            .unwrap();
        manager
            .create_app(
                bus,
                "fare-grid",
                "Fare grid",
                "Fares by date",
                "<h1>widget",
                NewAppKind::Widget {
                    origin_thread_id: origin,
                    sizes: None,
                },
            )
            .await
            .unwrap();
        origin
    }

    #[tokio::test]
    async fn the_apps_list_never_holds_a_widget() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let origin = app_and_widget(&manager, &bus).await;

        let ids: Vec<String> = manager
            .list_apps()
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect();
        assert_eq!(ids, vec!["habit-tracker".to_string()]);

        let widget = manager
            .get_app("fare-grid")
            .expect("a widget is still an app by id");
        assert_eq!(widget.kind, AppKind::Widget);
        assert_eq!(widget.origin_thread(), Some(origin));
        assert!(!widget.reusable);
    }

    #[tokio::test]
    async fn app_kind_reads_the_manifest_and_is_none_once_gone() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        app_and_widget(&manager, &bus).await;
        assert_eq!(manager.app_kind("fare-grid"), Some(AppKind::Widget));
        assert_eq!(manager.app_kind("habit-tracker"), Some(AppKind::App));
        assert_eq!(manager.app_kind("never-made"), None);
    }

    #[test]
    fn an_unrecognised_kind_lists_the_folder_as_an_app() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        write_manifest(tmp.path(), "typo", r#"{"name": "Typo", "kind": "widgte"}"#);
        let apps = manager.list_apps().unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].kind, AppKind::App);
    }

    #[test]
    fn a_widget_manifest_with_a_bad_origin_still_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        write_manifest(
            tmp.path(),
            "odd",
            r#"{"name": "Odd", "kind": "widget", "origin_thread_id": "nope"}"#,
        );
        let app = manager.get_app("odd").unwrap();
        assert!(app.is_widget());
        assert_eq!(app.origin_thread(), None);
    }

    #[tokio::test]
    async fn reusable_widgets_are_listed_and_reversible() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = Arc::new(AppManager::create_for_test(tmp.path()).unwrap());
        let origin = app_and_widget(&manager, &bus).await;
        assert!(manager
            .list_reusable_widgets_async()
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            manager.widgets_owned_by_async(&[origin]).await.unwrap(),
            vec!["fare-grid"]
        );

        manager
            .set_widget_reusable(&bus, "fare-grid", true, None)
            .await
            .unwrap();
        let reusable = manager.list_reusable_widgets_async().await.unwrap();
        assert_eq!(reusable.len(), 1);
        assert_eq!(
            reusable[0].origin_thread(),
            Some(origin),
            "origin stays recorded"
        );
        assert!(
            manager
                .widgets_owned_by_async(&[origin])
                .await
                .unwrap()
                .is_empty(),
            "a reusable widget belongs to no thread"
        );
        assert!(manager
            .list_apps_async()
            .await
            .unwrap()
            .iter()
            .all(|a| a.id != "fare-grid"));

        manager
            .set_widget_reusable(&bus, "fare-grid", false, None)
            .await
            .unwrap();
        assert_eq!(
            manager.widgets_owned_by_async(&[origin]).await.unwrap(),
            vec!["fare-grid"]
        );
    }

    #[tokio::test]
    async fn only_a_widget_can_be_made_reusable() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        app_and_widget(&manager, &bus).await;
        let err = manager
            .set_widget_reusable(&bus, "habit-tracker", true, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a widget"), "got: {err}");
    }

    #[tokio::test]
    async fn a_metadata_update_keeps_the_widget_fields() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        let origin = app_and_widget(&manager, &bus).await;
        manager
            .update_app_metadata(&bus, "fare-grid", "Fares", "Renamed", None)
            .await
            .unwrap();
        let app = manager.get_app("fare-grid").unwrap();
        assert_eq!(app.name, "Fares");
        assert!(app.is_widget());
        assert_eq!(app.origin_thread(), Some(origin));
    }

    #[tokio::test]
    async fn deleting_owned_widgets_refuses_an_app_and_removes_nothing() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let manager = AppManager::create_for_test(tmp.path()).unwrap();
        app_and_widget(&manager, &bus).await;
        let ids = vec!["fare-grid".to_string(), "habit-tracker".to_string()];
        assert!(manager.delete_widgets(&bus, &ids, None).await.is_err());
        assert!(
            manager.app_exists("fare-grid"),
            "nothing goes when one id is an app"
        );
        assert!(manager.app_exists("habit-tracker"));

        let removed = manager
            .delete_widgets(&bus, &["fare-grid".to_string()], None)
            .await
            .unwrap();
        assert_eq!(removed.0, vec!["fare-grid".to_string()]);
        assert!(!manager.app_exists("fare-grid"));
        assert!(manager.app_exists("habit-tracker"));
        assert!(manager
            .delete_widgets(&bus, &[], None)
            .await
            .unwrap()
            .0
            .is_empty());

        manager
            .create_app(
                &bus,
                "shared",
                "Shared",
                "",
                "<h1>w",
                NewAppKind::Widget {
                    origin_thread_id: thread(1),
                    sizes: None,
                },
            )
            .await
            .unwrap();
        manager
            .set_widget_reusable(&bus, "shared", true, None)
            .await
            .unwrap();
        let removed = manager
            .delete_widgets(&bus, &["shared".to_string()], None)
            .await
            .unwrap();
        assert!(removed.0.is_empty());
        assert!(manager.app_exists("shared"));
    }

    #[cfg(test)]
    fn with_built_in(ws: &Path) -> (tempfile::TempDir, AppManager) {
        let shipped = tempfile::tempdir().unwrap();
        let dir = shipped.path().join("lucidos-player");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"name": "Player", "kind": "widget", "reusable": true,
                "params": {"clip": {"description": "What to play", "required": true}}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("index.html"), "<h1>shipped").unwrap();
        let manager = AppManager::create_for_test(ws)
            .unwrap()
            .with_system_widgets(Some(shipped.path().to_path_buf()));
        (shipped, manager)
    }

    #[test]
    fn a_built_in_resolves_first_and_lists_once() {
        let ws = tempfile::tempdir().unwrap();
        let (_shipped, manager) = with_built_in(ws.path());
        write_manifest(ws.path(), "lucidos-player", r#"{"name": "Impostor"}"#);
        write_manifest(ws.path(), "lucidos-mine", r#"{"name": "Mine"}"#);

        let player = manager.get_app("lucidos-player").unwrap();
        assert_eq!(player.name, "Player");
        assert!(player.built_in && player.reusable && player.is_widget());
        assert!(manager
            .get_app_path("lucidos-player")
            .starts_with(_shipped.path()));
        assert!(!manager.get_app("lucidos-mine").unwrap().built_in);

        let reusable = manager.list_reusable_widgets().unwrap();
        assert_eq!(
            reusable.iter().filter(|w| w.id == "lucidos-player").count(),
            1
        );
        let apps = manager.list_apps().unwrap();
        assert!(apps.iter().all(|a| a.id != "lucidos-player"));
        assert!(apps.iter().any(|a| a.id == "lucidos-mine"));
    }

    #[tokio::test]
    async fn every_mutating_path_refuses_a_built_in() {
        let bus = crate::test_support::MockEventEmitter::new();
        let ws = tempfile::tempdir().unwrap();
        let (shipped, manager) = with_built_in(ws.path());
        let id = "lucidos-player";

        let refusals: Vec<String> = vec![
            manager
                .delete_app(&bus, id, None)
                .await
                .unwrap_err()
                .to_string(),
            manager
                .update_app_metadata(&bus, id, "X", "", None)
                .await
                .unwrap_err()
                .to_string(),
            manager
                .set_widget_reusable(&bus, id, false, None)
                .await
                .unwrap_err()
                .to_string(),
            manager
                .delete_widgets(&bus, &[id.to_string()], None)
                .await
                .unwrap_err()
                .to_string(),
            manager
                .write_app_source(&bus, id, &[("index.html".into(), "x".into())], None)
                .await
                .unwrap_err()
                .to_string(),
            manager
                .delete_file_and_commit(
                    &crate::core::repository_lock::lock_workspace_repo().await,
                    &format!("{id}/index.html"),
                    "rm",
                )
                .unwrap_err()
                .to_string(),
        ];
        for refusal in &refusals {
            assert!(refusal.contains("read-only"), "got: {refusal}");
        }
        assert_eq!(
            std::fs::read_to_string(shipped.path().join(id).join("index.html")).unwrap(),
            "<h1>shipped",
            "the shipped file is untouched"
        );

        for new_id in [id, "lucidos-anything"] {
            let err = manager
                .create_app(&bus, new_id, "N", "", "<h1>", NewAppKind::App)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("reserved for built-in widgets"), "got: {err}");
        }
    }

    #[test]
    fn a_built_in_source_reads_from_the_shipped_folder() {
        let ws = tempfile::tempdir().unwrap();
        let (_shipped, manager) = with_built_in(ws.path());
        let source = manager.read_app_source("lucidos-player").unwrap();
        assert_eq!(
            source,
            vec![("index.html".to_string(), "<h1>shipped".to_string())]
        );
        let built_in = |path| manager.built_in_data_path(path).map(Result::unwrap);
        assert_eq!(
            built_in("apps/lucidos-player/index.html").unwrap().named(),
            _shipped.path().join("lucidos-player/index.html")
        );
        assert_eq!(built_in("apps/lucidos-mine/index.html"), None);
    }

    /// INVARIANT: Polls `write` once while this test holds the workspace repo lock, and
    /// checks it has not touched disk. A merge's `checkout -f main` runs under
    /// that lock, so a write that saves outside it can be reverted after its
    /// commit. Then releases the lock and finishes the write.
    #[cfg(test)]
    async fn finishes_only_after_the_repo_lock<F: std::future::Future>(
        write: F,
        untouched: impl Fn() -> bool,
    ) -> F::Output {
        let held = crate::core::repository_lock::WORKSPACE_REPO_MUTEX
            .lock()
            .await;
        let mut write = std::pin::pin!(write);
        tokio::select! {
            biased;
            _ = &mut write => panic!("the write finished while another writer held the repo lock"),
            _ = std::future::ready(()) => {}
        }
        assert!(
            untouched(),
            "the write touched disk while another writer held the repo lock"
        );
        drop(held);
        write.await
    }

    #[cfg(test)]
    fn on_main(ws: &Path, repo_path: &str) -> Option<String> {
        let repo = Repository::open(ws).unwrap();
        let tree = repo.head().unwrap().peel_to_tree().unwrap();
        let entry = tree.get_path(Path::new(repo_path)).ok()?;
        let blob = entry.to_object(&repo).ok()?.peel_to_blob().ok()?;
        Some(String::from_utf8_lossy(blob.content()).into_owned())
    }

    #[tokio::test]
    async fn every_app_write_waits_for_the_repo_lock() {
        let bus = crate::test_support::MockEventEmitter::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let manager = AppManager::create_for_test(ws).unwrap();
        let origin = app_and_widget(&manager, &bus).await;
        let manifest = |id: &str| -> AppManifest {
            serde_json::from_str(&std::fs::read_to_string(manager.manifest_path(id)).unwrap())
                .unwrap()
        };

        let files = [("index.html".to_string(), "<h1>saved".to_string())];
        finishes_only_after_the_repo_lock(
            manager.write_app_source(&bus, "habit-tracker", &files, None),
            || {
                std::fs::read_to_string(ws.join("data/apps/habit-tracker/index.html")).unwrap()
                    == "<h1>app"
            },
        )
        .await
        .unwrap();
        assert_eq!(
            on_main(ws, "data/apps/habit-tracker/index.html").as_deref(),
            Some("<h1>saved")
        );

        finishes_only_after_the_repo_lock(
            manager.update_app_metadata(&bus, "habit-tracker", "Habits", "", None),
            || manifest("habit-tracker").name == "Habit Tracker",
        )
        .await
        .unwrap();
        assert!(on_main(ws, "data/apps/habit-tracker/manifest.json")
            .unwrap()
            .contains("\"Habits\""));

        finishes_only_after_the_repo_lock(
            manager.set_widget_reusable(&bus, "fare-grid", true, None),
            || !manifest("fare-grid").reusable,
        )
        .await
        .unwrap();
        assert!(on_main(ws, "data/apps/fare-grid/manifest.json")
            .unwrap()
            .contains("\"reusable\": true"));
        manager
            .set_widget_reusable(&bus, "fare-grid", false, None)
            .await
            .unwrap();

        finishes_only_after_the_repo_lock(
            manager.create_app(
                &bus,
                "doomed-widget",
                "Doomed",
                "",
                "<h1>w",
                NewAppKind::Widget {
                    origin_thread_id: origin,
                    sizes: None,
                },
            ),
            || !ws.join("data/apps/doomed-widget").exists(),
        )
        .await
        .unwrap();
        assert!(on_main(ws, "data/apps/doomed-widget/manifest.json").is_some());

        finishes_only_after_the_repo_lock(
            manager.delete_widgets(&bus, &["doomed-widget".to_string()], None),
            || ws.join("data/apps/doomed-widget").exists(),
        )
        .await
        .unwrap();
        assert!(on_main(ws, "data/apps/doomed-widget/manifest.json").is_none());

        finishes_only_after_the_repo_lock(manager.delete_app(&bus, "habit-tracker", None), || {
            ws.join("data/apps/habit-tracker").exists()
        })
        .await
        .unwrap();
        assert!(on_main(ws, "data/apps/habit-tracker/manifest.json").is_none());
    }

    #[cfg(test)]
    mod guard_tests {
        use super::*;

        #[test]
        fn the_app_icon_doc_states_the_real_rules() {
            let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let doc =
                crate::core::knowhow::doc_family_text(&repo, "system-knowhow/building-an-app.md");
            let section = doc.split("## App icon").nth(1).expect("§ App icon exists");
            assert!(section.contains(&format!("{} KiB", APP_ICON_MAX_BYTES / 1024)));
            assert!(section.contains(APP_ICON_DEFAULT_PATH));
            for ext in APP_ICON_EXTENSIONS {
                assert!(
                    section.to_lowercase().contains(ext),
                    "§ App icon names {ext}"
                );
            }
        }
    }
}
