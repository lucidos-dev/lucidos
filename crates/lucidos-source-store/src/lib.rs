//! The *source store*: the repository a source install builds from.
//!
//! It lives in the private subtree, so no agent can write it. The checkout
//! stays agent-writable, and nothing read from it is believed as it stands:
//! objects get their ids computed again here, and merges are made again here.

mod access;
mod capture;
mod git;
mod import;
pub mod launch;
mod merge;
mod origin;
mod record;
mod review;
mod tree;
mod trust;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod https_fixture;

#[cfg(test)]
mod tests;

use std::io;
use std::path::{Path, PathBuf};

use lucidos_home::source_builds::{CHECKOUT_FILE, STORES_DIR};
use sha2::{Digest, Sha256};

pub use access::{AccessCheck, AccessFinding, OriginAccess, OriginCredential};
pub use capture::{Candidate, ReviewCommit};
pub use git::{CheckoutGit, OfflineCheckout};
pub use origin::ConfirmedOrigin;
pub use record::{ApprovedWork, LandingKind, MainMove, TrustRecord, Verdict};
pub use review::{Finding, Review};
pub use trust::{Checkout, Standing, Why};

const REPO_DIR: &str = "repo.git";
const SCRATCH_DIR: &str = "tmp";
const ID_LEN: usize = 32;

/// Why the store could not answer. No case trusts a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The checkout's git files do not hold what their ids promise.
    Mismatch(String),
    /// Nothing was learned, so the same call can succeed later.
    Unavailable(String),
    /// The confirmed origin does not let this workspace read it.
    NoAccess(AccessFinding),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Mismatch(why) => write!(f, "the source on disk does not match its commit: {why}"),
            Self::Unavailable(why) => f.write_str(why),
            // The shared review log gets this text, so it names no finding.
            Self::NoAccess(_) => f.write_str("the origin did not let Lucidos read it"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Unavailable(error.to_string())
    }
}

/// The store of one checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStore {
    root: PathBuf,
}

impl SourceStore {
    /// The checkout's store, or `None` while the owner has not set one up.
    pub fn open(checkout: &Path) -> io::Result<Option<Self>> {
        match lucidos_home::private_entry(STORES_DIR) {
            Some(stores) => Self::open_in(&stores, checkout),
            None => Ok(None),
        }
    }

    pub fn open_in(stores: &Path, checkout: &Path) -> io::Result<Option<Self>> {
        let checkout = checkout.canonicalize()?;
        let store = Self {
            root: stores.join(store_id(&checkout)),
        };
        // INVARIANT: The record is written last, so a store without one was
        // never finished and holds no trusted commit.
        if !store.record_path().try_exists()? {
            return Ok(None);
        }
        let named = std::fs::read(store.root.join(CHECKOUT_FILE))?;
        if named != path_bytes(&checkout) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} belongs to another checkout", store.root.display()),
            ));
        }
        Ok(Some(store))
    }

    /// Set up the checkout's store on a commit the owner confirmed.
    pub async fn create(
        checkout_path: &Path,
        checkout: &dyn CheckoutGit,
        confirmed: &str,
    ) -> Result<Self, StoreError> {
        let stores = lucidos_home::ensure_private_entry(STORES_DIR)?;
        Self::create_in(&stores, checkout_path, checkout, confirmed).await
    }

    pub async fn create_in(
        stores: &Path,
        checkout_path: &Path,
        checkout: &dyn CheckoutGit,
        confirmed: &str,
    ) -> Result<Self, StoreError> {
        let store = Self::begin_in(stores, checkout_path, checkout).await?;
        store.finish(checkout, confirmed).await?;
        Ok(store)
    }

    /// The folders and the empty repository of a store. [`Self::open`] finds
    /// nothing until [`Self::finish`] records a confirmed commit.
    pub(crate) async fn begin_in(
        stores: &Path,
        checkout_path: &Path,
        checkout: &dyn CheckoutGit,
    ) -> Result<Self, StoreError> {
        let checkout_path = checkout_path.canonicalize()?;
        let store = Self {
            root: stores.join(store_id(&checkout_path)),
        };
        lucidos_home::ensure_storage_root(&store.root)?;
        let _setup = store.lock().await?;
        if store.record_path().try_exists()? {
            return Ok(store);
        }
        std::fs::create_dir_all(store.scratch())?;
        std::fs::write(store.root.join(CHECKOUT_FILE), path_bytes(&checkout_path))?;
        store.init_repository(checkout).await?;
        Ok(store)
    }

    pub(crate) async fn finish(
        &self,
        checkout: &dyn CheckoutGit,
        confirmed: &str,
    ) -> Result<(), StoreError> {
        let _setup = self.lock().await?;
        if self.record_path().try_exists()? {
            return Ok(());
        }
        self.import(checkout, &[confirmed]).await?;
        self.point_trusted_ref_at(confirmed).await?;
        Ok(self.write_record(&TrustRecord::confirmed(confirmed))?)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn repository(&self) -> PathBuf {
        self.root.join(REPO_DIR)
    }

    fn scratch(&self) -> PathBuf {
        self.root.join(SCRATCH_DIR)
    }

    fn scratch_dir(&self) -> io::Result<tempfile::TempDir> {
        std::fs::create_dir_all(self.scratch())?;
        tempfile::tempdir_in(self.scratch())
    }
}

/// The folder name of a checkout's store, from its real path.
pub fn store_id(real_checkout: &Path) -> String {
    let digest = Sha256::digest(path_bytes(real_checkout));
    let mut id: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    id.truncate(ID_LEN);
    id
}

fn path_bytes(path: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes()
}

/// Whether `text` is a full object id. Anything else could name an option, a
/// ref or a path that the checkout controls.
pub(crate) fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
