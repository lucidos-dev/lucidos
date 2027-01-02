use super::git_common_dir;
use crate::core::agent_sandbox::FileAccessCheck;
use crate::core::contained_path::pin_contained;
use crate::core::pinned_path::PinnedPath;
use std::collections::HashSet;
use std::io::{self, Error, ErrorKind, Write};
use std::path::Path;

const EXCLUDE_FILE: &str = "info/exclude";

/// Add `paths` to the repository's own ignore list, which every worktree of it
/// shares. INVARIANT: The file is found from `repo_root` and never from a
/// worktree, whose `.git` file an agent can point at another folder.
///
/// `Err` means the list lacks some of them. The caller must not write them,
/// because a commit would then carry them and the diff view would hide them.
pub async fn add_paths_to_repo_exclude(
    workspace: &Path,
    repo_root: &Path,
    paths: &[&str],
) -> Result<(), String> {
    let common_dir = git_common_dir(repo_root).await?;
    let workspace = workspace.to_path_buf();
    let lines: Vec<String> = paths.iter().map(|path| path.to_string()).collect();
    let shown = common_dir.display().to_string();
    let added =
        tokio::task::spawn_blocking(move || append_exclude(&workspace, &common_dir, &lines))
            .await
            .unwrap_or_else(|e| Err(Refusal::Unwritable(Error::other(e))));
    let listed = paths.join("\n");
    added.map_err(|refusal| match refusal {
        Refusal::Unreadable(why) => format!(
            "Lucidos cannot read {shown}/{EXCLUDE_FILE} ({why}), so it cannot tell whether Git \
             would commit the files it keeps in a worktree. Make that file a readable file inside \
             the git folder that lists these lines, then try again:\n{listed}"
        ),
        Refusal::Unwritable(why) => format!(
            "Git would commit the files Lucidos keeps in a worktree, because {shown}/{EXCLUDE_FILE} \
             could not be updated ({why}). Add these lines to that file, then try again:\n{listed}"
        ),
    })
}

/// Which half failed decides the advice: adding lines cannot fix a list Lucidos cannot read.
enum Refusal {
    Unreadable(Error),
    Unwritable(Error),
}

/// INVARIANT: Lines already in the file count even when it links away, because
/// git reads it through the link. Only a file inside the git folder gets new ones.
fn append_exclude(workspace: &Path, common_dir: &Path, paths: &[String]) -> Result<(), Refusal> {
    let access = FileAccessCheck::for_workspace(workspace);
    let existing = read_exclude(&access, common_dir).map_err(Refusal::Unreadable)?;
    let listed: HashSet<&str> = existing.lines().map(str::trim).collect();
    let mut added = String::new();
    for path in paths.iter().filter(|path| !listed.contains(path.as_str())) {
        added.push_str(path);
        added.push('\n');
    }
    if added.is_empty() {
        return Ok(());
    }
    if !existing.is_empty() && !existing.ends_with('\n') {
        added.insert(0, '\n');
    }
    append_lines(&access, common_dir, &added).map_err(Refusal::Unwritable)
}

fn read_exclude(access: &FileAccessCheck, common_dir: &Path) -> io::Result<String> {
    let as_git_reads_it = PinnedPath::resolve(common_dir.join(EXCLUDE_FILE))?;
    access.check_pinned_read(&as_git_reads_it).map_err(denied)?;
    match as_git_reads_it.read() {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

fn append_lines(access: &FileAccessCheck, common_dir: &Path, added: &str) -> io::Result<()> {
    let exclude = pin_contained(common_dir, EXCLUDE_FILE)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "it links out of the git folder"))?;
    access.check_pinned_write(&exclude).map_err(denied)?;
    exclude.open_for_append()?.write_all(added.as_bytes())
}

fn denied(why: String) -> Error {
    Error::new(ErrorKind::PermissionDenied, why)
}
