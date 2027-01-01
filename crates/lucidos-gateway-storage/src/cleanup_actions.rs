use crate::postgres;
use crate::storage_state::{StorageContext, StorageState};
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_base::operation_lock::{OperationGuard, OperationKey};
use lucidos_gateway_base::registry::Workspace;
use lucidos_gateway_base::BoxError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_CLEANUP_MEMBERS: usize = 1000;

fn validate_cleanup_size(size: usize) -> Result<(), ApiError> {
    if !(1..=MAX_CLEANUP_MEMBERS).contains(&size) {
        return Err(ApiError::bad_request(format!(
            "select between 1 and {MAX_CLEANUP_MEMBERS} workspaces"
        )));
    }
    Ok(())
}

#[derive(Serialize)]
pub struct WorkspaceDeletionBatch {
    pub id: String,
    pub phrase: String,
    pub members: Vec<WorkspaceDeletionMember>,
}

#[derive(Serialize)]
pub struct WorkspaceDeletionMember {
    pub id: String,
    pub name: String,
    pub database_backup: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Selection {
    pub id: String,
    pub fingerprint: String,
}
#[derive(Serialize, Deserialize)]
pub struct FrozenMember {
    pub id: String,
    pub fingerprint: String,
    #[serde(flatten)]
    pub resource: FrozenResource,
    #[serde(default)]
    pub retained_branches: Vec<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum FrozenResource {
    Registered { workspace: Box<Workspace> },
    Folder { directory: PathBuf },
    Database { database: String },
}

impl FrozenResource {
    pub fn registered(workspace: Workspace) -> Self {
        Self::Registered {
            workspace: Box::new(workspace),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Batch {
    pub id: String,
    pub phrase: String,
    pub members: Vec<FrozenMember>,
    pub results: Vec<MemberResult>,
    #[serde(default)]
    pub actor: Option<lucidos_gateway_base::cleanup_audit::Actor>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub audits: std::collections::BTreeMap<String, lucidos_gateway_base::cleanup_audit::Audit>,
}
#[derive(Serialize, Deserialize)]
pub struct MemberResult {
    pub id: String,
    pub status: String,
    pub detail: Option<String>,
}
impl Batch {
    pub fn public(mut self) -> Self {
        self.audits.clear();
        for member in &mut self.members {
            if let FrozenResource::Registered { workspace } = &mut member.resource {
                workspace.database_url = None;
                workspace.cleanup.owner_token_digest = None;
            }
        }
        self
    }
}
fn recovered_result(id: &str) -> MemberResult {
    MemberResult {
        id: id.into(),
        status: "skipped".into(),
        detail: Some(
            "Deletion was canceled by explicit Trash recovery; review again to delete".into(),
        ),
    }
}

fn confirmation_phrase<'a>(count: usize, branches: impl Iterator<Item = &'a str>) -> String {
    confirmation_with_branches(format!("Delete {count} workspaces"), branches)
}
fn confirmation_with_branches<'a>(
    mut phrase: String,
    branches: impl Iterator<Item = &'a str>,
) -> String {
    let branches: std::collections::BTreeSet<_> = branches.collect();
    if !branches.is_empty() {
        phrase.push_str("; keep branches: ");
        phrase.push_str(&branches.into_iter().collect::<Vec<_>>().join(", "));
    }
    phrase
}
pub fn batch_confirmation_phrase(members: &[FrozenMember]) -> Result<String, ApiError> {
    let protected = members.iter().find_map(|member| match &member.resource {
        FrozenResource::Registered { workspace } if !workspace.cleanup.origin.is_machine_made() => {
            Some(workspace.name.clone())
        }
        FrozenResource::Folder { directory } => Some(directory.display().to_string()),
        FrozenResource::Database { database } => Some(database.clone()),
        _ => None,
    });
    let branches = members
        .iter()
        .flat_map(|member| member.retained_branches.iter().map(String::as_str));
    match protected {
        Some(name) if members.len() == 1 => Ok(confirmation_with_branches(
            format!("Delete {name}"),
            branches,
        )),
        Some(_)
            if members
                .iter()
                .all(|member| matches!(member.resource, FrozenResource::Registered { .. })) =>
        {
            let names = members
                .iter()
                .filter_map(|member| match &member.resource {
                    FrozenResource::Registered { workspace } => Some(workspace.name.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(", ");
            Ok(confirmation_with_branches(
                format!("Delete {} workspaces: {names}", members.len()),
                branches,
            ))
        }
        Some(_) => Err(ApiError::bad_request(
            "user and unknown workspaces require a separate named confirmation",
        )),
        None => Ok(confirmation_phrase(members.len(), branches)),
    }
}
pub fn batch_root(app_data: &Path, id: &str) -> Result<PathBuf, ApiError> {
    if !id.starts_with("batch-") || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(ApiError::bad_request("invalid batch"));
    }
    Ok(app_data.join("cleanup-batches").join(id))
}
pub fn save(batch: &Batch, root: &Path) -> Result<(), BoxError> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(file.as_file_mut(), batch)?;
    file.as_file().sync_all()?;
    file.persist(root.join("batch.json"))?;
    std::fs::File::open(root)?.sync_all()?;
    Ok(())
}
enum DatabaseDeleteStep {
    Observe,
    Dump(PathBuf),
    Mark(String),
    Drop,
}
async fn execute_database_cleanup<F, Fut>(
    parent: &Path,
    database: &str,
    audit: Option<&lucidos_gateway_base::cleanup_audit::Audit>,
    mut effect: F,
) -> Result<(), BoxError>
where
    F: FnMut(DatabaseDeleteStep) -> Fut,
    Fut: std::future::Future<Output = Result<(), BoxError>>,
{
    effect(DatabaseDeleteStep::Observe).await?;
    let (mut entry, root) = crate::trash::DatabaseEntry::prepare(parent, database)?;
    entry.audit = audit.cloned();
    entry.save(&root)?;
    effect(DatabaseDeleteStep::Dump(root.join("database.dump"))).await?;
    entry.commit_dump(&root)?;
    effect(DatabaseDeleteStep::Observe).await?;
    entry.phase = crate::trash::Phase::Moved;
    entry.save(&root)?;
    effect(DatabaseDeleteStep::Mark(entry.deletion_operation.clone())).await?;
    entry.drop_started = Some(true);
    entry.save(&root)?;
    effect(DatabaseDeleteStep::Drop).await?;
    entry.phase = crate::trash::Phase::Completed;
    entry.save(&root)
}
pub struct ResourcePublicationLock(std::fs::File);
impl ResourcePublicationLock {
    pub fn acquire(root: &Path) -> Result<Self, BoxError> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(root)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(root.join("workspace-resources.lock"))?;
        fs2::FileExt::try_lock_exclusive(&file)?;
        Ok(Self(file))
    }

    /// A second descriptor on the locked file, as a forked child inherits.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inherited_descriptor(&self) -> std::fs::File {
        self.0.try_clone().unwrap()
    }
}

impl Drop for ResourcePublicationLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}
/// Refuses `database` when another registration, here or in a peer install,
/// owns it.
pub fn database_ownership(
    context: &StorageContext<'_>,
    peers: &[PathBuf],
    database: &str,
) -> Result<(), BoxError> {
    let registry = context.registry.lock().unwrap();
    crate::cleanup::registered_resources(&registry.workspaces, context.app_data, peers)?
        .require_unowned_database(database)
}

fn folder_ownership(
    context: &StorageContext<'_>,
    peers: &[PathBuf],
    directory: &Path,
    restoring: bool,
) -> Result<(), BoxError> {
    let registry = context.registry.lock().unwrap();
    let resources =
        crate::cleanup::registered_resources(&registry.workspaces, context.app_data, peers)?;
    if restoring {
        resources.require_unowned_destination(directory)
    } else {
        resources.require_unowned_directory(directory)
    }
}

/// The operation key that guards a restoring Trash entry's staging.
pub fn restore_key(app_data: &Path, id: &str) -> Result<OperationKey, BoxError> {
    let parent = app_data.join("deleted");
    if id.starts_with("database-") {
        let (entry, _) = crate::trash::DatabaseEntry::load(&parent, id)?;
        return Ok(OperationKey::database(&entry.database));
    }
    let (entry, _) = crate::trash::Entry::load(&parent, id)?;
    let workspace = entry.workspace.ok_or("folder has no database staging")?;
    postgres::database_name(&workspace.id)?;
    Ok(OperationKey::workspace(&workspace.id))
}

/// Gives a restoring Trash entry a fresh staging identity once `observe`
/// accepts the swap. `operation` must hold the entry's [`restore_key`].
pub fn rotate_restore(
    app_data: &Path,
    id: &str,
    operation: &OperationGuard,
    observe: impl FnOnce(&str, &str, &str) -> Result<(), BoxError>,
) -> Result<(), BoxError> {
    const CHANGED: &str = "Trash recovery identity changed or is not restoring";
    let parent = app_data.join("deleted");
    let replacement = lucidos_local_token::mint_hex(16)?;
    if id.starts_with("database-") {
        let (mut entry, root) = crate::trash::DatabaseEntry::load(&parent, id)?;
        if *operation.key() != OperationKey::database(&entry.database)
            || entry.phase != crate::trash::Phase::Restoring
            || !entry.dump_ready
        {
            return Err(CHANGED.into());
        }
        let old = entry
            .restore_operation
            .as_ref()
            .ok_or("missing recovery identity")?;
        observe(&entry.database, old, &replacement)?;
        entry
            .abandoned_staging
            .push(format!("lucidos_restore_{old}"));
        entry.restore_operation = Some(replacement);
        return entry.save(&root);
    }
    let (mut entry, root) = crate::trash::Entry::load(&parent, id)?;
    let workspace = entry
        .workspace
        .as_ref()
        .filter(|ws| *operation.key() == OperationKey::workspace(&ws.id))
        .ok_or(CHANGED)?;
    let target = postgres::database_name(&workspace.id)?;
    if entry.phase != crate::trash::Phase::Restoring || !entry.dump_ready {
        return Err(CHANGED.into());
    }
    let recovery = entry.recovery.as_mut().ok_or("missing recovery identity")?;
    observe(&target, &recovery.operation, &replacement)?;
    recovery
        .abandoned_staging
        .push(format!("lucidos_restore_{}", recovery.operation));
    recovery.operation = replacement;
    entry.save(&root)
}

/// Puts a folder Trash entry back. `operation` must hold the folder's key.
pub fn restore_folder(
    context: &StorageContext<'_>,
    peers: &[PathBuf],
    operation: &OperationGuard,
    id: &str,
    directory: &Path,
) -> Result<(), BoxError> {
    operation.require(&OperationKey::resource(&crate::cleanup::folder_id(
        directory,
    )))?;
    folder_ownership(context, peers, directory, true)?;
    let (mut entry, root) = crate::trash::Entry::load(&context.app_data.join("deleted"), id)?;
    if entry.workspace.is_some() || entry.original_dir != directory {
        return Err("Trash resource identity changed".into());
    }
    if entry.phase == crate::trash::Phase::Prepared {
        return entry.cancel_prepared(&root);
    }
    entry.begin_recovery(&root)?;
    entry.recover_folder(&root)?;
    entry.phase = crate::trash::Phase::Restored;
    entry.save(&root)
}

/// Moves an unregistered folder into Trash, if it still matches review.
pub async fn delete_frozen_folder(
    context: &StorageContext<'_>,
    peers: &[PathBuf],
    directory: &Path,
    fingerprint: &str,
    audit: Option<lucidos_gateway_base::cleanup_audit::Audit>,
) -> Result<(), BoxError> {
    folder_ownership(context, peers, directory, false)?;
    let lock_path = lucidos_owner_lock::engine::lock_path(directory);
    let _owner = lucidos_owner_lock::OwnerLock::try_acquire(&lock_path)?
        .ok_or("folder engine is running; skipped")?;
    folder_ownership(context, peers, directory, false)?;
    let bytes = crate::cleanup::allocated_bytes(directory)?;
    if crate::cleanup::folder_fingerprint(directory, false, bytes)? != fingerprint {
        return Err("folder changed since review; skipped".into());
    }
    let parent = context.app_data.join("deleted");
    let directory = directory.to_owned();
    tokio::task::spawn_blocking(move || -> Result<(), BoxError> {
        let (mut entry, root) = crate::trash::Entry::prepare_folder(&parent, directory)?;
        entry.audit = audit;
        entry.save(&root)?;
        entry.move_folder(&root)?;
        entry.phase = crate::trash::Phase::DatabaseDropped;
        entry.save(&root)?;
        entry.prune_worktrees(&root)?;
        entry.phase = crate::trash::Phase::Completed;
        entry.save(&root)
    })
    .await?
}

/// Writes a new confirmation batch for `members` under `app_data`.
pub fn save_batch(app_data: &Path, members: Vec<FrozenMember>) -> Result<Batch, ApiError> {
    let phrase = batch_confirmation_phrase(&members)?;
    let result = (|| -> Result<Batch, BoxError> {
        use std::os::unix::fs::DirBuilderExt;
        let parent = app_data.join("cleanup-batches");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&parent)?;
        let root = tempfile::Builder::new()
            .prefix("batch-")
            .tempdir_in(&parent)?
            .keep();
        let id = root
            .file_name()
            .ok_or("batch name missing")?
            .to_string_lossy()
            .into_owned();
        let batch = Batch {
            id,
            phrase,
            members,
            results: vec![],
            actor: None,
            audits: Default::default(),
        };
        save(&batch, &root)?;
        std::fs::File::open(&parent)?.sync_all()?;
        Ok(batch)
    })();
    result.map_err(|e| ApiError::bad_request(e.to_string()))
}

impl StorageState {
    /// Moves an orphan database into Trash, if it still matches review.
    pub async fn delete_frozen_database(
        &self,
        context: &StorageContext<'_>,
        peers: &[PathBuf],
        database: &str,
        fingerprint: &str,
        audit: &lucidos_gateway_base::cleanup_audit::Audit,
    ) -> Result<(), BoxError> {
        execute_database_cleanup(
            &context.app_data.join("deleted"),
            database,
            Some(audit),
            |step| async move {
                let backend = self.pg_backend.clone();
                let app_data = context.app_data.to_owned();
                let target = database.to_owned();
                match step {
                    DatabaseDeleteStep::Observe => {
                        database_ownership(context, peers, database)?;
                        let fingerprint = fingerprint.to_owned();
                        tokio::task::spawn_blocking(move || -> Result<(), BoxError> {
                            let observations = postgres::cleanup_observations(&backend, &app_data)?;
                            let observed = observations
                                .iter()
                                .find(|db| db.name == target)
                                .ok_or("database unavailable")?;
                            if crate::cleanup::database_fingerprint(observed).as_deref()
                                != Some(&fingerprint)
                            {
                                return Err("database changed since review; skipped".into());
                            }
                            Ok(())
                        })
                        .await??;
                        database_ownership(context, peers, database)
                    }
                    DatabaseDeleteStep::Dump(path) => {
                        tokio::task::spawn_blocking(move || {
                            postgres::cleanup_dump_named(&backend, &app_data, &target, &path)
                        })
                        .await?
                    }
                    DatabaseDeleteStep::Mark(operation) => {
                        tokio::task::spawn_blocking(move || {
                            postgres::cleanup_mark_named_original(
                                &backend, &app_data, &target, &operation,
                            )
                        })
                        .await?
                    }
                    DatabaseDeleteStep::Drop => {
                        database_ownership(context, peers, database)?;
                        postgres::teardown_named_database(&backend, &target, &app_data).await
                    }
                }
            },
        )
        .await
    }

    /// Puts a database-only Trash entry back. `operation` must hold its
    /// database's key.
    pub fn restore_database(
        &self,
        context: &StorageContext<'_>,
        peers: &[PathBuf],
        operation: &OperationGuard,
        id: &str,
    ) -> Result<(), BoxError> {
        let (mut entry, root) =
            crate::trash::DatabaseEntry::load(&context.app_data.join("deleted"), id)?;
        operation.require(&OperationKey::database(&entry.database))?;
        database_ownership(context, peers, &entry.database)?;
        if entry.can_cancel_without_database() {
            entry.phase = crate::trash::Phase::Restored;
            return entry.save(&root);
        }
        entry.begin_restore(&root)?;
        postgres::cleanup_restore_named(
            &self.pg_backend,
            context.app_data,
            &entry.database,
            entry
                .restore_operation
                .as_deref()
                .ok_or("missing recovery operation")?,
            &root.join("database.dump"),
            Some(&entry.deletion_operation),
        )?;
        entry.phase = crate::trash::Phase::Restored;
        entry.save(&root)
    }

    /// Whether the database answers `database` exists in the managed cluster.
    pub async fn database_exists(
        &self,
        app_data: &Path,
        database: String,
    ) -> Result<bool, BoxError> {
        let backend = self.pg_backend.clone();
        let app_data = app_data.to_owned();
        tokio::task::spawn_blocking(move || {
            postgres::cleanup_database_exists(&backend, &app_data, &database)
        })
        .await?
    }

    /// Freezes a selection from the cached review into a confirmation batch.
    pub fn freeze_cleanup(
        &self,
        context: &StorageContext<'_>,
        members: Vec<Selection>,
    ) -> Result<Batch, ApiError> {
        validate_cleanup_size(members.len())?;
        let report = self.cleanup_review.lock().unwrap().report.clone();
        if report
            .scanned_at
            .is_none_or(|at| chrono::Utc::now().signed_duration_since(at).num_seconds() >= 60)
        {
            return Err(ApiError::conflict("refresh the workspace review first"));
        }
        let mut ids = HashSet::new();
        for member in &members {
            if !ids.insert(&member.id) {
                return Err(ApiError::bad_request("duplicate workspace"));
            }
            let row = report
                .rows
                .iter()
                .find(|r| r.id == member.id)
                .ok_or_else(|| ApiError::conflict("workspace is no longer in the review"))?;
            if row.fingerprint.as_deref() != Some(&member.fingerprint)
                || (row.workspace.is_some()
                    && row.database.as_ref().is_none_or(|d| d.warning.is_some()))
                || (row.workspace.is_none()
                    && !matches!(row.state, "not-registered" | "database-only"))
                || row.warning.is_some()
                || (row.state != "database-only" && row.running.is_none())
            {
                return Err(ApiError::conflict(
                    "workspace observations are unavailable or changed",
                ));
            }
        }
        let registry = context.registry.lock().unwrap().clone();
        let members = members
            .into_iter()
            .map(|selection| {
                let row = report
                    .rows
                    .iter()
                    .find(|row| row.id == selection.id)
                    .ok_or_else(|| ApiError::conflict("resource was removed"))?;
                let resource = if let Some(workspace) = &row.workspace {
                    let current = registry
                        .get(&workspace.id)
                        .ok_or_else(|| ApiError::conflict("workspace was removed"))?;
                    FrozenResource::registered(current.clone())
                } else if row.state == "database-only" {
                    FrozenResource::Database {
                        database: row
                            .database
                            .as_ref()
                            .ok_or_else(|| ApiError::conflict("database observation unavailable"))?
                            .name
                            .clone(),
                    }
                } else {
                    FrozenResource::Folder {
                        directory: row.directory.clone(),
                    }
                };
                Ok(FrozenMember {
                    id: selection.id,
                    fingerprint: selection.fingerprint,
                    retained_branches: if row.state == "database-only" {
                        vec![]
                    } else {
                        crate::trash::retained_branches(&row.directory).map_err(|e| {
                            ApiError::conflict(format!("branch observation unavailable: {e}"))
                        })?
                    },
                    resource,
                })
            })
            .collect::<Result<Vec<_>, ApiError>>()?;
        if members.len() > 1
            && members.iter().any(|member| match &member.resource {
                FrozenResource::Registered { workspace } => {
                    !workspace.cleanup.origin.is_machine_made()
                }
                _ => true,
            })
        {
            return Err(ApiError::bad_request(
                "user and unknown workspaces require a separate named confirmation",
            ));
        }
        save_batch(context.app_data, members)
    }

    /// Freezes registered workspaces for deletion, with no review needed.
    pub async fn freeze_workspace_deletion(
        &self,
        context: &StorageContext<'_>,
        peers: &[PathBuf],
        ids: Vec<String>,
    ) -> Result<WorkspaceDeletionBatch, ApiError> {
        validate_cleanup_size(ids.len())?;
        let mut seen = HashSet::new();
        let workspaces = {
            let registry = context.registry.lock().unwrap();
            ids.iter()
                .map(|id| {
                    if !seen.insert(id) {
                        return Err(ApiError::bad_request("duplicate workspace"));
                    }
                    registry.get(id).cloned().ok_or_else(|| {
                        ApiError::conflict(format!("workspace is no longer registered: {id}"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut members = Vec::with_capacity(workspaces.len());
        let mut summaries = Vec::with_capacity(workspaces.len());
        for workspace in workspaces {
            let dir = workspace.resolve_dir(context.app_data);
            let retained_branches =
                tokio::task::spawn_blocking(move || crate::trash::retained_branches(&dir))
                    .await
                    .map_err(|e| ApiError::conflict(e.to_string()))?
                    .map_err(|e| {
                        ApiError::conflict(format!("branch observation unavailable: {e}"))
                    })?;
            let fingerprint = self
                .current_fingerprint(context, peers, &workspace, retained_branches.clone())
                .await
                .map_err(|e| ApiError::conflict(format!("{}: {e}", workspace.name)))?;
            summaries.push(WorkspaceDeletionMember {
                id: workspace.id.clone(),
                name: workspace.name.clone(),
                database_backup: workspace.cleanup.backs_up_database_on_delete(),
            });
            members.push(FrozenMember {
                id: workspace.id.clone(),
                fingerprint,
                resource: FrozenResource::registered(workspace),
                retained_branches,
            });
        }
        let app_data = context.app_data.to_owned();
        let batch = tokio::task::spawn_blocking(move || save_batch(&app_data, members))
            .await
            .map_err(|e| ApiError::conflict(format!("cleanup freeze failed: {e}")))??;
        Ok(WorkspaceDeletionBatch {
            id: batch.id,
            phrase: batch.phrase,
            members: summaries,
        })
    }

    /// A registered workspace's fingerprint as observed now.
    pub async fn current_fingerprint(
        &self,
        context: &StorageContext<'_>,
        peers: &[PathBuf],
        ws: &Workspace,
        retained_branches: Vec<String>,
    ) -> Result<String, BoxError> {
        let backend = self.pg_backend.clone();
        let app_data = context.app_data.to_owned();
        let workspace = ws.clone();
        let other_workspaces = context
            .registry
            .lock()
            .unwrap()
            .workspaces
            .iter()
            .filter(|other| other.id != ws.id)
            .cloned()
            .collect::<Vec<_>>();
        let peers = peers.to_vec();
        tokio::task::spawn_blocking(move || {
            let dir = workspace.resolve_dir(&app_data);
            if crate::trash::retained_branches(&dir)? != retained_branches {
                return Err("retained branches changed since confirmation was frozen".into());
            }
            let name = postgres::database_name(&workspace.id)?;
            crate::cleanup::registered_resources(&other_workspaces, &app_data, &peers)?
                .require_unowned(&dir, &name)?;
            postgres::require_removable_database(
                &backend,
                &app_data,
                &workspace.id,
                &dir,
                postgres::Removal::New,
            )?;
            let db = postgres::cleanup_workspace_observation(&backend, &app_data, &workspace.id)?;
            let running =
                lucidos_owner_lock::is_held(&lucidos_owner_lock::engine::lock_path(&dir))?;
            crate::cleanup::observed_workspace_fingerprint(
                &workspace,
                &dir,
                Some(&db),
                Some(running),
                Some(crate::cleanup::allocated_bytes(&dir)?),
            )
            .ok_or_else(|| "workspace observations unavailable".into())
        })
        .await?
    }
}

impl Batch {
    /// Indices of the members that have no result yet.
    pub fn pending(&self) -> impl Iterator<Item = usize> + '_ {
        self.members
            .iter()
            .enumerate()
            .filter(|(_, member)| !self.results.iter().any(|r| r.id == member.id))
            .map(|(index, _)| index)
    }
}

/// Loads batch `id` for confirmation with `phrase`, recording `device_id` as
/// its actor on first use.
pub fn load_batch(
    app_data: &Path,
    id: &str,
    phrase: &str,
    device_id: &str,
) -> Result<(Batch, PathBuf), ApiError> {
    let root = batch_root(app_data, id)?;
    let mut batch: Batch = std::fs::File::open(root.join("batch.json"))
        .map_err(|_| ApiError::not_found("batch not found"))
        .and_then(|f| {
            serde_json::from_reader(f).map_err(|_| ApiError::conflict("batch is unreadable"))
        })?;
    if batch.id != id
        || batch.phrase != phrase
        || batch_confirmation_phrase(&batch.members)? != phrase
    {
        return Err(ApiError::bad_request("confirmation does not match"));
    }
    if batch.actor.is_none() {
        batch.actor = Some(lucidos_gateway_base::cleanup_audit::Actor::Device {
            device_id: device_id.into(),
        });
        save(&batch, &root).map_err(|e| ApiError::conflict(e.to_string()))?;
    }
    Ok((batch, root))
}

/// Starts an audit for every pending member that has none, then saves.
pub fn begin_audits(app_data: &Path, batch: &mut Batch, root: &Path) -> Result<(), ApiError> {
    let actor = batch
        .actor
        .clone()
        .ok_or_else(|| ApiError::conflict("missing cleanup actor"))?;
    let pending: Vec<_> = batch.pending().collect();
    for index in pending {
        let id = batch.members[index].id.clone();
        if let Some(audit) = batch.audits.get(&id) {
            if !audit.matches(&id, &actor) {
                return Err(ApiError::conflict(
                    "cleanup audit does not match frozen member",
                ));
            }
        } else {
            let audit =
                lucidos_gateway_base::cleanup_audit::Audit::begin(app_data, &id, actor.clone())
                    .map_err(|e| ApiError::conflict(e.to_string()))?;
            batch.audits.insert(id, audit);
        }
    }
    save(batch, root).map_err(|e| ApiError::conflict(e.to_string()))
}

/// Records member `index` as deleted, or skipped with the error, and saves.
pub fn record(
    batch: &mut Batch,
    root: &Path,
    index: usize,
    outcome: Result<(), String>,
) -> Result<(), ApiError> {
    batch.results.push(MemberResult {
        id: batch.members[index].id.clone(),
        status: if outcome.is_ok() {
            "deleted"
        } else {
            "skipped"
        }
        .into(),
        detail: outcome.err(),
    });
    save(batch, root).map_err(|e| ApiError::conflict(e.to_string()))
}

/// Records member `index` as skipped because Trash recovery canceled it.
pub fn record_recovered(batch: &mut Batch, root: &Path, index: usize) -> Result<(), ApiError> {
    let result = recovered_result(&batch.members[index].id);
    batch.results.push(result);
    save(batch, root).map_err(|e| ApiError::conflict(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_state::StorageFixture;
    use axum::response::IntoResponse;
    use lucidos_gateway_base::operation_lock::OperationLocks;
    #[tokio::test]
    async fn staging_rotation_persists_history_only_after_successful_observation() {
        for database_only in [false, true] {
            for allowed in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let fixture = StorageFixture::new(temp.path());
                let parent = fixture.app_data.join("deleted");
                let (root, old) = if database_only {
                    let (mut entry, root) =
                        crate::trash::DatabaseEntry::prepare(&parent, "lucidos_scratch").unwrap();
                    std::fs::write(root.join("database.dump"), "recovery").unwrap();
                    entry.dump_ready = true;
                    entry.phase = crate::trash::Phase::Completed;
                    entry.save(&root).unwrap();
                    entry.begin_restore(&root).unwrap();
                    (root, entry.restore_operation.unwrap())
                } else {
                    let source = temp.path().join("source");
                    std::fs::create_dir(&source).unwrap();
                    let mut ws =
                        Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
                    ws.dir = source.to_string_lossy().into_owned();
                    let (mut entry, root) =
                        crate::trash::Entry::prepare(&parent, &ws, source, |dump| {
                            std::fs::write(dump, "recovery")?;
                            Ok(())
                        })
                        .unwrap();
                    entry.move_folder(&root).unwrap();
                    entry.phase = crate::trash::Phase::Completed;
                    entry.save(&root).unwrap();
                    entry.begin_recovery(&root).unwrap();
                    (root, entry.recovery.unwrap().operation)
                };
                let id = root.file_name().unwrap().to_str().unwrap();
                let expected_old = old.clone();
                let locks = OperationLocks::default();
                let operation = locks
                    .lock(restore_key(&fixture.app_data, id).unwrap())
                    .await;
                let result = rotate_restore(
                    &fixture.app_data,
                    id,
                    &operation,
                    move |target, old, new| {
                        assert_eq!(target, "lucidos_scratch");
                        assert_eq!(old, expected_old);
                        assert_ne!(old, new);
                        if allowed {
                            Ok(())
                        } else {
                            Err("catalog unavailable or occupied".into())
                        }
                    },
                );
                assert_eq!(result.is_ok(), allowed);
                let (operation, history) = if database_only {
                    let (entry, _) = crate::trash::DatabaseEntry::load(&parent, id).unwrap();
                    (entry.restore_operation.unwrap(), entry.abandoned_staging)
                } else {
                    let (entry, _) = crate::trash::Entry::load(&parent, id).unwrap();
                    let recovery = entry.recovery.unwrap();
                    (recovery.operation, recovery.abandoned_staging)
                };
                assert_eq!(operation == old, !allowed);
                assert_eq!(
                    history,
                    if allowed {
                        vec![format!("lucidos_restore_{old}")]
                    } else {
                        vec![]
                    }
                );
                assert_eq!(
                    std::fs::read_to_string(root.join("database.dump")).unwrap(),
                    "recovery"
                );
                let listing = crate::trash::list(&fixture.app_data).unwrap();
                assert_eq!(
                    listing[0]
                        .warning
                        .as_ref()
                        .is_some_and(|w| w.contains(&old)),
                    allowed
                );
            }
        }
    }

    #[tokio::test]
    async fn database_execution_persists_recovery_before_every_external_step() {
        for failure in 0..=5 {
            let temp = tempfile::tempdir().unwrap();
            let parent = temp.path().join("deleted");
            let audit = lucidos_gateway_base::cleanup_audit::Audit::begin(
                temp.path(),
                "database:lucidos_Legacy-name",
                lucidos_gateway_base::cleanup_audit::Actor::Device {
                    device_id: "test-device".into(),
                },
            )
            .unwrap();
            let mut calls = 0;
            let result =
                execute_database_cleanup(&parent, "lucidos_Legacy-name", Some(&audit), |step| {
                    let index = calls;
                    calls += 1;
                    let result = (|| -> Result<(), BoxError> {
                        if index > 0 {
                            let root = std::fs::read_dir(&parent)?.next().unwrap()?.path();
                            let (entry, _) = crate::trash::DatabaseEntry::load(
                                &parent,
                                root.file_name().unwrap().to_str().unwrap(),
                            )?;
                            assert_eq!(entry.database, "lucidos_Legacy-name");
                            assert_eq!(
                                serde_json::to_value(entry.audit.as_ref().unwrap())?,
                                serde_json::to_value(&audit)?
                            );
                            assert_eq!(
                                std::fs::read_dir(temp.path().join("cleanup-events"))?.count(),
                                1
                            );
                            if matches!(step, DatabaseDeleteStep::Mark(_)) {
                                assert!(entry.dump_ready);
                                assert_eq!(entry.phase, crate::trash::Phase::Moved);
                                assert_eq!(entry.drop_started, Some(false));
                            }
                            if matches!(step, DatabaseDeleteStep::Drop) {
                                assert!(entry.dump_ready);
                                assert_eq!(entry.drop_started, Some(true));
                            }
                        }
                        if index == failure {
                            return Err("injected failure".into());
                        }
                        if let DatabaseDeleteStep::Dump(path) = step {
                            std::fs::write(path, b"durable recovery")?;
                        }
                        Ok(())
                    })();
                    std::future::ready(result)
                })
                .await;
            assert_eq!(result.is_ok(), failure == 5);
            assert_eq!(calls, (failure + 1).min(5));
            if failure == 0 {
                assert!(!parent.exists());
                continue;
            }
            let root = std::fs::read_dir(&parent)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let (entry, _) = crate::trash::DatabaseEntry::load(
                &parent,
                root.file_name().unwrap().to_str().unwrap(),
            )
            .unwrap();
            assert_eq!(entry.drop_started, Some(failure >= 4));
            assert_eq!(entry.phase == crate::trash::Phase::Completed, failure == 5);
            assert_eq!(
                std::fs::read_dir(temp.path().join("cleanup-events"))
                    .unwrap()
                    .count(),
                if failure == 5 { 2 } else { 1 }
            );
            assert_eq!(entry.can_cancel_without_database(), failure < 4);
        }
    }

    #[tokio::test]
    async fn database_restore_cancels_before_drop_without_cluster_access() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = StorageFixture::new(temp.path());
        let parent = fixture.app_data.join("deleted");
        let (mut entry, root) =
            crate::trash::DatabaseEntry::prepare(&parent, "lucidos_orphan").unwrap();
        entry.phase = crate::trash::Phase::Moved;
        entry.save(&root).unwrap();
        let id = root.file_name().unwrap().to_str().unwrap();
        let locks = OperationLocks::default();
        let operation = locks.lock(OperationKey::database("lucidos_orphan")).await;
        fixture
            .storage
            .restore_database(&fixture.context(), &[], &operation, id)
            .unwrap();
        let (restored, _) = crate::trash::DatabaseEntry::load(&parent, id).unwrap();
        assert_eq!(restored.phase, crate::trash::Phase::Restored);
        assert!(restored.restore_operation.is_none());
        assert!(!restored.dump_ready);
    }

    #[test]
    fn legacy_database_intent_does_not_claim_drop_was_never_attempted() {
        let temp = tempfile::tempdir().unwrap();
        let (mut entry, _) =
            crate::trash::DatabaseEntry::prepare(temp.path(), "lucidos_orphan").unwrap();
        entry.phase = crate::trash::Phase::Moved;
        let mut json = serde_json::to_value(entry).unwrap();
        json.as_object_mut().unwrap().remove("drop_started");
        let legacy: crate::trash::DatabaseEntry = serde_json::from_value(json).unwrap();
        assert_eq!(legacy.drop_started, None);
        assert!(!legacy.can_cancel_without_database());
    }

    #[test]
    fn freeze_database_selection_needs_no_folder_or_running_observation() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = StorageFixture::new(temp.path());
        let mut report = crate::cleanup::Review {
            scanned_at: Some(chrono::Utc::now()),
            registered_databases: Some(Default::default()),
            ..Default::default()
        };
        crate::cleanup::merge_databases(
            &mut report,
            vec![crate::cleanup::DatabaseObservation {
                name: "lucidos_Legacy-name".into(),
                bytes: 4096,
                last_event: None,
                warning: None,
            }],
        );
        let row = &report.rows[0];
        assert!(row.running.is_none());
        let selection = Selection {
            id: row.id.clone(),
            fingerprint: row.fingerprint.clone().unwrap(),
        };
        fixture.storage.cleanup_review.lock().unwrap().report = report;
        let batch = fixture
            .storage
            .freeze_cleanup(&fixture.context(), vec![selection])
            .unwrap();
        assert!(
            matches!(&batch.members[0].resource, FrozenResource::Database { database } if database == "lucidos_Legacy-name")
        );
        assert!(batch.members[0].retained_branches.is_empty());
    }

    #[test]
    fn freeze_folder_selection_uses_gateway_path_and_preserves_legacy_batches() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = StorageFixture::new(temp.path());
        let anchor = temp.path().join("anchor");
        let folder = temp.path().join("unregistered");
        for path in [&anchor, &folder] {
            std::fs::create_dir_all(path.join("data")).unwrap();
            std::fs::create_dir_all(path.join(".lucidos")).unwrap();
        }
        let mut ws = Workspace::gateway_provisioned("anchor".into(), "Anchor".into(), 9100);
        ws.dir = anchor.to_str().unwrap().into();
        let report = crate::cleanup::scan(vec![ws], &fixture.app_data, Ok(vec![]));
        let row = report
            .rows
            .iter()
            .find(|row| row.workspace.is_none())
            .unwrap();
        let selection = Selection {
            id: row.id.clone(),
            fingerprint: row.fingerprint.clone().unwrap(),
        };
        fixture.storage.cleanup_review.lock().unwrap().report = report;
        let batch = fixture
            .storage
            .freeze_cleanup(&fixture.context(), vec![selection])
            .unwrap();
        match &batch.members[0].resource {
            FrozenResource::Folder { directory } => assert_eq!(
                directory.canonicalize().unwrap(),
                folder.canonicalize().unwrap()
            ),
            _ => panic!("folder selection fabricated a registration"),
        }
        let legacy = serde_json::json!({
            "id": "anchor", "fingerprint": "old",
            "workspace": Workspace::gateway_provisioned("anchor".into(), "Anchor".into(), 9100)
        });
        let parsed: FrozenMember = serde_json::from_value(legacy).unwrap();
        assert!(matches!(parsed.resource, FrozenResource::Registered { .. }));
    }

    #[tokio::test]
    async fn folder_execution_and_restore_never_register_or_call_postgres() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = StorageFixture::new(temp.path());
        let folder = temp.path().join("unregistered");
        std::fs::create_dir_all(folder.join(".lucidos")).unwrap();
        std::fs::write(folder.join("retained"), "unique content").unwrap();
        let fingerprint = crate::cleanup::folder_fingerprint(
            &folder,
            false,
            crate::cleanup::allocated_bytes(&folder).unwrap(),
        )
        .unwrap();
        delete_frozen_folder(&fixture.context(), &[], &folder, &fingerprint, None)
            .await
            .unwrap();
        assert!(!folder.exists());
        let listing = crate::trash::list(&fixture.app_data).unwrap();
        assert_eq!(listing.len(), 1);
        assert!(listing[0].restore_available);
        let locks = OperationLocks::default();
        let key = OperationKey::resource(&crate::cleanup::folder_id(&folder));
        let operation = locks.lock(key).await;
        restore_folder(&fixture.context(), &[], &operation, &listing[0].id, &folder).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join("retained")).unwrap(),
            "unique content"
        );
        assert!(fixture.registry.lock().unwrap().workspaces.is_empty());
    }

    #[tokio::test]
    async fn changed_running_and_peer_owned_folders_survive() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = StorageFixture::new(temp.path());
        let folder = temp.path().join("unregistered");
        std::fs::create_dir_all(folder.join(".lucidos")).unwrap();
        let fingerprint = crate::cleanup::folder_fingerprint(
            &folder,
            false,
            crate::cleanup::allocated_bytes(&folder).unwrap(),
        )
        .unwrap();
        std::fs::write(folder.join("new-work"), "retained").unwrap();
        assert!(
            delete_frozen_folder(&fixture.context(), &[], &folder, &fingerprint, None)
                .await
                .is_err()
        );
        let lock =
            lucidos_owner_lock::OwnerLock::acquire(&lucidos_owner_lock::engine::lock_path(&folder))
                .unwrap();
        assert!(
            delete_frozen_folder(&fixture.context(), &[], &folder, &fingerprint, None)
                .await
                .is_err()
        );
        drop(lock);
        let missing = temp.path().join("missing-peer.json");
        assert!(
            delete_frozen_folder(&fixture.context(), &[missing], &folder, &fingerprint, None)
                .await
                .is_err()
        );
        assert!(folder.join("new-work").exists());
        assert!(!fixture.app_data.join("deleted").exists());
    }

    #[tokio::test]
    async fn workspace_delete_rejects_invalid_selections_before_observing_workspaces() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = StorageFixture::new(temp.path());
        fixture
            .registry
            .lock()
            .unwrap()
            .workspaces
            .push(Workspace::gateway_provisioned(
                "sample".into(),
                "Sample".into(),
                9100,
            ));

        for (ids, expected) in [
            (vec![], axum::http::StatusCode::BAD_REQUEST),
            (
                vec!["sample", "sample"],
                axum::http::StatusCode::BAD_REQUEST,
            ),
            (vec!["sample", "missing"], axum::http::StatusCode::CONFLICT),
        ] {
            let error = fixture
                .storage
                .freeze_workspace_deletion(
                    &fixture.context(),
                    &[],
                    ids.into_iter().map(str::to_owned).collect(),
                )
                .await
                .err()
                .unwrap();
            assert_eq!(error.into_response().status(), expected);
        }
        assert!(!fixture.app_data.join("cleanup-batches").exists());
    }

    #[test]
    fn confirmation_names_retained_branches_in_stable_order() {
        assert_eq!(
            confirmation_phrase(2, ["z", "a", "z"].into_iter()),
            "Delete 2 workspaces; keep branches: a, z"
        );
        assert_eq!(
            confirmation_phrase(1, std::iter::empty()),
            "Delete 1 workspaces"
        );
    }

    #[test]
    fn unknown_resources_require_individual_named_confirmation() {
        for resource in [
            FrozenResource::Folder {
                directory: PathBuf::from("/sample/folder"),
            },
            FrozenResource::Database {
                database: "lucidos_sample".into(),
            },
        ] {
            let members = vec![
                FrozenMember {
                    id: "first".into(),
                    fingerprint: "observed".into(),
                    resource,
                    retained_branches: vec![],
                },
                FrozenMember {
                    id: "second".into(),
                    fingerprint: "observed".into(),
                    resource: FrozenResource::Folder {
                        directory: PathBuf::from("/sample/second"),
                    },
                    retained_branches: vec![],
                },
            ];
            assert!(batch_confirmation_phrase(&members).is_err());
            let phrase = batch_confirmation_phrase(&members[..1]).unwrap();
            assert!(phrase == "Delete /sample/folder" || phrase == "Delete lucidos_sample");
        }
    }

    #[test]
    fn registered_protected_workspaces_require_named_confirmation() {
        for origin in [
            lucidos_gateway_base::registry::WorkspaceOrigin::User,
            lucidos_gateway_base::registry::WorkspaceOrigin::Unknown,
        ] {
            let mut workspace =
                Workspace::gateway_provisioned("sample".into(), "My workspace".into(), 9100);
            workspace.cleanup.origin = origin;
            let member = FrozenMember {
                id: workspace.id.clone(),
                fingerprint: "observed".into(),
                resource: FrozenResource::registered(workspace),
                retained_branches: vec!["saved".into()],
            };
            let mut members = vec![member];
            assert_eq!(
                batch_confirmation_phrase(&members).unwrap(),
                "Delete My workspace; keep branches: saved"
            );
            let other =
                Workspace::gateway_provisioned("other".into(), "Another workspace".into(), 9101);
            members.push(FrozenMember {
                id: other.id.clone(),
                fingerprint: "observed".into(),
                resource: FrozenResource::registered(other),
                retained_branches: vec![],
            });
            assert_eq!(
                batch_confirmation_phrase(&members).unwrap(),
                "Delete 2 workspaces: My workspace, Another workspace; keep branches: saved"
            );
            members.push(FrozenMember {
                id: "folder".into(),
                fingerprint: "observed".into(),
                resource: FrozenResource::Folder {
                    directory: PathBuf::from("folder"),
                },
                retained_branches: vec![],
            });
            assert!(batch_confirmation_phrase(&members).is_err());
        }
    }

    #[tokio::test]
    async fn changed_frozen_branch_names_are_refused_before_database_access() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = StorageFixture::new(temp.path());
        let mut ws = Workspace::gateway_provisioned("scratch".into(), "Scratch".into(), 9100);
        ws.dir = temp.path().to_str().unwrap().into();
        let error = fixture
            .storage
            .current_fingerprint(&fixture.context(), &[], &ws, vec!["previous-branch".into()])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("branches changed"));
    }

    #[test]
    fn batch_paths_cannot_escape_storage() {
        for id in ["../batch-test", "batch-../x", "/batch-x", "batch-x.json"] {
            assert!(batch_root(Path::new("/tmp/example"), id).is_err());
        }
    }
}
