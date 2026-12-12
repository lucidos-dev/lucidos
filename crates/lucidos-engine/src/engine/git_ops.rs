pub use lucidos_core::engine::git_ops::*;

#[cfg(test)]
use std::path::Path;

#[cfg(test)]
mod plan_approval {
    pub use lucidos_core::engine::git_ops::{
        approves_target, binding_still_holds, picked_plan_variant, plan_approves as approves,
        ApprovalTarget, HumanInput,
    };
}

#[cfg(test)]
mod worktree {
    pub use lucidos_core::engine::git_ops::WORKTREE_ADMIN_MUTEX;
}

#[cfg(test)]
mod restart_detection {
    pub use lucidos_core::engine::git_ops::{CLIENT_BUNDLE_DIRS, CLIENT_BUNDLE_FILES};
}

#[cfg(test)]
#[path = "git_ops_tests/branch_queries.rs"]
mod branch_queries_tests;

#[cfg(test)]
#[path = "git_ops_tests/plan_approval.rs"]
mod plan_approval_tests;

#[cfg(test)]
#[path = "git_ops_tests/plan_marker.rs"]
mod plan_marker_tests;

#[cfg(test)]
#[path = "git_ops_tests/recover_exclude.rs"]
mod recover_exclude_tests;
