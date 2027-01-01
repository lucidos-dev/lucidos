#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeProbe {
    Clean,
    Conflicts(Vec<String>),
    /// INVARIANT: git could not answer: it failed to run, timed out, or could not resolve
    /// a revision. Never read this as clean.
    Unknown,
}

impl MergeProbe {
    pub fn into_conflicts(self) -> Vec<String> {
        match self {
            MergeProbe::Conflicts(files) => files,
            MergeProbe::Clean | MergeProbe::Unknown => Vec::new(),
        }
    }
}

pub fn is_plan_file(path: &str) -> bool {
    path.starts_with("docs/plans/")
}

pub fn lands_plan_files_only(landing: &[String]) -> bool {
    !landing.is_empty() && landing.iter().all(|f| is_plan_file(f))
}

pub fn needs_hardening(hardened: bool, landing: &[String]) -> bool {
    !hardened && !lands_plan_files_only(landing)
}

/// INVARIANT: Git obeys these over the working directory, and a git hook exports
/// them. An inherited one sends a commit to the hook's repository.
pub const REPOSITORY_SELECTING_VARS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// INVARIANT: Every process Lucidos confines runs git with these. Git's automatic
/// maintenance prunes worktrees inside the sandbox, which hides other
/// workspaces' worktrees, so it drops live registrations (ADR 0970).
pub const AUTO_MAINTENANCE_OFF: [(&str, &str); 2] = [(MAINTENANCE_AUTO, "false"), ("gc.auto", "0")];

/// The user's own switch for git maintenance. The maintenance pass also reads
/// it to honor an opt-out.
pub const MAINTENANCE_AUTO: &str = "maintenance.auto";

/// INVARIANT: Call once at engine startup, before anything runs git or reads the
/// process environment from another thread.
pub fn clear_inherited_repository() {
    for var in REPOSITORY_SELECTING_VARS {
        // SAFETY: called once at startup beside `user_path::augment_process_path`,
        // under the same contract: no other thread reads the environment yet.
        unsafe { std::env::remove_var(var) };
    }
}
