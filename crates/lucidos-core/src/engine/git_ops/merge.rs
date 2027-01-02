use super::guarded::{GuardedEntries, Span};
use super::*;
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const CONCURRENT_MAIN_CONFLICT: &str = "New conflicts from concurrent main changes";

pub fn is_concurrent_main_conflict(error: &str) -> bool {
    error.contains(CONCURRENT_MAIN_CONFLICT)
}

/// INVARIANT: Whether a conflict resolution merged the `main` it was asked to merge.
///
/// Asked of the sha `main` had when the resolution began, never of `main` now.
/// Another change may land while the agent works, and the catch-up that
/// follows merges it in.
///
/// `or_unknown(false)`, and a start sha nobody could read is a "no" too. This
/// answer authorizes a fast-forward of `main`, so only a positive may pass.
pub async fn resolution_merged_main(
    repo_root: &Path,
    main_at_start: Option<&str>,
    branch_name: &str,
) -> bool {
    let Some(start) = main_at_start else {
        return false;
    };
    git_answer(
        &["merge-base", "--is-ancestor", start, branch_name],
        repo_root,
    )
    .await
    .or_unknown(false)
}

async fn catchup_with_main(
    worktree_path: &Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // INVARIANT: Disable rerere during throwaway catch-up so cached resolutions
    // never stage away unmerged entries before `ls-files --unmerged` classifies
    // a real conflict.
    let result = git_cmd(
        &["-c", "rerere.enabled=false", "merge", "main", "--no-edit"],
        worktree_path,
    )
    .await;
    match result {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let has_conflicts = git_cmd(&["ls-files", "--unmerged"], worktree_path)
                .await
                .ok()
                .filter(|u| u.status.success())
                .is_some_and(|u| !String::from_utf8_lossy(&u.stdout).trim().is_empty());
            let _ = git_cmd(&["merge", "--abort"], worktree_path).await;
            let stderr = String::from_utf8_lossy(&o.stderr);
            let detail = stderr.trim();
            let detail = if detail.is_empty() {
                String::from_utf8_lossy(&o.stdout).trim().to_string()
            } else {
                detail.to_string()
            };
            if has_conflicts {
                Err(format!("{CONCURRENT_MAIN_CONFLICT}: {detail}").into())
            } else {
                Err(format!("git merge main failed: {detail}").into())
            }
        }
        Err(e) => Err(e.into()),
    }
}

pub async fn ff_main_to_branch(
    held: &WorkspaceRepoLock,
    repo_root: &Path,
    branch_name: &str,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let main_sha = branch_head_sha(repo_root, "main").await.unwrap_or_default();
    let branch_sha = branch_head_sha(repo_root, branch_name)
        .await
        .unwrap_or_default();
    ff_main_to_locked(held, repo_root, &branch_sha, &main_sha).await
}

async fn attached_to_main(repo: &Path) -> Result<bool, String> {
    let out = git_cmd(&["symbolic-ref", "-q", "HEAD"], repo).await?;
    match out.status.code() {
        Some(0) if !out.stdout.is_empty() => Ok(out.stdout == b"refs/heads/main\n"),
        Some(1) => Ok(false),
        _ => Err(format!(
            "Cannot determine HEAD: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

pub(super) async fn sync_command(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = git_cmd_await_lock_file(args, repo).await?;
    if !out.status.success() {
        return Err(format!(
            "{}: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// INVARIANT: No `-q`. Quiet mode also silences the index-lock error, so the
/// lock wait never sees a collision. Exit 1 only reports edited files, and
/// git still writes the refreshed stat info.
pub(super) async fn refresh_index(repo: &Path) -> Result<(), String> {
    let out = git_cmd_await_lock_file(&["update-index", "--refresh"], repo).await?;
    match out.status.code() {
        Some(0 | 1) => Ok(()),
        _ => Err(format!(
            "update-index: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

async fn preflight_sync(
    repo: &Path,
    old: &str,
    new: &str,
    attached: Result<bool, String>,
) -> Result<bool, String> {
    let attached = attached?;
    let head = sync_command(repo, &["rev-parse", "--verify", "HEAD"]).await?;
    if head.trim_ascii().is_empty() {
        return Err("Cannot resolve HEAD before fast-forward".into());
    }
    if !attached || head.trim_ascii() != old.as_bytes() {
        return Ok(false);
    }
    refresh_index(repo)
        .await
        .map_err(|e| format!("The working tree could not be synced: {e}"))?;
    // Two-way read-tree restores missing files. Check both sides of renames as separate paths.
    let deleted = sync_command(repo, &["ls-files", "--deleted", "-z"]).await?;
    if !deleted.is_empty() {
        let missing: std::collections::HashSet<_> = deleted.split(|b| *b == 0).collect();
        let changed = sync_command(
            repo,
            &["diff", "--name-only", "--no-renames", "-z", old, new, "--"],
        )
        .await?;
        let overlaps: Vec<_> = changed
            .split(|b| *b == 0)
            .filter(|path| !path.is_empty() && missing.contains(path))
            .map(String::from_utf8_lossy)
            .collect();
        if !overlaps.is_empty() {
            return Err(format!(
                "Cannot merge: the repository has uncommitted changes. Deleted: {}",
                overlaps.join(", ")
            ));
        }
    }
    sync_command(repo, &["read-tree", "-m", "-u", "-n", old, new])
        .await
        .map_err(|e| {
            if is_lock_file_collision(&e) {
                format!("The working tree could not be synced: {e}")
            } else {
                format!("Cannot merge: the repository has uncommitted changes. {e}")
            }
        })?;
    Ok(true)
}

async fn sync_advanced_main(
    held: &WorkspaceRepoLock,
    repo: &Path,
    old: &str,
    new: &str,
    two_way: bool,
    guarded: Option<&GuardedEntries>,
) -> Result<(), String> {
    if two_way
        && two_way_sync(repo, old, new, guarded).await.is_ok()
        && matches!(attached_to_main(repo).await, Ok(true))
    {
        return Ok(());
    }
    // INVARIANT: Once main moves, a stale tree looks like deletions to the next data commit.
    // Reattach and resync if the two-way update failed or HEAD switched branches.
    force_checkout_main(held, repo).await
}

async fn two_way_sync(
    repo: &Path,
    old: &str,
    new: &str,
    guarded: Option<&GuardedEntries>,
) -> Result<(), String> {
    if let Some(entries) = guarded {
        entries.place(repo).await?;
    }
    sync_command(repo, &["read-tree", "-m", "-u", old, new]).await?;
    if let Some(entries) = guarded {
        entries.sweep_empty_folders().await;
    }
    Ok(())
}

async fn force_checkout_main(_held: &WorkspaceRepoLock, repo: &Path) -> Result<(), String> {
    let guarded = GuardedEntries::prepare(repo, Span::CheckoutTo("main")).await?;
    if let Some(entries) = &guarded {
        entries.place(repo).await?;
    }
    sync_command(repo, &["checkout", "-f", "main"]).await?;
    if let Some(entries) = &guarded {
        entries.sweep_empty_folders().await;
    }
    Ok(())
}

/// INVARIANT: Fast-forward refs/heads/main to `branch_sha` using update-ref, then sync the
/// repo-root working tree to it. Works whether HEAD is detached or on a branch.
/// Returns (pre_sha, post_sha) on success.
///
/// The repo lock spans the ref move and tree sync, but scripts can still write.
/// On the expected main checkout, preflight rejects overlaps and a two-way sync
/// keeps unrelated edits. `update-ref` checks the old value before moving main.
pub async fn ff_main_to_locked(
    held: &WorkspaceRepoLock,
    repo_root: &Path,
    branch_sha: &str,
    main_sha: &str,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    if branch_sha.is_empty() || main_sha.is_empty() {
        return Err("Cannot fast-forward: could not resolve the branch and main revisions".into());
    }

    let merge_base = git_cmd(&["merge-base", "main", branch_sha], repo_root)
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if merge_base != main_sha {
        return Err(format!(
            "Cannot fast-forward: main ({}) is not an ancestor of branch ({})",
            &main_sha[..main_sha.floor_char_boundary(8)],
            &branch_sha[..branch_sha.floor_char_boundary(8)],
        )
        .into());
    }

    let two_way = preflight_sync(
        repo_root,
        main_sha,
        branch_sha,
        attached_to_main(repo_root).await,
    )
    .await?;
    let commits = Span::Commits {
        old: main_sha,
        new: branch_sha,
    };
    let guarded = GuardedEntries::prepare(repo_root, commits)
        .await
        .map_err(|e| format!("Cannot merge: {e}"))?;
    match git_cmd(
        &["update-ref", "refs/heads/main", branch_sha, main_sha],
        repo_root,
    )
    .await
    {
        Ok(o) if o.status.success() => {
            if let Err(err) = sync_advanced_main(
                held,
                repo_root,
                main_sha,
                branch_sha,
                two_way,
                guarded.as_ref(),
            )
            .await
            {
                let short = &branch_sha[..branch_sha.floor_char_boundary(8)];
                log_legacy!(
                    "[Changes] ERROR: checkout -f main after update-ref failed: {}. main advanced to {} but the repo-root working tree did not, so this merge is reported as failed rather than left to be silently reverted by the next auto-commit of data/.",
                    err,
                    short
                );
                return Err(format!(
                    "main advanced to {} but the repo-root working tree could not be synced: {}",
                    short, err
                )
                .into());
            }
            Ok((main_sha.to_string(), branch_sha.to_string()))
        }
        Ok(o) => Err(format!(
            "update-ref failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )
        .into()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod sync_boundary_tests {
    use super::*;
    use common::{git_ok, make_test_repo};

    #[tokio::test]
    async fn an_unanswered_head_probe_stops_preflight() {
        let (_tmp, repo) = make_test_repo().await;
        let old = git_ok(&repo, &["rev-parse", "main"]).await;
        assert!(preflight_sync(&repo, &old, &old, Err("timeout".into()))
            .await
            .is_err());
        assert_eq!(git_ok(&repo, &["rev-parse", "main"]).await, old);
    }

    #[tokio::test]
    async fn a_branch_switch_or_failed_sync_after_preflight_reattaches_main() {
        for switch in [true, false] {
            let (_tmp, repo) = make_test_repo().await;
            let old = git_ok(&repo, &["rev-parse", "main"]).await;
            git_ok(&repo, &["checkout", "-b", "feature"]).await;
            std::fs::write(repo.join("init.txt"), "merged").unwrap();
            git_ok(&repo, &["commit", "-am", "edit"]).await;
            let new = git_ok(&repo, &["rev-parse", "HEAD"]).await;
            git_ok(&repo, &["checkout", "main"]).await;
            let two_way = preflight_sync(&repo, &old, &new, attached_to_main(&repo).await)
                .await
                .unwrap();
            assert!(two_way);
            if switch {
                git_ok(&repo, &["checkout", "-b", "other"]).await;
            } else {
                std::fs::write(repo.join("init.txt"), "overlap").unwrap();
            }
            git_ok(&repo, &["update-ref", "refs/heads/main", &new, &old]).await;
            sync_advanced_main(
                &crate::core::repository_lock::held_for_test(),
                &repo,
                &old,
                &new,
                two_way,
                None,
            )
            .await
            .unwrap();
            assert!(attached_to_main(&repo).await.unwrap());
            assert_eq!(std::fs::read(repo.join("init.txt")).unwrap(), b"merged");
        }
    }
}

pub async fn catchup_and_ff_to_main(
    repo_root: &Path,
    worktree_path: &Path,
    branch_name: &str,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    catchup_and_ff_to_main_under(&MAIN_LOCKS, repo_root, worktree_path, branch_name).await
}

/// INVARIANT: When `expected_commit_sha` is set, check the worktree and branch
/// under the repo lock first. Fast-forward `main` to the exact merged SHA,
/// never by re-resolving `branch_name`.
pub async fn catchup_and_ff_to_main_pinned(
    repo_root: &Path,
    worktree_path: &Path,
    branch_name: &str,
    expected_commit_sha: Option<&str>,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let Some(expected) = expected_commit_sha else {
        return catchup_and_ff_to_main(repo_root, worktree_path, branch_name).await;
    };
    let _merge_guard = MAIN_LOCKS.lock_merge_named("git_ops:catchup_and_ff").await;
    let held = MAIN_LOCKS.lock_repo_named("git_ops:catchup_and_ff").await;
    let main_sha = branch_head_sha(repo_root, "main").await.unwrap_or_default();
    if main_sha.is_empty()
        || worktree_current_branch(worktree_path).await.as_deref() != Some(branch_name)
        || branch_head_sha(worktree_path, "HEAD").await.as_deref() != Some(expected)
        || branch_head_sha(repo_root, branch_name).await.as_deref() != Some(expected)
        || !matches!(worktree_dirtiness(worktree_path).await, GitAnswer::No)
    {
        return Err("Branch changed before merge".into());
    }
    catchup_with_main(worktree_path).await?;
    let landed_sha = branch_head_sha(worktree_path, "HEAD")
        .await
        .unwrap_or_default();
    let parents = commit_parents(worktree_path, &landed_sha).await;
    if worktree_current_branch(worktree_path).await.as_deref() != Some(branch_name)
        || branch_head_sha(repo_root, branch_name).await.as_deref() != Some(landed_sha.as_str())
        || !pinned_merge_matches_expected(expected, &main_sha, &landed_sha, &parents)
    {
        return Err("Branch changed during merge".into());
    }
    let shas = ff_main_to_locked(&held, repo_root, &landed_sha, &main_sha).await?;
    if branch_head_sha(repo_root, branch_name).await.as_deref() == Some(landed_sha.as_str()) {
        // INVARIANT: `-d`, not `-D`: refuses when checked out in a worktree
        // and refuses if the branch moved to a newer commit not merged into `main`.
        let _ = git_cmd(&["branch", "-d", branch_name], repo_root).await;
    }
    drop(held);
    Ok(shas)
}

async fn commit_parents(repo: &Path, rev: &str) -> Vec<String> {
    if rev.is_empty() {
        return Vec::new();
    }
    git_cmd(&["rev-list", "--parents", "-n", "1", rev], repo)
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .skip(1)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn pinned_merge_matches_expected(
    expected: &str,
    main_sha: &str,
    landed_sha: &str,
    parents: &[String],
) -> bool {
    !landed_sha.is_empty()
        && (landed_sha == expected
            || landed_sha == main_sha
            || (parents.len() == 2 && parents[0] == expected && parents[1] == main_sha))
}

pub async fn catchup_and_ff_to_main_under(
    locks: &MainLocks,
    repo_root: &Path,
    worktree_path: &Path,
    branch_name: &str,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let _merge_guard = locks.lock_merge_named("git_ops:catchup_and_ff").await;
    let held = locks.lock_repo_named("git_ops:catchup_and_ff").await;
    catchup_with_main(worktree_path).await?;
    let shas = ff_main_to_branch(&held, repo_root, branch_name).await?;
    drop(held);
    let _ = git_cmd(&["branch", "-D", branch_name], repo_root).await;
    Ok(shas)
}

pub async fn ff_merge_to_main(
    repo_root: &Path,
    wt_path: &str,
    temp_branch: &str,
    feature_branch: &str,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    ff_merge_to_main_pinned(repo_root, wt_path, temp_branch, feature_branch, None).await
}

pub async fn ff_merge_to_main_pinned(
    repo_root: &Path,
    wt_path: &str,
    temp_branch: &str,
    feature_branch: &str,
    expected_commit_sha: Option<&str>,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let merged = {
        let _merge_guard = MAIN_LOCKS
            .lock_merge_named("git_ops:ff_merge_to_main")
            .await;
        let held = MAIN_LOCKS.lock_repo_named("git_ops:ff_merge_to_main").await;
        catch_up_and_publish(
            &held,
            repo_root,
            wt_path,
            temp_branch,
            feature_branch,
            expected_commit_sha,
        )
        .await
    };
    let err = match merged {
        Ok(shas) => {
            if temp_branch == feature_branch {
                log_legacy!(
                    "[Changes] ff-merge applied {}: keeping the thread worktree and branch (the merge ran on the real change branch)",
                    feature_branch
                );
            } else {
                let _ = git_cmd(&["worktree", "remove", "--force", wt_path], repo_root).await;
                let _ = git_cmd(&["branch", "-D", temp_branch], repo_root).await;
                // INVARIANT: `-d`, not `-D`: git itself refuses to drop a branch main lacks.
                let _ = git_cmd(&["branch", "-d", feature_branch], repo_root).await;
            }
            return Ok(shas);
        }
        Err(e) => e,
    };

    // INVARIANT: The merge failed. Clean up ONLY throwaway temp state: on a Tier-2 (or
    // pruned-temp re-attach) resolution `temp_branch == feature_branch`, i.e. the
    // session ran in the THREAD's own worktree on the REAL change branch, so
    // removing the worktree and force-deleting the branch here would destroy the
    // user's committed work while the change row stays pending and points at a
    // branch that no longer exists. Failure-path cleanup must only undo what this
    // attempt created (.claude/rules/rust.md), which is why the Abort arm has the
    // same guard in `conflict_abort_deletes_temp_state`.
    if temp_branch != feature_branch {
        let _ = git_cmd(&["worktree", "remove", "--force", wt_path], repo_root).await;
        let _ = git_cmd(&["branch", "-D", temp_branch], repo_root).await;
    } else {
        log_legacy!(
            "[Changes] ff-merge failed for {}: keeping the thread worktree and branch (the merge ran on the real change branch)",
            temp_branch
        );
    }
    Err(err)
}

async fn catch_up_and_publish(
    held: &WorkspaceRepoLock,
    repo_root: &Path,
    wt_path: &str,
    temp_branch: &str,
    feature_branch: &str,
    expected_commit_sha: Option<&str>,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let wt = Path::new(wt_path);
    let Some(expected) = expected_commit_sha else {
        catchup_with_main(wt).await?;
        if temp_branch != feature_branch
            && !temp_branch_contains_change(repo_root, temp_branch, feature_branch).await
        {
            return Err(format!(
                "The conflict resolution did not merge {feature_branch}, so nothing was applied"
            )
            .into());
        }
        return ff_main_to_branch(held, repo_root, temp_branch).await;
    };
    let main_sha = branch_head_sha(repo_root, "main").await.unwrap_or_default();
    if main_sha.is_empty()
        || worktree_current_branch(wt).await.as_deref() != Some(temp_branch)
        || branch_head_sha(wt, "HEAD").await.as_deref() != Some(expected)
        || branch_head_sha(repo_root, temp_branch).await.as_deref() != Some(expected)
        || !matches!(worktree_dirtiness(wt).await, GitAnswer::No)
    {
        return Err("Branch changed before merge".into());
    }
    catchup_with_main(wt).await?;
    let landed_sha = branch_head_sha(wt, "HEAD").await.unwrap_or_default();
    let parents = commit_parents(wt, &landed_sha).await;
    if worktree_current_branch(wt).await.as_deref() != Some(temp_branch)
        || branch_head_sha(repo_root, temp_branch).await.as_deref() != Some(landed_sha.as_str())
        || !pinned_merge_matches_expected(expected, &main_sha, &landed_sha, &parents)
    {
        return Err("Branch changed during merge".into());
    }
    if temp_branch != feature_branch
        && !temp_branch_contains_change(repo_root, &landed_sha, feature_branch).await
    {
        return Err(format!(
            "The conflict resolution did not merge {feature_branch}, so nothing was applied"
        )
        .into());
    }
    ff_main_to_locked(held, repo_root, &landed_sha, &main_sha).await
}

/// INVARIANT: Whether a Tier-3 temp branch holds every commit of the change branch.
///
/// The temp branch starts at `main` and only the resolving agent merges the
/// change in, so a turn that skipped the merge leaves it out. `or_unknown(false)`:
/// a yes authorizes publishing and then deleting the change branch.
async fn temp_branch_contains_change(
    repo_root: &Path,
    temp_branch: &str,
    feature_branch: &str,
) -> bool {
    git_answer(
        &["merge-base", "--is-ancestor", feature_branch, temp_branch],
        repo_root,
    )
    .await
    .or_unknown(false)
}

pub fn push_main_in_background(repo_root: &Path, bus: &EventBus) {
    let repo_root = repo_root.to_path_buf();
    let bus = bus.clone();
    tokio::spawn(async move {
        let push =
            crate::ports::git::with_git_workspace(&repo_root, bus.pool(), push_main(&repo_root));
        if let Some(reason) = push.await {
            log_legacy!("[Changes] Push main to origin failed: {}", reason);
            bus.emit_or_log(
                BusEvent::System(SystemEvent::MainPushFailed {
                    repo: repo_root.display().to_string(),
                    reason,
                }),
                "[Changes] MainPushFailed",
            )
            .await;
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub async fn push_main(repo_root: &Path) -> Option<String> {
    push_main_impl(repo_root).await
}

#[cfg(not(any(test, feature = "test-support")))]
pub(super) async fn push_main(repo_root: &Path) -> Option<String> {
    push_main_impl(repo_root).await
}

async fn push_main_impl(repo_root: &Path) -> Option<String> {
    match origin_remote(repo_root).await {
        GitAnswer::No => return None,
        GitAnswer::Yes => {}
        GitAnswer::Unknown => {
            return Some("git could not say whether the repository has an origin remote".into())
        }
    }
    let Some(main) = branch_head_sha(repo_root, "main").await else {
        return Some("could not read main".into());
    };
    match push_to_origin_main(repo_root, &main).await {
        PushOutcome::Pushed => {
            log_legacy!("[Changes] Pushed main to origin");
            None
        }
        PushOutcome::Rejected(e) => Some(format!(
            "origin/main has moved, so main was not pushed: {e}"
        )),
        PushOutcome::Refused(e) | PushOutcome::Failed(e) => Some(e),
    }
}

fn is_ref_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
}

/// INVARIANT: Does `line` mention `needle` as a whole ref token, i.e. not flanked by
/// characters that would make it part of a longer branch name?
///
/// A plain `line.contains(branch)` is wrong here and the consequence is severe.
/// Coding-agent branches are named `lucidos-<agent>-<scope>-<slug>` with `-2` /
/// `-3` appended on a duplicate slug, so `…-fix-auth` is a literal prefix of
/// `…-fix-auth-2`. Under a substring match, merging the `-2` branch would make
/// [`find_branch_merge_in_main`] report the FIRST branch as already merged, and
/// its caller (`apply_change`) would resolve that Apply as an idempotent no-op:
/// the user clicks Apply, is told it already landed, and their commits never
/// reach main. (The same hazard was already latent for `claude-code/foo` versus
/// `claude-code/foobar`.)
fn mentions_ref(line: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(rel) = line[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let bounded_left = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ref_char(c));
        let bounded_right = line[end..].chars().next().is_none_or(|c| !is_ref_char(c));
        if bounded_left && bounded_right {
            return true;
        }
        // INVARIANT: Overlapping occurrences are possible, so step past this match's FIRST
        // CHARACTER rather than to `end`. By character, not by byte: git allows
        // non-ASCII branch names (an adopted renegade branch in an external repo
        // can carry one), and `start + 1` would land mid-codepoint and panic the
        // next `line[from..]`.
        from = start + line[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

pub fn is_merge_of_branch_into_main(line: &str, branch_name: &str) -> bool {
    if !mentions_ref(line, branch_name) {
        return false;
    }
    if mentions_ref(line, &format!("into {}", branch_name)) {
        return false;
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleRebase {
    Aborted,
    Residue,
    Unanswered,
}

/// INVARIANT: Classify a `git rebase --abort` result. Pure, so the `Unanswered` arm is
/// unit-testable without starving a real git process.
///
/// `Err` is a spawn failure or the [`GIT_TIMEOUT`] ceiling, which a live rebase
/// on a saturated host really does hit. Deleting `.git/rebase-merge` there
/// destroys the user's only route back to the pre-rebase HEAD, so an unanswered
/// probe must never authorize it. A non-zero exit is a different thing: git ran
/// and said there is no rebase to abort, which makes the leftovers residue.
pub fn classify_rebase_abort(result: &Result<std::process::Output, String>) -> StaleRebase {
    match result {
        Ok(o) if o.status.success() => StaleRebase::Aborted,
        Ok(_) => StaleRebase::Residue,
        Err(_) => StaleRebase::Unanswered,
    }
}

/// INVARIANT: Clean up stale git state and re-attach HEAD to main if needed.
///
/// A Claude Code session (or any git operation) can leave behind:
/// 1. A stale rebase -- `.git/rebase-merge/` or `.git/rebase-apply/` exists
///    but no rebase is actively running. This blocks `git status` output.
/// 2. A detached HEAD -- causes `git status` to report false dirty files.
///
/// This is a no-op when git state is clean and HEAD is on main.
///
/// An unanswered abort makes the whole function stand down, re-attach included.
/// The two halves are one decision. HEAD is legitimately detached during a live
/// rebase, so the re-attach below would force-check-out main over the tree the
/// `Unanswered` arm just declined to disturb. Standing down leaves the caller's
/// `git status` to report dirty, which refuses the apply loudly.
pub async fn ensure_head_on_main(held: &WorkspaceRepoLock, repo_root: &Path) {
    let rebase_merge = repo_root.join(".git/rebase-merge");
    let rebase_apply = repo_root.join(".git/rebase-apply");
    if rebase_merge.exists() || rebase_apply.exists() {
        log_legacy!("[Changes] Stale rebase state detected -- aborting");
        let abort = git_cmd(&["rebase", "--abort"], repo_root).await;
        let detail = match &abort {
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => e.clone(),
        };
        match classify_rebase_abort(&abort) {
            StaleRebase::Aborted => {}
            StaleRebase::Residue => {
                log_legacy!("[Changes] git rebase --abort refused: {}", detail);
                for dir in [&rebase_merge, &rebase_apply] {
                    if dir.exists() {
                        if let Err(e) = std::fs::remove_dir_all(dir) {
                            log_legacy!("[Changes] Failed to remove {}: {}", dir.display(), e);
                        }
                    }
                }
                log_legacy!("[Changes] Removed stale rebase directories directly");
            }
            StaleRebase::Unanswered => {
                log_legacy!(
                    "[Changes] cannot run git rebase --abort: {}. Leaving the rebase state \
                     and HEAD untouched",
                    detail
                );
                return;
            }
        }
    }

    // INVARIANT: `or_unknown(true)`: only a positive "HEAD is detached" may reach the
    // `checkout -f` below, which discards whatever is uncommitted in the repo
    // root's working tree. A timed-out `symbolic-ref` used to resolve to
    // `false` here, so a saturated host could force-checkout main over the
    // user's checkout on the strength of a probe that never answered.
    // Skipping a genuinely needed re-attach costs a loud merge failure instead.
    let head_ok = git_answer(&["symbolic-ref", "HEAD"], repo_root)
        .await
        .or_unknown(true);
    if !head_ok {
        log_legacy!("[Changes] HEAD is detached -- re-attaching to main");
        if let Err(e) = force_checkout_main(held, repo_root).await {
            log_legacy!("[Changes] Failed to re-attach HEAD: {}", e);
        }
    }
}

pub async fn detect_origin_default_branch(repo_root: &Path) -> Result<Option<String>, String> {
    match origin_remote(repo_root).await {
        GitAnswer::Yes => {}
        GitAnswer::No => {
            log_legacy!("[Changes] No 'origin' remote found -- will branch from HEAD");
            return Ok(None);
        }
        GitAnswer::Unknown => {
            return Err(format!(
                "Could not tell whether {} has an origin remote, so no starting branch was chosen. Try again.",
                repo_root.display()
            ))
        }
    }

    match git_cmd(&["fetch", "origin"], repo_root).await {
        Ok(o) if o.status.success() => {}
        Ok(o) => log_legacy!(
            "[Changes] git fetch origin warning: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => log_legacy!("[Changes] Failed to run git fetch: {}", e),
    }

    let remote_ref = match read_origin_head_ref(repo_root).await {
        Some(branch) => format!("origin/{}", branch),
        None => {
            log_legacy!("[Changes] Could not detect default branch, falling back to origin/main");
            "origin/main".to_string()
        }
    };

    let local_branch = remote_ref.strip_prefix("origin/").unwrap_or(&remote_ref);
    let current_branch = git_cmd(&["rev-parse", "--abbrev-ref", "HEAD"], repo_root)
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    match current_branch.as_deref() {
        Some(b)
            if b == local_branch
                && git_alone_cannot_write(repo_root, "HEAD", &remote_ref).await != Ok(false) =>
        {
            log_legacy!(
                "[Changes] Not fast-forwarding {}: git may not write every file it changes -- worktree will branch from {}",
                local_branch,
                remote_ref
            );
        }
        Some(b) if b == local_branch => {
            match git_cmd(&["merge", "--ff-only", &remote_ref], repo_root).await {
                Ok(o) if o.status.success() => log_legacy!(
                    "[Changes] Fast-forwarded local {} to {}",
                    local_branch,
                    remote_ref
                ),
                Ok(_) => log_legacy!(
                    "[Changes] Could not fast-forward {} (diverged) -- worktree will branch from {}",
                    local_branch,
                    remote_ref
                ),
                Err(e) => log_legacy!("[Changes] Failed to fast-forward {}: {}", local_branch, e),
            }
        }
        Some(_) => {
            // INVARIANT: Not on the default branch. A local fetch moves the ref only on a
            // fast-forward, so unpushed local commits are never rewound. It
            // also refuses a branch checked out in another worktree.
            let refspec = format!("refs/remotes/{remote_ref}:refs/heads/{local_branch}");
            match git_cmd(&["fetch", ".", &refspec], repo_root).await {
                Ok(o) if o.status.success() => log_legacy!(
                    "[Changes] Updated local {} to match {}",
                    local_branch,
                    remote_ref
                ),
                Ok(_) => log_legacy!(
                    "[Changes] Could not update local {} -- worktree will branch from {}",
                    local_branch,
                    remote_ref
                ),
                Err(e) => log_legacy!("[Changes] Failed to update local {}: {}", local_branch, e),
            }
        }
        None => {
            log_legacy!(
                "[Changes] Could not read the current branch; leaving local {} alone (worktree will branch from {})",
                local_branch,
                remote_ref
            );
        }
    }

    Ok(Some(remote_ref))
}

/// INVARIANT: Resolve the git ref a freshly-spawned coding-agent worktree must branch from.
///
/// The new worktree's branch must NEVER inherit whatever the shared repo
/// checkout happens to have at `HEAD`. A primary checkout parked on an unrelated
/// in-flight `lucidos-*` branch would otherwise leak that branch's commits
/// into the new thread as phantom "pending changes" — a thread that did nothing
/// surfaces a multi-file diff it never authored. Always resolve an explicit base:
///
/// - **External repo**: the `origin` default branch (`origin/main`, …) via
///   [`detect_origin_default_branch`], or `None` when there is no `origin`
///   remote — external repos legitimately branch from the user's checked-out
///   `HEAD` in that case (there is no canonical local default to prefer).
///   A probe that could not run is an error, never "no origin".
/// - **Lucidos-source repo**: the workspace's local default branch via
///   [`default_local_branch`] (`main` / `master` / …). Always `Some`, so a
///   Lucidos-source spawn can never silently fall back to `HEAD`.
pub async fn resolve_worktree_base(
    repo_root: &Path,
    is_external_repo: bool,
) -> Result<Option<String>, String> {
    if is_external_repo {
        detect_origin_default_branch(repo_root).await
    } else {
        Ok(Some(default_local_branch(repo_root).await))
    }
}

pub async fn find_branch_merge_in_main(
    repo_root: &Path,
    branch_name: &str,
) -> Option<(String, String)> {
    let base = default_local_branch(repo_root).await;
    let log_output = git_cmd(
        &["log", "--merges", "--format=%H %s", "-500", &base],
        repo_root,
    )
    .await
    .ok()?;
    if !log_output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&log_output.stdout);
    let merge_sha = text
        .lines()
        .find(|line| is_merge_of_branch_into_main(line, branch_name))
        .and_then(|line| line.split_whitespace().next())?
        .to_string();

    let parents_output = git_cmd(&["log", "-1", "--pretty=%P", &merge_sha], repo_root)
        .await
        .ok()?;
    if !parents_output.status.success() {
        return None;
    }
    let parents_text = String::from_utf8_lossy(&parents_output.stdout);
    let parent1 = parents_text.split_whitespace().next()?.to_string();

    Some((parent1, merge_sha))
}

pub async fn default_local_branch(repo_root: &Path) -> String {
    let key = tokio::fs::canonicalize(repo_root)
        .await
        .unwrap_or_else(|_| repo_root.to_path_buf());
    if let Some(cached) = lookup_default_branch_cache(&key) {
        return cached;
    }
    let resolved = resolve_default_local_branch(repo_root).await;
    insert_default_branch_cache(key, &resolved);
    resolved
}

async fn resolve_default_local_branch(repo_root: &Path) -> String {
    default_local_branch_from(&RefFacts::read(repo_root).await)
}

fn default_local_branch_from(facts: &RefFacts) -> String {
    let origin_head = facts
        .origin_head
        .as_deref()
        .filter(|b| facts.local(b).is_some());
    origin_head
        .into_iter()
        .chain(["main", "master"])
        .find(|b| facts.local(b).is_some())
        .unwrap_or("main")
        .to_string()
}

#[derive(Debug, Default, PartialEq)]
pub struct RefFacts {
    shas: HashMap<String, String>,
    origin_head: Option<String>,
}

impl RefFacts {
    pub async fn read(repo_root: &Path) -> Self {
        let format = "--format=%(refname)%00%(objectname)%00%(symref)";
        let args = [
            "for-each-ref",
            format,
            "refs/heads/",
            "refs/remotes/origin/",
        ];
        match git_cmd(&args, repo_root).await {
            Ok(o) if o.status.success() => Self::parse(&String::from_utf8_lossy(&o.stdout)),
            _ => Self::default(),
        }
    }

    pub fn parse(stdout: &str) -> Self {
        let mut facts = Self::default();
        for line in stdout.lines() {
            let mut fields = line.split('\0');
            let (Some(name), Some(sha)) = (fields.next(), fields.next()) else {
                continue;
            };
            let symref = fields.next().unwrap_or("");
            if name == "refs/remotes/origin/HEAD" {
                facts.origin_head = symref
                    .strip_prefix("refs/remotes/origin/")
                    .map(str::to_string);
            } else {
                facts.shas.insert(name.to_string(), sha.to_string());
            }
        }
        facts
    }

    pub fn local(&self, branch: &str) -> Option<&str> {
        self.shas
            .get(&format!("refs/heads/{branch}"))
            .map(String::as_str)
    }

    fn remote(&self, branch: &str) -> Option<&str> {
        self.shas
            .get(&format!("refs/remotes/origin/{branch}"))
            .map(String::as_str)
    }
}

#[derive(Debug, PartialEq)]
pub enum DiffBase {
    Settled(String),
    LocalUnlessDiverged {
        local: String,
        remote_tracking: String,
    },
    PrimaryWorktreeHead,
}

pub fn diff_base_from(facts: &RefFacts) -> DiffBase {
    let local = default_local_branch_from(facts);
    let remote_tracking = format!("origin/{local}");
    if let Some(local_sha) = facts.local(&local) {
        return match facts.remote(&local) {
            Some(remote_sha) if remote_sha != local_sha => DiffBase::LocalUnlessDiverged {
                local,
                remote_tracking,
            },
            _ => DiffBase::Settled(local),
        };
    }
    if facts.remote(&local).is_some() {
        return DiffBase::Settled(remote_tracking);
    }
    match facts.origin_head.as_deref() {
        Some(name) if facts.remote(name).is_some() => DiffBase::Settled(format!("origin/{name}")),
        _ => DiffBase::PrimaryWorktreeHead,
    }
}

pub async fn default_diff_base(repo_root: &Path) -> String {
    match diff_base_from(&RefFacts::read(repo_root).await) {
        DiffBase::Settled(base) => base,
        DiffBase::LocalUnlessDiverged {
            local,
            remote_tracking,
        } => {
            if is_ancestor(repo_root, &remote_tracking, &local).await {
                local
            } else {
                remote_tracking
            }
        }
        // INVARIANT: Last resort (no origin, non-main/master default, e.g. a local
        // `trunk`): the PRIMARY worktree's tip commit. Deliberately NOT the
        // string `"HEAD"`. Inside a linked coding-agent worktree, `HEAD` is the
        // thread's OWN branch, so `HEAD...HEAD` would render an empty diff.
        DiffBase::PrimaryWorktreeHead => primary_worktree_head(repo_root)
            .await
            .unwrap_or_else(|| "HEAD".to_string()),
    }
}

async fn primary_worktree_head(repo_root: &Path) -> Option<String> {
    let o = git_cmd(&["worktree", "list", "--porcelain"], repo_root)
        .await
        .ok()?;
    if !o.status.success() {
        return None;
    }
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("HEAD ").map(str::to_owned))
}

/// INVARIANT: `true` if `git_ref` resolves to a commit in `repo_root`.
///
/// `or_unknown(false)`: both directions fail safely at its call site.
/// `worktree_add` either tries `-b` on an existing branch or checks out a
/// missing one, and git refuses loudly either way. Do NOT reuse this to gate a
/// destructive step: an unknown would read as "the ref is gone". A gate like
/// that wants the tri-state [`git_answer`] directly, so it can refuse.
pub async fn git_ref_exists(repo_root: &Path, git_ref: &str) -> bool {
    git_answer(&["rev-parse", "--verify", "--quiet", git_ref], repo_root)
        .await
        .or_unknown(false)
}

async fn is_ancestor(repo_root: &Path, ancestor: &str, descendant: &str) -> bool {
    git_answer(
        &["merge-base", "--is-ancestor", ancestor, descendant],
        repo_root,
    )
    .await
    .or_unknown(false)
}

const DEFAULT_BRANCH_CACHE_TTL: Duration = Duration::from_secs(60);

fn default_branch_cache() -> &'static Mutex<HashMap<PathBuf, (Instant, String)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lookup_default_branch_cache(key: &Path) -> Option<String> {
    let cache = default_branch_cache().lock().ok()?;
    let (stamped, branch) = cache.get(key)?;
    (stamped.elapsed() < DEFAULT_BRANCH_CACHE_TTL).then(|| branch.clone())
}

fn insert_default_branch_cache(key: PathBuf, branch: &str) {
    if let Ok(mut cache) = default_branch_cache().lock() {
        cache.insert(key, (Instant::now(), branch.to_string()));
    }
}

async fn read_origin_head_ref(repo_root: &Path) -> Option<String> {
    let o = git_cmd(&["symbolic-ref", "refs/remotes/origin/HEAD"], repo_root)
        .await
        .ok()?;
    if !o.status.success() {
        return None;
    }
    let full_ref = String::from_utf8_lossy(&o.stdout).trim().to_string();
    full_ref
        .strip_prefix("refs/remotes/origin/")
        .map(str::to_string)
}

/// INVARIANT: Free the paths of the Tier-3 temp merge pair a previous attempt left
/// behind. Apply's slow path calls it before it reuses them. The startup sweep
/// and the stranded-duty close call it before they null the row's merge
/// columns, the only pointer at the pair.
///
/// The pair may hold a resolver's work: uncommitted changes in the tree, or
/// commits neither main nor `change_branch` holds. A probe that could not
/// answer counts as work. Such work is kept on a *kept merge branch* first, so
/// only the tree is deleted. Every outcome is logged, and `Err` says what still
/// holds the paths.
pub async fn clear_temp_merge_state(
    repo: &Path,
    worktree: &Path,
    temp_branch: &str,
    change_branch: &str,
    tag: &str,
) -> Result<(), String> {
    // INVARIANT: A directory git does not confirm as its own tree resolves to the
    // enclosing repo, so no git call may run inside it.
    if worktree.exists() {
        match worktree_liveness(worktree).await {
            GitAnswer::Yes => {}
            GitAnswer::No => return Err(left_in_place(worktree, "it is not a git worktree")),
            GitAnswer::Unknown => return Err(check_again(worktree)),
        }
    }
    if temp_merge_state_holds_work(repo, worktree, temp_branch, change_branch).await {
        let stamp = chrono::Utc::now().timestamp_millis();
        keep_temp_merge_work(repo, worktree, temp_branch, stamp, tag).await?;
    }
    if remove_temp_merge_state(repo, &worktree.to_string_lossy(), temp_branch, tag).await {
        Ok(())
    } else {
        Err(format!(
            "Lucidos could not delete the temp merge pair at {}. Try Apply again.",
            worktree.display()
        ))
    }
}

fn left_in_place(worktree: &Path, why: &str) -> String {
    format!(
        "The previous merge attempt at {} may hold work, but {why}. Lucidos left it in place: \
         move or delete it by hand, then apply again.",
        worktree.display()
    )
}

fn check_again(worktree: &Path) -> String {
    format!(
        "Lucidos could not check the previous merge attempt at {}. Try Apply again.",
        worktree.display()
    )
}

async fn temp_merge_state_holds_work(
    repo: &Path,
    worktree: &Path,
    temp_branch: &str,
    change_branch: &str,
) -> bool {
    if worktree.exists() && crate::engine::worktree_removal::is_worktree_dirty(worktree).await {
        return true;
    }
    let temp_ref = format!("refs/heads/{temp_branch}");
    let branch_exists = git_answer(&["rev-parse", "--verify", "--quiet", &temp_ref], repo)
        .await
        .or_unknown(true);
    if !branch_exists {
        return false;
    }
    let main = default_local_branch(repo).await;
    git_answer_when_ok(
        &[
            "rev-list",
            "--count",
            &temp_ref,
            "--not",
            &main,
            change_branch,
        ],
        repo,
        |o| String::from_utf8_lossy(&o.stdout).trim() != "0",
    )
    .await
    .or_unknown(true)
}

/// INVARIANT: Delete a pair that holds no work: abort the merge, remove the temp
/// worktree, delete the temp branch. Returns whether both deletions landed.
/// It removes only the pair `MergeResolutionStarted` recorded, never the
/// thread's own worktree.
///
/// Already gone counts as gone. Most of the time the state IS half-cleared: a
/// previous pass removed the pair and then died before nulling the columns.
/// Reading git's refusal to delete a missing thing as a failure would print a
/// manual-cleanup warning on every boot, for nothing.
async fn remove_temp_merge_state(
    repo: &std::path::Path,
    worktree: &str,
    temp_branch: &str,
    tag: &str,
) -> bool {
    let _ = git_cmd(&["merge", "--abort"], std::path::Path::new(worktree)).await;
    let worktree_gone = match git_ran_ok(&["worktree", "remove", "--force", worktree], repo).await {
        Ok(()) => {
            log_legacy!("{} Removed temp merge worktree {}", tag, worktree);
            true
        }
        Err(_) if !std::path::Path::new(worktree).exists() => true,
        Err(e) => {
            log_legacy!(
                "{} Failed to remove temp merge worktree {}: {}",
                tag,
                worktree,
                e
            );
            false
        }
    };
    let branch_gone = match git_ran_ok(&["branch", "-D", temp_branch], repo).await {
        Ok(()) => {
            log_legacy!("{} Deleted temp merge branch {}", tag, temp_branch);
            true
        }
        Err(e) => {
            // INVARIANT: `or_unknown(true)` keeps an unanswered probe on the "still
            // there" side, so an unreachable git never buys a claim of
            // success.
            let still_there = git_answer(&["rev-parse", "--verify", "--quiet", temp_branch], repo)
                .await
                .or_unknown(true);
            if still_there {
                log_legacy!(
                    "{} Failed to delete temp merge branch {}: {}",
                    tag,
                    temp_branch,
                    e
                );
            }
            !still_there
        }
    };
    worktree_gone && branch_gone
}

pub const KEPT_MERGE_SUFFIX: &str = "-kept-";

/// INVARIANT: Keep a pair's work on a kept merge branch. Uncommitted changes become one
/// commit first, conflict markers included, since this branch never lands.
/// Then the temp branch is renamed, which frees its name.
///
/// Each step leaves a state the next clear finishes. A snapshot leaves the
/// work committed on the temp branch. A rename leaves a clean tree whose
/// branch is already kept, so the delete keeps the commits. A tree this cannot
/// keep whole is refused: one off its temp branch or holding a nested
/// repository, untouched, or one the snapshot does not clean.
async fn keep_temp_merge_work(
    repo: &Path,
    worktree: &Path,
    temp_branch: &str,
    stamp: i64,
    tag: &str,
) -> Result<(), String> {
    let temp_ref = format!("refs/heads/{temp_branch}");
    if worktree.exists() {
        let on_temp_branch = git_answer_with(&["symbolic-ref", "-q", "HEAD"], worktree, |o| {
            String::from_utf8_lossy(&o.stdout).trim() == temp_ref
        })
        .await;
        match on_temp_branch {
            GitAnswer::Yes => {}
            GitAnswer::No => {
                let why = format!("its tree is not on {temp_branch}");
                return Err(left_in_place(worktree, &why));
            }
            GitAnswer::Unknown => return Err(check_again(worktree)),
        }
        match holds_nested_repository(worktree).await {
            GitAnswer::No => {}
            GitAnswer::Yes => {
                let why = "it holds a nested git repository, such as an initialised submodule";
                return Err(left_in_place(worktree, why));
            }
            GitAnswer::Unknown => return Err(check_again(worktree)),
        }
        if crate::engine::worktree_removal::is_worktree_dirty(worktree).await {
            snapshot_uncommitted_work(worktree).await?;
        }
    }
    let branch_exists = git_answer(&["rev-parse", "--verify", "--quiet", &temp_ref], repo)
        .await
        .or_unknown(true);
    if branch_exists {
        let kept_branch = format!("{temp_branch}{KEPT_MERGE_SUFFIX}{stamp}");
        git_ran_ok(&["branch", "-m", temp_branch, &kept_branch], repo)
            .await
            .map_err(|e| {
                format!(
                    "Lucidos could not rename {temp_branch} to keep its work ({e}). Try Apply again."
                )
            })?;
        log_legacy!("{tag} Kept a temp merge pair's work on branch {kept_branch}");
    }
    Ok(())
}

/// INVARIANT: Whether `worktree` holds a nested repository: untracked, or a gitlink with
/// its own `.git`, such as an initialised submodule. A gitlink keeps only a
/// commit id, so deleting the tree would lose that repository's own work.
async fn holds_nested_repository(worktree: &Path) -> GitAnswer {
    let untracked = git_answer_when_ok(
        &["ls-files", "--others", "--exclude-standard", "-z"],
        worktree,
        |o| o.stdout.split(|b| *b == 0).any(|p| p.ends_with(b"/")),
    )
    .await;
    if untracked != GitAnswer::No {
        return untracked;
    }
    git_answer_when_ok(&["ls-files", "--stage", "-z"], worktree, |o| {
        o.stdout
            .split(|b| *b == 0)
            .filter_map(|entry| {
                let entry = String::from_utf8_lossy(entry);
                let (meta, path) = entry.split_once('\t')?;
                meta.starts_with("160000 ").then(|| path.to_string())
            })
            .any(|path| worktree.join(path).join(".git").exists())
    })
    .await
}

/// INVARIANT: Commit everything uncommitted in `worktree`. Judged by re-reading the
/// tree, not by exit codes: `git add -A` exits non-zero after staging all it
/// could, as `commit_worktree_or_err` documents.
async fn snapshot_uncommitted_work(worktree: &Path) -> Result<(), String> {
    let add = git_failure_reason(&["add", "-A"], worktree).await;
    let message = "Lucidos kept an unfinished merge attempt";
    let commit = git_failure_reason_env(
        &["commit", "--no-verify", "-m", message],
        worktree,
        &lucidos_identity_env(),
    )
    .await;
    match worktree_dirtiness(worktree).await {
        GitAnswer::No => Ok(()),
        GitAnswer::Unknown => Err(check_again(worktree)),
        GitAnswer::Yes => {
            let reasons: Vec<String> = [("git add -A", add), ("git commit", commit)]
                .into_iter()
                .filter_map(|(step, reason)| reason.map(|r| format!("{step}: {}", r.trim())))
                .collect();
            let detail = if reasons.is_empty() {
                String::new()
            } else {
                format!(" ({})", reasons.join("; "))
            };
            Err(left_in_place(
                worktree,
                &format!("a commit did not take all of its work{detail}"),
            ))
        }
    }
}
