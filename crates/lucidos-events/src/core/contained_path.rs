use super::pinned_path::PinnedPath;
use std::path::{Path, PathBuf};

pub fn join_contained(root: &Path, rel: &str) -> Option<PathBuf> {
    pin_contained(root, rel).map(|pinned| pinned.named().to_path_buf())
}

/// INVARIANT: `data_dir.join(rel)`, or `None` when a symlink carries it out of the
/// top-level tree it is filed under. A link in `artifacts/` must reach neither
/// a host file nor `data/.env`. The tree itself must not link out of `data/`:
/// only the whole `data/` moves, never one tree alone.
pub fn join_data_contained(data_dir: &Path, rel: &str) -> Option<PathBuf> {
    pin_data_contained(data_dir, rel).map(|pinned| pinned.named().to_path_buf())
}

/// [`join_contained`], ready to open. The engine opens an agent's path only this
/// way, because an agent can swap a link in after a check.
pub fn pin_contained(root: &Path, rel: impl AsRef<Path>) -> Option<PinnedPath> {
    PinnedPath::within(&real_root(root)?, root.join(rel))
}

/// [`join_data_contained`], ready to open.
pub fn pin_data_contained(data_dir: &Path, rel: impl AsRef<Path>) -> Option<PinnedPath> {
    let mut parts = rel.as_ref().components();
    let tree = parts
        .next()
        .map_or(Path::new(""), |tree| Path::new(tree.as_os_str()));
    let tree_root = PinnedPath::within(&real_root(data_dir)?, data_dir.join(tree))?;
    let within = parts.as_path();
    if within.as_os_str().is_empty() {
        return Some(tree_root);
    }
    pin_under(&tree_root, within)
}

/// A path held to a folder that is already pinned, so the folder cannot move
/// between the two checks.
pub fn pin_under(folder: &PinnedPath, rel: impl AsRef<Path>) -> Option<PinnedPath> {
    PinnedPath::within(folder.real(), folder.named().join(rel))
}

/// The entry `rel` itself, ready to delete. A link as its final name is pinned
/// as the link, so removing it never reaches the target.
pub fn pin_entry(root: &Path, rel: impl AsRef<Path>) -> Option<PinnedPath> {
    let rel = rel.as_ref();
    pin_contained(root, rel.parent()?)?.child(rel.file_name()?)
}

/// [`pin_entry`] for a path under `data/`, held to its own top-level tree.
pub fn pin_data_entry(data_dir: &Path, rel: impl AsRef<Path>) -> Option<PinnedPath> {
    let rel = rel.as_ref();
    let folder = rel.parent().filter(|f| !f.as_os_str().is_empty())?;
    pin_data_contained(data_dir, folder)?.child(rel.file_name()?)
}

const MAX_DANGLING_HOPS: u8 = 8;

/// `None` for a root that is itself a dangling link.
fn real_root(root: &Path) -> Option<PathBuf> {
    match root.canonicalize() {
        Ok(real) => Some(real),
        Err(_) if std::fs::symlink_metadata(root).is_ok() => None,
        Err(_) => follow_links(root),
    }
}

/// Where `path` leads once every link is followed, whether or not it exists.
pub(super) fn follow_links(path: &Path) -> Option<PathBuf> {
    follow(path, MAX_DANGLING_HOPS)
}

fn follow(path: &Path, hops_left: u8) -> Option<PathBuf> {
    // INVARIANT: A trailing `/` or `/.` would make the lstat below follow a final link.
    let path: PathBuf = path.components().collect();
    let path = path.as_path();
    if climbs_out_of_missing_dir(path) {
        return None;
    }
    for candidate in path.ancestors() {
        let Ok(meta) = std::fs::symlink_metadata(candidate) else {
            continue;
        };
        let rest = path.strip_prefix(candidate).unwrap_or(Path::new(""));
        if let Ok(resolved) = candidate.canonicalize() {
            return Some(resolved.join(rest).components().collect());
        }
        if !meta.file_type().is_symlink() || hops_left == 0 {
            return None;
        }
        let target = std::fs::read_link(candidate).ok()?;
        let base = candidate.parent().unwrap_or(Path::new("/"));
        return follow(&base.join(target).join(rest), hops_left - 1);
    }
    None
}

fn climbs_out_of_missing_dir(path: &Path) -> bool {
    let mut prefix = PathBuf::new();
    let mut missing = false;
    for component in path.components() {
        prefix.push(component);
        if component == std::path::Component::ParentDir && missing {
            return true;
        }
        if !missing && std::fs::symlink_metadata(&prefix).is_err() {
            missing = true;
        }
    }
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("data/artifacts");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::fs::write(root.join("note.md"), "note").unwrap();
        Fixture {
            _tmp: tmp,
            root,
            outside,
        }
    }

    #[test]
    fn a_plain_file_and_a_missing_one_stay_inside() {
        let f = fixture();
        assert!(join_contained(&f.root, "note.md").is_some());
        assert!(join_contained(&f.root, "missing.md").is_some());
        assert!(join_contained(&f.root, "new/dir/shot.png").is_some());
    }

    #[test]
    fn a_file_link_out_of_the_root_is_refused() {
        let f = fixture();
        symlink(f.outside.join("secret.txt"), f.root.join("leak")).unwrap();
        assert!(join_contained(&f.root, "leak").is_none());
    }

    #[test]
    fn a_directory_link_out_of_the_root_is_refused_for_reads_and_writes() {
        let f = fixture();
        symlink(&f.outside, f.root.join("dir")).unwrap();
        assert!(join_contained(&f.root, "dir/secret.txt").is_none());
        assert!(join_contained(&f.root, "dir/not-yet/shot.png").is_none());
    }

    #[test]
    fn a_dangling_link_out_of_the_root_is_refused() {
        let f = fixture();
        symlink(f.outside.join("not-yet.png"), f.root.join("shot.png")).unwrap();
        assert!(join_contained(&f.root, "shot.png").is_none());
    }

    #[test]
    fn a_dangling_link_that_stays_inside_the_root_is_allowed() {
        let f = fixture();
        std::fs::create_dir_all(f.root.join("docs")).unwrap();
        symlink("../build/out.md", f.root.join("docs/latest")).unwrap();
        assert!(join_contained(&f.root, "docs/latest").is_some());
    }

    #[test]
    fn a_dangling_link_that_climbs_out_of_a_missing_dir_is_refused() {
        let f = fixture();
        symlink("missing/../../../outside/x", f.root.join("sneaky")).unwrap();
        assert!(join_contained(&f.root, "sneaky").is_none());
    }

    #[test]
    fn a_trailing_slash_never_hides_a_dangling_link() {
        let f = fixture();
        symlink(f.outside.join("made"), f.root.join("ts")).unwrap();
        symlink("ts/", f.root.join("tl")).unwrap();
        symlink("ts/.", f.root.join("td")).unwrap();
        assert!(join_contained(&f.root, "ts/").is_none());
        assert!(join_contained(&f.root, "tl").is_none());
        assert!(join_contained(&f.root, "td").is_none());
    }

    #[test]
    fn a_dangling_link_loop_is_refused() {
        let f = fixture();
        symlink("b", f.root.join("a")).unwrap();
        symlink("a", f.root.join("b")).unwrap();
        assert!(join_contained(&f.root, "a").is_none());
    }

    #[test]
    fn a_link_that_stays_inside_the_root_is_served() {
        let f = fixture();
        symlink(f.root.join("note.md"), f.root.join("alias.md")).unwrap();
        assert!(join_contained(&f.root, "alias.md").is_some());
    }

    #[test]
    fn a_root_behind_a_symlink_still_serves_its_own_files() {
        let f = fixture();
        let linked_root = f.outside.join("linked-root");
        symlink(&f.root, &linked_root).unwrap();
        assert!(join_contained(&linked_root, "note.md").is_some());
    }

    #[test]
    fn a_data_path_stays_inside_its_own_tree() {
        let f = fixture();
        let data = f.root.parent().unwrap();
        std::fs::write(data.join(".env"), "KEY=1").unwrap();
        symlink(data.join(".env"), f.root.join("env")).unwrap();

        assert!(join_data_contained(data, "artifacts/note.md").is_some());
        assert!(join_data_contained(data, "artifacts/env").is_none());
        assert!(join_data_contained(data, "artifacts").is_some());
        let linked_out = f.outside.join("linked-out");
        std::fs::create_dir_all(&linked_out).unwrap();
        symlink(&linked_out, data.join("knowhow")).unwrap();
        assert!(join_data_contained(data, "knowhow").is_none());
        assert!(join_data_contained(data, "knowhow/how-to.md").is_none());
    }

    #[test]
    fn a_missing_root_holds_nothing_to_escape_through() {
        let f = fixture();
        assert!(join_contained(&f.root.join("absent"), "x.md").is_some());
        let dangling_root = f.root.join("dangling-root");
        symlink(f.outside.join("nowhere"), &dangling_root).unwrap();
        assert!(join_contained(&dangling_root, "x.md").is_none());
    }
}
