//! The store's two trees: each is one commit of its repository, checked out.

use std::path::{Path, PathBuf};

use lucidos_home::source_builds::{BUILD_TREE_DIR, DISTS_DIR, FRONTEND_TREE_DIR};
use lucidos_owner_lock::OwnerLock;

use crate::git::{text, Call, WHOLE_HISTORY};
use crate::{SourceStore, StoreError};

/// What to check out, under which lock, and which build output survives.
struct Tree {
    folder: &'static str,
    lock: &'static str,
    kept: &'static [&'static str],
}

/// INVARIANT: `.launch/` stays whatever the commit ignores. Running engines
/// start from it.
const ENGINE: Tree = Tree {
    folder: BUILD_TREE_DIR,
    lock: "tree.lock",
    kept: &["/.launch", "/target"],
};

/// `dist` is a link here, which the `dist/` rule in `.gitignore` never matches.
const FRONTEND: Tree = Tree {
    folder: FRONTEND_TREE_DIR,
    lock: "frontend.lock",
    kept: &["node_modules", ".build-watch", "/crates/lucidos-app/dist"],
};

impl SourceStore {
    pub fn build_tree(&self) -> PathBuf {
        self.root().join(ENGINE.folder)
    }

    pub fn frontend_tree(&self) -> PathBuf {
        self.root().join(FRONTEND.folder)
    }

    /// Holds one folder for each published frontend, named for its commit.
    pub fn dists(&self) -> PathBuf {
        self.root().join(DISTS_DIR)
    }

    /// Whoever holds this lock may write the build tree or build from it. It
    /// sits outside the tree, so no cleanup of build output can delete it.
    pub fn tree_lock_path(&self) -> PathBuf {
        self.root().join(ENGINE.lock)
    }

    /// The same lock for the frontend tree. A holder may take the tree lock
    /// too, and never the other way round.
    pub fn frontend_lock_path(&self) -> PathBuf {
        self.root().join(FRONTEND.lock)
    }

    pub async fn lock_tree(&self) -> Result<OwnerLock, StoreError> {
        acquire(self.tree_lock_path()).await
    }

    pub async fn lock_frontend(&self) -> Result<OwnerLock, StoreError> {
        acquire(self.frontend_lock_path()).await
    }

    /// Point the build tree at the *build target*, and return that commit. The
    /// caller holds the tree lock.
    pub async fn advance_build_tree(&self) -> Result<String, StoreError> {
        self.advance(&ENGINE).await
    }

    /// [`Self::advance_build_tree`] for the frontend tree and its own lock.
    pub async fn advance_frontend_tree(&self) -> Result<String, StoreError> {
        self.advance(&FRONTEND).await
    }

    /// Only files whose content changed are written, so Cargo stays incremental.
    async fn advance(&self, which: &Tree) -> Result<String, StoreError> {
        let target = self.record()?.build_target().to_string();
        let tree = self.root().join(which.folder);
        let admin = self.ensure_worktree(which, &target).await?;
        // The tree's lock is held, so this lock file belongs to a build that died.
        remove_if_there(&admin.join("index.lock"))?;
        let git = TreeGit {
            store: self,
            tree: &tree,
            admin: &admin,
        };
        git.run(&["read-tree", "-u", "--reset", &target]).await?;
        // A build that died can leave files its commit never had.
        let mut clean = vec!["clean", "-ffdq"];
        clean.extend(which.kept.iter().flat_map(|kept| ["-e", *kept]));
        git.run(&clean).await?;
        git.run(&["update-ref", "--no-deref", "HEAD", &target])
            .await?;
        Ok(target)
    }

    /// Make the tree a worktree of the store's repository, and return its
    /// administrative folder. A healthy tree keeps its build output.
    async fn ensure_worktree(&self, which: &Tree, commit: &str) -> Result<PathBuf, StoreError> {
        let tree = self.root().join(which.folder);
        let admin = self.repository().join("worktrees").join(which.folder);
        if tree.join(".git").try_exists()? && admin.join("HEAD").try_exists()? {
            return Ok(admin);
        }
        for leftover in [&tree, &admin] {
            match std::fs::remove_dir_all(leftover) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        let path = tree.to_string_lossy();
        self.git_text(&[
            "worktree",
            "add",
            "--force",
            "--detach",
            "--no-checkout",
            &path,
            commit,
        ])
        .await?;
        Ok(admin)
    }
}

async fn acquire(path: PathBuf) -> Result<OwnerLock, StoreError> {
    let locked = tokio::task::spawn_blocking(move || OwnerLock::acquire(&path)).await;
    Ok(locked.map_err(std::io::Error::other)??)
}

struct TreeGit<'a> {
    store: &'a SourceStore,
    tree: &'a Path,
    admin: &'a Path,
}

impl TreeGit<'_> {
    async fn run(&self, args: &[&str]) -> Result<String, StoreError> {
        let envs = [
            ("GIT_DIR", self.admin.into()),
            ("GIT_WORK_TREE", self.tree.into()),
        ];
        let call = Call {
            envs: &envs,
            dir: Some(self.tree),
            timeout: Some(WHOLE_HISTORY),
            ..Call::default()
        };
        text(args[0], self.store.git_call(args, call).await?)
    }
}

fn remove_if_there(file: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
