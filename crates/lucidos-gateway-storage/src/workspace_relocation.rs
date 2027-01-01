use crate::cleanup::RegisteredResources;
use crate::engine_control::EngineControl;
use crate::postgres::{self, PgBackend};
use crate::storage_state::{StorageContext, StorageState};
use crate::trash::{folder_identity, rename_exclusive, require_same_mount, same_folder_identity};
use crate::workspace_native_resume;
use crate::workspace_storage as storage;
use lucidos_gateway_base::operation_lock::{OperationGuard, OperationKey};
use lucidos_gateway_base::registry::{self, Provisioning, Registry, Workspace};
use lucidos_gateway_base::BoxError;
use lucidos_home::workspace_relocation::{WorkspaceRelocation, RECORD_LIMIT};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};

const JOURNAL_DIR: &str = "workspace-relocations";
// JSON adds punctuation and escaping to the compact workspace record.
const JOURNAL_LIMIT: u64 = 2 * RECORD_LIMIT;
const BLOCKED: &str =
    "Workspace relocation needs attention. See the gateway log before opening this workspace.";

#[derive(Deserialize, Serialize)]
pub struct MoveIntent {
    pub source: PathBuf,
    pub recorded_source: PathBuf,
    pub target: PathBuf,
    pub identity: (u64, u64),
    pub provisioning: Provisioning,
    // None is an older journal with no saved decision. Some can be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_reset: Option<NativeReset>,
}

/// The Claude Code sessions that start fresh after the move, as
/// `(thread_id, session_id)` pairs.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub struct NativeReset {
    pub sessions: Vec<(String, String)>,
}

fn native_reset(
    paths: &workspace_native_resume::MovePaths<'_>,
    affected: &[workspace_native_resume::Unverified<'_>],
) -> Result<NativeReset, BoxError> {
    let mut sessions: Vec<_> = affected
        .iter()
        .map(|item| {
            (
                item.binding.thread_id.clone(),
                item.binding.session_id.clone(),
            )
        })
        .collect();
    sessions.sort();
    sessions.dedup();
    WorkspaceRelocation::check_fresh_sessions(
        paths.target,
        paths.recorded_source,
        paths.source,
        &sessions,
    )?;
    if !sessions.is_empty() {
        let mut reasons: Vec<_> = affected.iter().map(|item| item.reason()).collect();
        reasons.sort_unstable();
        reasons.dedup();
        lucidos_gateway_base::log_legacy!(
            "[Gateway] {} Claude Code session(s) start fresh once the workspace moves: {}",
            sessions.len(),
            reasons.join("; ")
        );
    }
    Ok(NativeReset { sessions })
}

fn journal_path(app_data: &Path, id: &str) -> Result<PathBuf, BoxError> {
    if !registry::is_valid_id(id) {
        return Err("invalid workspace address".into());
    }
    Ok(app_data.join(JOURNAL_DIR).join(format!("{id}.json")))
}

pub fn blocked(app_data: &Path, id: &str) -> Option<&'static str> {
    if !registry::is_valid_id(id) {
        return None;
    }
    match journal_status(app_data, id) {
        Ok(None) => None,
        _ => Some(BLOCKED),
    }
}

pub fn require_no_pending_moves(app_data: &Path) -> Result<(), BoxError> {
    if let Some(root) = storage::physical_directory(&app_data.join(JOURNAL_DIR))? {
        for entry in fs::read_dir(root)? {
            if entry?.path().extension().is_some_and(|ext| ext == "json") {
                return Err("Workspace relocation is unfinished. Start the gateway to recover it before purging this install.".into());
            }
        }
    }
    crate::trash::require_no_unfinished_workspace_restore(app_data)
}

fn journal_status(app_data: &Path, id: &str) -> Result<Option<PathBuf>, BoxError> {
    if storage::physical_directory(&app_data.join(JOURNAL_DIR))?.is_none() {
        return Ok(None);
    }
    let path = journal_path(app_data, id)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= JOURNAL_LIMIT => Ok(Some(path)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        _ => Err("invalid workspace relocation journal".into()),
    }
}

fn load_intent(app_data: &Path, id: &str) -> Result<Option<MoveIntent>, BoxError> {
    journal_status(app_data, id)?
        .map(|path| {
            let mut reader = BufReader::new(File::open(path)?).take(JOURNAL_LIMIT + 1);
            let intent = serde_json::from_reader(&mut reader)?;
            if reader.limit() == 0 {
                return Err("workspace relocation journal is too large".into());
            }
            Ok(intent)
        })
        .transpose()
}

pub fn save_intent(app_data: &Path, id: &str, intent: &MoveIntent) -> Result<(), BoxError> {
    let path = journal_path(app_data, id)?;
    let root = path
        .parent()
        .ok_or("missing relocation journal directory")?;
    if storage::physical_directory(root)?.is_none() {
        lucidos_home::create_new_storage_root(root)?;
        File::open(app_data)?.sync_all()?;
    }
    let bytes = serde_json::to_vec(intent)?;
    if bytes.len() as u64 > JOURNAL_LIMIT {
        return Err("workspace relocation journal is too large".into());
    }
    lucidos_gateway_base::atomic_file::write_owner_only(&path, &bytes)?;
    File::open(root)?.sync_all()?;
    Ok(())
}

fn clear_intent(app_data: &Path, id: &str) -> Result<(), BoxError> {
    let path = journal_path(app_data, id)?;
    let root = File::open(
        path.parent()
            .ok_or("missing relocation journal directory")?,
    )?;
    fs::remove_file(path)?;
    root.sync_all()?;
    Ok(())
}

fn sync_parents(a: &Path, b: &Path) -> Result<(), BoxError> {
    for path in [a, b] {
        File::open(path.parent().ok_or("missing workspace parent")?)?.sync_all()?;
    }
    Ok(())
}

fn source_path(app_data: &Path, id: &str) -> Result<PathBuf, BoxError> {
    let root = storage::physical_directory(app_data)?
        .ok_or("legacy gateway directory is missing")?
        .join(lucidos_home::WORKSPACES_DIR_NAME);
    if storage::physical_directory(&root)?.as_ref() != Some(&root) {
        return Err("legacy workspace storage is not a physical directory".into());
    }
    Ok(root.join(id))
}

fn observed_identity(path: &Path) -> Result<Option<(u64, u64)>, BoxError> {
    if storage::physical_directory(path)?.is_none() {
        return Ok(None);
    }
    Ok(Some(folder_identity(path)?))
}

fn destination(
    root: &Path,
    id: &str,
    resources: &RegisteredResources,
) -> Result<PathBuf, BoxError> {
    let reserved = resources.reserved_children(root)?;
    for path in storage::candidate_paths(root, id, &reserved) {
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
    }
    unreachable!("directory suffixes are unbounded")
}

pub fn needs_relocation(app_data: &Path, ws: &Workspace) -> bool {
    blocked(app_data, &ws.id).is_some() || storage::legacy_relative_dir(ws).is_some()
}

/// What a relocation call did. A skipped move is its error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelocationOutcome {
    Finished,
    NotNeeded,
}

/// Workspaces whose last move is unfinished or that still sit at a legacy path.
pub fn candidates(registry: &Registry, app_data: &Path) -> Vec<Workspace> {
    let mut workspaces = registry.workspaces.clone();
    workspaces.retain(|ws| needs_relocation(app_data, ws));
    workspaces
}

impl StorageState {
    /// Start the managed cluster, so the move can read Claude Code bindings.
    /// A failure only logs: the move then records its own skip.
    pub async fn start_cluster_for_relocation(&self, app_data: &Path) {
        #[cfg(any(test, feature = "test-support"))]
        if self.relocation_query.lock().unwrap().is_some() {
            return;
        }
        let _guard = self.pg_lock.lock().await;
        if let Err(error) = postgres::ensure_cluster(&self.pg_backend, app_data).await {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] managed Postgres did not start for workspace relocation: {error}"
            );
        }
    }

    /// Records why `ws`'s move was skipped. The caller notifies the badge.
    pub fn record_relocation_skip(&self, app_data: &Path, ws: &Workspace, error: &BoxError) {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] workspace relocation skipped for '{}' ({}): {error}",
            ws.id,
            ws.resolve_dir(app_data).display()
        );
        self.relocation_skips
            .lock()
            .unwrap()
            .insert(ws.id.clone(), error.to_string());
    }

    /// Why `ws`'s last move attempt was skipped, while it still needs a move.
    /// A delete, restore or re-creation can leave a skip behind for an id.
    pub fn relocation_skip(&self, app_data: &Path, ws: &Workspace) -> Option<String> {
        let skip = self.relocation_skips.lock().unwrap().get(&ws.id).cloned()?;
        needs_relocation(app_data, ws).then_some(skip)
    }

    pub fn trash_relocation(
        &self,
        context: &StorageContext<'_>,
        ws: &Workspace,
        entry: &crate::trash::Entry,
        journal: &Path,
        resources: &RegisteredResources,
    ) -> Result<Option<crate::trash::RecoveryDestination>, BoxError> {
        let app_data = context.app_data;
        let pending = entry.recovery.as_ref().and_then(|r| r.destination.as_ref());
        if storage::legacy_relative_dir(ws).is_none()
            || (entry.phase == crate::trash::Phase::Restoring && pending.is_none())
        {
            return Ok(None);
        }
        let source = source_path(app_data, &ws.id)?;
        let root = storage::prepare_root(
            &self.workspaces_root,
            app_data,
            self.relocated_private.as_deref(),
        )?;
        if let Some(pending) = pending {
            if pending.source != source || pending.target.parent() != Some(root.as_path()) {
                return Err("Trash relocation paths changed".into());
            }
            resources.require_unowned_destination(&pending.target)?;
            return Ok(Some(pending.clone()));
        }
        let from = entry.recovery_location(journal)?;
        require_same_mount(&from, &root)?;
        storage::mark_install(app_data)?;
        Ok(Some(crate::trash::RecoveryDestination {
            source,
            target: destination(&root, &ws.id, resources)?,
            provisioning: Provisioning::new(context.gateway_id)?,
        }))
    }

    /// Moves `ws` out of its legacy path, or finishes its unfinished move.
    /// `operation` must hold `ws`'s lock. The caller holds the resource
    /// publication lock and has checked snapshot and Trash recovery.
    pub fn relocate(
        &self,
        context: &StorageContext<'_>,
        operation: &OperationGuard,
        ws: &Workspace,
        peers: &[PathBuf],
    ) -> Result<RelocationOutcome, BoxError> {
        operation.require(&OperationKey::workspace(&ws.id))?;
        let app_data = context.app_data;
        let source = source_path(app_data, &ws.id)?;
        let root = storage::prepare_root(
            &self.workspaces_root,
            app_data,
            self.relocated_private.as_deref(),
        )?;
        let mut others = context.registry.lock().unwrap().workspaces.clone();
        others.retain(|other| other.id != ws.id);
        let resources = crate::cleanup::registered_resources(&others, app_data, peers)?;
        resources.require_unowned_destination(&source)?;
        // Docker's managed cluster is shared across installs; the packaged
        // backend has a different socket and cluster per app data directory.
        if matches!(self.pg_backend, PgBackend::Docker { .. }) {
            resources.require_unowned_database(&postgres::database_name(&ws.id)?)?;
        }
        let pending = load_intent(app_data, &ws.id)?;
        let replay = pending.is_some();
        let mut intent = match pending {
            Some(intent) => intent,
            None => {
                if storage::legacy_relative_dir(ws).is_none() {
                    return Ok(RelocationOutcome::NotNeeded);
                }
                let identity =
                    observed_identity(&source)?.ok_or("legacy workspace directory is missing")?;
                require_same_mount(&source, &root)?;
                MoveIntent {
                    source: source.clone(),
                    recorded_source: ws.resolve_dir(app_data),
                    target: destination(&root, &ws.id, &resources)?,
                    identity,
                    provisioning: Provisioning::new(context.gateway_id)?,
                    native_reset: None,
                }
            }
        };
        if intent.source != source
            || intent.recorded_source.file_name() != source.file_name()
            || intent
                .recorded_source
                .parent()
                .ok_or("recorded source parent missing")?
                .canonicalize()?
                .as_path()
                != source.parent().ok_or("legacy workspace parent missing")?
            || intent.target.parent() != Some(root.as_path())
        {
            return Err("workspace relocation paths changed".into());
        }
        resources.require_unowned_destination(&intent.target)?;
        let present = intent.location()?;
        let _owners = lock_verified_workspace(present, context.engines)?;
        if present == intent.source {
            crate::workspace_git_links::inspect(&intent.recorded_source, present)?;
        }
        let paths = workspace_native_resume::MovePaths {
            recorded_source: &intent.recorded_source,
            source: &intent.source,
            present,
            target: &intent.target,
        };
        // A transcript Lucidos cannot prove costs its thread a fresh Claude
        // Code session, never the move. Lucidos events keep the conversation.
        let native = (|| -> Result<Option<NativeReset>, BoxError> {
            // After the rename, replay the saved decision. A live writer may
            // have exited, or a verified transcript may have expired since.
            if present == intent.target && intent.native_reset.is_some() {
                return Ok(None);
            }
            postgres::require_recorded_database(&self.pg_backend, app_data, &ws.id, present)?;
            let rows = self.native_resume_bindings(app_data, ws)?;
            let affected = workspace_native_resume::preserve_or_reset(&rows, &paths);
            native_reset(&paths, &affected).map(Some)
        })();
        let mut registry = context.registry.lock().unwrap();
        if registry.get(&ws.id) != Some(ws) {
            return Err("workspace registration changed during verification".into());
        }
        let reset = match native {
            Ok(reset) => reset,
            Err(error) => {
                if replay
                    && present == intent.source
                    && storage::legacy_relative_dir(ws).is_some()
                    && intent.location()? == intent.source
                {
                    // Nothing has moved. Keep the verified old binding available.
                    clear_intent(app_data, &ws.id)?;
                }
                return Err(error);
            }
        };
        if let Some(reset) = reset {
            if intent.native_reset.as_ref() != Some(&reset) {
                intent.native_reset = Some(reset);
                storage::mark_install(app_data)?;
                save_intent(app_data, &ws.id, &intent)?;
            }
        }
        self.finish_relocation(context, ws, &mut registry, &intent)
    }

    fn finish_relocation(
        &self,
        context: &StorageContext<'_>,
        ws: &Workspace,
        registry: &mut Registry,
        intent: &MoveIntent,
    ) -> Result<RelocationOutcome, BoxError> {
        let gateway = context.gateway_id;
        let app_data = context.app_data;
        let entry = registry
            .get(&ws.id)
            .ok_or("workspace registration disappeared")?;
        let old_registration = storage::legacy_relative_dir(entry).is_some();
        let new_registration = Path::new(&entry.dir) == intent.target
            && entry.cleanup.provisioning.as_ref() == Some(&intent.provisioning);
        if !old_registration && !new_registration {
            return Err("workspace registration changed during relocation".into());
        }
        let current = intent.location()?;
        if current == intent.source {
            if new_registration {
                return Err("published workspace is still at its old path".into());
            }
            if let Err(error) = rename_exclusive(&intent.source, &intent.target) {
                if observed_identity(&intent.source)?
                    .is_some_and(|id| same_folder_identity(id, intent.identity))
                {
                    clear_intent(app_data, &ws.id)?;
                }
                return Err(error);
            }
        }
        sync_parents(&intent.source, &intent.target)?;
        if old_registration {
            let mut updated = registry.clone();
            let publish = (|| -> Result<(), BoxError> {
                intent.provisioning.write(&intent.target, gateway)?;
                let entry = updated
                    .get_mut(&ws.id)
                    .expect("registration already verified");
                entry.dir = intent
                    .target
                    .to_str()
                    .ok_or("workspace path is not UTF-8")?
                    .to_owned();
                entry.cleanup.provisioning = Some(intent.provisioning.clone());
                updated.save(&self.registry_path)
            })();
            if let Err(error) = publish {
                intent.rollback(app_data, &ws.id).map_err(|rollback| -> BoxError {
                    format!("registry save failed: {error}; relocation rollback needs attention: {rollback}").into()
                })?;
                return Err(error);
            }
            *registry = updated;
        }
        File::open(
            self.registry_path
                .parent()
                .ok_or("registry parent missing")?,
        )?
        .sync_all()?;
        intent.provisioning.verify(&intent.target, gateway)?;
        crate::workspace_git_links::repair(
            &intent.recorded_source,
            &intent.source,
            &intent.target,
        )?;
        record_move(
            &intent.target,
            &intent.recorded_source,
            &intent.source,
            intent.identity,
            intent
                .native_reset
                .as_ref()
                .map(|r| r.sessions.as_slice())
                .unwrap_or_default(),
        )?;
        clear_intent(app_data, &ws.id)?;
        self.relocation_skips.lock().unwrap().remove(&ws.id);
        lucidos_gateway_base::log_legacy!(
            "[Gateway] relocated '{}' to {}",
            ws.id,
            intent.target.display()
        );
        Ok(RelocationOutcome::Finished)
    }
}

pub fn record_move(
    target: &Path,
    recorded_source: &Path,
    source: &Path,
    identity: (u64, u64),
    fresh_sessions: &[(String, String)],
) -> Result<(), BoxError> {
    let record = WorkspaceRelocation::for_move(target, recorded_source, source, identity)?
        .with_fresh_sessions(fresh_sessions.to_vec())?;
    let path = record.record_path();
    match WorkspaceRelocation::load(target)? {
        Some(prior) if prior != record => return Err("workspace relocation record changed".into()),
        Some(_) => {}
        None => lucidos_gateway_base::atomic_file::write_owner_only(&path, &record.encode())?,
    }
    File::open(path.parent().expect("relocation record has a parent"))?.sync_all()?;
    Ok(())
}

impl MoveIntent {
    fn location(&self) -> Result<&Path, BoxError> {
        let root = self
            .target
            .parent()
            .ok_or("relocation target has no parent")?;
        let present = match (
            observed_identity(&self.source)?,
            observed_identity(&self.target)?,
        ) {
            (Some(identity), None) if same_folder_identity(identity, self.identity) => &self.source,
            (None, Some(identity)) if same_folder_identity(identity, self.identity) => &self.target,
            _ => return Err("cannot determine which path holds the relocating workspace".into()),
        };
        require_same_mount(present, root)?;
        Ok(present)
    }

    fn rollback(&self, app_data: &Path, id: &str) -> Result<(), BoxError> {
        if self.location()? != self.target {
            return Err("rollback source no longer owns the relocating workspace".into());
        }
        rename_exclusive(&self.target, &self.source)?;
        sync_parents(&self.target, &self.source)?;
        clear_intent(app_data, id)
    }
}

fn lock_verified_workspace(
    dir: &Path,
    engines: &dyn EngineControl,
) -> Result<[lucidos_owner_lock::OwnerLock; 2], BoxError> {
    if storage::physical_directory(&dir.join(".lucidos"))?.is_none() {
        return Err("legacy workspace has no runtime directory".into());
    }
    storage::lock_stopped_workspace(dir, engines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_state::StorageFixture;
    use lucidos_gateway_base::operation_lock::OperationLocks;

    fn legacy(root: &Path) -> (StorageFixture, Workspace, PathBuf) {
        let fixture = StorageFixture::new(root);
        let mut ws = Workspace::gateway_provisioned(
            "notes".into(),
            "Notes".into(),
            Registry::default().allocate_port().unwrap(),
        );
        ws.autostart = false;
        let source = ws.resolve_dir(&fixture.app_data);
        fs::create_dir_all(source.join(".lucidos")).unwrap();
        fs::write(source.join("notes.txt"), "keep my notes").unwrap();
        fixture
            .registry
            .lock()
            .unwrap()
            .add_and_save(ws.clone(), &fixture.storage.registry_path)
            .unwrap();
        // Only this test process may decide the idle verdict, never the host's.
        #[cfg(target_os = "linux")]
        {
            let table = root.join("process-table");
            fs::create_dir(&table).unwrap();
            let pid = std::process::id().to_string();
            std::os::unix::fs::symlink(Path::new("/proc").join(&pid), table.join(pid)).unwrap();
            workspace_native_resume::use_process_table(root, &table);
        }
        (fixture, ws, source)
    }

    #[test]
    fn relocate_moves_a_legacy_workspace_under_its_guard() {
        let temp = tempfile::tempdir().unwrap();
        let (fixture, ws, source) = legacy(temp.path());
        let locks = OperationLocks::default();
        let guard = locks.try_lock(OperationKey::workspace(&ws.id)).unwrap();
        let outcome = fixture
            .storage
            .relocate(&fixture.context(), &guard, &ws, &[])
            .unwrap();
        assert_eq!(outcome, RelocationOutcome::Finished);
        assert!(!source.exists());
        let moved = fixture
            .registry
            .lock()
            .unwrap()
            .get(&ws.id)
            .cloned()
            .unwrap();
        let target = moved.resolve_dir(&fixture.app_data);
        assert_eq!(
            fs::read_to_string(target.join("notes.txt")).unwrap(),
            "keep my notes"
        );
        assert!(!needs_relocation(&fixture.app_data, &moved));
        let again = fixture
            .storage
            .relocate(&fixture.context(), &guard, &moved, &[])
            .unwrap();
        assert_eq!(again, RelocationOutcome::NotNeeded);
    }

    #[test]
    fn relocate_refuses_a_guard_for_another_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let (fixture, ws, source) = legacy(temp.path());
        let locks = OperationLocks::default();
        let guard = locks.try_lock(OperationKey::workspace("other")).unwrap();
        let error = fixture
            .storage
            .relocate(&fixture.context(), &guard, &ws, &[])
            .unwrap_err();
        assert!(error.to_string().contains("cannot guard"));
        assert!(source.join("notes.txt").exists());
    }

    #[test]
    fn a_recorded_skip_shows_only_while_the_workspace_needs_a_move() {
        let temp = tempfile::tempdir().unwrap();
        let (fixture, ws, _source) = legacy(temp.path());
        let app_data = &fixture.app_data;
        fixture
            .storage
            .record_relocation_skip(app_data, &ws, &"database offline".into());
        assert_eq!(
            fixture.storage.relocation_skip(app_data, &ws).as_deref(),
            Some("database offline")
        );
        assert_eq!(
            candidates(&fixture.registry.lock().unwrap(), app_data),
            vec![ws.clone()]
        );
        let locks = OperationLocks::default();
        let guard = locks.try_lock(OperationKey::workspace(&ws.id)).unwrap();
        fixture
            .storage
            .relocate(&fixture.context(), &guard, &ws, &[])
            .unwrap();
        let moved = fixture
            .registry
            .lock()
            .unwrap()
            .get(&ws.id)
            .cloned()
            .unwrap();
        assert_eq!(fixture.storage.relocation_skip(app_data, &moved), None);
    }
}
