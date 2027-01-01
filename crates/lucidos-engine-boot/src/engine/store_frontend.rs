//! The published frontends of a source store: which one an engine may serve,
//! when a staged engine build is released, and what cleanup removes.
//!
//! Each folder in `dists/` holds the frontend of one commit and never changes.
//! A folder *fits* an engine when no file that needs a restart differs between
//! their two commits. An unknown answer does not fit.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

use lucidos_owner_lock::{build_watch, is_held, ConsumerLock, OwnerLock};
use lucidos_source_store::SourceStore;

use super::build_source::BuildSource;
use super::engine_version::{
    build_covers_commit, build_id_commit, build_id_printed_by, cap_summary, BuildFailure,
    BuildFailureKind, EngineBuildOutcome,
};
use super::frontend_refresh::source_rebuilt;
use super::frontend_snapshot;
use crate::engine_build::BuildProcessGroupGuard;

const BUILD_SCRIPT: &str = "build-store-frontend.sh";
const RELEASE_SCRIPT: &str = "release-staged-build.sh";
const RECORD_FILE: &str = "frontend-build.json";
const LOG_FILE: &str = "frontend-build.log";
/// Held shared while an engine picks and copies a folder, exclusively by cleanup.
const FOLDERS_LOCK: &str = "dists.lock";
const PUBLISHED_MARKER: &str = ".published";
/// The prefix of a folder that cleanup is deleting.
const REMOVED_PREFIX: &str = "old-";
const ENGINE_BIN: &str = "lucidos-engine";
/// What the release script answers while no frontend fits the staged engine.
const STILL_WAITS: i32 = 3;
/// What the build script answers while the target needs a newer engine build.
const WAITS_FOR_ENGINE: i32 = 5;

#[derive(Debug, Clone)]
pub(crate) struct StoreFrontend {
    store: SourceStore,
    source: BuildSource,
}

/// What `scripts/lib/record_frontend_build.mjs` writes.
#[derive(serde::Deserialize)]
struct BuildRecord {
    commit: String,
    state: BuildRecordState,
    error: Option<String>,
}

#[derive(serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum BuildRecordState {
    Building,
    Waiting,
    Ok,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CommitFrontend {
    Published(PathBuf),
    Failed(String),
    /// Only an engine build can go on with it.
    WaitsForEngine,
    /// Not built yet, or its build died.
    Missing,
}

#[derive(Debug, PartialEq, Eq)]
enum Release {
    /// The staged build is published, or nothing was staged.
    Done,
    StillWaits,
}

#[derive(Debug, PartialEq, Eq)]
struct BestFolder {
    folder: Option<PathBuf>,
    /// Whether every folder that ranks higher gave an answer.
    certain: bool,
}

struct Folder {
    commit: String,
    path: PathBuf,
    published: SystemTime,
}

impl From<SourceStore> for StoreFrontend {
    fn from(store: SourceStore) -> Self {
        Self {
            source: BuildSource::Store(store.clone()),
            store,
        }
    }
}

impl StoreFrontend {
    /// The running engine's own store, or `None` when it runs from a checkout.
    pub(crate) fn current() -> Option<Self> {
        match BuildSource::current() {
            Ok(BuildSource::Store(store)) => Some(store.into()),
            _ => None,
        }
    }

    pub(crate) fn store(&self) -> &SourceStore {
        &self.store
    }

    pub(crate) fn target(&self) -> Option<String> {
        Some(self.store.record().ok()?.build_target().to_string())
    }

    pub(crate) fn log_path(&self) -> PathBuf {
        self.store.root().join(LOG_FILE)
    }

    pub(crate) async fn main_waits_for_the_owner(&self) -> bool {
        self.source.main_waits_for_the_owner().await
    }

    pub(crate) fn of(&self, commit: &str) -> CommitFrontend {
        let folder = self.store.dists().join(commit);
        if folder.join("index.html").is_file() {
            return CommitFrontend::Published(folder);
        }
        let Some(record) = self.record().filter(|record| record.commit == commit) else {
            return CommitFrontend::Missing;
        };
        match record.state {
            BuildRecordState::Failed => CommitFrontend::Failed(record.error.unwrap_or_default()),
            BuildRecordState::Waiting => CommitFrontend::WaitsForEngine,
            BuildRecordState::Building | BuildRecordState::Ok => CommitFrontend::Missing,
        }
    }

    fn record(&self) -> Option<BuildRecord> {
        let text = std::fs::read(self.store.root().join(RECORD_FILE)).ok()?;
        serde_json::from_slice(&text).ok()
    }

    /// Whether an engine built from `engine` may serve the folder of `folder`.
    pub(crate) async fn fits(&self, engine: &str, folder: &str) -> Option<bool> {
        build_covers_commit(engine, folder, &self.source).await
    }

    /// Newest first.
    fn folders(&self) -> std::io::Result<Vec<Folder>> {
        let mut folders = Vec::new();
        let entries = match std::fs::read_dir(self.store.dists()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(folders),
            entries => entries?,
        };
        for entry in entries {
            let path = entry?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let is_commit = name.len() >= 40 && name.bytes().all(|b| b.is_ascii_hexdigit());
            if !is_commit || !path.join("index.html").is_file() {
                continue;
            }
            folders.push(Folder {
                commit: name.into_owned(),
                published: path
                    .join(PUBLISHED_MARKER)
                    .metadata()
                    .and_then(|marker| marker.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH),
                path,
            });
        }
        folders.sort_by_key(|folder| std::cmp::Reverse(folder.published));
        Ok(folders)
    }

    /// The target's folder when it fits, and otherwise the newest that does.
    async fn best_folder(&self, engine: &str) -> BestFolder {
        let mut best = BestFolder {
            folder: None,
            certain: true,
        };
        let Ok(mut folders) = self.folders() else {
            best.certain = false;
            return best;
        };
        let target = self.target();
        folders.sort_by_key(|folder| Some(&folder.commit) != target.as_ref());
        for folder in folders {
            match self.fits(engine, &folder.commit).await {
                Some(true) => {
                    best.folder = Some(folder.path);
                    break;
                }
                Some(false) => {}
                None => best.certain = false,
            }
        }
        best
    }

    /// The folder an engine should serve instead of `served`, if any. A served
    /// frontend not known to fit gives way to the best folder, even an older one.
    pub(crate) async fn better_folder(&self, engine: &str, served: &Path) -> Option<PathBuf> {
        if frontend_snapshot::is_known_to_fit(served, engine) {
            let target = self.target()?;
            let CommitFrontend::Published(folder) = self.of(&target) else {
                return None;
            };
            let rebuilt = source_rebuilt(
                frontend_snapshot::read_build_id(served).as_deref(),
                frontend_snapshot::read_build_id(&folder).as_deref(),
            );
            let better = rebuilt && self.fits(engine, &target).await == Some(true);
            return better.then_some(folder);
        }
        let best = self.best_folder(engine).await.folder?;
        // INVARIANT: Only the commit proves it. The build id leaves out the SDK
        // scripts, so a frontend that needs another engine can share it.
        let commit = frontend_snapshot::read_source_commit(served);
        if commit.is_none() || commit != frontend_snapshot::read_source_commit(&best) {
            return Some(best);
        }
        frontend_snapshot::mark_fitting(served, engine);
        None
    }

    async fn boot_choice(&self, engine: &str) -> BootChoice {
        let mut choice = BootChoice::unknown(engine);
        match self.hold_folders().await {
            Ok(held) => {
                let best = self.best_folder(engine).await;
                choice.certain = best.certain;
                choice.held = best.folder.map(|folder| HeldFolder {
                    folder,
                    _held: held,
                });
            }
            Err(e) => {
                crate::log_legacy!("[Frontend] could not lock the published frontends: {e}")
            }
        }
        choice
    }

    /// While this is held, cleanup removes no folder.
    pub(crate) async fn hold_folders(&self) -> std::io::Result<ConsumerLock> {
        let path = self.store.root().join(FOLDERS_LOCK);
        tokio::task::spawn_blocking(move || ConsumerLock::acquire(&path))
            .await
            .map_err(std::io::Error::other)?
    }

    fn script(&self, name: &str) -> tokio::process::Command {
        let tree = self.store.build_tree();
        let mut cmd = tokio::process::Command::new(tree.join("scripts").join(name));
        cmd.current_dir(tree)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        lucidos_engine::runtime::spawn_env::isolate_in_process_group(&mut cmd);
        cmd
    }

    /// Build the target's frontend, or wait for the build that runs already. A
    /// target that waits for its engine build is no failure.
    /// `group` names the process group, which dies with a canceled call.
    async fn build(&self, group: &AtomicU32) -> Result<(), BuildFailure> {
        let failed = |why: &str| {
            let summary = format!("frontend error: {why}");
            BuildFailure::delivery(BuildFailureKind::FrontendFailed, &cap_summary(&summary))
        };
        let mut child = self
            .script(BUILD_SCRIPT)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| failed(&e.to_string()))?;
        let mut guard = BuildProcessGroupGuard::arm(child.id(), group);
        let status = child.wait().await;
        guard.disarm();
        match status {
            Ok(status) if status.success() || status.code() == Some(WAITS_FOR_ENGINE) => Ok(()),
            Ok(status) => {
                let recorded = self
                    .record()
                    .filter(|record| record.state == BuildRecordState::Failed)
                    .and_then(|record| record.error)
                    .filter(|error| !error.is_empty());
                Err(failed(&recorded.unwrap_or_else(|| status.to_string())))
            }
            Err(e) => Err(failed(&e.to_string())),
        }
    }

    /// INVARIANT: A canceled caller does not stop this half way, since the
    /// published binaries belong together.
    async fn release(&self, launch_dir: &Path) -> Result<Release, String> {
        let mut cmd = self.script(RELEASE_SCRIPT);
        cmd.arg(launch_dir);
        let out = tokio::spawn(async move { cmd.output().await })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("could not publish the new version: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(Release::Done),
            Some(STILL_WAITS) => Ok(Release::StillWaits),
            _ => Err(format!(
                "could not publish the new version: {}",
                String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .last()
                    .unwrap_or_default()
            )),
        }
    }

    /// Publish the staged engine together with a frontend that fits it.
    pub(crate) async fn deliver(&self, launch_dir: &Path, group: &AtomicU32) -> EngineBuildOutcome {
        for may_build in [true, false] {
            match self.release(launch_dir).await {
                Ok(Release::Done) => return EngineBuildOutcome::Succeeded,
                Ok(Release::StillWaits) if may_build => {
                    if let Err(failure) = self.build(group).await {
                        return EngineBuildOutcome::Failed(failure);
                    }
                }
                Ok(Release::StillWaits) => {}
                Err(why) => return EngineBuildOutcome::Failed(BuildFailure::plain(why)),
            }
        }
        EngineBuildOutcome::Superseded
    }

    /// Whether the engine that waits in `launch_dir` covers the build target,
    /// so another Cargo run would add nothing.
    pub(crate) async fn staged_covers_target(&self, launch_dir: &Path) -> bool {
        let (Some(staged), Some(target)) = (staged_commit(launch_dir).await, self.target()) else {
            return false;
        };
        self.fits(&staged, &target).await == Some(true)
    }

    /// Publish a staged engine whose frontend another process built. It never
    /// waits for a build that runs.
    pub(crate) async fn release_if_ready(&self, launch_dir: &Path) {
        let Some(staged) = staged_commit(launch_dir).await else {
            return;
        };
        let has_folder = |commit: &str| matches!(self.of(commit), CommitFrontend::Published(_));
        let own = self
            .folders()
            .is_ok_and(|folders| folders.iter().any(|f| f.commit.starts_with(&staged)));
        if !own && !self.target().is_some_and(|target| has_folder(&target)) {
            return;
        }
        if is_held(&self.store.tree_lock_path()).unwrap_or(true) {
            return;
        }
        match self.release(launch_dir).await {
            Ok(Release::Done) => {
                crate::log_legacy!("[Frontend] published the engine that waited for its frontend")
            }
            Ok(Release::StillWaits) => {}
            Err(why) => crate::log_legacy!("[Frontend] {why}"),
        }
    }

    /// Start a build of the target when nothing else will. A target that failed
    /// waits for the owner, so a broken commit does not build in a loop.
    pub(crate) fn build_if_nothing_else_does(&self) {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let Some(target) = self.target() else {
            return;
        };
        let watch = build_watch::watch_lock_path(&self.app());
        if self.of(&target) != CommitFrontend::Missing
            || is_held(&watch).unwrap_or(true)
            || is_held(&self.store.frontend_lock_path()).unwrap_or(true)
            || RUNNING.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let frontend = self.clone();
        tokio::spawn(async move {
            crate::log_legacy!("[Frontend] building the frontend of {target}");
            if let Err(failure) = frontend.build(&AtomicU32::new(0)).await {
                crate::log_legacy!("[Frontend] {}", failure.summary);
            }
            RUNNING.store(false, Ordering::SeqCst);
        });
    }

    fn app(&self) -> PathBuf {
        self.store.frontend_tree().join("crates/lucidos-app")
    }

    /// Remove each folder that no engine can need: not the target's, not the
    /// linked one, and not the newest that fits a published or staged engine.
    /// It gives up when a lock is taken or an answer is unknown.
    pub(crate) async fn clean_up(&self) -> std::io::Result<()> {
        // Frontend before tree, the order in which the build script takes them.
        let Some(_frontend) = OwnerLock::try_acquire(&self.store.frontend_lock_path())? else {
            return Ok(());
        };
        let Some(_tree) = OwnerLock::try_acquire(&self.store.tree_lock_path())? else {
            return Ok(());
        };
        let Some(_folders) = OwnerLock::try_acquire(&self.store.root().join(FOLDERS_LOCK))? else {
            return Ok(());
        };
        let folders = self.folders()?;
        let Some(kept) = self.needed_folders(&folders).await? else {
            return Ok(());
        };
        // INVARIANT: The rename comes first, so a folder with a commit's name
        // is always whole.
        for folder in folders.iter().filter(|f| !kept.contains(&f.commit)) {
            let removed = self
                .store
                .dists()
                .join(format!("{REMOVED_PREFIX}{}", folder.commit));
            std::fs::rename(&folder.path, removed)?;
        }
        for entry in std::fs::read_dir(self.store.dists())? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(REMOVED_PREFIX)
            {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    /// `None` when an answer is missing, so nothing may go.
    async fn needed_folders(&self, folders: &[Folder]) -> std::io::Result<Option<Vec<String>>> {
        let Some(target) = self.target() else {
            return Ok(None);
        };
        let mut kept = vec![target];
        if let Ok(linked) = std::fs::read_link(self.app().join("dist")) {
            kept.extend(linked.file_name().map(|n| n.to_string_lossy().into_owned()));
        }
        for engine in self.engines()? {
            let id = build_id_printed_by(&engine).await;
            let Some(engine) = id.as_deref().and_then(build_id_commit) else {
                return Ok(None);
            };
            for folder in folders {
                match self.fits(engine, &folder.commit).await {
                    Some(true) => {
                        kept.push(folder.commit.clone());
                        break;
                    }
                    Some(false) => {}
                    None => return Ok(None),
                }
            }
        }
        Ok(Some(kept))
    }

    /// Every published and staged engine binary of this store.
    fn engines(&self) -> std::io::Result<Vec<PathBuf>> {
        let mut dirs = vec![self
            .store
            .build_tree()
            .join(lucidos_home::source_builds::LAUNCH_DIR)];
        for _ in ["profile", "variant"] {
            let mut below = Vec::new();
            for dir in &dirs {
                match std::fs::read_dir(dir) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    entries => {
                        for entry in entries? {
                            below.push(entry?.path());
                        }
                    }
                }
            }
            below.retain(|path| path.is_dir());
            dirs = below;
        }
        Ok(dirs
            .iter()
            .flat_map(|dir| [dir.join(ENGINE_BIN), staged_engine(dir)])
            .filter(|engine| engine.is_file())
            .collect())
    }
}

/// Where `stage_launch_binaries` in `scripts/lib/workspace.sh` leaves an engine.
fn staged_engine(launch_dir: &Path) -> PathBuf {
    launch_dir.join("staged").join(ENGINE_BIN)
}

async fn staged_commit(launch_dir: &Path) -> Option<String> {
    let engine = staged_engine(launch_dir);
    if !engine.is_file() {
        return None;
    }
    let id = build_id_printed_by(&engine).await?;
    build_id_commit(&id).map(str::to_string)
}

/// A folder of the store, protected from cleanup.
struct HeldFolder {
    folder: PathBuf,
    _held: ConsumerLock,
}

/// What an engine of the store serves at boot.
struct BootChoice {
    engine: String,
    /// The best folder known to fit.
    held: Option<HeldFolder>,
    /// `false` when a better folder may fit, but git gave no answer.
    certain: bool,
}

impl BootChoice {
    fn unknown(engine: &str) -> Self {
        Self {
            engine: engine.to_string(),
            held: None,
            certain: false,
        }
    }

    /// Without a certain folder, what this engine commit last served here goes
    /// first. `newest` comes last, and the periodic sync corrects it.
    fn serve(&self, newest: PathBuf, workspace: &Path) -> PathBuf {
        let engine = &self.engine;
        if !self.certain || self.held.is_none() {
            if let Some(kept) = frontend_snapshot::keep_fitting_snapshot(workspace, engine) {
                crate::log_legacy!(
                    "[Frontend] kept the frontend this engine ({engine}) last served, since no better one is known to fit"
                );
                return kept;
            }
        }
        let Some(HeldFolder { folder, .. }) = &self.held else {
            crate::log_legacy!(
                "[Frontend] WARNING: no published frontend is known to fit this engine ({engine}), so it serves the newest"
            );
            return frontend_snapshot::resolve_served_dir(newest, workspace);
        };
        let served = frontend_snapshot::resolve_served_dir(folder.clone(), workspace);
        frontend_snapshot::mark_fitting(&served, engine);
        served
    }
}

/// The folder stays held for good when the snapshot into the workspace failed,
/// because the engine then serves the folder itself.
static BOOT: Mutex<Option<BootChoice>> = Mutex::new(None);

/// Pick what this engine serves first. Call it before the router exists.
pub async fn choose_boot_frontend() {
    if crate::runtime::is_packaged() {
        return;
    }
    let Some(engine) = own_commit() else {
        return;
    };
    let choice = match BuildSource::current() {
        Ok(BuildSource::Checkout(_)) => return,
        Ok(BuildSource::Store(store)) => StoreFrontend::from(store).boot_choice(engine).await,
        Err(why) => {
            crate::log_legacy!("[Frontend] {why}");
            BootChoice::unknown(engine)
        }
    };
    *BOOT.lock().unwrap() = Some(choice);
}

/// Serve what [`choose_boot_frontend`] picked, or `source` when this engine has
/// no store.
pub(crate) fn serve_boot_frontend(source: PathBuf, workspace: &Path) -> PathBuf {
    let mut boot = BOOT.lock().unwrap();
    let Some(choice) = boot.as_ref() else {
        return frontend_snapshot::resolve_served_dir(source, workspace);
    };
    let served = choice.serve(source, workspace);
    if served.starts_with(frontend_snapshot::snapshot_parent(workspace)) {
        *boot = None;
    }
    served
}

pub(crate) fn own_commit() -> Option<&'static str> {
    build_id_commit(crate::build_identity().id)
}

#[cfg(test)]
#[path = "store_frontend_tests.rs"]
pub(super) mod tests;
