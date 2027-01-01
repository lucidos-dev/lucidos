#[cfg(any(test, feature = "test-support"))]
pub use crate::core::repository_lock::WORKSPACE_REPO_MUTEX;
pub use crate::core::repository_lock::{
    lock_workspace_repo, MainLocks, WorkspaceRepoLock, MAIN_LOCKS,
};

use std::path::Path;
use std::time::Duration;

mod branch_name;
mod checkpoint;
mod commits;
mod exclude;
mod guarded;
mod harden_marker;
mod merge;
mod origin;
mod plan_approval;
mod plan_marker;
mod restart_detection;
mod review_coverage;
mod worktree;

pub use branch_name::*;
pub use checkpoint::*;
pub use commits::*;
pub use exclude::*;
pub use guarded::{check_landing_writes, git_alone_cannot_write};
pub use harden_marker::*;
pub use merge::*;
pub use origin::*;
pub use plan_approval::{
    approves as plan_approves, proposed_plan_binding, user_approved_plan_for,
    user_picked_plan_variant, ApprovalTarget, HumanInput, PlanApprovalError, PlanBinding,
};
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use plan_approval::{
    approves_target, binding_still_holds, picked_plan_variant, user_approved_plan,
};
pub use plan_marker::*;
pub use restart_detection::*;
pub use review_coverage::*;
pub use worktree::*;

pub use crate::core::git::{
    canonical_repo_root, git_cmd, git_cmd_call, git_cmd_env, git_cmd_env_timeout,
    git_cmd_kill_on_timeout, git_cmd_kill_on_timeout_with, git_common_dir, git_ran_ok,
    lucidos_identity_env, predict_merge_into_main, probe_merge, MergeProbe, GIT_TIMEOUT,
    WORKTREE_CHECKOUT_TIMEOUT,
};

/// INVARIANT: Answer to a yes/no question the engine asks git.
///
/// `Unknown` is the case that has to stay distinguishable: git could not be
/// asked at all, because it failed to spawn or exceeded [`GIT_TIMEOUT`]. That
/// is routine on a saturated host, and collapsing it into `No` is what emptied
/// a live coding-agent worktree on 2026-08-03. `git rev-parse` timed out, the
/// engine read the timeout as "this branch and this worktree are gone", and the
/// recovery path it took ran `git worktree remove --force` over the user's work.
///
/// So there is no `Into<bool>`, no `unwrap_or_default`, and no default default:
/// a caller collapsing the tri-state must name the side `Unknown` falls to via
/// [`GitAnswer::or_unknown`], in the open where a reviewer sees it. The rule
/// that side is chosen by: **an unanswered probe must never be the answer that
/// authorizes a destructive or discarding action** (see the failure-path
/// cleanup rule in `.claude/rules/rust.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitAnswer {
    Yes,
    No,
    Unknown,
}

impl GitAnswer {
    pub fn or_unknown(self, on_unknown: bool) -> bool {
        match self {
            GitAnswer::Yes => true,
            GitAnswer::No => false,
            GitAnswer::Unknown => on_unknown,
        }
    }

    pub fn is_unknown(self) -> bool {
        matches!(self, GitAnswer::Unknown)
    }
}

pub async fn git_answer(args: &[&str], dir: &Path) -> GitAnswer {
    git_answer_with(args, dir, |_| true).await
}

pub async fn git_answer_with(
    args: &[&str],
    dir: &Path,
    predicate: impl FnOnce(&std::process::Output) -> bool,
) -> GitAnswer {
    classify_git_answer(
        git_cmd(args, dir).await,
        predicate,
        GitAnswer::No,
        args,
        dir,
    )
}

/// INVARIANT: [`git_answer_with`] for commands whose non-zero exit is a FAILURE rather
/// than an answer, so it maps to `Unknown` alongside spawn errors and timeouts.
///
/// `git status --porcelain` is the canonical case: it exits non-zero when the
/// path is not a work tree at all (or when a hook or filter blows up, as
/// git-crypt does on a locked repo), which says nothing about whether there is
/// uncommitted work. Reading that as "not dirty" would let a caller conclude
/// there is nothing to lose.
pub async fn git_answer_when_ok(
    args: &[&str],
    dir: &Path,
    predicate: impl FnOnce(&std::process::Output) -> bool,
) -> GitAnswer {
    classify_git_answer(
        git_cmd(args, dir).await,
        predicate,
        GitAnswer::Unknown,
        args,
        dir,
    )
}

pub async fn has_unmerged_paths(dir: &Path) -> GitAnswer {
    git_answer_when_ok(&UNMERGED_PATHS_ARGS, dir, |o| !o.stdout.is_empty()).await
}

/// INVARIANT: Lists unmerged paths without touching the index: porcelain `git diff`
/// rewrites a stale index under `index.lock` whatever `GIT_OPTIONAL_LOCKS` says.
const UNMERGED_PATHS_ARGS: [&str; 3] = ["diff-files", "--name-only", "--diff-filter=U"];

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn classify_git_answer(
    result: Result<std::process::Output, String>,
    predicate: impl FnOnce(&std::process::Output) -> bool,
    on_nonzero: GitAnswer,
    args: &[&str],
    dir: &Path,
) -> GitAnswer {
    classify_git_answer_impl(result, predicate, on_nonzero, args, dir)
}

#[cfg(not(any(test, feature = "test-support")))]
fn classify_git_answer(
    result: Result<std::process::Output, String>,
    predicate: impl FnOnce(&std::process::Output) -> bool,
    on_nonzero: GitAnswer,
    args: &[&str],
    dir: &Path,
) -> GitAnswer {
    classify_git_answer_impl(result, predicate, on_nonzero, args, dir)
}

fn classify_git_answer_impl(
    result: Result<std::process::Output, String>,
    predicate: impl FnOnce(&std::process::Output) -> bool,
    on_nonzero: GitAnswer,
    args: &[&str],
    dir: &Path,
) -> GitAnswer {
    match result {
        Ok(o) if o.status.success() => {
            if predicate(&o) {
                GitAnswer::Yes
            } else {
                GitAnswer::No
            }
        }
        Ok(o) => {
            if on_nonzero.is_unknown() {
                log_legacy!(
                    "[Git] `git {}` failed in {}: {}. Treating as unknown, never as a no",
                    args.join(" "),
                    dir.display(),
                    String::from_utf8_lossy(&o.stderr).trim()
                );
            }
            on_nonzero
        }
        Err(e) => {
            log_legacy!(
                "[Git] cannot answer `git {}` in {}: {}. Treating as unknown, never as a no",
                args.join(" "),
                dir.display(),
                e
            );
            GitAnswer::Unknown
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub const LOCK_FILE_RETRIES: u32 = 20;
#[cfg(not(any(test, feature = "test-support")))]
const LOCK_FILE_RETRIES: u32 = 20;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub const LOCK_FILE_BACKOFF: Duration = Duration::from_millis(50);
#[cfg(not(any(test, feature = "test-support")))]
const LOCK_FILE_BACKOFF: Duration = Duration::from_millis(50);

/// INVARIANT: `true` when a failed git invocation lost the race for one of the repo's lock
/// files rather than failing on its own merits. git names the lock it could not
/// take, and any of them can be the contended one:
///
/// ```text
/// fatal: Unable to create '<repo>/.git/index.lock': File exists.
/// error: cannot lock ref 'refs/heads/main': Unable to create '<repo>/.git/refs/heads/main.lock': File exists.
/// ```
///
/// Both halves are load-bearing. The quoted `.lock'` keeps this off an unrelated
/// failure that merely mentions a file called `Cargo.lock`. `File exists` is the
/// collision itself, since git prints `strerror` after the lock path. A
/// PERSISTENT reason for not creating it says so there (`Permission denied`, a
/// read-only disk). That must fail on the first attempt, rather than burn the
/// retry budget. The git2 side of the same question is
/// `core::is_transient_repo_contention`.
pub fn is_lock_file_collision(stderr: &str) -> bool {
    stderr.contains(".lock'") && stderr.contains("File exists")
}

/// INVARIANT: Like [`git_cmd`], but waits out a concurrent holder of a repo lock file
/// instead of failing on the collision.
///
/// A workspace repo has TWO independent writers: the shell `git` calls in this
/// module, and libgit2 through `ArtifactManager` (artifact writes, the
/// `commit_all_dirty` auto-commit after a script run). A git lock is not a
/// waiting lock, so whoever loses errors out immediately. A command that MUST
/// land (the working-tree sync after `main` moves) therefore has to retry, or a
/// routine millisecond-long collision leaves the repo in whatever half-state
/// the loss interrupted.
///
/// Only a lock collision is retried. Every other failure, and every transport
/// error, is returned verbatim on the first attempt.
pub async fn git_cmd_await_lock_file(
    args: &[&str],
    dir: &Path,
) -> Result<std::process::Output, String> {
    let mut attempt = 0;
    loop {
        let output = git_cmd(args, dir).await?;
        if output.status.success() || attempt == LOCK_FILE_RETRIES {
            return Ok(output);
        }
        if !is_lock_file_collision(&String::from_utf8_lossy(&output.stderr)) {
            return Ok(output);
        }
        attempt += 1;
        tokio::time::sleep(LOCK_FILE_BACKOFF).await;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod common;
