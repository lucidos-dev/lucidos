//! Keeps the checkout's `node_modules` and codegen cache in step with the
//! store. Worktrees link the first and read the second, and no build uses
//! either.

use std::path::{Path, PathBuf};

use lucidos_core::engine::worktree_provision::{has_install_marker, provision_generated_files};
use lucidos_owner_lock::OwnerLock;
use lucidos_store::core::agent_sandbox::Sandbox;

use super::checkout_copy::{copy_codegen_cache, copy_node_modules};
use super::store_frontend::{CommitFrontend, StoreFrontend};

/// Sits in the store, since an agent could write it in the checkout.
const REFRESHED_FILE: &str = "checkout-refreshed.json";
const REFRESH_LOCK: &str = "checkout-refresh.lock";
const STAGING_DIR: &str = "checkout-staging";
/// Written by `install_dependencies` in `scripts/build-store-frontend.sh`.
const DEPS_STAMP: &str = "node_modules/.lucidos-deps-stamp";
const CODEGEN_CACHE: &str = "lucidos-codegen";

/// What the checkout holds a copy of.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Refreshed {
    commit: String,
    /// `None` when the store had no finished install.
    deps: Option<String>,
}

#[derive(Default)]
pub(crate) struct CheckoutRefresh {
    /// A failed refresh waits for a new commit or a restart, so it never copies
    /// in a loop.
    failed: Option<Refreshed>,
}

/// One refresh to do. Its locks keep other engines and frontend builds away.
pub(crate) struct Due {
    to: Refreshed,
    copy_deps: bool,
    store: lucidos_source_store::SourceStore,
    checkout: PathBuf,
    _refresh: OwnerLock,
    _frontend: OwnerLock,
}

impl CheckoutRefresh {
    /// `None` when the checkout is up to date, or when a lock is taken.
    pub(crate) async fn due(&self, frontend: &StoreFrontend, checkout: &Path) -> Option<Due> {
        let store = frontend.store().clone();
        let commit = frontend.target()?;
        if !matches!(frontend.of(&commit), CommitFrontend::Published(_)) {
            return None;
        }
        let refresh = OwnerLock::try_acquire(&store.root().join(REFRESH_LOCK)).ok()??;
        let building = OwnerLock::try_acquire(&store.frontend_lock_path()).ok()??;
        let to = Refreshed {
            deps: installed_deps(&store.frontend_tree()).await,
            commit,
        };
        let last: Option<Refreshed> = std::fs::read(store.root().join(REFRESHED_FILE))
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok());
        let copy_deps = to.deps.is_some()
            && (last.as_ref().is_none_or(|last| last.deps != to.deps)
                || !has_install_marker(&checkout.join("node_modules")).await);
        let up_to_date = last.as_ref() == Some(&to) && !copy_deps;
        if up_to_date || self.failed.as_ref() == Some(&to) {
            return None;
        }
        Some(Due {
            to,
            copy_deps,
            store,
            checkout: checkout.to_owned(),
            _refresh: refresh,
            _frontend: building,
        })
    }

    pub(crate) async fn run(&mut self, due: Due, sandbox: Option<&Sandbox>) {
        self.failed = match due.refresh(sandbox).await {
            Ok(()) => None,
            Err(why) => {
                crate::log_legacy!("[Frontend] the checkout was not refreshed: {why}");
                Some(due.to)
            }
        };
    }
}

impl Due {
    async fn refresh(&self, sandbox: Option<&Sandbox>) -> Result<(), String> {
        let staging = self.store.root().join(STAGING_DIR);
        if self.copy_deps {
            let from = self.store.frontend_tree();
            copy_node_modules(&from, &self.checkout, &staging, sandbox).await?;
        }
        let sandbox = sandbox.ok_or("this machine applies no agent sandbox")?;
        let cache = self.store.repository().join(CODEGEN_CACHE);
        copy_codegen_cache(&cache, &self.checkout, &staging, sandbox).await?;
        provision_generated_files(&self.checkout, Some(sandbox)).await;
        let record = serde_json::to_vec(&self.to).map_err(|e| e.to_string())?;
        std::fs::write(self.store.root().join(REFRESHED_FILE), record).map_err(|e| e.to_string())
    }
}

async fn installed_deps(tree: &Path) -> Option<String> {
    if !has_install_marker(&tree.join("node_modules")).await {
        return None;
    }
    let stamp = std::fs::read_to_string(tree.join(DEPS_STAMP)).ok()?;
    Some(stamp.trim().to_string())
}

#[cfg(test)]
#[path = "checkout_refresh_tests.rs"]
mod tests;
