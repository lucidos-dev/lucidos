#![allow(unused_imports)]

pub(crate) use lucidos_core::core;
pub(crate) use lucidos_core::engine::git_ops::common;
pub(crate) use lucidos_core::engine::git_ops::*;
pub(crate) use lucidos_core::test_support;

pub(crate) mod engine {
    pub use lucidos_core::engine::*;
    pub use lucidos_events::engine::question_parsing;
    pub use lucidos_events::engine::thread_events::permission;
}

pub(crate) mod runtime {
    pub use lucidos_events::engine::thread_events::CodingAgent;
}

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod merge {
    pub use lucidos_core::engine::git_ops::push_main;
}

mod origin {
    pub use lucidos_core::engine::git_ops::push_was_rejected;
}

mod plan_approval {
    pub use lucidos_core::engine::git_ops::{
        approves_target, binding_still_holds, picked_plan_variant, plan_approves as approves,
        ApprovalTarget, HumanInput,
    };
}

mod worktree {
    pub use lucidos_core::engine::git_ops::WORKTREE_ADMIN_MUTEX;
}

mod restart_detection {
    pub use lucidos_core::engine::git_ops::{CLIENT_BUNDLE_DIRS, CLIENT_BUNDLE_FILES};
}

#[path = "git_ops_suite/answer.rs"]
mod answer_tests;

#[path = "git_ops_suite/app_worktree.rs"]
mod app_worktree_tests;

#[path = "git_ops_suite/auto_commit.rs"]
mod auto_commit_tests;

#[path = "git_ops_suite/branch_name.rs"]
mod branch_name_tests;

#[path = "git_ops_tests/branch_queries.rs"]
mod branch_queries_tests;

#[path = "git_ops_suite/checkpoint_tests.rs"]
mod checkpoint_tests;

#[path = "git_ops_suite/commits.rs"]
mod commits_tests;

#[path = "git_ops_suite/git_index.rs"]
mod git_index_tests;

#[path = "git_ops_suite/git_sandbox.rs"]
mod git_sandbox_tests;

#[path = "git_ops_suite/harden_marker.rs"]
mod harden_marker_tests;

#[path = "git_ops_suite/merge.rs"]
mod merge_tests;

#[path = "git_ops_suite/origin.rs"]
mod origin_tests;

#[path = "git_ops_tests/plan_approval.rs"]
mod plan_approval_tests;

#[path = "git_ops_tests/plan_marker.rs"]
mod plan_marker_tests;

#[path = "git_ops_tests/recover_exclude.rs"]
mod recover_exclude_tests;

#[path = "git_ops_suite/spawn_cleanup.rs"]
mod spawn_cleanup_tests;

#[path = "git_ops_suite/worktree_validity.rs"]
mod worktree_validity_tests;
