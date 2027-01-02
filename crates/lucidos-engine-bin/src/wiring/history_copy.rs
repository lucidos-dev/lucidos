//! Boot wiring for the history copy (`docs/glossary.md`).

use std::path::Path;
use std::time::Duration;

use lucidos_engine::core::history_copy::{HistoryCopy, RepairReport};
use lucidos_engine::core::repository_lock::MAIN_LOCKS;
use lucidos_engine::engine::{history_copy_notices, SharedEngine};
use tokio::sync::mpsc::UnboundedReceiver;

const PRUNE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn protect(workspace: &Path) -> UnboundedReceiver<RepairReport> {
    let (copy, reports) = HistoryCopy::new(workspace.to_path_buf());
    MAIN_LOCKS.protect(copy);
    reports
}

pub fn spawn_workers(engine: &SharedEngine, reports: UnboundedReceiver<RepairReport>) {
    tokio::spawn(history_copy_notices::announce_repairs(
        engine.clone(),
        reports,
    ));
    tokio::spawn(async {
        MAIN_LOCKS.complete_history().await;
        loop {
            MAIN_LOCKS.prune_history().await;
            tokio::time::sleep(PRUNE_EVERY).await;
        }
    });
}
