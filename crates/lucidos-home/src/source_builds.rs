//! Where a source install keeps the files it builds and runs, so agents cannot
//! write them. `lucidos-source-store` fills these folders. This module only
//! names them, for the crates that must not depend on it.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const STORES_DIR: &str = "source-builds";

/// The file in a store that names the owner's checkout.
pub const CHECKOUT_FILE: &str = "checkout";

/// The file in a store that names the commits it may build. It is written last,
/// so a store without one was never finished.
pub const RECORD_FILE: &str = "trusted.json";

/// The folder in a store that engine builds compile and start from.
pub const BUILD_TREE_DIR: &str = "tree";

pub const LAUNCH_DIR: &str = ".launch";

/// The folder in a store that frontend builds compile. It follows every trusted
/// commit, and never waits for an engine build.
pub const FRONTEND_TREE_DIR: &str = "frontend";

/// The folder in a store that holds each published frontend, by commit.
pub const DISTS_DIR: &str = "dists";

/// The store that holds `path`, or `None` for a path outside every store.
pub fn store_holding(path: &Path) -> Option<PathBuf> {
    store_in(&crate::private_entry(STORES_DIR)?, path)
}

/// INVARIANT: A replaced program has no path of its own any more, so the
/// nearest folder that still exists decides.
fn store_in(stores: &Path, path: &Path) -> Option<PathBuf> {
    let stores = stores.canonicalize().ok()?;
    let real = path.ancestors().find_map(|dir| dir.canonicalize().ok())?;
    let store = real.strip_prefix(&stores).ok()?.components().next()?;
    Some(stores.join(store))
}

/// The finished store of `checkout`, found without `lucidos-source-store`.
pub fn store_of(checkout: &Path) -> io::Result<Option<PathBuf>> {
    match crate::private_entry(STORES_DIR) {
        Some(stores) => store_of_in(&stores, checkout),
        None => Ok(None),
    }
}

fn store_of_in(stores: &Path, checkout: &Path) -> io::Result<Option<PathBuf>> {
    let checkout = checkout.canonicalize()?;
    let entries = match std::fs::read_dir(stores) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let store = entry?.path();
        if store.join(RECORD_FILE).try_exists()? && checkout_of(&store)? == checkout {
            return Ok(Some(store));
        }
    }
    Ok(None)
}

/// The checkout that `tree` was built from. A tree outside every store is its
/// own checkout.
pub fn checkout_behind(tree: PathBuf) -> io::Result<PathBuf> {
    match store_holding(&tree) {
        Some(store) => checkout_of(&store),
        None => Ok(tree),
    }
}

/// The checkout that `store` builds.
pub fn checkout_of(store: &Path) -> io::Result<PathBuf> {
    let file = store.join(CHECKOUT_FILE);
    let bytes = std::fs::read(&file)
        .map_err(|e| io::Error::new(e.kind(), format!("cannot read {}: {e}", file.display())))?;
    Ok(PathBuf::from(OsStr::from_bytes(&bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_belongs_to_the_store_above_it() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        let stores = top.join(STORES_DIR);
        let store = stores.join("abc");
        let launch = store.join("tree/.launch/debug/plain");
        std::fs::create_dir_all(&launch).unwrap();
        std::fs::write(store.join(CHECKOUT_FILE), "/home/u/lucidos").unwrap();

        for path in [
            launch.join("lucidos-engine"),
            launch.clone(),
            launch.join("lucidos-engine (deleted)"),
            store.clone(),
        ] {
            assert_eq!(store_in(&stores, &path), Some(store.clone()), "{path:?}");
        }
        assert_eq!(checkout_of(&store).unwrap(), Path::new("/home/u/lucidos"));
        for path in [top.clone(), stores.clone(), top.join("checkout/.launch")] {
            assert_eq!(store_in(&stores, &path), None, "{path:?}");
        }
    }

    #[test]
    fn a_link_into_a_store_or_out_of_it_counts_where_it_leads() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        let stores = top.join(STORES_DIR);
        let store = stores.join("abc");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir(top.join("checkout")).unwrap();
        std::os::unix::fs::symlink(&store, top.join("inward")).unwrap();
        std::os::unix::fs::symlink(top.join("checkout"), store.join("outward")).unwrap();
        assert_eq!(
            store_in(&stores, &top.join("inward/x")),
            Some(store.clone())
        );
        assert_eq!(store_in(&stores, &store.join("outward/x")), None);
    }

    #[test]
    fn a_checkout_has_a_store_once_its_record_exists() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        let (stores, checkout) = (top.join(STORES_DIR), top.join("checkout"));
        let store = stores.join("abc");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(store.join(CHECKOUT_FILE), checkout.as_os_str().as_bytes()).unwrap();
        assert_eq!(store_of_in(&stores, &checkout).unwrap(), None);
        std::fs::write(store.join(RECORD_FILE), "{}").unwrap();
        assert_eq!(store_of_in(&stores, &checkout).unwrap(), Some(store));
        assert_eq!(store_of_in(&stores, &top).unwrap(), None);
    }

    #[test]
    fn a_machine_without_stores_holds_nothing() {
        let stores = Path::new("/nowhere/stores");
        assert_eq!(store_in(stores, Path::new("/")), None);
        assert_eq!(store_of_in(stores, Path::new("/")).unwrap(), None);
    }
}
