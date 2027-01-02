use super::*;
use crate::test_support::{commit_count, git_history};
use std::time::Duration;

const EDIT: &str = "an edit nobody committed";
const NOTE: &str = "data/artifacts/note.md";
const SHORT: Duration = Duration::from_millis(200);

struct Fixture {
    dir: tempfile::TempDir,
    manager: ArtifactManager,
    locks: &'static MainLocks,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
        let fixture = Self {
            dir,
            manager,
            locks: MainLocks::private_for_test(),
        };
        fixture.put(NOTE, "committed");
        fixture.manager.commit_all_dirty("seed").await.unwrap();
        fixture
    }

    fn put(&self, path: &str, text: &str) {
        let file = self.dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_in(self.dir.path(), args)
    }

    fn git_in(&self, folder: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(folder)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn history(&self, path: &str) -> Vec<String> {
        git_history(self.dir.path(), path)
    }

    async fn keep(&self) -> EditsBeforeCommand {
        self.manager
            .keep_before_command_within(self.locks, SHORT)
            .await
    }

    /// Whether a run that cannot take the lock still reports nothing to save.
    async fn sees_nothing_to_save(&self) -> bool {
        let _held = self.locks.lock_repo().await;
        self.keep().await == EditsBeforeCommand::InHistory
    }
}

#[tokio::test]
async fn an_edit_a_new_file_and_a_delete_are_in_history_before_a_command() {
    let f = Fixture::new().await;
    f.put("data/knowhow/gone.md", "x");
    f.manager.commit_all_dirty("seed").await.unwrap();
    fs::remove_file(f.dir.path().join("data/knowhow/gone.md")).unwrap();
    f.put(NOTE, EDIT);
    f.put("data/apps/demo/new.html", EDIT);
    let before = commit_count(f.dir.path());

    assert_eq!(f.keep().await, EditsBeforeCommand::InHistory);

    assert_eq!(commit_count(f.dir.path()), before + 1);
    for path in [NOTE, "data/apps/demo/new.html"] {
        assert!(f.history(path).contains(&EDIT.to_string()), "{path}");
    }
    assert_eq!(f.git(&["status", "--porcelain", "data"]), "");
    assert_eq!(f.keep().await, EditsBeforeCommand::InHistory);
    assert_eq!(commit_count(f.dir.path()), before + 1);
}

#[tokio::test]
async fn a_held_lock_delays_the_command_only_when_an_edit_waits() {
    let f = Fixture::new().await;
    assert!(f.sees_nothing_to_save().await);

    f.put(NOTE, EDIT);
    let before = commit_count(f.dir.path());
    let held = f.locks.lock_repo().await;
    let kept = tokio::time::timeout(Duration::from_secs(30), f.keep())
        .await
        .expect("the wait for the lock must end");
    drop(held);

    assert!(kept.note().is_some());
    assert_eq!(commit_count(f.dir.path()), before);
}

#[tokio::test]
async fn an_ignored_file_is_not_committed_before_a_command() {
    let f = Fixture::new().await;
    f.put("data/.gitignore", "*.secret\n");
    f.manager.commit_all_dirty("ignore").await.unwrap();
    f.put("data/artifacts/a.secret", EDIT);
    f.put("data/.env", "TOKEN=x");

    assert!(f.sees_nothing_to_save().await);
    f.put(NOTE, EDIT);
    assert_eq!(f.keep().await, EditsBeforeCommand::InHistory);

    assert!(f.history("data/artifacts/a.secret").is_empty());
    assert!(f.history("data/.env").is_empty());
}

#[tokio::test]
async fn staged_entries_are_left_as_they_were() {
    let f = Fixture::new().await;
    f.put("data/artifacts/staged.md", "staged");
    f.git(&["add", "data/artifacts/staged.md"]);
    f.put(NOTE, EDIT);
    let before = f.git(&["status", "--porcelain=v2"]);

    assert_eq!(f.keep().await, EditsBeforeCommand::MaybeNotInHistory);

    assert_eq!(f.git(&["status", "--porcelain=v2"]), before);
    f.git(&["commit", "-m", "the agent's own commit"]);
    assert_eq!(f.history("data/artifacts/staged.md"), ["staged"]);
    assert!(!f.history(NOTE).contains(&EDIT.to_string()));
}

#[tokio::test]
async fn a_conflicted_merge_is_left_as_it_was() {
    let f = Fixture::new().await;
    f.git(&["checkout", "-b", "side"]);
    f.put(NOTE, "side");
    f.git(&["commit", "-am", "side"]);
    f.git(&["checkout", "main"]);
    f.put(NOTE, "main");
    f.git(&["commit", "-am", "main"]);
    f.git(&["merge", "side"]);
    let before = f.git(&["status", "--porcelain=v2"]);
    assert!(before.contains("u UU"), "{before}");

    assert_eq!(f.keep().await, EditsBeforeCommand::MaybeNotInHistory);

    assert_eq!(f.git(&["status", "--porcelain=v2"]), before);
    assert!(f.dir.path().join(".git/MERGE_HEAD").exists());
    assert!(!f.history(NOTE).iter().any(|text| text.contains("<<<<")));
}

#[tokio::test]
async fn a_commit_that_fails_leaves_nothing_staged() {
    let f = Fixture::new().await;
    f.put(NOTE, EDIT);
    let lock = f.dir.path().join(".git/refs/heads/main.lock");
    fs::write(&lock, "").unwrap();

    assert_eq!(f.keep().await, EditsBeforeCommand::MaybeNotInHistory);
    assert_eq!(f.git(&["diff", "--cached", "--name-only"]), "");

    fs::remove_file(&lock).unwrap();
    assert_eq!(f.keep().await, EditsBeforeCommand::InHistory);
    assert!(f.history(NOTE).contains(&EDIT.to_string()));
}

#[tokio::test]
async fn nested_repositories_without_a_readable_commit_do_not_stop_the_rest() {
    let f = Fixture::new().await;
    f.put("data/artifacts/empty/file.md", "x");
    let empty = f.dir.path().join("data/artifacts/empty");
    f.git_in(&empty, &["init", "-q"]);
    f.put("data/artifacts/broken/.git", "gitdir: /nowhere/at/all\n");
    f.put("data/artifacts/broken/file.md", "x");

    assert!(f.sees_nothing_to_save().await);
    f.put(NOTE, EDIT);

    assert_eq!(f.keep().await, EditsBeforeCommand::InHistory);
    assert!(f.history(NOTE).contains(&EDIT.to_string()));
}

#[tokio::test]
async fn a_nested_repository_counts_only_when_its_commit_moved() {
    let f = Fixture::new().await;
    f.put("data/artifacts/nested/file.md", "one");
    let nested = f.dir.path().join("data/artifacts/nested");
    f.git_in(&nested, &["init", "-q"]);
    f.git_in(&nested, &["add", "."]);
    f.git_in(&nested, &["commit", "-m", "first"]);
    f.manager.commit_all_dirty("track it").await.unwrap();

    f.put("data/artifacts/nested/file.md", "two");
    assert!(f.sees_nothing_to_save().await);

    f.git_in(&nested, &["commit", "-am", "second"]);
    assert!(!f.sees_nothing_to_save().await);
    assert_eq!(f.keep().await, EditsBeforeCommand::InHistory);
    let head = f.git_in(&nested, &["rev-parse", "HEAD"]);
    let tracked = f.git(&["rev-parse", "HEAD:data/artifacts/nested"]);
    assert_eq!(tracked, head);
}

#[tokio::test]
async fn a_workspace_without_commits_is_kept_too() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
    fs::remove_dir_all(dir.path().join(".git")).unwrap();
    let mut options = git2::RepositoryInitOptions::new();
    Repository::init_opts(dir.path(), options.initial_head("main")).unwrap();
    let manager = ArtifactManager {
        repo: Arc::new(Mutex::new(Repository::open(dir.path()).unwrap())),
        ..manager
    };
    fs::write(dir.path().join(NOTE), EDIT).unwrap();

    assert_eq!(
        manager
            .keep_before_command_within(MainLocks::private_for_test(), SHORT)
            .await,
        EditsBeforeCommand::InHistory
    );
    assert_eq!(git_history(dir.path(), NOTE), [EDIT]);
}

#[tokio::test]
async fn a_linked_data_folder_is_never_replaced_by_its_link() {
    let f = Fixture::new().await;
    let moved = f.dir.path().with_extension("moved");
    fs::rename(f.dir.path().join("data"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, f.dir.path().join("data")).unwrap();
    f.put(NOTE, EDIT);

    assert_eq!(f.keep().await, EditsBeforeCommand::MaybeNotInHistory);
    assert_eq!(f.history(NOTE), vec!["committed".to_string()]);
    assert_eq!(f.git(&["diff", "--cached", "--name-only"]), "");
    fs::remove_dir_all(&moved).unwrap();
}

#[tokio::test]
async fn a_data_folder_linked_after_the_first_scan_is_still_skipped() {
    let f = Fixture::new().await;
    f.put(NOTE, EDIT);
    let prepared = ArtifactManager::prepare_dirty_index(f.dir.path()).unwrap();
    let moved = f.dir.path().with_extension("relinked");
    fs::rename(f.dir.path().join("data"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, f.dir.path().join("data")).unwrap();
    let held = f.locks.lock_repo_with_timeout(SHORT).await.unwrap();

    let (kept, _held) = f
        .manager
        .commit_prepared("keep", Some(prepared), held, DirtyTarget::BeforeCommand)
        .await;

    assert!(kept.is_err());
    assert_eq!(f.history(NOTE), vec!["committed".to_string()]);
    fs::remove_dir_all(&moved).unwrap();
}

#[tokio::test]
async fn an_edit_outside_the_history_copy_is_never_called_saved() {
    let f = Fixture::new().await;
    f.put(".lucidos/history/objects", "a file where a folder belongs");
    let (copy, _reports) = crate::core::history_copy::HistoryCopy::new(f.dir.path().to_path_buf());
    f.locks.protect(copy);
    f.put(NOTE, EDIT);

    for _ in 0..2 {
        assert_eq!(f.keep().await, EditsBeforeCommand::MaybeNotInHistory);
        assert!(f.history(NOTE).contains(&EDIT.to_string()));
    }

    fs::remove_file(f.dir.path().join(".lucidos/history/objects")).unwrap();
    assert_eq!(f.keep().await, EditsBeforeCommand::InHistory);
}
