use chrono::{DateTime, Utc};
use git2::{ObjectType, Repository};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::{add_data_changes, data_changes, UnreadableNested, ARTIFACTS_DIR};
use crate::core::history_copy::{CommandWatch, HistorySave};
use crate::core::keep_before_change::{
    keep_before_change, CommittedChange, KeptBefore, UpcomingChange,
};
use crate::core::pinned_path::PinnedPath;
use crate::core::repository_lock::{MainLocks, WorkspaceRepoLock, MAIN_LOCKS};
use crate::engine::event_bus::{BusEvent, EventEmitter, SystemEvent};

pub const BROWSEABLE_DATA_SUBDIRS: &[&str] = &["artifacts", "apps", "knowhow", "triggers"];

pub const VENDORED_DIR_NAMES: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "dist",
    "build",
    ".next",
    "__pycache__",
    ".venv",
    "venv",
    ".pytest_cache",
    "out",
];

/// INVARIANT: True when any DIRECTORY segment of `data_relative` (a path in the shape
/// [`list_searchable_data_files`] returns, e.g.
/// `apps/demo/remotion/node_modules/x.js`) names a vendored or build
/// directory. Every segment is tested, not just the first: a workspace's
/// vendored tree is typically buried several levels down, which a root-only
/// check misses entirely. The file name itself is never tested, so a file the
/// user called `build` or `out` is still theirs.
///
/// Deliberately NOT applied by [`list_searchable_data_files`]. That walk backs
/// the `list_files`, `glob_files` and `grep_files` tools, where filtering would
/// remove the agent's only way to reach a vendored file on purpose. It is for
/// code that SHAPES a payload, where a listing is a sample rather than an
/// answer: see `engine::chat::process::workspace_prompt_footprint`.
pub fn is_vendored_path(data_relative: &str) -> bool {
    let Some((dirs, _file)) = data_relative.rsplit_once('/') else {
        return false;
    };
    dirs.split('/').any(|seg| VENDORED_DIR_NAMES.contains(&seg))
}

const BUILD_OUTPUT_FILE_EXTENSIONS: &[&str] = &["pyc", "pyo"];

pub fn is_build_output_file(file_name: &str) -> bool {
    Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| BUILD_OUTPUT_FILE_EXTENSIONS.contains(&ext))
}

pub fn is_build_output_path(data_relative: &str) -> bool {
    let file_name = data_relative.rsplit('/').next().unwrap_or(data_relative);
    is_vendored_path(data_relative) || is_build_output_file(file_name)
}

/// What the walk of the browseable `data/` subdirs found, each entry as
/// `(data-relative path, absolute path)` and each list sorted by path.
#[derive(Debug, Default)]
pub struct DataFileWalk {
    pub files: Vec<(String, PathBuf)>,
    /// INVARIANT: No link is followed. That prevents leaks outside `data/` and
    /// endless recursion on a link loop.
    pub links: Vec<(String, PathBuf)>,
}

/// INVARIANT: Walk the four browseable data/ subdirs and return each file.
/// Shared by `ArtifactManager::list_artifacts` and the search tools so
/// the ignore policy stays consistent.
pub fn list_searchable_data_files(
    workspace_path: &Path,
) -> Result<Vec<(String, PathBuf)>, std::io::Error> {
    Ok(walk_searchable_data(workspace_path)?.files)
}

/// [`list_searchable_data_files`] with the links the walk left out.
pub fn walk_searchable_data(workspace_path: &Path) -> Result<DataFileWalk, std::io::Error> {
    walk_data_files(workspace_path, false)
}

pub fn list_user_data_files(
    workspace_path: &Path,
) -> Result<Vec<(String, PathBuf)>, std::io::Error> {
    Ok(walk_data_files(workspace_path, true)?.files)
}

fn walk_data_files(
    workspace_path: &Path,
    skip_build_output: bool,
) -> Result<DataFileWalk, std::io::Error> {
    let data_path = workspace_path.join("data");
    let mut out = DataFileWalk::default();
    if !data_path.exists() {
        return Ok(out);
    }
    fn walk(
        dir: &Path,
        base: &Path,
        prefix: &str,
        skip_build_output: bool,
        out: &mut DataFileWalk,
    ) -> Result<(), std::io::Error> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if ft.is_dir() {
                if !(skip_build_output && VENDORED_DIR_NAMES.contains(&name.as_ref())) {
                    walk(&path, base, prefix, skip_build_output, out)?;
                }
            } else if ft.is_file() && !(skip_build_output && is_build_output_file(&name)) {
                if let Ok(rel) = path.strip_prefix(base) {
                    let rel = format!("{}/{}", prefix, rel.to_string_lossy());
                    out.files.push((rel, path));
                }
            } else if ft.is_symlink() {
                if let Ok(rel) = path.strip_prefix(base) {
                    let rel = format!("{}/{}", prefix, rel.to_string_lossy());
                    out.links.push((rel, path));
                }
            }
        }
        Ok(())
    }
    for sub in BROWSEABLE_DATA_SUBDIRS {
        let dir = data_path.join(sub);
        if dir.exists() {
            walk(&dir, &dir, sub, skip_build_output, &mut out)?;
        } else if dir.is_symlink() {
            out.links.push((sub.to_string(), dir));
        }
    }
    out.files.sort_by(|a, b| a.0.cmp(&b.0));
    out.links.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub use lucidos_events::core::artifacts::ArtifactChange;

fn reject_path_traversal(p: &str) -> Result<(), git2::Error> {
    if crate::core::is_path_traversal(p) {
        return Err(git2::Error::from_str(&format!(
            "Path traversal not allowed: {}",
            p
        )));
    }
    Ok(())
}

fn index_matches_head(repo: &Repository, index: &mut git2::Index) -> Result<bool, git2::Error> {
    match repo.head() {
        Ok(head) => Ok(index.write_tree()? == head.peel_to_tree()?.id()),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Ok(index.is_empty()),
        Err(e) => Err(e),
    }
}

/// INVARIANT: A commit that failed leaves nothing staged. The next attempt would
/// otherwise read those entries as the user's own and refuse.
fn unstage(repo: &Repository, index: &mut git2::Index) {
    let undone = super::reset_index_to_head(repo, index).and_then(|_| index.write());
    if let Err(e) = undone {
        log_legacy!("[Artifacts] Could not unstage after a failed commit: {e}");
    }
}

pub enum WriteAnnouncement {
    Entity {
        source: Option<String>,
        writer: crate::core::artifact_writer::ArtifactWriterOrigin,
        writer_thread_id: Option<uuid::Uuid>,
    },
    /// INVARIANT: The caller emits a RICHER event that stands in for the entity event on
    /// this write, and the entity event must be suppressed rather than added.
    ///
    /// The case this exists for is `ArtifactImported`: it carries the source and
    /// a summary, the frontend reloads the artifact list on it, and
    /// `memory_consumer` indexes on it. Emitting a paired `ArtifactCreated`
    /// would put two rows on the timeline for one import and index the same
    /// file into memory twice.
    ///
    /// Names the event so a reader can check the claim.
    SupersededBy(&'static str),
}

pub struct ArtifactManager {
    workspace_path: PathBuf,
    repo: Arc<Mutex<Repository>>,
}

#[derive(Clone, Copy)]
enum DirtyTarget {
    Current,
    Main,
    BeforeCommand,
}

impl DirtyTarget {
    /// INVARIANT: What the user or agent staged, a conflict and an unfinished
    /// merge survive every target but `Current`, which rebuilds the index.
    fn leaves_git_work_alone(self) -> bool {
        !matches!(self, Self::Current)
    }

    fn unreadable_nested(self) -> UnreadableNested {
        match self {
            Self::Current | Self::Main => UnreadableNested::Refuse,
            Self::BeforeCommand => UnreadableNested::Skip,
        }
    }
}

/// INVARIANT: libgit2's scan does not follow a linked `data/`. It would stage
/// the link over the tracked folder, so the save before a command skips it.
fn refuse_linked_data(workspace: &Path) -> Result<(), git2::Error> {
    let data = workspace.join(crate::core::DATA_DIR);
    if fs::symlink_metadata(&data).is_ok_and(|found| found.file_type().is_symlink()) {
        return Err(git2::Error::from_str(
            "data/ is a link, which the scan cannot follow",
        ));
    }
    Ok(())
}

enum DirtyCommit {
    Done(Option<String>),
    Wipe,
}

pub struct PreparedDirtyIndex {
    base: super::IndexBase,
    entries: Vec<git2::IndexEntry>,
    has_changes: bool,
}

const KEEP_BEFORE_COMMAND_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether the edits already in `data/` are in history before a command runs.
#[must_use = "the reply must say when earlier edits may not be in history"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditsBeforeCommand {
    InHistory,
    MaybeNotInHistory,
}

impl EditsBeforeCommand {
    pub fn note(self) -> Option<&'static str> {
        match self {
            Self::InHistory => None,
            Self::MaybeNotInHistory => Some(
                "[Edits made in data/ before this ran may not be in history: \
                 Lucidos could not save them first.]",
            ),
        }
    }

    pub fn note_after(self, reply: String) -> String {
        match self.note() {
            Some(note) if reply.is_empty() => note.to_string(),
            Some(note) => format!("{reply}\n\n{note}"),
            None => reply,
        }
    }
}

/// A command that is about to run. Dropping it says that the command ended.
#[must_use = "hold it until the command ended"]
pub struct CommandStart {
    pub edits: EditsBeforeCommand,
    pub watch: CommandWatch,
}

impl CommandStart {
    pub fn note(&self) -> Option<&'static str> {
        self.edits.note()
    }

    pub fn note_after(self, reply: String) -> String {
        self.edits.note_after(reply)
    }
}

impl ArtifactManager {
    /// Open the repository of a workspace. This never creates one: a missing
    /// repository may be a wipe, and a new one would hide it.
    pub fn new(workspace_path: PathBuf) -> Result<Self, git2::Error> {
        let artifacts_path = workspace_path.join(ARTIFACTS_DIR);
        if let Err(e) = fs::create_dir_all(&artifacts_path) {
            log_legacy!("[Artifacts] Failed to create artifacts directory: {}", e);
        }
        let repo = Repository::open(&workspace_path)?;
        Ok(Self {
            workspace_path,
            repo: Arc::new(Mutex::new(repo)),
        })
    }

    /// [`Self::new`] for a request. When there is no repository, taking the
    /// workspace repo lock looks for a wipe and repairs it first.
    pub async fn open(workspace_path: PathBuf) -> Result<Self, git2::Error> {
        match Self::new(workspace_path.clone()) {
            Ok(manager) => Ok(manager),
            Err(_) => {
                drop(crate::core::repository_lock::lock_workspace_repo().await);
                Self::new(workspace_path)
            }
        }
    }

    /// Create the repository of a new workspace, and commit the ignore entries
    /// that Lucidos needs. Only startup calls this, after its check for a wipe.
    /// Returns whether the repository is new.
    pub fn prepare_repository(
        workspace: &Path,
        held: &WorkspaceRepoLock,
    ) -> Result<bool, git2::Error> {
        let is_new = fs::symlink_metadata(workspace.join(".git")).is_err();
        let repo = match Repository::open(workspace) {
            Ok(repo) => repo,
            Err(_) => {
                let mut opts = git2::RepositoryInitOptions::new();
                opts.initial_head("main");
                Repository::init_opts(workspace, &opts)?
            }
        };
        match super::ensure_workspace_gitignore_entries(held, workspace) {
            Ok(true) => {
                let committed = super::retry_while_repo_contended(|| {
                    let mut index = repo.index()?;
                    let base = super::reset_index_to_head(&repo, &mut index)?;
                    index.add_path(Path::new(".gitignore"))?;
                    index.write()?;
                    super::commit_index(&repo, "chore: update .gitignore", base)
                });
                if let Err(e) = committed {
                    log_legacy!("[Artifacts] Failed to commit .gitignore: {}", e);
                }
            }
            Ok(false) => {}
            Err(e) => log_legacy!("[Artifacts] Failed to ensure .gitignore entries: {}", e),
        }
        Ok(is_new)
    }

    /// Prepare the repository of a throwaway workspace and open it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn create_for_test(workspace_path: PathBuf) -> Result<Self, git2::Error> {
        let held = crate::core::repository_lock::held_for_test();
        Self::prepare_repository(&workspace_path, &held)?;
        Self::new(workspace_path)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn repo_handle_for_test(&self) -> Arc<Mutex<Repository>> {
        self.repo.clone()
    }

    fn pin_artifact(&self, relative_path: &str) -> Result<PinnedPath, std::io::Error> {
        // INVARIANT: Defence-in-depth: API/data_api validates already, but artifact writes
        // also reach here from LLM tool handlers (`engine/tools/import.rs`,
        // `image.rs`, `http.rs`, `email.rs`, memory consumer) that pass paths
        // assembled from LLM-provided arguments. A `..` segment would otherwise
        // let the joined path escape `data/artifacts/`.
        reject_path_traversal(relative_path)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
        let unusable = |why: &str| {
            let message = format!("'artifacts/{relative_path}' cannot be saved: {why}");
            std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
        };
        if relative_path
            .split('/')
            .any(|part| part.is_empty() || part == ".")
        {
            return Err(unusable("it does not name a file"));
        }
        let target = crate::core::data_access::pin_data_write(
            &self.workspace_path,
            &format!("artifacts/{relative_path}"),
        )?;
        if target.real().is_dir() {
            return Err(unusable("a folder has that name"));
        }
        let nearest = target.real().ancestors().skip(1).find(|dir| dir.exists());
        if nearest.is_some_and(|dir| !dir.is_dir()) {
            return Err(unusable("part of the path is a file, not a folder"));
        }
        Ok(target)
    }

    pub fn check_target(&self, relative_path: &str) -> Result<(), std::io::Error> {
        self.pin_artifact(relative_path).map(drop)
    }

    fn write_artifact(
        &self,
        relative_path: &str,
        content: impl AsRef<[u8]>,
    ) -> Result<PathBuf, std::io::Error> {
        let target = self.pin_artifact(relative_path)?;
        target.write(content)?;
        Ok(target.named().to_path_buf())
    }

    pub async fn write_and_commit(
        &self,
        held: &WorkspaceRepoLock,
        event_bus: &dyn lucidos_store::engine::PooledEventEmitter,
        relative_path: &str,
        content: impl AsRef<[u8]>,
        message: &str,
        announcement: WriteAnnouncement,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        let writer = match &announcement {
            WriteAnnouncement::Entity { writer, .. } => {
                Some(writer.clone().resolve(event_bus.pool()).await?)
            }
            WriteAnnouncement::SupersededBy(_) => None,
        };
        let existed = self.artifact_exists(relative_path);
        let target = self.pin_artifact(relative_path)?;
        let kept = keep_before_change(
            &self.workspace_path,
            held,
            std::slice::from_ref(&target),
            UpcomingChange::Replace,
        )
        .await?;
        target.write(content)?;
        let commit_sha = self.commit(held, relative_path, message).await?;
        if let WriteAnnouncement::Entity {
            source,
            writer_thread_id,
            ..
        } = announcement
        {
            event_bus
                .emit_or_log(
                    BusEvent::System(SystemEvent::artifact_change(
                        existed,
                        relative_path.to_string(),
                        commit_sha.clone(),
                        source,
                        writer_thread_id,
                        writer.expect("entity writer was resolved before writing"),
                    )),
                    "[Artifacts] artifact write",
                )
                .await;
        }
        Ok(kept.finish(commit_sha))
    }

    pub async fn write_batch_and_commit(
        &self,
        held: &WorkspaceRepoLock,
        files: &[(String, String)],
        message: &str,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        for (path, content) in files {
            self.write_artifact(path, content)?;
        }
        self.commit_batch(
            held,
            &files.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
            message,
        )
        .await
        .map_err(Into::into)
    }

    pub async fn commit(
        &self,
        _held: &WorkspaceRepoLock,
        artifact_path: &str,
        message: &str,
    ) -> Result<String, git2::Error> {
        reject_path_traversal(artifact_path)?;
        let repo_path = format!("{}/{}", ARTIFACTS_DIR, artifact_path);
        self.commit_repo_path(&repo_path, message, super::commit_index)
            .await
    }

    pub(crate) async fn commit_batch(
        &self,
        _held: &WorkspaceRepoLock,
        artifact_paths: &[String],
        message: &str,
    ) -> Result<String, git2::Error> {
        for p in artifact_paths {
            reject_path_traversal(p)?;
        }
        let repo = self.repo.clone();
        let paths: Vec<String> = artifact_paths.to_vec();
        let message = message.to_string();
        tokio::task::spawn_blocking(move || {
            super::retry_while_repo_contended(|| {
                let repo = repo.lock().unwrap();
                let mut index = repo.index()?;
                let base = super::reset_index_to_head(&repo, &mut index)?;

                for artifact_path in &paths {
                    let repo_path = format!("{}/{}", ARTIFACTS_DIR, artifact_path);
                    super::add_path_unless_ignored(&repo, &mut index, &repo_path)?;
                }
                index.write()?;

                super::commit_index(&repo, &message, base)
            })
        })
        .await
        .unwrap()
    }

    pub async fn commit_data_path(
        &self,
        _held: &WorkspaceRepoLock,
        data_relative_path: &str,
        message: &str,
    ) -> Result<String, git2::Error> {
        reject_path_traversal(data_relative_path)?;
        let repo_path = format!("data/{}", data_relative_path);
        self.commit_repo_path(&repo_path, message, super::commit_index)
            .await
    }

    pub async fn commit_data_paths(
        &self,
        _held: &WorkspaceRepoLock,
        data_relative_paths: &[String],
        message: &str,
    ) -> Result<String, git2::Error> {
        for p in data_relative_paths {
            reject_path_traversal(p)?;
        }
        let repo = self.repo.clone();
        let paths: Vec<String> = data_relative_paths.to_vec();
        let message = message.to_string();
        tokio::task::spawn_blocking(move || {
            super::retry_while_repo_contended(|| {
                let repo = repo.lock().unwrap();
                let mut index = repo.index()?;
                let base = super::reset_index_to_head(&repo, &mut index)?;

                for data_path in &paths {
                    let repo_path = format!("data/{}", data_path);
                    super::add_path_unless_ignored(&repo, &mut index, &repo_path)?;
                }
                index.write()?;

                super::commit_index(&repo, &message, base)
            })
        })
        .await
        .unwrap()
    }

    async fn keep_before_delete<'held>(
        &self,
        held: &'held WorkspaceRepoLock,
        target: &PinnedPath,
    ) -> Result<KeptBefore<'held>, Box<dyn std::error::Error + Send + Sync>> {
        let targets = std::slice::from_ref(target);
        keep_before_change(&self.workspace_path, held, targets, UpcomingChange::Delete).await
    }

    pub async fn delete_data_path_and_commit(
        &self,
        held: &WorkspaceRepoLock,
        event_bus: &dyn EventEmitter,
        data_relative_path: &str,
        message: &str,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        reject_path_traversal(data_relative_path)?;
        let file =
            crate::core::data_access::pin_data_removal(&self.workspace_path, data_relative_path)?;
        let kept = self.keep_before_delete(held, &file).await?;
        file.remove_file()?;
        let commit_id = self
            .commit_removal(data_relative_path, false, message)
            .await?;
        if let Some(artifact_path) = data_relative_path.strip_prefix("artifacts/") {
            event_bus
                .emit_or_log(
                    BusEvent::System(SystemEvent::ArtifactDeleted {
                        artifact_path: artifact_path.to_string(),
                        commit: commit_id.clone(),
                    }),
                    "[Artifacts] ArtifactDeleted",
                )
                .await;
        }
        Ok(kept.finish(commit_id))
    }

    /// INVARIANT: Delete a data-relative folder, commit the deletion and emit `announce`,
    /// the event that names what the folder was. A link in its place is
    /// removed itself, never what it points at.
    pub async fn delete_data_dir_and_commit(
        &self,
        held: &WorkspaceRepoLock,
        event_bus: &dyn EventEmitter,
        data_relative_dir: &str,
        message: &str,
        announce: SystemEvent,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        reject_path_traversal(data_relative_dir)?;
        let folder =
            crate::core::data_access::pin_data_removal(&self.workspace_path, data_relative_dir)?;
        let is_dir = fs::symlink_metadata(folder.real())?.is_dir();
        let kept = self.keep_before_delete(held, &folder).await?;
        folder.remove_all()?;
        let commit_id = self
            .commit_removal(data_relative_dir, is_dir, message)
            .await?;
        event_bus.emit(BusEvent::System(announce)).await?;
        Ok(kept.finish(commit_id))
    }

    /// INVARIANT: Commit the removal of a data-relative path already gone from disk.
    ///
    /// The removal stays outside the retry closure, so a retried attempt only
    /// re-stages an already-absent path onto the winner's head. Staging is
    /// tolerant and the commit goes through `commit_index_unless_unchanged`,
    /// because the writer that won the race may have committed it already.
    async fn commit_removal(
        &self,
        data_relative_path: &str,
        dir: bool,
        message: &str,
    ) -> Result<String, git2::Error> {
        let repo = self.repo.clone();
        let repo_path = format!("data/{}", data_relative_path);
        let message = message.to_string();
        tokio::task::spawn_blocking(move || {
            super::retry_while_repo_contended(|| {
                let repo = repo.lock().unwrap();
                let mut index = repo.index()?;
                let base = super::reset_index_to_head(&repo, &mut index)?;
                let path = std::path::Path::new(&repo_path);
                let _ = if dir {
                    index.remove_dir(path, 0)
                } else {
                    index.remove_path(path)
                };
                index.write()?;
                super::commit_index_unless_unchanged(&repo, &message, base)
            })
        })
        .await
        .unwrap()
    }

    async fn commit_repo_path(
        &self,
        repo_path: &str,
        message: &str,
        commit_index: fn(&Repository, &str, super::IndexBase) -> Result<String, git2::Error>,
    ) -> Result<String, git2::Error> {
        let repo = self.repo.clone();
        let repo_path = repo_path.to_string();
        let message = message.to_string();
        tokio::task::spawn_blocking(move || {
            super::retry_while_repo_contended(|| {
                let repo = repo.lock().unwrap();
                let mut index = repo.index()?;
                let base = super::reset_index_to_head(&repo, &mut index)?;

                super::add_path_unless_ignored(&repo, &mut index, &repo_path)?;
                index.write()?;

                commit_index(&repo, &message, base)
            })
        })
        .await
        .unwrap()
    }

    /// INVARIANT: Prepare the data/ index without the repo lock, then rescan and
    /// commit under the lock. The rescan sees the finished merge tree.
    ///
    /// Acquire the guard between blocking tasks so cancelling preparation cannot
    /// queue a lock acquisition. Once acquired, the blocking writer owns the
    /// guard until it returns, even if the caller stops waiting.
    pub async fn commit_all_dirty(&self, message: &str) -> Result<Option<String>, git2::Error> {
        let prepared = self.prepare_dirty().await;
        let held = crate::core::repository_lock::lock_workspace_repo().await;
        self.commit_prepared(message, prepared, held, DirtyTarget::Current)
            .await
            .0
    }

    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    pub async fn prepare_dirty(&self) -> Option<PreparedDirtyIndex> {
        let workspace = self.workspace_path.clone();
        // Preparation can race a writer. The locked scan remains authoritative.
        tokio::task::spawn_blocking(move || Self::prepare_dirty_index(&workspace))
            .await
            .unwrap()
            .ok()
    }

    pub async fn commit_all_dirty_holding(
        &self,
        message: &str,
        prepared: Option<PreparedDirtyIndex>,
        held: WorkspaceRepoLock,
    ) -> (Result<Option<String>, git2::Error>, WorkspaceRepoLock) {
        self.commit_prepared(message, prepared, held, DirtyTarget::Main)
            .await
    }

    /// Commit the edits already in `data/` before a command that may replace them.
    /// Best effort: the command runs whatever this returns.
    /// Hold the result until the command ended: `thread` is named for a wipe
    /// until then, and the workspace is checked again afterwards.
    pub async fn keep_before_command(&self, thread: Option<uuid::Uuid>) -> CommandStart {
        let watch = MAIN_LOCKS.watch_command(thread);
        let edits = self
            .keep_before_command_within(&MAIN_LOCKS, KEEP_BEFORE_COMMAND_WAIT)
            .await;
        CommandStart { edits, watch }
    }

    /// INVARIANT: The scan and the lock each wait at most `wait`. A commit that
    /// has started runs to its end, so it never overlaps the command.
    async fn keep_before_command_within(
        &self,
        locks: &MainLocks,
        wait: std::time::Duration,
    ) -> EditsBeforeCommand {
        let unsaved = |why: &str| {
            log_legacy!("[Artifacts] Edits not committed before a command: {why}");
            EditsBeforeCommand::MaybeNotInHistory
        };
        // INVARIANT: This comes before the scan. The check repairs an earlier wipe,
        // and the scan would otherwise read the wiped files as edits.
        let copied = locks.save_history(wait).await;
        if copied == HistorySave::LockBusy {
            return unsaved(&format!("still locked by {}", locks.describe_holders()));
        }
        let saved = |copied: HistorySave| match copied {
            HistorySave::Done => EditsBeforeCommand::InHistory,
            HistorySave::Incomplete => unsaved("the history copy is not complete"),
            HistorySave::LockBusy => unsaved("the history copy stayed locked"),
        };
        let workspace = self.workspace_path.clone();
        let scan = tokio::task::spawn_blocking(move || Self::prepare_dirty_index(&workspace));
        let prepared = match tokio::time::timeout(wait, scan).await {
            Ok(Ok(Ok(prepared))) => prepared,
            Ok(Ok(Err(e))) => return unsaved(&format!("the scan failed: {e}")),
            Ok(Err(e)) => return unsaved(&format!("the scan stopped: {e}")),
            Err(_) => return unsaved("the scan took too long"),
        };
        if !prepared.has_changes {
            return saved(copied);
        }
        let Some(held) = locks.lock_repo_with_timeout(wait).await else {
            return unsaved(&format!("still locked by {}", locks.describe_holders()));
        };
        let message = "Keep uncommitted edits before a command runs";
        let (kept, held) = self
            .commit_prepared(message, Some(prepared), held, DirtyTarget::BeforeCommand)
            .await;
        drop(held);
        match kept {
            Ok(None) => saved(copied),
            Ok(Some(_)) => saved(locks.save_history(wait).await),
            Err(e) => unsaved(&e.to_string()),
        }
    }

    async fn commit_prepared(
        &self,
        message: &str,
        prepared: Option<PreparedDirtyIndex>,
        held: WorkspaceRepoLock,
        target: DirtyTarget,
    ) -> (Result<Option<String>, git2::Error>, WorkspaceRepoLock) {
        let repo = self.repo.clone();
        let message = message.to_string();
        tokio::task::spawn_blocking(move || {
            let repo = repo.lock().unwrap();
            let result = Self::commit_dirty_index_for(&repo, prepared, &message, &held, target);
            (result, held)
        })
        .await
        .unwrap()
    }

    fn prepare_dirty_index(workspace: &Path) -> Result<PreparedDirtyIndex, git2::Error> {
        refuse_linked_data(workspace)?;
        let repo = Repository::open(workspace)?;
        let real_index = repo.index()?;
        let real_path = real_index
            .path()
            .ok_or_else(|| git2::Error::from_str("workspace has no index path"))?;

        // INVARIANT: libgit2's stat refresh writes the supplied index to disk.
        // Use a private copy so preparation can never publish a workspace index.
        let scratch = tempfile::tempdir().map_err(|e| {
            git2::Error::from_str(&format!("create temporary workspace index: {e}"))
        })?;
        let scratch_path = scratch.path().join("index");
        match fs::copy(real_path, &scratch_path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(git2::Error::from_str(&format!("copy workspace index: {e}"))),
        }
        let mut index = git2::Index::open(&scratch_path)?;
        repo.set_index(&mut index)?;
        let base = super::reset_index_to_head(&repo, &mut index)?;
        let changes = data_changes(
            &repo,
            &index,
            UnreadableNested::Skip,
            git2::DiffOptions::new().update_index(true),
        )?;
        let entries = index
            .iter()
            .filter(|entry| entry.path.starts_with(b"data/"))
            .collect();
        Ok(PreparedDirtyIndex {
            base,
            entries,
            has_changes: !changes.is_empty(),
        })
    }

    #[cfg(test)]
    fn commit_dirty_index(
        repo: &Repository,
        prepared: Option<PreparedDirtyIndex>,
        message: &str,
        held: &WorkspaceRepoLock,
    ) -> Result<Option<String>, git2::Error> {
        Self::commit_dirty_index_for(repo, prepared, message, held, DirtyTarget::Current)
    }

    /// A command can wipe `data/` while the lock is held. Such a tree is never
    /// committed: the files are put back first, and the scan runs again.
    fn commit_dirty_index_for(
        repo: &Repository,
        mut prepared: Option<PreparedDirtyIndex>,
        message: &str,
        held: &WorkspaceRepoLock,
        target: DirtyTarget,
    ) -> Result<Option<String>, git2::Error> {
        const TRIES: usize = 2;
        for _ in 0..TRIES {
            match Self::try_commit_dirty_index(repo, prepared.take(), message, held, target)? {
                DirtyCommit::Done(commit) => return Ok(commit),
                DirtyCommit::Wipe => held.repair_a_wipe(),
            }
        }
        Err(git2::Error::from_str(
            "all files in data/ were deleted, and nothing was committed",
        ))
    }

    fn try_commit_dirty_index(
        repo: &Repository,
        mut prepared: Option<PreparedDirtyIndex>,
        message: &str,
        held: &WorkspaceRepoLock,
        target: DirtyTarget,
    ) -> Result<DirtyCommit, git2::Error> {
        super::retry_while_repo_contended(|| {
            // INVARIANT: Lock the symbolic ref before resolving it. A checkout at the
            // same commit would otherwise pass the parent check on another branch.
            let mut refs = repo.transaction()?;
            if matches!(target, DirtyTarget::Main) {
                refs.lock_ref("HEAD")?;
                if repo.find_reference("HEAD")?.symbolic_target() != Some("refs/heads/main") {
                    return Err(git2::Error::from_str("Workspace is not on main"));
                }
            }
            if target.leaves_git_work_alone() && repo.state() != git2::RepositoryState::Clean {
                return Err(git2::Error::from_str("Workspace has unfinished Git work"));
            }
            if matches!(target, DirtyTarget::BeforeCommand) {
                let workdir = repo
                    .workdir()
                    .ok_or_else(|| git2::Error::from_str("bare repo"))?;
                refuse_linked_data(workdir)?;
            }
            let mut index = repo.index()?;
            index.read(true)?;
            if target.leaves_git_work_alone()
                && (index.has_conflicts() || !index_matches_head(repo, &mut index)?)
            {
                return Err(git2::Error::from_str("Workspace has staged changes"));
            }
            let base = super::reset_index_to_head(repo, &mut index)?;
            if let Some(prepared) = prepared
                .take()
                .filter(|prepared| base.is_some() && prepared.base == base)
            {
                // INVARIANT: Reuse only the stats that libgit2 refreshed without
                // changing the tree. The locked scan stages edits and additions.
                for entry in prepared.entries {
                    index.add(&entry)?;
                }
            }

            add_data_changes(repo, &mut index, target.unreadable_nested())?;
            index.write()?;

            let tree_id = index.write_tree()?;
            if let Ok(head) = repo.head() {
                if let Ok(head_commit) = head.peel_to_commit() {
                    if head_commit.tree()?.id() == tree_id {
                        return Ok(DirtyCommit::Done(None));
                    }
                }
            }
            if held.would_commit_a_wipe(tree_id) {
                unstage(repo, &mut index);
                return Ok(DirtyCommit::Wipe);
            }

            super::commit_index(repo, message, base)
                .map(|commit| DirtyCommit::Done(Some(commit)))
                .inspect_err(|_| unstage(repo, &mut index))
        })
    }

    pub fn artifact_exists(&self, relative_path: &str) -> bool {
        if reject_path_traversal(relative_path).is_err() {
            return false;
        }
        let full_path = self.workspace_path.join(ARTIFACTS_DIR).join(relative_path);
        full_path.exists()
    }

    pub fn resolve_collision_free_path(
        &self,
        relative_path: &str,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        const MAX_COLLISION_SUFFIX: usize = 10_000;

        if !self.artifact_exists(relative_path) {
            return Ok(relative_path.to_string());
        }

        let (dir_prefix, leaf) = match relative_path.rfind('/') {
            Some(idx) => (&relative_path[..=idx], &relative_path[idx + 1..]),
            None => ("", relative_path),
        };
        let leaf_path = Path::new(leaf);
        let stem = leaf_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(leaf);
        let ext = leaf_path.extension().and_then(|e| e.to_str());

        for n in 1..=MAX_COLLISION_SUFFIX {
            let candidate_leaf = match ext {
                Some(ext) => format!("{} ({}).{}", stem, n, ext),
                None => format!("{} ({})", stem, n),
            };
            let candidate = format!("{}{}", dir_prefix, candidate_leaf);
            if !self.artifact_exists(&candidate) {
                return Ok(candidate);
            }
        }

        Err(format!(
            "Could not find a free name for {} after {} attempts",
            relative_path, MAX_COLLISION_SUFFIX
        )
        .into())
    }

    pub async fn delete_and_commit(
        &self,
        held: &WorkspaceRepoLock,
        event_bus: &dyn EventEmitter,
        relative_path: &str,
        message: &str,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        let data_relative = format!("artifacts/{}", relative_path);
        self.delete_data_path_and_commit(held, event_bus, &data_relative, message)
            .await
    }

    pub fn list_artifacts(&self) -> Result<Vec<String>, std::io::Error> {
        Ok(list_searchable_data_files(&self.workspace_path)?
            .into_iter()
            .map(|(rel, _)| rel)
            .collect())
    }

    pub fn read_artifact_at_commit(
        &self,
        relative_path: &str,
        commit_hash: &str,
    ) -> Result<Vec<u8>, git2::Error> {
        reject_path_traversal(relative_path)?;
        let repo = self.repo.lock().unwrap();

        let oid = git2::Oid::from_str(commit_hash)?;
        let commit = repo.find_commit(oid)?;
        let tree = commit.tree()?;

        let full_path = format!("{}/{}", ARTIFACTS_DIR, relative_path);

        let entry = tree.get_path(Path::new(&full_path))?;

        let blob = repo.find_blob(entry.id())?;

        Ok(blob.content().to_vec())
    }

    pub fn read_artifact_at_commit_string(
        &self,
        relative_path: &str,
        commit_hash: &str,
    ) -> Result<String, git2::Error> {
        self.read_artifact_text_at_commit(relative_path, commit_hash)?
            .ok_or_else(|| git2::Error::from_str("File is not valid UTF-8"))
    }

    /// `Ok(None)` when the file at that commit is not UTF-8 text.
    pub fn read_artifact_text_at_commit(
        &self,
        relative_path: &str,
        commit_hash: &str,
    ) -> Result<Option<String>, git2::Error> {
        let bytes = self.read_artifact_at_commit(relative_path, commit_hash)?;
        Ok(String::from_utf8(bytes).ok())
    }

    pub fn list_artifacts_at_commit(&self, commit_hash: &str) -> Result<Vec<String>, git2::Error> {
        let repo = self.repo.lock().unwrap();

        let oid = git2::Oid::from_str(commit_hash)?;
        let commit = repo.find_commit(oid)?;
        let tree = commit.tree()?;

        let mut paths = Vec::new();

        if let Ok(artifacts_entry) = tree.get_path(Path::new(ARTIFACTS_DIR)) {
            if let Ok(artifacts_tree) = repo.find_tree(artifacts_entry.id()) {
                fn walk_tree(
                    repo: &Repository,
                    tree: &git2::Tree,
                    prefix: &str,
                    paths: &mut Vec<String>,
                ) {
                    for entry in tree.iter() {
                        let name = entry.name().unwrap_or("");
                        let full_path = if prefix.is_empty() {
                            name.to_string()
                        } else {
                            format!("{}/{}", prefix, name)
                        };

                        match entry.kind() {
                            Some(ObjectType::Tree) => {
                                if let Ok(subtree) = repo.find_tree(entry.id()) {
                                    walk_tree(repo, &subtree, &full_path, paths);
                                }
                            }
                            Some(ObjectType::Blob) => {
                                paths.push(full_path);
                            }
                            _ => {}
                        }
                    }
                }

                walk_tree(&repo, &artifacts_tree, "", &mut paths);
            }
        }

        Ok(paths)
    }

    pub fn find_commit_at_timestamp(&self, timestamp: i64) -> Result<String, git2::Error> {
        let repo = self.repo.lock().unwrap();

        let head = repo.head()?.peel_to_commit()?;
        let mut revwalk = repo.revwalk()?;
        revwalk.push(head.id())?;
        revwalk.set_sorting(git2::Sort::TIME)?;

        for oid in revwalk {
            let oid = oid?;
            let commit = repo.find_commit(oid)?;
            let commit_time = commit.time().seconds();

            if commit_time <= timestamp {
                return Ok(oid.to_string());
            }
        }

        let mut revwalk = repo.revwalk()?;
        revwalk.push(head.id())?;
        revwalk.set_sorting(git2::Sort::TIME | git2::Sort::REVERSE)?;

        if let Some(Ok(oid)) = revwalk.next() {
            return Ok(oid.to_string());
        }

        Err(git2::Error::from_str("No commits found"))
    }

    pub fn walk_artifact_history(&self) -> Result<Vec<ArtifactChange>, git2::Error> {
        let repo = self.repo.lock().unwrap();

        let head = match repo.head() {
            Ok(h) => h.peel_to_commit()?,
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };

        let mut revwalk = repo.revwalk()?;
        revwalk.push(head.id())?;
        revwalk.set_sorting(git2::Sort::TIME | git2::Sort::REVERSE)?;

        // INVARIANT: Collect OIDs first to avoid borrow conflict with repo
        // One unreadable commit is skipped, not fatal: the caller rebuilds
        // memory from this list, and an error here would drop every artifact.
        let oids: Vec<git2::Oid> = revwalk
            .filter_map(|r| {
                r.map_err(|e| {
                    log_legacy!("[Artifacts] Skipping unreadable commit in history: {}", e)
                })
                .ok()
            })
            .collect();

        let artifacts_prefix = format!("{}/", super::ARTIFACTS_DIR);
        let mut changes = Vec::new();

        for oid in &oids {
            let commit = repo.find_commit(*oid)?;
            let commit_tree = commit.tree()?;

            let parent_tree = if commit.parent_count() > 0 {
                Some(commit.parent(0)?.tree()?)
            } else {
                None
            };

            let diff = repo.diff_tree_to_tree(parent_tree.as_ref(), Some(&commit_tree), None)?;

            let commit_hash = oid.to_string();
            let timestamp =
                DateTime::<Utc>::from_timestamp(commit.time().seconds(), 0).unwrap_or_default();

            diff.foreach(
                &mut |delta, _progress| {
                    let is_content_change =
                        matches!(delta.status(), git2::Delta::Added | git2::Delta::Modified);
                    if !is_content_change {
                        return true;
                    }

                    if let Some(path_str) = delta.new_file().path().and_then(|p| p.to_str()) {
                        if let Some(relative) = path_str.strip_prefix(&artifacts_prefix) {
                            changes.push(ArtifactChange {
                                path: relative.to_string(),
                                commit_hash: commit_hash.clone(),
                                timestamp,
                            });
                        }
                    }
                    true
                },
                None,
                None,
                None,
            )?;
        }

        Ok(changes)
    }
}

#[cfg(test)]
#[path = "artifacts_before_command_tests.rs"]
mod before_command_tests;

#[cfg(test)]
#[path = "artifacts_after_wipe_tests.rs"]
mod after_wipe_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn index_mtime(repo: &Repository, path: &Path) -> i32 {
        repo.index()
            .unwrap()
            .get_path(path, 0)
            .unwrap()
            .mtime
            .seconds()
    }

    #[tokio::test]
    async fn auto_commit_persists_the_stat_refresh_without_creating_a_commit() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let path = Path::new("data/artifacts/touched.txt");
        manager.write_artifact("touched.txt", "same bytes").unwrap();
        assert!(manager.commit_all_dirty("seed").await.unwrap().is_some());
        let before = index_mtime(&Repository::open(dir.path()).unwrap(), path);
        touch_without_editing(&dir.path().join(path));

        assert!(manager.commit_all_dirty("refresh").await.unwrap().is_none());
        assert_eq!(
            index_mtime(&Repository::open(dir.path()).unwrap(), path),
            before + 60
        );
    }

    fn touch_without_editing(path: &Path) {
        let file = fs::File::open(path).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        file.set_modified(modified + std::time::Duration::from_secs(60))
            .unwrap();
    }

    #[tokio::test]
    async fn auto_commit_prepares_under_contention_without_writing_the_workspace_index() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        manager.write_artifact("touched.txt", "same bytes").unwrap();
        manager.commit_all_dirty("seed").await.unwrap();
        touch_without_editing(&dir.path().join(ARTIFACTS_DIR).join("touched.txt"));
        let index_path = Repository::open(dir.path()).unwrap().path().join("index");
        let before = fs::read(&index_path).unwrap();

        let _held = super::super::repository_lock::lock_workspace_repo().await;
        let path = dir.path().to_path_buf();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(move || ArtifactManager::prepare_dirty_index(&path)),
        )
        .await
        .expect("preparation must finish without the repo lock")
        .unwrap()
        .unwrap();

        assert_eq!(fs::read(&index_path).unwrap(), before);
    }

    #[tokio::test]
    async fn auto_commit_restages_after_the_merge_tree_sync() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let repo = Repository::open(dir.path()).unwrap();
        let path = Path::new("data/artifacts/merged.txt");
        let held = super::super::repository_lock::lock_workspace_repo().await;
        let mut index = repo.index().unwrap();
        let base = super::super::reset_index_to_head(&repo, &mut index).unwrap();
        fs::write(dir.path().join(path), "merged").unwrap();
        index.add_path(path).unwrap();
        index.write().unwrap();
        super::super::commit_index(&repo, "merge advances HEAD", base).unwrap();
        fs::remove_file(dir.path().join(path)).unwrap();

        manager.write_artifact("dirty.txt", "dirty").unwrap();
        let prepared = ArtifactManager::prepare_dirty_index(dir.path()).unwrap();
        fs::write(dir.path().join(path), "merged").unwrap();
        let commit = ArtifactManager::commit_dirty_index(&repo, Some(prepared), "auto", &held)
            .unwrap()
            .unwrap();

        let tree = repo
            .find_commit(commit.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert!(tree.get_path(path).is_ok());
        assert!(tree.get_path(Path::new("data/artifacts/dirty.txt")).is_ok());
    }

    #[tokio::test]
    async fn auto_commit_keeps_a_single_path_deletion_between_phases() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let path = Path::new("data/artifacts/doomed.txt");
        manager.write_artifact("doomed.txt", "seed").unwrap();
        manager.commit_all_dirty("seed").await.unwrap();
        manager.write_artifact("doomed.txt", "edited").unwrap();
        manager.write_artifact("dirty.txt", "dirty").unwrap();

        let prepared = ArtifactManager::prepare_dirty_index(dir.path()).unwrap();
        let held = super::super::repository_lock::lock_workspace_repo().await;
        let repo = Repository::open(dir.path()).unwrap();
        fs::remove_file(dir.path().join(path)).unwrap();
        let deletion = manager
            .commit_removal("artifacts/doomed.txt", false, "delete doomed")
            .await
            .unwrap();
        let commit = ArtifactManager::commit_dirty_index(&repo, Some(prepared), "auto", &held)
            .unwrap()
            .unwrap();

        let head = repo.find_commit(commit.parse().unwrap()).unwrap();
        assert_eq!(head.parent_id(0).unwrap().to_string(), deletion);
        let tree = head.tree().unwrap();
        assert!(tree.get_path(path).is_err());
        assert!(tree.get_path(Path::new("data/artifacts/dirty.txt")).is_ok());
    }

    #[tokio::test]
    async fn auto_commit_never_stores_a_file_behind_a_swapped_folder() {
        let dir = tempdir().unwrap();
        let workspace = dir.path().join("ws");
        let hidden = dir.path().join("hidden");
        fs::create_dir(&hidden).unwrap();
        fs::write(hidden.join("note.md"), "text the agent may not read").unwrap();
        let manager = ArtifactManager::create_for_test(workspace.clone()).unwrap();
        manager.write_artifact("notes/note.md", "ours").unwrap();
        let folder = workspace.join(ARTIFACTS_DIR).join("notes");
        let (swapped, target) = (folder.clone(), hidden.clone());
        super::super::pinned_path::swap_hook::before_next_use(&folder.join("note.md"), move || {
            fs::rename(&swapped, swapped.with_file_name("aside")).unwrap();
            std::os::unix::fs::symlink(target, swapped).unwrap();
        });

        let refused = manager.commit_all_dirty("auto").await.unwrap_err();
        assert!(folder.is_symlink(), "the swap never ran");
        assert!(refused.message().contains("symlink"), "{refused}");
        manager.commit_all_dirty("next").await.unwrap().unwrap();

        let repo = Repository::open(&workspace).unwrap();
        let odb = repo.odb().unwrap();
        odb.foreach(|id| {
            let object = odb.read(*id).unwrap();
            let text = String::from_utf8_lossy(object.data());
            assert!(!text.contains("text the agent may not read"));
            true
        })
        .unwrap();
        let tree = repo.head().unwrap().peel_to_tree().unwrap();
        let link = tree.get_path(Path::new("data/artifacts/notes")).unwrap();
        assert_eq!(link.filemode(), i32::from(git2::FileMode::Link));
    }

    #[tokio::test]
    async fn auto_commit_records_a_script_deletion() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_owned()).unwrap();
        manager.write_artifact("state", "seed").unwrap();
        manager.commit_all_dirty("seed").await.unwrap().unwrap();
        let path = Path::new("data/artifacts/state");
        fs::remove_file(dir.path().join(path)).unwrap();
        manager.commit_all_dirty("removed").await.unwrap().unwrap();
        let repo = Repository::open(dir.path()).unwrap();
        let tree = repo.head().unwrap().peel_to_tree().unwrap();
        assert!(tree.get_path(path).is_err());
    }

    #[tokio::test]
    async fn auto_commit_applies_current_ignore_rules_to_new_paths() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        manager
            .commit_all_dirty("warm up ignore cache")
            .await
            .unwrap();
        manager
            .write_artifact("temporary.txt", "temporary")
            .unwrap();
        let prepared = ArtifactManager::prepare_dirty_index(dir.path()).unwrap();
        fs::write(
            dir.path().join(ARTIFACTS_DIR).join(".gitignore"),
            "temporary.txt\n",
        )
        .unwrap();
        let held = super::super::repository_lock::lock_workspace_repo().await;
        let repo = manager.repo.lock().unwrap();
        let commit = ArtifactManager::commit_dirty_index(&repo, Some(prepared), "auto", &held)
            .unwrap()
            .unwrap();

        let tree = repo
            .find_commit(commit.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert!(tree
            .get_path(Path::new("data/artifacts/temporary.txt"))
            .is_err());
    }

    #[tokio::test]
    async fn auto_commit_applies_current_attributes_to_tracked_edits() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        manager.write_artifact("example.txt", "seed\n").unwrap();
        manager.commit_all_dirty("seed").await.unwrap();
        manager.write_artifact("example.txt", "edited\r\n").unwrap();

        let prepared = ArtifactManager::prepare_dirty_index(dir.path()).unwrap();
        fs::write(
            dir.path().join(ARTIFACTS_DIR).join(".gitattributes"),
            "example.txt text eol=lf\n",
        )
        .unwrap();
        let held = super::super::repository_lock::lock_workspace_repo().await;
        let repo = manager.repo.lock().unwrap();
        let commit = ArtifactManager::commit_dirty_index(&repo, Some(prepared), "auto", &held)
            .unwrap()
            .unwrap();
        drop(repo);
        assert_eq!(
            manager
                .read_artifact_at_commit("example.txt", &commit)
                .unwrap(),
            b"edited\n"
        );
    }

    fn read_back(manager: &ArtifactManager, relative_path: &str) -> String {
        fs::read_to_string(
            manager
                .workspace_path
                .join(ARTIFACTS_DIR)
                .join(relative_path),
        )
        .unwrap()
    }

    #[test]
    fn the_user_walk_is_the_full_walk_without_build_output() {
        let dir = tempdir().unwrap();
        for rel in [
            "artifacts/notes.md",
            "artifacts/build/report.md",
            "apps/demo/index.html",
            "apps/demo/node_modules/pkg/index.js",
            "apps/demo/web/dist/bundle.js",
            "apps/demo/scripts/tool.py",
            "apps/demo/scripts/tool.cpython-312.pyc",
            "knowhow/out",
            "triggers/t/trigger.json",
            "config/apis.json",
        ] {
            let path = dir.path().join("data").join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        let filtered: Vec<_> = list_searchable_data_files(dir.path())
            .unwrap()
            .into_iter()
            .filter(|(rel, _)| !is_build_output_path(rel))
            .collect();
        let pruned = list_user_data_files(dir.path()).unwrap();
        assert_eq!(pruned, filtered);
        let paths: Vec<_> = pruned.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(
            paths,
            [
                "apps/demo/index.html",
                "apps/demo/scripts/tool.py",
                "artifacts/notes.md",
                "knowhow/out",
                "triggers/t/trigger.json",
            ]
        );
    }

    #[test]
    fn test_write_and_read_artifact() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        manager.write_artifact("test.txt", "hello world").unwrap();

        assert_eq!(read_back(&manager, "test.txt"), "hello world");
    }

    #[cfg(unix)]
    #[test]
    fn an_artifact_write_never_follows_a_symlink_out_of_artifacts() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let artifacts = dir.path().join(ARTIFACTS_DIR);
        fs::create_dir_all(&artifacts).unwrap();
        fs::write(outside.path().join("rc"), "original").unwrap();
        std::os::unix::fs::symlink(outside.path().join("rc"), artifacts.join("notes.md")).unwrap();
        std::os::unix::fs::symlink(outside.path(), artifacts.join("dir")).unwrap();

        assert!(manager.write_artifact("notes.md", "changed").is_err());
        assert!(manager.write_artifact("dir/new.md", "x").is_err());
        assert_eq!(
            fs::read_to_string(outside.path().join("rc")).unwrap(),
            "original"
        );
        assert!(!outside.path().join("new.md").exists());
    }

    #[tokio::test]
    async fn test_commit_artifact() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        manager.write_artifact("test.txt", "hello").unwrap();
        let commit_sha = manager
            .commit(
                &crate::core::repository_lock::lock_workspace_repo().await,
                "test.txt",
                "Add test file",
            )
            .await
            .unwrap();

        assert!(!commit_sha.is_empty());
    }

    #[test]
    fn test_resolve_collision_free_path_no_collision() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        assert_eq!(
            manager
                .resolve_collision_free_path("imported/Brev.pdf")
                .unwrap(),
            "imported/Brev.pdf"
        );
    }

    #[test]
    fn test_resolve_collision_free_path_suffixes_in_sequence() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        manager
            .write_artifact("imported/Brev.pdf", "first")
            .unwrap();
        assert_eq!(
            manager
                .resolve_collision_free_path("imported/Brev.pdf")
                .unwrap(),
            "imported/Brev (1).pdf"
        );

        manager
            .write_artifact("imported/Brev (1).pdf", "second")
            .unwrap();
        assert_eq!(
            manager
                .resolve_collision_free_path("imported/Brev.pdf")
                .unwrap(),
            "imported/Brev (2).pdf"
        );
    }

    #[test]
    fn test_resolve_collision_free_path_no_extension() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        manager.write_artifact("imported/README", "x").unwrap();
        assert_eq!(
            manager
                .resolve_collision_free_path("imported/README")
                .unwrap(),
            "imported/README (1)"
        );
    }

    #[test]
    fn test_resolve_collision_free_path_multi_dot_keeps_final_ext() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        manager
            .write_artifact("imported/archive.tar.gz", "x")
            .unwrap();
        assert_eq!(
            manager
                .resolve_collision_free_path("imported/archive.tar.gz")
                .unwrap(),
            "imported/archive.tar (1).gz"
        );
    }

    #[tokio::test]
    async fn write_and_commit_announces_created_then_updated() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        manager
            .write_and_commit(
                &crate::core::repository_lock::lock_workspace_repo().await,
                &bus,
                "notes.md",
                "one",
                "Write notes",
                WriteAnnouncement::Entity {
                    writer: crate::core::artifact_writer::ArtifactWriterOrigin::Known(
                        crate::engine::event_bus::ArtifactWriter::Person,
                    ),
                    source: None,
                    writer_thread_id: None,
                },
            )
            .await
            .unwrap();
        manager
            .write_and_commit(
                &crate::core::repository_lock::lock_workspace_repo().await,
                &bus,
                "notes.md",
                "two",
                "Rewrite notes",
                WriteAnnouncement::Entity {
                    writer: crate::core::artifact_writer::ArtifactWriterOrigin::Known(
                        crate::engine::event_bus::ArtifactWriter::Person,
                    ),
                    source: Some("run_python".to_string()),
                    writer_thread_id: None,
                },
            )
            .await
            .unwrap();

        let kinds: Vec<String> = sqlx::query_scalar(
            "SELECT event_type FROM events \
             WHERE event_type IN ('ArtifactCreated', 'ArtifactUpdated') ORDER BY sequence",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(kinds, vec!["ArtifactCreated", "ArtifactUpdated"]);
        let writers: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT COALESCE(payload->'data', payload)->'writer' FROM events WHERE event_type IN ('ArtifactCreated', 'ArtifactUpdated') ORDER BY sequence",
        ).fetch_all(&pool).await.unwrap();
        let expected =
            serde_json::to_value(crate::engine::event_bus::ArtifactWriter::Person).unwrap();
        assert_eq!(writers, vec![expected.clone(), expected]);

        manager
            .write_and_commit(
                &crate::core::repository_lock::lock_workspace_repo().await,
                &bus,
                "imported/doc.txt",
                "x",
                "Import doc",
                WriteAnnouncement::SupersededBy("ArtifactImported"),
            )
            .await
            .unwrap();
        let after: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events \
             WHERE event_type IN ('ArtifactCreated', 'ArtifactUpdated')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(after, 2, "a superseded write must not add an entity event");

        manager
            .delete_and_commit(
                &crate::core::repository_lock::lock_workspace_repo().await,
                &bus,
                "notes.md",
                "Delete notes",
            )
            .await
            .unwrap();
        let deleted: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'ArtifactDeleted'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(deleted, 1);

        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn test_import_flow_auto_suffixes_and_preserves_existing() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();

        let dest1 = manager
            .resolve_collision_free_path("imported/Brev.pdf")
            .unwrap();
        assert_eq!(dest1, "imported/Brev.pdf");
        manager.write_artifact(&dest1, "first").unwrap();

        let dest2 = manager
            .resolve_collision_free_path("imported/Brev.pdf")
            .unwrap();
        assert_eq!(dest2, "imported/Brev (1).pdf");
        manager.write_artifact(&dest2, "second").unwrap();

        let dest3 = manager
            .resolve_collision_free_path("imported/Brev.pdf")
            .unwrap();
        assert_eq!(dest3, "imported/Brev (2).pdf");
        manager.write_artifact(&dest3, "third").unwrap();

        assert_eq!(read_back(&manager, "imported/Brev.pdf"), "first");
        assert_eq!(read_back(&manager, "imported/Brev (1).pdf"), "second");
        assert_eq!(read_back(&manager, "imported/Brev (2).pdf"), "third");
    }

    #[tokio::test]
    async fn test_commit_data_paths_multiple_files() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        let am = ArtifactManager::create_for_test(ws.to_path_buf()).unwrap();

        std::fs::create_dir_all(ws.join("data/artifacts")).unwrap();
        std::fs::create_dir_all(ws.join("data/knowhow")).unwrap();
        std::fs::write(ws.join("data/artifacts/a.csv"), "col1\n1").unwrap();
        std::fs::write(ws.join("data/knowhow/b.md"), "# B").unwrap();

        let sha = am
            .commit_data_paths(
                &crate::core::repository_lock::lock_workspace_repo().await,
                &["artifacts/a.csv".to_string(), "knowhow/b.md".to_string()],
                "test: commit two data paths",
            )
            .await
            .unwrap();
        assert!(!sha.is_empty());
    }

    #[tokio::test]
    async fn deleting_a_data_folder_commits_every_file_in_it_gone() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        let am = ArtifactManager::create_for_test(ws.to_path_buf()).unwrap();
        std::fs::create_dir_all(ws.join("data/hooks/gate/lib")).unwrap();
        std::fs::write(ws.join("data/hooks/gate/hook.toml"), "name = \"Gate\"").unwrap();
        std::fs::write(ws.join("data/hooks/gate/lib/util.py"), "").unwrap();
        std::fs::write(ws.join("data/hooks/keep.txt"), "").unwrap();
        let held = crate::core::repository_lock::lock_workspace_repo().await;
        let paths = [
            "hooks/gate/hook.toml",
            "hooks/gate/lib/util.py",
            "hooks/keep.txt",
        ];
        am.commit_data_paths(&held, &paths.map(String::from), "test: add a hook")
            .await
            .unwrap();
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());

        am.delete_data_dir_and_commit(
            &held,
            &bus,
            "hooks/gate",
            "test: remove a hook",
            hook_removed("gate"),
        )
        .await
        .unwrap();

        assert!(!ws.join("data/hooks/gate").exists());
        {
            let repo = am.repo.lock().unwrap();
            let tree = repo.head().unwrap().peel_to_tree().unwrap();
            assert!(tree.get_path(Path::new("data/hooks/gate")).is_err());
            assert!(tree.get_path(Path::new("data/hooks/keep.txt")).is_ok());
        }
        assert_eq!(hook_removals(&pool).await, 1);
        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }

    fn hook_removed(slug: &str) -> SystemEvent {
        SystemEvent::EventHookRemoved {
            slug: slug.to_string(),
            actor: None,
        }
    }

    async fn hook_removals(pool: &sqlx::PgPool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'EventHookRemoved'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deleting_a_file_or_link_in_place_of_a_data_folder_commits_it_gone() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        let am = ArtifactManager::create_for_test(ws.to_path_buf()).unwrap();
        std::fs::create_dir_all(ws.join("data/hooks/real")).unwrap();
        std::fs::write(ws.join("data/hooks/real/hook.toml"), "").unwrap();
        std::fs::write(ws.join("data/hooks/notes.txt"), "").unwrap();
        std::os::unix::fs::symlink("real", ws.join("data/hooks/link")).unwrap();
        let held = crate::core::repository_lock::lock_workspace_repo().await;
        let paths = ["hooks/real/hook.toml", "hooks/notes.txt", "hooks/link"];
        am.commit_data_paths(&held, &paths.map(String::from), "test: add entries")
            .await
            .unwrap();
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());

        for (entry, slug) in [("hooks/notes.txt", "notes.txt"), ("hooks/link", "link")] {
            am.delete_data_dir_and_commit(
                &held,
                &bus,
                entry,
                "test: remove an entry",
                hook_removed(slug),
            )
            .await
            .unwrap();
        }

        assert!(ws.join("data/hooks/real/hook.toml").exists());
        {
            let repo = am.repo.lock().unwrap();
            let tree = repo.head().unwrap().peel_to_tree().unwrap();
            assert!(tree.get_path(Path::new("data/hooks/notes.txt")).is_err());
            assert!(tree.get_path(Path::new("data/hooks/link")).is_err());
            assert!(tree
                .get_path(Path::new("data/hooks/real/hook.toml"))
                .is_ok());
        }
        assert_eq!(hook_removals(&pool).await, 2);
        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_write_or_delete_follows_a_folder_swapped_for_a_link() {
        for what in ["write", "delete file", "delete folder"] {
            let bus = crate::test_support::MockEventEmitter::new();
            let dir = tempdir().unwrap();
            let outside = tempdir().unwrap();
            let am = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
            let folder = dir.path().join(ARTIFACTS_DIR).join("reports");
            for reports in [&folder, &outside.path().to_path_buf()] {
                fs::create_dir_all(reports.join("old")).unwrap();
                fs::write(reports.join("note.md"), "keep me").unwrap();
                fs::write(reports.join("old/note.md"), "keep me").unwrap();
            }
            let used = if what == "delete folder" {
                "old"
            } else {
                "note.md"
            };
            let (link, target) = (folder.clone(), outside.path().to_path_buf());
            crate::core::pinned_path::swap_hook::before_next_use(&folder.join(used), move || {
                fs::rename(&link, link.with_extension("aside")).unwrap();
                std::os::unix::fs::symlink(target, link).unwrap();
            });

            let held = crate::core::repository_lock::lock_workspace_repo().await;
            let refused = match what {
                "write" => am.write_artifact("reports/note.md", "planted").is_err(),
                "delete file" => am
                    .delete_data_path_and_commit(&held, &bus, "artifacts/reports/note.md", "delete")
                    .await
                    .is_err(),
                _ => am
                    .delete_data_dir_and_commit(
                        &held,
                        &bus,
                        "artifacts/reports/old",
                        "delete",
                        SystemEvent::EventHookRemoved {
                            slug: "old".into(),
                            actor: None,
                        },
                    )
                    .await
                    .is_err(),
            };

            assert!(folder.is_symlink(), "{what}: the swap never ran");
            assert!(refused, "{what} must be refused");
            for file in ["note.md", "old/note.md"] {
                let kept = fs::read_to_string(outside.path().join(file));
                assert_eq!(kept.unwrap(), "keep me", "{what} reached {file}");
            }
            assert!(bus.emitted().is_empty(), "{what} was announced");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deleting_a_linked_folder_removes_the_link_and_keeps_its_target() {
        let bus = crate::test_support::MockEventEmitter::new();
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let am = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        fs::write(outside.path().join("hook.json"), "keep me").unwrap();
        fs::create_dir_all(dir.path().join("data/hooks")).unwrap();
        let link = dir.path().join("data/hooks/linked");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();

        am.delete_data_dir_and_commit(
            &crate::core::repository_lock::lock_workspace_repo().await,
            &bus,
            "hooks/linked",
            "remove",
            SystemEvent::EventHookRemoved {
                slug: "linked".into(),
                actor: None,
            },
        )
        .await
        .unwrap();

        assert!(!link.is_symlink());
        assert!(outside.path().join("hook.json").exists());
    }

    #[tokio::test]
    async fn committing_a_gitignored_data_path_stages_nothing() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        let am = ArtifactManager::create_for_test(ws.to_path_buf()).unwrap();

        std::fs::create_dir_all(ws.join("data/artifacts")).unwrap();
        let secrets = [".env", ".env.not-imported-20260101T000000Z"];
        for secret in secrets {
            std::fs::write(ws.join("data").join(secret), "OPENAI_API_KEY=sk-secret").unwrap();
        }
        std::fs::write(ws.join("data/artifacts/report.csv"), "col1\n1").unwrap();

        am.commit_data_paths(
            &crate::core::repository_lock::lock_workspace_repo().await,
            &[secrets[0], secrets[1], "artifacts/report.csv"].map(String::from),
            "test: a script's output beside a secret",
        )
        .await
        .unwrap();

        let repo = Repository::open(ws).unwrap();
        let tree = repo
            .head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .tree()
            .unwrap();
        for secret in secrets {
            assert!(
                tree.get_path(&Path::new("data").join(secret)).is_err(),
                "{secret} is gitignored and must never be committed"
            );
        }
        assert!(
            tree.get_path(Path::new("data/artifacts/report.csv"))
                .is_ok(),
            "the script's real output must still commit"
        );
    }

    async fn replace(
        manager: &ArtifactManager,
        path: &str,
        content: &str,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        manager
            .write_and_commit(
                &crate::core::repository_lock::lock_workspace_repo().await,
                &crate::test_support::MockEventEmitter::new(),
                path,
                content,
                "Replace",
                WriteAnnouncement::SupersededBy("ArtifactImported"),
            )
            .await
    }

    /// The text of `repo_path` in each commit from HEAD back, `None` where absent.
    fn history(workspace: &Path, repo_path: &str) -> Vec<Option<String>> {
        let repo = Repository::open(workspace).unwrap();
        let mut commits = repo.revwalk().unwrap();
        commits.push_head().unwrap();
        commits
            .map(|id| {
                let tree = repo.find_commit(id.unwrap()).unwrap().tree().unwrap();
                let entry = tree.get_path(Path::new(repo_path)).ok()?;
                let blob = repo.find_blob(entry.id()).unwrap();
                Some(String::from_utf8(blob.content().to_vec()).unwrap())
            })
            .collect()
    }

    fn texts(versions: &[&str]) -> Vec<Option<String>> {
        versions.iter().map(|v| Some(v.to_string())).collect()
    }

    #[tokio::test]
    async fn a_replaced_edit_that_was_never_committed_stays_in_history() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let file = dir.path().join(ARTIFACTS_DIR).join("report.csv");

        replace(&manager, "report.csv", "first").await.unwrap();
        fs::write(&file, "my edit").unwrap();
        replace(&manager, "report.csv", "second").await.unwrap();

        assert_eq!(read_back(&manager, "report.csv"), "second");
        let versions = history(dir.path(), "data/artifacts/report.csv");
        assert_eq!(versions[..3], texts(&["second", "my edit", "first"]));
    }

    #[tokio::test]
    async fn a_replaced_file_that_git_never_saw_stays_in_history() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        manager.write_artifact("mine.txt", "by hand").unwrap();

        replace(&manager, "mine.txt", "downloaded").await.unwrap();

        let versions = history(dir.path(), "data/artifacts/mine.txt");
        assert_eq!(versions[..2], texts(&["downloaded", "by hand"]));
    }

    #[tokio::test]
    async fn a_replace_through_a_link_keeps_the_file_behind_it() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        manager
            .write_artifact("real/report.csv", "my edit")
            .unwrap();
        let link = dir.path().join(ARTIFACTS_DIR).join("latest.csv");
        std::os::unix::fs::symlink("real/report.csv", &link).unwrap();

        replace(&manager, "latest.csv", "new").await.unwrap();

        assert!(link.is_symlink());
        assert_eq!(read_back(&manager, "real/report.csv"), "new");
        let versions = history(dir.path(), "data/artifacts/real/report.csv");
        assert!(versions.contains(&Some("my edit".into())), "{versions:?}");
    }

    #[tokio::test]
    async fn replacing_a_committed_file_adds_one_commit() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        replace(&manager, "daily.json", "monday").await.unwrap();
        let before = history(dir.path(), "data/artifacts/daily.json").len();

        replace(&manager, "daily.json", "tuesday").await.unwrap();

        let versions = history(dir.path(), "data/artifacts/daily.json");
        assert_eq!(versions.len(), before + 1);
        assert_eq!(versions[..2], texts(&["tuesday", "monday"]));
    }

    #[tokio::test]
    async fn an_ignored_file_is_replaced_and_never_committed() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let artifacts = dir.path().join(ARTIFACTS_DIR);
        fs::write(artifacts.join(".gitignore"), "*.secret\n").unwrap();
        fs::write(artifacts.join("key.secret"), "old").unwrap();

        replace(&manager, "key.secret", "new").await.unwrap();

        assert_eq!(read_back(&manager, "key.secret"), "new");
        let versions = history(dir.path(), "data/artifacts/key.secret");
        assert!(versions.iter().all(Option::is_none), "{versions:?}");
    }

    #[tokio::test]
    async fn nothing_is_replaced_when_the_old_version_cannot_be_committed() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        manager.write_artifact("mine.txt", "by hand").unwrap();
        fs::write(dir.path().join(".git/index.lock"), "").unwrap();

        assert!(replace(&manager, "mine.txt", "downloaded").await.is_err());

        assert_eq!(read_back(&manager, "mine.txt"), "by hand");
    }

    #[tokio::test]
    async fn a_write_to_a_path_that_names_no_file_commits_nothing() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        replace(&manager, "shots/one.txt", "one").await.unwrap();
        manager.write_artifact("shots/draft.txt", "mine").unwrap();
        manager.write_artifact("notes.md", "mine").unwrap();
        let before = history(dir.path(), "data/artifacts/shots/draft.txt");

        for path in [
            "",
            "shots",
            "shots/",
            "new/",
            "new//x.txt",
            "./x.txt",
            "notes.md/x.txt",
            "notes.md/deep/x.txt",
        ] {
            assert!(replace(&manager, path, "text").await.is_err(), "{path:?}");
            assert!(manager.check_target(path).is_err(), "{path:?}");
            let after = history(dir.path(), "data/artifacts/shots/draft.txt");
            assert_eq!(after, before, "{path:?} made a commit");
        }
        assert!(!dir.path().join(ARTIFACTS_DIR).join("new").exists());
        manager.check_target("new/x.txt").unwrap();
    }

    async fn delete(
        manager: &ArtifactManager,
        path: &str,
    ) -> Result<CommittedChange, Box<dyn std::error::Error + Send + Sync>> {
        let held = crate::core::repository_lock::lock_workspace_repo().await;
        let bus = crate::test_support::MockEventEmitter::new();
        if manager.workspace_path().join("data").join(path).is_dir() {
            let gone = hook_removed("gate");
            manager
                .delete_data_dir_and_commit(&held, &bus, path, "Delete", gone)
                .await
        } else {
            manager
                .delete_data_path_and_commit(&held, &bus, path, "Delete")
                .await
        }
    }

    #[tokio::test]
    async fn a_deleted_edit_that_was_never_committed_stays_in_history() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        replace(&manager, "report.csv", "first").await.unwrap();
        fs::write(dir.path().join("data/artifacts/report.csv"), "my edit").unwrap();

        delete(&manager, "artifacts/report.csv").await.unwrap();

        let versions = history(dir.path(), "data/artifacts/report.csv");
        assert_eq!(versions[0], None);
        assert_eq!(versions[1..3], texts(&["my edit", "first"]));
    }

    #[tokio::test]
    async fn a_deleted_folder_stays_in_history_with_edits_and_new_files() {
        let dir = tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        replace(&manager, "app/index.html", "first").await.unwrap();
        let app = dir.path().join("data/artifacts/app");
        fs::write(app.join("index.html"), "my edit").unwrap();
        fs::create_dir_all(app.join("lib")).unwrap();
        fs::write(app.join("lib/new.js"), "new").unwrap();

        delete(&manager, "artifacts/app").await.unwrap();

        assert!(!app.exists());
        let page = history(dir.path(), "data/artifacts/app/index.html");
        assert_eq!(page[..2], [None, Some("my edit".into())]);
        let script = history(dir.path(), "data/artifacts/app/lib/new.js");
        assert_eq!(script[..2], [None, Some("new".into())]);
    }

    #[tokio::test]
    async fn nothing_is_deleted_when_the_content_cannot_be_committed() {
        for path in ["artifacts/app/mine.txt", "artifacts/app"] {
            let dir = tempdir().unwrap();
            let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
            manager.write_artifact("app/mine.txt", "by hand").unwrap();
            fs::write(dir.path().join(".git/index.lock"), "").unwrap();

            assert!(delete(&manager, path).await.is_err());

            assert_eq!(read_back(&manager, "app/mine.txt"), "by hand", "{path}");
        }
    }
}
