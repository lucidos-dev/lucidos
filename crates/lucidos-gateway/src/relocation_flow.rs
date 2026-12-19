//! Workspace relocation orchestration: the operation and publication locks,
//! the recovery check and the badge notices around the storage moves in
//! `workspace_relocation`.

use crate::server::GatewayState;
use crate::stack::ProcessEngines;
use lucidos_gateway_base::error::ApiError;
use lucidos_gateway_base::operation_lock::OperationGuard;
use lucidos_gateway_base::registry::Workspace;
use lucidos_gateway_base::BoxError;
use lucidos_gateway_storage::cleanup_actions::ResourcePublicationLock;
use lucidos_gateway_storage::storage_state::StorageContext;
use lucidos_gateway_storage::workspace_relocation::{self as relocation, RelocationOutcome};
use std::path::{Path, PathBuf};

impl GatewayState {
    pub(crate) fn storage_context(&self) -> StorageContext<'_> {
        StorageContext {
            app_data: self.app_data(),
            gateway_id: self.gateway_id(),
            registry: self.registry_mutex(),
            engines: &ProcessEngines,
        }
    }

    pub(crate) fn relocation_candidates(&self) -> Vec<Workspace> {
        relocation::candidates(&self.registry_mutex().lock().unwrap(), self.app_data())
    }

    pub(crate) fn relocation_skip(&self, ws: &Workspace) -> Option<String> {
        self.storage().relocation_skip(self.app_data(), ws)
    }

    async fn start_cluster_for_relocation(&self) {
        self.storage()
            .start_cluster_for_relocation(self.app_data())
            .await;
    }

    /// The boot replay. Nothing else runs yet, so each lock is uncontended.
    pub(crate) async fn relocate_legacy_workspaces(&self) {
        let workspaces = self.relocation_candidates();
        if workspaces.is_empty() {
            return;
        }
        self.start_cluster_for_relocation().await;
        let peers = self.storage_peer_paths();
        for ws in workspaces {
            let operation = self.workspace_operation(&ws.id).await;
            let result = match &peers {
                Ok(peers) => self.relocate_workspace(&operation, &ws, peers),
                Err(error) => Err(format!("could not verify peer registrations: {error}").into()),
            };
            if let Err(error) = result {
                self.record_relocation_skip(&ws, &error);
            }
        }
    }

    /// The guarded section of a move. `operation` holds `ws`'s lock.
    pub(crate) fn relocate_workspace(
        &self,
        operation: &OperationGuard,
        ws: &Workspace,
        peers: &[PathBuf],
    ) -> Result<RelocationOutcome, BoxError> {
        let _publication = ResourcePublicationLock::acquire(&self.storage().snapshot_home)?;
        if self.recovery_blocks_workspace(&ws.id) {
            return Err("workspace has unfinished Trash or snapshot recovery".into());
        }
        let outcome = self
            .storage()
            .relocate(&self.storage_context(), operation, ws, peers)?;
        if outcome == RelocationOutcome::Finished {
            self.badge_events().notify_local();
        }
        Ok(outcome)
    }

    /// Runs a move and records a skip. Every outcome notifies before this
    /// returns, so a dropped waiter still updates the badge.
    pub(crate) fn retry_relocation(
        &self,
        operation: &OperationGuard,
        ws: &Workspace,
    ) -> Result<(), BoxError> {
        let result = self
            .storage_peer_paths()
            .and_then(|peers| self.relocate_workspace(operation, ws, &peers));
        if let Err(error) = &result {
            self.record_relocation_skip(ws, error);
        }
        result.map(drop)
    }

    fn record_relocation_skip(&self, ws: &Workspace, error: &BoxError) {
        self.storage()
            .record_relocation_skip(self.app_data(), ws, error);
        self.badge_events().notify_local();
    }

    /// Move a legacy workspace whose engine was told to stop, once that engine
    /// lets go. Returns the registry entry to start from: the moved one, or
    /// `ws` unchanged.
    pub(crate) async fn relocate_once_stopped(
        &self,
        operation: &OperationGuard,
        ws: Workspace,
        dir: &Path,
    ) -> Workspace {
        let legacy = self.registry_mutex().lock().unwrap().get(&ws.id).cloned();
        let Some(legacy) =
            legacy.filter(|entry| relocation::needs_relocation(self.app_data(), entry))
        else {
            return ws;
        };
        crate::stack::wait_for_engine_exit(dir).await;
        self.start_cluster_for_relocation().await;
        let state = self.clone();
        let worker = operation.share();
        match tokio::task::spawn_blocking(move || state.retry_relocation(&worker, &legacy)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return ws,
            Err(error) => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] '{}' relocation worker failed: {error}",
                    ws.id
                );
                return ws;
            }
        }
        let moved = self.registry_mutex().lock().unwrap().get(&ws.id).cloned();
        moved.unwrap_or(ws)
    }

    /// Run a stopped workspace's move again. A running one moves on its
    /// next restart instead.
    pub(crate) async fn retry_workspace_relocation(&self, id: &str) -> Result<(), ApiError> {
        let operation = self.workspace_operation(id).await;
        if self.hand_over_scheduled(id) || self.has_stack(id).await {
            return Err(ApiError::conflict(
                "This workspace is running. It moves on its next restart.",
            ));
        }
        let ws = self
            .registry_mutex()
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .filter(|ws| relocation::needs_relocation(self.app_data(), ws))
            .ok_or_else(|| ApiError::conflict("This workspace is not awaiting relocation."))?;
        self.start_cluster_for_relocation().await;
        let state = self.clone();
        tokio::task::spawn_blocking(move || state.retry_relocation(&operation, &ws))
            .await
            .map_err(|_| ApiError::internal("Workspace relocation did not finish."))?
            .map_err(|e| ApiError::conflict(e.to_string()))
    }

    /// Starts a legacy workspace's move before its engine starts, under the
    /// caller's lock. A skip is logged and reported; the start goes ahead in
    /// place. `None` means the worker failed and the start must not proceed.
    pub(crate) async fn relocate_before_start(
        &self,
        id: &str,
        operation: OperationGuard,
    ) -> Option<OperationGuard> {
        let ws = self.registry_mutex().lock().unwrap().get(id).cloned();
        let Some(ws) = ws.filter(|ws| {
            lucidos_gateway_storage::workspace_storage::legacy_relative_dir(ws).is_some()
        }) else {
            return Some(operation);
        };
        self.start_cluster_for_relocation().await;
        let state = self.clone();
        match tokio::task::spawn_blocking(move || {
            let _ = state.retry_relocation(&operation, &ws);
            operation
        })
        .await
        {
            Ok(operation) => Some(operation),
            Err(error) => {
                lucidos_gateway_base::log_legacy!(
                    "[Gateway] '{id}' relocation worker failed: {error}"
                );
                None
            }
        }
    }
}
