use std::path::{Path, PathBuf};

use lucidos_engine::engine::git_ops::{common::make_test_repo, git_cmd};
use lucidos_engine::engine::thread_events::CodingAgentKind;
use lucidos_engine::runtime::lucidos_cli::place_lucidos_cli_skill;

const PHANTOM_SKILL_REL: &str = ".claude/skills/lucidos-cli/SKILL.md";

async fn add_worktree(repo: &Path, branch: &str, name: &str) -> (tempfile::TempDir, PathBuf) {
    let wt_root = tempfile::tempdir().unwrap();
    let wt = wt_root.path().join(name);
    let out = git_cmd(
        &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
        repo,
    )
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (wt_root, wt)
}

async fn porcelain_for(wt: &Path, rel: &str) -> String {
    String::from_utf8_lossy(
        &git_cmd(&["status", "--porcelain", "--", rel], wt)
            .await
            .unwrap()
            .stdout,
    )
    .into_owned()
}

async fn commit_skill(dir: &Path, body: &str, message: &str) {
    let skill = dir.join(PHANTOM_SKILL_REL);
    tokio::fs::create_dir_all(skill.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&skill, body).await.unwrap();
    let _ = git_cmd(&["add", "--", PHANTOM_SKILL_REL], dir)
        .await
        .unwrap();
    let commit = git_cmd(&["commit", "-m", message], dir).await.unwrap();
    assert!(
        commit.status.success(),
        "commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
}

async fn merge_main(wt: &Path) -> std::process::Output {
    git_cmd(&["merge", "main", "--no-edit"], wt).await.unwrap()
}

async fn skip_worktree_tag(wt: &Path) -> String {
    String::from_utf8_lossy(
        &git_cmd(&["ls-files", "-v", "--", PHANTOM_SKILL_REL], wt)
            .await
            .unwrap()
            .stdout,
    )
    .into_owned()
}

#[tokio::test]
async fn lucidos_source_spawn_never_blocks_merging_main() {
    let (_tmp, repo) = make_test_repo().await;
    commit_skill(&repo, "skill v1\n", "skill v1").await;
    let (_wt_tmp, wt) = add_worktree(&repo, "claude-code/source", "wt-source").await;

    place_lucidos_cli_skill(&repo, &wt, CodingAgentKind::Lucidos, "skill v2\n").await;
    commit_skill(&repo, "skill v2\n", "skill v2").await;

    let merge = merge_main(&wt).await;
    assert!(
        merge.status.success(),
        "merging main must not trip on the skill: {}",
        String::from_utf8_lossy(&merge.stderr)
    );
    assert!(
        !skip_worktree_tag(&wt).await.starts_with('S'),
        "a Lucidos spawn must never skip-worktree the tracked skill"
    );
}

#[tokio::test]
async fn lucidos_source_spawn_keeps_the_branch_copy() {
    let (_tmp, repo) = make_test_repo().await;
    commit_skill(&repo, "skill v1\n", "skill v1").await;
    let (_wt_tmp, wt) = add_worktree(&repo, "claude-code/edit", "wt-edit").await;
    commit_skill(&wt, "skill edited on the branch\n", "edit skill").await;

    place_lucidos_cli_skill(&repo, &wt, CodingAgentKind::Lucidos, "skill v1\n").await;

    let on_disk = tokio::fs::read_to_string(wt.join(PHANTOM_SKILL_REL))
        .await
        .unwrap();
    assert_eq!(on_disk, "skill edited on the branch\n");
    assert!(porcelain_for(&wt, PHANTOM_SKILL_REL)
        .await
        .trim()
        .is_empty());
}

#[tokio::test]
async fn external_spawn_installs_and_hides_the_engine_copy() {
    let (_tmp, repo) = make_test_repo().await;
    commit_skill(&repo, "stale committed skill\n", "auto-committed skill").await;
    let (_wt_tmp, wt) = add_worktree(&repo, "claude-code/external", "wt-external").await;

    place_lucidos_cli_skill(&repo, &wt, CodingAgentKind::External, "engine skill\n").await;

    let on_disk = tokio::fs::read_to_string(wt.join(PHANTOM_SKILL_REL))
        .await
        .unwrap();
    assert_eq!(on_disk, "engine skill\n");
    assert!(porcelain_for(&wt, PHANTOM_SKILL_REL)
        .await
        .trim()
        .is_empty());
}
