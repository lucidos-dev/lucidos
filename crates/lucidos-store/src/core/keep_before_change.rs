//! Commits what a write or delete is about to destroy.
//!
//! INVARIANT: Uncommitted content is in Git history before an engine writer
//! replaces or deletes it. If that commit fails, the caller changes nothing.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use git2::{Index, Repository};

use super::commit_staging::{index_entry, put_entry, RepoKind};
use super::pinned_path::PinnedPath;
use super::repository_lock::WorkspaceRepoLock;
use super::{commit_tree, reset_index_to_head, retry_while_repo_contended, IndexBase, DATA_DIR};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpcomingChange {
    Replace,
    Delete,
}

impl UpcomingChange {
    fn message(self, files: &[PathBuf]) -> String {
        let done = self.done();
        match files {
            [only] => format!("Keep {} before it is {done}", only.display()),
            many => format!("Keep {} files before they are {done}", many.len()),
        }
    }

    pub(super) fn refused(self, why: BoxError) -> BoxError {
        let refusal = self.refusal();
        format!("Nothing was {refusal}: the version already there was not saved first: {why}")
            .into()
    }

    pub(super) fn done(self) -> &'static str {
        match self {
            Self::Replace => "replaced",
            Self::Delete => "deleted",
        }
    }

    fn refusal(self) -> &'static str {
        match self {
            Self::Replace => "written",
            Self::Delete => "deleted",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WhyNotKept {
    Ignored,
    NestedRepository,
    OutsideRepository,
}

impl fmt::Display for WhyNotKept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ignored => "Git ignores",
            Self::NestedRepository => "a separate Git repository holds",
            Self::OutsideRepository => "a link leads outside the repository to",
        })
    }
}

/// The paths whose old content is in no commit, relative to the repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotKept(BTreeMap<PathBuf, WhyNotKept>);

impl NotKept {
    pub(super) fn one(path: PathBuf, why: WhyNotKept) -> Self {
        Self(BTreeMap::from([(path, why)]))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The fields an API answer adds, none when every old version was kept.
    pub fn reply_fields(&self) -> serde_json::Map<String, serde_json::Value> {
        let fields = self.note().map(|note| {
            [
                ("previous_version_kept".to_string(), false.into()),
                ("note".to_string(), note.into()),
            ]
        });
        fields.into_iter().flatten().collect()
    }

    pub fn note_after(&self, reply: String) -> String {
        match self.note() {
            Some(note) => format!("{reply}\n\n{note}"),
            None => reply,
        }
    }

    /// The sentence a reply adds, or `None` when every old version was kept.
    pub fn note(&self) -> Option<String> {
        const NAMED: usize = 5;
        if self.is_empty() {
            return None;
        }
        let mut reasons: Vec<String> = self
            .0
            .iter()
            .take(NAMED)
            .map(|(path, why)| format!("{why} `{}`", path.display()))
            .collect();
        if self.0.len() > NAMED {
            reasons.push(format!("{} more paths", self.0.len() - NAMED));
        }
        Some(format!(
            "No copy of the old version was kept: {}.",
            reasons.join(", ")
        ))
    }
}

/// Proof that the old content was kept while the repo lock was held. It borrows
/// the lock, so the file change and the final commit share that one hold.
#[must_use = "finish it after the final commit, and tell the caller what was not kept"]
#[derive(Debug)]
pub struct KeptBefore<'held> {
    not_kept: NotKept,
    _held: PhantomData<&'held WorkspaceRepoLock>,
}

impl KeptBefore<'_> {
    pub fn finish(self, commit: String) -> CommittedChange {
        CommittedChange {
            commit,
            not_kept: self.not_kept,
        }
    }

    pub fn into_not_kept(self) -> NotKept {
        self.not_kept
    }
}

#[derive(Clone, Debug)]
pub struct CommittedChange {
    pub commit: String,
    pub not_kept: NotKept,
}

impl CommittedChange {
    /// The API answer of a write that reports only its commit.
    pub fn reply(&self) -> serde_json::Value {
        let mut fields = self.not_kept.reply_fields();
        fields.insert("commit".to_string(), self.commit.clone().into());
        fields.into()
    }
}

/// Keep every target in one commit, before the first of them changes. A target
/// that does not exist has nothing to keep.
pub async fn keep_before_change<'held>(
    repo_root: &Path,
    held: &'held WorkspaceRepoLock,
    targets: &[PinnedPath],
    change: UpcomingChange,
) -> Result<KeptBefore<'held>, BoxError> {
    let root = repo_root.to_path_buf();
    let targets = targets.to_vec();
    let not_kept = tokio::task::spawn_blocking(move || keep(&root, &targets, change)).await??;
    Ok(kept(held, not_kept))
}

/// [`keep_before_change`] for a caller that already runs on a blocking thread.
pub fn keep_before_change_blocking<'held>(
    repo_root: &Path,
    held: &'held WorkspaceRepoLock,
    targets: &[PinnedPath],
    change: UpcomingChange,
) -> Result<KeptBefore<'held>, BoxError> {
    Ok(kept(held, keep(repo_root, targets, change)?))
}

pub(super) fn kept(_held: &WorkspaceRepoLock, not_kept: NotKept) -> KeptBefore<'_> {
    KeptBefore {
        not_kept,
        _held: PhantomData,
    }
}

fn keep(
    repo_root: &Path,
    targets: &[PinnedPath],
    change: UpcomingChange,
) -> Result<NotKept, BoxError> {
    let existing = existing_targets(targets).map_err(|e| change.refused(e.into()))?;
    if existing.is_empty() {
        return Ok(NotKept::default());
    }
    let commit = || -> Result<NotKept, BoxError> {
        let repo = Repository::open(repo_root)?;
        let roots = RepoRoots::of(repo_root)?;
        retry_while_repo_contended(|| {
            let kind = RepoKind::Workspace;
            commit_existing(&repo, kind, &roots, &existing, |files| {
                change.message(files)
            })
        })
        .map_err(Into::into)
    };
    commit().map_err(|why| change.refused(why))
}

/// A file where the path needs a folder means the path names nothing.
fn nothing_there(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn existing_targets(targets: &[PinnedPath]) -> io::Result<Vec<&Path>> {
    let mut existing = Vec::new();
    for target in targets {
        match std::fs::symlink_metadata(target.real()) {
            Ok(_) => existing.push(target.real()),
            Err(e) if nothing_there(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(existing)
}

/// `data/` can itself be a link, so its real folder maps back to its name.
pub(super) struct RepoRoots {
    data: Option<PathBuf>,
    pub(super) repo: PathBuf,
}

impl RepoRoots {
    pub(super) fn of(repo_root: &Path) -> io::Result<Self> {
        Ok(Self {
            data: std::fs::canonicalize(repo_root.join(DATA_DIR)).ok(),
            repo: std::fs::canonicalize(repo_root)?,
        })
    }

    pub(super) fn repo_path(&self, real: &Path) -> Option<PathBuf> {
        let in_data = self.data.as_ref().and_then(|d| real.strip_prefix(d).ok());
        match in_data {
            Some(rest) => Some(Path::new(DATA_DIR).join(rest)),
            None => real.strip_prefix(&self.repo).ok().map(Path::to_path_buf),
        }
    }
}

pub(super) fn commit_existing(
    repo: &Repository,
    kind: RepoKind,
    roots: &RepoRoots,
    existing: &[&Path],
    message: impl Fn(&[PathBuf]) -> String,
) -> Result<NotKept, git2::Error> {
    let (mut index, base) = index_at_head(repo)?;
    let mut found = Found::default();
    for real in existing {
        match roots.repo_path(real) {
            Some(path) => found.collect(repo, &index, real, &path, false)?,
            None => found.skip(real.to_path_buf(), WhyNotKept::OutsideRepository),
        }
    }
    let message = message(&found.files);
    commit_only(repo, kind, &mut index, base, &found.files, &[], &message)?;
    Ok(found.not_kept)
}

pub(super) fn index_at_head(repo: &Repository) -> Result<(Index, IndexBase), git2::Error> {
    let mut index = repo.index()?;
    let base = reset_index_to_head(repo, &mut index)?;
    if !base.is_some() {
        index.clear()?;
    }
    Ok((index, base))
}

/// Commit these paths and nothing else. `index` comes from [`index_at_head`].
///
/// INVARIANT: The commit holds HEAD's tree plus these paths. The index on disk
/// changes only at these paths, so what the user staged stays staged. It is
/// written before the commit, so an index that cannot be written stops both.
/// A commit that fails puts the whole index back as the user staged it.
pub(super) fn commit_only(
    repo: &Repository,
    kind: RepoKind,
    index: &mut Index,
    base: IndexBase,
    present: &[PathBuf],
    removed: &[PathBuf],
    message: &str,
) -> Result<(), git2::Error> {
    let mut entries = Vec::with_capacity(present.len());
    for path in present {
        let entry = index_entry(repo, index, path, kind)?;
        put_entry(index, &entry)?;
        entries.push(entry);
    }
    remove_paths(index, removed)?;
    let tree = index.write_tree()?;
    index.read(true)?;
    let committed = repo.head().ok().and_then(|head| head.peel_to_tree().ok());
    let unchanged = match &committed {
        Some(committed) => committed.id() == tree,
        None => entries.is_empty(),
    };
    if unchanged {
        return Ok(());
    }
    let staged = StagedIndex::read(index)?;
    for entry in &entries {
        put_entry(index, entry)?;
    }
    remove_paths(index, removed)?;
    index.write()?;
    if let Err(e) = commit_tree(repo, message, base, tree, kind) {
        staged.restore(index)?;
        return Err(e);
    }
    Ok(())
}

/// The user's index file, byte for byte, so a rollback also keeps what
/// `Index::iter` cannot show: conflict undo records and other extensions.
struct StagedIndex {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl StagedIndex {
    fn read(index: &Index) -> Result<Self, git2::Error> {
        let path = index
            .path()
            .ok_or_else(|| git2::Error::from_str("the index has no file"))?
            .to_path_buf();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(git2::Error::from_str(&format!("read the index: {e}"))),
        };
        Ok(Self { path, bytes })
    }

    fn restore(&self, index: &mut Index) -> Result<(), git2::Error> {
        let restored = match &self.bytes {
            Some(bytes) => self.replace_with(bytes),
            None => std::fs::remove_file(&self.path),
        };
        restored.map_err(|e| git2::Error::from_str(&format!("restore the index: {e}")))?;
        index.read(true)
    }

    /// INVARIANT: The new bytes go to a file this call created, never to a name
    /// that may already exist or be a link.
    fn replace_with(&self, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write as _;
        let folder = self.path.parent().unwrap_or(Path::new("."));
        let mut next = tempfile::NamedTempFile::new_in(folder)?;
        next.write_all(bytes)?;
        next.persist(&self.path).map_err(|e| e.error)?;
        Ok(())
    }
}

fn remove_paths(index: &mut Index, removed: &[PathBuf]) -> Result<(), git2::Error> {
    for path in removed {
        if index.get_path(path, 0).is_some() {
            index.remove_path(path)?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Found {
    files: Vec<PathBuf>,
    not_kept: NotKept,
}

impl Found {
    fn skip(&mut self, path: PathBuf, why: WhyNotKept) {
        self.not_kept.0.insert(path, why);
    }

    /// `index` holds HEAD's tree, so a path in it is a tracked one. A link is
    /// kept as a link and never entered.
    fn collect(
        &mut self,
        repo: &Repository,
        index: &Index,
        disk: &Path,
        path: &Path,
        in_nested: bool,
    ) -> Result<(), git2::Error> {
        let unreadable =
            |e: io::Error| git2::Error::from_str(&format!("cannot read '{}': {e}", path.display()));
        let kind = std::fs::symlink_metadata(disk)
            .map_err(unreadable)?
            .file_type();
        if !kind.is_dir() {
            let tracked = index.get_path(path, 0).is_some();
            if !(kind.is_file() || kind.is_symlink()) || (in_nested && !tracked) {
                return Ok(());
            }
            if !tracked && repo.is_path_ignored(path)? {
                self.skip(path.to_path_buf(), WhyNotKept::Ignored);
            } else {
                self.files.push(path.to_path_buf());
            }
            return Ok(());
        }
        let folder = path.join("");
        let has_tracked = index.find_prefix(folder.as_os_str().as_bytes()).is_ok();
        let nested = std::fs::symlink_metadata(disk.join(".git")).is_ok();
        if nested {
            self.skip(path.to_path_buf(), WhyNotKept::NestedRepository);
        }
        let in_nested = in_nested || nested;
        if !has_tracked {
            if in_nested {
                return Ok(());
            }
            if repo.is_path_ignored(&folder)? {
                self.skip(path.to_path_buf(), WhyNotKept::Ignored);
                return Ok(());
            }
        }
        for child in std::fs::read_dir(disk).map_err(unreadable)? {
            let name = child.map_err(unreadable)?.file_name();
            if name != OsStr::new(".git") {
                self.collect(repo, index, &disk.join(&name), &path.join(&name), in_nested)?;
            }
        }
        Ok(())
    }
}
