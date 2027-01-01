use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use git2::Repository;
use lucidos_store::core::contained_path::pin_contained;
use lucidos_store::core::keep_before_change::{NotKept, UpcomingChange};
use lucidos_store::core::pinned_path::swap_hook;
use lucidos_store::core::repository_lock::lock_workspace_repo;
use lucidos_store::core::user_dir::{
    commit_change, ensure_git_init, keep_before_change, remove_and_commit, USER_DIR_GITIGNORE,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const NOTE: &str = "knowhow/note.md";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args([
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {errors}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn put(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// The repository formats a user can have. libgit2 opens only the first.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Format {
    Usual,
    Sha256,
    Reftable,
}

const FORMATS: [Format; 3] = [Format::Usual, Format::Sha256, Format::Reftable];

/// A shared folder with one committed note.
fn shared(format: Format) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), ".gitignore", USER_DIR_GITIGNORE);
    put(dir.path(), NOTE, "first");
    let init: &[&str] = match format {
        Format::Usual => &["init", "-q"],
        Format::Sha256 => &["init", "-q", "--object-format=sha256"],
        Format::Reftable => &["init", "-q", "--ref-format=reftable"],
    };
    git(dir.path(), init);
    let opened = Repository::open(dir.path()).is_ok();
    assert_eq!(opened, format == Format::Usual, "{format:?}");
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-qm", "start"]);
    dir
}

/// Replace a shared file the way a file tool does.
async fn replace(root: &Path, path: &str, text: &str) -> Result<NotKept, BoxError> {
    let held = lock_workspace_repo().await;
    let (folder, name) = path.split_once('/').unwrap();
    let target = pin_contained(&root.join(folder), name).unwrap();
    let kept = keep_before_change(root, &held, &target, UpcomingChange::Replace).await?;
    target.write(text)?;
    commit_change(root, &held, &target, "write it").await?;
    Ok(kept.into_not_kept())
}

async fn delete(root: &Path, path: &str) -> Result<NotKept, BoxError> {
    let held = lock_workspace_repo().await;
    remove_and_commit(root, &held, path, "delete it").await
}

fn at(root: &Path, revision: &str) -> String {
    git(root, &["show", &format!("{revision}:{NOTE}")])
}

#[tokio::test]
async fn old_and_new_text_are_in_history_in_every_format() {
    for format in FORMATS {
        let dir = shared(format);
        git(dir.path(), &["config", "user.name", "Owner"]);
        git(dir.path(), &["config", "user.email", "owner@example.com"]);
        put(dir.path(), NOTE, "edit");

        assert!(replace(dir.path(), NOTE, "new").await.unwrap().is_empty());

        assert_eq!(at(dir.path(), "HEAD"), "new", "{format:?}");
        assert_eq!(at(dir.path(), "HEAD~1"), "edit", "{format:?}");
        let author = git(dir.path(), &["log", "-1", "--format=%an"]);
        let expected = match format {
            Format::Usual => "Owner\n",
            Format::Sha256 | Format::Reftable => "Lucidos\n",
        };
        assert_eq!(author, expected, "{format:?}");

        put(dir.path(), NOTE, "last edit");
        assert!(delete(dir.path(), NOTE).await.unwrap().is_empty());

        assert_eq!(at(dir.path(), "HEAD~1"), "last edit", "{format:?}");
        let tracked = git(dir.path(), &["ls-tree", "-r", "--name-only", "HEAD"]);
        assert_eq!(tracked, ".gitignore\n", "{format:?}");
        assert_eq!(
            git(dir.path(), &["status", "--porcelain"]),
            "",
            "{format:?}"
        );
    }
}

#[tokio::test]
async fn a_committed_file_adds_one_commit() {
    for format in FORMATS {
        let dir = shared(format);
        replace(dir.path(), NOTE, "new").await.unwrap();
        let count = git(dir.path(), &["rev-list", "--count", "HEAD"]);
        assert_eq!(count, "2\n", "{format:?}");
    }
}

/// Another engine can take the lock between staging a removal and committing it.
#[tokio::test]
async fn a_removal_that_is_already_staged_is_still_committed() {
    for format in FORMATS {
        let dir = shared(format);
        let held = lock_workspace_repo().await;
        let target = pin_contained(&dir.path().join("knowhow"), "note.md").unwrap();
        git(dir.path(), &["rm", "-q", "--", NOTE]);

        commit_change(dir.path(), &held, &target, "delete it")
            .await
            .unwrap();

        let tracked = git(dir.path(), &["ls-tree", "-r", "--name-only", "HEAD"]);
        assert_eq!(tracked, ".gitignore\n", "{format:?}");
    }
}

#[tokio::test]
async fn a_file_and_a_folder_can_take_each_others_name() {
    const FILE: &str = "knowhow/cooking";
    const INSIDE: &str = "knowhow/cooking/pasta.md";
    for format in FORMATS {
        for (before, after) in [(FILE, INSIDE), (INSIDE, FILE)] {
            let dir = shared(format);
            let root = dir.path();
            put(root, before, "old");
            git(root, &["add", "."]);
            git(root, &["commit", "-qm", "before"]);
            fs::rename(root.join(FILE), root.join("aside")).unwrap();
            put(root, after, "edit");

            assert!(replace(root, after, "new").await.unwrap().is_empty());

            let shown = |revision: &str| git(root, &["show", &format!("{revision}:{after}")]);
            assert_eq!(shown("HEAD"), "new", "{format:?} {after}");
            assert_eq!(shown("HEAD~1"), "edit", "{format:?} {after}");
        }
    }
}

#[tokio::test]
async fn what_the_user_staged_stays_staged() {
    for format in FORMATS {
        let dir = shared(format);
        put(dir.path(), "knowhow/staged.md", "staged");
        git(dir.path(), &["add", "knowhow/staged.md"]);
        put(dir.path(), NOTE, "edit");

        replace(dir.path(), NOTE, "new").await.unwrap();
        delete(dir.path(), NOTE).await.unwrap();

        let status = git(dir.path(), &["status", "--porcelain"]);
        assert_eq!(status, "A  knowhow/staged.md\n", "{format:?}");
    }
}

#[tokio::test]
async fn an_unfinished_merge_refuses_the_change_and_stays_as_it_was() {
    for format in FORMATS {
        let dir = shared(format);
        let root = dir.path();
        put(root, "knowhow/other.md", "base");
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["checkout", "-qb", "side"]);
        put(root, "knowhow/other.md", "theirs");
        git(root, &["commit", "-qam", "theirs"]);
        git(root, &["checkout", "-q", "-"]);
        put(root, "knowhow/other.md", "ours");
        git(root, &["commit", "-qam", "ours"]);
        let merge = Command::new("git")
            .args(["merge", "-q", "side"])
            .current_dir(root)
            .output();
        assert!(!merge.unwrap().status.success());
        put(root, NOTE, "edit");
        let before = git(root, &["status", "--porcelain"]);
        assert!(before.contains("UU "), "{before}");

        let write = replace(root, NOTE, "new").await.unwrap_err().to_string();
        let gone = delete(root, NOTE).await.unwrap_err().to_string();

        assert!(
            write.starts_with("Nothing was written"),
            "{format:?}: {write}"
        );
        assert!(
            gone.starts_with("Nothing was deleted"),
            "{format:?}: {gone}"
        );
        assert!(write.contains("in progress"), "{format:?}: {write}");
        assert_eq!(fs::read_to_string(root.join(NOTE)).unwrap(), "edit");
        assert_eq!(git(root, &["status", "--porcelain"]), before);
        git(root, &["rev-parse", "--verify", "MERGE_HEAD"]);
    }
}

#[tokio::test]
async fn an_ignored_file_is_replaced_and_reported() {
    for format in FORMATS {
        let dir = shared(format);
        put(dir.path(), "knowhow/.gitignore", "*.secret\n");
        put(dir.path(), "knowhow/a.secret", "hidden");

        let not_kept = replace(dir.path(), "knowhow/a.secret", "new").await;

        let note = not_kept.unwrap().note().unwrap();
        assert!(note.contains("a.secret"), "{format:?}: {note}");
        let tracked = git(dir.path(), &["ls-files"]);
        assert!(!tracked.contains("a.secret"), "{format:?}");
    }
}

#[tokio::test]
async fn a_linked_knowhow_folder_is_written_and_never_committed() {
    for format in FORMATS {
        let dir = shared(format);
        let elsewhere = tempfile::tempdir().unwrap();
        put(elsewhere.path(), "note.md", "theirs");
        fs::remove_dir_all(dir.path().join("knowhow")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("knowhow")).unwrap();
        let head = git(dir.path(), &["rev-parse", "HEAD"]);

        let not_kept = replace(dir.path(), NOTE, "new").await.unwrap();

        assert!(!not_kept.is_empty(), "{format:?}");
        let now = fs::read_to_string(elsewhere.path().join("note.md")).unwrap();
        assert_eq!(now, "new");
        assert_eq!(git(dir.path(), &["rev-parse", "HEAD"]), head);
    }
}

#[tokio::test]
async fn the_users_signing_and_hooks_never_stop_a_commit() {
    use std::os::unix::fs::PermissionsExt;
    for format in FORMATS {
        let dir = shared(format);
        let hooks = tempfile::tempdir().unwrap();
        for hook in [
            "pre-commit",
            "commit-msg",
            "prepare-commit-msg",
            "post-commit",
        ] {
            put(hooks.path(), hook, "#!/bin/sh\nexit 1\n");
            let runs = fs::Permissions::from_mode(0o755);
            fs::set_permissions(hooks.path().join(hook), runs).unwrap();
        }
        let hooks = hooks.path().to_str().unwrap();
        git(dir.path(), &["config", "core.hooksPath", hooks]);
        git(dir.path(), &["config", "commit.gpgsign", "true"]);
        git(dir.path(), &["config", "gpg.program", "/bin/false"]);
        put(dir.path(), NOTE, "edit");

        replace(dir.path(), NOTE, "new").await.unwrap();

        assert_eq!(at(dir.path(), "HEAD~1"), "edit", "{format:?}");
    }
}

#[tokio::test]
async fn a_damaged_repository_refuses_and_never_reaches_a_parent_one() {
    let parent = tempfile::tempdir().unwrap();
    git(parent.path(), &["init", "-q"]);
    put(parent.path(), "readme.md", "theirs");
    git(parent.path(), &["add", "."]);
    git(parent.path(), &["commit", "-qm", "theirs"]);
    let root = parent.path().join(".lucidos");
    put(&root, NOTE, "edit");
    put(&root, ".git/config", "[core]\n");

    let refused = replace(&root, NOTE, "new").await.unwrap_err().to_string();

    assert!(refused.starts_with("Nothing was written"), "{refused}");
    assert_eq!(fs::read_to_string(root.join(NOTE)).unwrap(), "edit");
    let count = git(parent.path(), &["rev-list", "--count", "HEAD"]);
    assert_eq!(count, "1\n");
    assert_eq!(git(parent.path(), &["ls-files"]), "readme.md\n");
}

#[tokio::test]
async fn a_lock_released_in_time_only_delays_the_change() {
    for format in FORMATS {
        let dir = shared(format);
        put(dir.path(), NOTE, "edit");
        let lock = dir.path().join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            fs::remove_file(lock).unwrap();
        });

        replace(dir.path(), NOTE, "new").await.unwrap();

        release.join().unwrap();
        assert_eq!(at(dir.path(), "HEAD~1"), "edit", "{format:?}");
    }
}

#[tokio::test]
async fn a_lock_that_stays_refuses_the_change() {
    for format in FORMATS {
        let dir = shared(format);
        put(dir.path(), NOTE, "edit");
        fs::write(dir.path().join(".git/index.lock"), "").unwrap();

        let refused = replace(dir.path(), NOTE, "new").await.unwrap_err();

        assert!(refused.to_string().starts_with("Nothing was written"));
        assert_eq!(fs::read_to_string(dir.path().join(NOTE)).unwrap(), "edit");
    }
}

const NO_GIT_CHILD: &str = "LUCIDOS_TEST_SHA256_WITHOUT_GIT";

#[tokio::test]
async fn a_repository_that_needs_the_git_program_refuses_without_it() {
    if let Some(root) = std::env::var_os(NO_GIT_CHILD) {
        let root = PathBuf::from(root);
        let refused = replace(&root, NOTE, "new").await.unwrap_err().to_string();
        assert!(refused.contains("Install Git"), "{refused}");
        assert_eq!(fs::read_to_string(root.join(NOTE)).unwrap(), "edit");
        return;
    }
    let dir = shared(Format::Sha256);
    put(dir.path(), NOTE, "edit");
    let no_programs = tempfile::tempdir().unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg("a_repository_that_needs_the_git_program_refuses_without_it")
        .env(NO_GIT_CHILD, dir.path())
        .env("PATH", no_programs.path())
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&child.stdout);
    let errors = String::from_utf8_lossy(&child.stderr);
    assert!(report.contains("1 passed"), "{report}\n{errors}");
}

#[test]
fn a_new_repository_never_holds_files_outside_knowhow() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), NOTE, "Content.");
    put(dir.path(), "local-token", "secret-token-bytes");

    ensure_git_init(dir.path());
    ensure_git_init(dir.path());

    assert!(!dir.path().join(".git/hooks/pre-commit.sample").exists());
    assert_eq!(
        git(dir.path(), &["ls-files"]),
        ".gitignore\nknowhow/note.md\n"
    );
    assert_eq!(at(dir.path(), "HEAD"), "Content.");
    let secret = git(dir.path(), &["hash-object", "local-token"]);
    let found = Command::new("git")
        .args(["cat-file", "-e", secret.trim()])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!found.status.success(), "no object holds the token");
    let mode = fs::metadata(dir.path().join(".git")).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o700);
}

#[test]
fn a_new_repository_keeps_the_ignore_file_the_user_wrote() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), ".gitignore", "/*\n!/knowhow/\n*.draft\n");
    ensure_git_init(dir.path());
    let ignore = fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert_eq!(ignore, "/*\n!/knowhow/\n*.draft\n");
}

#[test]
fn an_existing_repository_becomes_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let git_dir = dir.path().join(".git");
    fs::create_dir_all(&git_dir).unwrap();
    fs::set_permissions(&git_dir, fs::Permissions::from_mode(0o755)).unwrap();

    ensure_git_init(dir.path());

    let mode = fs::metadata(&git_dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[tokio::test]
async fn deleting_a_missing_file_fails() {
    let dir = shared(Format::Usual);
    assert!(delete(dir.path(), "knowhow/absent.md").await.is_err());
}

#[tokio::test]
async fn a_name_with_pattern_characters_means_only_itself() {
    for format in FORMATS {
        let dir = shared(format);
        put(dir.path(), "knowhow/*.md", "edit");
        put(dir.path(), "knowhow/other.md", "not mine");

        replace(dir.path(), "knowhow/*.md", "new").await.unwrap();

        let tracked = git(dir.path(), &["ls-files", "knowhow"]);
        assert_eq!(tracked, "knowhow/*.md\nknowhow/note.md\n", "{format:?}");
    }
}

/// Every way a repository or `~/.gitconfig` names a program that `add` or
/// `commit` starts.
#[tokio::test]
async fn a_commit_starts_no_program_the_repository_names() {
    use std::os::unix::fs::PermissionsExt;
    let dir = shared(Format::Usual);
    let tools = tempfile::tempdir().unwrap();
    let ran = tools.path().join("ran");
    let program = tools.path().join("planted.sh");
    let script = format!("#!/bin/sh\necho \"$0 $1\" >> '{}'\ncat\n", ran.display());
    for file in [&program, &dir.path().join(".git/hooks/pre-commit")] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, &script).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for (name, word) in [
        ("core.fsmonitor", "fsmonitor"),
        ("filter.planted.clean", "filter"),
        ("gpg.program", "gpg"),
    ] {
        let value = format!("{} {word}", program.display());
        git(dir.path(), &["config", name, &value]);
    }
    git(dir.path(), &["config", "commit.gpgsign", "true"]);
    put(
        dir.path(),
        "knowhow/.gitattributes",
        "*.md filter=planted\n",
    );
    put(dir.path(), NOTE, "edit");
    let _ = fs::remove_file(&ran);

    replace(dir.path(), NOTE, "new").await.unwrap();

    let ran = fs::read_to_string(&ran).unwrap_or_default();
    assert_eq!(ran, "", "a planted program ran");
    assert_eq!(at(dir.path(), "HEAD~1"), "edit");
    assert_eq!(at(dir.path(), "HEAD"), "new");
}

#[tokio::test]
async fn a_repository_whose_files_lie_elsewhere_refuses_the_change() {
    let dir = shared(Format::Usual);
    let elsewhere = tempfile::tempdir().unwrap();
    put(elsewhere.path(), NOTE, "theirs");
    put(dir.path(), NOTE, "edit");
    let before = git(dir.path(), &["rev-parse", "HEAD"]);
    let other = elsewhere.path().to_str().unwrap();
    git(dir.path(), &["config", "core.worktree", other]);

    let refused = replace(dir.path(), NOTE, "new").await.unwrap_err();

    assert!(refused.to_string().contains("another folder"), "{refused}");
    assert_eq!(fs::read_to_string(dir.path().join(NOTE)).unwrap(), "edit");
    assert_eq!(git(dir.path(), &["rev-parse", "HEAD"]), before);
}

#[tokio::test]
async fn a_folder_swapped_for_a_link_is_never_committed_through() {
    let dir = shared(Format::Usual);
    let root = dir.path().canonicalize().unwrap();
    put(&root, "private/a.md", "private bytes");
    put(&root, "knowhow/sub/a.md", "edit");
    let before = git(&root, &["rev-parse", "HEAD"]);
    let sub = root.join("knowhow/sub");
    swap_hook::before_next_use(&sub.join("a.md"), move || {
        fs::remove_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink("../private", &sub).unwrap();
    });

    replace(&root, "knowhow/sub/a.md", "new").await.unwrap_err();

    assert_eq!(git(&root, &["rev-parse", "HEAD"]), before);
    let private = root.join("private/a.md");
    assert_eq!(fs::read_to_string(private).unwrap(), "private bytes");
    let blob = git(&root, &["hash-object", "private/a.md"]);
    let stored = Command::new("git")
        .args(["cat-file", "-e", blob.trim()])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!stored.status.success(), "the private bytes were stored");
}
