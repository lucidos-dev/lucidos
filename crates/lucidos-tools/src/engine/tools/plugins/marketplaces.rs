use std::path::Path;

use crate::core::keep_before_change::{keep_before_change, KeptBefore, UpcomingChange};
use crate::core::pinned_path::PinnedPath;
use crate::core::plugin_marketplaces::{
    add_marketplace, load_registry, remove_marketplace, save_registry, MARKETPLACES_DATA_PATH,
};
use crate::core::{ArtifactManager, DATA_DIR};
use crate::engine::event_bus::{BusEvent, EventBusEmitter, SystemEvent};
use crate::engine::git_ops::WorkspaceRepoLock;
use crate::engine::thread_events::MessageOrigin;
use crate::engine::LucidosEngine;

pub(crate) use crate::engine::ports::tools::{
    MarketplaceRegistration, MarketplaceRemoval, MarketplaceWriteError,
};

async fn announce(bus: &dyn EventBusEmitter, event: BusEvent, ctx: &str) {
    if let Err(e) = bus.emit(event).await {
        log_legacy!("[EventBus] {} emit failed: {}", ctx, e);
    }
}

async fn keep_registry<'held>(
    held: &'held WorkspaceRepoLock,
    workspace_path: &Path,
) -> Result<KeptBefore<'held>, String> {
    let file = PinnedPath::resolve(workspace_path.join(DATA_DIR).join(MARKETPLACES_DATA_PATH))
        .map_err(|e| format!("open marketplace registry: {e}"))?;
    keep_before_change(workspace_path, held, &[file], UpcomingChange::Replace)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn register_with_bus(
    held: &WorkspaceRepoLock,
    workspace_path: &Path,
    artifact_manager: &ArtifactManager,
    bus: &dyn EventBusEmitter,
    source: &str,
    name: Option<&str>,
    actor: Option<MessageOrigin>,
) -> Result<MarketplaceRegistration, MarketplaceWriteError> {
    let mut registry = load_registry(workspace_path)
        .map_err(|e| MarketplaceWriteError::Failed(format!("read marketplace registry: {e}")))?;
    let (marketplace, created) = add_marketplace(&mut registry, source, name)
        .map_err(MarketplaceWriteError::InvalidSource)?;
    let kept = keep_registry(held, workspace_path)
        .await
        .map_err(MarketplaceWriteError::Failed)?;
    save_registry(held, workspace_path, &registry)
        .map_err(|e| MarketplaceWriteError::Failed(format!("write marketplace registry: {e}")))?;

    let commit = artifact_manager
        .commit_data_path(
            held,
            MARKETPLACES_DATA_PATH,
            if created {
                "Register plugin marketplace"
            } else {
                "Update plugin marketplace"
            },
        )
        .await
        .map_err(|e| MarketplaceWriteError::Failed(format!("commit marketplace registry: {e}")))?;

    announce_write(bus, &commit, actor.clone()).await;
    announce(
        bus,
        BusEvent::System(SystemEvent::PluginMarketplaceRegistered {
            marketplace_id: marketplace.id.clone(),
            name: marketplace.name.clone(),
            source: marketplace.source.clone(),
            actor,
        }),
        "[Plugins] PluginMarketplaceRegistered",
    )
    .await;

    Ok(MarketplaceRegistration {
        marketplace,
        marketplaces: registry.marketplaces,
        created,
        saved: kept.finish(commit),
    })
}

pub(crate) async fn unregister_with_bus(
    held: &WorkspaceRepoLock,
    workspace_path: &Path,
    artifact_manager: &ArtifactManager,
    bus: &dyn EventBusEmitter,
    id: &str,
    actor: Option<MessageOrigin>,
) -> Result<Option<MarketplaceRemoval>, String> {
    let mut registry =
        load_registry(workspace_path).map_err(|e| format!("read marketplace registry: {e}"))?;
    if !remove_marketplace(&mut registry, id) {
        return Ok(None);
    }
    let kept = keep_registry(held, workspace_path).await?;
    save_registry(held, workspace_path, &registry)
        .map_err(|e| format!("write marketplace registry: {e}"))?;
    if let Err(e) = crate::core::plugin_media::remove_marketplace_cache(workspace_path, id) {
        log_legacy!("[Plugins] could not delete the media cache of marketplace '{id}': {e}");
    }

    let commit = artifact_manager
        .commit_data_path(held, MARKETPLACES_DATA_PATH, "Remove plugin marketplace")
        .await
        .map_err(|e| format!("commit marketplace registry: {e}"))?;

    announce_write(bus, &commit, actor.clone()).await;
    announce(
        bus,
        BusEvent::System(SystemEvent::PluginMarketplaceRemoved {
            marketplace_id: id.to_string(),
            actor,
        }),
        "[Plugins] PluginMarketplaceRemoved",
    )
    .await;

    Ok(Some(MarketplaceRemoval {
        marketplaces: registry.marketplaces,
        saved: kept.finish(commit),
    }))
}

async fn announce_write(bus: &dyn EventBusEmitter, commit: &str, actor: Option<MessageOrigin>) {
    announce(
        bus,
        BusEvent::System(SystemEvent::DataFileWritten {
            path: MARKETPLACES_DATA_PATH.to_string(),
            commit: Some(commit.to_string()),
            actor,
        }),
        "[Plugins] DataFileWritten",
    )
    .await;
}

#[easy_ext::ext(MarketplacesExt)]
pub(crate) impl LucidosEngine {
    async fn register_plugin_marketplace(
        &self,
        source: &str,
        name: Option<&str>,
        actor: Option<MessageOrigin>,
    ) -> Result<MarketplaceRegistration, MarketplaceWriteError> {
        let registration = {
            register_with_bus(
                &self.lock_workspace_repo().await,
                &self.workspace_path,
                &self.artifact_manager,
                &self.event_bus,
                source,
                name,
                actor,
            )
            .await?
        };

        // INVARIANT: Stamped before the spawn, because the caller's own catalog refetch
        // races the spawned task. A new marketplace with no plugins yet must
        // read as "Scanning marketplaces…", never "No plugins found".
        crate::scheduler::plugin_updates::note_scan_queued(&self.workspace_path);
        let update_engine = self.clone_arc();
        let update_pool = self.pool.clone();
        tokio::spawn(async move {
            crate::scheduler::plugin_updates::run_plugin_marketplace_update_check(
                update_engine,
                update_pool,
                crate::scheduler::plugin_updates::ScanCause::RegistryChanged,
            )
            .await;
        });

        Ok(registration)
    }

    async fn unregister_plugin_marketplace(
        &self,
        id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<MarketplaceRemoval>, String> {
        unregister_with_bus(
            &self.lock_workspace_repo().await,
            &self.workspace_path,
            &self.artifact_manager,
            &self.event_bus,
            id,
            actor,
        )
        .await
    }
}

#[cfg(test)]
#[path = "../plugins_tests/marketplaces.rs"]
mod tests;
