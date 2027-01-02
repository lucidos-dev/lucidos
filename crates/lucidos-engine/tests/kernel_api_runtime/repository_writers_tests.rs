//! Every write to a committed file or an upload holds the workspace repo lock.
//! Taking that lock looks for a wipe first, so a write without it can hide one.

use std::collections::BTreeSet;

use crate::test_support::source_scan::production_functions;

/// Creates a repository, commits, or moves a branch of the checkout.
const GIT_WRITES: [&str; 11] = [
    "Repository::init",
    ".commit(Some(",
    "commit_index(",
    "commit_index_unless_unchanged(",
    "&[\"commit\"",
    "[\"commit\", ",
    "&[\"revert\"",
    "\"--ff-only\"",
    "\"update-ref\"",
    "&[\"checkout\", \"-f\"",
    "&[\"init\"",
];

const UPLOAD_WRITES: [&str; 1] = ["write_blob("];

const FILE_WRITES: [&str; 15] = [
    "pin_data_write(",
    "pin_data_removal(",
    "fs::write(",
    "fs::rename(",
    "fs::copy(",
    "fs::hard_link(",
    "fs::remove_file(",
    "fs::remove_dir(",
    "fs::remove_dir_all(",
    "File::create",
    "OpenOptions::new",
    ".persist(",
    "write_atomic",
    "write_json_atomic(",
    "write_via_tmp(",
];

/// Names of the folders and files that hold committed content.
const COMMITTED: [&str; 7] = [
    "DATA_DIR",
    "ARTIFACTS_DIR",
    "data_dir",
    "\"data",
    "data_relative",
    "lucidos.toml",
    ".gitignore",
];

const HOLDS_THE_LOCK: [&str; 5] = [
    "WorkspaceRepoLock",
    "lock_workspace_repo(",
    "lock_data_mutation(",
    "under_repo_lock(",
    "KeptBefore<",
];

/// Why each of these needs no lock of its own, and who they are.
const WITHOUT_THE_LOCK: [(&str, &[&str]); 7] = [
    (
        "a step of a writer that holds the lock, some in a blocking task that cannot borrow it",
        &[
            "lucidos-content/core/artifacts.rs::commit_removal",
            "lucidos-content/core/artifacts.rs::commit_repo_path",
            "lucidos-store/core/data_access.rs::pin_data_removal",
            "lucidos-store/core/data_access.rs::pin_data_write",
            "lucidos-store/core/mod.rs::commit_index",
            "lucidos-store/core/mod.rs::commit_index_unless_unchanged",
            "lucidos-store/core/mod.rs::commit_new_lucidos_toml",
            "lucidos-store/core/mod.rs::commit_tree",
            "lucidos-tools/engine/tools/plugins/merge.rs::save",
            "lucidos-tools/engine/tools/plugins/merge.rs::write",
        ],
    ),
    (
        "writes no committed content: a scratch index, a ref of its own, an empty folder, a plan",
        &[
            "lucidos-content/core/artifacts.rs::prepare_dirty_index",
            "lucidos-core/engine/git_ops/checkpoint.rs::create_command_checkpoint",
            "lucidos-core/engine/git_ops/checkpoint.rs::prune_expired_checkpoints",
            "lucidos-event-hooks/plugin.rs::bundle_scripts",
            "lucidos-tools/engine/tools/plugins/mod.rs::prune_empty_parents",
        ],
    ),
    (
        "derived from the database, and Git ignores it",
        &[
            "lucidos-core/ports/scheduler/triggers/definition.rs::remove_trigger_definition",
            "lucidos-core/ports/scheduler/triggers/definition.rs::write_trigger_definition",
        ],
    ),
    (
        "commits on the branch of a coding agent's worktree",
        &[
            "lucidos-core/engine/git_ops/commits.rs::git_commit_no_edit",
            "lucidos-core/engine/git_ops/commits.rs::stage_and_commit",
            "lucidos-core/engine/git_ops/merge.rs::snapshot_uncommitted_work",
        ],
    ),
    (
        "another repository: an external one, or the user directory",
        &[
            "lucidos-core/engine/git_ops/merge.rs::detect_origin_default_branch",
            "lucidos-store/core/user_dir.rs::commit",
            "lucidos-store/core/user_dir.rs::create",
        ],
    ),
    (
        "the snapshot restore, which runs with the engine stopped and its owner lock held",
        &["lucidos-snapshot/core/snapshot/file_swap.rs::prepare_with_policy"],
    ),
    (
        "a fixture that only tests call",
        &[
            "lucidos-core/engine/git_ops/common.rs::new",
            "lucidos-core/engine/git_ops/common.rs::other_pushes",
            "lucidos-events/core/contained_path.rs::fixture",
            "lucidos-guard/test_host.rs::worktree_fixture",
        ],
    ),
];

#[test]
fn every_writer_of_committed_files_and_uploads_holds_the_repo_lock() {
    let functions = production_functions();
    let found: BTreeSet<&str> = functions
        .iter()
        .filter(|(_, body)| {
            let has = |any: &[&str]| any.iter().any(|needle| body.contains(needle));
            let writes =
                has(&GIT_WRITES) || has(&UPLOAD_WRITES) || has(&FILE_WRITES) && has(&COMMITTED);
            writes && !has(&HOLDS_THE_LOCK)
        })
        .map(|(name, _)| name.as_str())
        .collect();
    let listed: BTreeSet<&str> = WITHOUT_THE_LOCK
        .iter()
        .flat_map(|(_, names)| names.iter().copied())
        .collect();
    let new: Vec<_> = found.difference(&listed).collect();
    assert!(
        new.is_empty(),
        "these write without `WorkspaceRepoLock`. Take it as a parameter, or lock before the \
         write. Only a file that Git ignores or another repository belongs in the list: {new:#?}"
    );
    let stale: Vec<_> = listed.difference(&found).collect();
    assert!(stale.is_empty(), "remove these from the list: {stale:#?}");
}
