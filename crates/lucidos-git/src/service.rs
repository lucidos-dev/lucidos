use std::path::Path;

use sqlx::PgPool;

use lucidos_core::engine::event_bus::EventBus;
use lucidos_core::engine::thread_events::MessageOrigin;
use lucidos_core::ports::git::{
    ActiveThreads, DiskReading, GitService, RecommendedCleanupOutcome, WorktreeInventoryRow,
};

use crate::engine::worktree_cleanup;

#[derive(Debug, Default, Clone, Copy)]
pub struct LiveGitService;

#[async_trait::async_trait]
impl GitService for LiveGitService {
    async fn inventory_worktrees(
        &self,
        pool: &PgPool,
        workspace_root: &Path,
        active_threads: &dyn ActiveThreads,
    ) -> Vec<WorktreeInventoryRow> {
        worktree_cleanup::inventory_worktrees(pool, workspace_root, active_threads).await
    }

    async fn run_recommended_cleanup(
        &self,
        pool: &PgPool,
        bus: &EventBus,
        workspace_root: &Path,
        active_threads: &dyn ActiveThreads,
        actor: Option<MessageOrigin>,
    ) -> RecommendedCleanupOutcome {
        worktree_cleanup::run_recommended_cleanup(pool, bus, workspace_root, active_threads, actor)
            .await
    }

    async fn prune_build_artifacts(&self, worktree: &Path) -> Option<u64> {
        worktree_cleanup::prune_build_artifacts(worktree).await
    }

    fn worktree_git_admin_missing(&self, worktree: &Path) -> bool {
        worktree_cleanup::worktree_git_admin_missing(worktree)
    }

    async fn remove_stranded_worktree(
        &self,
        worktrees_dir: &Path,
        worktree: &Path,
        pre_size: u64,
    ) -> Option<u64> {
        worktree_cleanup::remove_stranded_worktree(worktrees_dir, worktree, pre_size).await
    }

    fn volume_reading(&self, worktrees_dir: &Path, workspace_root: &Path) -> Option<DiskReading> {
        worktree_cleanup::volume_reading(worktrees_dir, workspace_root)
    }
}
