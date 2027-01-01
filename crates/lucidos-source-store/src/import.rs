//! Moving commits from the checkout into the store.
//!
//! The checkout's git packs them inside the sandbox. The store then computes
//! every id again, so a swapped object cannot arrive under its old id.

use std::fs::File;
use std::io::{Seek, Write};

use crate::git::{failed, stderr, Call, CheckoutGit, QUICK, WHOLE_HISTORY};
use crate::{is_object_id, SourceStore, StoreError};

impl SourceStore {
    pub(crate) async fn import(
        &self,
        checkout: &dyn CheckoutGit,
        commits: &[&str],
    ) -> Result<(), StoreError> {
        let mut wanted = Vec::new();
        for commit in commits {
            if !is_object_id(commit) {
                return Err(StoreError::Mismatch(format!(
                    "{commit:?} is not a commit id"
                )));
            }
            if !self.holds(commit).await? {
                wanted.push(*commit);
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let mut revs = tempfile::tempfile_in(self.scratch())?;
        for commit in &wanted {
            writeln!(revs, "{commit}")?;
        }
        writeln!(revs, "--not")?;
        for commit in self.shared_with(checkout).await? {
            writeln!(revs, "{commit}")?;
        }
        revs.rewind()?;
        let mut pack = tempfile::tempfile_in(self.scratch())?;
        self.pack_checkout(checkout, revs, pack.try_clone()?)
            .await?;
        pack.rewind()?;
        // INVARIANT: `--strict` also refuses a pack that links to an object
        // neither side holds. A swapped object leaves exactly that hole.
        let call = Call {
            stdin: Some(pack),
            timeout: Some(WHOLE_HISTORY),
            ..Call::default()
        };
        let out = self
            .git_call(&["index-pack", "--strict", "--stdin"], call)
            .await?;
        if !out.status.success() {
            return Err(StoreError::Mismatch(stderr(&out)));
        }
        for commit in wanted {
            if !self.holds(commit).await? {
                return Err(StoreError::Mismatch(format!(
                    "the checkout holds no commit whose content matches {commit}"
                )));
            }
        }
        Ok(())
    }

    async fn pack_checkout(
        &self,
        checkout: &dyn CheckoutGit,
        revs: File,
        pack: File,
    ) -> Result<(), StoreError> {
        let out = checkout
            .git(
                &[
                    "--no-replace-objects",
                    "pack-objects",
                    "--revs",
                    "--stdout",
                    "--delta-base-offset",
                    "-q",
                ],
                Some(revs),
                Some(pack),
                WHOLE_HISTORY,
            )
            .await
            .map_err(StoreError::Unavailable)?;
        if out.status.success() {
            return Ok(());
        }
        Err(StoreError::Mismatch(stderr(&out)))
    }

    pub(crate) async fn holds(&self, commit: &str) -> Result<bool, StoreError> {
        let named = format!("{commit}^{{commit}}");
        let out = self.git(&["cat-file", "-e", &named]).await?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1 | 128) => Ok(false),
            _ => Err(failed("cat-file", &out)),
        }
    }

    /// The store's own commits that the checkout holds too, so a pack leaves
    /// their history out.
    async fn shared_with(&self, checkout: &dyn CheckoutGit) -> Result<Vec<String>, StoreError> {
        let refs = self
            .git_text(&["for-each-ref", "--format=%(objectname)", "refs/lucidos"])
            .await?;
        let mut shared = Vec::new();
        for commit in refs.lines() {
            let named = format!("{commit}^{{commit}}");
            let out = checkout
                .git(&["cat-file", "-e", &named], None, None, QUICK)
                .await
                .map_err(StoreError::Unavailable)?;
            if out.status.success() {
                shared.push(commit.to_string());
            }
        }
        Ok(shared)
    }

    pub(crate) async fn is_ancestor(&self, older: &str, newer: &str) -> Result<bool, StoreError> {
        let out = self
            .git(&["merge-base", "--is-ancestor", older, newer])
            .await?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failed("merge-base", &out)),
        }
    }
}
