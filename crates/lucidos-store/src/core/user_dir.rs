//! The user's own files in `~/.lucidos`, and the Git repository that records
//! shared knowhow.
//!
//! INVARIANT: libgit2 writes it, which starts no program that `~/.gitconfig`
//! or the repository names. Only a repository libgit2 cannot open is written
//! with the `git` program, and that one runs in the *git sandbox*.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;

use git2::{Repository, RepositoryInitOptions, RepositoryOpenFlags, RepositoryState};

use super::commit_staging::RepoKind;
use super::git::{git_cmd_env, git_on_path, lucidos_identity_env};
use super::keep_before_change::{
    commit_existing, commit_only, index_at_head, kept, KeptBefore, NotKept, RepoRoots,
    UpcomingChange, WhyNotKept,
};
use super::pinned_path::PinnedPath;
use super::repository_lock::WorkspaceRepoLock;
use super::{retry_while_repo_contended, CONTENTION_ATTEMPTS, CONTENTION_BACKOFF};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const USER_DIR_GITIGNORE: &str = "/*\n!/.gitignore\n!/knowhow/\n";
/// The one folder of `~/.lucidos` that this repository records. Workspaces can
/// lie beside it, each with a repository of its own.
pub use lucidos_home::SHARED_KNOWHOW_DIR;
const GIT_DIR: &str = ".git";

/// Create the repository if there is none, and close an existing one to other
/// accounts. A failure is logged: the next change to a shared file tries again.
pub fn ensure_git_init(user_dir: &Path) {
    if !user_dir.exists() {
        return;
    }
    if has_repository(user_dir) {
        restrict_git_dir(user_dir);
    } else if let Err(e) = create(user_dir) {
        crate::log_legacy!("[UserDir] Could not create the repository: {e}");
    }
}

/// Commit the version of a shared file that is about to change or go.
pub async fn keep_before_change<'held>(
    user_dir: &Path,
    held: &'held WorkspaceRepoLock,
    target: &PinnedPath,
    change: UpcomingChange,
) -> Result<KeptBefore<'held>, BoxError> {
    let not_kept = record(user_dir, target.real(), move |path| {
        format!("Keep {path} before it is {}", change.done())
    })
    .await
    .map_err(|why| change.refused(why))?;
    Ok(kept(held, not_kept))
}

/// Commit a shared file as it now stands, or its removal.
pub async fn commit_change(
    user_dir: &Path,
    _held: &WorkspaceRepoLock,
    target: &PinnedPath,
    message: &str,
) -> Result<(), BoxError> {
    let message = message.to_string();
    record(user_dir, target.real(), move |_| message)
        .await
        .map_err(|why| format!("The change is on disk but not committed: {why}"))?;
    Ok(())
}

pub async fn remove_and_commit(
    user_dir: &Path,
    held: &WorkspaceRepoLock,
    relative_path: &str,
    message: &str,
) -> Result<NotKept, BoxError> {
    let entry = super::contained_path::pin_entry(user_dir, relative_path).ok_or_else(|| {
        format!("'{relative_path}' resolves outside the shared folder through a symlink")
    })?;
    let kept = keep_before_change(user_dir, held, &entry, UpcomingChange::Delete).await?;
    entry.remove_file()?;
    commit_change(user_dir, held, &entry, message).await?;
    Ok(kept.into_not_kept())
}

fn has_repository(user_dir: &Path) -> bool {
    std::fs::symlink_metadata(user_dir.join(GIT_DIR)).is_ok()
}

/// INVARIANT: Only `.gitignore` and `knowhow/` are ever staged. The rest of the
/// folder holds secrets.
fn create(user_dir: &Path) -> Result<Repository, BoxError> {
    crate::log_legacy!("[UserDir] Creating a Git repository in {user_dir:?}");
    let ignore_file = user_dir.join(".gitignore");
    if std::fs::symlink_metadata(&ignore_file).is_err() {
        std::fs::write(&ignore_file, USER_DIR_GITIGNORE)?;
    }
    let mut options = RepositoryInitOptions::new();
    options.external_template(false);
    let repo = retry_while_repo_contended(|| Repository::init_opts(user_dir, &options))?;
    restrict_git_dir(user_dir);
    let roots = RepoRoots::of(user_dir)?;
    let first: Vec<PathBuf> = [".gitignore", SHARED_KNOWHOW_DIR]
        .iter()
        .map(|name| roots.repo.join(name))
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .collect();
    let first: Vec<&Path> = first.iter().map(PathBuf::as_path).collect();
    let committed = retry_while_repo_contended(|| {
        let kind = RepoKind::SharedKnowhow;
        commit_existing(&repo, kind, &roots, &first, |_| {
            "initial commit".to_string()
        })
    });
    if let Err(e) = committed {
        crate::log_legacy!("[UserDir] The first commit failed: {e}");
    }
    Ok(repo)
}

/// INVARIANT: Make `.git` owner-only. Git writes its objects world-readable, so this is
/// what keeps a secret an older engine already staged away from other accounts.
fn restrict_git_dir(user_dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let git_dir = user_dir.join(GIT_DIR);
    if let Err(e) = std::fs::set_permissions(&git_dir, std::fs::Permissions::from_mode(0o700)) {
        crate::log_legacy!("[UserDir] Could not make {git_dir:?} owner-only: {e}");
    }
}

/// Commit the one path `real` as it is on disk, present or gone.
async fn record(
    user_dir: &Path,
    real: &Path,
    message: impl FnOnce(&str) -> String + Send + 'static,
) -> Result<NotKept, BoxError> {
    let Some(path) = RepoRoots::of(user_dir)?.repo_path(real) else {
        let outside = NotKept::one(real.to_path_buf(), WhyNotKept::OutsideRepository);
        return Ok(outside);
    };
    let message = message(&path.to_string_lossy());
    let (root, name, text) = (user_dir.to_path_buf(), path.clone(), message.clone());
    let recorded = tokio::task::spawn_blocking(move || {
        record_with_library(&root, &name, &text).map_err(|e| e.to_string())
    })
    .await??;
    let ignored = match recorded {
        Recorded::Done { ignored } => ignored,
        Recorded::CannotOpen(why) => {
            let git = GitProgram { user_dir };
            git.record(&path, &message)
                .await
                .map_err(|e| format!("{e} (without the `git` program: {why})"))?
        }
    };
    Ok(match ignored {
        true => NotKept::one(path, WhyNotKept::Ignored),
        false => NotKept::default(),
    })
}

enum Recorded {
    Done { ignored: bool },
    CannotOpen(git2::Error),
}

fn record_with_library(user_dir: &Path, path: &Path, message: &str) -> Result<Recorded, BoxError> {
    let repo = if has_repository(user_dir) {
        let flags = RepositoryOpenFlags::NO_SEARCH;
        let repo = match Repository::open_ext(user_dir, flags, [""; 0]) {
            Ok(repo) => repo,
            Err(why) => return Ok(Recorded::CannotOpen(why)),
        };
        refuse_files_elsewhere(&repo, user_dir)?;
        repo
    } else {
        create(user_dir)?
    };
    let ignored = retry_while_repo_contended(|| {
        let unfinished = repo.state() != RepositoryState::Clean || {
            let mut on_disk = repo.index()?;
            on_disk.read(true)?;
            on_disk.has_conflicts()
        };
        let (mut index, base) = index_at_head(&repo)?;
        if index.get_path(path, 0).is_none() && repo.is_path_ignored(path)? {
            return Ok(true);
        }
        if unfinished {
            return Err(git2::Error::from_str(UNFINISHED));
        }
        let gone = std::fs::symlink_metadata(user_dir.join(path)).is_err();
        let paths = [path.to_path_buf()];
        let (present, removed): (&[_], &[_]) = if gone { (&[], &paths) } else { (&paths, &[]) };
        let kind = RepoKind::SharedKnowhow;
        commit_only(&repo, kind, &mut index, base, present, removed, message)?;
        Ok(false)
    })?;
    Ok(Recorded::Done { ignored })
}

/// Its config can point `core.worktree` at any folder.
fn refuse_files_elsewhere(repo: &Repository, user_dir: &Path) -> Result<(), BoxError> {
    match repo.workdir() {
        Some(files) if files.canonicalize()? == user_dir.canonicalize()? => Ok(()),
        _ => Err("the repository in ~/.lucidos keeps its files in another folder".into()),
    }
}

const UNFINISHED: &str =
    "~/.lucidos has a merge, rebase or conflict in progress. Finish it there, then try again";

/// The `git` program, for a repository in a format libgit2 cannot open.
///
/// INVARIANT: Every call names the repository and its files, so Git never
/// searches upward into a parent one. No hook, signature or name of the user's
/// applies to a commit Lucidos makes.
struct GitProgram<'a> {
    user_dir: &'a Path,
}

impl GitProgram<'_> {
    /// Commit `path` alone. Answers whether Git ignores it instead.
    async fn record(&self, path: &Path, message: &str) -> Result<bool, BoxError> {
        let path = path.to_str().ok_or("its name is not valid text")?;
        if git_on_path().is_none() {
            return Err(
                "this repository needs the `git` program. Install Git, then try again".into(),
            );
        }
        self.checked(&["rev-parse", "--git-dir"]).await?;
        if self.answer(&["check-ignore", "-q", "--", path]).await? {
            return Ok(true);
        }
        if self.is_unfinished().await? {
            return Err(UNFINISHED.into());
        }
        let mut attempt = 1;
        loop {
            match self.commit(path, message).await {
                Err(e) if attempt < CONTENTION_ATTEMPTS && is_contention(&e.to_string()) => {
                    tokio::time::sleep(CONTENTION_BACKOFF).await;
                    attempt += 1;
                }
                settled => return settled.map(|()| false),
            }
        }
    }

    async fn commit(&self, path: &str, message: &str) -> Result<(), BoxError> {
        // `git add` refuses a path whose removal an earlier attempt staged.
        self.checked(&["update-index", "--add", "--remove", "--replace", "--", path])
            .await?;
        let unchanged = ["diff", "--cached", "--no-ext-diff", "--quiet", "--", path];
        if self.answer(&unchanged).await? {
            return Ok(());
        }
        self.checked(&["commit", "--quiet", "--only", "-m", message, "--", path])
            .await?;
        Ok(())
    }

    async fn is_unfinished(&self) -> Result<bool, BoxError> {
        if !self.checked(&["ls-files", "--unmerged"]).await?.is_empty() {
            return Ok(true);
        }
        for head in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
            if self
                .answer(&["rev-parse", "--verify", "--quiet", head])
                .await?
            {
                return Ok(true);
            }
        }
        for file in ["rebase-merge", "rebase-apply", "BISECT_LOG"] {
            let named = self.checked(&["rev-parse", "--git-path", file]).await?;
            if self.user_dir.join(named.trim_end()).try_exists()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn checked(&self, args: &[&str]) -> Result<String, BoxError> {
        let output = self.run(args).await?;
        if !output.status.success() {
            return Err(failure(args, &output));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Whether a yes-or-no command said yes, by its exit code.
    async fn answer(&self, args: &[&str]) -> Result<bool, BoxError> {
        let output = self.run(args).await?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failure(args, &output)),
        }
    }

    async fn run(&self, args: &[&str]) -> Result<Output, BoxError> {
        let user_dir = self.user_dir.to_str().ok_or("its path is not valid text")?;
        let git_dir = format!("--git-dir={user_dir}/{GIT_DIR}");
        let work_tree = format!("--work-tree={user_dir}");
        let mut all = vec![git_dir.as_str(), work_tree.as_str()];
        for setting in ["commit.gpgSign=false", "core.hooksPath=/dev/null"] {
            all.extend(["-c", setting]);
        }
        all.extend(args);
        let mut envs = lucidos_identity_env();
        if args[0] != "check-ignore" {
            envs.push(("GIT_LITERAL_PATHSPECS", OsStr::new("1")));
        }
        envs.push(("LC_ALL", OsStr::new("C")));
        Ok(git_cmd_env(&all, self.user_dir, &envs).await?)
    }
}

fn failure(args: &[&str], output: &Output) -> BoxError {
    let why = String::from_utf8_lossy(&output.stderr);
    format!("git {} failed: {}", args[0], why.trim()).into()
}

fn is_contention(why: &str) -> bool {
    why.contains("index.lock") || why.contains("cannot lock ref")
}
