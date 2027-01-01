use super::{git_cmd, short_thread_id, GIT_TIMEOUT};
use crate::core::slug::{slugify_kebab, truncate_slug};
use crate::ports::git::LegacyBranchMatcher;
use crate::runtime::AgentId;
use std::collections::HashSet;
use std::path::Path;
use uuid::Uuid;

pub const LUCIDOS_BRANCH_PREFIX: &str = "lucidos-";

const MAX_SLUG_CHARS: usize = 48;

const MAX_DUPLICATE_NUMBER: u32 = 99;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchScope {
    App(String),
    Repo(String),
}

impl BranchScope {
    /// INVARIANT: The registered name of the Lucidos source repo
    /// (`LucidosEngine::DEFAULT_REPO_NAME`), slugified. Used when the source
    /// checkout is not in the repo registry at all, so an unregistered checkout
    /// still produces the same branch shape as a registered one.
    pub const LUCIDOS_REPO: &'static str = "lucidos";

    fn segments(&self) -> (&'static str, &str) {
        match self {
            Self::App(id) => ("app", id.as_str()),
            Self::Repo(name) => ("repo", name.as_str()),
        }
    }
}

/// INVARIANT: Is this a branch the engine created for a coding-agent thread?
///
/// Accepts the current `lucidos-` shape and any legacy prefix declared by a
/// registered driver in `registry`. Orphan recovery uses this to separate
/// engine branches from a user's. Recovery still checks the workspace marker on
/// top, so this is a filter, not an authorization.
pub fn is_coding_agent_branch<R: LegacyBranchMatcher + ?Sized>(branch: &str, registry: &R) -> bool {
    branch.starts_with(LUCIDOS_BRANCH_PREFIX) || registry.is_legacy_branch(branch)
}

pub use crate::core::git::{is_lane_branch, lane_branch, lane_branch_batch, LANE_BRANCH_PREFIX};

pub fn branch_slug(thread_name: &str) -> String {
    let s = truncate_slug(&slugify_kebab(thread_name), MAX_SLUG_CHARS);
    if s.is_empty() {
        "thread".to_string()
    } else {
        s
    }
}

pub fn coding_agent_branch_base(
    agent: &AgentId,
    scope: &BranchScope,
    slug: &str,
    thread_id: Uuid,
) -> String {
    let (kind, name) = scope.segments();
    let name = truncate_slug(&slugify_kebab(name), MAX_SLUG_CHARS);
    let id = short_thread_id(thread_id);
    if name.is_empty() {
        format!(
            "{LUCIDOS_BRANCH_PREFIX}{}-{kind}-{slug}-{id}",
            agent.as_str()
        )
    } else {
        format!(
            "{LUCIDOS_BRANCH_PREFIX}{}-{kind}-{name}-{slug}-{id}",
            agent.as_str()
        )
    }
}

/// INVARIANT: Pick the first free name in the `base`, `base-2`, `base-3`, … series.
///
/// `existing` is `None` when git could not be asked which branches exist (a
/// timeout or spawn failure, routine on a saturated host). That is NOT the same
/// as "no branches exist": guessing `base` is free would hand two concurrent
/// spawns the same name. So an unanswered probe falls back to
/// `base-<unique_suffix>`, which is ugly but cannot collide. Same rule as
/// [`super::GitAnswer`], applied to a listing rather than a yes/no.
pub fn pick_free_branch_name(
    base: &str,
    existing: Option<&HashSet<String>>,
    unique_suffix: &str,
) -> String {
    let Some(taken) = existing else {
        return format!("{base}-{unique_suffix}");
    };
    if !taken.contains(base) {
        return base.to_string();
    }
    for n in 2..=MAX_DUPLICATE_NUMBER {
        let candidate = format!("{base}-{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{unique_suffix}")
}

/// INVARIANT: Did `git worktree add` fail because the branch name is already taken?
///
/// Three git messages, because git checks the name twice and can lose at
/// either point:
///
/// - `a branch named 'x' already exists`, its own pre-flight check.
/// - `'x' is already used by worktree at ...`, the branch exists and is
///   checked out somewhere.
/// - `cannot lock ref 'refs/heads/x'`, the ref transaction losing the race.
///   Git's pre-flight check is itself a check-then-act, the very shape this
///   module exists to survive. Under real contention it passes, and the
///   transaction below it is what fails. The tail varies (`reference already
///   exists`, or a `.lock` file another process holds) and both mean the same
///   thing: somebody else is creating this exact ref right now.
///
/// Deliberately narrow otherwise. A retry only helps when a *different name*
/// would succeed. So the other "already exists" git can emit here, the one
/// about the worktree *path*, must not match: re-deriving the name would burn
/// every attempt on a failure the name has nothing to do with.
pub fn branch_name_is_taken(stderr: &str) -> bool {
    (stderr.contains("a branch named") && stderr.contains("already exists"))
        || stderr.contains("is already used by worktree at")
        || stderr.contains("cannot lock ref 'refs/heads/")
}

async fn existing_branches_for(repo_root: &Path, base: &str) -> Option<HashSet<String>> {
    let exact = format!("refs/heads/{base}");
    let numbered = format!("refs/heads/{base}-*");
    let out = git_cmd(
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            &exact,
            &numbered,
        ],
        repo_root,
    )
    .await
    .ok()?;
    if !out.status.success() {
        log_legacy!(
            "[Git] for-each-ref for {} returned non-zero in {}: {}",
            base,
            repo_root.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
    )
}

/// INVARIANT: Allocate a branch name for a fresh coding-agent session:
/// `lucidos-<agent>-<app|repo>-<name>-<slug>-<id>`, numbered if it is taken.
///
/// Reads refs only; the branch itself is still created by the caller's
/// `git worktree add -b` (or `create_sparse_app_worktree`), which keeps the
/// `branch_created` bookkeeping the failure-path cleanup depends on honest.
///
/// **This is a proposal, not a reservation.** Nothing serializes the read here
/// with the create later, so the answer can be stale by the time it is used.
/// Two things stop that mattering. The name carries the thread's short id, so a
/// sibling spawn is asking for a different name in the first place. And the
/// caller retries: `FreshBranch::create_worktree` calls back in here when a
/// create loses, and the fresh listing then sees the winner's branch. The
/// create is the source of truth, this is only a good first guess.
pub async fn allocate_coding_agent_branch(
    repo_root: &Path,
    agent: &AgentId,
    scope: &BranchScope,
    thread_name: &str,
    thread_id: Uuid,
) -> String {
    let base = coding_agent_branch_base(agent, scope, &branch_slug(thread_name), thread_id);
    let existing = existing_branches_for(repo_root, &base).await;
    if existing.is_none() {
        log_legacy!(
            "[Git] Could not list branches matching {} in {} (git gave no answer within {}s). Using a unique suffix rather than assuming the name is free",
            base,
            repo_root.display(),
            GIT_TIMEOUT.as_secs()
        );
    }
    let unique: String = Uuid::new_v4()
        .as_simple()
        .to_string()
        .chars()
        .take(6)
        .collect();
    pick_free_branch_name(&base, existing.as_ref(), &unique)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_is_capped_at_a_word_boundary() {
        let long = "we should name our coding agent branches after the thread that owns them";
        let slug = branch_slug(long);
        assert!(slug.len() <= MAX_SLUG_CHARS, "slug too long: {slug}");
        assert!(!slug.ends_with('-'), "slug must not end on a dash: {slug}");
        assert_eq!(slug, "we-should-name-our-coding-agent-branches-after");
    }

    #[test]
    fn a_pathological_pile_of_duplicates_falls_back_rather_than_spinning() {
        let base = "lucidos-claude-code-repo-lucidos-x";
        let mut existing = HashSet::from([base.to_owned()]);
        for n in 2..=MAX_DUPLICATE_NUMBER {
            existing.insert(format!("{base}-{n}"));
        }
        assert_eq!(
            pick_free_branch_name(base, Some(&existing), "abc123"),
            format!("{base}-abc123")
        );
    }
}
