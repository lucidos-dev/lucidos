//! Service ports and shared value types for `lucidos-git` (Wave C).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use sqlx::PgPool;
use uuid::Uuid;

use crate::engine::event_bus::EventBus;
use crate::engine::thread_events::MessageOrigin;

/// Registered name of the default Lucidos source repository.
pub const DEFAULT_REPO_NAME: &str = "Lucidos";

pub const FREE_DISK_SOFT_BYTES: u64 = 50 * 1024 * 1024 * 1024;
pub const FREE_DISK_HARD_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Matches legacy branch prefixes declared by registered coding-agent drivers.
pub trait LegacyBranchMatcher {
    fn is_legacy_branch(&self, branch: &str) -> bool;
}

static MAIN_LANDED_HOOK: OnceLock<fn()> = OnceLock::new();

/// Register the landing-gateway callback invoked after `origin/main` advances.
pub fn register_main_landed_hook(hook: fn()) {
    let _ = MAIN_LANDED_HOOK.set(hook);
}

/// Notify the registered landing-gateway hook (no-op when unregistered).
pub fn notify_main_landed() {
    if let Some(hook) = MAIN_LANDED_HOOK.get() {
        hook();
    }
}

tokio::task_local! {
    static GIT_WORKSPACE: (PathBuf, PgPool);
}

/// Bind a publication and its pre-push hook to the initiating workspace.
/// A shared checkout is not a workspace identifier. Spawned tasks must opt in.
pub async fn with_git_workspace<T>(
    root: &Path,
    pool: &PgPool,
    work: impl std::future::Future<Output = T>,
) -> T {
    GIT_WORKSPACE
        .scope((root.to_owned(), pool.clone()), work)
        .await
}

pub fn git_workspace(root: &Path) -> Option<PgPool> {
    GIT_WORKSPACE
        .try_with(|(repo, pool)| (repo == root).then(|| pool.clone()))
        .ok()
        .flatten()
}

type MainPushHook = fn(PathBuf, String) -> BoxFuture<'static, Result<(), String>>;

static MAIN_PUSH_HOOK: OnceLock<MainPushHook> = OnceLock::new();

/// Register what must hear of a commit before it goes to origin's `main`. Its
/// error refuses the push.
pub fn register_main_push_hook(hook: MainPushHook) {
    let _ = MAIN_PUSH_HOOK.set(hook);
}

pub(crate) async fn announce_main_push(repo_root: &Path, sha: &str) -> Result<(), String> {
    match MAIN_PUSH_HOOK.get() {
        Some(hook) => hook(repo_root.to_path_buf(), sha.to_string()).await,
        None => Ok(()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeClaim {
    Apply,
    Discard,
}

/// Trait-erased liveness probe for whether something is working in a thread's
/// worktree right now.
#[async_trait::async_trait]
pub trait ActiveThreads: Send + Sync {
    async fn is_active(&self, thread_id: Uuid) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskReading {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskThresholds {
    pub soft_bytes: u64,
    pub hard_bytes: u64,
}

impl DiskThresholds {
    pub fn for_volume(total_bytes: u64, soft_cap_bytes: u64, hard_cap_bytes: u64) -> Self {
        Self {
            soft_bytes: soft_cap_bytes.min(total_bytes / 4),
            hard_bytes: hard_cap_bytes.min(total_bytes / 10),
        }
    }

    pub fn for_reading(
        reading: Option<DiskReading>,
        soft_cap_bytes: u64,
        hard_cap_bytes: u64,
    ) -> Self {
        let total_bytes = reading.map_or(u64::MAX, |r| r.total_bytes);
        Self::for_volume(total_bytes, soft_cap_bytes, hard_cap_bytes)
    }
}

#[derive(Debug, serde::Serialize)]
pub struct WorktreeInventoryRow {
    pub thread_id: Uuid,
    pub thread_title: Option<String>,
    pub worktree_path: String,
    pub size_bytes: u64,
    pub artifact_bytes: u64,
    pub last_activity: Option<DateTime<Utc>>,
    pub is_dirty: bool,
    pub is_saved: bool,
    pub is_active: bool,
    pub is_finished: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct RecommendedCleanupOutcome {
    pub removed_count: u32,
    pub cleaned_count: u32,
    pub freed_bytes: u64,
}

/// Root-registered disk-usage and worktree-cleanup service implemented by `lucidos-git`.
#[async_trait::async_trait]
pub trait GitService: Send + Sync {
    async fn inventory_worktrees(
        &self,
        pool: &PgPool,
        workspace_root: &Path,
        active_threads: &dyn ActiveThreads,
    ) -> Vec<WorktreeInventoryRow>;

    async fn run_recommended_cleanup(
        &self,
        pool: &PgPool,
        bus: &EventBus,
        workspace_root: &Path,
        active_threads: &dyn ActiveThreads,
        actor: Option<MessageOrigin>,
    ) -> RecommendedCleanupOutcome;

    async fn prune_build_artifacts(&self, worktree: &Path) -> Option<u64>;

    fn worktree_git_admin_missing(&self, worktree: &Path) -> bool;

    async fn remove_stranded_worktree(
        &self,
        worktrees_dir: &Path,
        worktree: &Path,
        pre_size: u64,
    ) -> Option<u64>;

    fn volume_reading(&self, worktrees_dir: &Path, workspace_root: &Path) -> Option<DiskReading>;
}
