//! Pins the engine's own path in a worktree. An agent owns its worktree, so it
//! can swap any name there for a link (`docs/glossary.md`, *pinned path*).

use std::io;
use std::path::Path;

use super::contained_path::{pin_contained, pin_under};
use super::pinned_path::PinnedPath;

/// INVARIANT: An agent can replace its whole worktree folder with a link. So the
/// bound is the workspace's `worktrees/`, which it cannot replace. Only a
/// worktree that lives elsewhere is bound to its own folder. The names below the
/// bound are taken as they stand, so another thread's worktree is refused too.
pub fn pin_in_worktree(workspace: &Path, worktree: &Path, rel: &Path) -> io::Result<PinnedPath> {
    let shared = workspace.join(crate::paths::WORKTREES_SUBPATH);
    let real = shared.canonicalize().unwrap_or_else(|_| shared.clone());
    let inside = [&shared, &real]
        .into_iter()
        .find_map(|root| Some((root.as_path(), worktree.strip_prefix(root).ok()?)));
    let (root, within) = inside.unwrap_or((worktree, Path::new("")));
    pin_contained(root, "")
        .and_then(|root| {
            within
                .iter()
                .try_fold(root, |folder, name| folder.child(name))
        })
        .and_then(|folder| pin_under(&folder, rel))
        .ok_or_else(|| leads_out(worktree))
}

/// [`pin_in_worktree`] for a name the engine replaces or removes. A link that
/// stands at `rel` is pinned as the link and never followed.
pub fn pin_worktree_entry(workspace: &Path, worktree: &Path, rel: &Path) -> io::Result<PinnedPath> {
    let folder = rel.parent().unwrap_or(Path::new(""));
    pin_in_worktree(workspace, worktree, folder)?
        .child(rel.file_name().unwrap_or_default())
        .ok_or_else(|| leads_out(worktree))
}

fn leads_out(worktree: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} links out of its folder", worktree.display()),
    )
}
