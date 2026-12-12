use std::path::Path;

pub use lucidos_events::engine::review_verdict::*;

/// Lists changed paths in `base_sha...head_sha` with ADR 0681 flags.
/// Runs via [`crate::core::git::git_cmd`] for `GIT_TIMEOUT` and the macOS shim bypass.
pub async fn expected_changed_files(
    repo_dir: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
    let range = format!("{base_sha}...{head_sha}");
    let output = crate::core::git::git_cmd(
        &["diff", "--no-renames", "--name-only", &range, "--"],
        repo_dir,
    )
    .await
    .map_err(|e| format!("git diff {range} failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git diff {range} failed: {}", stderr.trim()).into());
    }
    let stdout = String::from_utf8(output.stdout)?;
    Ok(stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}
