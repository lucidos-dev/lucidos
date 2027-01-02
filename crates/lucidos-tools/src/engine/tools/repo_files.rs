use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use super::search_scope::{LeftOut, SearchScope};
use crate::core::pinned_path::PinnedPath;
use crate::core::repositories::{Repository, RepositoryMatch, RepositoryStore};

pub(crate) async fn resolve_repo(pool: &sqlx::PgPool, repo: &str) -> Result<Repository, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("'repo' is empty. Pass a registered repository's name or id.".to_string());
    }
    match RepositoryStore::resolve(pool, repo).await {
        Ok(RepositoryMatch::One(r)) => Ok(r),
        Ok(RepositoryMatch::Several(refusal)) => Err(refusal),
        Ok(RepositoryMatch::None) => Err(format!(
            "No registered repository '{repo}'. Call manage_repositories with action 'list' to \
             see the registered ones, or 'add' to register this path first."
        )),
        Err(e) => Err(format!("Failed to look up repository '{repo}': {e}")),
    }
}

pub(crate) fn resolve_in_repo(repo_root: &Path, relative: &str) -> Result<PinnedPath, String> {
    let relative = relative.trim().trim_start_matches("./");
    if relative.is_empty() {
        return Err("'path' is empty".to_string());
    }
    if crate::core::is_path_traversal(relative) {
        return Err(format!(
            "'{relative}' must be relative to the repository root, with no '..' segments"
        ));
    }

    let pinned = crate::core::contained_path::pin_contained(repo_root, relative)
        .ok_or_else(|| format!("'{relative}' resolves outside the repository through a symlink"))?;
    crate::core::git_metadata::refuse_git_dir(&[repo_root], &pinned)?;
    Ok(pinned)
}

/// The repository's working tree as a search sees it: tracked files and
/// untracked ones git does not ignore.
pub(crate) async fn repo_scope(repo_root: &Path) -> Result<SearchScope, String> {
    let listing = ls_files(repo_root).await?;
    let warnings = String::from_utf8_lossy(&listing.stderr);

    let mut entries = std::collections::BTreeMap::new();
    for record in records(&listing.stdout) {
        let (raw, repository) = match listed_entry(record) {
            Some(Listed::Untracked(raw)) => (raw, raw.ends_with(b"/")),
            Some(Listed::Staged { mode, raw }) => (raw, mode == GITLINK_MODE),
            None => return Err("git ls-files printed a record it could not read".to_string()),
        };
        entries.entry(raw).or_insert(repository);
    }

    let mut scope = SearchScope::new(repo_root);
    for (raw, repository) in entries {
        let abs = repo_root.join(OsStr::from_bytes(raw));
        let rel = String::from_utf8_lossy(raw)
            .trim_end_matches('/')
            .to_string();
        match std::fs::symlink_metadata(&abs).map(|m| m.file_type()) {
            Ok(kind) if kind.is_file() => scope.files.push((rel, abs)),
            Ok(kind) if kind.is_symlink() => scope.leave_out(rel, abs, LeftOut::Link),
            Ok(kind) if kind.is_dir() && repository => {
                scope.leave_out(rel, abs, LeftOut::NestedRepository)
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(_) => scope.leave_out(rel, abs, LeftOut::Unreadable),
        }
    }
    for rel in folders_git_could_not_open(&warnings) {
        scope.leave_out(rel.to_string(), repo_root.join(rel), LeftOut::Unreadable);
    }
    scope.files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(scope)
}

/// The index mode of a submodule. An untracked repository instead ends in `/`.
const GITLINK_MODE: &[u8] = b"160000";

enum Listed<'a> {
    Untracked(&'a [u8]),
    Staged { mode: &'a [u8], raw: &'a [u8] },
}

/// One call reads one index view. Each record opens with a status tag, so a
/// file name can never pose as a staged record: `? <path>` is untracked, and
/// any other tag precedes `<mode> <object> <stage>\t<path>`.
fn listed_entry(record: &[u8]) -> Option<Listed<'_>> {
    let (tag, rest) = record.split_at_checked(2)?;
    if tag[1] != b' ' {
        return None;
    }
    if tag[0] == b'?' {
        return Some(Listed::Untracked(rest));
    }
    let tab = rest.iter().position(|b| *b == b'\t')?;
    let mode = rest[..tab].split(|b| *b == b' ').next()?;
    Some(Listed::Staged {
        mode,
        raw: &rest[tab + 1..],
    })
}

async fn ls_files(repo_root: &Path) -> Result<std::process::Output, String> {
    let args = [
        "ls-files",
        "-z",
        "-t",
        "--cached",
        "--stage",
        "--others",
        "--exclude-standard",
    ];
    let output =
        crate::engine::git_ops::git_cmd_env(&args, repo_root, &[("LC_ALL", OsStr::new("C"))])
            .await?;
    if !output.status.success() {
        return Err(format!(
            "git ls-files failed in the repository: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output)
}

fn records(stdout: &[u8]) -> impl Iterator<Item = &[u8]> {
    stdout.split(|b| *b == 0).filter(|r| !r.is_empty())
}

/// INVARIANT: git exits 0 when it cannot open an untracked folder, and says so
/// on stderr alone.
fn folders_git_could_not_open(warnings: &str) -> impl Iterator<Item = &str> {
    warnings.lines().filter_map(|line| {
        let named = line.strip_prefix("warning: could not open directory '")?;
        let (folder, _why) = named.rsplit_once("': ")?;
        Some(folder.trim_end_matches('/'))
    })
}

pub(crate) async fn shadowed_tracked_path(repo_root: &Path, relative: &str) -> Option<String> {
    use crate::engine::git_ops::git_answer;

    // INVARIANT: Every arm falls to ALLOW when git cannot answer. A probe that could not
    // run must not cost the caller the read: a stale read is recoverable, and a
    // tool that refuses everything whenever git is slow is not.
    if git_answer(&["ls-files", "--error-unmatch", "--", relative], repo_root)
        .await
        .or_unknown(true)
    {
        return None;
    }
    if !git_answer(&["check-ignore", "-q", "--", relative], repo_root)
        .await
        .or_unknown(false)
    {
        return None;
    }
    // INVARIANT: Ignored. A dead copy repeats the live path under a staging or worktree
    // prefix, so drop leading components until one names a tracked file.
    //
    // A BARE BASENAME never counts. `staging/postgres/README.md` would
    // otherwise be refused as a copy of the repo's own `README.md`, and a
    // refusal on a file nobody duplicated is a dead tool. A duplicate of a
    // top-level file goes unflagged, which is the side worth being wrong on.
    let mut rest = relative;
    while let Some((_, tail)) = rest.split_once('/') {
        rest = tail;
        if !tail.contains('/') {
            break;
        }
        if git_answer(&["ls-files", "--error-unmatch", "--", tail], repo_root)
            .await
            .or_unknown(false)
        {
            let prefix = &relative[..relative.len() - tail.len()];
            if prefix_holds_a_copy(repo_root, prefix, tail).await {
                return Some(tail.to_string());
            }
        }
    }
    None
}

async fn prefix_holds_a_copy(repo_root: &Path, prefix: &str, tail: &str) -> bool {
    let Some(dir) = tail.rsplit_once('/').map(|(d, _)| d) else {
        return false;
    };
    let Ok(output) =
        crate::engine::git_ops::git_cmd(&["ls-files", "-z", "--", dir], repo_root).await
    else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|p| !p.is_empty() && *p != tail)
        .take(50)
        .any(|sibling| repo_root.join(format!("{prefix}{sibling}")).exists())
}

pub(crate) fn stale_copy_refusal(requested: &str, live: &str) -> String {
    format!(
        "'{requested}' is a dead copy: git ignores it, and '{live}' is the live file. \
         Read that instead. A gitignored duplicate is build staging or an abandoned \
         worktree, frozen at whatever commit produced it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn git(root: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?} failed");
    }

    fn init_repo(root: &Path) {
        git(root, &["init", "-q"]);
        git(root, &["config", "user.email", "t@example.com"]);
        git(root, &["config", "user.name", "T"]);
    }

    #[test]
    fn resolves_an_ordinary_relative_path() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "src/main.rs", "fn main() {}");

        let got = resolve_in_repo(repo.path(), "src/main.rs").unwrap();
        assert_eq!(got.read_to_string().unwrap(), "fn main() {}");
    }

    #[test]
    fn strips_a_leading_dot_slash() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "README.md", "hi");

        let got = resolve_in_repo(repo.path(), "./README.md").unwrap();
        assert_eq!(got.read_to_string().unwrap(), "hi");
    }

    #[test]
    fn refuses_a_parent_escape_and_an_absolute_path() {
        let repo = tempfile::tempdir().unwrap();

        for bad in ["../secret", "a/../../secret", "/etc/passwd"] {
            let err = resolve_in_repo(repo.path(), bad).unwrap_err();
            assert!(
                err.contains("relative to the repository root"),
                "{bad} gave: {err}"
            );
        }
    }

    #[test]
    fn refuses_a_symlink_that_escapes_the_repository() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "private").unwrap();

        let repo = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            repo.path().join("escape.txt"),
        )
        .unwrap();

        let err = resolve_in_repo(repo.path(), "escape.txt").unwrap_err();
        assert!(err.contains("symlink"), "got: {err}");
    }

    #[test]
    fn allows_a_symlink_that_stays_inside_the_repository() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "src/real.rs", "inside");
        std::os::unix::fs::symlink(repo.path().join("src/real.rs"), repo.path().join("link.rs"))
            .unwrap();

        let got = resolve_in_repo(repo.path(), "link.rs").unwrap();
        assert_eq!(got.read_to_string().unwrap(), "inside");
    }

    #[test]
    fn a_path_inside_git_is_refused_and_the_files_beside_it_are_not() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), ".git/config", "[core]");
        std::os::unix::fs::symlink(".git", repo.path().join("linked")).unwrap();

        for bad in [
            ".git",
            ".git/config",
            "./.git/hooks/post-checkout",
            ".GIT/config",
            ".g\u{200c}it/config",
            "vendor/lib/.git/config",
            "linked/config",
        ] {
            let err = resolve_in_repo(repo.path(), bad).unwrap_err();
            assert!(err.contains("Use git commands"), "{bad} gave: {err}");
        }
        for good in [".gitignore", ".gitattributes", ".github/workflows/ci.yml"] {
            assert!(resolve_in_repo(repo.path(), good).is_ok(), "{good}");
        }
    }

    #[test]
    fn a_repository_that_lies_inside_a_git_folder_still_serves_its_files() {
        let outer = tempfile::tempdir().unwrap();
        let repo = outer.path().join(".git/modules/checkout");
        write(&repo, "src/main.rs", "fn main() {}");

        assert!(resolve_in_repo(&repo, "src/main.rs").is_ok());
        assert!(resolve_in_repo(&repo, ".git/config").is_err());
    }

    #[test]
    fn a_missing_path_is_not_a_security_error() {
        let repo = tempfile::tempdir().unwrap();
        let got = resolve_in_repo(repo.path(), "src/nope.rs").unwrap();
        assert!(!got.real().exists());
    }

    #[tokio::test]
    async fn entries_skip_gitignored_trees_and_include_untracked_files() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), ".gitignore", "target/\n");
        write(repo.path(), "src/main.rs", "fn main() {}");
        write(repo.path(), "target/debug/huge.bin", "build output");
        git(repo.path(), &["add", "."]);
        write(repo.path(), "src/fresh.rs", "brand new");

        let rels: Vec<String> = repo_scope(repo.path())
            .await
            .unwrap()
            .files
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();

        assert!(rels.contains(&"src/main.rs".to_string()), "{rels:?}");
        assert!(rels.contains(&"src/fresh.rs".to_string()), "{rels:?}");
        assert!(
            !rels.iter().any(|r| r.starts_with("target/")),
            "gitignored build output leaked into the walk: {rels:?}"
        );
    }

    #[tokio::test]
    async fn entries_drop_a_symlink_that_escapes_the_repository() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "private").unwrap();

        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "real.rs", "inside");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            repo.path().join("escape.txt"),
        )
        .unwrap();
        git(repo.path(), &["add", "-A"]);

        let entries = repo_scope(repo.path()).await.unwrap().files;
        let rels: Vec<&str> = entries.iter().map(|(rel, _)| rel.as_str()).collect();

        assert!(rels.contains(&"real.rs"), "{rels:?}");
        assert!(
            !rels.contains(&"escape.txt"),
            "a symlink out of the repo reached the walk: {rels:?}"
        );
        for (_, abs) in &entries {
            assert!(
                !std::fs::read_to_string(abs)
                    .unwrap_or_default()
                    .contains("private"),
                "outside content is reachable through an entry"
            );
        }
    }

    async fn skipped_in(repo: &Path) -> Vec<String> {
        let access = crate::core::agent_sandbox::FileAccessCheck::for_workspace(repo);
        let files = repo_scope(repo).await.unwrap().readable(&access);
        let mut skipped = files.private_files();
        files.add_left_out(None, &mut skipped);
        skipped.named.into_iter().filter_map(|s| s.path).collect()
    }

    #[tokio::test]
    async fn a_tracked_file_turned_into_a_folder_is_searched_not_skipped() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "src/widget", "old");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);
        std::fs::remove_file(repo.path().join("src/widget")).unwrap();
        write(repo.path(), "src/widget/index.rs", "new");
        let nested = repo.path().join("vendor/lib");
        write(&nested, "lib.rs", "nested");
        init_repo(&nested);
        write(
            repo.path(),
            "copied/sub/file.rs",
            "a submodule's folder holding plain files",
        );
        let gitlink = "160000,0123456789012345678901234567890123456789,copied/sub";
        git(
            repo.path(),
            &["update-index", "--add", "--cacheinfo", gitlink],
        );
        write(repo.path(), "gone.rs", "replaced by an empty folder");
        git(repo.path(), &["add", "gone.rs"]);
        std::fs::remove_file(repo.path().join("gone.rs")).unwrap();
        std::fs::create_dir(repo.path().join("gone.rs")).unwrap();

        assert_eq!(skipped_in(repo.path()).await, ["copied/sub", "vendor/lib"]);
        let scope = repo_scope(repo.path()).await.unwrap();
        let rels: Vec<&str> = scope.files.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(rels, ["src/widget/index.rs"]);
    }

    #[tokio::test]
    async fn a_conflicted_file_counts_once() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "a.txt", "base");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "base"]);
        git(repo.path(), &["checkout", "-qb", "side"]);
        write(repo.path(), "a.txt", "side");
        git(repo.path(), &["commit", "-qam", "side"]);
        git(repo.path(), &["checkout", "-q", "-"]);
        write(repo.path(), "a.txt", "main");
        git(repo.path(), &["commit", "-qam", "main"]);
        let merged = std::process::Command::new("git")
            .args(["merge", "-q", "side"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(!merged.status.success(), "the merge must conflict");

        let scope = repo_scope(repo.path()).await.unwrap();
        let rels: Vec<&str> = scope.files.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(rels, ["a.txt"]);
    }

    #[tokio::test]
    async fn an_untracked_name_shaped_like_a_staged_record_is_a_plain_file() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "H 160000 abc 0\tevil", "untracked");

        let scope = repo_scope(repo.path()).await.unwrap();
        let rels: Vec<&str> = scope.files.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(rels, ["H 160000 abc 0\tevil"]);
        assert!(skipped_in(repo.path()).await.is_empty());
    }

    #[test]
    fn a_folder_git_could_not_open_is_read_from_its_warning() {
        let warnings = "warning: could not open directory 'a/it's: x/': Permission denied\n\
                        warning: something else\n";
        let folders: Vec<_> = folders_git_could_not_open(warnings).collect();
        assert_eq!(folders, ["a/it's: x"]);
    }

    #[tokio::test]
    async fn entries_drop_an_internal_symlink_but_keep_its_target() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "src/real.rs", "inside");
        std::os::unix::fs::symlink(repo.path().join("src/real.rs"), repo.path().join("link.rs"))
            .unwrap();
        git(repo.path(), &["add", "-A"]);

        let rels: Vec<String> = repo_scope(repo.path())
            .await
            .unwrap()
            .files
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();

        assert_eq!(rels, vec!["src/real.rs".to_string()]);
    }

    #[tokio::test]
    async fn entries_drop_a_tracked_file_deleted_from_the_working_tree() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "keep.rs", "keep");
        write(repo.path(), "gone.rs", "gone");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);
        std::fs::remove_file(repo.path().join("gone.rs")).unwrap();

        let rels: Vec<String> = repo_scope(repo.path())
            .await
            .unwrap()
            .files
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();

        assert_eq!(rels, vec!["keep.rs".to_string()]);
    }

    #[tokio::test]
    async fn a_gitignored_duplicate_names_the_live_file() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "system-knowhow/recipe.md", "live");
        write(repo.path(), "system-knowhow/other.md", "live sibling");
        write(repo.path(), ".gitignore", "staging/\n");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);
        write(
            repo.path(),
            "staging/system-knowhow/recipe.md",
            "five weeks old",
        );
        write(repo.path(), "staging/system-knowhow/other.md", "also stale");

        let live = shadowed_tracked_path(repo.path(), "staging/system-knowhow/recipe.md").await;
        assert_eq!(live.as_deref(), Some("system-knowhow/recipe.md"));
    }

    #[tokio::test]
    async fn a_suffix_that_shares_no_directory_is_allowed() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "src/index.ts", "ours");
        write(repo.path(), "src/helper.ts", "ours too");
        write(repo.path(), ".gitignore", "node_modules/\n");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);
        write(repo.path(), "node_modules/dep/src/index.ts", "theirs");

        assert!(
            shadowed_tracked_path(repo.path(), "node_modules/dep/src/index.ts")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_ignored_file_that_shadows_nothing_is_allowed() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "src/main.rs", "fn main() {}");
        write(repo.path(), ".gitignore", "staging/\n");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);
        write(repo.path(), "staging/lucidos-engine", "a binary");

        assert!(shadowed_tracked_path(repo.path(), "staging/lucidos-engine")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn the_tracked_file_itself_is_allowed() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "system-knowhow/recipe.md", "live");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);

        assert!(
            shadowed_tracked_path(repo.path(), "system-knowhow/recipe.md")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_brand_new_untracked_file_is_allowed() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "seed.txt", "x");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);
        write(repo.path(), "notes.md", "fresh");

        assert!(shadowed_tracked_path(repo.path(), "notes.md")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn a_bare_basename_match_is_not_enough() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        write(repo.path(), "README.md", "the real one");
        write(repo.path(), ".gitignore", "staging/\n");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "init"]);
        write(
            repo.path(),
            "staging/postgres/README.md",
            "shipped with postgres",
        );

        assert!(
            shadowed_tracked_path(repo.path(), "staging/postgres/README.md")
                .await
                .is_none()
        );
    }

    #[test]
    fn the_refusal_names_where_to_read_instead() {
        let msg = stale_copy_refusal("staging/a/recipe.md", "a/recipe.md");
        assert!(msg.contains("staging/a/recipe.md"));
        assert!(msg.contains("'a/recipe.md' is the live file"));
    }
}
