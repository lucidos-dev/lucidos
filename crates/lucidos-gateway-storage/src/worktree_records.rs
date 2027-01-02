//! The Git worktree records that Trash saves, removes and puts back.
use crate::workspace_git_links::{control_file, joined, link_contents, link_path};
use lucidos_gateway_base::BoxError;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

const GIT_CRYPT: &str = "git-crypt";
const FSMONITOR_SOCKET: &str = "fsmonitor--daemon.ipc";
const RECOVERED_RECORD: &str = "lucidos-git-record";
pub(crate) const RECOVERY_HEAD: &str = "lucidos-recovery-head";
pub(crate) const RECOVERY_PACK: &str = "index-objects.pack";

/// A repository with worktrees in one workspace, wherever that folder is now.
pub(crate) struct Repository<'a> {
    pub path: PathBuf,
    inside_workspace: bool,
    original: &'a Path,
    current: &'a Path,
}

impl<'a> Repository<'a> {
    /// `stored` is relative when the repository is inside the workspace.
    pub fn new(stored: &Path, original: &'a Path, current: &'a Path) -> Self {
        Self {
            path: current.join(stored),
            inside_workspace: stored.is_relative(),
            original,
            current,
        }
    }

    /// The live records whose worktree is in the workspace.
    pub fn records(&self) -> Result<Vec<PathBuf>, BoxError> {
        let records = match std::fs::read_dir(self.path.join("worktrees")) {
            Ok(records) => records,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut found = Vec::new();
        for record in records {
            let record = record?;
            if !record.file_type()?.is_dir() {
                return Err("unexpected Git worktree administrative entry".into());
            }
            let target = gitdir_target(&record.path())?;
            if target.starts_with(self.original) || target.starts_with(self.current) {
                found.push(record.path());
            }
        }
        Ok(found)
    }

    /// Refuse a record that holds anything a backup cannot save. A key folder
    /// passes only when `saved` already holds the same files.
    pub fn check(&self, record: &Path, saved: Option<&Path>) -> Result<(), BoxError> {
        for item in std::fs::read_dir(record)? {
            let item = item?;
            let kind = item.file_type()?;
            if item.file_name() == GIT_CRYPT {
                if kind.is_symlink() {
                    self.check_key_link(&item.path())?;
                } else {
                    let saved = saved.map(|saved| saved.join(GIT_CRYPT));
                    if !kind.is_dir() || !already_saved(&item.path(), saved.as_deref())? {
                        return Err(format!(
                            "{} holds a git-crypt key that is not a link to its repository. Trash never copies or deletes such a key. Move it out of that folder, then retry",
                            item.path().display()
                        )
                        .into());
                    }
                }
            } else if !is_fsmonitor_socket(&item)? {
                check_plain(&item)?;
            }
        }
        Ok(())
    }

    fn check_key_link(&self, link: &Path) -> Result<(), BoxError> {
        let parent = link.parent().ok_or("Git link has no parent")?;
        let target = joined(parent, &std::fs::read_link(link)?);
        let target = match target.strip_prefix(self.original) {
            Ok(suffix) => self.current.join(suffix),
            Err(_) => target,
        };
        let own = self.path.join(GIT_CRYPT);
        let accepted = target == own
            || match target.canonicalize() {
                Ok(found) => match own.canonicalize() {
                    Ok(own) => found == own,
                    Err(e) if e.kind() == ErrorKind::NotFound => false,
                    Err(e) => return Err(e.into()),
                },
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    self.inside_workspace && target.file_name() == Some(GIT_CRYPT.as_ref())
                }
                Err(e) => return Err(e.into()),
            };
        if !accepted {
            return Err(format!(
                "{} links to a git-crypt key outside its repository. Remove that link, then retry",
                link.display()
            )
            .into());
        }
        Ok(())
    }

    /// Copy a live record without its git-crypt link or fsmonitor socket.
    pub fn back_up(&self, record: &Path, destination: &Path) -> Result<(), BoxError> {
        self.check(record, None)?;
        copy_record(record, destination, |item| {
            Ok(is_key_link(item)? || is_fsmonitor_socket(item)?)
        })
    }

    /// The live record that `saved` was copied from, if it is still the same.
    pub fn live(&self, saved: &Path) -> Result<Option<PathBuf>, BoxError> {
        let name = saved.file_name().ok_or("invalid worktree record name")?;
        let live = self.path.join("worktrees").join(name);
        match std::fs::symlink_metadata(&live) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let same = control_file(&live.join("gitdir"))? == control_file(&saved.join("gitdir"))?;
        Ok(same.then_some(live))
    }

    /// Remove the live record of `saved`. Like `git worktree prune`, keep a
    /// locked record and one whose worktree still exists. `entry` is the name
    /// of the Trash entry, so only its own leftover is ever deleted.
    pub fn remove(&self, saved: &Path, entry: &str) -> Result<(), BoxError> {
        let removed = self.path.join(format!("lucidos-removed-{entry}"));
        match std::fs::remove_dir_all(&removed) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let Some(live) = self.live(saved)? else {
            return Ok(());
        };
        if exists(&live.join("locked"))? || exists(&gitdir_target(&live)?)? {
            return Ok(());
        }
        self.check(&live, Some(saved))?;
        std::fs::rename(&live, &removed)?;
        std::fs::File::open(&self.path)?.sync_all()?;
        std::fs::remove_dir_all(&removed)?;
        std::fs::File::open(&self.path)?.sync_all()?;
        Ok(())
    }
}

/// Whether the path exists. Only the system saying it does not means `false`.
pub(crate) fn exists(path: &Path) -> Result<bool, BoxError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// The saved records in one repository's backup folder.
pub(crate) fn saved_records(directory: &Path) -> Result<Vec<PathBuf>, BoxError> {
    let saved = match std::fs::read_dir(directory) {
        Ok(saved) => saved,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut records = Vec::new();
    for record in saved {
        let record = record?;
        if !record.file_type()?.is_dir() {
            return Err("invalid worktree recovery record".into());
        }
        records.push(record.path());
    }
    Ok(records)
}

/// Where a live record says its worktree is. Git may store a relative path.
fn gitdir_target(record: &Path) -> Result<PathBuf, BoxError> {
    let raw = control_file(&record.join("gitdir"))?;
    Ok(joined(record, link_path(&raw)?))
}

/// The worktree of a saved record, relative to the workspace it was in.
/// `old_record` is where the record was when it was saved.
pub(crate) fn saved_worktree(
    saved: &Path,
    old_record: &Path,
    old_workspaces: [&Path; 2],
) -> Result<PathBuf, BoxError> {
    let raw = control_file(&saved.join("gitdir"))?;
    let old = joined(old_record, link_path(&raw)?);
    let dot_git = old
        .strip_prefix(old_workspaces[0])
        .or_else(|_| old.strip_prefix(old_workspaces[1]))?;
    Ok(dot_git
        .parent()
        .ok_or("invalid Git worktree link")?
        .to_owned())
}

/// Point a staged record at the new workspace location.
pub(crate) fn rebase_gitdir(
    staged: &Path,
    old_record: &Path,
    new_record: &Path,
    old_workspaces: [&Path; 2],
    target: &Path,
) -> Result<(), BoxError> {
    let file = staged.join("gitdir");
    let raw = control_file(&file)?;
    let previous = link_path(&raw)?;
    let worktree = saved_worktree(staged, old_record, old_workspaces)?;
    std::fs::write(
        &file,
        link_contents(
            b"",
            previous,
            new_record,
            &target.join(worktree).join(".git"),
        ),
    )?;
    std::fs::File::open(file)?.sync_all()?;
    Ok(())
}

/// Link a restored record to its repository's git-crypt folder, as the engine
/// does. Replace only a link whose target is gone.
pub(crate) fn link_key(repository: &Path, record: &Path) -> Result<(), BoxError> {
    let key = repository.join(GIT_CRYPT);
    let link = record.join(GIT_CRYPT);
    if !exists(&key)? {
        return Ok(());
    }
    match std::fs::symlink_metadata(&link) {
        Ok(metadata) if metadata.is_symlink() && !link.try_exists()? => {
            std::fs::remove_file(&link)?;
        }
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    std::os::unix::fs::symlink(&key, &link)?;
    std::fs::File::open(record)?.sync_all()?;
    Ok(())
}

/// Copy a saved record into `folder` without a partial copy ever showing.
pub(crate) fn place_record(saved: &Path, folder: &Path) -> Result<(), BoxError> {
    let placed = folder.join(RECOVERED_RECORD);
    if exists(&placed)? {
        if same_record(saved, &placed)? {
            return Ok(());
        }
        return Err(format!("{} is occupied", placed.display()).into());
    }
    let staging = tempfile::tempdir_in(folder)?;
    let staged = staging.path().join("record");
    copy_git_record(saved, &staged)?;
    crate::trash::rename_exclusive(&staged, &placed)?;
    std::fs::File::open(folder)?.sync_all()?;
    Ok(())
}

/// Whether an earlier try already put `saved` in `folder`.
pub(crate) fn holds_record(folder: &Path, saved: &Path) -> Result<bool, BoxError> {
    let placed = folder.join(RECOVERED_RECORD);
    Ok(exists(&placed)? && same_record(saved, &placed)?)
}

fn is_key_link(item: &std::fs::DirEntry) -> Result<bool, BoxError> {
    Ok(item.file_name() == GIT_CRYPT && item.file_type()?.is_symlink())
}

fn is_fsmonitor_socket(item: &std::fs::DirEntry) -> Result<bool, BoxError> {
    Ok(item.file_name() == FSMONITOR_SOCKET && item.file_type()?.is_socket())
}

fn check_plain(item: &std::fs::DirEntry) -> Result<(), BoxError> {
    let kind = item.file_type()?;
    if kind.is_dir() {
        for item in std::fs::read_dir(item.path())? {
            check_plain(&item?)?;
        }
    } else if !kind.is_file() {
        return Err(format!(
            "Git worktree recovery records must not contain symlinks or special files: {}",
            item.path().display()
        )
        .into());
    }
    Ok(())
}

fn already_saved(live: &Path, saved: Option<&Path>) -> Result<bool, BoxError> {
    match saved {
        Some(saved) if exists(saved)? => Ok(files(saved)? == files(live)?),
        _ => Ok(false),
    }
}

/// Copy a saved record. Refuse links and special files without reading them.
pub(crate) fn copy_git_record(source: &Path, destination: &Path) -> Result<(), BoxError> {
    copy_record(source, destination, |_| Ok(false))
}

fn copy_record(
    source: &Path,
    destination: &Path,
    skip: impl Fn(&std::fs::DirEntry) -> Result<bool, BoxError>,
) -> Result<(), BoxError> {
    std::fs::create_dir(destination)?;
    for item in std::fs::read_dir(source)? {
        let item = item?;
        if skip(&item)? {
            continue;
        }
        let target = destination.join(item.file_name());
        let kind = item.file_type()?;
        if kind.is_dir() {
            copy_git_record(&item.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(item.path(), &target)?;
            std::fs::File::open(target)?.sync_all()?;
        } else {
            check_plain(&item)?;
        }
    }
    std::fs::File::open(destination)?.sync_all()?;
    Ok(())
}

/// Whether two records hold the same Git state. Ignores what a backup skips
/// and what it adds.
pub(crate) fn same_record(saved: &Path, destination: &Path) -> Result<bool, BoxError> {
    Ok(files(saved)? == files(destination)?)
}

fn files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, BoxError> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) -> Result<(), BoxError> {
        for item in std::fs::read_dir(at)? {
            let item = item?;
            let name = item.file_name();
            if at == root
                && (name == RECOVERY_PACK
                    || name == RECOVERY_HEAD
                    || is_key_link(&item)?
                    || is_fsmonitor_socket(&item)?)
            {
                continue;
            }
            let kind = item.file_type()?;
            if kind.is_dir() {
                walk(root, &item.path(), out)?;
            } else if kind.is_file() {
                out.insert(
                    item.path().strip_prefix(root)?.to_owned(),
                    std::fs::read(item.path())?,
                );
            } else {
                return Err("unsafe Git recovery record".into());
            }
        }
        Ok(())
    }
    crate::trash::folder_identity(root)?;
    let mut out = BTreeMap::new();
    walk(root, root, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::trash::tests::{git, workspace};
    use crate::trash::{Entry, Phase};
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    const KEY: &[u8] = b"test git-crypt key bytes";

    struct Fixture {
        temp: tempfile::TempDir,
        source: PathBuf,
        repository: PathBuf,
        record: PathBuf,
    }

    impl Fixture {
        fn new(internal: bool) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let source = base.join("workspace");
            let checkout = if internal {
                source.clone()
            } else {
                base.join("external")
            };
            std::fs::create_dir_all(source.join(".lucidos/worktrees")).unwrap();
            std::fs::create_dir_all(&checkout).unwrap();
            git(&checkout, &["init"]);
            git(&checkout, &["commit", "--allow-empty", "-m", "initial"]);
            let worktree = source.join(".lucidos/worktrees/scratch");
            git(
                &checkout,
                &["worktree", "add", "-b", "work", worktree.to_str().unwrap()],
            );
            let repository = checkout.join(".git");
            Self {
                record: repository.join("worktrees/scratch"),
                temp,
                source,
                repository,
            }
        }

        fn write_key(folder: &Path) {
            std::fs::create_dir_all(folder.join("keys")).unwrap();
            std::fs::write(folder.join("keys/default"), KEY).unwrap();
        }

        fn trash(&self) -> PathBuf {
            self.temp.path().join("deleted")
        }

        fn prepare(&self) -> Result<(Entry, PathBuf), lucidos_gateway_base::BoxError> {
            Entry::prepare(&self.trash(), &workspace(), self.source.clone(), |_| Ok(()))
        }

        fn delete(&self) -> (Entry, PathBuf) {
            let (mut entry, root) = self.prepare().unwrap();
            drop_folder(&mut entry, &root);
            entry.prune_worktrees(&root).unwrap();
            (entry, root)
        }

        fn refuses_before_a_journal(&self) -> String {
            let error = self.prepare().unwrap_err().to_string();
            assert_eq!(std::fs::read_dir(self.trash()).unwrap().count(), 0);
            assert!(self.record.is_dir() && self.source.is_dir());
            error
        }
    }

    fn drop_folder(entry: &mut Entry, root: &Path) {
        entry.move_folder(root).unwrap();
        entry.phase = Phase::DatabaseDropped;
        entry.save(root).unwrap();
    }

    fn put_back(entry: &Entry, root: &Path) {
        std::fs::rename(root.join("workspace"), &entry.original_dir).unwrap();
        entry.restore_worktrees(root).unwrap();
        entry.restore_worktrees(root).unwrap();
    }

    fn holds_key(folder: &Path) -> bool {
        std::fs::read_dir(folder).unwrap().any(|item| {
            let item = item.unwrap();
            let kind = item.file_type().unwrap();
            if kind.is_dir() {
                return holds_key(&item.path());
            }
            kind.is_file()
                && std::fs::read(item.path())
                    .unwrap()
                    .windows(KEY.len())
                    .any(|bytes| bytes == KEY)
        })
    }

    #[test]
    fn git_crypt_link_survives_delete_and_restore_without_its_key_in_trash() {
        let at = Fixture::new(false);
        let key = at.repository.join("git-crypt");
        Fixture::write_key(&key);
        symlink(&key, at.record.join("git-crypt")).unwrap();
        let (entry, root) = at.delete();
        assert!(!holds_key(&root));
        assert!(!at.record.exists());
        assert!(holds_key(&key));
        put_back(&entry, &root);
        assert_eq!(
            std::fs::read_link(at.record.join("git-crypt")).unwrap(),
            key
        );
        git(
            &at.source.join(".lucidos/worktrees/scratch"),
            &["status", "--porcelain"],
        );
    }

    #[test]
    fn git_crypt_link_left_stale_by_a_move_is_replaced_on_restore() {
        let at = Fixture::new(true);
        let key = at.repository.join("git-crypt");
        Fixture::write_key(&key);
        symlink(
            at.temp.path().join("old-home/.git/git-crypt"),
            at.record.join("git-crypt"),
        )
        .unwrap();
        let (entry, root) = at.delete();
        put_back(&entry, &root);
        assert_eq!(
            std::fs::read_link(at.record.join("git-crypt")).unwrap(),
            key
        );
    }

    #[test]
    fn git_crypt_link_of_a_locked_repository_is_accepted() {
        let at = Fixture::new(false);
        symlink(at.repository.join("git-crypt"), at.record.join("git-crypt")).unwrap();
        let (entry, root) = at.delete();
        put_back(&entry, &root);
        assert!(std::fs::symlink_metadata(at.record.join("git-crypt")).is_err());
    }

    #[test]
    fn foreign_links_are_refused_by_name_before_a_journal() {
        for present in [true, false] {
            let at = Fixture::new(false);
            let foreign = at.temp.path().join("elsewhere/git-crypt");
            if present {
                Fixture::write_key(&foreign);
            }
            symlink(&foreign, at.record.join("git-crypt")).unwrap();
            assert!(at.refuses_before_a_journal().contains("git-crypt"));
        }
        let at = Fixture::new(false);
        symlink(at.temp.path(), at.record.join("logs-link")).unwrap();
        assert!(at.refuses_before_a_journal().contains("logs-link"));
    }

    #[test]
    fn a_key_only_in_the_record_is_never_copied_or_deleted() {
        let at = Fixture::new(false);
        let key = at.record.join("git-crypt");
        Fixture::write_key(&key);
        assert!(at.refuses_before_a_journal().contains("git-crypt"));

        std::fs::rename(&key, at.temp.path().join("aside")).unwrap();
        let (mut entry, root) = at.prepare().unwrap();
        std::fs::rename(at.temp.path().join("aside"), &key).unwrap();
        assert!(entry.complete_worktree_backup(&root).is_err());
        drop_folder(&mut entry, &root);
        assert!(entry.complete_worktree_backup(&root).is_err());
        assert!(entry.prune_worktrees(&root).is_err());
        assert!(holds_key(&key));
        assert!(!holds_key(&root));

        let at = Fixture::new(false);
        let (entry, root) = at.prepare().unwrap();
        let key = at.record.join("git-crypt");
        Fixture::write_key(&key);
        std::fs::remove_file(root.join("git-worktrees/complete")).unwrap();
        assert!(entry.complete_worktree_backup(&root).is_err());
        assert!(holds_key(&key));
        assert!(!holds_key(&root));
    }

    #[test]
    fn a_key_folder_saved_by_an_older_version_is_put_back() {
        let at = Fixture::new(false);
        let (mut entry, root) = at.prepare().unwrap();
        Fixture::write_key(&at.record.join("git-crypt"));
        Fixture::write_key(&root.join("git-worktrees/0/scratch/git-crypt"));
        drop_folder(&mut entry, &root);
        entry.prune_worktrees(&root).unwrap();
        assert!(!at.record.exists());
        put_back(&entry, &root);
        assert!(holds_key(&at.record.join("git-crypt")));
    }

    #[test]
    fn delete_keeps_records_it_did_not_save() {
        let at = Fixture::new(false);
        let checkout = at.repository.parent().unwrap().to_owned();
        let unplugged = at.temp.path().join("unplugged");
        git(
            &checkout,
            &["worktree", "add", "--detach", unplugged.to_str().unwrap()],
        );
        std::fs::rename(&unplugged, at.temp.path().join("drive")).unwrap();
        let (mut entry, root) = at.prepare().unwrap();
        drop_folder(&mut entry, &root);
        let gitdir = at.record.join("gitdir");
        let ours = std::fs::read(&gitdir).unwrap();
        std::fs::write(&gitdir, "/another/scratch/.git\n").unwrap();
        entry.prune_worktrees(&root).unwrap();
        assert!(at.record.is_dir(), "a reused name is not ours");
        std::fs::write(&gitdir, ours).unwrap();
        entry.prune_worktrees(&root).unwrap();
        entry.prune_worktrees(&root).unwrap();
        assert!(!at.record.exists());
        assert!(at.repository.join("worktrees/unplugged").is_dir());
    }

    #[test]
    fn delete_removes_only_its_own_leftover_from_the_repository() {
        let at = Fixture::new(false);
        let unrelated = at.repository.join("lucidos-removed-scratch");
        std::fs::create_dir(&unrelated).unwrap();
        std::fs::write(unrelated.join("notes"), "keep").unwrap();
        let (mut entry, root) = at.prepare().unwrap();
        drop_folder(&mut entry, &root);
        let own = root.file_name().unwrap().to_str().unwrap();
        let leftover = at.repository.join(format!("lucidos-removed-{own}"));
        std::fs::rename(&at.record, &leftover).unwrap();
        entry.prune_worktrees(&root).unwrap();
        assert!(!leftover.exists());
        assert!(unrelated.join("notes").is_file());
    }

    #[test]
    fn a_locked_record_stays_and_restores_in_place() {
        let at = Fixture::new(false);
        std::fs::write(at.record.join("locked"), "").unwrap();
        let (entry, root) = at.delete();
        assert!(at.record.is_dir());
        assert!(note(&at).contains("keeps its branch"));
        put_back(&entry, &root);
        assert_eq!(
            std::fs::read_to_string(at.record.join("HEAD")).unwrap(),
            "ref: refs/heads/work\n"
        );
    }

    #[test]
    fn a_relative_worktree_link_is_saved_and_restored() {
        let at = Fixture::new(false);
        let gitdir = at.record.join("gitdir");
        let relative = "../../../../workspace/.lucidos/worktrees/scratch/.git\n";
        std::fs::write(&gitdir, relative).unwrap();
        assert_eq!(
            crate::trash::retained_branches(&at.source).unwrap(),
            ["work"]
        );
        let (entry, root) = at.delete();
        assert!(!at.record.exists());
        put_back(&entry, &root);
        assert_eq!(std::fs::read_to_string(&gitdir).unwrap(), relative);
    }

    #[test]
    fn a_leftover_fsmonitor_socket_does_not_stop_a_delete() {
        let at = Fixture::new(false);
        let socket = at.record.join(super::FSMONITOR_SOCKET);
        // A macOS temp path overflows the 104-byte socket address, so bind through a short link.
        let short = lucidos_engine_socket::test_support::short_test_dir().unwrap();
        symlink(&at.record, short.path().join("r")).unwrap();
        let bound = short.path().join("r").join(super::FSMONITOR_SOCKET);
        let _listener = std::os::unix::net::UnixListener::bind(bound).unwrap();
        assert!(socket.exists());
        let (entry, root) = at.delete();
        put_back(&entry, &root);
        assert!(!socket.exists());
    }

    fn checkout(at: &Fixture) -> PathBuf {
        at.repository.parent().unwrap().to_owned()
    }

    fn recovered(at: &Fixture) -> PathBuf {
        at.source.join(".lucidos/recovered-worktrees/scratch")
    }

    fn write_dump(entry: &mut Entry, root: &Path) {
        std::fs::write(root.join("database.dump"), "dump").unwrap();
        entry.dump_ready = true;
        entry.save(root).unwrap();
    }

    fn recover(entry: &mut Entry, root: &Path) {
        write_dump(entry, root);
        entry.begin_recovery(root).unwrap();
        entry.recover_folder(root).unwrap();
        entry.recover_folder(root).unwrap();
        entry.phase = Phase::Restored;
        entry.save(root).unwrap();
    }

    fn row(at: &Fixture) -> crate::trash::Listing {
        crate::trash::list(at.temp.path()).unwrap().remove(0)
    }

    #[test]
    fn a_restore_never_starts_without_the_copies_it_needs_to_finish() {
        for lost in [
            "git-worktrees/complete",
            "git-worktrees/0/scratch/lucidos-recovery-head",
            "git-worktrees/0/scratch/index-objects.pack",
            "database.dump",
            "workspace",
        ] {
            for phase in [Phase::DatabaseDropped, Phase::Completed] {
                let at = Fixture::new(false);
                let (mut entry, root) = at.delete();
                write_dump(&mut entry, &root);
                entry.phase = phase.clone();
                entry.save(&root).unwrap();
                assert!(row(&at).restore_available, "{lost}");
                let aside = at.temp.path().join("aside");
                std::fs::rename(root.join(lost), &aside).unwrap();
                let withheld = row(&at);
                assert!(!withheld.restore_available, "{lost}");
                let warning = withheld.warning.unwrap();
                assert!(warning.contains(root.to_str().unwrap()), "{warning}");
                assert!(entry.begin_recovery(&root).is_err(), "{lost}");
                let id = root.file_name().unwrap().to_str().unwrap();
                let (saved, _) = Entry::load(&at.trash(), id).unwrap();
                assert_eq!(saved.phase, phase, "{lost}");
                std::fs::rename(&aside, root.join(lost)).unwrap();
                recover(&mut entry, &root);
                assert!(at.record.is_dir());
            }
        }
    }

    #[test]
    fn a_stopped_restore_keeps_its_restore_button_and_completes() {
        let at = Fixture::new(false);
        let (mut entry, root) = at.delete();
        write_dump(&mut entry, &root);
        entry.phase = Phase::Completed;
        entry.save(&root).unwrap();
        entry.begin_recovery(&root).unwrap();
        std::fs::rename(root.join("workspace"), &at.source).unwrap();
        assert!(row(&at).restore_available);
        recover(&mut entry, &root);
        assert!(at.record.is_dir() && at.source.is_dir());
    }

    #[test]
    fn a_saved_record_of_a_missing_repository_needs_no_commit() {
        let at = Fixture::new(false);
        let (mut entry, root) = at.delete();
        write_dump(&mut entry, &root);
        std::fs::remove_file(root.join("git-worktrees/0/scratch/lucidos-recovery-head")).unwrap();
        std::fs::remove_dir_all(checkout(&at)).unwrap();
        assert!(row(&at).restore_available);
        recover(&mut entry, &root);
        assert!(recovered(&at).is_dir());
    }

    fn note(at: &Fixture) -> String {
        std::fs::create_dir_all(at.trash()).unwrap();
        let rows = crate::trash::list(at.temp.path()).unwrap();
        rows[0].warning.clone().unwrap_or_default()
    }

    #[test]
    fn a_worktree_without_its_repository_is_kept_and_restored_as_files() {
        for cloned_again in [false, true] {
            let at = Fixture::new(false);
            let draft = at.source.join(".lucidos/worktrees/scratch/draft.txt");
            std::fs::write(&draft, "unsaved").unwrap();
            std::fs::remove_dir_all(checkout(&at)).unwrap();
            if cloned_again {
                std::fs::create_dir(checkout(&at)).unwrap();
                git(&checkout(&at), &["init"]);
            }
            assert!(crate::trash::retained_branches(&at.source)
                .unwrap()
                .is_empty());
            let (mut entry, root) = at.delete();
            assert_eq!(
                entry.missing_repositories,
                std::slice::from_ref(&at.repository)
            );
            assert!(note(&at).contains(checkout(&at).to_str().unwrap()));
            recover(&mut entry, &root);
            assert!(!draft.exists());
            assert_eq!(
                std::fs::read_to_string(recovered(&at).join("draft.txt")).unwrap(),
                "unsaved"
            );
            assert!(note(&at).contains(recovered(&at).to_str().unwrap()));
        }
    }

    #[test]
    fn a_repository_lost_while_in_trash_leaves_its_saved_commits_with_the_files() {
        let at = Fixture::new(false);
        let worktree = at.source.join(".lucidos/worktrees/scratch");
        std::fs::write(worktree.join("draft.txt"), "unsaved").unwrap();
        git(&worktree, &["commit", "--allow-empty", "-m", "only here"]);
        let commit = git(&worktree, &["rev-parse", "HEAD"]);
        let (mut entry, root) = at.delete();
        std::fs::remove_dir_all(checkout(&at)).unwrap();
        recover(&mut entry, &root);
        assert_eq!(entry.recovered_worktrees, [PathBuf::from("scratch")]);
        assert!(recovered(&at).join("draft.txt").is_file());
        let record = recovered(&at).join("lucidos-git-record");
        assert_eq!(
            std::fs::read_to_string(record.join("lucidos-recovery-head")).unwrap(),
            commit
        );
        let fresh = at.temp.path().join("fresh");
        std::fs::create_dir(&fresh).unwrap();
        git(&fresh, &["init"]);
        let unpacked = std::process::Command::new("git")
            .current_dir(&fresh)
            .arg("unpack-objects")
            .stdin(std::fs::File::open(record.join("index-objects.pack")).unwrap())
            .status()
            .unwrap();
        assert!(unpacked.success());
        assert_eq!(git(&fresh, &["cat-file", "-t", commit.trim()]), "commit\n");
    }

    #[test]
    fn a_workspace_opened_through_a_linked_parent_recovers_its_files() {
        let at = Fixture::new(false);
        let link = at.temp.path().join("link");
        symlink(at.source.parent().unwrap(), &link).unwrap();
        let (mut entry, root) = Entry::prepare(
            &at.trash(),
            &workspace(),
            link.join("workspace"),
            |_| Ok(()),
        )
        .unwrap();
        drop_folder(&mut entry, &root);
        entry.prune_worktrees(&root).unwrap();
        assert!(!at.record.exists());
        std::fs::remove_dir_all(checkout(&at)).unwrap();
        recover(&mut entry, &root);
        assert_eq!(entry.recovered_worktrees, [PathBuf::from("scratch")]);
        assert!(recovered(&at).join("lucidos-git-record").is_dir());
    }

    #[test]
    fn recovered_files_never_follow_a_link_out_of_the_workspace() {
        let at = Fixture::new(false);
        let outside = at.temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = at.source.join(".lucidos/recovered-worktrees");
        symlink(&outside, &link).unwrap();
        let (mut entry, root) = at.delete();
        std::fs::remove_dir_all(checkout(&at)).unwrap();
        write_dump(&mut entry, &root);
        entry.begin_recovery(&root).unwrap();
        let error = entry.recover_folder(&root).unwrap_err().to_string();
        assert!(error.contains("recovered-worktrees"), "{error}");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        assert!(at.source.join(".lucidos/worktrees/scratch").is_dir());
        std::fs::remove_file(&link).unwrap();
        entry.recover_folder(&root).unwrap();
        assert!(recovered(&at).is_dir());
    }

    #[test]
    fn recovered_files_never_replace_an_earlier_recovery() {
        let at = Fixture::new(false);
        std::fs::create_dir_all(recovered(&at)).unwrap();
        std::fs::write(recovered(&at).join("earlier"), "keep").unwrap();
        std::fs::remove_dir_all(checkout(&at)).unwrap();
        let (mut entry, root) = at.delete();
        recover(&mut entry, &root);
        assert_eq!(entry.recovered_worktrees, [PathBuf::from("scratch-2")]);
        assert!(recovered(&at).join("earlier").is_file());
        assert!(recovered(&at).with_file_name("scratch-2").is_dir());
    }

    #[test]
    fn an_unknown_repository_state_refuses_the_delete() {
        use std::os::unix::fs::PermissionsExt;
        let at = Fixture::new(false);
        let hidden = at.temp.path().join("external");
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(&hidden, mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&hidden).is_err();
        let refused = at.prepare().is_err();
        std::fs::set_permissions(&hidden, mode(0o755)).unwrap();
        assert!(refused || !unreadable, "root can read every folder");

        let at = Fixture::new(false);
        std::fs::remove_dir_all(checkout(&at)).unwrap();
        std::fs::write(checkout(&at), "a file now").unwrap();
        assert!(at.prepare().is_err());
        assert_eq!(std::fs::read_dir(at.trash()).unwrap().count(), 0);
    }

    #[test]
    fn a_delete_interrupted_before_the_prune_restores() {
        let at = Fixture::new(false);
        let (mut entry, root) = at.prepare().unwrap();
        entry.move_folder(&root).unwrap();
        recover(&mut entry, &root);
        assert!(entry.recovered_worktrees.is_empty());
        let worktree = at.source.join(".lucidos/worktrees/scratch");
        assert_eq!(
            git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "work\n"
        );
    }

    #[test]
    fn a_journal_from_an_older_version_still_loads() {
        let at = Fixture::new(false);
        let (_, root) = at.prepare().unwrap();
        let journal = root.join("entry.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
        for field in ["missing_repositories", "recovered_worktrees"] {
            assert!(value.as_object_mut().unwrap().remove(field).is_some());
        }
        std::fs::write(&journal, value.to_string()).unwrap();
        let name = root.file_name().unwrap().to_str().unwrap();
        let (entry, _) = Entry::load(&at.trash(), name).unwrap();
        assert!(entry.missing_repositories.is_empty());
    }
}
