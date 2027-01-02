mod common;

use std::fs;
use std::path::Path;

use common::history::commit_count;
use git2::{Index, Repository};
use lucidos_store::core::data_access::{pin_data_removal, pin_data_write};
use lucidos_store::core::keep_before_change::{keep_before_change, NotKept, UpcomingChange};
use lucidos_store::core::repository_lock::lock_workspace_repo;
use lucidos_store::core::{commit_index, reset_index_to_head, IndexBase};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    for (path, text) in files {
        put(dir.path(), path, text);
    }
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    commit_index(&repo, "start", reset_base(&repo)).unwrap();
    dir
}

fn reset_base(repo: &Repository) -> IndexBase {
    let mut scratch = Index::new().unwrap();
    reset_index_to_head(repo, &mut scratch).unwrap()
}

fn put(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn at_head(root: &Path, path: &str) -> Option<String> {
    let repo = Repository::open(root).unwrap();
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    let entry = tree.get_path(Path::new(path)).ok()?;
    let blob = repo.find_blob(entry.id()).ok()?;
    Some(String::from_utf8(blob.content().to_vec()).unwrap())
}

async fn before_write(root: &Path, paths: &[&str]) -> Result<NotKept, BoxError> {
    let held = lock_workspace_repo().await;
    let targets: Vec<_> = paths
        .iter()
        .map(|path| pin_data_write(root, path).unwrap())
        .collect();
    let kept = keep_before_change(root, &held, &targets, UpcomingChange::Replace).await?;
    Ok(kept.into_not_kept())
}

async fn before_delete(root: &Path, path: &str) -> Result<NotKept, BoxError> {
    let held = lock_workspace_repo().await;
    let target = pin_data_removal(root, path).unwrap();
    let kept = keep_before_change(root, &held, &[target], UpcomingChange::Delete).await?;
    Ok(kept.into_not_kept())
}

#[tokio::test]
async fn a_batch_is_one_commit_and_a_clean_batch_is_none() {
    let ws = workspace(&[("data/artifacts/a.txt", "a"), ("data/artifacts/b.txt", "b")]);
    let paths = ["artifacts/a.txt", "artifacts/b.txt", "artifacts/none.txt"];
    assert!(before_write(ws.path(), &paths).await.unwrap().is_empty());
    assert_eq!(commit_count(ws.path()), 1);

    put(ws.path(), "data/artifacts/a.txt", "edit a");
    put(ws.path(), "data/artifacts/b.txt", "edit b");
    assert!(before_write(ws.path(), &paths).await.unwrap().is_empty());

    assert_eq!(commit_count(ws.path()), 2);
    let kept = ["a.txt", "b.txt"].map(|f| at_head(ws.path(), &format!("data/artifacts/{f}")));
    assert_eq!(kept, [Some("edit a".into()), Some("edit b".into())]);
}

#[tokio::test]
async fn a_folder_reports_what_git_cannot_keep() {
    let ws = workspace(&[
        ("data/.gitignore", "*.secret\nbuild/\n"),
        ("data/apps/demo/index.html", "page"),
    ]);
    let demo = ws.path().join("data/apps/demo");
    put(&demo, "index.html", "edit");
    put(&demo, "key.secret", "hidden");
    put(&demo, "build/out.js", "built");
    put(&demo, "clone/readme.md", "theirs");
    Repository::init(demo.join("clone")).unwrap();

    let not_kept = before_delete(ws.path(), "apps/demo").await.unwrap();

    assert_eq!(
        not_kept.note().unwrap(),
        "No copy of the old version was kept: Git ignores `data/apps/demo/build`, \
         a separate Git repository holds `data/apps/demo/clone`, \
         Git ignores `data/apps/demo/key.secret`."
    );
    let edit = at_head(ws.path(), "data/apps/demo/index.html");
    assert_eq!(edit.as_deref(), Some("edit"));
    for lost in ["key.secret", "build/out.js", "clone/readme.md"] {
        assert_eq!(at_head(ws.path(), &format!("data/apps/demo/{lost}")), None);
    }
}

#[tokio::test]
async fn tracked_files_inside_a_nested_repository_are_kept() {
    let ws = workspace(&[("data/apps/demo/index.html", "page")]);
    let demo = ws.path().join("data/apps/demo");
    Repository::init(&demo).unwrap();
    put(&demo, "index.html", "edit");
    put(&demo, "new.js", "theirs");

    let not_kept = before_delete(ws.path(), "apps/demo").await.unwrap();

    assert_eq!(
        not_kept.note().unwrap(),
        "No copy of the old version was kept: a separate Git repository holds `data/apps/demo`."
    );
    let edit = at_head(ws.path(), "data/apps/demo/index.html");
    assert_eq!(edit.as_deref(), Some("edit"));
    assert_eq!(at_head(ws.path(), "data/apps/demo/new.js"), None);
}

#[tokio::test]
async fn an_ignored_file_that_git_tracks_is_kept() {
    let ws = workspace(&[("data/artifacts/state.json", "old")]);
    put(ws.path(), "data/.gitignore", "state.json\n");
    put(ws.path(), "data/artifacts/state.json", "edit");

    let not_kept = before_write(ws.path(), &["artifacts/state.json"]).await;

    assert!(not_kept.unwrap().is_empty());
    let kept = at_head(ws.path(), "data/artifacts/state.json");
    assert_eq!(kept.as_deref(), Some("edit"));
}

#[tokio::test]
async fn a_deleted_link_is_kept_as_a_link() {
    let ws = workspace(&[("data/artifacts/a.txt", "a")]);
    let outside = tempfile::tempdir().unwrap();
    put(outside.path(), "private.txt", "outside");
    let link = ws.path().join("data/artifacts/linked");
    std::os::unix::fs::symlink(outside.path(), link).unwrap();

    before_delete(ws.path(), "artifacts/linked").await.unwrap();

    let kept = at_head(ws.path(), "data/artifacts/linked");
    assert_eq!(kept.as_deref(), outside.path().to_str());
    assert_eq!(
        at_head(ws.path(), "data/artifacts/linked/private.txt"),
        None
    );
}

#[tokio::test]
async fn a_file_that_became_a_folder_is_kept_in_its_new_form() {
    let ws = workspace(&[("data/artifacts/notes", "file")]);
    fs::remove_file(ws.path().join("data/artifacts/notes")).unwrap();
    put(ws.path(), "data/artifacts/notes/a.md", "note");

    before_delete(ws.path(), "artifacts/notes").await.unwrap();

    let kept = at_head(ws.path(), "data/artifacts/notes/a.md");
    assert_eq!(kept.as_deref(), Some("note"));
}

#[tokio::test]
async fn a_folder_that_became_a_file_is_kept_in_its_new_form() {
    let ws = workspace(&[
        ("data/artifacts/first.md", "first"),
        ("data/artifacts/notes/a.md", "note"),
    ]);
    fs::remove_dir_all(ws.path().join("data/artifacts/notes")).unwrap();
    put(ws.path(), "data/artifacts/notes", "file");

    let not_kept = before_write(ws.path(), &["artifacts/notes"]).await.unwrap();

    assert!(not_kept.is_empty());
    let kept = at_head(ws.path(), "data/artifacts/notes");
    assert_eq!(kept.as_deref(), Some("file"));
}

#[tokio::test]
async fn what_the_user_staged_stays_staged_and_uncommitted() {
    let ws = workspace(&[("data/artifacts/a.txt", "a")]);
    put(ws.path(), "data/artifacts/a.txt", "edit");
    put(ws.path(), "data/artifacts/staged.txt", "staged");
    let staged = Path::new("data/artifacts/staged.txt");
    let repo = Repository::open(ws.path()).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(staged).unwrap();
    index.write().unwrap();

    before_write(ws.path(), &["artifacts/a.txt"]).await.unwrap();

    assert_eq!(at_head(ws.path(), "data/artifacts/staged.txt"), None);
    let index = Repository::open(ws.path()).unwrap().index().unwrap();
    assert!(index.get_path(staged, 0).is_some());
    let kept = at_head(ws.path(), "data/artifacts/a.txt");
    assert_eq!(kept.as_deref(), Some("edit"));
}

#[tokio::test]
async fn a_failed_keep_commits_nothing_and_says_so() {
    let ws = workspace(&[("data/artifacts/a.txt", "a")]);
    put(ws.path(), "data/artifacts/a.txt", "edit");
    put(ws.path(), ".git/index.lock", "");

    let refused = before_write(ws.path(), &["artifacts/a.txt"]).await;

    let why = refused.unwrap_err().to_string();
    assert!(why.starts_with("Nothing was written"), "{why}");
    assert_eq!(commit_count(ws.path()), 1);
}

#[tokio::test]
async fn a_failed_keep_commit_leaves_the_index_as_it_was() {
    let ws = workspace(&[("data/artifacts/a.txt", "a")]);
    put(ws.path(), "data/artifacts/a.txt", "edit");
    let repo = Repository::open(ws.path()).unwrap();
    let branch = repo.head().unwrap().name().unwrap().to_string();
    let file = Path::new("data/artifacts/a.txt");
    let staged_before = repo.index().unwrap().get_path(file, 0).unwrap().id;
    let bytes_before = fs::read(ws.path().join(".git/index")).unwrap();
    put(ws.path(), &format!(".git/{branch}.lock"), "");

    let refused = before_write(ws.path(), &["artifacts/a.txt"]).await;

    assert!(refused.is_err());
    let index = Repository::open(ws.path()).unwrap().index().unwrap();
    assert_eq!(index.get_path(file, 0).unwrap().id, staged_before);
    assert_eq!(
        fs::read(ws.path().join(".git/index")).unwrap(),
        bytes_before
    );
}

#[tokio::test]
async fn a_failed_keep_commit_puts_back_staged_files_under_a_folder_it_replaced() {
    let ws = workspace(&[
        ("data/apps/example/index.html", "a"),
        ("data/other.txt", "o"),
    ]);
    put(ws.path(), "data/apps/example/index.html", "staged");
    let repo = Repository::open(ws.path()).unwrap();
    let inner = Path::new("data/apps/example/index.html");
    let mut index = repo.index().unwrap();
    index.add_path(inner).unwrap();
    index.write().unwrap();
    let staged_before = index.get_path(inner, 0).unwrap().id;
    fs::remove_dir_all(ws.path().join("data/apps/example")).unwrap();
    std::os::unix::fs::symlink("../other.txt", ws.path().join("data/apps/example")).unwrap();
    let branch = repo.head().unwrap().name().unwrap().to_string();
    let bytes_before = fs::read(ws.path().join(".git/index")).unwrap();
    put(ws.path(), &format!(".git/{branch}.lock"), "");

    let refused = before_delete(ws.path(), "apps/example").await;

    assert!(refused.is_err());
    let index = Repository::open(ws.path()).unwrap().index().unwrap();
    assert_eq!(index.get_path(inner, 0).unwrap().id, staged_before);
    assert!(index.get_path(Path::new("data/apps/example"), 0).is_none());
    assert_eq!(
        fs::read(ws.path().join(".git/index")).unwrap(),
        bytes_before
    );
}

#[tokio::test]
async fn a_rollback_never_writes_through_a_file_beside_the_index() {
    let ws = workspace(&[("data/artifacts/a.txt", "a"), ("outside.txt", "keep me")]);
    put(ws.path(), "data/artifacts/a.txt", "edit");
    let beside = ws.path().join(".git/index.lucidos-restore");
    std::os::unix::fs::symlink(ws.path().join("outside.txt"), &beside).unwrap();
    let repo = Repository::open(ws.path()).unwrap();
    let branch = repo.head().unwrap().name().unwrap().to_string();
    put(ws.path(), &format!(".git/{branch}.lock"), "");

    assert!(before_write(ws.path(), &["artifacts/a.txt"]).await.is_err());

    assert_eq!(
        fs::read_to_string(ws.path().join("outside.txt")).unwrap(),
        "keep me"
    );
    assert!(fs::symlink_metadata(ws.path().join(".git/index"))
        .unwrap()
        .is_file());
}
