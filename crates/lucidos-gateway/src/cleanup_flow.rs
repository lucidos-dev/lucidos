//! Cleanup orchestration: the batch, operation and publication locks and the
//! engine lifecycle around the storage data operations in `cleanup_actions`.

use crate::server::GatewayState;
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_base::operation_lock::{BatchKey, OperationKey};
use lucidos_gateway_base::BoxError;
use lucidos_gateway_storage::cleanup_actions::{
    self as actions, Batch, FrozenResource, ResourcePublicationLock, Selection,
    WorkspaceDeletionBatch,
};
use lucidos_gateway_storage::postgres;
use std::path::Path;

impl GatewayState {
    pub(crate) fn resource_publication_lock(&self) -> Result<ResourcePublicationLock, ApiError> {
        ResourcePublicationLock::acquire(&self.storage().snapshot_home).map_err(|e| {
            ApiError::conflict(format!(
                "workspace resources are busy or unavailable; retry: {e}"
            ))
        })
    }

    pub(crate) async fn reconcile_cleanup_entry<F, Fut>(
        &self,
        entry: &mut lucidos_gateway_storage::trash::Entry,
        journal_root: &Path,
        resource: &FrozenResource,
        database_exists: &mut F,
    ) -> Result<(), BoxError>
    where
        F: FnMut(String) -> Fut,
        Fut: std::future::Future<Output = Result<bool, BoxError>>,
    {
        let workspace = match resource {
            FrozenResource::Registered { workspace } => {
                if entry
                    .workspace
                    .as_ref()
                    .map(serde_json::to_value)
                    .transpose()?
                    != Some(serde_json::to_value(workspace)?)
                    || entry.original_dir != workspace.resolve_dir(self.app_data())
                {
                    return Err::<(), BoxError>("cleanup journal resource mismatch".into());
                }
                Some(workspace)
            }
            FrozenResource::Folder { directory }
                if entry.workspace.is_none() && entry.original_dir == *directory =>
            {
                None
            }
            _ => return Err("cleanup journal resource mismatch".into()),
        };
        let others = {
            let registry = self.registry_mutex().lock().unwrap();
            if let Some(ws) = workspace {
                if let Some(current) = registry.get(&ws.id) {
                    if serde_json::to_value(current)? != serde_json::to_value(ws)? {
                        return Err("workspace registration changed".into());
                    }
                }
            }
            registry
                .workspaces
                .iter()
                .filter(|ws| workspace.is_none_or(|original| ws.id != original.id))
                .cloned()
                .collect::<Vec<_>>()
        };
        let resources = lucidos_gateway_storage::cleanup::registered_resources(
            &others,
            self.app_data(),
            &self.storage_peer_paths()?,
        )?;
        resources.require_unowned_destination(&entry.original_dir)?;
        let mut recorded = postgres::RecordedDatabase::Unrecorded;
        if let Some(ws) = workspace {
            let folder = entry.removal_location(journal_root)?;
            recorded = self.require_resumable_removal(ws, entry, &folder).await?;
        }
        entry.reconcile_moved(journal_root)?;
        let _owner = lucidos_owner_lock::OwnerLock::try_acquire(
            &lucidos_owner_lock::engine::lock_path(&journal_root.join("workspace")),
        )?
        .ok_or("moved workspace engine is running")?;
        if let Some(ws) = workspace {
            let database = postgres::database_name(&ws.id)?;
            resources.require_unowned_database(&database)?;
            // A recorded answer came with its cluster. Asking again could reach
            // another Docker.
            let exists = match recorded {
                postgres::RecordedDatabase::Here => true,
                postgres::RecordedDatabase::Missing => false,
                _ => database_exists(database).await?,
            };
            if exists {
                return Err("database still exists; explicit Trash recovery required".into());
            }
            self.trash_snapshots(&ws.id, journal_root)?;
        }
        entry.phase = lucidos_gateway_storage::trash::Phase::DatabaseDropped;
        entry.save(journal_root)?;
        entry.prune_worktrees(journal_root)?;
        if let Some(ws) = workspace {
            let mut registry = self.registry_mutex().lock().unwrap();
            if registry.contains(&ws.id) {
                let mut updated = registry.clone();
                updated.remove(&ws.id)?;
                updated.save(&self.storage().registry_path)?;
                *registry = updated;
            }
            self.forget_workspace_order(&ws.id);
        }
        entry.phase = lucidos_gateway_storage::trash::Phase::Completed;
        entry.save(journal_root)?;
        if let Some(ws) = workspace {
            self.clear_runtime_state(&ws.id);
            self.clear_stop(&ws.id);
        }
        Ok(())
    }

    pub(crate) async fn rotate_trash_restore(&self, id: &str) -> Result<(), ApiError> {
        let failure = |e: BoxError| ApiError::conflict(e.to_string());
        let key = actions::restore_key(self.app_data(), id).map_err(failure)?;
        let operation = self.operation(key).await;
        let _publication = self.resource_publication_lock()?;
        let backend = self.storage().pg_backend.clone();
        let app_data = self.app_data().clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            actions::rotate_restore(&app_data, &id, &operation, |target, old, new| {
                postgres::cleanup_rotate_restore(&backend, &app_data, target, old, new)
            })
        })
        .await
        .map_err(|e| ApiError::conflict(e.to_string()))?
        .map_err(failure)
    }

    pub(crate) async fn restore_database_trash(&self, id: &str) -> Result<(), ApiError> {
        let failure = |e: BoxError| ApiError::conflict(e.to_string());
        let parent = self.app_data().join("deleted");
        let (entry, _) =
            lucidos_gateway_storage::trash::DatabaseEntry::load(&parent, id).map_err(failure)?;
        let operation = self
            .operation(OperationKey::database(&entry.database))
            .await;
        let _publication = self.resource_publication_lock()?;
        let peers = self
            .storage_peer_paths()
            .map_err(|e| ApiError::conflict(e.to_string()))?;
        let state = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            state
                .storage()
                .restore_database(&state.storage_context(), &peers, &operation, &id)
        })
        .await
        .map_err(|e| ApiError::conflict(e.to_string()))?
        .map_err(failure)
    }

    pub(crate) async fn restore_folder_trash(
        &self,
        id: &str,
        directory: &Path,
    ) -> Result<(), ApiError> {
        let key = OperationKey::resource(&lucidos_gateway_storage::cleanup::folder_id(directory));
        let operation = self.operation(key).await;
        let _publication = self.resource_publication_lock()?;
        let peers = self
            .storage_peer_paths()
            .map_err(|e| ApiError::conflict(e.to_string()))?;
        let state = self.clone();
        let (id, directory) = (id.to_owned(), directory.to_owned());
        tokio::task::spawn_blocking(move || {
            actions::restore_folder(
                &state.storage_context(),
                &peers,
                &operation,
                &id,
                &directory,
            )
        })
        .await
        .map_err(|e| ApiError::conflict(e.to_string()))?
        .map_err(|e| ApiError::conflict(e.to_string()))
    }

    pub(crate) fn freeze_cleanup(&self, members: Vec<Selection>) -> Result<Batch, ApiError> {
        self.storage()
            .freeze_cleanup(&self.storage_context(), members)
    }

    pub(crate) async fn freeze_workspace_deletion(
        &self,
        ids: Vec<String>,
    ) -> Result<WorkspaceDeletionBatch, ApiError> {
        let peers = self
            .storage_peer_paths()
            .map_err(|e| ApiError::conflict(e.to_string()))?;
        self.storage()
            .freeze_workspace_deletion(&self.storage_context(), &peers, ids)
            .await
    }

    pub(crate) async fn confirm_cleanup(
        &self,
        id: &str,
        phrase: &str,
        device_id: &str,
    ) -> Result<Batch, ApiError> {
        self.confirm_cleanup_with_observation(id, phrase, device_id, |database| {
            self.storage().database_exists(self.app_data(), database)
        })
        .await
    }

    pub(crate) async fn confirm_cleanup_with_observation<F, Fut>(
        &self,
        id: &str,
        phrase: &str,
        device_id: &str,
        mut database_exists: F,
    ) -> Result<Batch, ApiError>
    where
        F: FnMut(String) -> Fut,
        Fut: std::future::Future<Output = Result<bool, BoxError>>,
    {
        let conflict = |e: BoxError| ApiError::conflict(e.to_string());
        let _review = self.cleanup_review_mutation();
        let _batch_lock = self.batch_operation(BatchKey::cleanup(id)).await;
        let (mut batch, root) = actions::load_batch(self.app_data(), id, phrase, device_id)?;
        let _publication = self.resource_publication_lock()?;
        let registries = self.peer_registries().map_err(conflict)?;
        let peers = registries.present.clone();
        let all_peers = registries.require_all().map_err(|e| e.to_string());
        actions::begin_audits(self.app_data(), &mut batch, &root)?;
        lucidos_gateway_storage::trash::list(self.app_data()).map_err(conflict)?;
        let context = self.storage_context();
        let deleted = self.app_data().join("deleted");
        let pending: Vec<_> = batch.pending().collect();
        for index in pending {
            let member = &batch.members[index];
            let _operation = self.workspace_operation(&member.id).await;
            let audit = batch
                .audits
                .get(&member.id)
                .ok_or_else(|| ApiError::conflict("missing cleanup audit"))?
                .clone();
            if audit.is_completed(self.app_data()).map_err(conflict)? {
                actions::record(&mut batch, &root, index, Ok(()))?;
                continue;
            }
            if let Some((mut entry, journal_root)) =
                lucidos_gateway_storage::trash::Entry::find_audit(&deleted, &audit)
                    .map_err(conflict)?
            {
                if entry.phase == lucidos_gateway_storage::trash::Phase::Restored {
                    actions::record_recovered(&mut batch, &root, index)?;
                    continue;
                }
                self.reconcile_cleanup_entry(
                    &mut entry,
                    &journal_root,
                    &member.resource,
                    &mut database_exists,
                )
                .await
                .map_err(|e| {
                    ApiError::conflict(format!("cleanup interrupted; result remains pending: {e}"))
                })?;
                actions::record(&mut batch, &root, index, Ok(()))?;
                continue;
            }
            if let FrozenResource::Database { database } = &member.resource {
                if let Some((mut entry, journal_root)) =
                    lucidos_gateway_storage::trash::DatabaseEntry::find_audit(&deleted, &audit)
                        .map_err(conflict)?
                {
                    if entry.database != *database {
                        return Err(ApiError::conflict("cleanup journal resource mismatch"));
                    }
                    if entry.phase == lucidos_gateway_storage::trash::Phase::Restored {
                        actions::record_recovered(&mut batch, &root, index)?;
                        continue;
                    }
                    let peers = all_peers.as_ref().map_err(ApiError::conflict)?;
                    actions::database_ownership(&context, peers, database).map_err(conflict)?;
                    let exists = database_exists(database.clone()).await.map_err(conflict)?;
                    entry
                        .finish_dropped(&journal_root, !exists)
                        .map_err(conflict)?;
                    actions::record(&mut batch, &root, index, Ok(()))?;
                    continue;
                }
            }
            let outcome = match (&member.resource, &all_peers) {
                (
                    FrozenResource::Folder { .. } | FrozenResource::Database { .. },
                    Err(unknown_peer),
                ) => Err(unknown_peer.clone()),
                (FrozenResource::Folder { directory }, Ok(peers)) => actions::delete_frozen_folder(
                    &context,
                    peers,
                    directory,
                    &member.fingerprint,
                    Some(audit.clone()),
                )
                .await
                .map_err(|e| e.to_string()),
                (FrozenResource::Database { database }, Ok(peers)) => self
                    .storage()
                    .delete_frozen_database(&context, peers, database, &member.fingerprint, &audit)
                    .await
                    .map_err(|e| e.to_string()),
                (FrozenResource::Registered { workspace }, _) => {
                    let ws = self
                        .registry_mutex()
                        .lock()
                        .unwrap()
                        .get(&member.id)
                        .cloned();
                    match ws {
                        None => Err("workspace is no longer registered".to_owned()),
                        Some(ws)
                            if serde_json::to_value(&ws).ok()
                                != serde_json::to_value(workspace).ok() =>
                        {
                            Err("workspace registration changed; skipped".into())
                        }
                        Some(ws) => match self
                            .storage()
                            .current_fingerprint(
                                &context,
                                &peers,
                                &ws,
                                member.retained_branches.clone(),
                            )
                            .await
                        {
                            Ok(current) if current == member.fingerprint => self
                                .delete_confirmed_workspace(&ws, &audit)
                                .await
                                .map_err(|e| e.to_string()),
                            Ok(_) => Err("workspace changed since selection; skipped".into()),
                            Err(e) => Err(format!("skipped: {e}")),
                        },
                    }
                }
            };
            if let Err(error) = &outcome {
                if lucidos_gateway_storage::trash::DatabaseEntry::find_audit(&deleted, &audit)
                    .map_err(conflict)?
                    .is_some()
                    || lucidos_gateway_storage::trash::Entry::find_audit(&deleted, &audit)
                        .map_err(conflict)?
                        .is_some()
                {
                    return Err(ApiError::conflict(format!(
                        "cleanup interrupted; result remains pending: {error}"
                    )));
                }
            }
            if outcome.is_ok() {
                audit.completed(self.app_data()).map_err(conflict)?;
            }
            actions::record(&mut batch, &root, index, outcome)?;
        }
        Ok(batch)
    }
}

#[cfg(test)]
#[path = "cleanup_flow_wiring_tests.rs"]
pub(crate) mod wiring_tests;
