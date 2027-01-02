use super::*;
use crate::core::git::test_support::make_test_repo;
use std::path::{Path, PathBuf};

async fn git(args: &[&str], dir: &Path) {
    let out = git_cmd(args, dir).await.expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn assert_top(folder: &Path) {
    assert_eq!(
        repository_folder(folder).await,
        Ok(RepositoryFolder::Top),
        "{} must be accepted",
        folder.display()
    );
}

async fn assert_below(folder: &Path, top: &Path) {
    let named = crate::core::home_path::abbreviate(&top.canonicalize().unwrap());
    match repository_folder(folder).await {
        Ok(RepositoryFolder::Below(refusal)) => assert!(
            refusal.ends_with(&format!(": {named}")),
            "{} must name {named}: {refusal}",
            folder.display(),
        ),
        other => panic!("{} must be refused, got {other:?}", folder.display()),
    }
}

fn subfolder(of: &Path, name: &str) -> PathBuf {
    let sub = of.join(name);
    std::fs::create_dir_all(&sub).unwrap();
    sub
}

/// A bare clone of a fresh repository, at `<base>/<name>`.
async fn bare_clone(base: &Path, name: &str) -> PathBuf {
    let (_tmp, repo) = make_test_repo().await;
    let bare = base.join(name);
    let (from, to) = (repo.to_str().unwrap(), bare.to_str().unwrap());
    git(&["clone", "-q", "--bare", from, to], base).await;
    bare
}

#[tokio::test]
async fn top_folder_of_a_work_tree_is_accepted_and_its_subfolders_are_not() {
    let (_tmp, repo) = make_test_repo().await;
    assert_top(&repo).await;
    assert_below(&subfolder(&repo, "docs/deep"), &repo).await;
    assert_below(&repo.join(".git"), &repo).await;
    assert_below(&repo.join(".git/objects"), &repo).await;
}

#[cfg(unix)]
#[tokio::test]
async fn top_folder_check_follows_a_link() {
    let (_tmp, repo) = make_test_repo().await;
    let base = tempfile::tempdir().unwrap();
    let to_top = base.path().join("to-top");
    let to_sub = base.path().join("to-sub");
    std::os::unix::fs::symlink(&repo, &to_top).unwrap();
    std::os::unix::fs::symlink(subfolder(&repo, "docs"), &to_sub).unwrap();
    assert_top(&to_top).await;
    assert_below(&to_sub, &repo).await;
}

#[tokio::test]
async fn top_folder_of_a_linked_worktree_is_accepted() {
    let (_tmp, repo) = make_test_repo().await;
    let base = tempfile::tempdir().unwrap();
    let linked = base.path().join("linked");
    let at = linked.to_str().unwrap();
    git(&["worktree", "add", "-q", "-b", "side", at], &repo).await;
    assert_top(&linked).await;
    assert_below(&subfolder(&linked, "docs"), &linked).await;
    assert_below(&repo.join(".git/worktrees/linked"), &repo).await;
}

#[tokio::test]
async fn top_folder_of_a_submodule_is_accepted() {
    let (_tmp, outer) = make_test_repo().await;
    let (_tmp2, inner) = make_test_repo().await;
    let from = inner.to_str().unwrap();
    let allow = "protocol.file.allow=always";
    git(
        &["-c", allow, "submodule", "add", "-q", from, "sub"],
        &outer,
    )
    .await;
    let sub = outer.join("sub");
    assert_top(&sub).await;
    assert_below(&subfolder(&sub, "docs"), &sub).await;
    assert_below(&outer.join(".git/modules/sub"), &outer).await;
}

#[tokio::test]
async fn top_folder_of_a_bare_repository_is_accepted() {
    let base = tempfile::tempdir().unwrap();
    let bare = bare_clone(base.path(), "example.git").await;
    assert_top(&bare).await;
    assert_below(&bare.join("objects"), &bare).await;

    let linked = base.path().join("linked");
    let at = linked.to_str().unwrap();
    git(&["worktree", "add", "-q", "-b", "side", at], &bare).await;
    assert_top(&linked).await;
    assert_below(&bare.join("worktrees/linked"), &bare).await;
}

#[tokio::test]
async fn top_folder_holding_a_bare_repository_is_accepted() {
    let base = tempfile::tempdir().unwrap();
    let behind_file = subfolder(base.path(), "behind-file");
    let hidden = bare_clone(&behind_file, ".bare").await;
    std::fs::write(behind_file.join(".git"), "gitdir: ./.bare\n").unwrap();
    assert_top(&behind_file).await;
    assert_top(&hidden).await;
    assert_below(&subfolder(&behind_file, "docs"), &behind_file).await;

    let bare_dot_git = subfolder(base.path(), "bare-dot-git");
    let dot_git = bare_clone(&bare_dot_git, ".git").await;
    assert_top(&bare_dot_git).await;
    assert_below(&dot_git, &bare_dot_git).await;
}

#[tokio::test]
async fn top_folder_with_a_separate_git_directory_is_accepted() {
    let base = tempfile::tempdir().unwrap();
    let tree = base.path().join("tree");
    let meta = base.path().join("meta");
    let (at, dir) = (tree.to_str().unwrap(), meta.to_str().unwrap());
    git(&["init", "-q", "--separate-git-dir", dir, at], base.path()).await;
    assert_top(&tree).await;
    assert_top(&meta).await;
    assert_below(&subfolder(&tree, "docs"), &tree).await;
}

#[tokio::test]
async fn top_folder_check_tells_no_repository_from_no_answer() {
    let plain = tempfile::tempdir().unwrap();
    assert_eq!(
        repository_folder(plain.path()).await,
        Ok(RepositoryFolder::NotARepository)
    );
    assert!(repository_folder(&plain.path().join("gone")).await.is_err());
}
