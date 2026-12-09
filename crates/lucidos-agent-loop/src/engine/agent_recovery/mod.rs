//! Agent-session recovery, split by phase.
//!
//! - [`helpers`] — recovery reason constants + free helper functions.
//! - [`recovery`] — the engine extension trait: stale-waiting-session
//!   settlement and orphaned-worktree recovery.
//! - [`has_diff`] — resume-dispatch / startup reconciliation free functions.
//! - [`orphaned_branch_work`]: branch work no change carries, proposed after a
//!   Stop and set aside after an archive (ADR 0328).
//!
//! Free items are re-exported here so existing `agent_recovery::X` callers (and
//! the `super::X` references in the test sibling modules) keep resolving.

mod has_diff;
mod helpers;
pub mod orphaned_branch_work;
pub mod recovery;

pub use super::archive_request::start_archive_request_resolver;
pub use has_diff::*;
pub use helpers::*;
pub use orphaned_branch_work::{set_aside_archived_branch_work_on_startup, spawn_branch_work_net};
pub use recovery::recover_orphaned_worktrees;

pub async fn redecide_branch_work(
    engine: &crate::engine::LucidosEngine,
    thread_id: uuid::Uuid,
    branch_name: &str,
    repo_root: &std::path::Path,
    origin: Option<crate::engine::thread_events::MessageOrigin>,
    finished: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use recovery::AgentRecoveryExt;
    engine
        .redecide_branch_work(thread_id, branch_name, repo_root, origin, finished)
        .await
        .map(|_| ())
}
// The last two boot steps that touch thread status, called from `main.rs` once
// every recovery sweep has run.
pub use recovery::{
    settle_agent_switch_threads, settle_orphaned_live_threads, settle_stranded_trigger_runs,
};
// The stale settle's two worktree actions, so the app-shape tests drive the
// production pair rather than a hand-copied replay of it. Which of the two runs
// is the whole property: a Discard removes the tree, everything else rescues it
// and leaves it to the cleanup worker (ADR 0035).
// `settle_stale_worktree` joins them because it holds the third answer: git
// could not say which tree has the branch, so neither action may run.
#[cfg(test)]
pub(crate) use recovery::{
    remove_discarded_stale_worktree, rescue_stale_worktree, settle_stale_worktree,
};
// "Does this branch still owe the user a recovery?", for the same reason: the
// scenario mirror calls it instead of re-spelling its `&&`, which is how a
// retired input sat in the mirror being asserted as correct.
#[cfg(test)]
pub(crate) use recovery::branch_awaits_recovery;

#[cfg(test)]
#[path = "../agent_recovery_tests/scenarios.rs"]
mod recovery_scenarios_tests;

#[cfg(test)]
#[path = "../agent_recovery_tests/startup_sweep.rs"]
mod startup_sweep_tests;

#[cfg(test)]
#[path = "../agent_recovery_tests/end_stale.rs"]
mod end_stale_tests;

#[cfg(test)]
#[path = "../agent_recovery_tests/question_park.rs"]
mod question_park_tests;
