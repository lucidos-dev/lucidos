use crate::worktree_records::{
    copy_git_record, exists, holds_record, link_key, place_record, rebase_gitdir, same_record,
    saved_records, saved_worktree, Repository, RECOVERY_HEAD, RECOVERY_PACK,
};
use lucidos_gateway_base::{
    cleanup_process::CleanupCommand, offline_git::offline_git, registry::Workspace, BoxError,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub struct Listing {
    pub id: String,
    pub name: String,
    pub status: String,
    pub restore_available: bool,
    pub machine_made: bool,
    /// An interrupted workspace delete that "Finish delete" can complete.
    pub finish_available: bool,
    /// Whether Trash holds, or "Finish delete" will make, a database copy.
    pub database_backup: bool,
    /// An older Empty Trash may have deleted part of this entry.
    pub possibly_incomplete: bool,
    pub bytes: Option<u64>,
    pub warning: Option<String>,
}

impl Listing {
    fn new(id: String, name: String) -> Self {
        Self {
            id,
            name,
            status: "legacy".into(),
            restore_available: false,
            machine_made: false,
            finish_available: false,
            database_backup: false,
            possibly_incomplete: false,
            bytes: None,
            warning: None,
        }
    }

    /// The entry stays listed, but no action may start on it.
    fn needs_attention(&mut self, reason: impl Into<String>) {
        self.status = "needs-attention".into();
        self.restore_available = false;
        self.finish_available = false;
        self.warning = Some(reason.into());
    }

    fn note(&mut self, text: &str) {
        let warning = self.warning.get_or_insert_with(String::new);
        if !warning.is_empty() {
            warning.push(' ');
        }
        warning.push_str(text);
    }

    fn withhold_restore_without(&mut self, copies: Result<(), BoxError>, root: &Path) {
        if let (true, Err(error)) = (self.restore_available, copies) {
            self.restore_available = false;
            self.note(&format!(
                "This entry can't be restored: {error}. Its remaining files are in {}.",
                root.display()
            ));
        }
    }

    fn check_audit(&mut self, repaired: Result<(), BoxError>) {
        if let Err(error) = repaired {
            self.needs_attention(format!(
                "The deletion record of this entry could not be checked, so it can't be restored or emptied: {error}"
            ));
        }
    }
}

/// One row per Trash entry. An entry that cannot be read becomes a row that
/// says why, so it never hides the others.
pub fn list(app_data: &Path) -> Result<Vec<Listing>, BoxError> {
    let mut out = Vec::new();
    for (directory, prefix) in [("deleted", ""), ("deleted-snapshots", "snapshots:")] {
        let parent = app_data.join(directory);
        let entries = match std::fs::read_dir(&parent) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        for item in entries {
            let file_name = item?.file_name();
            let name = file_name.to_string_lossy();
            if name.starts_with(".preparing-") {
                continue;
            }
            let path = parent.join(&file_name);
            let mut row = Listing::new(format!("{prefix}{name}"), name.clone().into_owned());
            if file_name.to_str().is_none() {
                row.needs_attention(
                    "The name of this Trash entry is not valid UTF-8, so Lucidos can't restore or empty it.",
                );
            } else if let Err(error) = describe(&mut row, &parent, &path) {
                if !exists(&path).unwrap_or(true) {
                    continue;
                }
                row.needs_attention(format!("This Trash entry could not be read: {error}"));
            }
            out.push(row);
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn describe(row: &mut Listing, parent: &Path, path: &Path) -> Result<(), BoxError> {
    if !std::fs::symlink_metadata(path)?.is_dir() {
        row.needs_attention("Trash entry is not a directory");
        return Ok(());
    }
    if interrupted_purge(parent, &row.name)? {
        if let Some(name) = row.name.strip_prefix(PURGING_PREFIX) {
            row.name = name.to_owned();
        }
        row.needs_attention("Emptying Trash stopped partway. This entry can't be restored. Empty Trash again to remove it.");
        row.bytes = crate::cleanup::allocated_bytes(path).ok();
        return Ok(());
    }
    if row.id.starts_with("database-") && !legacy_folder(parent, &row.id)? {
        return describe_database(row, parent);
    }
    let journal = path.join("entry.json");
    match std::fs::symlink_metadata(&journal) {
        Ok(metadata) => {
            let read = (|| -> Result<Entry, BoxError> {
                if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
                    return Err("invalid Trash journal".into());
                }
                Ok(serde_json::from_reader(std::fs::File::open(&journal)?)?)
            })();
            match read {
                Ok(entry) => {
                    describe_entry(row, &entry, path);
                    row.check_audit(entry.repair_audit(path));
                }
                Err(_) => row.needs_attention(
                    "Trash journal could not be read; keep this entry for recovery",
                ),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => row.needs_attention("Trash journal is unavailable"),
    }
    match crate::cleanup::allocated_bytes(path) {
        Ok(bytes) => row.bytes = Some(bytes),
        Err(_) => {
            row.warning
                .get_or_insert_with(|| "Trash size is unavailable".into());
        }
    }
    Ok(())
}

fn describe_database(row: &mut Listing, parent: &Path) -> Result<(), BoxError> {
    let Ok((entry, root)) = DatabaseEntry::load(parent, &row.id) else {
        row.needs_attention("Database Trash journal could not be read");
        return Ok(());
    };
    if !entry.abandoned_staging.is_empty() {
        row.warning = Some(abandoned_staging_note(&entry.abandoned_staging));
    }
    row.restore_available =
        entry.phase == Phase::Prepared || (entry.dump_ready && entry.phase != Phase::Restored);
    if !entry.can_cancel_without_database()
        && matches!(entry.phase, Phase::Moved | Phase::Completed)
    {
        row.withhold_restore_without(require_dump(&root), &root);
    }
    row.status = serde_json::to_value(&entry.phase)?
        .as_str()
        .ok_or("invalid phase")?
        .into();
    row.bytes = crate::cleanup::allocated_bytes(&root).ok();
    row.check_audit(entry.repair_audit(&root));
    row.name = entry.database;
    Ok(())
}

fn describe_entry(row: &mut Listing, entry: &Entry, root: &Path) {
    row.restore_available = match entry.phase {
        Phase::Prepared => entry.source_identity.is_some(),
        Phase::Moved | Phase::DatabaseDropped | Phase::Completed | Phase::Restoring => {
            entry.workspace.is_none() || entry.dump_ready
        }
        Phase::Restored => false,
    };
    if entry.workspace.is_some()
        && !entry.dump_ready
        && matches!(entry.phase, Phase::DatabaseDropped | Phase::Completed)
    {
        row.warning = Some(
            "No committed database recovery copy; full workspace restore is unavailable".into(),
        );
    }
    if let Some(recovery) = &entry.recovery {
        if !recovery.abandoned_staging.is_empty() {
            row.warning = Some(abandoned_staging_note(&recovery.abandoned_staging));
        }
    }
    if let Some(text) = entry.recovered_files_note() {
        row.note(&text);
    }
    if !entry.source_repositories.is_empty() {
        row.note("Linked worktrees restore with detached HEADs at saved commits; reattach branches explicitly. A worktree whose Git record was never removed keeps its branch. Archives without saved commits require manual recovery.");
    }
    if entry.awaits_restore() {
        row.withhold_restore_without(entry.require_recovery_copies(root), root);
    }
    row.possibly_incomplete = entry.may_be_half_emptied(root);
    if row.possibly_incomplete {
        row.note(
            "Emptying Trash may have stopped partway through this entry. Some files may be missing.",
        );
    }
    row.finish_available = entry.workspace.is_some()
        && matches!(
            entry.phase,
            Phase::Prepared | Phase::Moved | Phase::DatabaseDropped
        );
    row.machine_made = entry
        .workspace
        .as_ref()
        .is_some_and(|ws| ws.cleanup.origin.is_machine_made());
    row.database_backup = entry.dump_ready
        || entry.workspace.as_ref().is_some_and(|ws| {
            ws.cleanup.backs_up_database_on_delete()
                && matches!(entry.phase, Phase::Prepared | Phase::Moved)
        });
    row.name = entry
        .workspace
        .as_ref()
        .map(|ws| ws.name.clone())
        .unwrap_or_else(|| entry.original_dir.display().to_string());
    row.status = match entry.phase {
        Phase::Prepared => "prepared",
        Phase::Moved => "moved",
        Phase::DatabaseDropped => "database-dropped",
        Phase::Completed => "completed",
        Phase::Restoring => "restoring",
        Phase::Restored => "restored",
    }
    .into();
}

fn abandoned_staging_note(databases: &[String]) -> String {
    format!(
        "Abandoned staging databases were preserved and still use disk space: {}",
        databases.join(", ")
    )
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Prepared,
    Moved,
    DatabaseDropped,
    Completed,
    Restoring,
    Restored,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub audit: Option<lucidos_gateway_base::cleanup_audit::Audit>,
    pub workspace: Option<Workspace>,
    pub original_dir: PathBuf,
    pub phase: Phase,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub source_repositories: Vec<PathBuf>,
    /// Repositories that no longer held the record of a worktree at delete.
    #[serde(default)]
    pub missing_repositories: Vec<PathBuf>,
    /// Folders in `.lucidos/recovered-worktrees` that a restore filled.
    #[serde(default)]
    pub recovered_worktrees: Vec<PathBuf>,
    #[serde(default)]
    pub recovery: Option<Recovery>,
    #[serde(default)]
    pub dump_ready: bool,
    #[serde(default)]
    pub deletion_operation: Option<String>,
    #[serde(default)]
    source_identity: Option<(u64, u64)>,
    /// Decided when a restore begins, because the restore changes the evidence.
    #[serde(default)]
    pub possibly_incomplete: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recovery {
    pub operation: String,
    #[serde(default)]
    pub abandoned_staging: Vec<String>,
    folder: (u64, u64),
    snapshots: Option<(u64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<RecoveryDestination>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecoveryDestination {
    pub source: PathBuf,
    pub target: PathBuf,
    pub provisioning: lucidos_gateway_base::registry::Provisioning,
}

pub fn rename_exclusive(source: &Path, target: &Path) -> Result<(), BoxError> {
    use std::os::unix::ffi::OsStrExt;
    let source = std::ffi::CString::new(source.as_os_str().as_bytes())?;
    let target = std::ffi::CString::new(target.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(source.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn same_mount(source: &Path, destination_parent: &Path) -> Result<bool, BoxError> {
    let parent = source.parent().ok_or("workspace has no parent")?;
    let mount = cleanup_mount_identity(source)?;
    Ok(mount == cleanup_mount_identity(parent)?
        && mount == cleanup_mount_identity(destination_parent)?)
}

pub fn require_same_mount(source: &Path, destination_parent: &Path) -> Result<(), BoxError> {
    if !same_mount(source, destination_parent)? {
        return Err("Path is mounted separately or on a different filesystem".into());
    }
    Ok(())
}

fn preflight_folder_move(source: &Path, trash: &Path) -> Result<(), BoxError> {
    if !same_mount(source, trash)? {
        return Err(
            "Cannot move a mounted workspace or move it across filesystems; no resources changed"
                .into(),
        );
    }
    let parent = source.parent().ok_or("workspace has no parent")?;
    let probe = tempfile::Builder::new()
        .prefix(".lucidos-move-probe-")
        .tempdir_in(parent)?;
    let destination = tempfile::tempdir_in(trash)?;
    let moved = destination.path().join("probe");
    rename_exclusive(probe.path(), &moved).map_err(|error| {
        format!("Workspace cleanup needs atomic rename to Trash on the same filesystem; no resources changed: {error}")
    })?;
    std::fs::remove_dir(moved)?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn cleanup_mount_identity(path: &Path) -> Result<u64, BoxError> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(path)?.dev())
}

#[cfg(target_os = "linux")]
fn cleanup_mount_identity(path: &Path) -> Result<u64, BoxError> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(path)?;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", directory.as_raw_fd()))?;
    mount_identity_from_fdinfo(&info)
}

#[cfg(any(target_os = "linux", test))]
fn mount_identity_from_fdinfo(info: &str) -> Result<u64, BoxError> {
    let mut identities = info.lines().filter_map(|line| line.strip_prefix("mnt_id:"));
    let id = identities
        .next()
        .ok_or("mount identity unavailable; cleanup refused")?
        .trim()
        .parse::<u64>()?;
    if id == 0 || identities.next().is_some() {
        return Err("invalid mount identity; cleanup refused".into());
    }
    Ok(id)
}

pub fn folder_identity(path: &Path) -> Result<(u64, u64), BoxError> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err("recovery folder is not a directory".into());
    }
    Ok((metadata.dev(), metadata.ino()))
}

/// Persisted journals keep `(st_dev, st_ino)` for compatibility, but compare
/// `st_ino` because macOS APFS reassigns `st_dev` on every reboot.
pub fn same_folder_identity(a: (u64, u64), b: (u64, u64)) -> bool {
    a.1 == b.1
}

impl Entry {
    pub fn find_workspace(
        parent: &Path,
        workspace: &Workspace,
    ) -> Result<Option<(Self, PathBuf)>, BoxError> {
        let entries = match std::fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut found = None;
        for item in entries {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str().filter(|name| name.starts_with("workspace-")) else {
                continue;
            };
            if lacks_journal_by_design(parent, name)? {
                continue;
            }
            let (entry, root) = Self::load(parent, name)?;
            if matches!(entry.phase, Phase::Completed | Phase::Restored) {
                continue;
            }
            if entry
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.id == workspace.id)
            {
                if entry.workspace.as_ref() != Some(workspace) || found.is_some() {
                    return Err("interrupted cleanup registration is ambiguous or changed".into());
                }
                found = Some((entry, root));
            }
        }
        Ok(found)
    }

    pub fn find_audit(
        parent: &Path,
        audit: &lucidos_gateway_base::cleanup_audit::Audit,
    ) -> Result<Option<(Self, PathBuf)>, BoxError> {
        let entries = match std::fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut found = None;
        for item in entries {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str().filter(|name| name.starts_with("workspace-")) else {
                continue;
            };
            if lacks_journal_by_design(parent, name)? {
                continue;
            }
            let (entry, root) = Self::load(parent, name)?;
            if entry.audit.as_ref() == Some(audit) {
                if found.is_some() {
                    return Err("multiple Trash journals for cleanup audit".into());
                }
                found = Some((entry, root));
            }
        }
        Ok(found)
    }

    /// Where an interrupted removal left the workspace's folder. Trash wins:
    /// something can recreate the original folder after the move.
    pub fn removal_location(&self, root: &Path) -> Result<PathBuf, BoxError> {
        let staged = root.join("workspace");
        Ok(if self.phase != Phase::Prepared || staged.try_exists()? {
            staged
        } else {
            self.original_dir.clone()
        })
    }

    pub fn reconcile_moved(&mut self, root: &Path) -> Result<(), BoxError> {
        if !matches!(
            self.phase,
            Phase::Prepared | Phase::Moved | Phase::DatabaseDropped
        ) {
            return Err("cleanup journal requires explicit Trash recovery".into());
        }
        match std::fs::symlink_metadata(&self.original_dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("original cleanup destination is occupied or unavailable".into()),
        }
        let staged = root.join("workspace");
        let actual = folder_identity(&staged)?;
        require_same_mount(&staged, root)?;
        if !self
            .source_identity
            .is_some_and(|expected| same_folder_identity(actual, expected))
        {
            return Err("moved cleanup folder identity changed".into());
        }
        if self.phase == Phase::Prepared {
            self.phase = Phase::Moved;
            self.save(root)?;
        }
        Ok(())
    }

    pub fn cancel_prepared(&mut self, root: &Path) -> Result<(), BoxError> {
        if self.phase != Phase::Prepared || self.source_identity.is_none() {
            return Err("prepared deletion no longer has its original folder".into());
        }
        let staged = root.join("workspace");
        let original_parent = self
            .original_dir
            .parent()
            .ok_or("workspace parent missing")?;
        match std::fs::symlink_metadata(&staged) {
            Ok(_) => {
                let actual = folder_identity(&staged)?;
                require_same_mount(&staged, original_parent)?;
                if !self
                    .source_identity
                    .is_some_and(|expected| same_folder_identity(actual, expected))
                {
                    return Err("prepared Trash folder identity changed".into());
                }
                rename_exclusive(&staged, &self.original_dir)?;
                std::fs::File::open(root)?.sync_all()?;
                std::fs::File::open(original_parent)?.sync_all()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let actual = folder_identity(&self.original_dir)?;
        require_same_mount(&self.original_dir, root)?;
        if !self
            .source_identity
            .is_some_and(|expected| same_folder_identity(actual, expected))
        {
            return Err("prepared workspace folder identity changed".into());
        }
        self.phase = Phase::Restored;
        self.save(root)
    }

    pub fn load(parent: &Path, id: &str) -> Result<(Self, PathBuf), BoxError> {
        if !id.starts_with("workspace-")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid Trash entry identity".into());
        }
        let root = parent.join(id);
        folder_identity(&root)?;
        let journal = root.join("entry.json");
        let metadata = std::fs::symlink_metadata(&journal)?;
        if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
            return Err("invalid Trash journal".into());
        }
        Ok((
            serde_json::from_reader(std::fs::File::open(journal)?)?,
            root,
        ))
    }

    pub fn begin_recovery(&mut self, root: &Path) -> Result<(), BoxError> {
        self.begin_recovery_at(root, None)
    }

    pub fn begin_recovery_at(
        &mut self,
        root: &Path,
        destination: Option<RecoveryDestination>,
    ) -> Result<(), BoxError> {
        if !self.source_repositories.is_empty() {
            let output = cleanup_git_command()?
                .arg("--version")
                .cleanup_output()
                .map_err(|error| {
                    format!("Git is required for worktree recovery; install Git and retry: {error}")
                })?;
            if !output.status.success() {
                return Err(
                    "Git is unavailable; repair the Git installation and retry recovery".into(),
                );
            }
        }
        self.repair_audit(root)?;
        if self.workspace.is_some() && !self.dump_ready {
            return Err("Trash has no committed database recovery copy".into());
        }
        if self.phase == Phase::Restoring && self.recovery.is_some() {
            return Ok(());
        }
        if !self.awaits_restore() {
            return Err("interrupted deletion needs reconciliation before restore".into());
        }
        self.require_recovery_copies(root)?;
        match std::fs::symlink_metadata(&self.original_dir) {
            Ok(_) => return Err("workspace destination is occupied".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        use std::io::Read;
        let mut token = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
        let token = token.iter().map(|b| format!("{b:02x}")).collect();
        let staged = root.join("workspace");
        let target = destination
            .as_ref()
            .map_or(self.original_dir.as_path(), |destination| {
                destination.target.as_path()
            });
        let target_parent = target.parent().ok_or("workspace parent missing")?;
        let folder = folder_identity(&staged)?;
        require_same_mount(&staged, target_parent)?;
        if self
            .source_identity
            .is_some_and(|identity| !same_folder_identity(folder, identity))
        {
            return Err("Trash source directory changed".into());
        }
        let snapshots = if root.join("snapshots").try_exists()? {
            let staged_snapshots = root.join("snapshots");
            let identity = folder_identity(&staged_snapshots)?;
            require_same_mount(&staged_snapshots, root)?;
            Some(identity)
        } else {
            None
        };
        self.recovery = Some(Recovery {
            operation: token,
            abandoned_staging: Vec::new(),
            folder,
            destination,
            snapshots,
        });
        self.possibly_incomplete = self.may_be_half_emptied(root);
        self.phase = Phase::Restoring;
        self.save(root)
    }

    /// The folder is in Trash and no restore has started.
    fn awaits_restore(&self) -> bool {
        matches!(
            self.phase,
            Phase::Completed | Phase::DatabaseDropped | Phase::Moved
        )
    }

    /// Refuses a restore that would start and then never finish.
    fn require_recovery_copies(&self, root: &Path) -> Result<(), BoxError> {
        let workspace = root.join("workspace");
        if crate::workspace_storage::physical_directory(&workspace)?.is_none() {
            return Err("its workspace folder is gone".into());
        }
        if self.workspace.is_some() {
            require_dump(root)?;
        }
        if self.source_repositories.is_empty() {
            return Ok(());
        }
        let backup = root.join("git-worktrees");
        if !is_file(&backup.join("complete"))? {
            return Err("its saved Git worktree records are incomplete".into());
        }
        let source = self.recovery_source();
        for (index, stored) in self.source_repositories.iter().enumerate() {
            let repository = workspace.join(stored);
            if !exists(&repository)? {
                let records = source.join(stored).join("worktrees");
                for record in saved_records(&backup.join(index.to_string()))? {
                    let name = record.file_name().ok_or("invalid worktree record name")?;
                    let old = records.join(name);
                    saved_worktree(&record, &old, [&source, &self.original_dir]).map_err(|e| {
                        format!(
                            "the saved record of worktree {} is unreadable: {e}",
                            name.to_string_lossy()
                        )
                    })?;
                }
                continue;
            }
            for record in saved_records(&backup.join(index.to_string()))? {
                let name = record.file_name().ok_or("invalid worktree record name")?;
                let live = repository.join("worktrees").join(name);
                if exists(&live)? && same_record(&record, &live)? {
                    continue;
                }
                for file in [RECOVERY_HEAD, RECOVERY_PACK] {
                    if !is_file(&record.join(file))? {
                        return Err(format!(
                            "the saved commit of worktree {} is gone",
                            name.to_string_lossy()
                        )
                        .into());
                    }
                }
            }
        }
        Ok(())
    }

    fn may_be_half_emptied(&self, root: &Path) -> bool {
        match self.phase {
            Phase::Completed => crate::trash_actions::changed_since_a_batch(root),
            Phase::Restoring | Phase::Restored => self.possibly_incomplete,
            Phase::Prepared | Phase::Moved | Phase::DatabaseDropped => false,
        }
    }

    pub fn recover_snapshots(&self, root: &Path, target: &Path) -> Result<(), BoxError> {
        let recovery = self.recovery.as_ref().ok_or("missing recovery identity")?;
        let Some(identity) = recovery.snapshots else {
            return Ok(());
        };
        let source = root.join("snapshots");
        let target_parent = target.parent().ok_or("snapshot parent missing")?;
        if source.try_exists()? {
            let actual = folder_identity(&source)?;
            require_same_mount(&source, root)?;
            if !same_folder_identity(actual, identity) {
                return Err("Trash snapshot identity changed".into());
            }
            std::fs::create_dir_all(target_parent)?;
            require_same_mount(&source, target_parent)?;
            rename_exclusive(&source, target)?;
        } else {
            let actual = folder_identity(target)?;
            require_same_mount(target, root)?;
            if !same_folder_identity(actual, identity) {
                return Err("snapshot destination occupied".into());
            }
        }
        std::fs::File::open(root)?.sync_all()?;
        std::fs::File::open(target_parent)?.sync_all()?;
        Ok(())
    }

    pub fn recover_folder(&mut self, root: &Path) -> Result<(), BoxError> {
        let recovery = self.recovery.clone().ok_or("missing recovery identity")?;
        let source = root.join("workspace");
        let target = &self.recovery_folder().to_owned();
        let target_parent = target.parent().ok_or("workspace parent missing")?;
        if source.try_exists()? {
            let actual = folder_identity(&source)?;
            require_same_mount(&source, target_parent)?;
            if !same_folder_identity(actual, recovery.folder) {
                return Err("Trash folder identity changed".into());
            }
            rename_exclusive(&source, target)?;
        } else {
            let actual = folder_identity(target)?;
            require_same_mount(target, root)?;
            if !same_folder_identity(actual, recovery.folder) {
                return Err("workspace destination is occupied".into());
            }
        }
        std::fs::File::open(root)?.sync_all()?;
        std::fs::File::open(target_parent)?.sync_all()?;
        self.restore_worktrees(root)?;
        self.set_worktrees_aside(root)?;
        if let Some(destination) = &recovery.destination {
            crate::workspace_git_links::repair(&self.original_dir, &destination.source, target)?;
            crate::workspace_relocation::record_move(
                target,
                &self.original_dir,
                &destination.source,
                recovery.folder,
                &[],
            )?;
        }
        Ok(())
    }

    /// The database proof comes after the recovery token is written. A native
    /// blocker may select the original path only before folder publication.
    pub fn retain_original_recovery(&mut self, root: &Path) -> Result<(), BoxError> {
        let staged = root.join("workspace");
        if self.phase != Phase::Restoring || self.recovery_location(root)? != staged {
            return Err("published Trash relocation still needs Claude Code verification".into());
        }
        let recovery = self.recovery.as_mut().ok_or("missing recovery identity")?;
        let destination = recovery
            .destination
            .as_ref()
            .ok_or("missing relocation target")?;
        let original_parent = self
            .original_dir
            .parent()
            .ok_or("missing original parent")?;
        if original_parent.canonicalize()?.as_path()
            != destination
                .source
                .parent()
                .ok_or("missing verified source parent")?
            || self.original_dir.file_name() != destination.source.file_name()
        {
            return Err("original Trash workspace path changed during database restore".into());
        }
        for path in [&self.original_dir, &destination.target] {
            match std::fs::symlink_metadata(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err("Trash recovery destination is occupied or unverifiable".into()),
            }
        }
        recovery.destination = None;
        self.save(root)
    }

    pub fn recovery_destination(&self) -> Option<&RecoveryDestination> {
        self.recovery.as_ref()?.destination.as_ref()
    }

    fn recovery_folder(&self) -> &Path {
        self.recovery_destination()
            .map_or(&self.original_dir, |destination| &destination.target)
    }

    pub fn recovery_location(&self, root: &Path) -> Result<PathBuf, BoxError> {
        let from = root.join("workspace");
        let to = self.recovery_folder();
        let identity = self
            .recovery
            .as_ref()
            .map(|r| r.folder)
            .or(self.source_identity)
            .ok_or("Trash folder identity is missing")?;
        let present = if crate::workspace_storage::physical_directory(&from)?.is_some() {
            &from
        } else {
            to
        };
        let actual = folder_identity(present)?;
        require_same_mount(present, root)?;
        if !same_folder_identity(actual, identity) {
            return Err("Trash folder identity changed".into());
        }
        Ok(present.to_owned())
    }

    pub fn save(&self, root: &Path) -> Result<(), BoxError> {
        let mut index = BLOCKED_RESOURCES.lock().unwrap();
        *index = None;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.as_file().sync_all()?;
        file.persist(root.join("entry.json"))?;
        std::fs::File::open(root)?.sync_all()?;
        self.repair_audit(root)
    }

    pub fn repair_audit(&self, root: &Path) -> Result<(), BoxError> {
        repair_audit(root, &self.phase, self.audit.as_ref())
    }

    pub fn prepare(
        parent: &Path,
        workspace: &Workspace,
        original_dir: PathBuf,
        dump: impl FnOnce(&Path) -> Result<(), BoxError>,
    ) -> Result<(Self, PathBuf), BoxError> {
        Self::prepare_resource(parent, Some(workspace.clone()), original_dir, dump)
    }

    pub fn prepare_folder(
        parent: &Path,
        original_dir: PathBuf,
    ) -> Result<(Self, PathBuf), BoxError> {
        Self::prepare_resource(parent, None, original_dir, |_| Ok(()))
    }

    fn prepare_resource(
        parent: &Path,
        workspace: Option<Workspace>,
        original_dir: PathBuf,
        dump: impl FnOnce(&Path) -> Result<(), BoxError>,
    ) -> Result<(Self, PathBuf), BoxError> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let source_identity = match folder_identity(&original_dir) {
            Ok(identity) => Some(identity),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(e) => return Err(e),
        };
        if source_identity.is_some() {
            preflight_folder_move(&original_dir, parent)?;
        }
        let Repositories {
            present: source_repositories,
            missing: missing_repositories,
        } = source_repositories(&original_dir)?;
        if !source_repositories.is_empty() {
            let original = original_dir.canonicalize()?;
            for stored in &source_repositories {
                let repository = Repository::new(stored, &original, &original);
                for record in repository.records()? {
                    repository.check(&record, None)?;
                }
            }
        }
        use std::io::Read;
        let mut token = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
        let deletion_operation = Some(token.iter().map(|b| format!("{b:02x}")).collect());
        let mut entry = Self {
            audit: None,
            deletion_operation,
            source_identity,
            dump_ready: false,
            source_repositories,
            missing_repositories,
            recovered_worktrees: Vec::new(),
            workspace,
            original_dir,
            recovery: None,
            possibly_incomplete: false,
            phase: Phase::Prepared,
            created_at: chrono::Utc::now(),
        };
        let pending = tempfile::Builder::new()
            .prefix(".preparing-workspace-")
            .tempdir_in(parent)?;
        entry.save(pending.path())?;
        let root = publish_prepared_entry(pending)?;
        std::fs::File::open(parent)?.sync_all()?;
        entry.backup_worktree_records(&root)?;
        dump(&root.join("database.dump"))?;
        entry.record_dump(&root)?;
        Ok((entry, root))
    }

    /// Commit `database.dump` when present. Absence means no copy was wanted.
    fn record_dump(&mut self, root: &Path) -> Result<(), BoxError> {
        match std::fs::symlink_metadata(root.join("database.dump")) {
            Ok(metadata) if metadata.is_file() && metadata.len() > 0 => {
                std::fs::File::open(root.join("database.dump"))?.sync_all()?;
                self.dump_ready = true;
                self.save(root)
            }
            Ok(_) => Err("invalid database recovery copy".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Commit a fresh dump of the still-present database in place of a copy
    /// an interrupted delete never committed.
    pub fn adopt_dump(&mut self, root: &Path, fresh: &Path) -> Result<(), BoxError> {
        if self.dump_ready || !matches!(self.phase, Phase::Prepared | Phase::Moved) {
            return Err("this Trash entry cannot take a new database recovery copy".into());
        }
        std::fs::rename(fresh, root.join("database.dump"))?;
        std::fs::File::open(root)?.sync_all()?;
        self.record_dump(root)?;
        if !self.dump_ready {
            return Err("invalid database recovery copy".into());
        }
        Ok(())
    }

    pub fn move_folder(&mut self, root: &Path) -> Result<(), BoxError> {
        if self.phase != Phase::Prepared {
            return Err("workspace changed after deletion preparation".into());
        }
        let actual = folder_identity(&self.original_dir)?;
        require_same_mount(&self.original_dir, root)?;
        if !self
            .source_identity
            .is_some_and(|expected| same_folder_identity(actual, expected))
        {
            return Err("workspace changed after deletion preparation".into());
        }
        rename_exclusive(&self.original_dir, &root.join("workspace"))?;
        std::fs::File::open(root)?.sync_all()?;
        if let Some(parent) = self.original_dir.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        self.phase = Phase::Moved;
        self.save(root)
    }

    /// Redo a worktree backup an interrupted delete left without its
    /// `complete` marker. Only a Prepared entry still has the folder in place.
    /// Refuse early if a later prune would refuse.
    pub fn complete_worktree_backup(&self, root: &Path) -> Result<(), BoxError> {
        let backup = root.join("git-worktrees");
        if self.source_repositories.is_empty() {
            return Ok(());
        }
        if backup.join("complete").is_file() {
            return self.check_live_records(root);
        }
        if self.phase != Phase::Prepared {
            return Err("worktree recovery copy is incomplete".into());
        }
        match std::fs::remove_dir_all(&backup) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            other => other?,
        }
        self.backup_worktree_records(root)
    }

    fn backup_worktree_records(&self, root: &Path) -> Result<(), BoxError> {
        if self.source_repositories.is_empty() {
            return Ok(());
        }
        let original = self.original_dir.canonicalize()?;
        let backup = root.join("git-worktrees");
        std::fs::create_dir(&backup)?;
        for (index, repository) in self.source_repositories.iter().enumerate() {
            let repository = Repository::new(repository, &original, &original);
            let destination = backup.join(index.to_string());
            std::fs::create_dir(&destination)?;
            for record in repository.records()? {
                let name = record.file_name().ok_or("invalid worktree record name")?;
                let target = destination.join(name);
                repository.back_up(&record, &target)?;
                backup_index_objects(&record, &target)?;
            }
            std::fs::File::open(&destination)?.sync_all()?;
        }
        std::fs::File::create(backup.join("complete"))?.sync_all()?;
        std::fs::File::open(&backup)?.sync_all()?;
        std::fs::File::open(root)?.sync_all()?;
        Ok(())
    }

    pub fn restore_worktrees(&self, root: &Path) -> Result<(), BoxError> {
        if self.source_repositories.is_empty() {
            return Ok(());
        }
        let backup = root.join("git-worktrees");
        if !std::fs::symlink_metadata(backup.join("complete"))?.is_file() {
            return Err("worktree recovery copy is incomplete".into());
        }
        let target = self.recovery_folder();
        let source = self.recovery_source();
        let mut records = Vec::new();
        let mut restored = Vec::new();
        for (index, stored) in self.source_repositories.iter().enumerate() {
            let repository = target.join(stored);
            if !exists(&repository)? {
                continue;
            }
            for record in saved_records(&backup.join(index.to_string()))? {
                let name = record.file_name().ok_or("invalid worktree record name")?;
                let destination = repository.join("worktrees").join(name);
                restored.push((repository.clone(), destination.clone()));
                let staging = tempfile::tempdir()?;
                let staged = staging.path().join("record");
                copy_git_record(&record, &staged)?;
                if self.recovery_destination().is_some() {
                    rebase_gitdir(
                        &staged,
                        &source.join(stored).join("worktrees").join(name),
                        &destination,
                        [&source, &self.original_dir],
                        target,
                    )?;
                }
                let occupied = exists(&destination)?;
                // Delete keeps some live records, so they still match as saved.
                if occupied
                    && (same_record(&record, &destination)? || same_record(&staged, &destination)?)
                {
                    continue;
                }
                let commit = std::fs::read(staged.join(RECOVERY_HEAD))
                    .map_err(|_| "missing saved worktree commit; manual recovery required")?;
                let oid = commit.strip_suffix(b"\n").unwrap_or(&commit);
                if !valid_object_id(oid) {
                    return Err("invalid saved worktree commit; manual recovery required".into());
                }
                std::fs::write(staged.join("HEAD"), &commit)?;
                std::fs::File::open(staged.join("HEAD"))?.sync_all()?;
                std::fs::remove_file(staged.join(RECOVERY_HEAD))?;
                if occupied {
                    if same_record(&staged, &destination)? {
                        continue;
                    }
                    return Err("Git worktree administrative record is occupied".into());
                }
                records.push((repository.clone(), staging, destination));
            }
        }
        for (repository, validated, destination) in records {
            let saved = validated.path().join("record");
            let pack = saved.join(RECOVERY_PACK);
            if pack.try_exists()? {
                unpack_saved_objects(cleanup_git_command()?, &repository, &pack)?;
            }
            let commit = std::fs::read_to_string(saved.join("HEAD"))?;
            let output = cleanup_git_command()?
                .arg("--git-dir")
                .arg(&repository)
                .args(["cat-file", "-t", commit.trim()])
                .cleanup_output()?;
            if !output.status.success() || output.stdout != b"commit\n" {
                return Err(
                    "saved worktree commit is unavailable; manual recovery required".into(),
                );
            }
            let parent = destination.parent().ok_or("missing worktree parent")?;
            std::fs::create_dir_all(parent)?;
            let staging = tempfile::tempdir_in(parent)?;
            let staged = staging.path().join("record");
            copy_git_record(&saved, &staged)?;
            if staged.join(RECOVERY_PACK).try_exists()? {
                std::fs::remove_file(staged.join(RECOVERY_PACK))?;
            }
            std::fs::File::open(&staged)?.sync_all()?;
            rename_exclusive(&staged, &destination)?;
            std::fs::File::open(parent)?.sync_all()?;
            std::fs::File::open(&repository)?.sync_all()?;
        }
        for (repository, record) in restored {
            link_key(&repository, &record)?;
        }
        Ok(())
    }

    /// Move each worktree whose Git record is gone out of `.lucidos/worktrees`,
    /// with its saved record. The engine deletes such a worktree there.
    fn set_worktrees_aside(&mut self, root: &Path) -> Result<(), BoxError> {
        let target = self.recovery_folder().to_owned();
        let source = self.recovery_source();
        let mut saved = Vec::new();
        for (index, stored) in self.source_repositories.iter().enumerate() {
            if exists(&target.join(stored))? {
                continue;
            }
            let records = source.join(stored).join("worktrees");
            for record in saved_records(&root.join("git-worktrees").join(index.to_string()))? {
                let name = record.file_name().ok_or("invalid worktree record name")?;
                let worktree =
                    saved_worktree(&record, &records.join(name), [&source, &self.original_dir])?;
                saved.push((worktree, record));
            }
        }
        let worktrees = Path::new(WORKTREES);
        let mut missing = Vec::new();
        if crate::workspace_storage::physical_directory(&target.join(worktrees))?.is_some() {
            for item in std::fs::read_dir(target.join(worktrees))? {
                let item = item?;
                if item.file_type()?.is_dir()
                    && crate::workspace_git_links::missing_record(
                        &self.original_dir,
                        &source,
                        &target,
                        &item.path(),
                    )?
                    .is_some()
                {
                    missing.push(item.file_name());
                }
            }
        }
        if missing.is_empty() && saved.is_empty() {
            return Ok(());
        }
        let recovered = target.join(RECOVERED_WORKTREES);
        if crate::workspace_storage::physical_directory(&recovered)?.is_none() {
            std::fs::create_dir_all(&recovered)?;
        }
        for name in missing {
            let worktree = target.join(worktrees).join(&name);
            let record = saved
                .iter()
                .position(|(path, _)| *path == worktrees.join(&name));
            if let Some(record) = record {
                place_record(&saved.swap_remove(record).1, &worktree)?;
            }
            let folder = free_folder(&recovered, &name)?;
            self.note_recovered(root, &folder)?;
            rename_exclusive(&worktree, &folder)?;
            std::fs::File::open(target.join(worktrees))?.sync_all()?;
        }
        for (worktree, record) in saved {
            if recovered_record(&recovered, &record)? {
                continue;
            }
            let name = worktree.file_name().ok_or("invalid Git worktree link")?;
            let folder = free_folder(&recovered, name)?;
            let staging = tempfile::tempdir_in(&recovered)?;
            let staged = staging.path().join("worktree");
            std::fs::create_dir(&staged)?;
            place_record(&record, &staged)?;
            self.note_recovered(root, &folder)?;
            rename_exclusive(&staged, &folder)?;
        }
        std::fs::File::open(&recovered)?.sync_all()?;
        Ok(())
    }

    /// Save the name first, so an interrupted restore can still report it.
    fn note_recovered(&mut self, root: &Path, folder: &Path) -> Result<(), BoxError> {
        let name = PathBuf::from(folder.file_name().ok_or("invalid recovery folder")?);
        if self.recovered_worktrees.contains(&name) {
            return Ok(());
        }
        self.recovered_worktrees.push(name);
        self.save(root)
    }

    /// Where the saved Git paths say the workspace was.
    fn recovery_source(&self) -> PathBuf {
        self.recovery_destination().map_or_else(
            || self.canonical_original(),
            |recovery| recovery.source.clone(),
        )
    }

    /// What the Trash row says about worktrees kept as plain files.
    fn recovered_files_note(&self) -> Option<String> {
        let list = |paths: Vec<PathBuf>| {
            let paths: Vec<_> = paths.iter().map(|p| p.display().to_string()).collect();
            paths.join(", ")
        };
        if self.phase == Phase::Restored {
            let folder = self.recovery_folder().join(RECOVERED_WORKTREES);
            let folders: Vec<_> = self
                .recovered_worktrees
                .iter()
                .map(|name| folder.join(name))
                .collect();
            return (!folders.is_empty()).then(|| {
                format!(
                    "The Git repository of some worktrees was missing. Their files are in: {}.",
                    list(folders)
                )
            });
        }
        let missing: Vec<_> = self
            .missing_repositories
            .iter()
            .map(|path| match path.parent() {
                Some(checkout) if path.ends_with(".git") => checkout.to_owned(),
                _ => path.clone(),
            })
            .collect();
        (!missing.is_empty()).then(|| {
            format!(
                "Missing Git repository: {}. Its worktrees are kept as files. Restore puts them in {RECOVERED_WORKTREES}.",
                list(missing)
            )
        })
    }

    pub fn prune_worktrees(&self, root: &Path) -> Result<(), BoxError> {
        if self.phase != Phase::DatabaseDropped {
            return Err("worktree pruning requires completed database teardown".into());
        }
        if !self.source_repositories.is_empty()
            && !std::fs::symlink_metadata(root.join("git-worktrees/complete"))?.is_file()
        {
            return Err("worktree recovery copy is incomplete".into());
        }
        self.check_live_records(root)?;
        let entry = root
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid Trash identity")?;
        self.each_saved_record(root, |repository, saved| repository.remove(saved, entry))
    }

    fn check_live_records(&self, root: &Path) -> Result<(), BoxError> {
        self.each_saved_record(root, |repository, saved| match repository.live(saved)? {
            Some(live) => repository.check(&live, Some(saved)),
            None => Ok(()),
        })
    }

    fn each_saved_record(
        &self,
        root: &Path,
        act: impl Fn(&Repository<'_>, &Path) -> Result<(), BoxError>,
    ) -> Result<(), BoxError> {
        let original = self.canonical_original();
        let staged = root.join("workspace");
        let current = if exists(&staged)? { &staged } else { &original };
        for (index, stored) in self.source_repositories.iter().enumerate() {
            let repository = Repository::new(stored, &original, current);
            for saved in saved_records(&root.join("git-worktrees").join(index.to_string()))? {
                act(&repository, &saved)?;
            }
        }
        Ok(())
    }

    /// Git records canonical paths. The folder itself may already be in Trash.
    fn canonical_original(&self) -> PathBuf {
        let parent = self.original_dir.parent().map(Path::canonicalize);
        match (parent, self.original_dir.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => self.original_dir.clone(),
        }
    }
}

fn is_file(path: &Path) -> Result<bool, BoxError> {
    Ok(exists(path)? && std::fs::symlink_metadata(path)?.is_file())
}

fn require_dump(root: &Path) -> Result<(), BoxError> {
    let dump = root.join("database.dump");
    if !is_file(&dump)? || std::fs::symlink_metadata(&dump)?.len() == 0 {
        return Err("its database recovery copy is unavailable".into());
    }
    Ok(())
}

const WORKTREES: &str = ".lucidos/worktrees";
const RECOVERED_WORKTREES: &str = ".lucidos/recovered-worktrees";

/// The first unused folder for `name`, so no earlier recovery is replaced.
fn free_folder(recovered: &Path, name: &std::ffi::OsStr) -> Result<PathBuf, BoxError> {
    let mut folder = recovered.join(name);
    let mut next = 2;
    while exists(&folder)? {
        let mut numbered = name.to_owned();
        numbered.push(format!("-{next}"));
        folder = recovered.join(numbered);
        next += 1;
    }
    Ok(folder)
}

fn recovered_record(recovered: &Path, saved: &Path) -> Result<bool, BoxError> {
    for item in std::fs::read_dir(recovered)? {
        let item = item?;
        if item.file_type()?.is_dir() && holds_record(&item.path(), saved)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn backup_index_objects(record: &Path, destination: &Path) -> Result<(), BoxError> {
    use std::io::Write;
    let head = cleanup_git_command()?
        .arg("--git-dir")
        .arg(record)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .cleanup_output()?;
    let oid = head.stdout.strip_suffix(b"\n").unwrap_or(&head.stdout);
    if !head.status.success() || !valid_object_id(oid) {
        return Err("could not resolve worktree commit for recovery".into());
    }
    let mut saved_head = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(destination.join(RECOVERY_HEAD))?;
    saved_head.write_all(&head.stdout)?;
    saved_head.sync_all()?;
    let mut objects = std::collections::BTreeSet::from([oid.to_vec()]);
    let output = cleanup_git_command()?
        .arg("--git-dir")
        .arg(record)
        .args(["ls-files", "--stage", "-z"])
        .cleanup_output()?;
    if !output.status.success() {
        return Err("could not read worktree index for recovery".into());
    }
    for entry in output.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let header = entry
            .split(|b| *b == b'\t')
            .next()
            .ok_or("invalid Git index record")?;
        let mut fields = header.split(|b| *b == b' ');
        let mode = fields.next().ok_or("missing Git index mode")?;
        let oid = fields.next().ok_or("missing Git index object")?;
        if mode == b"160000" || oid.iter().all(|b| *b == b'0') {
            continue;
        }
        if !valid_object_id(oid) {
            return Err("invalid Git index object".into());
        }
        objects.insert(oid.to_vec());
    }
    let pack = std::fs::File::create(destination.join(RECOVERY_PACK))?;
    let mut input = tempfile::tempfile()?;
    for oid in objects {
        input.write_all(&oid)?;
        input.write_all(b"\n")?;
    }
    use std::io::Seek;
    input.rewind()?;
    let output = cleanup_git_command()?
        .arg("--git-dir")
        .arg(record)
        .args([
            "pack-objects",
            "--stdout",
            "--revs",
            // A partial clone keeps lacking what it never downloaded.
            "--missing=allow-promisor",
        ])
        .stdin(input)
        .cleanup_output_to(pack.try_clone()?)?;
    if !output.status.success() {
        return Err("could not preserve staged Git objects".into());
    }
    pack.sync_all()?;
    std::fs::File::open(destination)?.sync_all()?;
    Ok(())
}

fn unpack_saved_objects(
    mut git: std::process::Command,
    repository: &Path,
    pack: &Path,
) -> Result<(), BoxError> {
    let output = git
        .arg("--git-dir")
        .arg(repository)
        .arg("unpack-objects")
        .stdin(std::fs::File::open(pack)?)
        .cleanup_bulk_output()?;
    if !output.status.success() {
        return Err("could not recover staged Git objects".into());
    }
    Ok(())
}

fn valid_object_id(oid: &[u8]) -> bool {
    matches!(oid.len(), 40 | 64) && oid.iter().all(u8::is_ascii_hexdigit)
}

fn cleanup_git_command() -> Result<std::process::Command, BoxError> {
    let path = resolve_cleanup_git(std::env::var_os("PATH").as_deref())?;
    Ok(offline_git(path))
}

fn resolve_cleanup_git(path: Option<&std::ffi::OsStr>) -> Result<PathBuf, BoxError> {
    resolve_cleanup_git_in(
        path,
        &[
            "/usr/bin/git",
            "/usr/local/bin/git",
            "/opt/homebrew/bin/git",
            "/bin/git",
        ],
    )
}

fn resolve_cleanup_git_in(
    path: Option<&std::ffi::OsStr>,
    standard: &[&str],
) -> Result<PathBuf, BoxError> {
    use std::os::unix::fs::PermissionsExt;
    standard
        .iter()
        .map(PathBuf::from)
        .chain(
            path.into_iter()
                .flat_map(std::env::split_paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("git")),
        )
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| {
            "Git was not found; install Git to archive or restore workspace worktrees, then retry"
                .into()
        })
}

pub fn retained_branches(workspace: &Path) -> Result<Vec<String>, BoxError> {
    let repositories = source_repositories(workspace)?.present;
    let original = workspace.canonicalize()?;
    let mut branches = std::collections::BTreeSet::new();
    for stored in repositories {
        for record in Repository::new(&stored, &original, &original).records()? {
            let head = std::fs::read_to_string(record.join("HEAD"))?;
            if let Some(branch) = head.trim_end_matches('\n').strip_prefix("ref: refs/heads/") {
                branches.insert(branch.to_owned());
            }
        }
    }
    Ok(branches.into_iter().collect())
}

#[derive(Default)]
struct Repositories {
    /// Relative when the repository is inside the workspace.
    present: Vec<PathBuf>,
    missing: Vec<PathBuf>,
}

/// A broken `.git` in the workspace folder itself is never "missing".
fn source_repositories(workspace: &Path) -> Result<Repositories, BoxError> {
    use std::os::unix::ffi::OsStringExt;
    let mut candidates = vec![workspace.to_owned()];
    let mut missing = std::collections::BTreeSet::new();
    let worktrees = workspace.join(WORKTREES);
    match std::fs::read_dir(&worktrees) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let canonical = workspace.canonicalize()?;
                let worktree = canonical.join(WORKTREES).join(entry.file_name());
                match crate::workspace_git_links::missing_record(
                    &canonical, &canonical, &canonical, &worktree,
                )? {
                    Some(record) => {
                        missing.insert(repository_of(&record));
                    }
                    None => candidates.push(entry.path()),
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut repositories = std::collections::BTreeSet::new();
    for candidate in candidates {
        if !candidate.join(".git").try_exists()? {
            continue;
        }
        let output = cleanup_git_command()?
            .arg("-C")
            .arg(&candidate)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .cleanup_output()?;
        if !output.status.success() {
            return Err(format!(
                "Cannot discover worktree repository; install or repair Git and retry: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let mut bytes = output.stdout;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        let repository = PathBuf::from(std::ffi::OsString::from_vec(bytes)).canonicalize()?;
        let workspace = workspace.canonicalize()?;
        repositories.insert(
            repository
                .strip_prefix(&workspace)
                .map(Path::to_owned)
                .unwrap_or(repository),
        );
    }
    Ok(Repositories {
        present: repositories.into_iter().collect(),
        missing: missing.into_iter().collect(),
    })
}

fn repository_of(record: &Path) -> PathBuf {
    match record.parent() {
        Some(records) if records.ends_with("worktrees") => {
            records.parent().unwrap_or(records).to_owned()
        }
        _ => record.to_owned(),
    }
}

fn publish_prepared_entry(pending: tempfile::TempDir) -> Result<PathBuf, BoxError> {
    let mut index = BLOCKED_RESOURCES.lock().unwrap();
    *index = None;
    let name = pending
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".preparing-"))
        .ok_or("invalid pending Trash identity")?;
    let parent = pending.path().parent().ok_or("missing Trash parent")?;
    let root = parent.join(name);
    rename_exclusive(pending.path(), &root)?;
    std::fs::File::open(parent)?.sync_all()?;
    Ok(root)
}

pub fn legacy_folder(parent: &Path, name: &str) -> Result<bool, BoxError> {
    let mut parts = name.rsplitn(3, '-');
    let time = parts.next().unwrap_or("");
    let date = parts.next().unwrap_or("");
    let id = parts.next().unwrap_or("");
    Ok(!id.is_empty()
        && date.len() == 8
        && date.bytes().all(|b| b.is_ascii_digit())
        && time.len() == 6
        && time.bytes().all(|b| b.is_ascii_digit())
        && !parent.join(name).join("entry.json").try_exists()?)
}

/// Renamed entries that Empty Trash is deleting. They may still hold a journal.
pub const PURGING_PREFIX: &str = ".purging-";

/// Whether Empty Trash started to delete this entry and stopped partway.
/// Older versions deleted in place, so a saved batch is their only proof.
pub fn interrupted_purge(parent: &Path, name: &str) -> Result<bool, BoxError> {
    if name.starts_with(PURGING_PREFIX) {
        return Ok(true);
    }
    if !name.starts_with("workspace-") && !name.starts_with("database-") {
        return Ok(false);
    }
    match std::fs::symlink_metadata(parent.join(name).join("entry.json")) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(!legacy_folder(parent, name)?
            && parent
                .parent()
                .is_some_and(|home| crate::trash_actions::named_by_a_batch(home, name))),
        Err(e) => Err(e.into()),
    }
}

fn lacks_journal_by_design(parent: &Path, name: &str) -> Result<bool, BoxError> {
    Ok(legacy_folder(parent, name)? || interrupted_purge(parent, name)?)
}

/// Refuses a tree that holds another mount, before anything deletes it.
pub fn require_single_mount(root: &Path) -> Result<(), BoxError> {
    require_single_mount_by(root, &cleanup_mount_identity)
}

fn require_single_mount_by(
    root: &Path,
    identity: &dyn Fn(&Path) -> Result<u64, BoxError>,
) -> Result<(), BoxError> {
    fn walk(
        directory: &Path,
        mount: u64,
        identity: &dyn Fn(&Path) -> Result<u64, BoxError>,
    ) -> Result<(), BoxError> {
        if identity(directory)? != mount {
            return Err(format!(
                "{} is a separate mount; unmount it and retry",
                directory.display()
            )
            .into());
        }
        for item in std::fs::read_dir(directory)? {
            let item = item?;
            if item.file_type()?.is_dir() {
                walk(&item.path(), mount, identity)?;
            }
        }
        Ok(())
    }
    walk(root, identity(root)?, identity)
}

#[derive(Default)]
struct BlockedResources {
    workspaces: std::collections::HashSet<String>,
    databases: std::collections::HashSet<String>,
}

struct BlockedIndex {
    parent: PathBuf,
    directory: Option<(u64, u64, i64, i64)>,
    resources: BlockedResources,
}

static BLOCKED_RESOURCES: std::sync::Mutex<Option<BlockedIndex>> = std::sync::Mutex::new(None);

pub fn require_no_unfinished_workspace_restore(app_data: &Path) -> Result<(), BoxError> {
    let Some(parent) = crate::workspace_storage::physical_directory(&app_data.join("deleted"))?
    else {
        return Ok(());
    };
    for item in std::fs::read_dir(&parent)? {
        let name = item?.file_name();
        let Some(id) = name.to_str().filter(|name| name.starts_with("workspace-")) else {
            continue;
        };
        if lacks_journal_by_design(&parent, id)? {
            continue;
        }
        let (entry, _) = Entry::load(&parent, id).map_err(|e| {
            format!(
                "Trash entry {} cannot be read: {e}. Move that folder out of Trash, then run the uninstall again.",
                parent.join(id).display()
            )
        })?;
        if entry.workspace.is_some() && entry.phase == Phase::Restoring {
            return Err("A workspace restore from Trash is unfinished. Recover it in the gateway before purging this install.".into());
        }
    }
    Ok(())
}

pub fn blocks(parent: &Path, id: &str) -> Result<bool, BoxError> {
    use std::os::unix::fs::MetadataExt;
    let mut cache = BLOCKED_RESOURCES.lock().unwrap();
    let directory = match std::fs::metadata(parent) {
        Ok(meta) => Some((meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if cache
        .as_ref()
        .is_none_or(|index| index.parent != parent || index.directory != directory)
    {
        *cache = Some(BlockedIndex {
            parent: parent.to_owned(),
            directory,
            resources: scan_blocked_resources(parent)?,
        });
    }
    let resources = &cache.as_ref().unwrap().resources;
    Ok(resources.workspaces.contains(id)
        || resources
            .databases
            .contains(&crate::postgres::database_name(id)?))
}

fn scan_blocked_resources(parent: &Path) -> Result<BlockedResources, BoxError> {
    let mut blocked = BlockedResources::default();
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(blocked),
        Err(e) => return Err(e.into()),
    };
    for item in entries {
        let item = item?;
        let name = item.file_name();
        if let Some(name) = name.to_str() {
            if name.starts_with(".preparing-") {
                continue;
            }
            if lacks_journal_by_design(parent, name)? {
                continue;
            }
            if name.starts_with("workspace-") && !item.path().join("entry.json").try_exists()? {
                return Err("modern Trash entry has no journal".into());
            }
        }
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("database-"))
        {
            let (entry, _) =
                DatabaseEntry::load(parent, name.to_str().ok_or("invalid Trash name")?)?;
            if !matches!(entry.phase, Phase::Completed | Phase::Restored) {
                blocked.databases.insert(entry.database);
            }
            continue;
        }
        let path = item.path().join("entry.json");
        if !path.try_exists()? {
            continue;
        }
        let entry: Entry = serde_json::from_reader(std::fs::File::open(path)?)?;
        let active = !matches!(entry.phase, Phase::Completed | Phase::Restored);
        if let Some(workspace) = entry.workspace.filter(|_| active) {
            blocked.workspaces.insert(workspace.id);
        }
    }
    Ok(blocked)
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn descriptor_mount_identity_requires_one_kernel_value() {
        assert_eq!(
            mount_identity_from_fdinfo("pos:\t0\nflags:\t010000000\nmnt_id:\t42\nino:\t100\n")
                .unwrap(),
            42
        );
        for invalid in ["", "mnt_id: invalid", "mnt_id: 0", "mnt_id: 1\nmnt_id: 2"] {
            assert!(mount_identity_from_fdinfo(invalid).is_err());
        }
    }

    #[test]
    fn a_nested_mount_is_refused_by_name() {
        let root = tempfile::tempdir().unwrap();
        let mounted = root.path().join("data/drive");
        std::fs::create_dir_all(&mounted).unwrap();
        require_single_mount(root.path()).unwrap();
        let error = require_single_mount_by(root.path(), &|path| {
            Ok(if path.starts_with(&mounted) { 2 } else { 1 })
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("data/drive"), "{error}");
    }

    #[test]
    fn move_preflight_leaves_source_and_trash_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let trash = root.path().join("trash");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&trash).unwrap();
        std::fs::write(source.join("keep"), "data").unwrap();
        preflight_folder_move(&source, &trash).unwrap();
        assert_eq!(
            std::fs::read_to_string(source.join("keep")).unwrap(),
            "data"
        );
        assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[test]
    fn blocked_index_tracks_journal_transitions_without_directory_changes() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("deleted");
        assert!(!blocks(&parent, "indexed").unwrap());
        let (mut entry, root) = DatabaseEntry::prepare(&parent, "lucidos_indexed").unwrap();
        assert!(blocks(&parent, "indexed").unwrap());
        assert!(!blocks(&parent, "unrelated").unwrap());
        let before = std::fs::metadata(&parent).unwrap().modified().unwrap();
        entry.phase = Phase::Restored;
        entry.save(&root).unwrap();
        assert_eq!(
            std::fs::metadata(&parent).unwrap().modified().unwrap(),
            before
        );
        assert!(!blocks(&parent, "indexed").unwrap());
        entry.phase = Phase::Moved;
        entry.save(&root).unwrap();
        assert!(blocks(&parent, "indexed").unwrap());
    }

    #[test]
    fn cleanup_git_resolves_without_shell_path_and_refuses_missing_installation() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("git");
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            super::resolve_cleanup_git_in(None, &[executable.to_str().unwrap()]).unwrap(),
            executable
        );
        assert_eq!(
            super::resolve_cleanup_git_in(Some(root.path().as_os_str()), &[]).unwrap(),
            executable
        );
        assert!(super::resolve_cleanup_git_in(None, &[])
            .unwrap_err()
            .to_string()
            .contains("install Git"));
    }

    use super::*;
    #[test]
    fn pending_database_journal_is_invisible_until_atomic_publication() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("deleted");
        std::fs::create_dir(&parent).unwrap();
        let pending = tempfile::Builder::new()
            .prefix(".preparing-database-")
            .tempdir_in(&parent)
            .unwrap();
        assert!(!blocks(&parent, "sample").unwrap());
        assert!(list(temp.path()).unwrap().is_empty());
        let (entry, root) = DatabaseEntry::prepare(&parent, "lucidos_sample").unwrap();
        entry.save(pending.path()).unwrap();
        assert!(!blocks(&parent, "another").unwrap());
        assert_eq!(list(temp.path()).unwrap().len(), 1);
        assert!(root.join("entry.json").is_file());
        assert!(blocks(&parent, "sample").unwrap());
        let published = publish_prepared_entry(pending).unwrap();
        assert!(published
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("database-"));
        assert!(published.join("entry.json").is_file());
    }

    #[test]
    fn failed_repository_observation_leaves_no_unjournalled_entry() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join(".git"), "gitdir: missing-repository\n").unwrap();
        let parent = temp.path().join("deleted");
        assert!(Entry::prepare_folder(&parent, source.clone()).is_err());
        assert!(source.is_dir());
        assert!(!blocks(&parent, "scratch").unwrap());
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 0);
    }

    #[test]
    fn legacy_prefixed_folders_do_not_poison_journal_scans() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
        let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
            temp.path(),
            "scratch",
            lucidos_gateway_base::cleanup_audit::Actor::Device {
                device_id: "test-device".into(),
            },
        )
        .unwrap();
        let parent = temp.path().join("deleted");
        for name in [
            "database-20250101-120000",
            "database-notes-20250101-120000",
            "workspace-2-20250101-120000",
        ] {
            std::fs::create_dir_all(parent.join(name)).unwrap();
        }
        assert!(!blocks(&parent, "scratch").unwrap());
        assert!(Entry::find_workspace(&parent, &workspace)
            .unwrap()
            .is_none());
        assert!(Entry::find_audit(&parent, &audit).unwrap().is_none());
        assert!(DatabaseEntry::find_audit(&parent, &audit)
            .unwrap()
            .is_none());
        std::fs::create_dir(parent.join("database-abcdef")).unwrap();
        assert!(blocks(&parent, "scratch").is_err());
        assert!(DatabaseEntry::find_audit(&parent, &audit).is_err());
        std::fs::remove_dir(parent.join("database-abcdef")).unwrap();
        std::fs::create_dir(parent.join("workspace-abcdef")).unwrap();
        assert!(blocks(&parent, "scratch").is_err());
        assert!(Entry::find_workspace(&parent, &workspace).is_err());
        assert!(Entry::find_audit(&parent, &audit).is_err());
    }

    #[test]
    fn workspace_retry_refuses_changed_or_multiple_active_journals() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let mut workspace =
            Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
        workspace.dir = source.to_string_lossy().into_owned();
        let parent = temp.path().join("deleted");
        let (mut entry, root) =
            Entry::prepare(&parent, &workspace, source.clone(), |_| Ok(())).unwrap();
        assert!(Entry::find_workspace(&parent, &workspace)
            .unwrap()
            .is_some());
        let mut changed = workspace.clone();
        changed.name = "Changed".into();
        assert!(Entry::find_workspace(&parent, &changed).is_err());
        let (mut second, second_root) =
            Entry::prepare(&parent, &workspace, source, |_| Ok(())).unwrap();
        assert!(Entry::find_workspace(&parent, &workspace).is_err());
        second.phase = Phase::Restored;
        second.save(&second_root).unwrap();
        assert!(Entry::find_workspace(&parent, &workspace)
            .unwrap()
            .is_some());
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        assert!(Entry::find_workspace(&parent, &workspace)
            .unwrap()
            .is_none());
    }

    #[test]
    fn moved_reconciliation_requires_exact_folder_and_vacant_original() {
        for obstruction in [
            "original",
            "replacement",
            "symlink",
            "missing-identity",
            "restoring",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let source = temp.path().join("source");
            std::fs::create_dir(&source).unwrap();
            let (mut entry, root) =
                Entry::prepare_folder(&temp.path().join("deleted"), source.clone()).unwrap();
            rename_exclusive(&source, &root.join("workspace")).unwrap();
            match obstruction {
                "original" => std::fs::create_dir(&source).unwrap(),
                "replacement" => {
                    std::fs::rename(root.join("workspace"), root.join("retained")).unwrap();
                    std::fs::create_dir(root.join("workspace")).unwrap();
                }
                "symlink" => {
                    std::fs::rename(root.join("workspace"), root.join("retained")).unwrap();
                    std::os::unix::fs::symlink(root.join("retained"), root.join("workspace"))
                        .unwrap();
                }
                "missing-identity" => entry.source_identity = None,
                "restoring" => entry.phase = Phase::Restoring,
                _ => unreachable!(),
            }
            assert!(entry.reconcile_moved(&root).is_err(), "{obstruction}");
            assert_ne!(entry.phase, Phase::Completed);
        }
    }

    #[test]
    fn folder_only_journal_restores_without_database_or_registration() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("unregistered");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("retained"), "unique work").unwrap();
        let (mut entry, root) =
            Entry::prepare_folder(&temp.path().join("deleted"), source.clone()).unwrap();
        assert!(entry.workspace.is_none());
        assert!(!entry.dump_ready);
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::DatabaseDropped;
        entry.save(&root).unwrap();
        entry.prune_worktrees(&root).unwrap();
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        assert!(list(temp.path()).unwrap()[0].restore_available);
        entry.begin_recovery(&root).unwrap();
        entry.recover_folder(&root).unwrap();
        assert_eq!(
            std::fs::read_to_string(source.join("retained")).unwrap(),
            "unique work"
        );
        assert!(!root.join("database.dump").exists());
    }

    #[test]
    fn prepared_recovery_reverses_move_before_phase_save_without_overwriting() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("retained"), "data").unwrap();
        let (mut entry, root) = Entry::prepare(
            &temp.path().join("trash"),
            &workspace(),
            source.clone(),
            |_| Ok(()),
        )
        .unwrap();
        std::fs::rename(&source, root.join("workspace")).unwrap();
        std::fs::create_dir(&source).unwrap();
        assert!(entry.cancel_prepared(&root).is_err());
        assert!(root.join("workspace/retained").exists());
        std::fs::remove_dir(&source).unwrap();
        entry.cancel_prepared(&root).unwrap();
        assert_eq!(
            std::fs::read_to_string(source.join("retained")).unwrap(),
            "data"
        );
        entry.phase = Phase::Prepared;
        entry.save(&root).unwrap();
        entry.cancel_prepared(&root).unwrap();
        assert_eq!(entry.phase, Phase::Restored);
    }

    #[test]
    fn prepared_cancellation_retains_partial_dump_and_checks_source_identity() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("trash");
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        assert!(
            Entry::prepare(&parent, &workspace(), source.clone(), |dump| {
                std::fs::write(dump, "partial")?;
                Err("injected dump failure".into())
            })
            .is_err()
        );
        let root = std::fs::read_dir(&parent)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let id = root.file_name().unwrap().to_str().unwrap();
        let (mut entry, _) = Entry::load(&parent, id).unwrap();
        assert!(!entry.dump_ready);
        std::fs::rename(&source, temp.path().join("original")).unwrap();
        std::fs::create_dir(&source).unwrap();
        assert!(entry.cancel_prepared(&root).is_err());
        std::fs::remove_dir(&source).unwrap();
        std::fs::rename(temp.path().join("original"), &source).unwrap();
        entry.cancel_prepared(&root).unwrap();
        assert_eq!(Entry::load(&parent, id).unwrap().0.phase, Phase::Restored);
        assert_eq!(
            std::fs::read_to_string(root.join("database.dump")).unwrap(),
            "partial"
        );
        assert!(!blocks(&parent, "scratch").unwrap());
    }

    #[test]
    fn move_refuses_replaced_source_and_occupied_trash_destination() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) = Entry::prepare(
            &temp.path().join("trash"),
            &workspace(),
            source.clone(),
            |_| Ok(()),
        )
        .unwrap();
        std::fs::rename(&source, temp.path().join("original")).unwrap();
        std::fs::create_dir(&source).unwrap();
        assert!(entry.move_folder(&root).is_err());
        std::fs::remove_dir(&source).unwrap();
        std::fs::rename(temp.path().join("original"), &source).unwrap();
        std::fs::create_dir(root.join("workspace")).unwrap();
        assert!(entry.move_folder(&root).is_err());
        assert!(source.is_dir());
        assert_eq!(entry.phase, Phase::Prepared);
    }

    #[test]
    fn completed_restore_refuses_uncommitted_dump() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) =
            Entry::prepare(&temp.path().join("trash"), &workspace(), source, |_| Ok(())).unwrap();
        entry.move_folder(&root).unwrap();
        std::fs::write(root.join("database.dump"), "partial").unwrap();
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        assert!(entry.begin_recovery(&root).is_err());
        assert!(entry.recovery.is_none());
    }

    #[test]
    fn recovery_retries_folder_publication_and_retains_dump() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("user-data"), "keep").unwrap();
        let (mut entry, root) = Entry::prepare(
            &temp.path().join("trash"),
            &workspace(),
            source.clone(),
            |dump| {
                std::fs::write(dump, "database")?;
                Ok(())
            },
        )
        .unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        entry.begin_recovery(&root).unwrap();
        let operation = entry.recovery.as_ref().unwrap().operation.clone();
        entry.recover_folder(&root).unwrap();
        let mut loaded: Entry =
            serde_json::from_reader(std::fs::File::open(root.join("entry.json")).unwrap()).unwrap();
        loaded.begin_recovery(&root).unwrap();
        assert_eq!(loaded.recovery.as_ref().unwrap().operation, operation);
        loaded.recover_folder(&root).unwrap();
        assert_eq!(
            std::fs::read_to_string(source.join("user-data")).unwrap(),
            "keep"
        );
        assert!(root.join("database.dump").exists());
        std::fs::rename(&source, temp.path().join("saved-source")).unwrap();
        std::fs::create_dir(&source).unwrap();
        assert!(loaded.recover_folder(&root).is_err());
    }

    #[test]
    fn recovery_snapshot_publication_is_exclusive_and_retryable() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) =
            Entry::prepare(&temp.path().join("trash"), &workspace(), source, |dump| {
                std::fs::write(dump, "database")?;
                Ok(())
            })
            .unwrap();
        entry.move_folder(&root).unwrap();
        std::fs::create_dir(root.join("snapshots")).unwrap();
        std::fs::write(root.join("snapshots/retained"), "snapshot").unwrap();
        entry.phase = Phase::Completed;
        entry.begin_recovery(&root).unwrap();
        let target = temp.path().join("snapshots");
        std::fs::create_dir(&target).unwrap();
        assert!(entry.recover_snapshots(&root, &target).is_err());
        assert!(root.join("snapshots/retained").exists());
        std::fs::remove_dir(&target).unwrap();
        entry.recover_snapshots(&root, &target).unwrap();
        entry.recover_snapshots(&root, &target).unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("retained")).unwrap(),
            "snapshot"
        );
    }

    #[test]
    fn recovery_refuses_occupied_destination_before_journaling() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) = Entry::prepare(
            &temp.path().join("trash"),
            &workspace(),
            source.clone(),
            |_| Ok(()),
        )
        .unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::Completed;
        std::fs::create_dir(&source).unwrap();
        assert!(entry.begin_recovery(&root).is_err());
        assert!(entry.recovery.is_none());
        assert!(root.join("workspace").exists());
        assert!(Entry::load(&temp.path().join("trash"), "../source").is_err());
    }

    #[test]
    fn listing_reports_no_dump_entries_as_files_only() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("original");
        std::fs::create_dir(&original).unwrap();
        let workspace = workspace();
        let (mut entry, root) =
            Entry::prepare(&temp.path().join("deleted"), &workspace, original, |_| {
                Ok(())
            })
            .unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        let rows = super::list(temp.path()).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].restore_available);
        assert!(rows[0]
            .warning
            .as_deref()
            .unwrap()
            .contains("full workspace restore is unavailable"));
        assert!(entry.begin_recovery(&root).is_err());
        assert!(root.join("workspace").is_dir());
    }

    fn conflicting_audit(
        home: &Path,
        resource: &str,
    ) -> lucidos_gateway_base::cleanup_audit::Audit {
        let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
            home,
            resource,
            lucidos_gateway_base::cleanup_audit::Actor::Device {
                device_id: "test-device".into(),
            },
        )
        .unwrap();
        audit.completed(home).unwrap();
        for event in std::fs::read_dir(home.join("cleanup-events")).unwrap() {
            let path = event.unwrap().path();
            if path.to_str().unwrap().ends_with("-WorkspaceDeleted.json") {
                std::fs::write(path, b"{}").unwrap();
            }
        }
        audit
    }

    fn completed_folder(home: &Path, name: &str) -> (Entry, PathBuf) {
        let source = home.join(name);
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) = Entry::prepare_folder(&home.join("deleted"), source).unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        (entry, root)
    }

    #[test]
    fn a_conflicting_audit_record_never_hides_the_other_entries() {
        for database in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let healthy = completed_folder(home, "healthy").1;
            let audit = conflicting_audit(home, "damaged");
            let damaged = if database {
                let (mut entry, root) =
                    DatabaseEntry::prepare(&home.join("deleted"), "lucidos_damaged").unwrap();
                std::fs::write(root.join("database.dump"), b"dump").unwrap();
                entry.commit_dump(&root).unwrap();
                entry.audit = Some(audit);
                entry.phase = Phase::Completed;
                assert!(entry.save(&root).is_err());
                root
            } else {
                let (mut entry, root) = completed_folder(home, "damaged");
                entry.audit = Some(audit);
                assert!(entry.save(&root).is_err());
                root
            };
            let rows = list(home).unwrap();
            assert_eq!(rows.len(), 2);
            let row = |root: &Path| {
                let id = root.file_name().unwrap().to_str().unwrap();
                rows.iter().find(|row| row.id == id).unwrap()
            };
            assert!(row(&healthy).restore_available);
            let bad = row(&damaged);
            assert_eq!(bad.status, "needs-attention");
            assert!(!bad.restore_available && !bad.finish_available);
            assert!(bad.name.ends_with("damaged") && bad.bytes.is_some());
            let warning = bad.warning.as_deref().unwrap();
            assert!(warning.contains("deletion record"), "{warning}");
            assert!(warning.contains("identity mismatch"), "{warning}");
            let batch = crate::trash_actions::freeze(home).unwrap();
            assert_eq!(batch.members.len(), 1);
            assert_eq!(batch.members[0].id, row(&healthy).id);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_utf8_never_hides_the_other_entries() {
        use std::os::unix::ffi::OsStrExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        completed_folder(home, "healthy");
        let name = std::ffi::OsStr::from_bytes(b"old-\xff-folder");
        std::fs::create_dir(home.join("deleted").join(name)).unwrap();
        let rows = list(home).unwrap();
        assert_eq!(rows.len(), 2);
        let bad = rows
            .iter()
            .find(|row| row.name.starts_with("old-"))
            .unwrap();
        assert_eq!(bad.status, "needs-attention");
        assert!(!bad.restore_available && !bad.finish_available);
        assert!(bad.warning.as_deref().unwrap().contains("UTF-8"));
        assert_eq!(rows.iter().filter(|row| row.restore_available).count(), 1);
    }

    #[test]
    fn an_unreadable_trash_folder_still_fails_the_list() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("deleted"), b"not a folder").unwrap();
        assert!(list(temp.path()).is_err());
    }

    #[test]
    fn listing_keeps_legacy_and_corrupt_entries_visible_without_exposing_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let trash = temp.path().join("deleted");
        std::fs::create_dir_all(trash.join("legacy")).unwrap();
        std::fs::create_dir(trash.join("broken")).unwrap();
        std::fs::write(trash.join("broken/entry.json"), "invalid").unwrap();
        std::fs::create_dir_all(temp.path().join("deleted-snapshots/legacy")).unwrap();
        std::os::unix::fs::symlink(temp.path(), trash.join("linked")).unwrap();
        let mut ws = workspace();
        ws.database_url = Some("secret".into());
        ws.cleanup.owner_token_digest = Some("private".into());
        let (_, root) =
            Entry::prepare(&trash, &ws, temp.path().join("source"), |_| Ok(())).unwrap();
        let listing = list(temp.path()).unwrap();
        assert_eq!(listing.len(), 5);
        assert!(listing
            .iter()
            .any(|e| e.id == "snapshots:legacy" && e.status == "legacy"));
        assert!(listing
            .iter()
            .any(|e| e.id == "linked" && e.status == "needs-attention" && e.bytes.is_none()));
        assert!(listing.iter().any(|e| e.status == "legacy"));
        assert!(listing.iter().any(|e| e.status == "needs-attention"));
        let prepared = listing
            .iter()
            .find(|e| e.id == root.file_name().unwrap().to_str().unwrap())
            .unwrap();
        assert_eq!(prepared.status, "prepared");
        let json = serde_json::to_string(&listing).unwrap();
        assert!(!json.contains("secret"));
        assert!(!json.contains("private"));
    }
    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn a_worktree_backup_starts_no_program_and_keeps_a_partial_clone() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let (source, clone) = (temp.path().join("source"), temp.path().join("clone"));
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q"]);
        for text in ["one", "two"] {
            std::fs::write(source.join("file.txt"), text).unwrap();
            git(&source, &["add", "."]);
            git(&source, &["commit", "-qm", text]);
        }
        git(&source, &["config", "uploadpack.allowFilter", "true"]);
        let url = format!("file://{}", source.display());
        let into = clone.to_str().unwrap();
        git(&source, &["clone", "-q", "--filter=blob:none", &url, into]);
        std::fs::write(clone.join("file.txt"), "staged").unwrap();
        git(&clone, &["add", "."]);
        let staged = git(&clone, &["rev-parse", ":file.txt"]);

        let ran = temp.path().join("ran");
        let planted = temp.path().join("planted.sh");
        std::fs::write(&planted, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        let planted = planted.to_str().unwrap();
        git(&clone, &["config", "core.fsmonitor", planted]);
        let remote = format!("ext::{planted}");
        git(&clone, &["config", "remote.origin.url", &remote]);
        git(&clone, &["config", "protocol.ext.allow", "always"]);

        let saved = temp.path().join("saved");
        std::fs::create_dir(&saved).unwrap();
        let backup = backup_index_objects(&clone.join(".git"), &saved);
        assert!(!ran.exists(), "git started a planted program");
        backup.unwrap();

        let restored = temp.path().join("restored");
        std::fs::create_dir(&restored).unwrap();
        git(&restored, &["init", "-q"]);
        let unpacked = std::process::Command::new("git")
            .current_dir(&restored)
            .args(["unpack-objects", "-q"])
            .stdin(std::fs::File::open(saved.join("index-objects.pack")).unwrap())
            .status();
        assert!(unpacked.unwrap().success());
        assert_eq!(git(&restored, &["cat-file", "-p", staged.trim()]), "staged");
    }

    #[test]
    fn external_worktree_prune_preserves_unique_branch_commits() {
        worktree_prune_preserves_unique_branch_commits(false);
    }

    #[test]
    fn internal_worktree_prune_preserves_unique_branch_commits() {
        worktree_prune_preserves_unique_branch_commits(true);
    }

    fn worktree_prune_preserves_unique_branch_commits(internal: bool) {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("workspace");
        let worktrees = source.join(".lucidos/worktrees");
        std::fs::create_dir_all(&worktrees).unwrap();
        let repo = if internal {
            source.clone()
        } else {
            temp.path().join("external")
        };
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init"]);
        git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
        let linked = worktrees.join("scratch");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "keep-work",
                linked.to_str().unwrap(),
            ],
        );
        git(&linked, &["commit", "--allow-empty", "-m", "unique work"]);
        assert_eq!(retained_branches(&source).unwrap(), vec!["keep-work"]);
        let before = crate::cleanup::folder_fingerprint(&source, false, 0).unwrap();
        git(&linked, &["checkout", "-b", "renamed-work"]);
        assert_ne!(
            before,
            crate::cleanup::folder_fingerprint(&source, false, 0).unwrap()
        );
        git(&linked, &["checkout", "keep-work"]);
        let tip = git(&repo, &["rev-parse", "keep-work"]);
        std::fs::write(linked.join("staged.txt"), b"staged version").unwrap();
        git(&linked, &["add", "staged.txt"]);
        std::fs::write(linked.join("staged.txt"), b"unstaged version").unwrap();
        let index = std::fs::read(repo.join(".git/worktrees/scratch/index")).unwrap();
        let blob = git(&linked, &["rev-parse", ":staged.txt"]);
        let (mut entry, root) =
            Entry::prepare(&temp.path().join("deleted"), &workspace(), source, |_| {
                Ok(())
            })
            .unwrap();
        assert_eq!(entry.source_repositories.len(), 1);
        std::fs::remove_dir_all(root.join("git-worktrees")).unwrap();
        std::fs::create_dir_all(root.join("git-worktrees/0")).unwrap();
        entry.complete_worktree_backup(&root).unwrap();
        assert!(root.join("git-worktrees/complete").is_file());
        entry.move_folder(&root).unwrap();
        assert!(
            entry.prune_worktrees(&root).is_err(),
            "must not prune before database teardown"
        );
        entry.phase = Phase::DatabaseDropped;
        entry.save(&root).unwrap();
        let complete = root.join("git-worktrees/complete");
        std::fs::rename(&complete, root.join("incomplete")).unwrap();
        assert!(entry.prune_worktrees(&root).is_err());
        std::fs::rename(root.join("incomplete"), &complete).unwrap();
        entry.prune_worktrees(&root).unwrap();
        let repo = if internal {
            root.join("workspace")
        } else {
            repo
        };
        assert!(
            !git(&repo, &["worktree", "list", "--porcelain"]).contains(linked.to_str().unwrap())
        );
        assert_eq!(git(&repo, &["rev-parse", "keep-work"]), tip);
        let backup = root.join("git-worktrees/0/scratch");
        assert_eq!(std::fs::read(backup.join("index")).unwrap(), index);
        assert_eq!(
            std::fs::read_to_string(backup.join("HEAD")).unwrap(),
            "ref: refs/heads/keep-work\n"
        );
        assert_eq!(
            std::fs::read(root.join("workspace/.lucidos/worktrees/scratch/staged.txt")).unwrap(),
            b"unstaged version"
        );
        std::fs::rename(root.join("workspace"), &entry.original_dir).unwrap();
        let repo = if internal {
            entry.original_dir.clone()
        } else {
            repo
        };
        let occupied = temp.path().join("occupied");
        git(
            &repo,
            &["worktree", "add", occupied.to_str().unwrap(), "keep-work"],
        );
        git(&occupied, &["commit", "--allow-empty", "-m", "later work"]);
        let advanced = git(&occupied, &["rev-parse", "HEAD"]);
        let saved_head = backup.join("lucidos-recovery-head");
        let saved_commit = std::fs::read(&saved_head).unwrap();
        std::fs::rename(&saved_head, backup.join("missing-head")).unwrap();
        assert!(entry.restore_worktrees(&root).is_err());
        std::fs::rename(backup.join("missing-head"), &saved_head).unwrap();
        for invalid in [b"ref: refs/heads/keep-work\n".as_slice(), blob.as_bytes()] {
            std::fs::write(&saved_head, invalid).unwrap();
            assert!(entry.restore_worktrees(&root).is_err());
            assert!(!repo.join(".git/worktrees/scratch").exists());
        }
        std::fs::write(&saved_head, saved_commit).unwrap();
        assert!(list(temp.path()).unwrap()[0]
            .warning
            .as_ref()
            .unwrap()
            .contains("detached HEADs"));
        assert!(entry.restore_worktrees(&root).is_ok());
        assert_eq!(git(&linked, &["rev-parse", "HEAD"]), tip);
        assert_eq!(
            git(&linked, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD\n"
        );
        assert_eq!(git(&occupied, &["rev-parse", "HEAD"]), advanced);
        assert!(entry.restore_worktrees(&root).is_ok());
        std::fs::write(repo.join(".git/worktrees/scratch/HEAD"), "occupied").unwrap();
        assert!(entry.restore_worktrees(&root).is_err());
        std::fs::rename(
            repo.join(".git/worktrees/scratch"),
            temp.path().join("first-replay"),
        )
        .unwrap();
        let blob = blob.trim();
        let loose = repo.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        std::fs::rename(loose, temp.path().join("removed-blob")).unwrap();
        let tip = tip.trim();
        let loose_commit = repo.join(".git/objects").join(&tip[..2]).join(&tip[2..]);
        std::fs::rename(loose_commit, temp.path().join("removed-commit")).unwrap();
        entry.restore_worktrees(&root).unwrap();
        assert_eq!(git(&linked, &["status", "--porcelain"]), "AM staged.txt\n");
        assert_eq!(git(&linked, &["show", ":staged.txt"]), "staged version");
        assert_eq!(git(&repo, &["rev-parse", "keep-work"]), advanced);
        Entry::prepare(
            &temp.path().join("deleted-again"),
            &workspace(),
            entry.original_dir.clone(),
            |_| Ok(()),
        )
        .unwrap();
    }

    #[test]
    fn restore_preflight_needs_each_saved_record_of_a_missing_repository() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("workspace");
        let worktrees = source.join(".lucidos/worktrees");
        std::fs::create_dir_all(&worktrees).unwrap();
        let repo = temp.path().join("external");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init"]);
        git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
        let linked = worktrees.join("scratch");
        git(&repo, &["worktree", "add", linked.to_str().unwrap()]);
        let (mut entry, root) =
            Entry::prepare(&temp.path().join("deleted"), &workspace(), source, |_| {
                Ok(())
            })
            .unwrap();
        std::fs::remove_dir_all(root.join("git-worktrees")).unwrap();
        std::fs::create_dir_all(root.join("git-worktrees/0")).unwrap();
        entry.complete_worktree_backup(&root).unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::DatabaseDropped;
        entry.save(&root).unwrap();
        entry.prune_worktrees(&root).unwrap();
        std::fs::remove_dir_all(&repo).unwrap();
        entry.workspace = None;
        entry.require_recovery_copies(&root).unwrap();

        std::fs::remove_file(root.join("git-worktrees/0/scratch/gitdir")).unwrap();
        let error = entry.require_recovery_copies(&root).unwrap_err();
        assert!(error.to_string().contains("scratch"), "{error}");
    }

    #[test]
    fn detached_recovery_preserves_conflict_stages() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let source = temp.path().join("workspace");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir_all(source.join(".lucidos/worktrees")).unwrap();
        git(&repo, &["init"]);
        std::fs::write(repo.join("file"), "base\n").unwrap();
        git(&repo, &["add", "file"]);
        git(&repo, &["commit", "-m", "base"]);
        let linked = source.join(".lucidos/worktrees/conflict");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "conflict",
                linked.to_str().unwrap(),
            ],
        );
        git(&linked, &["checkout", "-b", "other"]);
        std::fs::write(linked.join("file"), "other\n").unwrap();
        git(&linked, &["commit", "-am", "other"]);
        git(&linked, &["checkout", "conflict"]);
        std::fs::write(linked.join("file"), "ours\n").unwrap();
        git(&linked, &["commit", "-am", "ours"]);
        let merged = std::process::Command::new("git")
            .current_dir(&linked)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "merge",
                "other",
            ])
            .output()
            .unwrap();
        assert!(!merged.status.success());
        let stages = git(&linked, &["ls-files", "--stage"]);
        assert_eq!(stages.lines().count(), 3);
        let contents = std::fs::read(linked.join("file")).unwrap();
        let head = git(&linked, &["rev-parse", "HEAD"]);
        let (mut entry, root) =
            Entry::prepare(&temp.path().join("trash"), &workspace(), source, |_| Ok(())).unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::DatabaseDropped;
        entry.save(&root).unwrap();
        entry.prune_worktrees(&root).unwrap();
        std::fs::rename(root.join("workspace"), &entry.original_dir).unwrap();
        entry.restore_worktrees(&root).unwrap();
        assert_eq!(git(&linked, &["ls-files", "--stage"]), stages);
        assert_eq!(std::fs::read(linked.join("file")).unwrap(), contents);
        assert_eq!(git(&linked, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            git(&linked, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD\n"
        );
    }

    #[test]
    fn unpacking_a_large_repository_may_outlast_the_short_limit() {
        let slow_git = || {
            let mut git = std::process::Command::new("sh");
            git.args(["-c", "sleep 0.6; cat > /dev/null"]);
            git
        };
        lucidos_gateway_base::cleanup_process::shorten_timeout_for_test(
            std::time::Duration::from_millis(100),
        );
        let error = slow_git().cleanup_output().unwrap_err().to_string();
        assert!(error.contains("deadline"), "{error}");
        let temp = tempfile::tempdir().unwrap();
        let pack = temp.path().join("pack");
        std::fs::write(&pack, "objects").unwrap();
        unpack_saved_objects(slow_git(), temp.path(), &pack).unwrap();
    }

    #[test]
    fn recovery_copy_refuses_symlinks_without_reading_their_targets() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("record");
        std::fs::create_dir(&source).unwrap();
        let target = temp.path().join("private");
        std::fs::write(&target, b"not a Git record").unwrap();
        std::os::unix::fs::symlink(&target, source.join("index")).unwrap();
        let backup = temp.path().join("backup");
        assert!(copy_git_record(&source, &backup).is_err());
        assert!(!backup.join("index").exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"not a Git record");
    }
    pub(crate) fn workspace() -> Workspace {
        serde_json::from_value(
            serde_json::json!({"id":"scratch","name":"Scratch","port":9200,"dir":"scratch"}),
        )
        .unwrap()
    }
    #[test]
    fn failed_dump_keeps_source_and_journal() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        assert!(Entry::prepare(
            &temp.path().join("trash"),
            &workspace(),
            source.clone(),
            |_| Err("dump failed".into())
        )
        .is_err());
        assert!(source.is_dir());
        let journal = std::fs::read_dir(temp.path().join("trash"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("entry.json");
        let entry: Entry = serde_json::from_reader(std::fs::File::open(journal).unwrap()).unwrap();
        assert_eq!(entry.phase, Phase::Prepared);
        assert!(blocks(&temp.path().join("trash"), "scratch").unwrap());
    }
    #[test]
    fn failed_move_never_advances_to_database_drop() {
        let temp = tempfile::tempdir().unwrap();
        let (mut entry, root) = Entry::prepare(
            &temp.path().join("trash"),
            &workspace(),
            temp.path().join("missing"),
            |_| Ok(()),
        )
        .unwrap();
        assert!(entry.move_folder(&root).is_err());
        assert_eq!(entry.phase, Phase::Prepared);
        assert!(blocks(&temp.path().join("trash"), "scratch").unwrap());
    }
    #[test]
    fn dump_precedes_move_and_journal_survives_reload() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) = Entry::prepare(
            &temp.path().join("trash"),
            &workspace(),
            source.clone(),
            |path| {
                assert!(source.exists());
                std::fs::write(path, b"recovery")?;
                Ok(())
            },
        )
        .unwrap();
        entry.move_folder(&root).unwrap();
        assert!(!source.exists());
        assert!(root.join("workspace").is_dir());
        assert_eq!(
            std::fs::read(root.join("database.dump")).unwrap(),
            b"recovery"
        );
        let loaded: Entry =
            serde_json::from_reader(std::fs::File::open(root.join("entry.json")).unwrap()).unwrap();
        assert_eq!(loaded.phase, Phase::Moved);
        assert!(blocks(&temp.path().join("trash"), "scratch").unwrap());
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        assert!(!blocks(&temp.path().join("trash"), "scratch").unwrap());
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DatabaseEntry {
    #[serde(default)]
    pub audit: Option<lucidos_gateway_base::cleanup_audit::Audit>,
    pub database: String,
    pub phase: Phase,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub dump_ready: bool,
    #[serde(default)]
    pub drop_started: Option<bool>,
    pub deletion_operation: String,
    pub restore_operation: Option<String>,
    #[serde(default)]
    pub abandoned_staging: Vec<String>,
}
impl DatabaseEntry {
    pub fn find_audit(
        parent: &Path,
        audit: &lucidos_gateway_base::cleanup_audit::Audit,
    ) -> Result<Option<(Self, PathBuf)>, BoxError> {
        let entries = match std::fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut found = None;
        for item in entries {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str().filter(|name| name.starts_with("database-")) else {
                continue;
            };
            if lacks_journal_by_design(parent, name)? {
                continue;
            }
            let (entry, root) = Self::load(parent, name)?;
            if entry.audit.as_ref() == Some(audit) {
                if found.is_some() {
                    return Err("multiple Trash journals for cleanup audit".into());
                }
                found = Some((entry, root));
            }
        }
        Ok(found)
    }

    pub fn finish_dropped(&mut self, root: &Path, database_absent: bool) -> Result<(), BoxError> {
        if self.phase != Phase::Moved || self.drop_started != Some(true) || !self.dump_ready {
            return Err("interrupted database cleanup requires explicit Trash recovery".into());
        }
        if !database_absent {
            return Err(
                "database still exists; interrupted cleanup requires explicit Trash recovery"
                    .into(),
            );
        }
        self.commit_dump(root)?;
        self.phase = Phase::Completed;
        self.save(root)
    }

    pub fn prepare(parent: &Path, database: &str) -> Result<(Self, PathBuf), BoxError> {
        use std::os::unix::fs::DirBuilderExt;
        crate::postgres::validate_cleanup_database(database)?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let pending = tempfile::Builder::new()
            .prefix(".preparing-database-")
            .tempdir_in(parent)?;
        let entry = Self {
            audit: None,
            database: database.into(),
            phase: Phase::Prepared,
            created_at: chrono::Utc::now(),
            dump_ready: false,
            drop_started: Some(false),
            deletion_operation: database_operation()?,
            restore_operation: None,
            abandoned_staging: Vec::new(),
        };
        entry.save(pending.path())?;
        let root = publish_prepared_entry(pending)?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok((entry, root))
    }
    pub fn can_cancel_without_database(&self) -> bool {
        self.phase == Phase::Prepared || self.drop_started == Some(false)
    }
    pub fn load(parent: &Path, id: &str) -> Result<(Self, PathBuf), BoxError> {
        if !id.starts_with("database-")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid database Trash identity".into());
        }
        let root = parent.join(id);
        folder_identity(&root)?;
        let journal = root.join("entry.json");
        let metadata = std::fs::symlink_metadata(&journal)?;
        if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
            return Err("invalid database Trash journal".into());
        }
        let entry: Self = serde_json::from_reader(std::fs::File::open(journal)?)?;
        crate::postgres::validate_cleanup_database(&entry.database)?;
        Ok((entry, root))
    }
    pub fn save(&self, root: &Path) -> Result<(), BoxError> {
        let mut index = BLOCKED_RESOURCES.lock().unwrap();
        *index = None;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.as_file().sync_all()?;
        file.persist(root.join("entry.json"))?;
        std::fs::File::open(root)?.sync_all()?;
        self.repair_audit(root)
    }
    pub fn repair_audit(&self, root: &Path) -> Result<(), BoxError> {
        repair_audit(root, &self.phase, self.audit.as_ref())
    }
    pub fn commit_dump(&mut self, root: &Path) -> Result<(), BoxError> {
        require_dump(root)?;
        std::fs::File::open(root.join("database.dump"))?.sync_all()?;
        self.dump_ready = true;
        self.save(root)
    }
    pub fn begin_restore(&mut self, root: &Path) -> Result<(), BoxError> {
        self.repair_audit(root)?;
        if !self.dump_ready || self.phase == Phase::Restored {
            return Err("database recovery copy is not committed or already restored".into());
        }
        require_dump(root)?;
        if self.restore_operation.is_none() {
            self.restore_operation = Some(database_operation()?);
        }
        self.phase = Phase::Restoring;
        self.save(root)
    }
}
fn database_operation() -> Result<String, BoxError> {
    use std::io::Read;
    let mut token = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
    Ok(token.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod database_journal_tests {
    use super::*;
    #[test]
    fn database_journal_blocks_only_matching_workspace_reuse() {
        let temp = tempfile::tempdir().unwrap();
        let (mut entry, root) =
            DatabaseEntry::prepare(temp.path(), "lucidos_unregistered").unwrap();
        assert!(!blocks(temp.path(), "unrelated").unwrap());
        assert!(blocks(temp.path(), "unregistered").unwrap());
        entry.phase = Phase::Restored;
        entry.save(&root).unwrap();
        assert!(!blocks(temp.path(), "unregistered").unwrap());
    }

    #[test]
    fn database_journal_listing_preserves_incomplete_entries() {
        let temp = tempfile::tempdir().unwrap();
        let (mut entry, root) =
            DatabaseEntry::prepare(&temp.path().join("deleted"), "lucidos_unregistered").unwrap();
        let rows = list(temp.path()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "lucidos_unregistered");
        assert_eq!(rows[0].status, "prepared");
        assert!(rows[0].restore_available);
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        assert!(!list(temp.path()).unwrap()[0].restore_available);
        std::fs::write(root.join("entry.json"), b"broken").unwrap();
        assert_eq!(list(temp.path()).unwrap()[0].status, "needs-attention");
    }

    #[test]
    fn database_journal_requires_committed_dump_and_keeps_exact_name() {
        let temp = tempfile::tempdir().unwrap();
        let (mut entry, root) = DatabaseEntry::prepare(temp.path(), "lucidos_Legacy-name").unwrap();
        assert!(entry.begin_restore(&root).is_err());
        assert!(entry.commit_dump(&root).is_err());
        std::fs::write(root.join("database.dump"), b"recovery").unwrap();
        entry.commit_dump(&root).unwrap();
        entry.begin_restore(&root).unwrap();
        let operation = entry.restore_operation.clone();
        entry.begin_restore(&root).unwrap();
        assert_eq!(entry.restore_operation, operation);
        let (loaded, _) =
            DatabaseEntry::load(temp.path(), root.file_name().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(loaded.database, "lucidos_Legacy-name");
        assert_eq!(loaded.phase, Phase::Restoring);
        assert!(DatabaseEntry::load(temp.path(), "../outside").is_err());
        assert!(DatabaseEntry::prepare(temp.path(), "postgres").is_err());
    }

    #[test]
    fn trash_recovery_survives_device_id_change_after_reboot() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("deleted");
        let original = temp.path().join("workspace");
        std::fs::create_dir(&original).unwrap();
        let (mut entry, root) = Entry::prepare_folder(&parent, original.clone()).unwrap();
        entry.move_folder(&root).unwrap();
        // Simulate a reboot before the first restore starts.
        if let Some(id) = &mut entry.source_identity {
            id.0 = id.0.wrapping_add(5);
        }
        entry.save(&root).unwrap();
        let (mut loaded, _) =
            Entry::load(&parent, root.file_name().unwrap().to_str().unwrap()).unwrap();
        loaded.begin_recovery(&root).unwrap();
        // Simulate a second reboot between begin_recovery and recover_folder.
        if let Some(recovery) = &mut loaded.recovery {
            recovery.folder.0 = recovery.folder.0.wrapping_add(7);
        }
        loaded.save(&root).unwrap();
        let (mut reloaded, _) =
            Entry::load(&parent, root.file_name().unwrap().to_str().unwrap()).unwrap();
        reloaded.recover_folder(&root).unwrap();
        assert!(original.is_dir());
    }
}

fn repair_audit(
    root: &Path,
    phase: &Phase,
    audit: Option<&lucidos_gateway_base::cleanup_audit::Audit>,
) -> Result<(), BoxError> {
    if *phase == Phase::Completed {
        if let Some(audit) = audit {
            let home = root
                .parent()
                .and_then(Path::parent)
                .ok_or("missing Trash home")?;
            audit.completed(home)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod database_completion_tests {
    use super::*;

    #[test]
    fn recovery_requires_proven_drop_attempt_absence_and_durable_dump() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("deleted");
        let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
            temp.path(),
            "database:lucidos_scratch",
            lucidos_gateway_base::cleanup_audit::Actor::Device {
                device_id: "device".into(),
            },
        )
        .unwrap();
        let (mut entry, root) = DatabaseEntry::prepare(&parent, "lucidos_scratch").unwrap();
        entry.audit = Some(audit.clone());
        entry.save(&root).unwrap();
        assert!(!audit.is_completed(temp.path()).unwrap());
        assert!(entry.finish_dropped(&root, true).is_err());
        std::fs::write(root.join("database.dump"), b"dump").unwrap();
        entry.commit_dump(&root).unwrap();
        entry.phase = Phase::Moved;
        for started in [None, Some(false)] {
            entry.drop_started = started;
            assert!(entry.finish_dropped(&root, true).is_err());
        }
        entry.drop_started = Some(true);
        entry.save(&root).unwrap();
        assert!(entry.finish_dropped(&root, false).is_err());
        assert!(!audit.is_completed(temp.path()).unwrap());
        let (mut recovered, recovered_root) =
            DatabaseEntry::find_audit(&parent, &audit).unwrap().unwrap();
        assert_eq!(recovered_root, root);
        std::fs::remove_file(root.join("database.dump")).unwrap();
        assert!(recovered.finish_dropped(&root, true).is_err());
        assert!(!audit.is_completed(temp.path()).unwrap());
        std::fs::write(root.join("database.dump"), b"dump").unwrap();
        recovered.finish_dropped(&root, true).unwrap();
        assert!(audit.is_completed(temp.path()).unwrap());
        assert_eq!(
            DatabaseEntry::load(&parent, root.file_name().unwrap().to_str().unwrap())
                .unwrap()
                .0
                .phase,
            Phase::Completed
        );
        let (mut duplicate, _) = DatabaseEntry::prepare(&parent, "lucidos_scratch").unwrap();
        duplicate.audit = Some(audit.clone());
        let second = std::fs::read_dir(&parent)
            .unwrap()
            .map(|item| item.unwrap().path())
            .find(|path| path != &root)
            .unwrap();
        duplicate.save(&second).unwrap();
        assert!(DatabaseEntry::find_audit(&parent, &audit).is_err());
    }
}
