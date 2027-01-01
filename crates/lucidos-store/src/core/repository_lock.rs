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
    /// INVARIANT: Declared before `_guard` so the holder clears while the lock is still held.
    _holder: HolderGuard,
    _guard: tokio::sync::MutexGuard<'static, ()>,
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

pub struct MainLocks {
    merge: &'static tokio::sync::Mutex<()>,
    repo: &'static tokio::sync::Mutex<()>,
    merge_holder: &'static std::sync::Mutex<Option<LockHolder>>,
    repo_holder: &'static std::sync::Mutex<Option<LockHolder>>,
}

pub static MAIN_LOCKS: MainLocks = MainLocks {
    merge: &MERGE_MUTEX,
    repo: &WORKSPACE_REPO_MUTEX,
    merge_holder: &MERGE_HOLDER,
    repo_holder: &REPO_HOLDER,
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
        let guard = self.repo.lock().await;
        let holder = HolderGuard::set(self.repo_holder, holder);
        WorkspaceRepoLock {
            _holder: holder,
            _guard: guard,
        }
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn private_for_test() -> &'static MainLocks {
        Box::leak(Box::new(MainLocks {
            merge: Box::leak(Box::new(tokio::sync::Mutex::new(()))),
            repo: Box::leak(Box::new(tokio::sync::Mutex::new(()))),
            merge_holder: Box::leak(Box::new(std::sync::Mutex::new(None))),
            repo_holder: Box::leak(Box::new(std::sync::Mutex::new(None))),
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
