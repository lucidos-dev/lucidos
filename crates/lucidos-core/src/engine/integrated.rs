//! INVARIANT: *Integrated sub-threads*: coding-agent sub-threads spawned to fold into
//! their parent's branch. Each hands up an exact checked commit and proposes nothing.
//! The thread landing the combined diff reviews and hardens it.
//!
//! `thread_summaries.coding_agent_integrated` holds the flag. The child's
//! first `MessageReceived` writes it from the queued spawn request, before its
//! first run can fail. `SessionStarted.integrated` asserts it again. Current
//! integration also requires a parent, even when the historical flag stays set.

use crate::engine::git_ops::{branch_head_sha, HardenTier};
use std::path::Path;
use uuid::Uuid;

use crate::core::store::integrated::{HAND_UP_ALLOWED_SQL, SESSION_BRANCH_JOIN};

pub const REPORT_DECISION_TO_PARENT: &str =
    "An integrated sub-thread reports decisions to its parent. \
    In a waking mode, run `lucidos wake-parent yes --decision`, then end your turn with the \
    decision and options, not a checked commit. Your parent can answer by messaging this thread.";

pub const BRANCH_THREAD: &str = "SELECT p.* FROM events e \
     JOIN thread_summaries p ON p.thread_id = e.thread_id \
     WHERE e.event_type = 'SessionStarted' AND e.payload->>'branch' = $1 \
     ORDER BY e.sequence DESC LIMIT 1";

/// INVARIANT: Whether `thread_id` is an integrated sub-thread. A failed read answers no:
/// the work is then held for hardening or proposed, never handed up unseen.
pub async fn thread_is_integrated(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
    read_thread_is_integrated(pool, thread_id)
        .await
        .unwrap_or_else(|e| {
            crate::log_legacy!("[Integrated] integrated flag for {}: {}", thread_id, e);
            false
        })
}

pub async fn read_thread_is_integrated(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT coding_agent_integrated FROM thread_summaries \
          WHERE thread_id = $1 AND parent_thread_id IS NOT NULL",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?
    .unwrap_or(false))
}

/// INVARIANT: Whether `thread_id` hands `branch_name` up to its parent now. It is
/// the rule [`expected_harden_tier`] applies. It reads the thread, not the
/// session that last named the branch, so a run can ask before it starts one.
pub async fn read_thread_hands_up(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    branch_name: &str,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, bool>(&format!(
        "SELECT {HAND_UP_ALLOWED_SQL} FROM thread_summaries p WHERE p.thread_id = $4"
    ))
    .bind(branch_name)
    .bind(crate::core::changes::ChangeStatus::Pending)
    .bind(crate::core::changes::ChangeStatus::SetAside)
    .bind(thread_id)
    .fetch_optional(pool)
    .await?
    .unwrap_or(false))
}

/// INVARIANT: The tier `/harden` runs on `branch_name`: fast while an integrated
/// sub-thread's branch is handed up, full for every other. A branch with a
/// pending or set-aside change of its own is applied directly, so Apply's
/// full marker must be reachable. A branch no session names, or a failed
/// read, is full.
pub async fn expected_harden_tier(pool: &sqlx::PgPool, branch_name: &str) -> HardenTier {
    let integrated: Option<bool> = sqlx::query_scalar(&format!(
        "SELECT {HAND_UP_ALLOWED_SQL} FROM ({BRANCH_THREAD}) p"
    ))
    .bind(branch_name)
    .bind(crate::core::changes::ChangeStatus::Pending)
    .bind(crate::core::changes::ChangeStatus::SetAside)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!("[Integrated] expected tier for {}: {}", branch_name, e);
        None
    });
    if integrated == Some(true) {
        HardenTier::Fast
    } else {
        HardenTier::Full
    }
}

/// INVARIANT: The commit SHA `branch_name` forked from when created from a
/// parent branch rather than `main`. Only returned while the branch runs
/// fast-tier hardening for its parent. A direct-apply branch answers `None` so
/// full-tier `/harden` diffs against `main`. A failed read or unset column
/// also answers `None`.
pub async fn branch_fork_sha(pool: &sqlx::PgPool, branch_name: &str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>(&format!(
        "SELECT NULLIF(p.coding_agent_fork_sha, '') FROM ({BRANCH_THREAD}) p \
         WHERE {HAND_UP_ALLOWED_SQL}"
    ))
    .bind(branch_name)
    .bind(crate::core::changes::ChangeStatus::Pending)
    .bind(crate::core::changes::ChangeStatus::SetAside)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!("[Integrated] fork_sha for {}: {}", branch_name, e);
        None
    })
    .flatten()
}

/// Resolve the current commit SHA of `thread_id`'s parent branch in `repo_root`,
/// for branching a fresh integrated sub-thread from its parent's HEAD.
/// Returns `None` when the thread has no parent or no recorded parent branch.
/// Also returns `None` if `repo_root` cannot resolve it, so callers fall back to `main`.
pub async fn parent_branch_head(
    pool: &sqlx::PgPool,
    repo_root: &Path,
    thread_id: Uuid,
) -> Option<String> {
    let parent_branch: Option<String> = sqlx::query_scalar(
        "SELECT NULLIF(e.payload->>'branch', '') \
         FROM thread_summaries t \
         JOIN events e ON e.thread_id = t.parent_thread_id \
         WHERE t.thread_id = $1 \
           AND e.event_type = 'SessionStarted' \
           AND NULLIF(e.payload->>'branch', '') IS NOT NULL \
         ORDER BY e.sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!("[Integrated] parent branch for {}: {}", thread_id, e);
        None
    })
    .flatten();
    let parent_branch = parent_branch?;
    branch_head_sha(repo_root, &parent_branch).await
}

pub async fn integrated_child_heads(
    pool: &sqlx::PgPool,
    repo_root: &Path,
    branch_name: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let rows: Vec<(Option<String>, String)> = sqlx::query_as(&format!(
        "SELECT DISTINCT NULLIF(t.coding_agent_fork_sha, ''), h.head_sha \
         FROM ({BRANCH_THREAD}) p \
         JOIN thread_summaries t ON t.parent_thread_id = p.thread_id \
         {SESSION_BRANCH_JOIN} \
         JOIN hardened_branches h ON h.repo_root = $2 AND h.branch_name = s.branch \
         WHERE t.coding_agent_integrated \
         ORDER BY h.head_sha"
    ))
    .bind(branch_name)
    .bind(crate::core::git::canonical_repo_root(repo_root))
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(fork_sha, head_sha)| match fork_sha {
            Some(fork) => format!("{fork}..{head_sha}"),
            None => head_sha,
        })
        .collect())
}

pub struct IntegratedSpawn {
    pub has_parent: bool,
    pub coding_agent: bool,
    pub lucidos_source: bool,
    pub parent_is_lucidos_coding_agent: bool,
    pub thread_exists: bool,
    /// INVARIANT: A `mode=human` send. It starts at once rather than through the Thread
    /// Queue, and only the queued request carries the flag.
    pub human_mode: bool,
}

pub fn integrated_spawn_refusal(spawn: &IntegratedSpawn) -> Option<&'static str> {
    if spawn.thread_exists {
        return Some("`integrated` starts a new thread. It cannot change an existing one.");
    }
    if spawn.human_mode {
        return Some(
            "`integrated` does not work with `mode=human`: a human-mode spawn starts at once and \
             would start independent. Drop `--mode human`.",
        );
    }
    if !spawn.has_parent {
        return Some(
            "`integrated` needs a parent: spawn with `--relation child`, whose branch the \
             child folds into.",
        );
    }
    if !spawn.coding_agent {
        return Some("`integrated` needs a coding-agent child: pass `--coding-agent`.");
    }
    if !spawn.lucidos_source {
        return Some(
            "`integrated` needs a Lucidos-source child: drop `--folder`, and keep `--repo` \
             on the Lucidos repo.",
        );
    }
    if !spawn.parent_is_lucidos_coding_agent {
        return Some(
            "`integrated` needs a Lucidos-source coding-agent parent: only such a thread has \
             a branch to merge the child into.",
        );
    }
    None
}
