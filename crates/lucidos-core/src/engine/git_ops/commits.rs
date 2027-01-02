use super::*;
use std::path::Path;

pub async fn current_head_sha(worktree_path: &Path) -> Option<String> {
    let output = git_cmd(&["rev-parse", "HEAD"], worktree_path).await.ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

pub async fn branch_head_sha(repo_root: &Path, branch_name: &str) -> Option<String> {
    let output = git_cmd(&["rev-parse", branch_name], repo_root).await.ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// INVARIANT: The repo's **root-commit SHA** — the hash of its initial (parent-less) commit
/// (`git rev-list --max-parents=0 HEAD`). This is intrinsic to the git history:
/// it survives moving, renaming, and re-cloning the checkout, so it is the basis
/// of a repository's deterministic identity (see `core::repositories::deterministic_id`).
/// A history with multiple root commits (merged-in unrelated histories) yields
/// several — we pick the lexically-smallest for a stable, order-independent
/// answer and log the multi-root case. Returns `None` when the repo has no
/// commits yet or git fails; callers fall back to a path-derived id.
pub async fn root_commit_sha(repo_root: &Path) -> Option<String> {
    let output = git_cmd(&["rev-list", "--max-parents=0", "HEAD"], repo_root)
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut roots: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if roots.len() > 1 {
        log_legacy!(
            "[GitOps] {} root commits at {} — using lexically-smallest for stable repo id",
            roots.len(),
            repo_root.display()
        );
    }
    roots.sort();
    roots.into_iter().next()
}

pub enum MainTree {
    Clean,
    Data,
    Blocked,
}

/// Only plan files qualify for automatic commits outside the workspace gate.
pub async fn auto_commit_safe_files_if_dirty(held: &WorkspaceRepoLock, repo_root: &Path) -> bool {
    ensure_head_on_main(held, repo_root).await;
    !matches!(check_main_tree(held, repo_root).await, MainTree::Clean)
}

/// Classify every blocking path before touching the index. Only the workspace can commit `Data`.
pub async fn check_main_tree(_held: &WorkspaceRepoLock, repo_root: &Path) -> MainTree {
    let output = match git_cmd(
        &["--no-optional-locks", "status", "--porcelain", "-z"],
        repo_root,
    )
    .await
    {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            log_legacy!(
                "[GitOps] auto_commit_safe_files_if_dirty: git status exited non-zero at {}: {}. Reporting dirty, never clean",
                repo_root.display(),
                String::from_utf8_lossy(&o.stderr).trim()
            );
            return MainTree::Blocked;
        }
        Err(e) => {
            log_legacy!(
                "[GitOps] auto_commit_safe_files_if_dirty: git status failed at {}: {}. Reporting dirty, never clean",
                repo_root.display(),
                e
            );
            return MainTree::Blocked;
        }
    };
    let status = String::from_utf8_lossy(&output.stdout);
    let mut dirty_files = Vec::new();
    let mut add_paths = Vec::new();
    let mut unstaged_only = true;
    let mut entries = status.split_terminator('\0');
    while let Some(entry) = entries.next() {
        if !porcelain_line_blocks_merge(entry) {
            continue;
        }
        let Some(path) = entry.get(3..) else {
            return MainTree::Blocked;
        };
        let xy = &entry.as_bytes()[..2];
        if xy.contains(&b'U') || matches!(xy, b"AA" | b"DD") {
            return MainTree::Blocked;
        }
        unstaged_only &= xy[0] == b' ';
        dirty_files.push(path);
        add_paths.push(path);
        // With -z a rename or copy lists the destination first, then the source.
        if xy.iter().any(|c| matches!(c, b'R' | b'C')) {
            let Some(from) = entries.next() else {
                return MainTree::Blocked;
            };
            dirty_files.push(from);
        }
    }
    if dirty_files.is_empty() {
        return MainTree::Clean;
    }
    let auto_committable = dirty_files.iter().all(|f| is_plan_file(f));
    if auto_committable {
        let mut add_args: Vec<&str> = vec!["add", "--"];
        add_args.extend(add_paths.iter());
        let commit_args = ["commit", "-m", "chore: commit docs changes"];
        // INVARIANT: Check status after both commands. A failed commit can mean
        // another writer already committed the same files.
        for args in [add_args.as_slice(), commit_args.as_slice()] {
            match git_cmd(args, repo_root).await {
                Ok(o) if o.status.success() => {}
                Ok(o) => log_legacy!(
                    "[Git] auto-commit of {:?}: `git {}` exited non-zero: {}",
                    dirty_files,
                    args.join(" "),
                    String::from_utf8_lossy(&o.stderr).trim()
                ),
                Err(e) => log_legacy!(
                    "[Git] auto-commit of {:?}: could not run `git {}`: {}",
                    dirty_files,
                    args.join(" "),
                    e
                ),
            }
        }
        let blocked = match git_cmd(&["status", "--porcelain"], repo_root).await {
            Ok(o) if o.status.success() => {
                let still_dirty = String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(porcelain_line_blocks_merge);
                if still_dirty {
                    log_legacy!(
                        "[Git] auto-commit of {:?} did not land. Reporting dirty, never clean",
                        dirty_files
                    );
                } else {
                    log_legacy!("[Git] Auto-committed dirty files: {:?}", dirty_files);
                }
                still_dirty
            }
            Ok(o) => {
                log_legacy!(
                    "[Git] auto-commit re-check: git status exited non-zero: {}. Reporting dirty, never clean",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                true
            }
            Err(e) => {
                log_legacy!(
                    "[Git] auto-commit re-check: git status failed: {e}. Reporting dirty, never clean"
                );
                true
            }
        };
        return if blocked {
            MainTree::Blocked
        } else {
            MainTree::Clean
        };
    }
    // The data writer rebuilds the index from HEAD. Never give it staged work.
    if unstaged_only
        && dirty_files
            .iter()
            .all(|path| path.starts_with("data/") || is_plan_file(path))
    {
        MainTree::Data
    } else {
        MainTree::Blocked
    }
}

fn porcelain_line_blocks_merge(line: &str) -> bool {
    line.len() >= 4 && !line.starts_with("??")
}

pub const AUTO_COMMIT_FALLBACK_SUBJECT: &str = "chore: auto-commit coding agent changes";

fn is_internal_auto_commit(subject: &str) -> bool {
    matches!(
        subject,
        AUTO_COMMIT_FALLBACK_SUBJECT
            | "Coding agent changes (auto-committed)"
            | "Coding agent changes (recovered after restart)"
            | "Coding agent changes (pre-merge auto-commit)"
            | "Coding agent changes (post-merge auto-commit)"
            | "Claude Code changes (auto-committed)"
            | "Claude Code changes (recovered after restart)"
            | "Claude Code changes (pre-merge auto-commit)"
            | "Claude Code changes (post-merge auto-commit)"
    )
}

async fn commit_subjects(repo_root: &Path, log_args: &[&str]) -> Vec<String> {
    let mut args = vec!["log", "--no-merges", "--format=%s"];
    args.extend_from_slice(log_args);
    match git_cmd(&args, repo_root).await {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty() && !is_internal_auto_commit(l))
            .map(|l| l.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

pub async fn commits_in_range(repo_root: &Path, pre_sha: &str, post_sha: &str) -> Vec<String> {
    if pre_sha == post_sha {
        return Vec::new();
    }
    let range = format!("{}..{}", pre_sha, post_sha);
    commit_subjects(repo_root, &["--reverse", &range]).await
}

pub async fn describe_branch_changes(
    repo_root: &Path,
    range_arg: &str,
    fallback: &str,
    suffix: Option<&str>,
) -> String {
    let subjects = commit_subjects(repo_root, &[range_arg]).await;

    let base = if subjects.is_empty() {
        fallback.to_string()
    } else {
        subjects.join("\n")
    };

    match suffix {
        Some(s) => format!("{} ({})", base, s),
        None => base,
    }
}

pub async fn local_branch_exists(repo_root: &Path, branch_name: &str) -> GitAnswer {
    git_answer(
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{}", branch_name),
        ],
        repo_root,
    )
    .await
}

/// INVARIANT: The one local branch whose history contains `sha`, ignoring `excluded` (the
/// default branch, which contains the commit once the work is merged).
///
/// Pass the LOCAL default branch, not just whatever `default_diff_base`
/// returned: that resolves to `origin/<default>` when the local default has
/// diverged, and `for-each-ref refs/heads/` lists local branches only, so
/// excluding the remote-tracking name alone leaves the local default eligible.
/// A thread whose work was merged and whose branch was then deleted would come
/// back as the default branch itself.
///
/// This answers "where did this thread's work end up" from git rather than from
/// a name recorded when the session started. The tracked name goes stale the
/// moment a skill inside the repo runs `git branch -m`, and unlike the live
/// session paths there is no worktree left to ask once it has been reclaimed:
/// the thread's last known commit is then the only handle on its work.
///
/// Returns `None` when nothing contains the commit (the branch was deleted) and
/// when SEVERAL branches do (someone branched off the work, so which one the
/// thread meant is genuinely ambiguous). Both cases are for the caller to report
/// honestly rather than guess at.
///
/// Containment is deliberately the whole test, with no rename evidence
/// required. A sole containing branch can be a sibling the agent cut from the
/// tracked branch before deleting it, rather than the tracked branch renamed,
/// and that branch may carry commits this thread never made. Two reasons that
/// is the right answer anyway: this feeds a READ-ONLY view whose response names
/// the branch it resolved, so nothing is claimed about provenance and nothing
/// destructive is authorized; and the live path it stands in for
/// (`diff_via_worktree`, which diffs `base...HEAD`) has exactly the same
/// property, so demanding more here would make the two disagree about the same
/// repository. Requiring a reflog rename record instead, the way branch
/// adoption does when it retargets a whole SESSION, would answer the ordinary
/// `git checkout -b` case with "no diff" rather than the diff sitting right
/// there. See `docs/code-review-priors.md`.
pub async fn sole_branch_containing(
    repo_root: &Path,
    sha: &str,
    excluded: &[&str],
) -> Option<String> {
    let out = git_cmd(
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "--contains",
            sha,
            "refs/heads/",
        ],
        repo_root,
    )
    .await
    .ok()?;
    if !out.status.success() {
        log_legacy!(
            "[Git] for-each-ref --contains {} failed: {}",
            sha,
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let candidates: Vec<&str> = stdout
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !excluded.contains(l))
        .collect();
    match candidates.as_slice() {
        [only] => Some((*only).to_string()),
        [] => None,
        [first, second, ..] => {
            log_legacy!(
                "[Git] {} is contained by more than one branch ({}, {}, ...), refusing to guess",
                sha,
                first,
                second
            );
            None
        }
    }
}

pub async fn has_branch_commits(repo_root: &Path, branch_name: &str) -> bool {
    let base = default_local_branch(repo_root).await;
    let range = format!("{}..{}", base, branch_name);
    match git_cmd(&["log", "--oneline", &range], repo_root).await {
        Ok(o) if o.status.success() => !o.stdout.is_empty(),
        Ok(o) => {
            log_legacy!(
                "[Git] git log failed for branch {}: {}",
                branch_name,
                String::from_utf8_lossy(&o.stderr).trim()
            );
            true
        }
        Err(e) => {
            log_legacy!("[Git] git log failed for branch {}: {}", branch_name, e);
            true
        }
    }
}

/// INVARIANT: Get the list of changed files between the branch's diff base and the branch
/// (three-dot merge-base diff). The base is `default_diff_base` — the SAME ref
/// the Diff button diffs against (`origin/<default>` when the local default
/// branch has diverged, otherwise the local default) — so the
/// branch-work gate this feeds and the diff the button renders can
/// never disagree. Using the local default directly here was the
/// `example-repo` migration bug: a branch whose commits already live on
/// `origin/main` but not on a force-rewritten local `main` showed 53 changed
/// files against local `main` yet 0 against `origin/main`, lighting the Diff
/// button on an empty diff.
///
/// Strips engine-injected paths — see `is_engine_injected_path` for rationale.
///
/// Errors are swallowed into an empty list, which is safe for every caller that
/// only asks "is there something to propose here?" — a git hiccup then simply
/// skips a proposal that the next idle re-tries. It is NOT safe for a caller
/// that *writes* the empty answer somewhere durable: use
/// [`branch_changed_files_checked`] there.
pub async fn branch_changed_files(repo_root: &Path, branch_name: &str) -> Vec<String> {
    branch_changed_files_checked(repo_root, branch_name)
        .await
        .unwrap_or_default()
}

/// INVARIANT: [`branch_changed_files`] that distinguishes "git says the diff is empty"
/// from "git could not answer". Fails on spawn failure, the 30s timeout, and a
/// non-zero exit (a deleted/renamed branch ref is the common one).
///
/// The distinction is load-bearing for `reconcile_emptied_pending_change`,
/// which zeroes a pending change's file list from this answer: taking a
/// transient git failure as "no changes" would wipe the recorded file list of
/// work still sitting on the branch.
pub async fn branch_changed_files_checked(
    repo_root: &Path,
    branch_name: &str,
) -> Result<Vec<String>, String> {
    let base = default_diff_base(repo_root).await;
    let range = format!("{}...{}", base, branch_name);
    changed_files_in_range(repo_root, &range).await
}

pub async fn changed_files_in_range(repo_root: &Path, range: &str) -> Result<Vec<String>, String> {
    let out = git_cmd(&["diff", "--no-renames", "--name-only", range], repo_root).await?;
    if !out.status.success() {
        return Err(format!(
            "git diff --name-only {} failed: {}",
            range,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !crate::engine::worktree_artifacts::is_engine_injected_path(l))
        .map(|l| l.to_string())
        .collect())
}

/// INVARIANT: Check whether a branch carries authored (non-merge) commits that aren't yet
/// on main. Stricter than `has_branch_commits`, which counts *all* commits ahead
/// of main — including merge commits.
///
/// The distinction matters after an apply: when a branch's work is merged into
/// main and the engine then back-merges main *into* the branch (conflict
/// recovery), the branch is left with a merge commit ahead of main and a
/// criss-crossed history with two merge bases. `has_branch_commits` is fooled by
/// that merge commit (TRUE), and the three-dot `branch_changed_files` base
/// regresses to the original fork point, re-surfacing the already-applied files
/// as a phantom diff — so the startup recovery sweep re-proposed the
/// already-applied change as a new pending change (real thread `bb9e68d6`).
///
/// A coding-agent worktree only ever produces *authored* work as non-merge
/// commits (the agent's edits) — merge commits on the branch are exclusively
/// engine-generated back-merges. So "has a non-merge commit not in main" is the
/// honest test for "is there real un-applied work here".
///
/// Uses the same `default_local_branch` base as `has_branch_commits` (the gate
/// it replaces); on git error it defaults to TRUE so a transient failure never
/// silently swallows a real proposal — the empty-`branch_changed_files` check
/// downstream is the second guard.
pub async fn has_unmerged_authored_commits(repo_root: &Path, branch_name: &str) -> bool {
    let base = default_local_branch(repo_root).await;
    let range = format!("{}..{}", base, branch_name);
    match git_cmd(&["rev-list", "--no-merges", "--count", &range], repo_root).await {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u64>()
            .map(|n| n > 0)
            .unwrap_or(true),
        Ok(o) => {
            log_legacy!(
                "[Git] git rev-list --no-merges failed for branch {}: {}",
                branch_name,
                String::from_utf8_lossy(&o.stderr).trim()
            );
            true
        }
        Err(e) => {
            log_legacy!(
                "[Git] git rev-list --no-merges failed for branch {}: {}",
                branch_name,
                e
            );
            true
        }
    }
}

pub async fn proposal_files_for_branch(repo_root: &Path, branch_name: &str) -> Option<Vec<String>> {
    if !has_unmerged_authored_commits(repo_root, branch_name).await {
        return None;
    }
    let files = branch_changed_files(repo_root, branch_name).await;
    if files.is_empty() {
        None
    } else {
        Some(files)
    }
}

pub async fn git_failure_reason(args: &[&str], dir: &Path) -> Option<String> {
    git_failure_reason_env(args, dir, &[]).await
}

pub async fn git_failure_reason_env(
    args: &[&str],
    dir: &Path,
    envs: &[(&str, &std::ffi::OsStr)],
) -> Option<String> {
    match git_cmd_env(args, dir, envs).await {
        Ok(o) if o.status.success() => None,
        Ok(o) => Some(format!(
            "{} {}",
            String::from_utf8_lossy(&o.stdout).trim(),
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => Some(e),
    }
}

/// INVARIANT: Stage all changes and commit them with `message`, then confirm it landed.
///
/// Every apply path commits through this before it merges, because merging
/// past a dropped commit publishes only part of the change. `Err` means work
/// is still uncommitted, or git could not say.
///
/// Neither exit code answers that, so this tries both writes and re-reads
/// `git status`, as `auto_commit_safe_files_if_dirty` does. `git add -A` exits
/// non-zero after staging all it could. `git commit` does too when a sibling
/// apply committed first. Trusting either code refuses Apply forever on a
/// state that never changes.
///
/// A dirty submodule's own content is not counted: the superproject cannot
/// commit it, so counting it would refuse every Apply on that worktree.
///
/// `Ok(false)` when the worktree was already clean. `Err` when an unfinished
/// merge left a path holding conflict markers, which `git add -A` would commit.
pub async fn commit_worktree_or_err(worktree_path: &Path, message: &str) -> Result<bool, String> {
    let dirty = uncommitted_paths(worktree_path).await?;
    if dirty.is_empty() {
        return Ok(false);
    }
    let conflicted = conflicted_paths(worktree_path).await?;
    if !conflicted.is_empty() {
        return Err(merge_conflicts_reason(&conflicted));
    }
    stage_and_commit(worktree_path, message, None).await?;
    Ok(true)
}

fn merge_conflicts_reason(paths: &[String]) -> String {
    format!(
        "{} path(s) still hold merge conflict markers ({}). Resolve or abort the merge first",
        paths.len(),
        paths.join(", ")
    )
}

async fn stage_and_commit(
    worktree_path: &Path,
    message: &str,
    trace: Option<&tempfile::NamedTempFile>,
) -> Result<(), String> {
    let add = git_failure_reason(&["add", "-A"], worktree_path).await;
    let env = trace
        .filter(|_| add.is_none())
        .map(|file| ("GIT_TRACE2_EVENT", file.path().as_os_str()));
    let commit =
        git_failure_reason_env(&["commit", "-m", message], worktree_path, env.as_slice()).await;
    let left = uncommitted_paths(worktree_path).await?;
    if left.is_empty() {
        return Ok(());
    }
    let reasons: Vec<String> = [("git add -A", add), ("git commit", commit)]
        .into_iter()
        .filter_map(|(step, reason)| reason.map(|r| format!("{step}: {}", r.trim())))
        .collect();
    Err(format!(
        "{} path(s) still uncommitted ({}). {}",
        left.len(),
        left.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
        reasons.join("; ")
    ))
}

async fn uncommitted_paths(worktree_path: &Path) -> Result<Vec<String>, String> {
    let status = git_cmd(
        &[
            "status",
            "--porcelain",
            "--ignore-submodules=dirty",
            "--untracked-files=normal",
        ],
        worktree_path,
    )
    .await?;
    if !status.status.success() {
        return Err(format!(
            "git status --porcelain failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&status.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect())
}

/// INVARIANT: The paths an unfinished merge in `worktree_path` leaves holding conflict
/// markers, or `Err` when git cannot say. `git add` marks a path resolved with
/// whatever it holds, so a staged path counts during a merge, not only an
/// unmerged one.
///
/// A path the agent already fixed in place is not listed, so committing it
/// still finishes the merge. Neither is a directory (a submodule conflict).
/// An unmerged binary file is listed: git writes no markers into one, so
/// `git add -A` would commit one side as the resolution. A file that cannot
/// be read is listed, because "could not look" must not publish markers.
/// `-z` keeps a path with a space or a non-ASCII byte unquoted.
async fn conflicted_paths(worktree_path: &Path) -> Result<Vec<String>, String> {
    let unmerged = git_paths(
        &[&super::UNMERGED_PATHS_ARGS[..], &["-z"]].concat(),
        worktree_path,
    )
    .await?;
    let mut candidates = unmerged.clone();
    let merging = git_cmd(
        &["rev-parse", "-q", "--verify", "MERGE_HEAD"],
        worktree_path,
    )
    .await?
    .status
    .success();
    if merging {
        candidates.extend(
            git_paths(
                &["diff", "--cached", "--name-only", "--diff-filter=d", "-z"],
                worktree_path,
            )
            .await?,
        );
        candidates.sort();
        candidates.dedup();
    }
    Ok(candidates
        .into_iter()
        .filter(|path| {
            let full = worktree_path.join(path);
            match std::fs::read(&full) {
                Ok(bytes) => {
                    has_conflict_markers(&bytes) || (bytes.contains(&0) && unmerged.contains(path))
                }
                Err(_) if full.is_dir() => false,
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            }
        })
        .collect())
}

async fn git_paths(args: &[&str], worktree_path: &Path) -> Result<Vec<String>, String> {
    let out = git_cmd(args, worktree_path).await?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

fn has_conflict_markers(bytes: &[u8]) -> bool {
    let is_marker = |line: &[u8], marker: u8| {
        let run = line.iter().take_while(|b| **b == marker).count();
        run >= 7 && matches!(line.get(run), None | Some(b' ' | b'\r'))
    };
    bytes
        .split(|b| *b == b'\n')
        .any(|line| is_marker(line, b'<') || is_marker(line, b'>'))
}

/// INVARIANT: Repo-relative paths that are dirty in `worktree_path`, from
/// `git status --porcelain`. Empty means a clean tree.
///
/// The apply paths `git add -A` before merging, so a dirty file is a file that
/// WILL land on main. A caller asking "what does this branch put on main?"
/// therefore needs this alongside the committed diff, and
/// `branch_changed_files_checked` alone under-reports it.
///
/// `Err` when git cannot answer, never an empty list. The one caller is the
/// bounded security-fix bound, which must fail closed.
///
/// `-z` because it emits raw bytes: no `core.quotePath` escaping and no quoting
/// of a path with a space. Its record shape needs care, though. An ordinary
/// record is `XY <path>`, but a rename or copy emits its ORIGIN as a SECOND
/// record carrying NO status prefix. Stripping three bytes off that one would
/// mangle the path, and could panic on a multi-byte boundary.
pub async fn worktree_dirty_files(worktree_path: &Path) -> Result<Vec<String>, String> {
    let out = git_cmd(&["status", "--porcelain", "-z"], worktree_path).await?;
    if !out.status.success() {
        return Err(format!(
            "git status --porcelain failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut records = raw.split('\0');
    let mut files = Vec::new();
    while let Some(record) = records.next() {
        // INVARIANT: `get`, not `[3..]`: a non-UTF-8 filename lossily converts to U+FFFD,
        // so byte 3 need not be a char boundary and slicing would panic.
        // `.claude/rules/rust.md` bans the index form outright.
        let Some(path) = record.get(3..).filter(|p| !p.is_empty()) else {
            continue;
        };
        let carries_origin = record.starts_with('R') || record.starts_with('C');
        files.push(path.to_string());
        if carries_origin {
            if let Some(origin) = records.next().filter(|o| !o.is_empty()) {
                files.push(origin.to_string());
            }
        }
    }
    Ok(files)
}

pub async fn git_commit_no_edit(worktree_path: &Path) -> Result<(), String> {
    let out = git_cmd(&["commit", "--no-edit"], worktree_path).await?;
    if !out.status.success() {
        return Err(format!(
            "git commit --no-edit failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum AutoCommitOutcome {
    Clean,
    Committed,
    SkippedConflicts(Vec<String>),
    HookRejected(String),
    Failed(String),
}

impl AutoCommitOutcome {
    pub fn failure_reason(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Clean | Self::Committed => None,
            Self::SkippedConflicts(paths) => Some(merge_conflicts_reason(paths).into()),
            Self::HookRejected(reason) | Self::Failed(reason) => Some(reason.as_str().into()),
        }
    }
}

/// INVARIANT: Unreviewed edits never inherit the previous commit's harden certificate.
pub async fn auto_commit_preserving_marker(
    pool: &sqlx::PgPool,
    worktree_path: &Path,
    repo_root: &Path,
    branch_name: &str,
    message: &str,
) -> AutoCommitOutcome {
    auto_commit_worktree(pool, worktree_path, repo_root, branch_name, message, false).await
}

/// Observe a hook veto so a live agent can repair its commit.
pub async fn auto_commit_for_hook_repair(
    pool: &sqlx::PgPool,
    worktree_path: &Path,
    repo_root: &Path,
    branch_name: &str,
    message: &str,
) -> AutoCommitOutcome {
    auto_commit_worktree(pool, worktree_path, repo_root, branch_name, message, true).await
}

async fn auto_commit_worktree(
    pool: &sqlx::PgPool,
    worktree_path: &Path,
    repo_root: &Path,
    branch_name: &str,
    message: &str,
    trace_hook: bool,
) -> AutoCommitOutcome {
    let outcome = try_auto_commit(
        pool,
        worktree_path,
        repo_root,
        branch_name,
        message,
        trace_hook,
    )
    .await;
    if let Some(reason) = outcome.failure_reason() {
        log!(
            "[Git] Auto-commit failed in {}: {}",
            lucidos_diagnostic_log::private(worktree_path.display()),
            lucidos_diagnostic_log::private(reason)
        );
    }
    outcome
}

pub async fn worktree_has_committable_changes(worktree_path: &Path) -> Result<bool, String> {
    Ok(!uncommitted_paths(worktree_path).await?.is_empty())
}

// INVARIANT: Only a veto from this commit's own hook warrants repair. Nested Git commands
// share the trace file and reuse child IDs. Neither stderr nor hook presence proves a veto.
fn commit_hook_rejected(trace: &tempfile::NamedTempFile) -> bool {
    use std::io::{BufRead, BufReader, Read};
    const MAX_TRACE_BYTES: u64 = 4 * 1024 * 1024;
    let mut session = None;
    let mut hook = None;
    for line in BufReader::new(trace.as_file().take(MAX_TRACE_BYTES))
        .lines()
        .map_while(Result::ok)
    {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(sid) = event["sid"].as_str() else {
            continue;
        };
        if session.is_none() && event["event"] == "version" {
            session = Some(sid.to_owned());
        }
        if session.as_deref() != Some(sid) {
            continue;
        }
        let Some(child) = event["child_id"].as_u64() else {
            continue;
        };
        match event["event"].as_str() {
            Some("child_start")
                if event["child_class"] == "hook"
                    && matches!(
                        event["hook_name"].as_str(),
                        Some("pre-commit" | "prepare-commit-msg" | "commit-msg")
                    ) =>
            {
                hook = Some(child)
            }
            Some("child_exit") if hook == Some(child) => {
                if event["code"].as_i64().is_some_and(|code| code > 0) {
                    return true;
                }
                hook = None;
            }
            _ => {}
        }
    }
    false
}

async fn try_auto_commit(
    pool: &sqlx::PgPool,
    worktree_path: &Path,
    repo_root: &Path,
    branch_name: &str,
    message: &str,
    trace_hook: bool,
) -> AutoCommitOutcome {
    match worktree_has_committable_changes(worktree_path).await {
        Ok(false) => return AutoCommitOutcome::Clean,
        Ok(true) => {}
        Err(reason) => return AutoCommitOutcome::Failed(reason),
    }
    match conflicted_paths(worktree_path).await {
        Ok(paths) if !paths.is_empty() => return AutoCommitOutcome::SkippedConflicts(paths),
        Ok(_) => {}
        Err(reason) => return AutoCommitOutcome::Failed(reason),
    }
    let old_head = current_head_sha(worktree_path).await;
    let certificate = HardenCertificate::load(pool, repo_root, branch_name).await;
    let trace = trace_hook
        .then(tempfile::NamedTempFile::new)
        .and_then(|result| match result {
            Ok(file) => Some(file),
            Err(e) => {
                log!(
                    "[Git] Cannot trace hooks for automatic repair: {}",
                    lucidos_diagnostic_log::private(e)
                );
                None
            }
        });
    if let Err(reason) = stage_and_commit(worktree_path, message, trace.as_ref()).await {
        if trace.as_ref().is_some_and(commit_hook_rejected) {
            return AutoCommitOutcome::HookRejected(reason);
        }
        return AutoCommitOutcome::Failed(reason);
    }
    if let (Some(old_head), Some(cert)) = (old_head, certificate) {
        if cert.covers(&old_head, HardenTier::Fast) {
            restamp_after_plan_only_commit(
                pool,
                worktree_path,
                repo_root,
                branch_name,
                &old_head,
                cert.tier(),
            )
            .await;
        }
    }
    AutoCommitOutcome::Committed
}

async fn restamp_after_plan_only_commit(
    pool: &sqlx::PgPool,
    worktree_path: &Path,
    repo_root: &Path,
    branch_name: &str,
    old_head: &str,
    tier: HardenTier,
) {
    let Some(new_head) = current_head_sha(worktree_path).await else {
        return;
    };
    if new_head == old_head {
        return;
    }
    if branch_head_sha(repo_root, branch_name).await.as_deref() != Some(new_head.as_str()) {
        return;
    }
    let range = format!("{old_head}..{new_head}");
    let Ok(committed) = changed_files_in_range(worktree_path, &range).await else {
        return;
    };
    if !committed.iter().all(|path| is_plan_file(path)) {
        log_legacy!(
            "[Git] Not re-stamping harden marker on {} after auto-commit: {} non-plan file(s) changed",
            branch_name,
            committed.len()
        );
        return;
    }
    if let Err(e) = record_hardened(pool, repo_root, branch_name, &new_head, tier).await {
        log_legacy!(
            "[Git] Failed to re-stamp hardened_branches for {}: {}",
            branch_name,
            e
        );
    } else {
        log_legacy!("[Git] Re-stamped harden marker after plan-only auto-commit");
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum NoCommitsRecovery {
    AutoCommitted,
    LegitimateNoOp,
    AlreadyApplied,
}

/// INVARIANT: Does main's history contain any commit touching at least one of `change_files`?
///
/// Used to distinguish "branch's work was already merged into main" (no-op) from
/// "branch never produced any commits for the referenced files" (corruption).
/// Files referenced by an applied change should always have a corresponding commit
/// somewhere on main, even if the file was later deleted.
///
/// Read-only — unlike [`recover_no_commits_branch`] it never auto-commits the
/// worktree, so `apply_now`'s already-merged check can call it without risking a
/// commit that a subsequent failure-path `reset --hard` would destroy.
///
/// `or_unknown(false)`: a `true` here concludes the work is already on main and
/// resolves the change as a no-op, which is the direction that silently drops
/// it. An unanswered probe therefore reads as "not applied", and the caller
/// surfaces a loud recovery error the user can retry.
pub async fn main_history_touches_files(repo_root: &Path, change_files: &[String]) -> bool {
    if change_files.is_empty() {
        return false;
    }
    let base = default_local_branch(repo_root).await;
    let mut args: Vec<String> = vec![
        "log".to_string(),
        "--oneline".to_string(),
        "-1".to_string(),
        base,
        "--".to_string(),
    ];
    args.extend(change_files.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git_answer_with(&arg_refs, repo_root, |o| !o.stdout.is_empty())
        .await
        .or_unknown(false)
}

/// INVARIANT: When `has_branch_commits` returned false, decide what to do about it.
///
/// Behaviour:
///   - If a worktree exists for the branch with uncommitted work, auto-commit it.
///     This rescues the silent-data-loss case where CC left staged-but-uncommitted
///     work on a branch ref that still points at the merge base.
///   - Re-check whether the branch now has commits.
///   - If yes → `AutoCommitted` (caller proceeds with the normal merge).
///   - If still no commits AND `change_files` is empty → `LegitimateNoOp` (safe no-op).
///   - If still no commits AND main's history touches any of `change_files` →
///     `AlreadyApplied` (the work landed on main via a sibling apply, fast-forward,
///     or out-of-band merge — nothing to do).
///   - Otherwise → `Err(...)` — branch is empty AND main has no commits touching the
///     declared files. This is the genuinely-empty case (likely a never-committed
///     draft); discarding the change is safe.
///
/// The branch ref is NOT deleted by this function; the caller decides.
///
/// A worktree lookup that could not run errors out, and so does an auto-commit
/// that fails. Either way the edits stay uncommitted. The `LegitimateNoOp` and
/// `AlreadyApplied` arms below would then let the caller delete the branch and
/// report the change applied.
pub async fn recover_no_commits_branch(
    repo_root: &Path,
    branch_name: &str,
    change_files: &[String],
) -> Result<NoCommitsRecovery, Box<dyn std::error::Error + Send + Sync>> {
    match find_worktree_for_branch(repo_root, branch_name).await {
        WorktreeLookup::Found(wt) if is_same_checkout(&wt, repo_root) => {
            return Err(primary_checkout_refusal_message(branch_name, repo_root).into());
        }
        WorktreeLookup::Found(wt) => {
            commit_worktree_or_err(&wt, "Coding agent changes (pre-apply auto-commit)")
                .await
                .map_err(|e| {
                    format!(
                        "Could not commit the uncommitted work in {} before applying: {e}",
                        wt.display()
                    )
                })?;
        }
        WorktreeLookup::NotFound => {}
        WorktreeLookup::Unknown => {
            return Err(format!(
                "Could not determine which worktree holds branch {} (git worktree list gave no \
                 answer), so uncommitted work there cannot be rescued. Try again.",
                branch_name
            )
            .into());
        }
    }

    if has_branch_commits(repo_root, branch_name).await {
        return Ok(NoCommitsRecovery::AutoCommitted);
    }

    if change_files.is_empty() {
        return Ok(NoCommitsRecovery::LegitimateNoOp);
    }

    if main_history_touches_files(repo_root, change_files).await {
        return Ok(NoCommitsRecovery::AlreadyApplied);
    }

    let preview = if change_files.len() <= 3 {
        change_files.join(", ")
    } else {
        format!("{}, ...", change_files[..3].join(", "))
    };
    Err(format!(
        "Branch '{}' has no commits and main has no history for the {} file(s) referenced \
         by this change ({}). The work was likely never committed — discard the change to clear it.",
        branch_name,
        change_files.len(),
        preview,
    )
    .into())
}
