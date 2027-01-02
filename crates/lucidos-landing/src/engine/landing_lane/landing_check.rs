//! The repository's *landing check*: a program the repository commits at
//! [`LANDING_CHECK_PATH`], run on a merge no harden certificate covers, before
//! `main` moves.
//!
//! A certificate covers one commit (ADR 0890). The lane lands a merge of that
//! commit onto the `main` it finds. A merged tree that differs from the
//! certified tree is unchecked. Even a path-disjoint merge can break a
//! whole-tree invariant, such as a bundle budget. The engine knows no such
//! invariant: it runs the check and reads its exit status.

use super::integration::git_stdout;
use crate::engine::git_ops::{git_cmd, prune_worktrees};
use lucidos_core::core::{
    apply_to_subprocess_env, inherited_secret_env, redact_subprocess_output,
    subprocess_secret_values, InheritedSecrets,
};
use lucidos_core::runtime::executable_file::write_executable;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use uuid::Uuid;

pub(crate) const LANDING_CHECK_PATH: &str = "scripts/landing-check.sh";

/// INVARIANT: The check keeps every file it makes under this directory. The
/// engine deletes it after the check, killed or not.
pub(crate) const LANDING_CHECK_SCRATCH_ENV: &str = "LUCIDOS_LANDING_CHECK_SCRATCH";

const LANDING_CHECK_TIMEOUT: Duration = Duration::from_secs(300);
const SCRATCH_DIR: &str = ".lucidos/landing-check";
const LAUNCHER_FILE: &str = "landing-check";
const EXECUTABLE_MODE: &str = "100755";
const REASON_TAIL_LINES: usize = 40;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LandingCheck {
    /// The candidate's tree is the certified commit's tree.
    Covered,
    /// The candidate commits no landing check.
    NotDeclared,
    Passed,
    Failed(String),
}

impl LandingCheck {
    pub(crate) fn failure(self) -> Option<String> {
        match self {
            Self::Failed(reason) => Some(reason),
            Self::Covered | Self::NotDeclared | Self::Passed => None,
        }
    }
}

/// Where one workspace's checks keep their scratch directories.
///
/// INVARIANT: Scratch lives in the workspace, outside every repository. A
/// build there cannot resolve a package from the checkout's own
/// `node_modules`, which the candidate may no longer declare.
#[derive(Debug, Clone)]
pub(crate) struct LandingCheckScope {
    workspace: PathBuf,
    timeout: Duration,
}

impl LandingCheckScope {
    pub(crate) fn of_workspace(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            timeout: LANDING_CHECK_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// One directory per repository, keyed by its canonical git common dir,
    /// so a sweep for one repository leaves another's running check alone.
    async fn namespace(&self, repo_root: &Path) -> Result<PathBuf, String> {
        let common = git_stdout(
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            repo_root,
        )
        .await?;
        let common = std::fs::canonicalize(&common).unwrap_or_else(|_| PathBuf::from(&common));
        let digest = Sha256::digest(common.as_os_str().as_encoded_bytes());
        let key: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
        Ok(self.workspace.join(SCRATCH_DIR).join(key))
    }

    /// Remove what a check cut off by a crash left in this workspace's
    /// namespace.
    pub(crate) async fn sweep(&self, repo_root: &Path) {
        match self.namespace(repo_root).await {
            Ok(namespace) => remove_scratch(repo_root, &namespace).await,
            Err(e) => log_legacy!("[LandingLane] could not find the landing check scratch: {e}"),
        }
    }

    /// Check `candidate`, the merge that would land, made from `main_side`
    /// and `certified`, the commit the certificate covers.
    pub(crate) async fn check(
        &self,
        repo_root: &Path,
        main_side: &str,
        certified: &str,
        candidate: &str,
    ) -> LandingCheck {
        match same_tree(repo_root, certified, candidate).await {
            Ok(true) => return LandingCheck::Covered,
            Ok(false) => {}
            Err(e) => return LandingCheck::Failed(format!("could not compare trees: {e}")),
        }
        let blob = match launcher_blob(repo_root, candidate).await {
            Ok(None) => return LandingCheck::NotDeclared,
            Ok(Some(blob)) => blob,
            Err(e) => return LandingCheck::Failed(e),
        };
        // INVARIANT: The check runs outside the agent sandbox, so only a
        // launcher the owner already applied to `main` may run. A change
        // adding or editing it would otherwise escape the sandbox (ADR 0922).
        match launcher_blob(repo_root, main_side).await {
            Ok(Some(on_main)) if on_main == blob => {}
            Ok(_) => {
                return LandingCheck::Failed(format!(
                    "this change adds or edits {LANDING_CHECK_PATH}, and a landing check runs only \
                     once it is on main: land it on a fresh main or through a hardened lane batch"
                ))
            }
            Err(e) => return LandingCheck::Failed(e),
        }
        let scratch = match self.namespace(repo_root).await {
            Ok(namespace) => namespace.join(Uuid::new_v4().to_string()),
            Err(e) => return LandingCheck::Failed(e),
        };
        let verdict = self
            .run(
                repo_root,
                &scratch,
                &blob,
                [main_side, certified, candidate],
            )
            .await;
        remove_scratch(repo_root, &scratch).await;
        verdict
    }

    async fn run(
        &self,
        repo_root: &Path,
        scratch: &Path,
        blob: &str,
        args: [&str; 3],
    ) -> LandingCheck {
        let launcher = match write_launcher(repo_root, scratch, blob).await {
            Ok(path) => path,
            Err(e) => return LandingCheck::Failed(e),
        };
        let mut cmd = tokio::process::Command::new(&launcher);
        cmd.args(args)
            .current_dir(repo_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        apply_to_subprocess_env(
            &mut cmd,
            &[],
            InheritedSecrets::Strip(inherited_secret_env()),
        );
        cmd.env(LANDING_CHECK_SCRATCH_ENV, scratch);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                return LandingCheck::Failed(format!("could not start the landing check: {e}"))
            }
        };
        let leader = child.id();
        let stdout = tokio::spawn(read_tail(child.stdout.take()));
        let stderr = tokio::spawn(read_tail(child.stderr.take()));
        let (stdout_abort, stderr_abort) = (stdout.abort_handle(), stderr.abort_handle());
        // Drain before reaping: an unreaped leader keeps its group ID reserved,
        // so the timeout's group kill cannot reach a job that reused the ID.
        let finished = async {
            let mut output = stdout.await.unwrap_or_default();
            output.push_str(&stderr.await.unwrap_or_default());
            (child.wait().await, output)
        };
        let (status, output) = match tokio::time::timeout(self.timeout, finished).await {
            Ok(finished) => finished,
            Err(_) => {
                if let Some(pid) = leader {
                    kill_process_group(pid);
                }
                stdout_abort.abort();
                stderr_abort.abort();
                let _ = child.wait().await;
                return LandingCheck::Failed(format!(
                    "the landing check did not finish within {} s and was stopped",
                    self.timeout.as_secs()
                ));
            }
        };
        match status {
            Ok(status) if status.success() => LandingCheck::Passed,
            Ok(status) => LandingCheck::Failed(format!(
                "the landing check exited with {status}:\n{}",
                masked(&tail(&output))
            )),
            Err(e) => LandingCheck::Failed(format!("could not wait for the landing check: {e}")),
        }
    }
}

/// The output with every inherited secret value masked (ADR 0516).
fn masked(output: &str) -> String {
    redact_subprocess_output(
        output,
        &subprocess_secret_values(&[], inherited_secret_env()),
    )
}

async fn same_tree(repo_root: &Path, a: &str, b: &str) -> Result<bool, String> {
    let tree = |rev: &str| format!("{rev}^{{tree}}");
    let a = git_stdout(&["rev-parse", &tree(a)], repo_root).await?;
    let b = git_stdout(&["rev-parse", &tree(b)], repo_root).await?;
    Ok(a == b)
}

/// The launcher's blob in `candidate`, or `None` when git confirms it is absent.
async fn launcher_blob(repo_root: &Path, candidate: &str) -> Result<Option<String>, String> {
    let entry = git_stdout(&["ls-tree", candidate, "--", LANDING_CHECK_PATH], repo_root)
        .await
        .map_err(|e| format!("could not read {LANDING_CHECK_PATH}: {e}"))?;
    if entry.is_empty() {
        return Ok(None);
    }
    let (meta, _path) = entry.split_once('\t').unwrap_or((&entry, ""));
    let fields: Vec<&str> = meta.split_whitespace().collect();
    match fields.as_slice() {
        [EXECUTABLE_MODE, "blob", blob] => Ok(Some((*blob).to_string())),
        [mode, "blob", _] => Err(format!(
            "{LANDING_CHECK_PATH} has mode {mode}, not {EXECUTABLE_MODE}: commit it executable"
        )),
        _ => Err(format!("{LANDING_CHECK_PATH} is not a file: {entry}")),
    }
}

async fn write_launcher(repo_root: &Path, scratch: &Path, blob: &str) -> Result<PathBuf, String> {
    let out = git_cmd(&["cat-file", "blob", blob], repo_root).await?;
    if !out.status.success() {
        return Err(format!(
            "could not read {LANDING_CHECK_PATH}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let path = scratch.join(LAUNCHER_FILE);
    let write = {
        let (scratch, path) = (scratch.to_path_buf(), path.clone());
        move || {
            std::fs::create_dir_all(scratch)?;
            write_executable(&path, &out.stdout)
        }
    };
    let written = match tokio::task::spawn_blocking(write).await {
        Ok(written) => written,
        Err(e) => Err(std::io::Error::other(e)),
    };
    written.map_err(|e| {
        format!(
            "could not write the landing check to {}: {e}",
            path.display()
        )
    })?;
    Ok(path)
}

/// Reads `pipe` to its end and keeps the last [`MAX_OUTPUT_BYTES`]. Draining
/// the whole stream keeps a verbose check from failing on a closed pipe.
async fn read_tail(pipe: Option<impl AsyncRead + Unpin>) -> String {
    let mut kept = Vec::new();
    if let Some(mut pipe) = pipe {
        let mut chunk = [0u8; 8192];
        while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
            kept.extend_from_slice(&chunk[..n]);
            if kept.len() > 2 * MAX_OUTPUT_BYTES {
                kept.drain(..kept.len() - MAX_OUTPUT_BYTES);
            }
        }
    }
    let start = kept.len().saturating_sub(MAX_OUTPUT_BYTES);
    String::from_utf8_lossy(&kept[start..]).into_owned()
}

fn tail(output: &str) -> String {
    let lines: Vec<&str> = output.trim_end().lines().collect();
    lines[lines.len().saturating_sub(REASON_TAIL_LINES)..].join("\n")
}

fn kill_process_group(pid: u32) {
    // SAFETY: a negative pid names the process group `pid` leads. This module
    // created the group for its own child. A group id stays reserved while any
    // member lives, and an empty group is a harmless ESRCH.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

async fn remove_scratch(repo_root: &Path, dir: &Path) {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log_legacy!(
            "[LandingLane] could not remove landing check scratch {}: {e}",
            dir.display()
        ),
    }
    prune_worktrees(repo_root).await;
}

#[cfg(test)]
pub(crate) fn test_scope() -> &'static LandingCheckScope {
    static SCOPE: std::sync::OnceLock<LandingCheckScope> = std::sync::OnceLock::new();
    static WORKSPACE: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let workspace = WORKSPACE.get_or_init(|| tempfile::tempdir().expect("a test workspace"));
    SCOPE.get_or_init(|| LandingCheckScope::of_workspace(workspace.path()))
}

#[cfg(test)]
#[path = "landing_check_tests.rs"]
mod tests;
