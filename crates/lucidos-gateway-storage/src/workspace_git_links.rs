//! Repair reciprocal Git links without loading repository configuration.
use crate::worktree_records::exists;
use lucidos_gateway_base::BoxError;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

struct Roots<'a> {
    recorded: &'a Path,
    source: &'a Path,
    target: &'a Path,
}

impl Roots<'_> {
    fn rebase(&self, path: &Path) -> PathBuf {
        for old in [self.recorded, self.source] {
            if let Ok(suffix) = path.strip_prefix(old) {
                return self.target.join(suffix);
            }
        }
        path.to_owned()
    }

    fn old_location(&self, path: &Path) -> PathBuf {
        path.strip_prefix(self.target)
            .map(|suffix| self.source.join(suffix))
            .unwrap_or_else(|_| path.to_owned())
    }
}

const POINTER_PREFIX: &[u8] = b"gitdir: ";

/// The record path in the contents of a worktree's `.git` file.
fn pointer(contents: &[u8]) -> Result<&Path, BoxError> {
    link_path(
        contents
            .strip_prefix(POINTER_PREFIX)
            .ok_or("invalid Git worktree pointer")?,
    )
}

/// Where a pointer can lead, before and after the workspace moved.
fn candidates(roots: &Roots<'_>, worktree: &Path, pointer: &Path) -> [PathBuf; 2] {
    [
        joined(worktree, pointer),
        roots.rebase(&joined(&roots.old_location(worktree), pointer)),
    ]
}

/// The record a worktree points at, when the system says it does not exist.
/// Any other failure to look is an error, because it proves nothing.
pub(crate) fn missing_record(
    recorded: &Path,
    source: &Path,
    target: &Path,
    worktree: &Path,
) -> Result<Option<PathBuf>, BoxError> {
    let dot_git = worktree.join(".git");
    match fs::symlink_metadata(&dot_git) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let roots = Roots {
        recorded,
        source,
        target,
    };
    let [here, moved] = candidates(&roots, worktree, pointer(&control_file(&dot_git)?)?);
    let found = exists(&here)? || exists(&moved)?;
    Ok((!found).then_some(moved))
}

struct Link {
    path: PathBuf,
    old: Vec<u8>,
    new: Vec<u8>,
}

pub(crate) fn control_file(path: &Path) -> Result<Vec<u8>, BoxError> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > 16 * 1024 {
        return Err(format!("invalid Git link: {}", path.display()).into());
    }
    Ok(fs::read(path)?)
}

pub(crate) fn link_path(bytes: &[u8]) -> Result<&Path, BoxError> {
    if bytes.is_empty() || bytes.contains(&0) {
        return Err("invalid Git link path".into());
    }
    Ok(Path::new(std::ffi::OsStr::from_bytes(
        bytes.strip_suffix(b"\n").unwrap_or(bytes),
    )))
}

pub(crate) fn joined(base: &Path, path: &Path) -> PathBuf {
    let mut joined = PathBuf::new();
    for part in base.join(path).components() {
        if part == Component::ParentDir {
            joined.pop();
        } else {
            joined.push(part);
        }
    }
    joined
}

fn relative_to(base: &Path, path: &Path) -> PathBuf {
    let common = base
        .components()
        .zip(path.components())
        .take_while(|(a, b)| a == b)
        .count();
    base.components()
        .skip(common)
        .map(|_| Component::ParentDir)
        .chain(path.components().skip(common))
        .collect()
}

pub(crate) fn link_contents(prefix: &[u8], previous: &Path, base: &Path, target: &Path) -> Vec<u8> {
    let path = if previous.is_relative() {
        relative_to(base, target)
    } else {
        target.to_owned()
    };
    [prefix, path.as_os_str().as_bytes(), b"\n"].concat()
}

fn worktree_links(
    roots: &Roots<'_>,
    anchors: &mut Vec<Link>,
    worktree: &Path,
) -> Result<(), BoxError> {
    let dot_git = worktree.join(".git");
    match fs::symlink_metadata(&dot_git) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(meta) if meta.is_symlink() => {
            return Err(format!("Git directory is a symlink: {}", dot_git.display()).into())
        }
        Ok(_) => {}
    }
    let forward = control_file(&dot_git)?;
    let prefix = POINTER_PREFIX;
    let pointer = pointer(&forward)?;
    for candidate in candidates(roots, worktree, pointer) {
        let admin = match candidate.canonicalize() {
            Ok(admin) if fs::symlink_metadata(&candidate)?.is_dir() => admin,
            Ok(_) => return Err("Git worktree record is not a physical directory".into()),
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let parent = admin.parent().ok_or("invalid Git worktree record")?;
        if parent.file_name().is_none_or(|name| name != "worktrees") {
            // A submodule or separate Git directory has no reciprocal worktree link.
            control_file(&admin.join("HEAD"))?;
            anchors.push(Link {
                path: dot_git,
                new: link_contents(prefix, pointer, worktree, &admin),
                old: forward,
            });
            return Ok(());
        }
        let common = control_file(&admin.join("commondir"))?;
        if admin.join(link_path(&common)?).canonicalize()?.as_path()
            != parent.parent().ok_or("missing Git common directory")?
        {
            return Err("Git common directory is not the parent of its worktree records".into());
        }
        let backlink = admin.join("gitdir");
        let back = control_file(&backlink)?;
        let pointer_back = link_path(&back)?;
        let points_at = |base| {
            let resolved = joined(base, pointer_back);
            roots.rebase(&resolved) == dot_git
                || resolved.canonicalize().as_ref().ok() == Some(&dot_git)
        };
        let old_admin = roots.old_location(&admin);
        if !points_at(&admin) && !points_at(&old_admin) {
            continue;
        }
        anchors.extend([
            Link {
                path: dot_git,
                new: link_contents(prefix, pointer, worktree, &admin),
                old: forward,
            },
            Link {
                path: backlink,
                new: link_contents(b"", pointer_back, &admin, &worktree.join(".git")),
                old: back,
            },
        ]);
        return Ok(());
    }
    Err(format!(
        "cannot verify Git worktree links for {}",
        worktree.display()
    )
    .into())
}

fn links(roots: &Roots<'_>) -> Result<Vec<Link>, BoxError> {
    let mut anchors = Vec::new();
    worktree_links(roots, &mut anchors, roots.target)?;
    let worktrees = roots.target.join(".lucidos/worktrees");
    if crate::workspace_storage::physical_directory(&worktrees)?.is_some() {
        for entry in fs::read_dir(worktrees)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                worktree_links(roots, &mut anchors, &entry.path())?;
            }
        }
    }
    Ok(anchors)
}

pub fn inspect(recorded: &Path, source: &Path) -> Result<(), BoxError> {
    links(&Roots {
        recorded,
        source,
        target: source,
    })?;
    Ok(())
}

pub fn repair(recorded: &Path, source: &Path, target: &Path) -> Result<(), BoxError> {
    for link in links(&Roots {
        recorded,
        source,
        target,
    })? {
        let parent = link.path.parent().ok_or("Git link has no parent")?;
        if link.old != link.new {
            if control_file(&link.path)? != link.old {
                return Err(format!(
                    "Git link changed during relocation: {}",
                    link.path.display()
                )
                .into());
            }
            let mut next = tempfile::NamedTempFile::new_in(parent)?;
            next.write_all(&link.new)?;
            next.as_file()
                .set_permissions(fs::symlink_metadata(&link.path)?.permissions())?;
            next.as_file().sync_all()?;
            next.persist(&link.path)?;
        }
        // Sync even when replay finds the new link already in place.
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}
