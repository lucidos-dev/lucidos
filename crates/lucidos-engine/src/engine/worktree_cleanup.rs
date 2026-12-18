use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

pub use lucidos_core::engine::worktree_removal::{
    directory_size_bytes, is_worktree_dirty, move_worktree_aside, remove_reclaiming_dir,
    remove_worktree_and_optionally_delete_branch, resolve_repo_root_from_worktree, BranchDisposal,
    RemoveWorktreeOutcome, RECLAIMING_PREFIX, SNAPSHOT_COMMIT_MESSAGE,
};
pub use lucidos_core::ports::git::{
    ActiveThreads, DiskReading, DiskThresholds, GitService, RecommendedCleanupOutcome,
    WorktreeInventoryRow, FREE_DISK_HARD_BYTES, FREE_DISK_SOFT_BYTES,
};

pub use crate::engine::session_queries::deterministic_worktree_path as deterministic_worktree_for;

use crate::engine::bash_background::BackgroundBashRegistry;
use crate::engine::types::AgentSession;

pub struct EngineActiveThreads {
    sessions: Arc<tokio::sync::Mutex<HashMap<Uuid, AgentSession>>>,
    background_tasks: BackgroundBashRegistry,
    terminals: crate::engine::terminal::TerminalRegistry,
}

impl EngineActiveThreads {
    pub fn new(
        sessions: Arc<tokio::sync::Mutex<HashMap<Uuid, AgentSession>>>,
        background_tasks: BackgroundBashRegistry,
        terminals: crate::engine::terminal::TerminalRegistry,
    ) -> Self {
        Self {
            sessions,
            background_tasks,
            terminals,
        }
    }
}

#[async_trait::async_trait]
impl ActiveThreads for EngineActiveThreads {
    async fn is_active(&self, thread_id: Uuid) -> bool {
        let run_holds_thread = self
            .sessions
            .lock()
            .await
            .get(&thread_id)
            .is_some_and(crate::engine::session_claim::holds_thread);
        run_holds_thread
            || self
                .background_tasks
                .has_running_for_thread(thread_id)
                .await
            || self.terminals.has_live(thread_id).await
    }
}
