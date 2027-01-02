//! Bringing the copy up to date after a clean check.
//!
//! INVARIANT: The refs are read first, then the objects are linked, then the
//! list is written. A listed ref therefore always has its objects in the copy.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Utc;
use git2::{Oid, Repository};

use super::folder::{Entry, Folder, Kind};
use super::{
    is_recent, lock, older_than_days, wipe, CopyList, Failure, HistoryCopy, Memory, OldMain,
    SavedRef, KEEP_DELETED_UPLOAD_DAYS, KEEP_OLD_MAIN_DAYS, LIST, OBJECTS, SAVED_AT, SETTINGS,
    UPLOADS,
};
use crate::paths::HISTORY_SUBPATH;

/// Git settings that a rebuilt `.git` needs, by their path in it.
const SETTING_FILES: [&str; 6] = [
    "config",
    "config.worktree",
    "shallow",
    "info/exclude",
    "info/attributes",
    "objects/info/alternates",
];
pub(super) const WORKTREE_RECORDS: &str = "worktrees";
const HOOKS: &str = "hooks";
const EXECUTABLE: u32 = 0o100;

/// Room that a copy without hard links must leave on the disk.
const KEEP_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// How long a folder's change time must lie back before it proves anything.
const SETTLED_SECS: i64 = 2;

#[derive(Debug, PartialEq, Eq)]
enum Linked {
    All,
    /// Git moved objects into a pack while they were being linked.
    Moved,
    OutOfTime,
}

pub(super) fn is_loose_folder(name: &OsStr) -> bool {
    name.len() == 2 && is_hex(name)
}

pub(super) fn is_loose_object(name: &OsStr) -> bool {
    name.len() == 38 && is_hex(name)
}

fn is_hex(name: &OsStr) -> bool {
    name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
}

pub(super) fn is_pack_file(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"pack-")
}

impl HistoryCopy {
    /// Bring the copy up to date, for at most `limit`. A save that ran out of
    /// time keeps what it linked, and the next one goes on from there.
    /// Returns whether the copy is complete.
    pub fn save(&self, limit: Duration) -> bool {
        let mut memory = lock(&self.memory);
        match self.save_with(&mut memory, Instant::now() + limit) {
            Ok(complete) => {
                if complete {
                    memory.problem = None;
                }
                complete
            }
            Err(e) => {
                crate::log_legacy!("[HistoryCopy] the save failed: {e}");
                memory.problem = Some(e.to_string());
                false
            }
        }
    }

    fn save_with(&self, memory: &mut Memory, deadline: Instant) -> Result<bool, Failure> {
        let repo = Repository::open(&self.workspace)?;
        let Some(main) = wipe::main_commit(&repo)? else {
            return Ok(true);
        };
        let previous = self.load_list(memory)?.cloned();
        let refs = read_refs(&repo)?;
        let head = read_head(&self.workspace)?;

        const PASSES: usize = 3;
        let mut linked = Linked::Moved;
        for _ in 0..PASSES {
            linked = self.link_objects(memory, deadline)?;
            if linked != Linked::Moved {
                break;
            }
        }
        if linked != Linked::All || self.link_uploads(memory, deadline)? != Linked::All {
            return Ok(false);
        }

        let mut list = CopyList {
            main: main.to_string(),
            head,
            refs,
            old_mains: self.old_mains(&repo, previous.as_ref(), main)?,
            settings_gone: BTreeMap::new(),
            uploads_gone: self.uploads_gone(previous.as_ref())?,
        };
        if let Some(previous) = &previous {
            keep_recently_gone_refs(&mut list.refs, &previous.refs);
        }
        let settings = read_settings(&self.workspace, &self.settings()?)?;

        // A wipe that runs beside this save would shrink the list.
        let saved = self.saved_main()?.unwrap_or(main);
        if self.find_wipe(memory, saved)?.any() {
            return Ok(false);
        }

        self.write_settings(settings, previous.as_ref(), &mut list)?;
        self.drop_old_uploads(&mut list)?;
        let home = self.home()?;
        if previous.as_ref() != Some(&list) {
            home.write(LIST, &serde_json::to_vec(&list)?)?;
            memory.list = Some(list);
        }
        if self.saved_main()? != Some(main) {
            self.write_saved_main(main)?;
        }
        home.write(SAVED_AT, Utc::now().to_rfc3339().as_bytes())?;
        Ok(true)
    }

    fn settings(&self) -> io::Result<Folder> {
        self.home()?.child_or_create(SETTINGS)
    }

    fn link_objects(&self, memory: &mut Memory, deadline: Instant) -> Result<Linked, Failure> {
        let live = Folder::open(&self.workspace, ".git/objects")?
            .ok_or("the repository has no objects folder")?;
        let copy = self.home()?.child_or_create(OBJECTS)?;
        let mut result = Linked::All;
        for name in live.names()? {
            let wanted = match () {
                () if is_loose_folder(&name) => is_loose_object,
                () if name == "pack" => is_pack_file,
                () => continue,
            };
            let Some(from) = live.child(&name)? else {
                result = Linked::Moved;
                continue;
            };
            let at = Path::new(OBJECTS).join(&name);
            let to = copy.child_or_create(&name)?;
            match self.link_folder(memory, at, &from, &to, wanted, deadline)? {
                Linked::All => {}
                Linked::Moved => result = Linked::Moved,
                Linked::OutOfTime => return Ok(Linked::OutOfTime),
            }
        }
        Ok(result)
    }

    /// Link what `from` has and `to` lacks. An empty file is damage, never
    /// content, so it does not enter the copy.
    fn link_folder(
        &self,
        memory: &mut Memory,
        at: PathBuf,
        from: &Folder,
        to: &Folder,
        wanted: fn(&OsStr) -> bool,
        deadline: Instant,
    ) -> Result<Linked, Failure> {
        let changed = from.own_entry()?.modified;
        if memory.linked.get(&at) == Some(&changed) {
            return Ok(Linked::All);
        }
        let known: HashSet<OsString> = to.names()?.into_iter().collect();
        let mut missing: Vec<OsString> = from
            .names()?
            .into_iter()
            .filter(|name| wanted(name) && !known.contains(name))
            .collect();
        // Git finds a pack by its index, so the index comes last.
        missing.sort_by_key(|name| Path::new(name).extension() == Some(OsStr::new("idx")));
        let mut result = Linked::All;
        for name in missing {
            if Instant::now() > deadline {
                return Ok(Linked::OutOfTime);
            }
            match from.entry(&name)? {
                Some(Entry {
                    kind: Kind::File,
                    len: 1..,
                    ..
                }) => {
                    if !self.give_second_name(from, &name, to)? {
                        result = Linked::Moved;
                    }
                }
                Some(_) => {}
                None => result = Linked::Moved,
            }
        }
        if result == Linked::All && Utc::now().timestamp() - changed.0 > SETTLED_SECS {
            memory.linked.insert(at, changed);
        }
        Ok(result)
    }

    /// A hard link, or a real copy where the disk has none and there is room.
    /// `false` means `from` no longer holds `name`, so nothing entered the copy.
    pub(super) fn give_second_name(
        &self,
        from: &Folder,
        name: &OsStr,
        to: &Folder,
    ) -> Result<bool, Failure> {
        let Err(e) = from.link(name, to) else {
            return Ok(true);
        };
        if e.kind() == io::ErrorKind::NotFound {
            return Ok(false);
        }
        if !has_no_hard_links(&e) {
            return Err(e.into());
        }
        let len = from.entry(name)?.map_or(0, |entry| entry.len);
        let free = fs2::available_space(self.workspace.join(HISTORY_SUBPATH))?;
        if free < len.saturating_add(KEEP_FREE_BYTES) {
            return Err(
                "this disk has no hard links, and not enough free space for a second copy".into(),
            );
        }
        from.copy(name, to)?;
        Ok(true)
    }

    fn link_uploads(&self, memory: &mut Memory, deadline: Instant) -> Result<Linked, Failure> {
        let copy = self.home()?.child_or_create(UPLOADS)?;
        let Some(live) = wipe::Uploads::open(&self.workspace)? else {
            return Ok(Linked::All);
        };
        for name in live.names()? {
            if !is_loose_folder(&name) {
                continue;
            }
            let Some(from) = live.child(&name)? else {
                continue;
            };
            let at = Path::new(UPLOADS).join(&name);
            if memory.linked.get(&at) == Some(&from.own_entry()?.modified) {
                continue;
            }
            let to = copy.child_or_create(&name)?;
            let linked = self.link_folder(memory, at, &from, &to, is_upload, deadline)?;
            if linked == Linked::OutOfTime {
                return Ok(linked);
            }
            for upload in from.names()?.into_iter().filter(|name| is_upload(name)) {
                let writable = from.entry(&upload)?.is_some_and(|e| e.mode & 0o222 != 0);
                if writable {
                    from.make_read_only(&upload)?;
                }
            }
        }
        Ok(Linked::All)
    }

    /// Every upload in the copy that was not deleted, as `<hh>/<name>`.
    pub(super) fn listed_uploads<'a>(
        &self,
        gone: &'a BTreeMap<String, chrono::DateTime<Utc>>,
    ) -> io::Result<impl Iterator<Item = io::Result<PathBuf>> + 'a> {
        let all = self.copied_uploads()?;
        Ok(all.filter(move |upload| match upload {
            Ok(path) => !gone.contains_key(&*path.to_string_lossy()),
            Err(_) => true,
        }))
    }

    /// Every upload in the copy, read one folder at a time.
    pub(super) fn copied_uploads(
        &self,
    ) -> io::Result<impl Iterator<Item = io::Result<PathBuf>> + use<>> {
        let copy = self.home()?.child_or_create(UPLOADS)?;
        let folders = copy.names()?;
        Ok(folders.into_iter().flat_map(move |folder| {
            let names = copy
                .child(&folder)
                .and_then(|found| found.map_or(Ok(Vec::new()), |found| found.names()));
            let uploads: Vec<io::Result<PathBuf>> = match names {
                Ok(names) => names
                    .into_iter()
                    .filter(|name| is_upload(name))
                    .map(|name| Ok(Path::new(&folder).join(name)))
                    .collect(),
                Err(e) => vec![Err(e)],
            };
            uploads
        }))
    }

    /// The uploads that were deleted, and since when.
    fn uploads_gone(
        &self,
        previous: Option<&CopyList>,
    ) -> Result<BTreeMap<String, chrono::DateTime<Utc>>, Failure> {
        let live = wipe::Uploads::open(&self.workspace)?;
        let mut gone = BTreeMap::new();
        for upload in self.copied_uploads()? {
            let upload = upload?;
            let there = match &live {
                Some(live) => wipe::upload_has_content(live, &upload)?,
                None => false,
            };
            if !there {
                let name = upload.to_string_lossy().into_owned();
                let since = previous.and_then(|p| p.uploads_gone.get(&name).copied());
                gone.insert(name, since.unwrap_or_else(Utc::now));
            }
        }
        Ok(gone)
    }

    fn drop_old_uploads(&self, list: &mut CopyList) -> Result<(), Failure> {
        let copy = self.home()?.child_or_create(UPLOADS)?;
        let old: Vec<String> = list
            .uploads_gone
            .iter()
            .filter(|(_, since)| older_than_days(**since, KEEP_DELETED_UPLOAD_DAYS))
            .map(|(name, _)| name.clone())
            .collect();
        for name in old {
            let path = Path::new(&name);
            if let (Some(folder), Some(file)) = (path.parent(), path.file_name()) {
                if let Some(folder) = copy.child(folder)? {
                    folder.remove_file(file)?;
                }
            }
            list.uploads_gone.remove(&name);
        }
        Ok(())
    }

    /// Earlier tips that `main` no longer leads back to.
    fn old_mains(
        &self,
        repo: &Repository,
        previous: Option<&CopyList>,
        main: Oid,
    ) -> Result<Vec<OldMain>, Failure> {
        let mut old: Vec<OldMain> = previous.map_or(Vec::new(), |p| p.old_mains.clone());
        old.retain(|kept| !older_than_days(kept.since, KEEP_OLD_MAIN_DAYS));
        let before = previous.map(|p| Oid::from_str(&p.main)).transpose()?;
        for tip in [before, self.saved_main()?].into_iter().flatten() {
            let commit = tip.to_string();
            let known = old.iter().any(|kept| kept.commit == commit);
            // Git may have thrown an old tip away. The copy still has it then.
            let is_kept = |tip| -> Result<bool, git2::Error> {
                Ok(repo.odb()?.exists(tip) && repo.graph_descendant_of(main, tip)?)
            };
            if tip != main && !known && !is_kept(tip)? {
                old.push(OldMain {
                    commit,
                    since: Utc::now(),
                });
            }
        }
        Ok(old)
    }

    fn write_settings(
        &self,
        read: Vec<Setting>,
        previous: Option<&CopyList>,
        list: &mut CopyList,
    ) -> Result<(), Failure> {
        let copy = self.settings()?;
        let live: HashSet<&str> = read.iter().map(|setting| setting.unit.as_str()).collect();
        for unit in units_in(&copy)? {
            if live.contains(unit.as_str()) {
                continue;
            }
            let since = previous.and_then(|p| p.settings_gone.get(&unit).copied());
            let since = since.unwrap_or_else(Utc::now);
            if is_recent(since) {
                list.settings_gone.insert(unit, since);
            } else {
                remove_unit(&self.workspace, &unit)?;
            }
        }
        for setting in read {
            let files: HashSet<PathBuf> = setting.files.iter().map(|f| f.rel.clone()).collect();
            for stale in files_below(&copy, Path::new(&setting.unit))? {
                if !files.contains(&stale) {
                    let (folder, name) = split(&copy, &stale)?;
                    folder.remove_file(name)?;
                }
            }
            for file in setting.files {
                if let Some(bytes) = file.changed {
                    let (folder, name) = split(&copy, &file.rel)?;
                    let modified = Some(file.modified);
                    folder.replace_file(name, &mut &bytes[..], file.mode, modified)?;
                }
            }
        }
        Ok(())
    }
}

/// Uploads are named by the hash of their content.
fn is_upload(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    name.len() > 65 && name[..64].iter().all(u8::is_ascii_hexdigit) && name[64] == b'.'
}

fn has_no_hard_links(e: &io::Error) -> bool {
    use rustix::io::Errno;
    [
        Errno::XDEV,
        Errno::PERM,
        Errno::OPNOTSUPP,
        Errno::MLINK,
        Errno::NOSYS,
    ]
    .iter()
    .any(|errno| e.raw_os_error() == Some(errno.raw_os_error()))
}

fn read_refs(repo: &Repository) -> Result<BTreeMap<String, SavedRef>, Failure> {
    let mut refs = BTreeMap::new();
    for reference in repo.references()? {
        let reference = reference?;
        let Some(name) = reference.name() else {
            continue;
        };
        let value = match (reference.target(), reference.symbolic_target()) {
            (Some(id), _) => id.to_string(),
            (None, Some(target)) => format!("ref: {target}"),
            (None, None) => continue,
        };
        refs.insert(name.to_string(), SavedRef { value, gone: None });
    }
    Ok(refs)
}

fn read_head(workspace: &Path) -> Result<String, Failure> {
    let git = Folder::open(workspace, ".git")?.ok_or("the workspace has no .git folder")?;
    let head = git.read("HEAD")?.ok_or("the repository has no HEAD")?;
    Ok(String::from_utf8(head)?)
}

/// A branch that just left may have left in a wipe that is still running.
fn keep_recently_gone_refs(
    refs: &mut BTreeMap<String, SavedRef>,
    previous: &BTreeMap<String, SavedRef>,
) {
    for (name, saved) in previous {
        let gone = saved.gone.unwrap_or_else(Utc::now);
        // Git cannot hold a branch `a` beside a branch `a/b`.
        let clashes = refs.keys().any(|live| {
            live == name
                || live.starts_with(&format!("{name}/"))
                || name.starts_with(&format!("{live}/"))
        });
        if is_recent(gone) && !clashes {
            let gone = Some(gone);
            let value = saved.value.clone();
            refs.insert(name.clone(), SavedRef { value, gone });
        }
    }
}

/// One setting that is saved, and forgotten, as a whole.
struct Setting {
    unit: String,
    files: Vec<SettingFile>,
}

struct SettingFile {
    rel: PathBuf,
    mode: u32,
    modified: (i64, i64),
    /// The content, when it differs from the copy.
    changed: Option<Vec<u8>>,
}

fn read_settings(workspace: &Path, copy: &Folder) -> Result<Vec<Setting>, Failure> {
    let git = Folder::open(workspace, ".git")?.ok_or("the workspace has no .git folder")?;
    let mut settings = Vec::new();
    for unit in units_in(&git)? {
        let mut files = Vec::new();
        for rel in files_below(&git, Path::new(&unit))? {
            let Some((folder, name)) = find(&git, &rel)? else {
                continue;
            };
            let Some(live) = folder.entry(name)? else {
                continue;
            };
            let saved = match find(copy, &rel)? {
                Some((folder, name)) => folder.entry(name)?,
                None => None,
            };
            let same = saved.is_some_and(|s| {
                s.len == live.len
                    && s.modified == live.modified
                    && s.mode & EXECUTABLE == live.mode & EXECUTABLE
            });
            let changed = match same {
                true => None,
                false => match folder.read(name)? {
                    Some(bytes) => Some(bytes),
                    None => continue,
                },
            };
            files.push(SettingFile {
                rel,
                mode: live.mode,
                modified: live.modified,
                changed,
            });
        }
        settings.push(Setting { unit, files });
    }
    Ok(settings)
}

pub(super) fn units_in(folder: &Folder) -> io::Result<Vec<String>> {
    let mut units = Vec::new();
    for file in SETTING_FILES {
        let there = match find(folder, Path::new(file))? {
            Some((at, name)) => at.entry(name)?,
            None => None,
        };
        if there.is_some_and(|e| e.kind == Kind::File) {
            units.push(file.to_string());
        }
    }
    if folder.child(HOOKS).is_ok_and(|hooks| hooks.is_some()) {
        units.push(HOOKS.to_string());
    }
    if let Some(records) = folder.child(WORKTREE_RECORDS)? {
        for name in records.names()? {
            if let Some(name) = name.to_str() {
                units.push(format!("{WORKTREE_RECORDS}/{name}"));
            }
        }
    }
    Ok(units)
}

fn remove_unit(workspace: &Path, unit: &str) -> io::Result<()> {
    let path = workspace.join(HISTORY_SUBPATH).join(SETTINGS).join(unit);
    match std::fs::symlink_metadata(&path) {
        Ok(found) if found.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Files that Git makes again, or that only a running command needs.
fn is_left_out(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    matches!(&*name, "logs" | "modules") || name.ends_with(".lock") || name.ends_with(".sample")
}

/// The regular files at `rel` and below it. No link is followed.
pub(super) fn files_below(root: &Folder, rel: &Path) -> io::Result<Vec<PathBuf>> {
    let Some((folder, name)) = find(root, rel)? else {
        return Ok(Vec::new());
    };
    match folder.entry(name)?.map(|entry| entry.kind) {
        Some(Kind::File) => Ok(vec![rel.to_path_buf()]),
        Some(Kind::Folder) => {
            let Some(inner) = folder.child(name)? else {
                return Ok(Vec::new());
            };
            let mut files = Vec::new();
            for name in inner.names()? {
                if !is_left_out(&name) {
                    files.extend(files_below(root, &rel.join(name))?);
                }
            }
            Ok(files)
        }
        _ => Ok(Vec::new()),
    }
}

/// The open folder of `rel`, and its final name.
fn find<'p>(root: &Folder, rel: &'p Path) -> io::Result<Option<(Folder, &'p OsStr)>> {
    let Some(name) = rel.file_name() else {
        return Ok(None);
    };
    let mut at = root.again()?;
    for part in rel.parent().into_iter().flat_map(Path::components) {
        match at.child(part.as_os_str())? {
            Some(next) => at = next,
            None => return Ok(None),
        }
    }
    Ok(Some((at, name)))
}

/// [`find`], creating the folders on the way.
pub(super) fn split<'p>(root: &Folder, rel: &'p Path) -> io::Result<(Folder, &'p OsStr)> {
    let name = rel.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let mut at = root.again()?;
    for part in rel.parent().into_iter().flat_map(Path::components) {
        at = at.child_or_create(part.as_os_str())?;
    }
    Ok((at, name))
}
