//! Opens a workspace's `data/` paths for the engine's own writes and serving.
//! Each function hands out a *pinned path* (`docs/glossary.md`).

use std::io;
use std::path::Path;

use super::agent_sandbox::FileAccessCheck;
use super::contained_path::{pin_data_contained, pin_data_entry, pin_entry};
use super::git_metadata::{refuse_git_dir, refuse_git_dir_removal};
use super::pinned_path::PinnedPath;
use super::DATA_DIR;

pub fn pin_data_read(workspace: &Path, rel: &str) -> io::Result<PinnedPath> {
    let pinned = pin_data_contained(&workspace.join(DATA_DIR), rel).ok_or_else(|| escapes(rel))?;
    check_data_read(workspace, &pinned)?;
    Ok(pinned)
}

pub fn pin_data_write(workspace: &Path, rel: &str) -> io::Result<PinnedPath> {
    let pinned = pin_data_contained(&workspace.join(DATA_DIR), rel).ok_or_else(|| escapes(rel))?;
    check_data_write(workspace, &pinned)?;
    Ok(pinned)
}

/// The entry `rel` itself, for a delete. A link there is pinned as the link.
pub fn pin_data_removal(workspace: &Path, rel: &str) -> io::Result<PinnedPath> {
    let pinned = pin_data_entry(&workspace.join(DATA_DIR), rel).ok_or_else(|| escapes(rel))?;
    check_data_removal(workspace, &pinned)?;
    Ok(pinned)
}

/// The entry `repo_path` itself, for a commit. The policy is not asked here,
/// because committing a link never reads its target.
pub(super) fn pin_committed(workspace: &Path, repo_path: &Path) -> io::Result<PinnedPath> {
    let data = workspace.join(DATA_DIR);
    let pinned = match repo_path.strip_prefix(DATA_DIR) {
        Ok(rel) if rel.components().count() > 1 => pin_data_entry(&data, rel),
        Ok(rel) if rel.components().count() == 1 => pin_entry(&data, rel),
        _ => pin_entry(workspace, repo_path),
    };
    pinned.ok_or_else(|| escapes(&repo_path.to_string_lossy()))
}

pub fn check_data_read(workspace: &Path, pinned: &PinnedPath) -> io::Result<()> {
    check(workspace, pinned.real(), |access| {
        access.check_pinned_read(pinned)
    })
}

pub fn check_data_write(workspace: &Path, pinned: &PinnedPath) -> io::Result<()> {
    refuse_git_dir(&[workspace, &workspace.join(DATA_DIR)], pinned).map_err(denied)?;
    check(workspace, pinned.real(), |access| {
        access.check_pinned_write(pinned)
    })
}

/// Judge the name a delete removes, never the target of a final link.
pub fn check_data_removal(workspace: &Path, pinned: &PinnedPath) -> io::Result<()> {
    refuse_git_dir_removal(&[workspace, &workspace.join(DATA_DIR)], pinned).map_err(denied)?;
    check(
        workspace,
        pinned.entry().unwrap_or(pinned.real()),
        |access| access.check_pinned_remove(pinned),
    )
}

/// Read a knowhow file, an intent or the user profile. These may link outside
/// `data/`, because a user may keep notes elsewhere. INVARIANT: An agent sees
/// the text, so a target the policy hides from agents is refused.
pub fn read_note(access: &FileAccessCheck, path: &Path) -> io::Result<String> {
    let pinned = PinnedPath::resolve(path)?;
    access.check_pinned_read(&pinned).map_err(denied)?;
    pinned.read_to_string()
}

/// INVARIANT: A private path lies outside every workspace. So the policy can
/// only refuse a path that left this workspace's own `data/`, which takes a
/// `data` folder that is itself a link.
fn check(
    workspace: &Path,
    real: &Path,
    judge: impl FnOnce(&FileAccessCheck) -> Result<(), String>,
) -> io::Result<()> {
    if real.starts_with(workspace.join(DATA_DIR)) {
        return Ok(());
    }
    judge(&FileAccessCheck::for_workspace(workspace)).map_err(denied)
}

fn denied(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

fn escapes(rel: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("'{rel}' resolves outside its tree through a symlink"),
    )
}
