use crate::registry::{self, Workspace};
use crate::BoxError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[cfg(test)]
#[path = "workspace_storage_tests.rs"]
mod tests;

pub(crate) const INSTALL_MARKER: &str = "managed-workspaces";
const WORKSPACE_MARKER: &str = ".lucidos/managed-workspace";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Provisioning {
    gateway: String,
    nonce: String,
}

impl Provisioning {
    pub(crate) fn new(gateway: &str) -> Result<Self, BoxError> {
        Ok(Self {
            gateway: gateway.to_string(),
            nonce: lucidos_local_token::mint_hex(32)?,
        })
    }

    pub(crate) fn write(&self, dir: &Path, gateway: &str) -> Result<(), BoxError> {
        if self.gateway != gateway {
            return Err("workspace provisioning belongs to another gateway".into());
        }
        let path = dir.join(WORKSPACE_MARKER);
        let runtime = path.parent().expect("workspace marker has a parent");
        match fs::symlink_metadata(runtime) {
            Ok(meta) if meta.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                lucidos_home::create_new_storage_root(runtime)?
            }
            Ok(_) => {
                return Err(format!("{} is not a physical directory", runtime.display()).into())
            }
            Err(e) => return Err(e.into()),
        }
        crate::atomic_file::write_owner_only(&path, &serde_json::to_vec(self)?)?;
        File::open(runtime)?.sync_all()?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub(crate) fn verify(&self, dir: &Path, gateway: &str) -> Result<(), BoxError> {
        let path = dir.join(WORKSPACE_MARKER);
        if self.gateway != gateway
            || !fs::symlink_metadata(path.parent().expect("workspace marker has a parent"))?
                .is_dir()
            || !fs::symlink_metadata(&path)?.is_file()
            || serde_json::from_slice::<Self>(&fs::read(&path)?)? != *self
        {
            return Err(format!("cannot verify provisioning of {}", dir.display()).into());
        }
        Ok(())
    }
}

pub(crate) fn prepare_root(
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

pub(crate) fn mark_install(app_data: &Path) -> Result<(), BoxError> {
    let path = app_data.join(INSTALL_MARKER);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => return Ok(()),
        Ok(_) => {
            return Err(format!("invalid managed workspace marker at {}", path.display()).into())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    crate::atomic_file::write_owner_only(&path, b"")?;
    File::open(app_data)?.sync_all()?;
    Ok(())
}

pub(crate) fn physical_directory(path: &Path) -> Result<Option<PathBuf>, BoxError> {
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
        Err(e) => return Err(format!("read {}: {e}", path.display()).into()),
    };
    serde_json::from_slice::<InstallRegistry>(&raw)
        .map(|registry| registry.workspaces)
        .map_err(|e| format!("parse {}: {e}", path.display()).into())
}

fn managed_directories(
    app_data: &Path,
    root: &Path,
    workspaces: &[Workspace],
) -> Result<Vec<PathBuf>, BoxError> {
    let mut managed = Vec::new();
    if workspaces
        .iter()
        .all(|ws| ws.cleanup.provisioning.is_none())
    {
        return Ok(managed);
    }
    let gateway = fs::read_to_string(app_data.join("gateway-identity"))?;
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
            provisioning
                .verify(&dir, &gateway)
                .map_err(|e| format!("verify {}: {e}", dir.display()))?;
            managed.push(dir);
        }
    }
    Ok(managed)
}

pub(crate) fn require_lock(path: &Path) -> Result<lucidos_owner_lock::OwnerLock, BoxError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Ok(_) => return Err(format!("invalid lock at {}", path.display()).into()),
        Err(e) => return Err(e.into()),
    }
    lucidos_owner_lock::OwnerLock::try_acquire(path)?
        .ok_or_else(|| format!("a Lucidos process is running (holds {})", path.display()).into())
}

pub(crate) fn workspace_in_use(dir: &Path) -> Result<bool, BoxError> {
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
    Ok(engine::live_pid(dir).is_some_and(crate::stack::pid_is_live))
}

pub(crate) fn legacy_relative_dir(ws: &Workspace) -> Option<PathBuf> {
    if ws.cleanup.provisioning.is_some() || !registry::is_valid_id(&ws.id) {
        return None;
    }
    let path = Path::new(lucidos_home::WORKSPACES_DIR_NAME).join(&ws.id);
    (Path::new(&ws.dir) == path).then_some(path)
}

pub(crate) fn lock_stopped_workspace(
    dir: &Path,
) -> Result<[lucidos_owner_lock::OwnerLock; 2], BoxError> {
    use lucidos_owner_lock::engine;
    if workspace_in_use(dir)? {
        return Err(format!("a workspace engine is running in {}", dir.display()).into());
    }
    Ok([
        require_lock(&engine::successor_lock_path(dir))?,
        require_lock(&engine::lock_path(dir))?,
    ])
}

fn purge(app_data: &Path, root: &Path, peers: &[PathBuf]) -> Result<(), BoxError> {
    crate::server::workspace_relocation::require_no_pending_moves(app_data)?;
    require_no_pending_archive_restore(app_data)?;
    let workspaces = read_install_registry(app_data)?;
    let mut managed = managed_directories(app_data, root, &workspaces)?;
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
    let mut locks = Vec::new();
    for dir in &managed {
        protected.require_unowned_directory(dir)?;
        locks.extend(lock_stopped_workspace(dir)?);
    }
    if app_data.join("pgdata/postmaster.pid").try_exists()? {
        return Err("embedded Postgres has not stopped".into());
    }
    for dir in managed.iter().filter(|dir| !dir.starts_with(app_data)) {
        fs::remove_dir_all(dir).map_err(|e| format!("delete {}: {e}", dir.display()))?;
    }
    fs::remove_dir_all(app_data).map_err(|e| format!("delete {}: {e}", app_data.display()).into())
}

pub(crate) fn install_maintenance(app_data: &Path, remove_data: bool) -> Result<(), BoxError> {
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
    let _publication = crate::server::cleanup_actions::ResourcePublicationLock::acquire(&home)?;
    if !remove_data {
        let workspaces = read_install_registry(&app_data)?;
        let managed = managed_directories(&app_data, &root, &workspaces)?;
        for dir in &managed {
            crate::stack::reclaim_stale_engine(dir);
        }
        let deadline = std::time::Instant::now() + lucidos_owner_lock::engine::TEARDOWN_DEADLINE;
        for dir in &managed {
            while workspace_in_use(dir)? {
                if std::time::Instant::now() >= deadline {
                    return Err(
                        format!("the workspace engine has not stopped: {}", dir.display()).into(),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        return Ok(());
    }
    let peers = peer_registry_paths(
        &app_data,
        lucidos_installs::scan_this_machine(Some(app_data.clone())),
    )?;
    purge(&app_data, &root, &peers)
}

pub(crate) fn peer_registry_paths(
    app_data: &Path,
    inventory: lucidos_installs::Inventory,
) -> Result<Vec<PathBuf>, BoxError> {
    let app_data = app_data.canonicalize()?;
    let mut peers = BTreeSet::new();
    for install in inventory.installs {
        let Some(data) = install.data_dir else {
            continue;
        };
        if let Some(data) = physical_directory(&data)? {
            if data != app_data {
                let registry = data.join("config/workspaces.json");
                if registry.try_exists()? || data.join(INSTALL_MARKER).try_exists()? {
                    peers.insert(registry);
                }
            }
        }
    }
    Ok(peers.into_iter().collect())
}

pub(crate) fn candidate_paths<'a>(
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

pub(crate) struct AllocatedDirectory {
    path: PathBuf,
    original: File,
}

impl AllocatedDirectory {
    pub(crate) fn allocate(
        root: &Path,
        id: &str,
        reserved: &BTreeSet<PathBuf>,
    ) -> Result<Self, BoxError> {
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

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn record(&self, ws: &mut Workspace, gateway: &str) -> Result<(), BoxError> {
        self.verify()?;
        ws.dir = self
            .path
            .to_str()
            .ok_or("workspace path is not UTF-8")?
            .to_owned();
        let proof = Provisioning::new(gateway)?;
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

    pub(crate) fn cleanup(&self) -> bool {
        let result = self.verify().and_then(|()| {
            fs::remove_dir_all(&self.path)?;
            File::open(self.path.parent().ok_or("workspace parent missing")?)?.sync_all()?;
            Ok(())
        });
        if let Err(error) = result {
            crate::log_legacy!(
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

pub(crate) fn require_unreserved_archive_address(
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

pub(crate) fn require_no_pending_archive_restore(app_data: &Path) -> Result<(), BoxError> {
    if archive_intent_path(app_data)?.is_some() {
        return Err("An archive restore is unfinished. See the gateway log before restoring another archive or purging this install.".into());
    }
    Ok(())
}

pub(crate) fn record_archive_restore(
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
    crate::atomic_file::write_owner_only(
        &app_data.join(ARCHIVE_INTENT),
        &serde_json::to_vec(&intent)?,
    )?;
    File::open(app_data)?.sync_all()?;
    Ok(())
}

pub(crate) fn clear_archive_restore(app_data: &Path) -> Result<(), BoxError> {
    if let Some(file) = archive_intent_path(app_data)? {
        fs::remove_file(file)?;
        File::open(app_data)?.sync_all()?;
    }
    Ok(())
}

pub(crate) fn recover_archive_restore(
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
