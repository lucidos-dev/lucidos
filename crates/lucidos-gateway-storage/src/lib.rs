//! The gateway's storage data operations (ADR 0738): Postgres, trash,
//! cleanup, workspace storage, Git links and relocation. It reaches an engine
//! only through the `EngineControl` trait. The binary owns the flows that
//! take the operation guard and call in here. New storage code lands here.

#![deny(clippy::print_stdout, clippy::print_stderr)]

pub mod cleanup;
pub mod cleanup_actions;
pub mod engine_control;
#[cfg(test)]
#[path = "../../lucidos-events/src/core/executable_file.rs"]
mod executable_file;
pub mod postgres;
pub mod storage_state;
pub mod trash;
pub mod trash_actions;
pub mod workspace_git_links;
pub mod workspace_native_resume;
pub mod workspace_relocation;
pub mod workspace_storage;
mod worktree_records;
