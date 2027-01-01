//! The entries of a checkout that sandboxed git cannot place itself.
//!
//! On Linux the *git sandbox* lets no process add, replace or remove an entry in
//! a *guarded folder*, such as the workspace folder. Git prepares those entries
//! in a temporary folder, filters included, and the engine moves them into place.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::git_cmd_env;
use super::merge::{refresh_index, sync_command};
use crate::core::agent_sandbox::GuardedTree;
use crate::core::contained_path::pin_entry;
use crate::core::git::guarded_checkout;
use crate::core::pinned_path::{PinnedEntry, PinnedPath};

/// The two states a checkout moves between.
#[derive(Clone, Copy)]
pub(super) enum Span<'a> {
    Commits {
        old: &'a str,
        new: &'a str,
    },
    /// From whatever the checkout holds now.
    CheckoutTo(&'a str),
}

impl<'a> Span<'a> {
    fn target(self) -> &'a str {
        match self {
            Span::Commits { new, .. } => new,
            Span::CheckoutTo(rev) => rev,
        }
    }
}

const SUBMODULE: &str = "160000";

/// The folder below the staging folder that git writes the files to.
const STAGED_FILES: &str = "files";

struct Change {
    path: String,
    /// The mode and object to put there, or `None` for a removal.
    new: Option<(String, String)>,
    was_submodule: bool,
}

impl Change {
    fn is_file(&self) -> bool {
        matches!(&self.new, Some((mode, _)) if mode != SUBMODULE)
    }
}

/// Whether git needs [`GuardedEntries`] to move between two commits, or may not
/// do it at all. A command such as `git merge` leaves a half-written tree then.
pub async fn git_alone_cannot_write(repo: &Path, old: &str, new: &str) -> Result<bool, String> {
    let Some(tree) = guarded_checkout(repo).await? else {
        return Ok(false);
    };
    let changes = changes(repo, Span::Commits { old, new }).await?;
    Ok(changes.iter().any(|change| {
        let at = tree.root().join(&change.path);
        let missing = |folder: PathBuf| !tree.root().join(folder).exists();
        cannot_land(&tree, change)
            || in_guarded_folder(&tree, &at)
            || new_folder(&tree, change).is_some_and(missing)
    }))
}

/// Refuse a move of the checkout from `old` to `new` that writes a protected
/// path. A landing asks this before it publishes, when it can still be stopped.
pub async fn check_landing_writes(repo: &Path, old: &str, new: &str) -> Result<(), String> {
    let Some(tree) = guarded_checkout(repo).await? else {
        return Ok(());
    };
    refuse_protected(&tree, &changes(repo, Span::Commits { old, new }).await?)
}

fn refuse_protected(tree: &GuardedTree, changes: &[Change]) -> Result<(), String> {
    match changes.iter().find(|change| cannot_land(tree, change)) {
        Some(change) => Err(format!(
            "Lucidos protects {}, so this change cannot write it",
            change.path
        )),
        None => Ok(()),
    }
}

/// Entries that are ready to go into place.
pub(super) struct GuardedEntries(Arc<Entries>);

struct Entries {
    tree: GuardedTree,
    changes: Vec<Change>,
    staging: tempfile::TempDir,
    /// INVARIANT: Pinned before git runs. A program git starts can write there.
    staged: PinnedPath,
}

impl GuardedEntries {
    /// Prepare them without changing the checkout. `None` when git needs no help.
    pub(super) async fn prepare(repo: &Path, span: Span<'_>) -> Result<Option<Self>, String> {
        let Some(tree) = guarded_checkout(repo).await? else {
            return Ok(None);
        };
        Self::prepare_in(tree, repo, span).await
    }

    async fn prepare_in(
        tree: GuardedTree,
        repo: &Path,
        span: Span<'_>,
    ) -> Result<Option<Self>, String> {
        if let Span::CheckoutTo(_) = span {
            if !tree.needs_placement() {
                return Ok(None);
            }
            refresh_index(repo).await?;
        }
        let mut changes = changes(repo, span).await?;
        refuse_protected(&tree, &changes)?;
        if !tree.needs_placement() {
            return Ok(None);
        }
        if let Span::Commits { new, .. } = span {
            let unstaged = missing_from_index(repo, new).await?;
            changes.retain(|change| unstaged.contains(&change.path));
        }
        if changes.is_empty() {
            return Ok(None);
        }
        let cannot_stage = |e: io::Error| format!("cannot stage files: {e}");
        let staging = tempfile::tempdir().map_err(cannot_stage)?;
        let staged = PinnedPath::resolve(staging.path()).map_err(cannot_stage)?;
        let entries = Entries {
            tree,
            changes,
            staging,
            staged,
        };
        entries.stage(repo, span.target()).await?;
        Ok(Some(Self(Arc::new(entries))))
    }

    /// Put the entries in place and record them in the index. Git's own sync
    /// then finds them done and writes the rest.
    pub(super) async fn place(&self, repo: &Path) -> Result<(), String> {
        self.blocking(Entries::remove_files).await?;
        for path in self.0.folders_in_the_way() {
            let only = format!(":(top,literal){path}");
            let args = ["rm", "-r", "-f", "-q", "--ignore-unmatch", "--", &only];
            sync_command(repo, &args).await?;
        }
        self.blocking(Entries::put_entries).await?;
        self.0.record(repo).await?;
        refresh_index(repo).await
    }

    /// Remove the folders that git emptied but could not remove.
    pub(super) async fn sweep_empty_folders(&self) {
        let _ = self.blocking(Entries::sweep).await;
    }

    async fn blocking(
        &self,
        step: impl FnOnce(&Entries) -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        let entries = self.0.clone();
        tokio::task::spawn_blocking(move || step(&entries))
            .await
            .map_err(|e| e.to_string())?
    }
}

impl Entries {
    fn direct(&self) -> impl Iterator<Item = &Change> {
        self.changes
            .iter()
            .filter(|c| in_guarded_folder(&self.tree, &self.tree.root().join(&c.path)))
    }

    async fn stage(&self, repo: &Path, target: &str) -> Result<(), String> {
        let files: Vec<&str> = self
            .direct()
            .filter(|c| c.is_file())
            .map(|c| c.path.as_str())
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let index = self.staging.path().join("index");
        // INVARIANT: The attributes come from the commit that lands. The checkout
        // still holds the old `.gitattributes`.
        let envs: [(&str, &OsStr); 2] = [
            ("GIT_INDEX_FILE", index.as_os_str()),
            ("GIT_ATTR_SOURCE", OsStr::new(target)),
        ];
        let files_folder = self.staging.path().join(STAGED_FILES);
        let prefix = format!("--prefix={}/", files_folder.display());
        staging_command(&["read-tree", target], repo, &envs).await?;
        for files in files.chunks(ARGUMENTS) {
            let mut args = vec!["checkout-index", "-f", &prefix, "--"];
            args.extend(files);
            staging_command(&args, repo, &envs).await?;
        }
        Ok(())
    }

    fn staged(&self, path: &str) -> io::Result<PinnedPath> {
        self.staged
            .descend(&Path::new(STAGED_FILES).join(path))
            .ok_or_else(|| io::Error::other("its name is not a plain path"))
    }

    fn remove_files(&self) -> Result<(), String> {
        for change in self.direct() {
            if change.new.is_some() || change.was_submodule {
                continue;
            }
            match self.pin(&change.path).and_then(|entry| entry.remove_file()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(format!("cannot remove {}: {e}", change.path))
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn folders_in_the_way(&self) -> Vec<&str> {
        self.direct()
            .filter(|c| c.is_file())
            .filter(|c| {
                let at = self.tree.root().join(&c.path);
                std::fs::symlink_metadata(at).is_ok_and(|meta| meta.is_dir())
            })
            .map(|c| c.path.as_str())
            .collect()
    }

    fn put_entries(&self) -> Result<(), String> {
        let folders: BTreeSet<PathBuf> = self
            .changes
            .iter()
            .filter_map(|change| new_folder(&self.tree, change))
            .collect();
        for folder in folders {
            self.pin(&folder)
                .and_then(|entry| entry.create_folder())
                .map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
        }
        for change in self.direct().filter(|c| c.is_file()) {
            self.put_file(&change.path)
                .map_err(|e| format!("cannot write {}: {e}", change.path))?;
        }
        Ok(())
    }

    fn put_file(&self, path: &str) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let entry = self.pin(path)?;
        match entry.remove_empty_folder() {
            Err(e)
                if !matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(e)
            }
            _ => {}
        }
        match self.staged(path)?.open_entry()? {
            PinnedEntry::File(mut file) => {
                let mode = file.metadata()?.permissions().mode() & 0o777;
                entry.copy_atomic_with_mode(&mut file, mode)
            }
            PinnedEntry::Link(target) => entry.place_symlink(&target),
            PinnedEntry::Folder => Err(io::Error::other("git staged a folder")),
        }
    }

    async fn record(&self, repo: &Path) -> Result<(), String> {
        let gone: Vec<&str> = self
            .direct()
            .filter(|c| c.new.is_none())
            .map(|c| c.path.as_str())
            .collect();
        for gone in gone.chunks(ARGUMENTS) {
            let mut args = vec!["update-index", "--force-remove", "--"];
            args.extend(gone);
            sync_command(repo, &args).await?;
        }
        let new: Vec<String> = self
            .direct()
            .filter_map(|c| {
                let (mode, object) = c.new.as_ref()?;
                Some(format!("{mode},{object},{}", c.path))
            })
            .collect();
        for new in new.chunks(ARGUMENTS) {
            let mut args = vec!["update-index", "--add", "--replace"];
            for entry in new {
                args.extend(["--cacheinfo", entry]);
            }
            sync_command(repo, &args).await?;
        }
        Ok(())
    }

    fn sweep(&self) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        for change in self.changes.iter().filter(|c| c.new.is_none()) {
            let path = Path::new(&change.path);
            let from = usize::from(!change.was_submodule);
            for folder in path.ancestors().skip(from) {
                let whole = folder.as_os_str().is_empty();
                if whole || !seen.insert(folder) {
                    break;
                }
                let removed = self.pin(folder).and_then(|f| f.remove_empty_folder());
                if removed.is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
                    break;
                }
            }
        }
        Ok(())
    }

    /// INVARIANT: The entry stands exactly where the checkout names it. A linked
    /// folder on the way is refused, even one that stays in the checkout.
    fn pin(&self, path: impl AsRef<Path>) -> io::Result<PinnedPath> {
        let at = self.tree.root().join(path.as_ref());
        pin_entry(self.tree.root(), path)
            .filter(|entry| entry.real() == at)
            .ok_or_else(|| io::Error::other("a folder above it is a link"))
    }
}

/// How many paths one git command takes. A path holds at most 4096 bytes, and
/// Linux allows an argument list of 2 MB.
const ARGUMENTS: usize = 200;

async fn staging_command(
    args: &[&str],
    repo: &Path,
    envs: &[(&str, &OsStr)],
) -> Result<(), String> {
    let out = git_cmd_env(args, repo, envs).await?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(format!("cannot stage files: {}", why.trim()))
}

fn in_guarded_folder(tree: &GuardedTree, at: &Path) -> bool {
    at.parent().is_some_and(|folder| tree.is_guarded(folder))
}

/// The folder that must stand in a guarded one before git can write `change`.
fn new_folder(tree: &GuardedTree, change: &Change) -> Option<PathBuf> {
    let (mode, _) = change.new.as_ref()?;
    let at = tree.root().join(&change.path);
    let guarded = tree.folder_above(&at)?;
    let first = at.strip_prefix(guarded).ok()?.iter().next()?;
    let folder = guarded.join(first);
    if folder == at && mode != SUBMODULE {
        return None;
    }
    folder.strip_prefix(tree.root()).ok().map(Path::to_path_buf)
}

fn cannot_land(tree: &GuardedTree, change: &Change) -> bool {
    let at = tree.root().join(&change.path);
    tree.protects(&at) || (change.is_file() && tree.is_guarded(&at))
}

const RAW: [&str; 5] = [
    "-z",
    "--raw",
    "--no-abbrev",
    "--no-renames",
    "--ignore-submodules=dirty",
];

/// The paths the index does not hold as `commit` has them. Git leaves every other
/// file alone when it moves there, with its unstaged edits.
async fn missing_from_index(repo: &Path, commit: &str) -> Result<BTreeSet<String>, String> {
    let args: Vec<&str> = ["diff-index", "--cached"]
        .into_iter()
        .chain(RAW)
        .chain([commit, "--"])
        .collect();
    let listed = parse_raw(&sync_command(repo, &args).await?)?;
    Ok(listed.into_iter().map(|change| change.path).collect())
}

async fn changes(repo: &Path, span: Span<'_>) -> Result<Vec<Change>, String> {
    let args: Vec<&str> = match span {
        Span::Commits { old, new } => ["diff-tree", "-r"].into_iter().chain(RAW).chain([old, new]),
        Span::CheckoutTo(rev) => ["diff-index", "-R"]
            .into_iter()
            .chain(RAW)
            .chain([rev, "--"]),
    }
    .collect();
    parse_raw(&sync_command(repo, &args).await?)
}

/// Read `:<old mode> <new mode> <old id> <new id> <status>`, then the path, each
/// ended by a NUL.
fn parse_raw(listing: &[u8]) -> Result<Vec<Change>, String> {
    let listing = std::str::from_utf8(listing)
        .map_err(|_| "a changed file name is not valid UTF-8".to_string())?;
    let mut fields = listing.split_terminator('\0');
    let mut changes = Vec::new();
    while let Some(entry) = fields.next() {
        let unreadable = || format!("git listed a change in an unknown form: {entry}");
        let path = fields.next().ok_or_else(unreadable)?;
        let words: Vec<&str> = entry.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, _, new_id, _] = words[..] else {
            return Err(unreadable());
        };
        changes.push(Change {
            path: path.to_string(),
            new: (new_mode != "000000").then(|| (new_mode.to_string(), new_id.to_string())),
            was_submodule: old_mode == SUBMODULE,
        });
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::agent_sandbox::{policy_for, Sandbox};
    use crate::engine::git_ops::common::{git_ok, make_test_repo};
    use lucidos_agent_sandbox::Policy;

    /// The checkout as macOS guards it, where git places every entry itself.
    fn judged_by_path(repo: &Path, policy: Policy) -> GuardedTree {
        let sandbox = Sandbox::enforced_for_test(policy);
        let root = repo.canonicalize().unwrap();
        sandbox.guarded_tree_where(&root, false).unwrap()
    }

    #[tokio::test]
    async fn a_protected_path_is_refused_where_git_places_every_entry() {
        let (_tmp, repo) = make_test_repo().await;
        let old = git_ok(&repo, &["rev-parse", "main"]).await;
        let tree = || judged_by_path(&repo, policy_for(&repo));
        let prepare = |span| GuardedEntries::prepare_in(tree(), &repo, span);
        std::fs::write(repo.join("open.txt"), "open").unwrap();
        git_ok(&repo, &["add", "."]).await;
        git_ok(&repo, &["commit", "-m", "open"]).await;
        let open = git_ok(&repo, &["rev-parse", "main"]).await;
        let span = Span::Commits {
            old: &old,
            new: &open,
        };
        assert!(prepare(span).await.unwrap().is_none());

        std::fs::create_dir(repo.join(".lucidos")).unwrap();
        std::fs::write(repo.join(".lucidos/protected"), "x").unwrap();
        git_ok(&repo, &["add", "-f", ".lucidos/protected"]).await;
        git_ok(&repo, &["commit", "-m", "protected"]).await;
        let new = git_ok(&repo, &["rev-parse", "main"]).await;
        let span = Span::Commits {
            old: &old,
            new: &new,
        };
        let why = prepare(span).await.err().expect("not refused");
        assert!(why.contains(".lucidos/protected"), "{why}");
    }

    /// A disk that ignores case has one entry under many names. A hard link gives
    /// any other disk that.
    #[tokio::test]
    async fn another_name_for_a_protected_entry_is_refused() {
        let (_tmp, repo) = make_test_repo().await;
        let old = git_ok(&repo, &["rev-parse", "main"]).await;
        std::fs::write(repo.join("Locked.txt"), "new").unwrap();
        git_ok(&repo, &["add", "."]).await;
        git_ok(&repo, &["commit", "-m", "other name"]).await;
        let new = git_ok(&repo, &["rev-parse", "main"]).await;

        let root = repo.canonicalize().unwrap();
        let locked = root.join("locked.txt");
        std::fs::rename(root.join("Locked.txt"), &locked).unwrap();
        let other_name = root.join("Locked.txt");
        if !other_name.exists() {
            std::fs::hard_link(&locked, other_name).unwrap();
        }
        let policy = Policy {
            read_only: vec![locked],
            ..Policy::default()
        };
        let tree = judged_by_path(&repo, policy);
        let span = Span::Commits {
            old: &old,
            new: &new,
        };
        let refused = GuardedEntries::prepare_in(tree, &repo, span).await;
        let why = refused.err().expect("not refused");
        assert!(why.contains("Locked.txt"), "{why}");
    }
}
