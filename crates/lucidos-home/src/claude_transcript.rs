use std::path::Path;

/// Claude Code's `projects/` key for a working directory. Consumers that must
/// prove native resume should reject paths outside the verified encoding range.
pub fn project_key(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}
