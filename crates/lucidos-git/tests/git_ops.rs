#![allow(unused_imports)]

pub(crate) use lucidos_core::core;
pub(crate) use lucidos_core::engine;
pub(crate) use lucidos_core::engine::git_ops::common;
pub(crate) use lucidos_core::engine::git_ops::*;
pub(crate) use lucidos_core::test_support;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod merge {
    pub use lucidos_core::engine::git_ops::push_main;
}

mod origin {
    pub use lucidos_core::engine::git_ops::push_was_rejected;
}

#[path = "git_ops_suite/answer.rs"]
mod answer_tests;

#[path = "git_ops_suite/app_worktree.rs"]
mod app_worktree_tests;

#[path = "git_ops_suite/checkpoint_tests.rs"]
mod checkpoint_tests;

#[path = "git_ops_suite/commits.rs"]
mod commits_tests;

#[path = "git_ops_suite/git_index.rs"]
mod git_index_tests;

#[path = "git_ops_suite/harden_marker.rs"]
mod harden_marker_tests;

#[path = "git_ops_suite/merge.rs"]
mod merge_tests;

#[path = "git_ops_suite/origin.rs"]
mod origin_tests;

#[path = "git_ops_suite/spawn_cleanup.rs"]
mod spawn_cleanup_tests;

#[path = "git_ops_suite/worktree_validity.rs"]
mod worktree_validity_tests;
