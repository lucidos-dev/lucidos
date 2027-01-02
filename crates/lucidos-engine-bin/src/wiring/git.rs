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
        workspace_path.clone(),
        cleanup_wake,
    );
    let pool = engine.pool().clone();
    lucidos_git::engine::repo_maintenance::RepoMaintenance::spawn(
        workspace_path,
        Arc::new(move || {
            let pool = pool.clone();
            Box::pin(async move {
                lucidos_engine::core::repositories::RepositoryStore::list(&pool)
                    .await
                    .map(|repos| {
                        repos
                            .into_iter()
                            .map(|repo| PathBuf::from(repo.path))
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            })
        }),
    );
}
