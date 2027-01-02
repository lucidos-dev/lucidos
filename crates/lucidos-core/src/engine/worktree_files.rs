//! The engine's own reads and writes in a worktree. An agent owns its worktree,
//! so each one goes through a *pinned path* (`docs/glossary.md`).

use std::io;
use std::path::{Path, PathBuf};

use super::worktree_artifacts::WORKTREE_WORKSPACE_MARKER;
use crate::core::agent_sandbox::FileAccessCheck;
use crate::core::pinned_path::PinnedPath;
use crate::core::worktree_pin::pin_in_worktree;

/// Tag `worktree` as this workspace's, so recovery finds it after a restart. An
/// external repository's id goes on the second line.
pub async fn write_marker(
    workspace: &Path,
    worktree: &Path,
    repo_id: Option<&str>,
) -> io::Result<()> {
    let owner = workspace.to_string_lossy();
    let text = match repo_id {
        Some(id) => format!("{owner}\n{id}"),
        None => owner.into_owned(),
    };
    in_background(workspace, worktree, move |workspace, worktree| {
        let folder = pin_in_worktree(workspace, worktree, Path::new(""))?;
        FileAccessCheck::for_worktrees_of(workspace)
            .check_pinned_write(&folder)
            .map_err(denied)?;
        // A missing worktree stays missing: the write below would create it.
        folder.open_folder()?;
        marker_in(&folder)?.write_atomic(text.as_bytes())
    })
    .await
}

pub async fn read_marker(workspace: &Path, worktree: &Path) -> io::Result<String> {
    in_background(workspace, worktree, |workspace, worktree| {
        let folder = pin_in_worktree(workspace, worktree, Path::new(""))?;
        read_allowed(workspace, &marker_in(&folder)?)
    })
    .await
}

/// The text of `rel`, a file the agent may have written.
pub async fn read_in_worktree(workspace: &Path, worktree: &Path, rel: &Path) -> io::Result<String> {
    let rel = rel.to_path_buf();
    in_background(workspace, worktree, move |workspace, worktree| {
        read_allowed(workspace, &pin_in_worktree(workspace, worktree, &rel)?)
    })
    .await
}

fn marker_in(folder: &PinnedPath) -> io::Result<PinnedPath> {
    folder
        .child(WORKTREE_WORKSPACE_MARKER.as_ref())
        .ok_or_else(|| io::Error::other("the marker is not a file name"))
}

fn read_allowed(workspace: &Path, pinned: &PinnedPath) -> io::Result<String> {
    FileAccessCheck::for_workspace(workspace)
        .check_pinned_read(pinned)
        .map_err(denied)?;
    pinned.read_to_string()
}

fn denied(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

async fn in_background<T: Send + 'static>(
    workspace: &Path,
    worktree: &Path,
    work: impl FnOnce(&Path, &Path) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (workspace, worktree): (PathBuf, PathBuf) = (workspace.into(), worktree.into());
    tokio::task::spawn_blocking(move || work(&workspace, &worktree))
        .await
        .map_err(io::Error::other)?
}
