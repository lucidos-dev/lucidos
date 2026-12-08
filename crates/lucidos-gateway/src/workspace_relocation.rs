use super::*;
use crate::cleanup::RegisteredResources;
use crate::trash::{folder_identity, rename_exclusive, require_same_mount};
use crate::workspace_storage::{self as storage, Provisioning};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;

const JOURNAL_DIR: &str = "workspace-relocations";
const JOURNAL_LIMIT: u64 = 64 * 1024;
const BLOCKED: &str =
    "Workspace relocation needs attention. See the gateway log before opening this workspace.";

#[derive(Deserialize, Serialize)]
struct MoveIntent {
    source: PathBuf,
    recorded_source: PathBuf,
    target: PathBuf,
    identity: (u64, u64),
    provisioning: Provisioning,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_reset: Option<NativeReset>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct NativeReset {
    evidence: String,
    sessions: Vec<(String, String)>,
}

#[derive(Serialize)]
pub(crate) struct RelocationReview {
    blocker: Option<String>,
    confirmation: Option<String>,
    threads: Vec<RelocationThread>,
}

#[derive(Serialize)]
struct RelocationThread {
    thread_id: String,
    title: Option<String>,
}

enum RelocationRequest {
    Automatic,
    Review {
        device: String,
    },
    Owner {
        device: String,
        confirmation: Option<String>,
    },
}

impl RelocationRequest {
    fn is_owner(&self) -> bool {
        !matches!(self, Self::Automatic)
    }
}

fn native_reset(
    intent: &MoveIntent,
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
    let evidence = serde_json::to_vec(&(
        intent.identity,
        &intent.source,
        &intent.recorded_source,
        &intent.target,
        affected,
    ))?;
    let output = NativeReset {
        evidence: format!("{:x}", Sha256::digest(&evidence)),
        sessions,
    };
    // Leave room in both the durable journal and the engine's protected record.
    if serde_json::to_vec(&output)?.len() as u64 > JOURNAL_LIMIT / 2 {
        return Err("Too many Claude Code bindings to verify this recovery safely.".into());
    }
    Ok(output)
}

fn journal_path(app_data: &Path, id: &str) -> Result<PathBuf, BoxError> {
    if !registry::is_valid_id(id) {
        return Err("invalid workspace address".into());
    }
    Ok(app_data.join(JOURNAL_DIR).join(format!("{id}.json")))
}

pub(super) fn blocked(app_data: &Path, id: &str) -> Option<&'static str> {
    if !registry::is_valid_id(id) {
        return None;
    }
    match journal_status(app_data, id) {
        Ok(None) => None,
        _ => Some(BLOCKED),
    }
}

pub(crate) fn require_no_pending_moves(app_data: &Path) -> Result<(), BoxError> {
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
        .map(|path| Ok(serde_json::from_reader(File::open(path)?)?))
        .transpose()
}

fn save_intent(app_data: &Path, id: &str, intent: &MoveIntent) -> Result<(), BoxError> {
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
    crate::atomic_file::write_owner_only(&path, &bytes)?;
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

impl GatewayState {
    pub(super) fn relocate_legacy_workspaces(&self) {
        let peers = self.storage_peer_paths();
        let workspaces = self.inner.registry.lock().unwrap().workspaces.clone();
        for ws in workspaces {
            if blocked(self.app_data(), &ws.id).is_none()
                && storage::legacy_relative_dir(&ws).is_none()
            {
                continue;
            }
            let result = match &peers {
                Ok(peers) => self.relocate_workspace(&ws, peers),
                Err(error) => Err(format!("could not verify peer registrations: {error}").into()),
            };
            if let Err(error) = result {
                self.log_relocation_skip(&ws, &error);
            }
        }
    }

    pub(super) fn retry_relocation(&self, ws: &Workspace) {
        let result = self
            .storage_peer_paths()
            .and_then(|peers| self.relocate_workspace(ws, &peers));
        if let Err(error) = result {
            self.log_relocation_skip(ws, &error);
        }
    }

    fn log_relocation_skip(&self, ws: &Workspace, error: &BoxError) {
        crate::log_legacy!(
            "[Gateway] workspace relocation skipped for '{}' ({}): {error}",
            ws.id,
            ws.resolve_dir(self.app_data()).display()
        );
    }

    pub(super) fn trash_relocation(
        &self,
        ws: &Workspace,
        entry: &crate::trash::Entry,
        journal: &Path,
        resources: &RegisteredResources,
    ) -> Result<Option<crate::trash::RecoveryDestination>, BoxError> {
        let pending = entry.recovery.as_ref().and_then(|r| r.destination.as_ref());
        if storage::legacy_relative_dir(ws).is_none()
            || (entry.phase == crate::trash::Phase::Restoring && pending.is_none())
        {
            return Ok(None);
        }
        let source = source_path(self.app_data(), &ws.id)?;
        let root = storage::prepare_root(
            &self.inner.workspaces_root,
            self.app_data(),
            self.inner.relocated_private.as_deref(),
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
        storage::mark_install(self.app_data())?;
        Ok(Some(crate::trash::RecoveryDestination {
            source,
            target: destination(&root, &ws.id, resources)?,
            provisioning: Provisioning::new(&self.inner.gateway_id)?,
        }))
    }

    pub(crate) async fn review_relocation(
        &self,
        id: &str,
        device: &str,
    ) -> Result<RelocationReview, ApiError> {
        self.owner_relocation(
            id,
            RelocationRequest::Review {
                device: device.to_owned(),
            },
        )
        .await?
        .ok_or_else(|| ApiError::conflict("This workspace is not awaiting relocation."))
    }

    pub(crate) async fn confirm_relocation(
        &self,
        id: &str,
        device: &str,
        confirmation: Option<String>,
    ) -> Result<(), ApiError> {
        self.owner_relocation(
            id,
            RelocationRequest::Owner {
                device: device.to_owned(),
                confirmation,
            },
        )
        .await
        .map(|_| ())
    }

    async fn owner_relocation(
        &self,
        id: &str,
        request: RelocationRequest,
    ) -> Result<Option<RelocationReview>, ApiError> {
        let operation = self.workspace_operation(id).await;
        if self.hand_over_scheduled(id) || self.inner.stacks.lock().await.contains_key(id) {
            return Err(ApiError::conflict("Stop this workspace before moving it."));
        }
        let ws = self
            .inner
            .registry
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .filter(|ws| storage::legacy_relative_dir(ws).is_some())
            .ok_or_else(|| ApiError::conflict("This workspace is not awaiting relocation."))?;
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            let _operation = operation;
            let peers = state.storage_peer_paths()?;
            state.relocate_workspace_with(&ws, &peers, request)
        })
        .await
        .map_err(|_| ApiError::internal("Workspace relocation did not finish."))?
        .map_err(|e| ApiError::conflict(e.to_string()))
    }

    fn relocation_confirmation(&self, id: &str, device: &str, reset: &NativeReset) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.inner.local_token.as_bytes())
            .expect("HMAC accepts any key length");
        for field in [
            "workspace relocation confirmation v1",
            &self.inner.gateway_id,
            id,
            device,
            &reset.evidence,
        ] {
            mac.update(&(field.len() as u64).to_le_bytes());
            mac.update(field.as_bytes());
        }
        format!("{:x}", mac.finalize().into_bytes())
    }

    fn relocate_workspace(&self, ws: &Workspace, peers: &[PathBuf]) -> Result<(), BoxError> {
        self.relocate_workspace_with(ws, peers, RelocationRequest::Automatic)
            .map(|_| ())
    }

    fn relocate_workspace_with(
        &self,
        ws: &Workspace,
        peers: &[PathBuf],
        request: RelocationRequest,
    ) -> Result<Option<RelocationReview>, BoxError> {
        let _publication =
            cleanup_actions::ResourcePublicationLock::acquire(&self.inner.snapshot_home)?;
        let app_data = self.app_data();
        if self.recovery_blocks_workspace(&ws.id) {
            return Err("workspace has unfinished Trash or snapshot recovery".into());
        }
        let source = source_path(app_data, &ws.id)?;
        let root = storage::prepare_root(
            &self.inner.workspaces_root,
            app_data,
            self.inner.relocated_private.as_deref(),
        )?;
        let mut others = self.inner.registry.lock().unwrap().workspaces.clone();
        others.retain(|other| other.id != ws.id);
        let resources = crate::cleanup::registered_resources(&others, app_data, peers)?;
        resources.require_unowned_destination(&source)?;
        // Docker's managed cluster is shared across installs; the packaged
        // backend has a different socket and cluster per app data directory.
        if matches!(self.inner.pg_backend, PgBackend::Docker) {
            resources.require_unowned_database(&postgres::database_name(&ws.id)?)?;
        }
        let pending = load_intent(app_data, &ws.id)?;
        let replay = pending.is_some();
        if replay && request.is_owner() {
            return Err(BLOCKED.into());
        }
        let mut intent = match pending {
            Some(intent) => intent,
            None => {
                if storage::legacy_relative_dir(ws).is_none() {
                    return Ok(None);
                }
                let identity =
                    observed_identity(&source)?.ok_or("legacy workspace directory is missing")?;
                require_same_mount(&source, &root)?;
                MoveIntent {
                    source: source.clone(),
                    recorded_source: ws.resolve_dir(app_data),
                    target: destination(&root, &ws.id, &resources)?,
                    identity,
                    provisioning: Provisioning::new(&self.inner.gateway_id)?,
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
        let _owners = lock_verified_workspace(present)?;
        if present == intent.source {
            crate::workspace_git_links::inspect(&intent.recorded_source, present)?;
        }
        let paths = workspace_native_resume::MovePaths {
            recorded_source: &intent.recorded_source,
            source: &intent.source,
            present,
            target: &intent.target,
        };
        let mut approved_reset = None;
        let mut native = || -> Result<(), BoxError> {
            let rows = self.native_resume_bindings(ws)?;
            if intent.native_reset.is_none() && matches!(request, RelocationRequest::Automatic) {
                return workspace_native_resume::preserve(&rows, &paths);
            }
            let affected = workspace_native_resume::assess(&rows, &paths)?;
            let reset = native_reset(&intent, &affected)?;
            match &request {
                RelocationRequest::Automatic if intent.native_reset.as_ref() != Some(&reset) => {
                    return Err("The approved Claude Code recovery evidence changed.".into());
                }
                RelocationRequest::Owner {
                    device,
                    confirmation: Some(provided),
                } => {
                    let expected = self.relocation_confirmation(&ws.id, device, &reset);
                    if reset.sessions.is_empty() || !auth::ct_eq(provided, &expected) {
                        return Err("The workspace or affected Claude Code sessions changed. Review them again before moving.".into());
                    }
                    approved_reset = Some(reset);
                }
                RelocationRequest::Owner {
                    confirmation: None, ..
                } if !affected.is_empty() => {
                    return Err("Claude Code resume could not be verified. Review the affected threads before moving.".into());
                }
                _ => {}
            }
            workspace_native_resume::preserve_verified(&rows, &paths, &affected)
        };
        if let RelocationRequest::Review { device } = &request {
            let rows = self.native_resume_bindings(ws)?;
            let affected = workspace_native_resume::assess(&rows, &paths)?;
            let reset = native_reset(&intent, &affected)?;
            let threads: std::collections::BTreeMap<_, _> = affected
                .iter()
                .map(|item| (item.binding.thread_id.clone(), item.binding.title.clone()))
                .collect();
            let blocker = affected
                .first()
                .map(|item| format!("Claude Code resume could not be verified: {}.", item.reason));
            return Ok(Some(RelocationReview {
                blocker,
                confirmation: (!threads.is_empty())
                    .then(|| self.relocation_confirmation(&ws.id, device, &reset)),
                threads: threads
                    .into_iter()
                    .map(|(thread_id, title)| RelocationThread { thread_id, title })
                    .collect(),
            }));
        }
        let native = native();
        let mut registry = self.inner.registry.lock().unwrap();
        if registry.get(&ws.id) != Some(ws) {
            return Err("workspace registration changed during verification".into());
        }
        if let Err(error) = native {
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
        if !replay {
            intent.native_reset = approved_reset;
            storage::mark_install(app_data)?;
            save_intent(app_data, &ws.id, &intent)?;
        }
        self.finish_relocation(ws, &mut registry, &intent)?;
        Ok(None)
    }

    fn finish_relocation(
        &self,
        ws: &Workspace,
        registry: &mut Registry,
        intent: &MoveIntent,
    ) -> Result<(), BoxError> {
        let gateway = &self.inner.gateway_id;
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
                if observed_identity(&intent.source)? == Some(intent.identity) {
                    clear_intent(self.app_data(), &ws.id)?;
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
                updated.save(&self.inner.registry_path)
            })();
            if let Err(error) = publish {
                intent.rollback(self.app_data(), &ws.id).map_err(|rollback| -> BoxError {
                    format!("registry save failed: {error}; relocation rollback needs attention: {rollback}").into()
                })?;
                return Err(error);
            }
            *registry = updated;
        }
        File::open(
            self.inner
                .registry_path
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
        clear_intent(self.app_data(), &ws.id)?;
        crate::log_legacy!(
            "[Gateway] relocated '{}' to {}",
            ws.id,
            intent.target.display()
        );
        Ok(())
    }
}

pub(crate) fn record_move(
    target: &Path,
    recorded_source: &Path,
    source: &Path,
    identity: (u64, u64),
    fresh_sessions: &[(String, String)],
) -> Result<(), BoxError> {
    use lucidos_home::workspace_relocation::WorkspaceRelocation;
    let record = WorkspaceRelocation::for_move(target, recorded_source, source, identity)?
        .with_fresh_sessions(fresh_sessions.to_vec())?;
    let path = record.record_path();
    match WorkspaceRelocation::load(target)? {
        Some(prior) if prior != record => return Err("workspace relocation record changed".into()),
        Some(_) => {}
        None => crate::atomic_file::write_owner_only(&path, &record.encode())?,
    }
    File::open(path.parent().expect("relocation record has a parent"))?.sync_all()?;
    Ok(())
}

impl MoveIntent {
    fn location(&self) -> Result<&Path, BoxError> {
        match (
            observed_identity(&self.source)?,
            observed_identity(&self.target)?,
        ) {
            (Some(identity), None) if identity == self.identity => Ok(&self.source),
            (None, Some(identity)) if identity == self.identity => Ok(&self.target),
            _ => Err("cannot determine which path holds the relocating workspace".into()),
        }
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

fn lock_verified_workspace(dir: &Path) -> Result<[lucidos_owner_lock::OwnerLock; 2], BoxError> {
    if storage::physical_directory(&dir.join(".lucidos"))?.is_none() {
        return Err("legacy workspace has no runtime directory".into());
    }
    storage::lock_stopped_workspace(dir)
}

#[cfg(test)]
#[path = "workspace_relocation_tests.rs"]
mod tests;
