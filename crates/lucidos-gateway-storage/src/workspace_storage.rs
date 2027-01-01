use crate::engine_control::EngineControl;
use lucidos_gateway_base::registry::{self, Registry, Workspace, WORKSPACE_MARKER};
use lucidos_gateway_base::BoxError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[cfg(test)]
#[path = "workspace_storage_tests.rs"]
mod tests;

pub const INSTALL_MARKER: &str = "managed-workspaces";

pub fn prepare_root(
    root: &Path,
    app_data: &Path,
    relocated_private: Option<&Path>,
) -> Result<PathBuf, BoxError> {
    let parent = root.parent().ok_or("workspace root has no parent")?;
    let parent = parent.canonicalize()?;
    let physical = parent.join(root.file_name().ok_or("workspace root has no name")?);
    let default_private = lucidos_home::private::path_in(&parent);
    for hidden in [
        Some(app_data),
        Some(default_private.as_path()),
        relocated_private,
    ]
    .into_iter()
    .flatten()
    {
        let hidden = match hidden.canonicalize() {
            Ok(path) => path,
            Err(e) if e.kind() == ErrorKind::NotFound && hidden == default_private => continue,
            Err(e) => return Err(e.into()),
        };
        if physical.starts_with(&hidden) || hidden.starts_with(&physical) {
            return Err(format!(
                "workspace root overlaps private storage: {}",
                hidden.display()
            )
            .into());
        }
    }
    match lucidos_home::create_new_storage_root(&physical) {
        Ok(()) => File::open(&parent)?.sync_all()?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&physical)?.is_dir() {
                return Err(format!("{} is not a physical directory", physical.display()).into());
            }
        }
        Err(e) => return Err(e.into()),
    }
    Ok(physical)
}

pub fn mark_install(app_data: &Path) -> Result<(), BoxError> {
    let path = app_data.join(INSTALL_MARKER);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => return Ok(()),
        Ok(_) => {
            return Err(format!("invalid managed workspace marker at {}", path.display()).into())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    lucidos_gateway_base::atomic_file::write_owner_only(&path, b"")?;
    File::open(app_data)?.sync_all()?;
    Ok(())
}

pub fn physical_directory(path: &Path) -> Result<Option<PathBuf>, BoxError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(Some(path.canonicalize()?)),
        Ok(_) => Err(format!("{} is not a physical directory", path.display()).into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_install_registry(app_data: &Path) -> Result<Vec<Workspace>, BoxError> {
    #[derive(Deserialize)]
    struct InstallRegistry {
        workspaces: Vec<Workspace>,
    }
    let path = app_data.join("config/workspaces.json");
    let required = app_data.join(INSTALL_MARKER).try_exists()?;
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound && !required => return Ok(Vec::new()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(format!(
                "The list of workspaces is missing from {data}, so its workspaces cannot be \
                 verified. Stop Lucidos and move {data} to another place, then run the uninstall again.",
                data = app_data.display()
            )
            .into())
        }
        Err(e) => return Err(format!("read {}: {e}", path.display()).into()),
    };
    serde_json::from_slice::<InstallRegistry>(&raw)
        .map(|registry| registry.workspaces)
        .map_err(|e| format!("parse {}: {e}", path.display()).into())
}

#[derive(Default)]
struct ManagedDirectories {
    verified: Vec<PathBuf>,
    /// Registered here, but the folder holds no marker to prove it.
    unmarked: Vec<PathBuf>,
}

fn lacks_marker(dir: &Path) -> Result<bool, BoxError> {
    match fs::symlink_metadata(dir.join(WORKSPACE_MARKER)) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn managed_directories(
    app_data: &Path,
    root: &Path,
    workspaces: &[Workspace],
) -> Result<ManagedDirectories, BoxError> {
    let mut managed = ManagedDirectories::default();
    if workspaces
        .iter()
        .all(|ws| ws.cleanup.provisioning.is_none())
    {
        return Ok(managed);
    }
    let parent = root
        .parent()
        .ok_or("workspace root has no parent")?
        .canonicalize()?;
    let expected = parent.join(root.file_name().ok_or("workspace root has no name")?);
    let physical = physical_directory(root)?;
    for ws in workspaces {
        let Some(provisioning) = &ws.cleanup.provisioning else {
            continue;
        };
        let dir = Path::new(&ws.dir);
        if dir.parent() != Some(expected.as_path()) {
            return Err(format!(
                "managed workspace is outside its storage root: {}",
                dir.display()
            )
            .into());
        }
        if let Some(dir) = physical_directory(dir)? {
            if dir.parent() != physical.as_deref() {
                return Err(format!("managed workspace has moved: {}", dir.display()).into());
            }
            if lacks_marker(&dir)? {
                managed.unmarked.push(dir);
                continue;
            }
            fs::read_to_string(app_data.join("gateway-identity"))
                .map_err(BoxError::from)
                .and_then(|gateway| provisioning.verify(&dir, &gateway))
                .map_err(|e| format!("verify {}: {e}", dir.display()))?;
            managed.verified.push(dir);
        }
    }
    Ok(managed)
}

pub fn require_lock(path: &Path) -> Result<lucidos_owner_lock::OwnerLock, BoxError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Ok(_) => return Err(format!("invalid lock at {}", path.display()).into()),
        Err(e) => return Err(e.into()),
    }
    lucidos_owner_lock::OwnerLock::try_acquire(path)?
        .ok_or_else(|| format!("a Lucidos process is running (holds {})", path.display()).into())
}

pub fn workspace_in_use(dir: &Path, engines: &dyn EngineControl) -> Result<bool, BoxError> {
    engine_may_hold(dir, |pid| engines.pid_is_live(pid))
}

/// Whether some registered or on-disk workspace may have a running engine.
/// A missing registry is an error, since engines it named may still run.
pub fn any_engine_may_run(app_data: &Path) -> Result<bool, BoxError> {
    let registry_path = registry::registry_path(app_data);
    if !registry_path.try_exists()? {
        return Err(format!("no workspace registry at {}", registry_path.display()).into());
    }
    let registry = Registry::load(&registry_path)?;
    let mut dirs: Vec<PathBuf> = registry
        .workspaces
        .iter()
        .map(|ws| ws.resolve_dir(app_data))
        .collect();
    match fs::read_dir(app_data.join(lucidos_home::WORKSPACES_DIR_NAME)) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if entry.path().is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    for dir in dirs {
        if engine_may_hold(&dir, process_exists)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn process_exists(pid: u32) -> bool {
    let Some(pid) = lucidos_gateway_base::cleanup_process::single_process_pid(pid) else {
        return false;
    };
    // SAFETY: signal 0 delivers nothing, and `pid` names one process.
    let sent = unsafe { libc::kill(pid, 0) };
    sent == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn engine_may_hold(dir: &Path, pid_is_live: impl Fn(u32) -> bool) -> Result<bool, BoxError> {
    use lucidos_owner_lock::engine;
    if physical_directory(&dir.join(".lucidos"))?.is_none() {
        return Ok(false);
    }
    for lock in [engine::lock_path(dir), engine::successor_lock_path(dir)] {
        match fs::symlink_metadata(&lock) {
            Ok(meta) if meta.is_file() => {
                if lucidos_owner_lock::is_held(&lock)? {
                    return Ok(true);
                }
            }
            Ok(_) => return Err(format!("invalid lock at {}", lock.display()).into()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(engine::live_pid(dir).is_some_and(pid_is_live))
}

pub fn legacy_relative_dir(ws: &Workspace) -> Option<PathBuf> {
    if ws.cleanup.provisioning.is_some() || !registry::is_valid_id(&ws.id) {
        return None;
    }
    let path = Path::new(lucidos_home::WORKSPACES_DIR_NAME).join(&ws.id);
    (Path::new(&ws.dir) == path).then_some(path)
}

pub fn lock_stopped_workspace(
    dir: &Path,
    engines: &dyn EngineControl,
) -> Result<[lucidos_owner_lock::OwnerLock; 2], BoxError> {
    use lucidos_owner_lock::engine;
    if workspace_in_use(dir, engines)? {
        return Err(format!("a workspace engine is running in {}", dir.display()).into());
    }
    Ok([
        require_lock(&engine::successor_lock_path(dir))?,
        require_lock(&engine::lock_path(dir))?,
    ])
}

fn purge(
    app_data: &Path,
    root: &Path,
    peers: &[PathBuf],
    engines: &dyn EngineControl,
) -> Result<(), BoxError> {
    crate::workspace_relocation::require_no_pending_moves(app_data)?;
    require_no_pending_archive_restore(app_data)?;
    let workspaces = read_install_registry(app_data)?;
    let ManagedDirectories {
        verified: mut managed,
        unmarked: remains,
    } = managed_directories(app_data, root, &workspaces)?;
    for dir in &remains {
        if !is_purge_remains(dir)? {
            return Err(format!(
                "{} holds files but no proof that Lucidos made it, so nothing was deleted. \
                 Move or delete that folder, then run the uninstall again.",
                dir.display()
            )
            .into());
        }
    }
    let legacy_root = app_data.join(lucidos_home::WORKSPACES_DIR_NAME);
    let mut adopted = Vec::new();
    for ws in workspaces {
        if ws.cleanup.provisioning.is_some() {
            continue;
        }
        if let Some(legacy) = legacy_relative_dir(&ws) {
            let path = app_data.join(legacy);
            if let Some(dir) = physical_directory(&path)? {
                if dir.parent() != Some(legacy_root.as_path()) {
                    return Err(format!(
                        "legacy workspace aliases another directory: {}",
                        dir.display()
                    )
                    .into());
                }
                managed.push(dir);
            }
        } else {
            adopted.push(ws);
        }
    }
    let protected = crate::cleanup::registered_resources(&adopted, app_data, peers)?;
    protected.require_unowned_directory(app_data)?;
    if let Some(legacy_root) = physical_directory(&legacy_root)? {
        for entry in fs::read_dir(legacy_root)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && !managed.contains(&entry.path()) {
                managed.push(entry.path());
            }
        }
    }
    for dir in &remains {
        protected.require_unowned_directory(dir)?;
    }
    let mut locks = Vec::new();
    for dir in &managed {
        protected.require_unowned_directory(dir)?;
        locks.extend(lock_stopped_workspace(dir, engines)?);
    }
    if app_data.join("pgdata/postmaster.pid").try_exists()? {
        return Err("embedded Postgres has not stopped".into());
    }
    let external: Vec<_> = managed
        .iter()
        .filter(|dir| !dir.starts_with(app_data))
        .collect();
    for dir in external.iter().map(|dir| dir.as_path()).chain([app_data]) {
        crate::trash::require_single_mount(dir)?;
    }
    for dir in external {
        delete_workspace(dir).map_err(|e| format!("delete {}: {e}", dir.display()))?;
    }
    for dir in &remains {
        delete_purge_remains(dir).map_err(|e| format!("delete {}: {e}", dir.display()))?;
    }
    delete_app_data(app_data).map_err(|e| format!("delete {}: {e}", app_data.display()).into())
}

/// Whether `dir` holds nothing but an empty `.lucidos`, the last state before
/// [`delete_workspace`] finishes.
fn is_purge_remains(dir: &Path) -> Result<bool, BoxError> {
    let runtime = runtime_directory(dir);
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item.path() != runtime
            || !item.file_type()?.is_dir()
            || fs::read_dir(&runtime)?.next().is_some()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn runtime_directory(dir: &Path) -> PathBuf {
    let marker = dir.join(WORKSPACE_MARKER);
    marker.parent().expect("marker has a parent").to_owned()
}

/// INVARIANT: the marker goes last, because a retry needs it to prove
/// ownership of any file that is left.
fn delete_workspace(dir: &Path) -> Result<(), BoxError> {
    let runtime = runtime_directory(dir);
    let marker = dir.join(WORKSPACE_MARKER);
    delete_contents(dir, &runtime)?;
    delete_contents(&runtime, &marker)?;
    delete_item(&marker)?;
    delete_purge_remains(dir)
}

/// Uses `remove_dir` only, which refuses a folder with anything in it.
fn delete_purge_remains(dir: &Path) -> Result<(), BoxError> {
    crate::trash_actions::make_directory_writable(dir)?;
    for path in [&runtime_directory(dir), dir] {
        deletion_step(path)?;
        ignore_missing(fs::remove_dir(path))?;
    }
    Ok(())
}

/// INVARIANT: a retry must find a consistent install after a stop at any step.
/// The marker precedes the registry it requires. The identity outlives the
/// registry. `deleted` vanishes in one rename, so no entry is read half gone.
/// `port` goes last, because `uninstall.sh --all` finds the install by it.
fn delete_app_data(app_data: &Path) -> Result<(), BoxError> {
    crate::trash_actions::make_directory_writable(app_data)?;
    delete_item(&app_data.join(INSTALL_MARKER))?;
    File::open(app_data)?.sync_all()?;
    delete_registry(app_data)?;
    let deleted = app_data.join("deleted");
    let purging = app_data.join("deleted.purging");
    delete_item(&purging)?;
    deletion_step(&deleted)?;
    ignore_missing(fs::rename(&deleted, &purging))?;
    delete_item(&purging)?;
    let port = app_data.join("port");
    delete_contents(app_data, &port)?;
    delete_item(&port)?;
    deletion_step(app_data)?;
    ignore_missing(fs::remove_dir(app_data))
}

/// Removes a linked `config` folder as the link alone, so the delete never
/// reaches a registry outside the install.
fn delete_registry(app_data: &Path) -> Result<(), BoxError> {
    let registry = registry::registry_path(app_data);
    let config = registry.parent().expect("the registry has a folder");
    match fs::symlink_metadata(config) {
        Ok(meta) if meta.is_dir() => delete_item(&registry),
        _ => delete_item(config),
    }
}

fn delete_contents(dir: &Path, keep: &Path) -> Result<(), BoxError> {
    crate::trash_actions::make_directory_writable(dir)?;
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        if path != keep {
            delete_item(&path)?;
        }
    }
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn delete_item(path: &Path) -> Result<(), BoxError> {
    deletion_step(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => crate::trash_actions::remove_tree(path),
        Ok(_) => ignore_missing(fs::remove_file(path)),
        Err(e) => ignore_missing(Err(e)),
    }
}

fn ignore_missing(result: std::io::Result<()>) -> Result<(), BoxError> {
    match result {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
thread_local! {
    static STEPS_BEFORE_STOP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Runs before each removal, so a test can stop a purge at every one.
fn deletion_step(_path: &Path) -> Result<(), BoxError> {
    #[cfg(test)]
    if let Some(left) = STEPS_BEFORE_STOP.get() {
        if left == 0 {
            return Err(format!("stopped before {}", _path.display()).into());
        }
        STEPS_BEFORE_STOP.set(Some(left - 1));
    }
    Ok(())
}

fn stop_engines(app_data: &Path, root: &Path, engines: &dyn EngineControl) -> Result<(), BoxError> {
    let workspaces = read_install_registry(app_data)?;
    let managed = managed_directories(app_data, root, &workspaces)?;
    for dir in &managed.unmarked {
        if workspace_in_use(dir, engines)? {
            return Err(format!(
                "A workspace engine is running in {}, which holds no proof that Lucidos made it. \
                 Stop that engine, then run the uninstall again.",
                dir.display()
            )
            .into());
        }
    }
    for dir in &managed.verified {
        engines.reclaim_stale_engine(dir);
    }
    let deadline = std::time::Instant::now() + lucidos_owner_lock::engine::TEARDOWN_DEADLINE;
    for dir in &managed.verified {
        while workspace_in_use(dir, engines)? {
            if std::time::Instant::now() >= deadline {
                return Err(
                    format!("the workspace engine has not stopped: {}", dir.display()).into(),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    Ok(())
}

pub fn install_maintenance(
    app_data: &Path,
    remove_data: bool,
    engines: &dyn EngineControl,
) -> Result<(), BoxError> {
    let Some(app_data) = physical_directory(app_data)? else {
        return Ok(());
    };
    let home = lucidos_home::path().ok_or("Lucidos home unavailable")?;
    let root = lucidos_home::workspaces_dir_in(&home);
    let home_parent = home
        .parent()
        .ok_or("Lucidos home has no parent")?
        .canonicalize()?;
    let canonical_home = home.canonicalize().or_else(|e| {
        if e.kind() == ErrorKind::NotFound {
            Ok(lucidos_home::path_in(&home_parent))
        } else {
            Err(e)
        }
    })?;
    let canonical_root = lucidos_home::workspaces_dir_in(&canonical_home);
    if canonical_home.starts_with(&app_data) || app_data.starts_with(canonical_root) {
        return Err("not a gateway data directory".into());
    }
    let _gateway = require_lock(&lucidos_owner_lock::gateway::lock_path(&app_data))?;
    let _publication = crate::cleanup_actions::ResourcePublicationLock::acquire(&home)?;
    if !remove_data {
        return stop_engines(&app_data, &root, engines);
    }
    let peers = peer_registries(
        &app_data,
        lucidos_installs::scan_this_machine(Some(app_data.clone())),
    )?
    .present;
    purge(&app_data, &root, &peers, engines)
}

/// The registries of the other installs. A peer in `absent` owns workspaces
/// nobody can list, for example while its disk is not mounted.
#[derive(Debug, Default)]
pub struct PeerRegistries {
    pub present: Vec<PathBuf>,
    pub absent: Vec<PathBuf>,
}

impl PeerRegistries {
    /// Every peer registry, or a refusal while one is absent. Calling a folder
    /// or database unregistered needs this one (ADR 0620).
    pub fn require_all(self) -> Result<Vec<PathBuf>, BoxError> {
        if self.absent.is_empty() {
            return Ok(self.present);
        }
        let folders: Vec<_> = self
            .absent
            .iter()
            .map(|folder| folder.display().to_string())
            .collect();
        Err(format!(
            "cannot tell which workspaces another Lucidos install has: no config/workspaces.json in {}; \
             mount that folder or uninstall that Lucidos, then retry",
            folders.join(", ")
        )
        .into())
    }
}

fn unreadable_peer(folder: &Path, error: std::io::Error) -> BoxError {
    format!("read peer folder {}: {error}", folder.display()).into()
}

pub fn peer_registries(
    app_data: &Path,
    inventory: lucidos_installs::Inventory,
) -> Result<PeerRegistries, BoxError> {
    let app_data = app_data.canonicalize()?;
    let mut present = BTreeSet::new();
    let mut absent = BTreeSet::new();
    for install in inventory.installs {
        let Some(data) = install.data_dir else {
            if install.kind == lucidos_installs::InstallKind::HeadlessInstaller {
                return Err(format!(
                    "cannot tell which data folder {} uses; repair its service file {}, then retry",
                    install.name,
                    install
                        .agents
                        .iter()
                        .map(|agent| agent.path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .into());
            }
            continue;
        };
        let data = match data.canonicalize() {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                absent.insert(data);
                continue;
            }
            Err(e) => return Err(unreadable_peer(&data, e)),
        };
        if data != app_data {
            let registry = data.join("config/workspaces.json");
            let has = |path: &Path| path.try_exists().map_err(|e| unreadable_peer(&data, e));
            if has(&registry)? || has(&data.join(INSTALL_MARKER))? {
                present.insert(registry);
            } else {
                absent.insert(data);
            }
        }
    }
    Ok(PeerRegistries {
        present: present.into_iter().collect(),
        absent: absent.into_iter().collect(),
    })
}

pub fn candidate_paths<'a>(
    root: &'a Path,
    id: &'a str,
    reserved: &'a BTreeSet<PathBuf>,
) -> impl Iterator<Item = PathBuf> + 'a {
    (1..)
        .map(move |suffix| {
            if suffix == 1 {
                root.join(id)
            } else {
                root.join(format!("{id}-{suffix}"))
            }
        })
        .filter(|path| !reserved.contains(path))
}

pub struct AllocatedDirectory {
    path: PathBuf,
    original: File,
}

impl AllocatedDirectory {
    pub fn allocate(root: &Path, id: &str, reserved: &BTreeSet<PathBuf>) -> Result<Self, BoxError> {
        if !registry::is_valid_id(id) {
            return Err("invalid workspace address".into());
        }
        for path in candidate_paths(root, id, reserved) {
            match lucidos_home::create_new_storage_root(&path) {
                Ok(()) => {
                    return Ok(Self {
                        original: File::open(&path)?,
                        path,
                    })
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(
                        format!("create workspace directory {}: {e}", path.display()).into(),
                    )
                }
            }
        }
        unreachable!("allocation returns when it finds a free name")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record(&self, ws: &mut Workspace, gateway: &str) -> Result<(), BoxError> {
        self.verify()?;
        ws.dir = self
            .path
            .to_str()
            .ok_or("workspace path is not UTF-8")?
            .to_owned();
        let proof = registry::Provisioning::new(gateway)?;
        proof.write(&self.path, gateway)?;
        ws.cleanup.provisioning = Some(proof);
        Ok(())
    }

    fn verify(&self) -> Result<(), BoxError> {
        let original = self.original.metadata()?;
        let found = fs::symlink_metadata(&self.path)?;
        if !found.is_dir() || (found.dev(), found.ino()) != (original.dev(), original.ino()) {
            return Err(format!("workspace directory changed: {}", self.path.display()).into());
        }
        Ok(())
    }

    pub fn cleanup(&self) -> bool {
        let result = self.verify().and_then(|()| {
            fs::remove_dir_all(&self.path)?;
            File::open(self.path.parent().ok_or("workspace parent missing")?)?.sync_all()?;
            Ok(())
        });
        if let Err(error) = result {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not clean up {}: {error}",
                self.path.display()
            );
            return false;
        }
        true
    }
}

const ARCHIVE_INTENT: &str = "archive-restore-intent.json";

#[derive(Deserialize, Serialize)]
struct ArchiveIntent {
    id: String,
    directory: PathBuf,
    identity: (u64, u64),
}

fn archive_intent_path(app_data: &Path) -> Result<Option<PathBuf>, BoxError> {
    let file = app_data.join(ARCHIVE_INTENT);
    match fs::symlink_metadata(&file) {
        Ok(meta) if meta.is_file() && meta.len() <= 64 * 1024 => Ok(Some(file)),
        Ok(_) => Err("invalid archive restore journal".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn require_unreserved_archive_address(
    app_data: &Path,
    id: &str,
    directory: Option<&Path>,
) -> Result<(), BoxError> {
    if let Some(file) = archive_intent_path(app_data)? {
        let intent: ArchiveIntent = serde_json::from_reader(File::open(file)?)?;
        let overlap = directory
            .map(Path::canonicalize)
            .transpose()?
            .is_some_and(|path| {
                path.starts_with(&intent.directory) || intent.directory.starts_with(&path)
            });
        if id == intent.id || overlap {
            return Err(
                "An unfinished archive restore reserves this workspace. See the gateway log."
                    .into(),
            );
        }
    }
    Ok(())
}

pub fn require_no_pending_archive_restore(app_data: &Path) -> Result<(), BoxError> {
    if archive_intent_path(app_data)?.is_some() {
        return Err("An archive restore is unfinished. See the gateway log before restoring another archive or purging this install.".into());
    }
    Ok(())
}

pub fn record_archive_restore(
    app_data: &Path,
    id: &str,
    dir: &AllocatedDirectory,
) -> Result<(), BoxError> {
    require_no_pending_archive_restore(app_data)?;
    dir.verify()?;
    let intent = ArchiveIntent {
        id: id.to_owned(),
        directory: dir.path().to_owned(),
        identity: crate::trash::folder_identity(dir.path())?,
    };
    File::open(dir.path().parent().ok_or("workspace parent missing")?)?.sync_all()?;
    lucidos_gateway_base::atomic_file::write_owner_only(
        &app_data.join(ARCHIVE_INTENT),
        &serde_json::to_vec(&intent)?,
    )?;
    File::open(app_data)?.sync_all()?;
    Ok(())
}

pub fn clear_archive_restore(app_data: &Path) -> Result<(), BoxError> {
    if let Some(file) = archive_intent_path(app_data)? {
        fs::remove_file(file)?;
        File::open(app_data)?.sync_all()?;
    }
    Ok(())
}

pub fn recover_archive_restore(
    app_data: &Path,
    root: &Path,
    reg: &registry::Registry,
    gateway: &str,
) -> Result<(), BoxError> {
    let Some(file) = archive_intent_path(app_data)? else {
        return Ok(());
    };
    let intent: ArchiveIntent = serde_json::from_reader(File::open(file)?)?;
    let physical_root = physical_directory(root)?;
    if physical_root.as_deref() != intent.directory.parent() {
        return Err("archive restore directory is outside its storage root".into());
    }
    if physical_directory(&intent.directory)?.is_some() {
        let registered = reg
            .get(&intent.id)
            .filter(|ws| Path::new(&ws.dir) == intent.directory);
        let proof = registered
            .and_then(|ws| ws.cleanup.provisioning.as_ref())
            .ok_or_else(|| {
                format!(
                    "unfinished archive restore preserved at {}",
                    intent.directory.display()
                )
            })?;
        let actual = crate::trash::folder_identity(&intent.directory)?;
        crate::trash::require_same_mount(&intent.directory, root)?;
        if !crate::trash::same_folder_identity(actual, intent.identity) {
            return Err("archive restore directory was replaced".into());
        }
        proof.verify(&intent.directory, gateway)?;
    } else if reg.contains(&intent.id) {
        return Err("registered archive restore directory is missing".into());
    }
    clear_archive_restore(app_data)
}
