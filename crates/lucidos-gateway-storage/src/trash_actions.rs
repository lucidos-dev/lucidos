use crate::cleanup_actions;
use crate::worktree_records::exists;
use lucidos_gateway_base::operation_lock::{OperationGuard, OperationKey};
use lucidos_gateway_base::BoxError;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Serialize, Deserialize)]
pub struct EmptyBatch {
    pub id: String,
    pub phrase: String,
    pub members: Vec<EmptyMember>,
    pub results: Vec<cleanup_actions::MemberResult>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EmptyMember {
    pub id: String,
    pub bytes: u64,
    fingerprint: String,
    workspace: Option<String>,
    #[serde(default)]
    shared_files: std::collections::BTreeSet<(u64, u64)>,
}

fn entry_path(app_data: &Path, id: &str) -> Result<PathBuf, BoxError> {
    let (parent, name) = match id.strip_prefix("snapshots:") {
        Some(name) => ("deleted-snapshots", name),
        None => ("deleted", id),
    };
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err("invalid Trash identity".into());
    }
    Ok(app_data.join(parent).join(name))
}

fn observe(app_data: &Path, id: &str) -> Result<EmptyMember, BoxError> {
    observe_with_shared_files(app_data, id, None)
}

fn observe_with_shared_files(
    app_data: &Path,
    id: &str,
    frozen_shared_files: Option<&std::collections::BTreeSet<(u64, u64)>>,
) -> Result<EmptyMember, BoxError> {
    let root = entry_path(app_data, id)?;
    if !std::fs::symlink_metadata(&root)?.is_dir() {
        return Err("Trash entry is not a directory".into());
    }
    let journal = root.join("entry.json");
    let parent = root.parent().ok_or("missing Trash parent")?;
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid Trash identity")?;
    let interrupted = crate::trash::interrupted_purge(parent, name)?;
    let workspace = match std::fs::symlink_metadata(&journal) {
        _ if interrupted => None,
        Ok(metadata) => {
            if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
                return Err("invalid Trash journal".into());
            }
            if id.starts_with("database-") {
                let (entry, _) = crate::trash::DatabaseEntry::load(&app_data.join("deleted"), id)?;
                if !matches!(
                    entry.phase,
                    crate::trash::Phase::Completed | crate::trash::Phase::Restored
                ) {
                    return Err("interrupted database Trash entry must be recovered first".into());
                }
                entry.repair_audit(&root)?;
                Some(OperationKey::database(&entry.database).as_str().to_owned())
            } else {
                let entry: crate::trash::Entry =
                    serde_json::from_reader(std::fs::File::open(journal)?)?;
                if !matches!(
                    entry.phase,
                    crate::trash::Phase::Completed | crate::trash::Phase::Restored
                ) {
                    return Err("interrupted Trash entry must be recovered first".into());
                }
                entry.repair_audit(&root)?;
                Some(
                    entry
                        .workspace
                        .map(|ws| ws.id)
                        .unwrap_or_else(|| crate::cleanup::folder_id(&entry.original_dir)),
                )
            }
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && ((!id.starts_with("workspace-") && !id.starts_with("database-"))
                    || crate::trash::legacy_folder(parent, id)?) =>
        {
            None
        }
        Err(e) => return Err(e.into()),
    };
    fn walk(
        path: &Path,
        rows: &mut Vec<serde_json::Value>,
        shared: &mut std::collections::BTreeSet<(u64, u64)>,
        discover: bool,
    ) -> Result<(), BoxError> {
        let m = std::fs::symlink_metadata(path)?;
        let identity = (m.dev(), m.ino());
        if discover && m.is_file() && m.nlink() > 1 {
            shared.insert(identity);
        }
        let content = if m.is_file() && shared.contains(&identity) {
            use sha2::{Digest, Sha256};
            use std::os::unix::fs::OpenOptionsExt;
            let mut hash = Sha256::new();
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            let opened = file.metadata()?;
            if (opened.dev(), opened.ino()) != identity {
                return Err("Trash file changed during observation".into());
            }
            std::io::copy(&mut file, &mut hash)?;
            let after = file.metadata()?;
            if (opened.ctime(), opened.ctime_nsec(), opened.len())
                != (after.ctime(), after.ctime_nsec(), after.len())
            {
                return Err("Trash file changed during observation".into());
            }
            Some(format!("{:x}", hash.finalize()))
        } else {
            None
        };
        rows.push(serde_json::json!([
            path,
            m.dev(),
            m.ino(),
            m.mode(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            if content.is_some() { 0 } else { m.ctime() },
            if content.is_some() { 0 } else { m.ctime_nsec() }
        ]));
        if let Some(content) = content {
            rows.push(serde_json::json!([content, m.uid(), m.gid()]));
        }
        if m.is_dir() {
            let mut children = std::fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
            children.sort_by_key(|child| child.file_name());
            for child in children {
                walk(&child.path(), rows, shared, discover)?;
            }
        }
        Ok(())
    }
    let mut rows = Vec::new();
    let mut shared_files = frozen_shared_files.cloned().unwrap_or_default();
    walk(
        &root,
        &mut rows,
        &mut shared_files,
        frozen_shared_files.is_none(),
    )?;
    Ok(EmptyMember {
        id: id.into(),
        bytes: crate::cleanup::allocated_bytes(&root)?,
        fingerprint: lucidos_gateway_base::auth::digest(&serde_json::to_string(&rows)?),
        workspace,
        shared_files,
    })
}

const BATCHES: &str = "cleanup-batches";

/// The saved Empty Trash batches that name this entry, with their folders.
/// Only a finished entry enters a batch. An unreadable batch proves nothing.
fn batches_naming(app_data: &Path, id: &str) -> Vec<(PathBuf, EmptyBatch)> {
    let Ok(batches) = std::fs::read_dir(app_data.join(BATCHES)) else {
        return Vec::new();
    };
    batches
        .flatten()
        .filter(|batch| {
            batch
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("empty-"))
        })
        .filter_map(|batch| {
            let file = std::fs::File::open(batch.path().join("empty.json")).ok()?;
            let saved: EmptyBatch = serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
            saved
                .members
                .iter()
                .any(|member| member.id == id)
                .then(|| (batch.path(), saved))
        })
        .collect()
}

pub(crate) fn named_by_a_batch(app_data: &Path, id: &str) -> bool {
    !batches_naming(app_data, id).is_empty()
}

/// Whether a folder in this finished entry changed after an Empty Trash batch
/// named it. Older versions deleted in place, which leaves that trace. It
/// proves a change, not who made it, so it may only warn.
pub(crate) fn changed_since_a_batch(root: &Path) -> bool {
    let (Some(app_data), Some(id)) = (
        root.parent().and_then(Path::parent),
        root.file_name().and_then(|name| name.to_str()),
    ) else {
        return false;
    };
    let starts: Vec<_> = batches_naming(app_data, id)
        .into_iter()
        .filter(|(_, batch)| {
            !batch
                .results
                .iter()
                .any(|result| result.id == id && result.status == "purged")
        })
        .filter_map(|(folder, _)| {
            Some(BatchStart {
                created: std::fs::metadata(&folder).ok()?.created().ok(),
                saved: modified(&folder.join("empty.json"))?,
            })
        })
        .collect();
    changed_since(root, &starts)
}

struct BatchStart {
    /// Not every file system reports it.
    created: Option<SystemTime>,
    /// Rewritten after each result, so it can be later than a deletion.
    saved: SystemTime,
}

fn changed_since(root: &Path, starts: &[BatchStart]) -> bool {
    if starts.is_empty() {
        return false;
    }
    let created: Option<Vec<_>> = starts
        .iter()
        .map(|start| Some(start.created?.min(start.saved)))
        .collect();
    let (since, own_folder_counts) = match created {
        Some(times) => (times.into_iter().min(), true),
        None => (modified(&root.join("entry.json")), false),
    };
    since.is_some_and(|since| {
        // A refused restore takes engine locks there, which changes its time.
        let engine_locks = root.join("workspace/.lucidos");
        (own_folder_counts && modified(root).is_some_and(|time| time > since))
            || subfolder_changed(root, since, &engine_locks)
    })
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(path).ok()?.modified().ok()
}

/// A folder that cannot be read is no evidence.
fn subfolder_changed(folder: &Path, since: SystemTime, except: &Path) -> bool {
    let Ok(items) = std::fs::read_dir(folder) else {
        return false;
    };
    items
        .flatten()
        .filter(|item| item.file_type().is_ok_and(|kind| kind.is_dir()))
        .any(|item| {
            let path = item.path();
            (path != except && modified(&path).is_some_and(|time| time > since))
                || subfolder_changed(&path, since, except)
        })
}

fn batch_root(app_data: &Path, id: &str) -> Result<PathBuf, BoxError> {
    if !id.starts_with("empty-") || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("invalid Empty Trash batch".into());
    }
    Ok(app_data.join(BATCHES).join(id))
}

pub fn save(batch: &EmptyBatch, root: &Path) -> Result<(), BoxError> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(file.as_file_mut(), batch)?;
    file.as_file().sync_all()?;
    file.persist(root.join("empty.json"))?;
    std::fs::File::open(root)?.sync_all()?;
    Ok(())
}

/// Freezes every completed Trash entry into a new Empty Trash batch.
pub fn freeze(app_data: &Path) -> Result<EmptyBatch, BoxError> {
    let mut members = Vec::new();
    for row in crate::trash::list(app_data)? {
        if let Ok(member) = observe(app_data, &row.id) {
            members.push(member);
        }
    }
    if members.is_empty() {
        return Err("no completed Trash entries are available to empty".into());
    }
    let paths = members
        .iter()
        .map(|member| entry_path(app_data, &member.id))
        .collect::<Result<Vec<_>, _>>()?;
    let bytes = crate::cleanup::allocated_bytes_many(paths.iter().map(PathBuf::as_path))?;
    let parent = app_data.join(BATCHES);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)?;
    let root = tempfile::Builder::new()
        .prefix("empty-")
        .tempdir_in(&parent)?
        .keep();
    let batch = EmptyBatch {
        id: root
            .file_name()
            .ok_or("batch name missing")?
            .to_string_lossy()
            .into(),
        phrase: format!(
            "Permanently delete {} Trash entries ({bytes} bytes)",
            members.len()
        ),
        members,
        results: vec![],
    };
    save(&batch, &root)?;
    std::fs::File::open(parent)?.sync_all()?;
    Ok(batch)
}

pub enum LoadError {
    /// The id or phrase does not match the frozen batch.
    Mismatch,
    Failed(BoxError),
}

/// Loads a frozen batch for confirmation, with its directory.
pub fn load_confirmed(
    app_data: &Path,
    id: &str,
    phrase: &str,
) -> Result<(EmptyBatch, PathBuf), LoadError> {
    let root = batch_root(app_data, id).map_err(LoadError::Failed)?;
    let batch: EmptyBatch = (|| -> Result<_, BoxError> {
        Ok(serde_json::from_reader(std::fs::File::open(
            root.join("empty.json"),
        )?)?)
    })()
    .map_err(LoadError::Failed)?;
    if batch.id != id || batch.phrase != phrase {
        return Err(LoadError::Mismatch);
    }
    Ok((batch, root))
}

/// Purges one frozen member if it is unchanged. `trash` must hold the
/// global Empty Trash key. `resource` must hold the member's resource key
/// when it has one, and must be absent when it has none.
pub fn purge(
    app_data: &Path,
    member: &EmptyMember,
    trash: &OperationGuard,
    resource: Option<&OperationGuard>,
) -> Result<(), BoxError> {
    trash.require(&OperationKey::empty_trash())?;
    match (&member.workspace, resource) {
        (Some(key), Some(guard)) => guard.require(&OperationKey::resource(key))?,
        (None, None) => {}
        (Some(key), None) => return Err(format!("Trash entry needs the lock for {key}").into()),
        (None, Some(guard)) => {
            return Err(format!(
                "a Trash entry with no resource key cannot take the lock for {}",
                guard.key().as_str()
            )
            .into())
        }
    }
    let path = entry_path(app_data, &member.id)?;
    let purging = purging_path(&path)?;
    if !exists(&path)? && exists(&purging)? {
        return Err("Emptying this entry stopped partway. Empty Trash again to remove it.".into());
    }
    begin_purge(app_data, member, &path, &purging)?;
    remove_tree(&purging)?;
    std::fs::File::open(path.parent().ok_or("missing Trash parent")?)?.sync_all()?;
    Ok(())
}

/// Where an entry lives while it is deleted, so that a stop never leaves a
/// half-emptied entry under its restorable name.
fn purging_path(path: &Path) -> Result<PathBuf, BoxError> {
    use crate::trash::PURGING_PREFIX;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid Trash identity")?;
    if name.starts_with(PURGING_PREFIX) {
        return Ok(path.to_owned());
    }
    Ok(path.with_file_name(format!("{PURGING_PREFIX}{name}")))
}

fn begin_purge(
    app_data: &Path,
    member: &EmptyMember,
    path: &Path,
    purging: &Path,
) -> Result<(), BoxError> {
    if observe_with_shared_files(app_data, &member.id, Some(&member.shared_files))?.fingerprint
        != member.fingerprint
    {
        return Err("Trash entry changed; skipped".into());
    }
    crate::trash::require_single_mount(path)?;
    if path != purging {
        std::fs::rename(path, purging)?;
        std::fs::File::open(path.parent().ok_or("missing Trash parent")?)?.sync_all()?;
    }
    Ok(())
}

pub(crate) fn remove_tree(root: &Path) -> Result<(), BoxError> {
    match std::fs::remove_dir_all(root) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            make_directories_writable(root)?;
            Ok(std::fs::remove_dir_all(root)?)
        }
        other => Ok(other?),
    }
}

fn make_directories_writable(directory: &Path) -> Result<(), BoxError> {
    make_directory_writable(directory)?;
    for item in std::fs::read_dir(directory)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            make_directories_writable(&item.path())?;
        }
    }
    Ok(())
}

pub(crate) fn make_directory_writable(directory: &Path) -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::symlink_metadata(directory)?.permissions();
    if permissions.mode() & 0o700 != 0o700 {
        permissions.set_mode(permissions.mode() | 0o700);
        std::fs::set_permissions(directory, permissions)?;
    }
    Ok(())
}

/// Records one member's purge result in the batch journal.
pub fn record(
    batch: &mut EmptyBatch,
    root: &Path,
    member: &str,
    result: Result<(), BoxError>,
) -> Result<(), BoxError> {
    batch.results.push(cleanup_actions::MemberResult {
        id: member.to_owned(),
        status: if result.is_ok() { "purged" } else { "skipped" }.into(),
        detail: result.err().map(|e| e.to_string()),
    });
    save(batch, root)
}

impl EmptyBatch {
    /// Members with no recorded result yet, in batch order.
    pub fn pending(&self) -> Vec<EmptyMember> {
        self.members
            .iter()
            .filter(|member| !self.results.iter().any(|r| r.id == member.id))
            .cloned()
            .collect()
    }
}

impl EmptyMember {
    /// The member's resource key, when its purge needs that lock.
    pub fn resource_key(&self) -> Option<OperationKey> {
        self.workspace.as_deref().map(OperationKey::resource)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_gateway_base::operation_lock::OperationLocks;
    use lucidos_gateway_base::registry::Workspace;

    /// Confirms a batch the way the binary flow does: one member at a time,
    /// each under its own resource lock.
    async fn confirm(app_data: &Path, id: &str, phrase: &str) -> Result<EmptyBatch, BoxError> {
        let locks = OperationLocks::default();
        let trash = locks.lock(OperationKey::empty_trash()).await;
        let (mut batch, root) = match load_confirmed(app_data, id, phrase) {
            Ok(loaded) => loaded,
            Err(LoadError::Mismatch) => return Err("confirmation does not match".into()),
            Err(LoadError::Failed(error)) => return Err(error),
        };
        for member in batch.pending() {
            let resource = match member.resource_key() {
                Some(key) => Some(locks.lock(key).await),
                None => None,
            };
            let result = purge(app_data, &member, &trash, resource.as_ref());
            record(&mut batch, &root, &member.id, result)?;
        }
        Ok(batch)
    }

    #[test]
    fn legacy_prefixed_trash_is_available_for_explicit_emptying() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["database-20250101-120000", "workspace-2-20250101-120000"] {
            std::fs::create_dir_all(temp.path().join("deleted").join(name)).unwrap();
            assert!(observe(temp.path(), name).is_ok());
        }
        assert!(crate::trash::list(temp.path())
            .unwrap()
            .iter()
            .all(|row| row.status == "legacy"));
        std::fs::create_dir(temp.path().join("deleted/database-abcdef")).unwrap();
        assert!(observe(temp.path(), "database-abcdef").is_err());
    }

    #[test]
    fn folder_trash_uses_the_restore_operation_key() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("folder");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) =
            crate::trash::Entry::prepare_folder(&temp.path().join("deleted"), source.clone())
                .unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = crate::trash::Phase::Completed;
        entry.save(&root).unwrap();
        let member = observe(temp.path(), root.file_name().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(member.workspace, Some(crate::cleanup::folder_id(&source)));
    }

    #[tokio::test]
    async fn empty_trash_repairs_completion_and_refuses_conflicting_audit() {
        for corrupt in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let source = home.join("audit-folder");
            std::fs::create_dir_all(&source).unwrap();
            let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
                home,
                "audit-folder",
                lucidos_gateway_base::cleanup_audit::Actor::Device {
                    device_id: "test-device".into(),
                },
            )
            .unwrap();
            let (mut entry, root) =
                crate::trash::Entry::prepare_folder(&home.join("deleted"), source).unwrap();
            entry.audit = Some(audit);
            entry.save(&root).unwrap();
            entry.move_folder(&root).unwrap();
            entry.phase = crate::trash::Phase::Completed;
            entry.save(&root).unwrap();
            let completion = std::fs::read_dir(home.join("cleanup-events"))
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| {
                    p.file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .ends_with("-WorkspaceDeleted.json")
                })
                .unwrap();
            let expected = std::fs::read(&completion).unwrap();
            std::fs::remove_file(&completion).unwrap();
            let id = root.file_name().unwrap().to_str().unwrap();
            observe(home, id).unwrap();
            let repaired: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&completion).unwrap()).unwrap();
            let expected: serde_json::Value = serde_json::from_slice(&expected).unwrap();
            assert_eq!(repaired["operation"], expected["operation"]);
            assert_eq!(repaired["actor"], expected["actor"]);
            let batch = freeze(home).unwrap();
            assert_eq!(batch.members.len(), 1);
            if corrupt {
                std::fs::write(&completion, b"{}").unwrap();
            } else {
                std::fs::remove_file(&completion).unwrap();
            }
            let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
            assert_eq!(
                result.results[0].status,
                if corrupt { "skipped" } else { "purged" }
            );
            assert_eq!(root.exists(), corrupt);
            if !corrupt {
                assert!(completion.exists());
            }
        }
    }

    #[tokio::test]
    async fn empty_confirmation_deduplicates_shared_files_across_entries() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let first = home.join("deleted/legacy-first");
        let second = home.join("deleted/legacy-second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("payload"), vec![42; 65536]).unwrap();
        std::fs::hard_link(first.join("payload"), second.join("linked")).unwrap();
        let bytes =
            crate::cleanup::allocated_bytes_many([first.as_path(), second.as_path()]).unwrap();
        let batch = freeze(home).unwrap();
        assert_eq!(batch.members.len(), 2);
        assert_eq!(
            batch.phrase,
            format!("Permanently delete 2 Trash entries ({bytes} bytes)")
        );
        let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert!(result
            .results
            .iter()
            .all(|member| member.status == "purged"));
        assert!(!first.exists());
        assert!(!second.exists());
    }

    #[tokio::test]
    async fn shared_file_content_change_invalidates_empty_confirmation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let first = home.join("deleted/legacy-first");
        let second = home.join("deleted/legacy-second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let payload = first.join("payload");
        std::fs::write(&payload, b"original").unwrap();
        std::fs::hard_link(&payload, second.join("linked")).unwrap();
        let modified = std::fs::metadata(&payload).unwrap().modified().unwrap();
        let batch = freeze(home).unwrap();
        std::fs::write(&payload, b"modified").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&payload)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert!(result
            .results
            .iter()
            .all(|member| member.status == "skipped"));
        assert!(first.exists());
        assert!(second.exists());
    }

    #[tokio::test]
    async fn database_trash_empty_preserves_interrupted_entries() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let parent = home.join("deleted");
        let (_, interrupted) =
            crate::trash::DatabaseEntry::prepare(&parent, "lucidos_interrupted").unwrap();
        let (mut entry, finished) =
            crate::trash::DatabaseEntry::prepare(&parent, "lucidos_finished").unwrap();
        std::fs::write(finished.join("database.dump"), b"recovery").unwrap();
        entry.commit_dump(&finished).unwrap();
        entry.phase = crate::trash::Phase::Completed;
        entry.save(&finished).unwrap();
        let batch = freeze(home).unwrap();
        assert_eq!(batch.members.len(), 1);
        assert_eq!(
            batch.members[0].resource_key(),
            Some(OperationKey::database("lucidos_finished")),
            "purge contends with database restore on one key"
        );
        let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert_eq!(result.results[0].status, "purged");
        assert!(!finished.exists());
        assert!(interrupted.join("entry.json").exists());
    }

    #[test]
    fn only_finished_journals_are_eligible_and_paths_are_server_owned() {
        let temp = tempfile::tempdir().unwrap();
        let ws = Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) =
            crate::trash::Entry::prepare(&temp.path().join("deleted"), &ws, source, |_| Ok(()))
                .unwrap();
        let id = root.file_name().unwrap().to_str().unwrap();
        for phase in [
            crate::trash::Phase::Prepared,
            crate::trash::Phase::Moved,
            crate::trash::Phase::DatabaseDropped,
            crate::trash::Phase::Restoring,
        ] {
            entry.phase = phase;
            entry.save(&root).unwrap();
            assert!(observe(temp.path(), id).is_err());
        }
        for phase in [
            crate::trash::Phase::Completed,
            crate::trash::Phase::Restored,
        ] {
            entry.phase = phase;
            entry.save(&root).unwrap();
            assert_eq!(
                observe(temp.path(), id).unwrap().workspace.as_deref(),
                Some("scratch")
            );
        }
        for id in ["..", ".", "snapshots:../outside", "/outside", "snapshots:"] {
            assert!(entry_path(temp.path(), id).is_err());
        }
        for id in ["../empty-x", "empty-../outside", "empty-x.json"] {
            assert!(batch_root(temp.path(), id).is_err());
        }
    }

    #[tokio::test]
    async fn empty_trash_requires_exact_phrase_and_skips_changed_entries() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let legacy = home.join("deleted/legacy-folder");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("data"), "keep").unwrap();
        let batch = freeze(home).unwrap();
        assert_eq!(batch.members.len(), 1);
        assert!(batch.phrase.contains("bytes"));
        assert!(confirm(home, &batch.id, "wrong").await.is_err());
        std::fs::write(legacy.join("new"), "changed").unwrap();
        let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert_eq!(result.results[0].status, "skipped");
        assert!(legacy.join("data").exists());
    }

    #[tokio::test]
    async fn empty_trash_removes_legacy_snapshots_but_preserves_corrupt_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let snapshots = home.join("deleted-snapshots/old");
        std::fs::create_dir_all(&snapshots).unwrap();
        let corrupt = home.join("deleted/workspace-corrupt");
        std::fs::create_dir_all(&corrupt).unwrap();
        std::fs::write(corrupt.join("entry.json"), "broken").unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("deleted/link")).unwrap();
        let batch = freeze(home).unwrap();
        assert_eq!(batch.members.len(), 1);
        let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert_eq!(result.results[0].status, "purged");
        assert!(!snapshots.exists());
        assert!(corrupt.exists());
        assert!(outside.exists());
        let retry = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert_eq!(retry.results.len(), 1);
    }

    #[tokio::test]
    async fn purge_refuses_a_guard_for_another_resource() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let source = home.join("folder");
        std::fs::create_dir(&source).unwrap();
        let (mut entry, root) =
            crate::trash::Entry::prepare_folder(&home.join("deleted"), source).unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = crate::trash::Phase::Completed;
        entry.save(&root).unwrap();
        let member = freeze(home).unwrap().members.remove(0);
        let locks = OperationLocks::default();
        let trash = locks.lock(OperationKey::empty_trash()).await;
        let other = locks.lock(OperationKey::workspace("other")).await;
        assert!(purge(home, &member, &trash, None).is_err());
        assert!(purge(home, &member, &trash, Some(&other)).is_err());
        let own = locks.lock(member.resource_key().unwrap()).await;
        assert!(purge(home, &member, &other, Some(&own)).is_err());
        assert!(root.exists());
        purge(home, &member, &trash, Some(&own)).unwrap();
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn purge_refuses_a_guard_for_a_keyless_entry() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let legacy = home.join("deleted/legacy-folder");
        std::fs::create_dir_all(&legacy).unwrap();
        let member = freeze(home).unwrap().members.remove(0);
        assert_eq!(member.resource_key(), None);
        let locks = OperationLocks::default();
        let trash = locks.lock(OperationKey::empty_trash()).await;
        let stray = locks.lock(OperationKey::workspace("stray")).await;
        assert!(purge(home, &member, &trash, Some(&stray)).is_err());
        assert!(legacy.exists());
        purge(home, &member, &trash, None).unwrap();
        assert!(!legacy.exists());
    }

    fn completed_workspace(home: &Path, id: &str) -> PathBuf {
        let source = home.join(id);
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("data"), "keep").unwrap();
        std::fs::create_dir_all(source.join(".lucidos")).unwrap();
        std::fs::create_dir_all(source.join("nested/deep")).unwrap();
        std::fs::write(source.join("nested/deep/file"), "keep").unwrap();
        let ws = Workspace::gateway_provisioned(id.into(), id.into(), 9100);
        let (mut entry, root) =
            crate::trash::Entry::prepare(&home.join("deleted"), &ws, source, |dump| {
                Ok(std::fs::write(dump, "dump")?)
            })
            .unwrap();
        entry.move_folder(&root).unwrap();
        std::fs::create_dir(root.join("snapshots")).unwrap();
        entry.phase = crate::trash::Phase::Completed;
        entry.save(&root).unwrap();
        root
    }

    fn completed_database(home: &Path) -> PathBuf {
        let (mut entry, root) =
            crate::trash::DatabaseEntry::prepare(&home.join("deleted"), "lucidos_finished")
                .unwrap();
        std::fs::write(root.join("database.dump"), b"recovery").unwrap();
        entry.commit_dump(&root).unwrap();
        entry.phase = crate::trash::Phase::Completed;
        entry.save(&root).unwrap();
        root
    }

    #[tokio::test]
    async fn an_entry_half_emptied_by_an_older_version_blocks_nothing_and_empties_again() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let deleted = home.join("deleted");
        let roots = [
            completed_workspace(home, "scratch"),
            completed_database(home),
        ];
        let first = freeze(home).unwrap();
        for root in &roots {
            std::fs::remove_file(root.join("entry.json")).unwrap();
        }
        assert!(!crate::trash::blocks(&deleted, "scratch").unwrap());
        let ws = Workspace::gateway_provisioned("scratch".into(), "scratch".into(), 9100);
        assert!(crate::trash::Entry::find_workspace(&deleted, &ws)
            .unwrap()
            .is_none());
        crate::trash::require_no_unfinished_workspace_restore(home).unwrap();
        for row in crate::trash::list(home).unwrap() {
            assert_eq!(row.status, "needs-attention");
            assert!(!row.restore_available && !row.finish_available);
            assert!(row.warning.unwrap().contains("Empty Trash again"));
        }
        let stale = confirm(home, &first.id, &first.phrase).await.unwrap();
        assert!(stale.results.iter().all(|r| r.status == "skipped"));
        let batch = freeze(home).unwrap();
        assert_eq!(batch.members.len(), 2);
        let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert!(result.results.iter().all(|r| r.status == "purged"));
        assert!(crate::trash::list(home).unwrap().is_empty());
    }

    #[test]
    fn an_unreadable_batch_is_no_proof_of_an_interrupted_purge() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let root = completed_workspace(home, "scratch");
        let batch = freeze(home).unwrap();
        std::fs::remove_file(root.join("entry.json")).unwrap();
        let saved = home
            .join("cleanup-batches")
            .join(&batch.id)
            .join("empty.json");
        std::fs::write(saved, "broken").unwrap();
        assert!(crate::trash::blocks(&home.join("deleted"), "scratch").is_err());
        assert!(freeze(home).is_err());
    }

    #[tokio::test]
    async fn a_purge_stopped_after_its_rename_blocks_nothing_and_needs_a_new_confirmation() {
        for journal_gone in [false, true] {
            for retry_same_batch in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let home = temp.path();
                let roots = [
                    completed_workspace(home, "scratch"),
                    completed_database(home),
                ];
                let mut batch = freeze(home).unwrap();
                for member in &batch.members {
                    let path = entry_path(home, &member.id).unwrap();
                    let purging = purging_path(&path).unwrap();
                    begin_purge(home, member, &path, &purging).unwrap();
                    if journal_gone {
                        std::fs::remove_file(purging.join("entry.json")).unwrap();
                    }
                }
                assert!(roots.iter().all(|root| !root.exists()));
                assert!(!crate::trash::blocks(&home.join("deleted"), "scratch").unwrap());
                let rows = crate::trash::list(home).unwrap();
                assert_eq!(rows.len(), 2);
                for row in rows {
                    assert_eq!(row.status, "needs-attention");
                    assert!(!row.restore_available && !row.finish_available);
                    assert!(!row.name.starts_with('.'));
                }
                if retry_same_batch {
                    let stale = confirm(home, &batch.id, &batch.phrase).await.unwrap();
                    assert!(stale.results.iter().all(|r| r.status == "skipped"));
                    assert_eq!(crate::trash::list(home).unwrap().len(), 2);
                }
                batch = freeze(home).unwrap();
                let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
                assert!(result.results.iter().all(|r| r.status == "purged"));
                assert!(crate::trash::list(home).unwrap().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn read_only_folders_are_emptied_without_touching_linked_folders() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let outside = home.join("outside");
        std::fs::create_dir(&outside).unwrap();
        let read_only = std::fs::Permissions::from_mode(0o500);
        std::fs::set_permissions(&outside, read_only.clone()).unwrap();
        let locked = home.join("deleted/legacy-folder/locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("file"), "data").unwrap();
        std::os::unix::fs::symlink(&outside, locked.join("link")).unwrap();
        std::fs::set_permissions(&locked, read_only).unwrap();
        let batch = freeze(home).unwrap();
        let result = confirm(home, &batch.id, &batch.phrase).await.unwrap();
        assert_eq!(result.results[0].status, "purged");
        assert!(!home.join("deleted/legacy-folder").exists());
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o500);
    }

    /// Later than the coarse clock that stamps files.
    fn pass_time() {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    fn row(home: &Path, root: &Path) -> crate::trash::Listing {
        let id = root.file_name().unwrap().to_str().unwrap();
        let mut rows = crate::trash::list(home).unwrap();
        rows.retain(|row| row.id == id);
        rows.remove(0)
    }

    fn assert_suspected(home: &Path, root: &Path, expected: bool) {
        let row = row(home, root);
        assert_eq!(row.possibly_incomplete, expected);
        let warned = row
            .warning
            .is_some_and(|warning| warning.contains("Some files may be missing"));
        assert_eq!(warned, expected);
    }

    fn load(home: &Path, root: &Path) -> crate::trash::Entry {
        let id = root.file_name().unwrap().to_str().unwrap();
        crate::trash::Entry::load(&home.join("deleted"), id)
            .unwrap()
            .0
    }

    fn finish_restore(entry: &mut crate::trash::Entry, root: &Path) {
        entry.recover_folder(root).unwrap();
        entry.phase = crate::trash::Phase::Restored;
        entry.save(root).unwrap();
    }

    #[test]
    fn a_half_emptied_entry_warns_before_during_and_after_its_restore() {
        for (lost, result) in [
            ("workspace/nested/deep/file", None),
            ("workspace/data", Some("skipped")),
            ("snapshots", None),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let root = completed_workspace(home, "scratch");
            let mut batch = freeze(home).unwrap();
            assert_suspected(home, &root, false);
            pass_time();
            if let Some(status) = result {
                batch.results.push(cleanup_actions::MemberResult {
                    id: batch.members[0].id.clone(),
                    status: status.into(),
                    detail: None,
                });
                save(&batch, &home.join(BATCHES).join(&batch.id)).unwrap();
            }
            let lost = root.join(lost);
            if lost.is_dir() {
                std::fs::remove_dir_all(lost).unwrap();
            } else {
                std::fs::remove_file(lost).unwrap();
            }
            assert_suspected(home, &root, true);
            assert!(row(home, &root).restore_available);
            assert!(!crate::trash::blocks(&home.join("deleted"), "scratch").unwrap());
            let mut entry = load(home, &root);
            entry.begin_recovery(&root).unwrap();
            assert!(load(home, &root).possibly_incomplete);
            assert_suspected(home, &root, true);
            finish_restore(&mut entry, &root);
            assert_suspected(home, &root, true);
        }
    }

    #[tokio::test]
    async fn a_half_emptied_entry_is_emptied_only_after_a_new_confirmation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let root = completed_workspace(home, "scratch");
        let old = freeze(home).unwrap();
        pass_time();
        std::fs::remove_file(root.join("workspace/nested/deep/file")).unwrap();
        let stale = confirm(home, &old.id, &old.phrase).await.unwrap();
        assert_eq!(stale.results[0].status, "skipped");
        assert_suspected(home, &root, true);
        let new = freeze(home).unwrap();
        let result = confirm(home, &new.id, &new.phrase).await.unwrap();
        assert_eq!(result.results[0].status, "purged");
        assert!(!root.exists());
    }

    #[test]
    fn an_unconfirmed_batch_alone_never_warns() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let root = completed_workspace(home, "scratch");
        let database = completed_database(home);
        freeze(home).unwrap();
        pass_time();
        std::fs::write(root.join("workspace/.lucidos/engine.lock"), "").unwrap();
        freeze(home).unwrap();
        pass_time();
        assert_suspected(home, &root, false);
        assert_suspected(home, &database, false);

        let id = database.file_name().unwrap().to_str().unwrap();
        let (mut entry, _) = crate::trash::DatabaseEntry::load(&home.join("deleted"), id).unwrap();
        entry.begin_restore(&database).unwrap();
        assert_suspected(home, &database, false);
        entry.phase = crate::trash::Phase::Restored;
        entry.save(&database).unwrap();
        assert_suspected(home, &database, false);

        let mut entry = load(home, &root);
        entry.begin_recovery(&root).unwrap();
        assert_suspected(home, &root, false);
        std::fs::rename(root.join("workspace"), home.join("scratch")).unwrap();
        assert_suspected(home, &root, false);
        finish_restore(&mut entry, &root);
        assert_suspected(home, &root, false);
    }

    #[test]
    fn without_creation_times_only_nested_changes_are_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let root = completed_workspace(temp.path(), "scratch");
        pass_time();
        let starts = [BatchStart {
            created: None,
            saved: SystemTime::now(),
        }];
        assert!(!changed_since(&root, &starts));
        std::fs::remove_dir(root.join("snapshots")).unwrap();
        assert!(!changed_since(&root, &starts));
        std::fs::remove_file(root.join("workspace/nested/deep/file")).unwrap();
        assert!(changed_since(&root, &starts));
    }

    #[test]
    fn a_folder_changed_without_an_emptied_batch_never_warns() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let root = completed_workspace(home, "scratch");
        pass_time();
        std::fs::remove_file(root.join("workspace/data")).unwrap();
        assert_suspected(home, &root, false);
        freeze(home).unwrap();
        assert_suspected(home, &root, false);
    }
}
