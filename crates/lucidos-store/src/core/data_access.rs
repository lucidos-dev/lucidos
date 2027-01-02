//! Opens a workspace's `data/` paths for the engine's own writes and serving.
//! Each function hands out a *pinned path* (`docs/glossary.md`).

use std::cell::OnceCell;
use std::io;
use std::path::{Path, PathBuf};

use super::agent_sandbox::FileAccessCheck;
use super::contained_path::{pin_data_contained, pin_data_entry, pin_entry};
use super::git_metadata::{refuse_git_dir, refuse_git_dir_removal};
use super::pinned_path::PinnedPath;
use super::DATA_DIR;
use crate::paths::gateway_data_dirs;
use crate::paths::registered_workspace_dirs;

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

/// INVARIANT: A private path lies outside every workspace. So the policy can
/// only hide a path that left this workspace's own `data/`, which takes a
/// `data` folder that is itself a link.
pub fn check_data_read(workspace: &Path, pinned: &PinnedPath) -> io::Result<()> {
    if pinned.real().starts_with(workspace.join(DATA_DIR)) {
        return Ok(());
    }
    let access = FileAccessCheck::for_workspace(workspace);
    access.check_pinned_read(pinned).map_err(denied)
}

pub fn check_data_write(workspace: &Path, pinned: &PinnedPath) -> io::Result<()> {
    WriteAccess::of(workspace).check_write(pinned)
}

/// Judge the name a delete removes, never the target of a final link.
pub fn check_data_removal(workspace: &Path, pinned: &PinnedPath) -> io::Result<()> {
    WriteAccess::of(workspace).check_removal(pinned)
}

/// Read a knowhow file, an intent or the user profile. These may link outside
/// `data/`, because a user may keep notes elsewhere. INVARIANT: An agent sees
/// the text, so a target the policy hides from agents is refused.
pub fn read_note(access: &FileAccessCheck, path: &Path) -> io::Result<String> {
    let pinned = PinnedPath::resolve(path)?;
    access.check_pinned_read(&pinned).map_err(denied)?;
    pinned.read_to_string()
}

/// What the engine may write for the agents of one workspace. It reads the
/// workspaces of this machine once, for a caller that writes many files.
///
/// INVARIANT: Inside `own`, its `data/`, only another workspace is closed.
/// Everywhere else the policy decides.
pub(super) struct WriteAccess {
    workspace: PathBuf,
    own: PathBuf,
    inner: OnceCell<Vec<PathBuf>>,
    policy: OnceCell<FileAccessCheck>,
}

impl WriteAccess {
    pub(super) fn of(workspace: &Path) -> Self {
        let real = workspace.canonicalize();
        Self {
            workspace: workspace.to_path_buf(),
            own: real.as_deref().unwrap_or(workspace).join(DATA_DIR),
            inner: OnceCell::new(),
            policy: OnceCell::new(),
        }
    }

    pub(super) fn check_write(&self, pinned: &PinnedPath) -> io::Result<()> {
        self.judge_write(pinned).map_err(denied)
    }

    /// The error says why the write is refused. It is never a failure of the disk.
    pub(super) fn judge_write(&self, pinned: &PinnedPath) -> Result<(), String> {
        refuse_git_dir(&self.git_roots(), pinned)?;
        let real = pinned.real();
        if real.starts_with(&self.own) && !self.inner().iter().any(|ws| real.starts_with(ws)) {
            return Ok(());
        }
        self.policy().check_pinned_write(pinned)
    }

    /// A folder is removed with everything in it, so a workspace below counts.
    fn check_removal(&self, pinned: &PinnedPath) -> io::Result<()> {
        refuse_git_dir_removal(&self.git_roots(), pinned).map_err(denied)?;
        let entry = pinned.entry().unwrap_or(pinned.real());
        let meets = |ws: &PathBuf| entry.starts_with(ws) || ws.starts_with(entry);
        if entry.starts_with(&self.own) && !self.inner().iter().any(meets) {
            return Ok(());
        }
        self.policy().check_pinned_remove(pinned).map_err(denied)
    }

    fn git_roots(&self) -> [&Path; 2] {
        [&self.workspace, &self.own]
    }

    /// The registered workspaces that lie inside `own`, or are `own` itself.
    fn inner(&self) -> &[PathBuf] {
        self.inner.get_or_init(|| {
            registered_workspace_dirs(&gateway_data_dirs())
                .iter()
                .filter_map(|ws| ws.canonicalize().ok())
                .filter(|ws| ws.starts_with(&self.own))
                .collect()
        })
    }

    fn policy(&self) -> &FileAccessCheck {
        self.policy
            .get_or_init(|| FileAccessCheck::for_workspace(&self.workspace))
    }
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
