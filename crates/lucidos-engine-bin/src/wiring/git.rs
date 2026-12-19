//! Root registration wiring for `lucidos-git` (Wave C).

use std::path::PathBuf;
use std::sync::Arc;

use lucidos_engine::LucidosEngine;
use tokio::sync::Notify;

pub fn register(engine: &LucidosEngine) {
    engine.register_git_service(Arc::new(lucidos_git::LiveGitService));
}

pub fn spawn_workers(engine: &LucidosEngine, workspace_path: PathBuf) {
    let cleanup_wake = Arc::new(Notify::new());
    lucidos_git::engine::worktree_cleanup::WorktreeCleanup::spawn(
        engine.pool().clone(),
        Arc::new(engine.event_bus.clone()),
        workspace_path.clone(),
        engine.worktree_cleanup_active_threads(),
        cleanup_wake.clone(),
    );
    lucidos_git::engine::worktree_cleanup::DiskMonitor::spawn(
        Arc::new(engine.event_bus.clone()),
        workspace_path,
        cleanup_wake,
    );
}
