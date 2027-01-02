use std::sync::{Arc, OnceLock};

use super::history_copy::{Checked, HistoryCopy};

/// INVARIANT: Data mutations hold the workspace repo lock across the file change
/// and commit. A merge holds it across catch-up, sha read, ref move and tree sync.
///
/// Two windows close only because both sides take it. A targeted data write
/// saves a file, then commits it, and a `checkout -f main` between the two
/// rewrites the file to its old bytes. An auto-commit can prepare during a
/// merge, but it must rescan under the lock after the tree sync.
///
/// Take it through [`lock_workspace_repo`], whose [`WorkspaceRepoLock`] every
/// commit helper requires. tokio's mutex is not re-entrant, so no holder may
/// call a function that takes it itself: an `AppManager` write, a merge, or
/// `commit_all_dirty`. Lock order: [`MERGE_MUTEX`] first, then this.
pub static WORKSPACE_REPO_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy)]
enum LockHolder {
    Named(&'static str),
    Caller(&'static std::panic::Location<'static>),
}

impl std::fmt::Display for LockHolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Named(name) => f.write_str(name),
            Self::Caller(loc) => write!(f, "{}:{}", loc.file(), loc.line()),
        }
    }
}

struct HolderGuard {
    slot: &'static std::sync::Mutex<Option<LockHolder>>,
}

impl HolderGuard {
    fn set(slot: &'static std::sync::Mutex<Option<LockHolder>>, holder: LockHolder) -> Self {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(holder);
        Self { slot }
    }
}

impl Drop for HolderGuard {
    fn drop(&mut self) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub struct MergeLock {
    /// INVARIANT: Declared before `_guard` so the holder clears while the lock is still held.
    _holder: HolderGuard,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

pub struct WorkspaceRepoLock {
    /// Present when the workspace was found whole, or was repaired.
    history: Option<Arc<HistoryCopy>>,
    /// INVARIANT: Declared before `_guard` so the holder clears while the lock is still held.
    _holder: HolderGuard,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

impl WorkspaceRepoLock {
    /// Whether the check found the workspace whole, or repaired it.
    pub fn workspace_is_trusted(&self) -> bool {
        self.history.is_some()
    }

    /// Whether committing `tree` would record a wipe that came while the lock
    /// was held.
    pub fn would_commit_a_wipe(&self, tree: git2::Oid) -> bool {
        self.history.as_ref().is_some_and(|h| h.is_a_wipe(tree))
    }

    /// Repair a wipe that came while the lock was held. Blocks.
    pub fn repair_a_wipe(&self) {
        if let Some(history) = &self.history {
            history.check();
        }
    }
}

/// INVARIANT: This runs before the fields drop, so the lock is still held.
impl Drop for WorkspaceRepoLock {
    fn drop(&mut self) {
        if let Some(history) = &self.history {
            history.record_main();
        }
    }
}

#[track_caller]
pub fn lock_workspace_repo() -> impl std::future::Future<Output = WorkspaceRepoLock> {
    let caller = std::panic::Location::caller();
    MAIN_LOCKS.lock_repo_holder(LockHolder::Caller(caller))
}

/// INVARIANT: One merge to `main` at a time. Taken before [`WORKSPACE_REPO_MUTEX`].
static MERGE_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static MERGE_HOLDER: std::sync::Mutex<Option<LockHolder>> = std::sync::Mutex::new(None);
static REPO_HOLDER: std::sync::Mutex<Option<LockHolder>> = std::sync::Mutex::new(None);
static HISTORY: OnceLock<Arc<HistoryCopy>> = OnceLock::new();

pub struct MainLocks {
    merge: &'static tokio::sync::Mutex<()>,
    repo: &'static tokio::sync::Mutex<()>,
    merge_holder: &'static std::sync::Mutex<Option<LockHolder>>,
    repo_holder: &'static std::sync::Mutex<Option<LockHolder>>,
    history: &'static OnceLock<Arc<HistoryCopy>>,
}

/// A lock of its own, for a test that calls a function which needs one held.
#[cfg(any(test, feature = "test-support"))]
pub fn held_for_test() -> WorkspaceRepoLock {
    MainLocks::private_for_test().try_lock_repo_for_test()
}

pub static MAIN_LOCKS: MainLocks = MainLocks {
    merge: &MERGE_MUTEX,
    repo: &WORKSPACE_REPO_MUTEX,
    merge_holder: &MERGE_HOLDER,
    repo_holder: &REPO_HOLDER,
    history: &HISTORY,
};

impl MainLocks {
    #[track_caller]
    pub fn lock_merge(&self) -> impl std::future::Future<Output = MergeLock> + '_ {
        let caller = std::panic::Location::caller();
        self.lock_merge_holder(LockHolder::Caller(caller))
    }

    pub async fn lock_merge_named(&self, holder: &'static str) -> MergeLock {
        self.lock_merge_holder(LockHolder::Named(holder)).await
    }

    async fn lock_merge_holder(&self, holder: LockHolder) -> MergeLock {
        let guard = self.merge.lock().await;
        let holder = HolderGuard::set(self.merge_holder, holder);
        MergeLock {
            _holder: holder,
            _guard: guard,
        }
    }

    #[track_caller]
    pub fn lock_repo(&self) -> impl std::future::Future<Output = WorkspaceRepoLock> + '_ {
        let caller = std::panic::Location::caller();
        self.lock_repo_holder(LockHolder::Caller(caller))
    }

    pub async fn lock_repo_named(&self, holder: &'static str) -> WorkspaceRepoLock {
        self.lock_repo_holder(LockHolder::Named(holder)).await
    }

    async fn lock_repo_holder(&self, holder: LockHolder) -> WorkspaceRepoLock {
        let held = WorkspaceRepoLock {
            history: None,
            _guard: self.repo.lock().await,
            _holder: HolderGuard::set(self.repo_holder, holder),
        };
        let Some(history) = self.history.get().cloned() else {
            return held;
        };
        // INVARIANT: The blocking task owns the lock. A caller that stops waiting
        // then never lets another one in beside a repair.
        let checked = tokio::task::spawn_blocking(move || {
            let mut held = held;
            if history.check() == Checked::Trusted {
                held.history = Some(history);
            }
            held
        });
        match checked.await {
            Ok(held) => held,
            Err(e) => {
                crate::log_legacy!("[HistoryCopy] the check stopped: {e}");
                WorkspaceRepoLock {
                    history: None,
                    _guard: self.repo.lock().await,
                    _holder: HolderGuard::set(self.repo_holder, holder),
                }
            }
        }
    }

    /// Check for a wipe each time the repo lock is taken, from now on. One
    /// process serves one workspace, so a second call changes nothing.
    pub fn protect(&self, history: HistoryCopy) {
        if self.history.set(Arc::new(history)).is_err() {
            crate::log_legacy!("[HistoryCopy] a workspace is already protected");
        }
    }

    pub fn history(&self) -> Option<&Arc<HistoryCopy>> {
        self.history.get()
    }

    #[track_caller]
    pub fn lock_repo_with_timeout(
        &self,
        wait: std::time::Duration,
    ) -> impl std::future::Future<Output = Option<WorkspaceRepoLock>> + '_ {
        let caller = std::panic::Location::caller();
        async move {
            tokio::time::timeout(wait, self.lock_repo_holder(LockHolder::Caller(caller)))
                .await
                .ok()
        }
    }

    #[track_caller]
    pub fn lock_main(&self) -> impl std::future::Future<Output = MainMoveLock> + '_ {
        let caller = std::panic::Location::caller();
        self.lock_main_holder(LockHolder::Caller(caller))
    }

    pub async fn lock_main_named(&self, holder: &'static str) -> MainMoveLock {
        self.lock_main_holder(LockHolder::Named(holder)).await
    }

    async fn lock_main_holder(&self, holder: LockHolder) -> MainMoveLock {
        let merge = self.lock_merge_holder(holder).await;
        MainMoveLock {
            _repo: self.lock_repo_holder(holder).await,
            _merge: merge,
        }
    }

    pub fn merge_holder(&self) -> Option<String> {
        read_holder(self.merge_holder)
    }

    pub fn repo_holder(&self) -> Option<String> {
        read_holder(self.repo_holder)
    }

    pub fn describe_holders(&self) -> String {
        let merge = self.merge_holder().unwrap_or_else(|| "free".to_string());
        let repo = self.repo_holder().unwrap_or_else(|| "free".to_string());
        format!("merge={merge}, repo={repo}")
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn repo_is_locked_for_test(&self) -> bool {
        self.repo.try_lock().is_err()
    }

    /// The free lock, for a test that does not run in async code.
    #[cfg(any(test, feature = "test-support"))]
    pub fn try_lock_repo_for_test(&self) -> WorkspaceRepoLock {
        WorkspaceRepoLock {
            history: None,
            _guard: self.repo.try_lock().expect("the lock is free"),
            _holder: HolderGuard::set(self.repo_holder, LockHolder::Named("test")),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn private_for_test() -> &'static MainLocks {
        Box::leak(Box::new(MainLocks {
            merge: Box::leak(Box::new(tokio::sync::Mutex::new(()))),
            repo: Box::leak(Box::new(tokio::sync::Mutex::new(()))),
            merge_holder: Box::leak(Box::new(std::sync::Mutex::new(None))),
            repo_holder: Box::leak(Box::new(std::sync::Mutex::new(None))),
            history: Box::leak(Box::new(OnceLock::new())),
        }))
    }
}

pub struct MainMoveLock {
    _repo: WorkspaceRepoLock,
    _merge: MergeLock,
}

fn read_holder(slot: &std::sync::Mutex<Option<LockHolder>>) -> Option<String> {
    slot.lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|h| h.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_merges_take_the_global_merge_and_repo_locks() {
        assert!(std::ptr::eq(MAIN_LOCKS.merge, &MERGE_MUTEX));
        assert!(std::ptr::eq(MAIN_LOCKS.repo, &WORKSPACE_REPO_MUTEX));
    }
}
