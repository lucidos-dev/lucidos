use crate::cleanup_actions;
use lucidos_gateway_base::operation_lock::{OperationGuard, OperationKey};
use lucidos_gateway_base::BoxError;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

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
    let workspace = match std::fs::symlink_metadata(&journal) {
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
                    || crate::trash::legacy_folder(
                        root.parent().ok_or("missing Trash parent")?,
                        id,
                    )?) =>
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

fn batch_root(app_data: &Path, id: &str) -> Result<PathBuf, BoxError> {
    if !id.starts_with("empty-") || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("invalid Empty Trash batch".into());
    }
    Ok(app_data.join("cleanup-batches").join(id))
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
    let parent = app_data.join("cleanup-batches");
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
    if observe_with_shared_files(app_data, &member.id, Some(&member.shared_files))?.fingerprint
        != member.fingerprint
    {
        return Err("Trash entry changed; skipped".into());
    }
    let path = entry_path(app_data, &member.id)?;
    std::fs::remove_dir_all(&path)?;
    std::fs::File::open(path.parent().ok_or("missing Trash parent")?)?.sync_all()?;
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
}
