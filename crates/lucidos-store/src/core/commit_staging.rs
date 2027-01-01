//! Stages a workspace's files for a commit.
//!
//! INVARIANT: libgit2's `add_path` and `add_all` open a file by its path, so
//! they follow a linked folder. Staging here reads through a *pinned path*
//! instead. A commit then stores only bytes from inside the workspace.

use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use git2::{FileMode, Index, IndexEntry, IndexTime, Oid, Repository, Signature};

use super::data_access::{check_data_read, pin_committed};
use super::pinned_path::{PinnedEntry, PinnedPath};
use super::DATA_DIR;

/// Whose repository it is decides how its files are read and who signs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RepoKind {
    Workspace,
    SharedKnowhow,
}

impl RepoKind {
    /// INVARIANT: No link is followed below the shared folder. Private files lie
    /// beside `knowhow/`, and its history is one that agents can read.
    fn pin(self, root: &Path, path: &Path) -> io::Result<PinnedPath> {
        match self {
            Self::Workspace => pin_committed(root, path),
            Self::SharedKnowhow => PinnedPath::resolve(root)?
                .descend(path)
                .ok_or_else(|| io::ErrorKind::InvalidInput.into()),
        }
    }

    fn check(self, root: &Path, file: &PinnedPath) -> io::Result<()> {
        match self {
            Self::Workspace => check_data_read(root, file),
            Self::SharedKnowhow => Ok(()),
        }
    }

    pub(super) fn author(self, repo: &Repository) -> Result<Signature<'static>, git2::Error> {
        let lucidos = || Signature::now("Lucidos", "lucidos@local");
        match self {
            Self::Workspace => lucidos(),
            Self::SharedKnowhow => repo.signature().or_else(|_| lucidos()),
        }
    }
}

/// INVARIANT: Stage `repo_path` into `index`, unless git ignores it and it is
/// currently untracked. Already-tracked ignored paths still stage normally so
/// explicit updates are not silently dropped.
pub fn add_path_unless_ignored(
    repo: &Repository,
    index: &mut Index,
    repo_path: &str,
) -> Result<(), git2::Error> {
    let path = Path::new(repo_path);
    if repo.is_path_ignored(path)? && index.get_path(path, 0).is_none() {
        crate::log_legacy!("[Git] not committing {repo_path}: git ignores it and it is untracked");
        return Ok(());
    }
    stage(repo, index, path)
}

fn stage(repo: &Repository, index: &mut Index, path: &Path) -> Result<(), git2::Error> {
    let entry = index_entry(repo, index, path, RepoKind::Workspace)?;
    put_entry(index, &entry)
}

pub(super) fn put_entry(index: &mut Index, entry: &IndexEntry) -> Result<(), git2::Error> {
    if entry.mode != u32::from(FileMode::Commit) {
        forget_folder(index, &entry.path)?;
    }
    index.add(entry)
}

/// INVARIANT: Call this before a file is staged at `path`. Git may still know a
/// folder of that name. `Index::add` can leave it, and the commit then holds the
/// folder and silently drops the file.
pub(super) fn forget_folder(index: &mut Index, path: &[u8]) -> Result<(), git2::Error> {
    index.remove_dir(Path::new(OsStr::from_bytes(path)), 0)
}

/// What to do about a nested repository whose HEAD commit cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnreadableNested {
    Refuse,
    Skip,
}

pub struct DataChange {
    path: PathBuf,
    exists: bool,
}

/// What `git add --all data` would stage into `index`, untracked files included.
/// `options` carries what else the caller wants from the scan.
pub fn data_changes(
    repo: &Repository,
    index: &Index,
    nested: UnreadableNested,
    options: &mut git2::DiffOptions,
) -> Result<Vec<DataChange>, git2::Error> {
    options
        .pathspec(DATA_DIR)
        .include_typechange(true)
        .include_untracked(true)
        .recurse_untracked_dirs(true);
    let diff = repo.diff_index_to_workdir(Some(index), Some(options))?;
    let mut changes = Vec::new();
    for delta in diff.deltas() {
        let file = delta.new_file();
        let Some(path) = file.path() else { continue };
        if file.exists() && !stages_something(repo, index, path, nested) {
            continue;
        }
        changes.push(DataChange {
            path: path.to_path_buf(),
            exists: file.exists(),
        });
    }
    Ok(changes)
}

/// A folder in the scan is a nested repository. Only its commit id is staged,
/// so changed files inside it stage nothing.
fn stages_something(
    repo: &Repository,
    index: &Index,
    path: &Path,
    nested: UnreadableNested,
) -> bool {
    let Some(disk) = repo.workdir().map(|root| root.join(path)) else {
        return true;
    };
    if !std::fs::symlink_metadata(&disk).is_ok_and(|found| found.is_dir()) {
        return true;
    }
    let path: PathBuf = path.components().collect();
    match nested_head(&disk) {
        Ok(head) => index.get_path(&path, 0).map(|known| known.id) != Some(head),
        Err(_) => nested == UnreadableNested::Refuse,
    }
}

fn nested_head(disk: &Path) -> Result<Oid, git2::Error> {
    Ok(Repository::open(disk)?.head()?.peel_to_commit()?.id())
}

/// Stage every change under `data/`, as `git add --all data` does.
pub fn add_data_changes(
    repo: &Repository,
    index: &mut Index,
    nested: UnreadableNested,
) -> Result<(), git2::Error> {
    for change in data_changes(repo, index, nested, &mut git2::DiffOptions::new())? {
        if change.exists {
            stage(repo, index, &change.path)?;
        } else {
            index.remove_path(&change.path)?;
        }
    }
    Ok(())
}

pub fn blob_index_entry(repo_relative: &str, id: Oid, mode: u32) -> IndexEntry {
    entry_without_stat(repo_relative.as_bytes().to_vec(), id, mode)
}

/// Store the content at `path` and return the entry that stages it.
pub(super) fn index_entry(
    repo: &Repository,
    index: &Index,
    path: &Path,
    kind: RepoKind,
) -> Result<IndexEntry, git2::Error> {
    let refused = |e: io::Error| cannot_commit(path, &e);
    let root = repo
        .workdir()
        .ok_or_else(|| git2::Error::from_str("the repository has no files"))?;
    let path: PathBuf = path.components().collect();
    let known = index.get_path(&path, 0);
    let spelling = match &known {
        Some(entry) => entry.path.clone(),
        None => known_folder_spelling(repo, index, path.as_os_str().as_bytes())?,
    };
    let pinned = kind.pin(root, &path).map_err(refused)?;
    Ok(match pinned.open_entry().map_err(refused)? {
        PinnedEntry::File(mut file) => {
            kind.check(root, &pinned).map_err(refused)?;
            let stat = file.metadata().map_err(refused)?;
            let mode = file_mode(repo, known.map(|entry| entry.mode), &stat)?;
            let id = store_file(repo, &path, &mut file)?;
            with_stat(entry_without_stat(spelling, id, mode), &stat)
        }
        PinnedEntry::Link(target) => {
            let id = repo.blob(target.as_os_str().as_bytes())?;
            entry_without_stat(spelling, id, FileMode::Link.into())
        }
        // Only the nested repository's commit id is stored, never a file of it.
        PinnedEntry::Folder => {
            let id = nested_head(pinned.real())?;
            entry_without_stat(spelling, id, FileMode::Commit.into())
        }
    })
}

/// Git's own filters still apply, because the writer is given the file's path.
fn store_file(repo: &Repository, path: &Path, file: &mut File) -> Result<Oid, git2::Error> {
    let mut blob = repo.blob_writer(Some(path))?;
    io::copy(file, &mut blob).map_err(|e| cannot_commit(path, &e))?;
    blob.commit()
}

/// The mode `add_path` picks. A disk that cannot hold a mode or a link says so
/// in the repository's settings, and the committed mode then stands.
fn file_mode(repo: &Repository, known: Option<u32>, stat: &Metadata) -> Result<u32, git2::Error> {
    let (plain, executable) = (
        u32::from(FileMode::Blob),
        u32::from(FileMode::BlobExecutable),
    );
    let link = u32::from(FileMode::Link);
    if known == Some(link) && !setting(repo, "core.symlinks", true)? {
        return Ok(link);
    }
    if !setting(repo, "core.filemode", true)? {
        let stands = |mode: &u32| [plain, executable].contains(mode);
        return Ok(known.filter(stands).unwrap_or(plain));
    }
    Ok(if stat.mode() & 0o100 == 0 {
        plain
    } else {
        executable
    })
}

/// INVARIANT: On a disk that ignores case, a new file joins the folder git
/// already knows, spelled as git spells it. `add_path` does this and
/// `Index::add` does not. Git sorts such an index without regard to case.
fn known_folder_spelling(
    repo: &Repository,
    index: &Index,
    path: &[u8],
) -> Result<Vec<u8>, git2::Error> {
    if !setting(repo, "core.ignorecase", false)? {
        return Ok(path.to_vec());
    }
    let ends = path.iter().enumerate().filter(|(_, byte)| **byte == b'/');
    for end in ends.map(|(at, _)| at + 1).rev() {
        let (folder, rest) = path.split_at(end);
        if let Some(known) = folder_as_known(index, folder) {
            return Ok([known.as_slice(), rest].concat());
        }
    }
    Ok(path.to_vec())
}

fn folder_as_known(index: &Index, folder: &[u8]) -> Option<Vec<u8>> {
    let wanted = folder.to_ascii_lowercase();
    let (mut low, mut high) = (0, index.len());
    while low < high {
        let middle = low + (high - low) / 2;
        if index.get(middle)?.path.to_ascii_lowercase() < wanted {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let mut known = None;
    for at in low..index.len() {
        let entry = index.get(at)?.path;
        let Some(head) = entry.get(..folder.len()) else {
            break;
        };
        if head == folder {
            return Some(folder.to_vec());
        }
        if !head.eq_ignore_ascii_case(folder) {
            break;
        }
        known.get_or_insert_with(|| head.to_vec());
    }
    known
}

fn setting(repo: &Repository, name: &str, default: bool) -> Result<bool, git2::Error> {
    match repo.config()?.get_bool(name) {
        Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(default),
        read => read,
    }
}

fn entry_without_stat(path: Vec<u8>, id: Oid, mode: u32) -> IndexEntry {
    IndexEntry {
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        file_size: 0,
        id,
        flags: 0,
        flags_extended: 0,
        path,
    }
}

/// INVARIANT: Git compares these fields to skip an unchanged file. They must
/// hold what libgit2 itself records, which is `rdev` for `dev` and the low
/// 32 bits of each number.
fn with_stat(entry: IndexEntry, stat: &Metadata) -> IndexEntry {
    IndexEntry {
        ctime: IndexTime::new(stat.ctime() as i32, stat.ctime_nsec() as u32),
        mtime: IndexTime::new(stat.mtime() as i32, stat.mtime_nsec() as u32),
        dev: stat.rdev() as u32,
        ino: stat.ino() as u32,
        uid: stat.uid(),
        gid: stat.gid(),
        file_size: stat.size() as u32,
        ..entry
    }
}

fn cannot_commit(path: &Path, why: &io::Error) -> git2::Error {
    let code = match why.kind() {
        io::ErrorKind::NotFound => git2::ErrorCode::NotFound,
        _ => git2::ErrorCode::GenericError,
    };
    git2::Error::new(
        code,
        git2::ErrorClass::Os,
        format!("cannot commit '{}': {why}", path.display()),
    )
}
