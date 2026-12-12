pub mod migration;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// INVARIANT: Serializes every [`write_raw`] in this process, so two writers never share
/// a scratch file. `core::handshake_approvals` guards its own record the same
/// way.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// INVARIANT: Take [`WRITE_LOCK`], recovering a poisoned one. A panic under the lock
/// leaves the file consistent, because every write lands through a rename.
fn write_guard() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// INVARIANT: Engine-owned runtime directory at the workspace root, holding the grant
/// files alongside the pidfile, the ports file and the worktrees. Gitignored,
/// excluded from backup, and unreachable by the file tools.
const GRANTS_DIR: &str = ".lucidos";

pub fn grants_dir(workspace_path: &Path) -> PathBuf {
    workspace_path.join(GRANTS_DIR)
}

pub use lucidos_events::core::grants::{GrantFile, GrantSource};

#[cfg(test)]
fn patterns(dir: &Path, file: GrantFile) -> Vec<String> {
    match std::fs::read_to_string(file.path_in(dir)) {
        Ok(contents) => parse_patterns(&contents),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("could not read {}: {e}", file.file_name()),
    }
}

pub fn parse_patterns(contents: &str) -> Vec<String> {
    contents
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.to_string())
        .collect()
}

pub fn write_raw(dir: &Path, file: GrantFile, contents: &str) -> Result<(), BoxError> {
    let _guard = write_guard();
    std::fs::create_dir_all(dir)?;
    let path = file.path_in(dir);
    let tmp = scratch_path(&path);
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// INVARIANT: The sibling file a write is staged in before its rename.
///
/// The name carries the pid. A second PROCESS on this workspace then cannot
/// interleave into one shared scratch file, whose rename would publish a torn
/// allowlist as the authoritative one. [`WRITE_LOCK`] covers the threads
/// inside this process. Separated from the write so the name is testable: the
/// file is renamed away, so nothing observes it afterwards.
fn scratch_path(path: &Path) -> PathBuf {
    path.with_extension(format!("tmp{}", std::process::id()))
}

#[cfg(test)]
mod tests;

/// INVARIANT: Resolving symlinks is what the sandbox needs (see `sandbox_writable_roots`),
/// but it also means a `data` symlink decides what the hole covers. Relocating
/// the tree (`data -> /Volumes/ext/lucidos-data`) is legitimate and stays
/// allowed. Two shapes are not, and both grant `.lucidos/` runtime state or a
/// sibling thread's worktree:
///   * **up**, to the workspace root or an ancestor (`data -> .`, `data -> /`);
///   * **in**, to the engine's own [`GRANTS_DIR`] (`data -> .lucidos/…`).
///
/// Cheaper to make impossible than to document as a footgun. Named for what it
/// answers rather than for the first of the two, which is what it used to be.
///
/// Shared with Claude Code's `cc_settings::widened_directories`, which grants
/// the same tree through a different mechanism. Both back ends must agree on
/// which `data` layouts are supported, or a relocated tree works under one and
/// cards under the other.
pub fn grants_more_than_the_data_tree(resolved_data: &Path, workspace: &Path) -> bool {
    let workspace = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    if workspace.starts_with(resolved_data) {
        return true;
    }
    let runtime_dir = crate::core::grants::grants_dir(&workspace);
    match std::fs::canonicalize(&runtime_dir) {
        Ok(resolved_runtime) => resolved_data.starts_with(&resolved_runtime),
        // INVARIANT: No runtime dir yet means nothing to reach into. Fall back to the
        // unresolved path so a probe failure still refuses the obvious shape.
        Err(_) => resolved_data.starts_with(&runtime_dir),
    }
}
