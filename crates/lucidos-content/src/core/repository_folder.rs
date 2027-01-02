use crate::core::git::git_cmd;
use std::path::{Path, PathBuf};

/// How a folder relates to the repository git finds from it.
#[derive(Debug, PartialEq, Eq)]
pub enum RepositoryFolder {
    Top,
    /// Carries the refusal text, which names the top folder.
    Below(String),
    NotARepository,
}

/// INVARIANT: `Err` means git could not be asked. It never means "not a
/// repository" or "not a top folder".
pub async fn repository_folder(folder: &Path) -> Result<RepositoryFolder, String> {
    let folder = canonical(folder)?;
    let Some(git_dir) = absolute_git_dir(&folder).await? else {
        return Ok(RepositoryFolder::NotARepository);
    };
    if is_top_folder(&folder, &git_dir).await? {
        return Ok(RepositoryFolder::Top);
    }
    let top = nearest_top_folder_above(&folder).await?;
    Ok(RepositoryFolder::Below(refusal(&folder, top.as_deref())))
}

fn refusal(folder: &Path, top: Option<&Path>) -> String {
    let shown = |p: &Path| crate::core::home_path::abbreviate_str(&p.to_string_lossy());
    match top {
        Some(top) => format!(
            "{} is inside a repository, not its top folder. Add the top folder instead: {}",
            shown(folder),
            shown(top)
        ),
        None => format!(
            "{} is inside a repository, not its top folder. Add the top folder instead.",
            shown(folder)
        ),
    }
}

async fn nearest_top_folder_above(folder: &Path) -> Result<Option<PathBuf>, String> {
    for above in folder.ancestors().skip(1) {
        let Some(git_dir) = absolute_git_dir(above).await? else {
            continue;
        };
        if is_top_folder(above, &git_dir).await? {
            return Ok(Some(above.to_path_buf()));
        }
    }
    Ok(None)
}

/// INVARIANT: Both paths are canonical. A linked worktree's admin folder is its
/// own git directory, and only the common directory tells it from a bare
/// repository.
async fn is_top_folder(folder: &Path, git_dir: &Path) -> Result<bool, String> {
    let dot_git = folder.join(".git");
    let own = git_path(&["rev-parse", "--resolve-git-dir"], Some(&dot_git), folder).await?;
    if own.as_deref() == Some(git_dir) {
        return Ok(true);
    }
    let in_dot_git = folder.components().any(|c| c.as_os_str() == ".git");
    if git_dir != folder || in_dot_git {
        return Ok(false);
    }
    let common = git_path(&["rev-parse", "--git-common-dir"], None, folder).await?;
    Ok(common.as_deref() == Some(folder))
}

async fn absolute_git_dir(folder: &Path) -> Result<Option<PathBuf>, String> {
    git_path(&["rev-parse", "--absolute-git-dir"], None, folder).await
}

/// The canonical path git answers with, or `None` when git says there is none.
async fn git_path(
    args: &[&str],
    operand: Option<&Path>,
    folder: &Path,
) -> Result<Option<PathBuf>, String> {
    let operand = operand.map(|p| p.to_string_lossy());
    let args: Vec<&str> = args.iter().copied().chain(operand.as_deref()).collect();
    let out = git_cmd(&args, folder).await?;
    if !out.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    canonical(&folder.join(stdout.trim_end_matches(['\r', '\n']))).map(Some)
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|e| format!("could not resolve {}: {e}", path.display()))
}

#[cfg(test)]
#[path = "repository_folder_tests.rs"]
mod tests;
