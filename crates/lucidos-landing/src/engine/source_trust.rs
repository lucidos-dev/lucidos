//! Keeping a checkout's *source store* in step with each move of its `main`.
//!
//! Lucidos announces a move before it happens and settles after. A checkout
//! without a store skips both. A store that cannot answer blocks no move of
//! `main`: its commit then waits for the owner before a build.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use lucidos_core::ports::git::{git_workspace, with_git_workspace};
use lucidos_source_store::{
    ApprovedWork, Checkout, CheckoutGit, MainMove, SourceStore, Standing, StoreError,
};
use uuid::Uuid;

use crate::core::git::{git_cmd, git_cmd_call, GitCall};
use crate::engine::git_ops::branch_head_sha;
use crate::runtime::lucidos_cli::pinned_lucidos_cli;

/// INVARIANT: On macOS `op` shows its token to every process of the user (ADR
/// 0645), and these checks run often. So they resolve no 1Password reference.
const RESOLVES_REFERENCES: bool = !cfg!(target_os = "macos");

pub(crate) mod origin_access;

struct WorkspaceAccess(sqlx::PgPool);

#[async_trait::async_trait]
impl lucidos_source_store::OriginAccess for WorkspaceAccess {
    async fn resolve(&self, url: &str) -> Option<lucidos_source_store::OriginCredential> {
        let entry =
            crate::core::git_auth::GitCredentials::for_origin(&self.0, url, RESOLVES_REFERENCES)
                .await?;
        let options = self.0.connect_options();
        let database = options.get_database()?;
        Some(lucidos_source_store::OriginCredential {
            revision: format!("{database}:{}", entry.revision),
            forms: entry
                .https_forms()
                .map(|(user, pass)| (user.to_owned(), pass.to_owned()))
                .collect(),
        })
    }
}

async fn with_origin_access<T>(
    store: &SourceStore,
    repo: &Path,
    work: impl std::future::Future<Output = T>,
) -> T {
    if let Some(pool) = git_workspace(repo) {
        return store
            .with_access(std::sync::Arc::new(WorkspaceAccess(pool)), work)
            .await;
    }
    work.await
}

/// Git in the checkout, inside the git sandbox.
struct SandboxedCheckout<'a>(&'a Path);

#[async_trait::async_trait]
impl CheckoutGit for SandboxedCheckout<'_> {
    async fn git(
        &self,
        args: &[&str],
        stdin: Option<File>,
        stdout: Option<File>,
        timeout: Duration,
    ) -> Result<Output, String> {
        let call = GitCall {
            timeout,
            kill_on_timeout: true,
            stdin,
            stdout,
            ..GitCall::default()
        };
        git_cmd_call(args, self.0, call).await
    }
}

/// One accepted Apply that a move of `main` lands.
pub struct Approval<'a> {
    pub snapshot: &'a str,
    /// The change's id when another host accepted the Apply. Only origin's
    /// queue can then tell which snapshot it accepted.
    pub queued_as: Option<Uuid>,
}

/// A move of `main` that the checkout's store expects.
#[must_use = "a move that does not happen must be withdrawn"]
pub struct AnnouncedMove(Option<(SourceStore, PathBuf, MainMove)>);

impl AnnouncedMove {
    /// Forget the move, unless `main` made it after all.
    pub async fn withdraw(self) {
        let Some((store, repo_root, planned)) = self.0 else {
            return;
        };
        if branch_head_sha(&repo_root, "main").await.as_ref() == Some(&planned.to) {
            return;
        }
        if let Err(e) = store.withdraw_move(&planned).await {
            log_legacy!(
                "[SourceStore] could not withdraw the move to {}: {}",
                planned.to,
                e
            );
        }
    }
}

/// Tell the store that approved work is about to move `main`.
///
/// INVARIANT: Call it before the push. A landing consumes the queue refs that
/// vouch for another host's Apply.
pub async fn announce_landing(
    repo_root: &Path,
    from: &str,
    to: &str,
    landed: &[Approval<'_>],
) -> AnnouncedMove {
    announce_approvals(repo_root, from, to, landed, MainMove::new).await
}

/// Tell the store that a hardened landing-lane batch is about to move `main`.
pub async fn announce_lane_landing(
    repo_root: &Path,
    from: &str,
    to: &str,
    landed: &[Approval<'_>],
) -> AnnouncedMove {
    announce_approvals(repo_root, from, to, landed, MainMove::lane_integration).await
}

async fn announce_approvals(
    repo_root: &Path,
    from: &str,
    to: &str,
    landed: &[Approval<'_>],
    build: fn(&str, &str, Vec<ApprovedWork>) -> MainMove,
) -> AnnouncedMove {
    let Some(store) = store_or_log(repo_root) else {
        return AnnouncedMove(None);
    };
    let mut work = Vec::with_capacity(landed.len());
    for approval in landed {
        work.push(with_origin_access(&store, repo_root, approved_work(&store, approval)).await);
    }
    announce(store, repo_root, build(from, to, work)).await
}

/// Tell the store that an accepted Revert is about to move `main`. It takes the
/// change from `before` to `landed` back, and `before` is the first parent when
/// it names nothing.
pub async fn announce_undo(
    repo_root: &Path,
    from: &str,
    to: &str,
    landed: &str,
    before: Option<&str>,
) -> AnnouncedMove {
    let Some(store) = store_or_log(repo_root) else {
        return AnnouncedMove(None);
    };
    let undo = ApprovedWork::Undo {
        landed: landed.to_string(),
        before: before.map(str::to_string),
    };
    announce(store, repo_root, MainMove::new(from, to, vec![undo])).await
}

async fn announce(store: SourceStore, repo_root: &Path, planned: MainMove) -> AnnouncedMove {
    if planned.from == planned.to {
        return AnnouncedMove(None);
    }
    match store.announce_move(planned.clone()).await {
        Ok(()) => AnnouncedMove(Some((store, repo_root.to_path_buf(), planned))),
        Err(e) => {
            log_legacy!(
                "[SourceStore] could not announce the move to {}: {}",
                planned.to,
                e
            );
            AnnouncedMove(None)
        }
    }
}

/// Have every push to origin's `main` recorded in the checkout's store first.
///
/// INVARIANT: A push that the store could not record does not happen. Origin
/// would vouch for each commit it carries.
pub fn note_own_pushes() {
    lucidos_core::ports::git::register_main_push_hook(|repo_root, sha| {
        Box::pin(async move {
            let recorded = match open_store(&repo_root) {
                Ok(None) => return Ok(()),
                Ok(Some(store)) => {
                    with_origin_access(&store, &repo_root, store.announce_push(&sha)).await
                }
                Err(e) => Err(e.into()),
            };
            recorded.map_err(|e| {
                format!("Lucidos could not record the push for its protected builds: {e}")
            })
        })
    });
}

async fn approved_work(store: &SourceStore, approval: &Approval<'_>) -> ApprovedWork {
    let snapshot = approval.snapshot.to_string();
    let Some(change_id) = approval.queued_as else {
        return ApprovedWork::Snapshot(snapshot);
    };
    match store.origin_queues(&change_id.to_string(), &snapshot).await {
        Ok(true) => ApprovedWork::Snapshot(snapshot),
        Ok(false) => ApprovedWork::Unproven { snapshot },
        Err(e) => {
            log_legacy!("[SourceStore] origin did not vouch for {change_id}: {e}");
            ApprovedWork::Unproven { snapshot }
        }
    }
}

/// Whether the owner set up a store for this checkout.
pub fn has_source_store(repo_root: &Path) -> bool {
    store_or_log(repo_root).is_some()
}

/// What the last settle said, so a repeated answer is logged once.
static LAST_SETTLE: tokio::sync::Mutex<Option<String>> = tokio::sync::Mutex::const_new(None);

/// Bring trusted `main` up to the checkout's `main`, one settle at a time.
/// `None` when the checkout has no store.
pub async fn settle_source_main(repo_root: &Path) -> Option<Result<Standing, StoreError>> {
    let mut last = LAST_SETTLE.lock().await;
    let store = store_or_log(repo_root)?;
    let settled = with_origin_access(&store, repo_root, settle(&store, repo_root)).await;
    let news = match &settled {
        Ok(Standing::Trusted) => None,
        Ok(Standing::AwaitsOwner(why)) => Some(format!("main waits for the owner: {why:?}")),
        Err(e) => Some(format!("could not check main: {e}")),
    };
    if let Some(news) = news.as_ref().filter(|news| last.as_ref() != Some(news)) {
        log_legacy!("[SourceStore] {}: {}", repo_root.display(), news);
    }
    *last = news;
    Some(settled)
}

/// The owner accepts `commit`, which a review of `main` listed. What `main`
/// holds beyond it gets a review of its own.
pub async fn confirm_source_main(repo_root: &Path, commit: &str) -> Result<(), String> {
    {
        let _one_at_a_time = LAST_SETTLE.lock().await;
        let store = store_or_log(repo_root).ok_or("this checkout has no protected builds yet")?;
        let main = branch_head_sha(repo_root, "main")
            .await
            .ok_or("could not read main")?;
        store
            .confirm_reviewed(&SandboxedCheckout(repo_root), &main, commit)
            .await
            .map_err(|e| e.to_string())?;
    }
    settle_source_main(repo_root).await;
    Ok(())
}

async fn settle(store: &SourceStore, repo_root: &Path) -> Result<Standing, StoreError> {
    let main = branch_head_sha(repo_root, "main")
        .await
        .ok_or_else(|| StoreError::Unavailable("could not read main".into()))?;
    let origin = origin_address(repo_root).await?;
    let git = SandboxedCheckout(repo_root);
    let before = store.record()?.trusted_main;
    let standing = store
        .settle(&Checkout {
            git: &git,
            main: &main,
            origin: origin.as_deref(),
            cli: pinned_lucidos_cli().as_deref(),
        })
        .await?;
    origin_access::observe(repo_root, &main, origin.as_deref(), &standing);
    if standing == Standing::Trusted && before != main {
        log_legacy!("[SourceStore] trusted main moved from {before} to {main}");
        if let Err(e) = store.tidy().await {
            log_legacy!(
                "[SourceStore] could not pack {}: {}",
                repo_root.display(),
                e
            );
        }
    }
    Ok(standing)
}

/// The same after a move of `main`, without holding up the landing.
pub fn settle_source_main_in_background(repo_root: &Path, pool: &sqlx::PgPool) {
    let repo_root = repo_root.to_path_buf();
    let pool = pool.clone();
    tokio::spawn(async move {
        with_git_workspace(&repo_root, &pool, settle_source_main(&repo_root)).await
    });
}

async fn origin_address(repo_root: &Path) -> Result<Option<String>, StoreError> {
    let out = git_cmd(&["remote", "get-url", "origin"], repo_root)
        .await
        .map_err(StoreError::Unavailable)?;
    let address = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((out.status.success() && !address.is_empty()).then_some(address))
}

fn store_or_log(repo_root: &Path) -> Option<SourceStore> {
    open_store(repo_root).unwrap_or_else(|e| {
        log_legacy!(
            "[SourceStore] could not open the store of {}: {}",
            repo_root.display(),
            e
        );
        None
    })
}

#[cfg(not(test))]
fn open_store(repo_root: &Path) -> io::Result<Option<SourceStore>> {
    SourceStore::open(repo_root)
}

/// A test sees only the stores it set up, never the machine's own.
#[cfg(test)]
fn open_store(repo_root: &Path) -> io::Result<Option<SourceStore>> {
    match test_support::STORES.try_with(PathBuf::clone) {
        Ok(stores) => SourceStore::open_in(&stores, repo_root),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
pub mod test_support {
    use super::*;

    tokio::task_local! {
        pub(super) static STORES: PathBuf;
    }

    /// The store of one checkout, in a folder that goes with the test.
    pub struct TestStore {
        stores: tempfile::TempDir,
        repo_root: PathBuf,
        pub store: SourceStore,
    }

    impl TestStore {
        /// Set the store up on the checkout's `main`, as an owner launch does.
        pub async fn on_main(repo_root: &Path) -> Self {
            Self::on_main_in(tempfile::tempdir().unwrap(), repo_root).await
        }

        /// The same with the store in the folder `stores`.
        pub async fn on_main_in(stores: tempfile::TempDir, repo_root: &Path) -> Self {
            let main = branch_head_sha(repo_root, "main").await.unwrap();
            let git = SandboxedCheckout(repo_root);
            let store = SourceStore::create_in(stores.path(), repo_root, &git, &main)
                .await
                .unwrap();
            Self {
                stores,
                repo_root: repo_root.to_path_buf(),
                store,
            }
        }

        /// Run `work` where the engine finds this store.
        pub async fn scope<T>(&self, work: impl std::future::Future<Output = T>) -> T {
            STORES.scope(self.stores.path().to_path_buf(), work).await
        }

        pub async fn settle(&self) -> Standing {
            self.scope(settle_source_main(&self.repo_root))
                .await
                .expect("the store is there")
                .unwrap()
        }

        pub fn trusted(&self) -> String {
            self.store.record().unwrap().trusted_main
        }
    }
}

#[cfg(test)]
#[path = "source_trust_tests.rs"]
mod tests;
