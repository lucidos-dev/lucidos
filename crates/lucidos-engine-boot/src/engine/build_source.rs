//! Where the running engine's next build comes from, and who answers git
//! questions about it.

use std::path::{Path, PathBuf};
use std::process::Output;

use lucidos_source_store::SourceStore;

use super::git_ops;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BuildSource {
    /// The owner's stack: a *source store*, which agents cannot write.
    Store(SourceStore),
    /// An engine that runs from the checkout itself. It is the e2e harness's,
    /// or one the owner has not relaunched since the store exists. Agents can
    /// write everything there, so it starts no build.
    Checkout(PathBuf),
}

impl BuildSource {
    pub(crate) fn current() -> Result<Self, String> {
        let checkout = crate::paths::repo_root().map_err(|e| e.to_string())?;
        let tree = crate::paths::build_tree().map_err(|e| e.to_string())?;
        if tree == checkout {
            return Ok(Self::Checkout(checkout));
        }
        match SourceStore::open(&checkout) {
            Ok(Some(store)) => Ok(Self::Store(store)),
            Ok(None) => Err(format!("{} has no source store", checkout.display())),
            Err(e) => Err(format!("cannot open the source store: {e}")),
        }
    }

    pub(crate) async fn git(&self, args: &[&str]) -> Result<Output, String> {
        match self {
            Self::Store(store) => store.read_git(args).await.map_err(|e| e.to_string()),
            Self::Checkout(checkout) => git_ops::git_cmd(args, checkout).await,
        }
    }

    /// The commit a build should compile now: the store's *build target*, or
    /// the checkout's `HEAD`.
    pub(crate) async fn head(&self) -> Option<String> {
        match self {
            Self::Store(store) => Some(store.record().ok()?.build_target().to_string()),
            Self::Checkout(checkout) => git_ops::current_head_sha(checkout).await,
        }
    }

    /// Whether the checkout's `main` holds commits that no build may use yet.
    /// Settle first: a landing is unproven until then.
    pub(crate) async fn main_waits_for_the_owner(&self) -> bool {
        let Self::Store(store) = self else {
            return false;
        };
        let (Ok(record), Ok(checkout)) = (store.record(), crate::paths::repo_root()) else {
            return false;
        };
        git_ops::branch_head_sha(&checkout, "main")
            .await
            .is_some_and(|main| main != record.trusted_main)
    }
}

impl From<&Path> for BuildSource {
    fn from(checkout: &Path) -> Self {
        Self::Checkout(checkout.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_source_store::OfflineCheckout;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn a_store_answers_for_its_target_whatever_the_checkout_holds() {
        let scratch = tempfile::tempdir().unwrap();
        let (stores, checkout) = (scratch.path().join("stores"), scratch.path().join("repo"));
        for folder in [&stores, &checkout] {
            std::fs::create_dir(folder).unwrap();
        }
        git(&checkout, &["init", "-q", "-b", "main"]);
        git(&checkout, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let one = git(&checkout, &["rev-parse", "HEAD"]);
        let offline = OfflineCheckout(checkout.clone());
        let store = SourceStore::create_in(&stores, &checkout, &offline, &one)
            .await
            .unwrap();
        git(
            &checkout,
            &["commit", "-q", "--allow-empty", "-m", "planted"],
        );
        let planted = git(&checkout, &["rev-parse", "HEAD"]);

        let protected = BuildSource::Store(store);
        assert_eq!(protected.head().await, Some(one));
        let known = protected
            .git(&["cat-file", "-e", &planted])
            .await
            .unwrap()
            .status;
        assert!(!known.success(), "the store read the checkout");

        let in_place = BuildSource::from(checkout.as_path());
        assert_eq!(in_place.head().await, Some(planted));
    }
}
