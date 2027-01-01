use super::*;
use std::fs;

const GUARD_KNOWHOW: &str =
    include_str!("../../../../system-knowhow/running-python/pick-the-right-tool.md");

async fn git(args: &[&str], dir: &Path) -> String {
    let out = git_cmd(args, dir).await.unwrap();
    assert!(
        out.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

async fn ref_exists(root: &Path, ref_name: &str) -> bool {
    git_cmd(&["rev-parse", "--verify", "--quiet", ref_name], root)
        .await
        .unwrap()
        .status
        .success()
}

fn fresh_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn init_repo(root: &Path) {
    git(&["init", "-b", "main"], root).await;
    git(&["config", "user.email", "t@example.com"], root).await;
    git(&["config", "user.name", "Test"], root).await;
}

async fn commit_all(root: &Path) {
    git(&["add", "-A"], root).await;
    git(&["commit", "-m", "init"], root).await;
}

async fn checkpoint(root: &Path) -> String {
    let id = fresh_id();
    create_command_checkpoint(root, &id, uuid::Uuid::new_v4(), "run_bash")
        .await
        .unwrap();
    id
}

async fn restore(root: &Path, id: &str, path: &str) {
    let command = command_checkpoint_restore_command(id).replace("<path>", path);
    let args: Vec<&str> = command.split(' ').skip(1).collect();
    git(&args, root).await;
}

#[tokio::test]
async fn the_copy_restores_deleted_overwritten_and_untracked_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::create_dir_all(root.join("data/artifacts/sub")).unwrap();
    fs::write(root.join("data/artifacts/keep.txt"), "original").unwrap();
    fs::write(root.join("data/artifacts/sub/del.txt"), "deleteme").unwrap();
    commit_all(root).await;
    fs::write(root.join("data/artifacts/untracked.txt"), "untracked").unwrap();

    let id = checkpoint(root).await;

    fs::remove_dir_all(root.join("data/artifacts/sub")).unwrap();
    fs::write(root.join("data/artifacts/keep.txt"), "CLOBBERED").unwrap();
    fs::remove_file(root.join("data/artifacts/untracked.txt")).unwrap();

    restore(root, &id, "data/artifacts").await;

    for (path, content) in [
        ("sub/del.txt", "deleteme"),
        ("keep.txt", "original"),
        ("untracked.txt", "untracked"),
    ] {
        assert_eq!(
            fs::read_to_string(root.join("data/artifacts").join(path)).unwrap(),
            content,
            "{path}"
        );
    }
}

/// `git restore` without `--overlay` deletes a tracked file that its source lacks.
#[tokio::test]
async fn restoring_a_folder_keeps_files_committed_after_the_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::create_dir_all(root.join("data")).unwrap();
    fs::write(root.join("data/old.txt"), "old").unwrap();
    commit_all(root).await;

    let id = checkpoint(root).await;
    fs::remove_file(root.join("data/old.txt")).unwrap();
    fs::write(root.join("data/later.txt"), "later work").unwrap();
    commit_all(root).await;

    restore(root, &id, "data").await;

    assert_eq!(
        fs::read_to_string(root.join("data/old.txt")).unwrap(),
        "old"
    );
    assert_eq!(
        fs::read_to_string(root.join("data/later.txt")).unwrap(),
        "later work"
    );
}

#[tokio::test]
async fn a_checkpoint_leaves_the_index_the_tree_and_head_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::write(root.join("a.txt"), "v1").unwrap();
    commit_all(root).await;
    fs::write(root.join("staged.txt"), "staged").unwrap();
    git(&["add", "staged.txt"], root).await;
    fs::write(root.join("a.txt"), "v2, unstaged").unwrap();
    fs::write(root.join("untracked.txt"), "untracked").unwrap();
    let head = git(&["rev-parse", "HEAD"], root).await;
    let status = git(&["status", "--porcelain"], root).await;

    checkpoint(root).await;

    assert_eq!(git(&["rev-parse", "HEAD"], root).await, head);
    assert_eq!(git(&["status", "--porcelain"], root).await, status);
    assert_eq!(
        fs::read_to_string(root.join("a.txt")).unwrap(),
        "v2, unstaged"
    );
}

#[tokio::test]
async fn a_checkpoint_holds_no_git_ignored_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::write(root.join(".gitignore"), ".lucidos/\n").unwrap();
    fs::create_dir_all(root.join(".lucidos/tmp")).unwrap();
    fs::write(root.join(".lucidos/tmp/f"), "scratch").unwrap();
    commit_all(root).await;

    let id = checkpoint(root).await;

    let files = git(
        &["ls-tree", "-r", "--name-only", &command_checkpoint_ref(&id)],
        root,
    )
    .await;
    assert_eq!(files, ".gitignore");
}

#[tokio::test]
async fn a_checkpoint_works_before_the_first_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::write(root.join("a.txt"), "v1").unwrap();
    let id = checkpoint(root).await;
    fs::remove_file(root.join("a.txt")).unwrap();
    restore(root, &id, "a.txt").await;
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "v1");
}

#[tokio::test]
async fn a_checkpoint_outside_a_git_repository_fails() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(".git"), "gitdir: nowhere").unwrap();
    let copied =
        create_command_checkpoint(tmp.path(), &fresh_id(), uuid::Uuid::new_v4(), "run_bash").await;
    assert!(copied.is_err());
}

#[tokio::test]
async fn another_thread_finds_a_copy_by_its_thread_and_date() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::write(root.join("a.txt"), "v1").unwrap();
    commit_all(root).await;

    let thread = uuid::Uuid::new_v4();
    let id = fresh_id();
    create_command_checkpoint(root, &id, thread, "run_python_background")
        .await
        .unwrap();
    checkpoint(root).await;

    let command = GUARD_KNOWHOW
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("git log --no-walk"))
        .expect("the knowhow lists the copies");
    let out = std::process::Command::new("sh")
        .args(["-c", command])
        .current_dir(root)
        .output()
        .unwrap();
    let listed = String::from_utf8(out.stdout).unwrap();
    let ours: Vec<&str> = listed
        .lines()
        .filter(|line| line.contains(&thread.to_string()))
        .collect();
    assert_eq!(listed.lines().count(), 2, "{listed}");
    let [line] = ours[..] else {
        panic!("one copy belongs to the thread: {listed}");
    };
    assert!(line.starts_with(&command_checkpoint_ref(&id)), "{line}");
    assert!(line.contains("run_python_background"), "{line}");
    let today = chrono::Utc::now().format("%Y-").to_string();
    assert!(line.contains(&today), "{line}");
}

#[tokio::test]
async fn restoring_a_path_with_glob_characters_leaves_its_siblings_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::create_dir_all(root.join("data")).unwrap();
    fs::write(root.join("data/report[1].csv"), "bracketed").unwrap();
    fs::write(root.join("data/report1.csv"), "old sibling").unwrap();
    commit_all(root).await;

    let id = checkpoint(root).await;
    fs::remove_file(root.join("data/report[1].csv")).unwrap();
    fs::write(root.join("data/report1.csv"), "newer sibling").unwrap();

    restore(root, &id, "data/report[1].csv").await;

    assert_eq!(
        fs::read_to_string(root.join("data/report[1].csv")).unwrap(),
        "bracketed"
    );
    assert_eq!(
        fs::read_to_string(root.join("data/report1.csv")).unwrap(),
        "newer sibling"
    );
}

#[test]
fn the_knowhow_teaches_the_same_restore_command() {
    let taught =
        command_checkpoint_restore_command("ID").replace(&command_checkpoint_ref("ID"), "<ref>");
    assert!(GUARD_KNOWHOW.contains(&taught), "{taught}");
    let days = CHECKPOINT_RETENTION_SECS / (24 * 60 * 60);
    assert!(GUARD_KNOWHOW.contains(&format!("for {days} days")));
}

async fn backdate(root: &Path, ref_name: &str) {
    let tree = git(&["rev-parse", "HEAD^{tree}"], root).await;
    let mut env = lucidos_core::core::git::lucidos_identity_env();
    env.extend([
        ("GIT_COMMITTER_DATE", OsStr::new("1000000000 +0000")),
        ("GIT_AUTHOR_DATE", OsStr::new("1000000000 +0000")),
    ]);
    let commit = git_cmd_env(&["commit-tree", &tree, "-m", "old"], root, &env)
        .await
        .unwrap();
    let commit = String::from_utf8_lossy(&commit.stdout).trim().to_string();
    git(&["update-ref", ref_name, &commit], root).await;
}

#[tokio::test]
async fn retention_reclaims_only_copies_past_the_window() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root).await;
    fs::write(root.join("f.txt"), "x").unwrap();
    commit_all(root).await;

    let fresh = command_checkpoint_ref(&checkpoint(root).await);
    let fresh_post = "refs/lucidos/command-post-images/fresh";
    git(&["update-ref", fresh_post, &fresh], root).await;
    let old = command_checkpoint_ref(&fresh_id());
    let old_post = "refs/lucidos/command-post-images/old";
    let unrelated = "refs/lucidos/unrelated/old";
    for ref_name in [old.as_str(), old_post, unrelated] {
        backdate(root, ref_name).await;
    }

    prune_expired_checkpoints(root, 1_100_000_000, CHECKPOINT_RETENTION_SECS).await;

    for (ref_name, kept) in [
        (old.as_str(), false),
        (old_post, false),
        (fresh.as_str(), true),
        (fresh_post, true),
        (unrelated, true),
        ("refs/heads/main", true),
    ] {
        assert_eq!(ref_exists(root, ref_name).await, kept, "{ref_name}");
    }
}
