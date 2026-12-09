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
