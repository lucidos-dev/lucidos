//! What counts as a wipe. Every answer that could not be read is an error, and
//! an error starts no repair.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::ControlFlow;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use git2::{ErrorCode, ObjectType, Oid, Repository, Tree, TreeEntry};

use super::folder::{Entry, Folder, Kind};
use super::Failure;
use crate::core::blobs::BLOBS_SUBDIR;
use crate::core::data_access::WriteAccess;
use crate::core::pinned_path::PinnedPath;
use crate::core::{DATA_DIR, WORKSPACE_GITIGNORE_ENTRIES};

pub(super) const MAIN_REF: &str = "refs/heads/main";

/// Which parts of a workspace a command wiped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Wipe {
    pub(super) history: bool,
    pub(super) files: bool,
    pub(super) uploads: bool,
}

impl Wipe {
    pub(super) fn any(self) -> bool {
        self.history || self.files || self.uploads
    }
}

fn missing_or_empty(entry: Option<Entry>) -> bool {
    entry.is_none_or(|e| e.kind == Kind::File && e.len == 0)
}

/// Whether Git lost its history: `.git`, its `HEAD` or `main` is missing or
/// empty, or the repository no longer holds the commit it had.
pub(super) fn history_is_gone(workspace: &Path, saved: Oid) -> Result<bool, Failure> {
    let Some(git) = Folder::open(workspace, ".git")? else {
        return Ok(true);
    };
    if missing_or_empty(git.entry("HEAD")?) || git.entry("objects")?.is_none() {
        return Ok(true);
    }
    let Some(refs) = git.child("refs")? else {
        return Ok(true);
    };
    let loose_main = match refs.child("heads")? {
        Some(heads) => heads.entry("main")?,
        None => None,
    };
    if loose_main.is_some_and(|main| main.kind == Kind::File && main.len == 0) {
        return Ok(true);
    }
    let repo = Repository::open(workspace)?;
    Ok(main_commit(&repo)?.is_none() || !holds(&repo, &git, saved)?)
}

/// The commit of `main`, or `None` when there is no such branch.
pub(super) fn main_commit(repo: &Repository) -> Result<Option<Oid>, git2::Error> {
    match repo.refname_to_id(MAIN_REF) {
        Ok(id) => Ok(Some(id)),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether the repository still holds `commit`. An emptied object is gone too.
fn holds(repo: &Repository, git: &Folder, commit: Oid) -> Result<bool, Failure> {
    match repo.odb()?.read_header(commit) {
        Ok(_) => Ok(true),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(false),
        Err(e) => {
            let hex = commit.to_string();
            let (folder, name) = hex.split_at(2);
            let loose = match git.child("objects")?.map(|o| o.child(folder)).transpose()? {
                Some(Some(folder)) => folder.entry(name)?,
                _ => None,
            };
            match loose {
                Some(entry) if entry.len == 0 => Ok(false),
                _ => Err(e.into()),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnDisk {
    Missing,
    Empty,
    Content,
}

pub(super) fn on_disk(file: &Path) -> io::Result<OnDisk> {
    match std::fs::symlink_metadata(file) {
        Ok(found) if found.is_dir() => Ok(OnDisk::Missing),
        Ok(found) if found.is_file() && found.len() == 0 => Ok(OnDisk::Empty),
        Ok(_) => Ok(OnDisk::Content),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(OnDisk::Missing)
        }
        Err(e) => Err(e),
    }
}

type Visit<'a> = dyn FnMut(&Path, &TreeEntry<'_>) -> Result<ControlFlow<()>, Failure> + 'a;

/// Every file and link that `tree` holds, by its path in the repository.
pub(super) fn each_file(
    repo: &Repository,
    tree: &Tree<'_>,
    at: &Path,
    visit: &mut Visit<'_>,
) -> Result<ControlFlow<()>, Failure> {
    for entry in tree {
        let path = at.join(std::ffi::OsStr::from_bytes(entry.name_bytes()));
        let step = match entry.kind() {
            Some(ObjectType::Tree) => each_file(repo, &repo.find_tree(entry.id())?, &path, visit)?,
            Some(ObjectType::Blob) => visit(&path, &entry)?,
            _ => ControlFlow::Continue(()),
        };
        if step.is_break() {
            return Ok(step);
        }
    }
    Ok(ControlFlow::Continue(()))
}

fn is_regular(entry: &TreeEntry<'_>) -> bool {
    entry.filemode() != i32::from(git2::FileMode::Link)
}

pub(super) fn blob_len(repo: &Repository, id: Oid) -> Result<u64, git2::Error> {
    Ok(repo.odb()?.read_header(id)?.0 as u64)
}

/// Whether nothing is left of the files under `data/` that `saved` holds with
/// content. One such file alone is an ordinary delete.
fn files_are_gone(
    repo: &Repository,
    saved: &Tree<'_>,
    mut still_there: impl FnMut(&Path) -> Result<bool, Failure>,
    moved: impl FnOnce(&HashMap<Oid, u64>) -> Result<bool, Failure>,
) -> Result<bool, Failure> {
    let Some(data) = saved.get_name(DATA_DIR) else {
        return Ok(false);
    };
    let Ok(data) = repo.find_tree(data.id()) else {
        return Ok(false);
    };
    let (mut files, mut lost) = (0, HashMap::new());
    let seen = each_file(repo, &data, Path::new(DATA_DIR), &mut |path, entry| {
        if !is_regular(entry) {
            return Ok(ControlFlow::Continue(()));
        }
        let there = still_there(path)?;
        let len = blob_len(repo, entry.id())?;
        if len == 0 {
            return Ok(ControlFlow::Continue(()));
        }
        if there {
            return Ok(ControlFlow::Break(()));
        }
        files += 1;
        lost.insert(entry.id(), len);
        Ok(ControlFlow::Continue(()))
    })?;
    Ok(seen.is_continue() && files > 1 && !moved(&lost)?)
}

pub(super) fn workspace_files_are_gone(workspace: &Path, saved: Oid) -> Result<bool, Failure> {
    let repo = Repository::open(workspace)?;
    let tree = repo.find_commit(saved)?.tree()?;
    let there = |path: &Path| Ok(on_disk(&workspace.join(path))? == OnDisk::Content);
    files_are_gone(&repo, &tree, there, |lost| {
        moved_on_disk(workspace, saved, lost)
    })
}

/// Whether a command moved `main` to a commit that records a wipe. Its files can
/// be back on disk while `main` still lacks them.
pub(super) fn main_records_a_wipe(workspace: &Path, saved: Oid) -> Result<bool, Failure> {
    let repo = Repository::open(workspace)?;
    match main_commit(&repo)? {
        Some(main) if main != saved => {
            let tree = repo.find_commit(main)?.tree_id();
            tree_is_a_wipe(workspace, saved, tree)
        }
        _ => Ok(false),
    }
}

/// Whether committing `next` would record a wipe.
pub(super) fn tree_is_a_wipe(workspace: &Path, saved: Oid, next: Oid) -> Result<bool, Failure> {
    let repo = open_with_saved_ignores(workspace, saved)?;
    let tree = repo.find_commit(saved)?.tree()?;
    let next = repo.find_tree(next)?;
    let there = |path: &Path| match next.get_path(path) {
        Ok(entry) if entry.kind() == Some(ObjectType::Blob) => {
            Ok(!is_regular(&entry) || blob_len(&repo, entry.id())? > 0)
        }
        Ok(_) => Ok(false),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    };
    files_are_gone(&repo, &tree, there, |lost| {
        let seen = each_file(&repo, &next, Path::new(""), &mut |path, entry| {
            let moved = lost.contains_key(&entry.id()) && is_new(&repo, &tree, path)?;
            Ok(match moved {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            })
        })?;
        Ok(seen.is_break())
    })
}

fn is_new(repo: &Repository, saved: &Tree<'_>, path: &Path) -> Result<bool, Failure> {
    match saved.get_path(path) {
        Ok(_) => Ok(false),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(!repo.is_path_ignored(path)?),
        Err(e) => Err(e.into()),
    }
}

/// Git's exact rename check: one of the lost files stands, unchanged, at a path
/// that is new and that Git does not ignore.
fn moved_on_disk(workspace: &Path, saved: Oid, lost: &HashMap<Oid, u64>) -> Result<bool, Failure> {
    let repo = open_with_saved_ignores(workspace, saved)?;
    let tree = repo.find_commit(saved)?.tree()?;
    let mut options = git2::DiffOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .skip_binary_check(true);
    let diff = repo.diff_tree_to_workdir(Some(&tree), Some(&mut options))?;
    for delta in diff.deltas() {
        let Some(path) = delta.new_file().path() else {
            continue;
        };
        let file = workspace.join(path);
        let len = match std::fs::symlink_metadata(&file) {
            Ok(found) if found.is_file() => found.len(),
            _ => continue,
        };
        if !lost.values().any(|size| *size == len) || !is_new(&repo, &tree, path)? {
            continue;
        }
        if lost.contains_key(&Oid::hash_file(ObjectType::Blob, &file)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// INVARIANT: A wipe takes the ignore files along. The rules of the saved commit
/// still apply then, so a copy that Git ignored never counts as a moved file.
fn open_with_saved_ignores(workspace: &Path, saved: Oid) -> Result<Repository, Failure> {
    let repo = Repository::open(workspace)?;
    let mut rules = WORKSPACE_GITIGNORE_ENTRIES.join("\n");
    {
        let tree = repo.find_commit(saved)?.tree()?;
        let _ = each_file(&repo, &tree, Path::new(""), &mut |path, entry| {
            if path.file_name().is_some_and(|name| name == ".gitignore") {
                let text = repo.find_blob(entry.id())?.content().to_vec();
                let folder = path.parent().unwrap_or(Path::new(""));
                for rule in String::from_utf8_lossy(&text).lines() {
                    rules.push('\n');
                    rules.push_str(&rule_below(folder, rule));
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
    }
    repo.add_ignore_rule(&rules)?;
    Ok(repo)
}

/// The rule of an ignore file in `folder`, written for the top of the workspace.
fn rule_below(folder: &Path, rule: &str) -> String {
    let rule = rule.trim_end();
    if folder.as_os_str().is_empty() || rule.is_empty() || rule.starts_with('#') {
        return rule.to_string();
    }
    let (not, pattern) = match rule.strip_prefix('!') {
        Some(pattern) => ("!", pattern),
        None => ("", rule),
    };
    let anchored = pattern.trim_end_matches('/').contains('/');
    let between = if anchored { "" } else { "**/" };
    let pattern = pattern.trim_start_matches('/');
    format!("{not}/{}/{between}{pattern}", folder.display())
}

/// The uploads folder. It may be on another disk, behind a link.
///
/// INVARIANT: The copy links and changes files there. So it opens no folder
/// that agents may not write, and another workspace can be one below it.
pub(super) struct Uploads {
    place: PinnedPath,
    folder: Folder,
    access: WriteAccess,
    allowed: RefCell<HashMap<OsString, bool>>,
}

impl Uploads {
    /// `None` when it is gone, or leads to a refused place. A folder that cannot
    /// be read is an error, since it may still hold every upload.
    pub(super) fn open(workspace: &Path) -> io::Result<Option<Self>> {
        let (place, access) = Self::place(workspace)?;
        if let Err(why) = access.judge_write(&place) {
            crate::log_legacy!("[HistoryCopy] the uploads folder leads elsewhere: {why}");
            return Ok(None);
        }
        let folder = Folder::at(&place)?;
        Ok(folder.map(|folder| Self::new(place, folder, access)))
    }

    pub(super) fn open_or_create(workspace: &Path) -> io::Result<Self> {
        let (place, access) = Self::place(workspace)?;
        access.check_write(&place)?;
        if Folder::at(&place)?.is_none() {
            place.create_folder()?;
        }
        let folder = Folder::at(&place)?.ok_or(io::ErrorKind::NotFound)?;
        Ok(Self::new(place, folder, access))
    }

    fn place(workspace: &Path) -> io::Result<(PinnedPath, WriteAccess)> {
        let place = PinnedPath::resolve(workspace.join(BLOBS_SUBDIR))?;
        Ok((place, WriteAccess::of(workspace)))
    }

    fn new(place: PinnedPath, folder: Folder, access: WriteAccess) -> Self {
        Self {
            place,
            folder,
            access,
            allowed: RefCell::default(),
        }
    }

    pub(super) fn names(&self) -> io::Result<Vec<OsString>> {
        self.folder.names()
    }

    /// `None` when it is gone or refused.
    pub(super) fn child(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Folder>> {
        let name = name.as_ref();
        match self.allows(name)? {
            true => self.folder.child(name),
            false => Ok(None),
        }
    }

    pub(super) fn child_or_create(&self, name: impl AsRef<OsStr>) -> io::Result<Folder> {
        let name = name.as_ref();
        match self.allows(name)? {
            true => self.folder.child_or_create(name),
            false => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "an uploads folder is a place that agents may not write",
            )),
        }
    }

    fn allows(&self, name: &OsStr) -> io::Result<bool> {
        if let Some(allowed) = self.allowed.borrow().get(name) {
            return Ok(*allowed);
        }
        let place = self.place.child(name).ok_or(io::ErrorKind::InvalidInput)?;
        let allowed = self.access.judge_write(&place).is_ok();
        self.allowed.borrow_mut().insert(name.into(), allowed);
        Ok(allowed)
    }
}

/// Whether nothing is left of the `listed` uploads. A single one must have lost
/// its folder too, so deleting one picture on request stays a delete.
pub(super) fn uploads_are_gone(
    workspace: &Path,
    listed: impl Iterator<Item = io::Result<PathBuf>>,
) -> Result<bool, Failure> {
    let live = Uploads::open(workspace)?;
    let mut count = 0;
    for upload in listed {
        count += 1;
        let Some(live) = &live else { continue };
        if upload_has_content(live, &upload?)? {
            return Ok(false);
        }
    }
    Ok(match count {
        0 => false,
        1 => live.is_none(),
        _ => true,
    })
}

pub(super) fn upload_has_content(live: &Uploads, upload: &Path) -> io::Result<bool> {
    let (Some(folder), Some(name)) = (upload.parent(), upload.file_name()) else {
        return Ok(false);
    };
    let Some(folder) = live.child(folder)? else {
        return Ok(false);
    };
    Ok(folder
        .entry(name)?
        .is_some_and(|e| e.kind == Kind::File && e.len > 0))
}
