//! Putting a wiped workspace back from its history copy.
//!
//! INVARIANT: A file is written only when it is missing, or when it is empty and
//! the saved version is not. A file with content is never changed.

use std::ffi::OsStr;
use std::ops::ControlFlow;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use chrono::Utc;
use git2::{FileMode, Index, IndexEntry, IndexTime, Oid, Repository};

use super::folder::{Folder, Kind};
use super::save::{files_below, is_loose_folder, is_loose_object, is_pack_file, split, units_in};
use super::wipe::{self, OnDisk, Wipe};
use super::{
    is_recent, CopyList, Failure, HistoryCopy, Memory, Repaired, OBJECTS, REPLACED, SETTINGS,
    UPLOADS,
};
use crate::core::commit_staging::RepoKind;
use crate::core::data_access::{pin_committed, WriteAccess};
use crate::core::{reset_index_to_head, retry_while_repo_contended};
use crate::paths::HISTORY_SUBPATH;

const REBUILDING: &str = "rebuilding";
pub(super) const REPLACED_NAME_FORMAT: &str = "%Y%m%dT%H%M%SZ";

impl HistoryCopy {
    pub(super) fn repair(
        &self,
        memory: &mut Memory,
        wipe: Wipe,
        saved: Oid,
    ) -> Result<Repaired, Failure> {
        let saved_until = self.saved_at()?.unwrap_or_else(Utc::now);
        let mut commit = saved;
        if wipe.history {
            let list = self
                .load_list(memory)?
                .ok_or("the first copy of the history was not finished yet")?
                .clone();
            commit = Oid::from_str(&list.main)?;
            self.rebuild_history(&list, commit)?;
            memory.linked.clear();
            self.write_saved_main(commit)?;
        }
        let main = match wipe.files {
            true => Some(self.repaired_main(commit)?),
            false => None,
        };
        let files = match (&main, wipe.history) {
            (Some(main), _) => self.put_back_files(main.tree),
            (None, true) => self.put_back_files(self.tree_of(commit)?),
            (None, false) => Ok(()),
        };
        let uploads = match self.load_list(memory)?.cloned() {
            Some(list) => self.put_back_uploads(&list),
            None => Ok(()),
        };
        files.and(uploads)?;
        if let Some(main) = main {
            if let Err(e) = self.put_back_index(main.tree) {
                if wipe::main_records_a_wipe(&self.workspace, commit)? {
                    return Err(format!(
                        "the files are back, but not in the index, so main still records the wipe: {e}"
                    )
                    .into());
                }
                crate::log_legacy!("[HistoryCopy] the files are back, but not in the index: {e}");
            }
            self.put_back_main(main)
                .map_err(|e| format!("the files are back, but main still records the wipe: {e}"))?;
        }
        Ok(Repaired { saved_until })
    }

    fn tree_of(&self, commit: Oid) -> Result<Oid, Failure> {
        let repo = Repository::open(&self.workspace)?;
        let tree = repo.find_commit(commit)?.tree_id();
        Ok(tree)
    }

    /// What the files, the index and `main` go back to: main's tree with each
    /// saved file it lost. A command's newer work in `main` stays.
    fn repaired_main(&self, saved: Oid) -> Result<RepairedMain, Failure> {
        let repo = Repository::open(&self.workspace)?;
        let parent = wipe::main_commit(&repo)?.ok_or("main is gone")?;
        let mut tree = Index::new()?;
        tree.read_tree(&repo.find_commit(parent)?.tree()?)?;
        for (path, id, mode) in saved_files(&repo, self.tree_of(saved)?)? {
            if lost(&repo, &tree, &path, id)? {
                tree.add(&saved_entry(&path, id, mode))?;
            }
        }
        let tree = tree.write_tree_to(&repo)?;
        let records_a_wipe = repo.find_commit(parent)?.tree_id() != tree;
        Ok(RepairedMain {
            parent,
            tree,
            records_a_wipe,
        })
    }

    fn at(&self, name: &str) -> PathBuf {
        self.workspace.join(HISTORY_SUBPATH).join(name)
    }

    /// Build a whole `.git` beside the old one, prove that it holds `main`, and
    /// only then swap the two.
    fn rebuild_history(&self, list: &CopyList, main: Oid) -> Result<(), Failure> {
        let home = self.home()?;
        let building = self.at(REBUILDING);
        if home.entry(REBUILDING)?.is_some() {
            std::fs::remove_dir_all(&building)?;
        }
        let git = home.child_or_create(REBUILDING)?;
        self.fill_history(list, &home, &git)?;
        Repository::open(&building)?.find_commit(main)?.tree()?;

        let live = self.workspace.join(".git");
        let name = format!(
            "{}-{}",
            Utc::now().format(REPLACED_NAME_FORMAT),
            uuid::Uuid::new_v4().simple()
        );
        home.child_or_create(REPLACED)?;
        let aside = self.at(REPLACED).join(name);
        let had_one = std::fs::symlink_metadata(&live).is_ok();
        if had_one {
            std::fs::rename(&live, &aside)?;
        }
        if let Err(e) = std::fs::rename(&building, &live) {
            if had_one {
                std::fs::rename(&aside, &live)?;
            }
            return Err(e.into());
        }
        let repo = Repository::open(&self.workspace)?;
        let mut index = repo.index()?;
        let _ = reset_index_to_head(&repo, &mut index)?;
        Ok(index.write()?)
    }

    fn fill_history(&self, list: &CopyList, home: &Folder, git: &Folder) -> Result<(), Failure> {
        let objects = git.child_or_create(OBJECTS)?;
        objects.child_or_create("info")?;
        if let Some(copied) = home.child(OBJECTS)? {
            for name in copied.names()? {
                let wanted = match is_loose_folder(&name) {
                    true => is_loose_object,
                    false => is_pack_file,
                };
                let Some(from) = copied.child(&name)? else {
                    continue;
                };
                let to = objects.child_or_create(&name)?;
                for object in from.names()?.iter().filter(|name| wanted(name)) {
                    self.give_second_name(&from, object, &to)?;
                }
            }
        }

        if let Some(settings) = home.child(SETTINGS)? {
            for unit in units_in(&settings)? {
                let expired = list
                    .settings_gone
                    .get(&unit)
                    .is_some_and(|g| !is_recent(*g));
                if expired {
                    continue;
                }
                for file in files_below(&settings, Path::new(&unit))? {
                    let (from, name) = split(&settings, &file)?;
                    let (to, _) = split(git, &file)?;
                    from.copy(name, &to)?;
                }
            }
        }

        let refs = git.child_or_create("refs")?;
        refs.child_or_create("heads")?;
        refs.child_or_create("tags")?;
        let mut packed = String::new();
        for (name, saved) in &list.refs {
            if saved.gone.is_some_and(|gone| !is_recent(gone)) {
                continue;
            }
            if saved.value.starts_with("ref: ") {
                let (folder, last) = split(git, Path::new(name))?;
                folder.write(last, format!("{}\n", saved.value).as_bytes())?;
            } else {
                packed.push_str(&format!("{} {name}\n", saved.value));
            }
        }
        git.write("packed-refs", packed.as_bytes())?;
        git.write("HEAD", list.head.as_bytes())?;
        Ok(())
    }

    fn put_back_files(&self, tree: Oid) -> Result<(), Failure> {
        let repo = Repository::open(&self.workspace)?;
        let tree = repo.find_tree(tree)?;
        let access = WriteAccess::of(&self.workspace);
        let mut failed = Ok(());
        let _ = wipe::each_file(&repo, &tree, Path::new(""), &mut |path, entry| {
            if let Err(e) = self.put_back_file(&repo, &access, path, entry) {
                let first = failed.is_ok();
                if first {
                    failed = Err(format!("{}: {e}", path.display()).into());
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
        failed
    }

    fn put_back_file(
        &self,
        repo: &Repository,
        access: &WriteAccess,
        path: &Path,
        entry: &git2::TreeEntry<'_>,
    ) -> Result<(), Failure> {
        let found = wipe::on_disk(&self.workspace.join(path))?;
        let needed = match found {
            OnDisk::Missing => true,
            OnDisk::Empty => wipe::blob_len(repo, entry.id())? > 0,
            OnDisk::Content => false,
        };
        if !needed {
            return Ok(());
        }
        let target = pin_committed(&self.workspace, path)?;
        access.check_write(&target)?;
        let blob = repo.find_blob(entry.id())?;
        let mode = entry.filemode();
        if mode == i32::from(FileMode::Link) {
            target.place_symlink(Path::new(OsStr::from_bytes(blob.content())))?;
        } else if mode == i32::from(FileMode::BlobExecutable) {
            target.write_atomic_with_mode(blob.content(), 0o755)?;
        } else {
            target.write_atomic(blob.content())?;
        }
        Ok(())
    }

    /// Take the wipe out of Git's index, or the next commit would record it. The
    /// rule for files holds here too: only a missing or emptied entry changes.
    fn put_back_index(&self, tree: Oid) -> Result<(), Failure> {
        let repo = Repository::open(&self.workspace)?;
        let saved = saved_files(&repo, tree)?;
        retry_while_repo_contended(|| {
            let mut index = repo.index()?;
            index.read(true)?;
            let mut changed = false;
            for (path, id, mode) in &saved {
                if (1..=3).any(|side| index.get_path(path, side).is_some()) {
                    continue;
                }
                if lost(&repo, &index, path, *id)? {
                    index.add(&saved_entry(path, *id, *mode))?;
                    changed = true;
                }
            }
            match changed {
                true => index.write(),
                false => Ok(()),
            }
        })?;
        Ok(())
    }

    /// Take a committed wipe out of `main` with a new commit on top, so no ref
    /// moves backwards (ADR 0988). A `main` that moved since is left alone, and
    /// the next check repairs it.
    fn put_back_main(&self, main: RepairedMain) -> Result<(), Failure> {
        let repo = Repository::open(&self.workspace)?;
        if !main.records_a_wipe {
            return Ok(());
        }
        let parent = repo.find_commit(main.parent)?;
        let author = RepoKind::Workspace.author(&repo)?;
        let message = "Put back the files that a command deleted";
        let tree = repo.find_tree(main.tree)?;
        let next = repo.commit(None, &author, &author, message, &tree, &[&parent])?;
        retry_while_repo_contended(|| {
            repo.reference_matching(wipe::MAIN_REF, next, true, main.parent, message)
        })?;
        Ok(())
    }

    fn put_back_uploads(&self, list: &CopyList) -> Result<(), Failure> {
        let Some(copy) = self.home()?.child(UPLOADS)? else {
            return Ok(());
        };
        let mut live = None;
        for upload in self.copied_uploads()? {
            let upload = upload?;
            let gone = list.uploads_gone.get(&*upload.to_string_lossy());
            if gone.is_some_and(|gone| !is_recent(*gone)) {
                continue;
            }
            let (Some(folder), Some(name)) = (upload.parent(), upload.file_name()) else {
                continue;
            };
            let Some(from) = copy.child(folder)? else {
                continue;
            };
            if from.entry(name)?.is_none_or(|saved| saved.len == 0) {
                continue;
            }
            let live = match &live {
                Some(live) => live,
                None => live.insert(wipe::Uploads::open_or_create(&self.workspace)?),
            };
            let to = live.child_or_create(folder)?;
            match to.entry(name)? {
                Some(there) if there.kind == Kind::File && there.len == 0 => {
                    to.remove_file(name)?
                }
                Some(_) => continue,
                None => {}
            }
            self.give_second_name(&from, name, &to)?;
        }
        Ok(())
    }
}

type SavedFile = (PathBuf, Oid, i32);

/// The commit that `main` stood on, and the tree that puts back what it lost.
/// INVARIANT: While `main` records a wipe the next check detects, it moves only
/// after the index is repaired. Otherwise the next commit records the wipe
/// again and no check sees it. A partial deletion in `main` cannot wait: no
/// check would retry it, so `main` takes it back anyway.
struct RepairedMain {
    parent: Oid,
    tree: Oid,
    records_a_wipe: bool,
}

fn saved_files(repo: &Repository, tree: Oid) -> Result<Vec<SavedFile>, Failure> {
    let tree = repo.find_tree(tree)?;
    let mut saved = Vec::new();
    let _ = wipe::each_file(repo, &tree, Path::new(""), &mut |path, entry| {
        saved.push((path.to_path_buf(), entry.id(), entry.filemode()));
        Ok(ControlFlow::Continue(()))
    })?;
    Ok(saved)
}

/// Whether `index` lacks the saved file at `path`, or holds it emptied. A file
/// or folder that now stands in its place is newer and stays.
fn lost(repo: &Repository, index: &Index, path: &Path, saved: Oid) -> Result<bool, git2::Error> {
    if taken(index, path)? {
        return Ok(false);
    }
    match index.get_path(path, 0).map(|entry| entry.id) {
        None => Ok(true),
        Some(there) if there == saved => Ok(false),
        Some(there) => Ok(repo.odb()?.read_header(there)?.0 == 0),
    }
}

/// Whether a file stands at a folder above `path`, or files stand below it.
fn taken(index: &Index, path: &Path) -> Result<bool, git2::Error> {
    let file_above = path
        .ancestors()
        .skip(1)
        .filter(|folder| !folder.as_os_str().is_empty())
        .any(|folder| index.get_path(folder, 0).is_some());
    let mut below = path.as_os_str().as_bytes().to_vec();
    below.push(b'/');
    match index.find_prefix(below) {
        Ok(_) => Ok(true),
        Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(file_above),
        Err(e) => Err(e),
    }
}

/// An index entry without the facts of the file on disk. Git then compares the
/// content once and fills them in.
fn saved_entry(path: &Path, id: Oid, mode: i32) -> IndexEntry {
    IndexEntry {
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode: mode as u32,
        uid: 0,
        gid: 0,
        file_size: 0,
        id,
        flags: 0,
        flags_extended: 0,
        path: path.as_os_str().as_bytes().to_vec(),
    }
}
