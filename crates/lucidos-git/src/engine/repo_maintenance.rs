//! The *repository maintenance pass*: the engine packs each repository a
//! workspace touches, because confined git runs no automatic maintenance
//! (ADR 0970).
//!
//! INVARIANT: The pass never prunes a worktree registration and never deletes
//! an object. It runs only git maintenance tasks that pack objects and refs,
//! one `--task` per call. A bare `git maintenance run` picks git's own task
//! list, which on 2.54 includes worktree-prune.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::core::git::{git_cmd, git_cmd_call, git_common_dir, GitCall, MAINTENANCE_AUTO};

/// The tasks the pass runs, in order. Each packs and drops nothing that is
/// not already in a newer pack.
pub const TASKS: [&str; 3] = ["loose-objects", "incremental-repack", "pack-refs"];

pub const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The first pass waits this long, so engine startup stays light.
pub const FIRST_PASS_DELAY: Duration = Duration::from_secs(10 * 60);

/// One task's ceiling. A large repack can take minutes.
pub const TASK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The repository roots the pass visits besides the workspace, read fresh
/// each pass.
pub type RepositoryRoots = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<PathBuf>, String>> + Send>> + Send + Sync,
>;

/// What one repository's pass did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoPass {
    /// Nothing ran, and why.
    Skipped(String),
    Ran {
        ran: Vec<String>,
        failed: Vec<String>,
    },
}

pub struct RepoMaintenance {
    workspace_root: PathBuf,
    repositories: RepositoryRoots,
}

impl RepoMaintenance {
    pub fn spawn(
        workspace_root: PathBuf,
        repositories: RepositoryRoots,
    ) -> tokio::task::JoinHandle<()> {
        let worker = Self {
            workspace_root,
            repositories,
        };
        tokio::spawn(async move {
            tokio::time::sleep(FIRST_PASS_DELAY).await;
            loop {
                worker.run_once().await;
                tokio::time::sleep(MAINTENANCE_INTERVAL).await;
            }
        })
    }

    async fn run_once(&self) {
        let mut roots = vec![self.workspace_root.clone()];
        match (self.repositories)().await {
            Ok(registered) => roots.extend(registered),
            Err(e) => log_legacy!("[RepoMaintenance] Cannot list repositories: {e}"),
        }
        for root in distinct(roots) {
            if let RepoPass::Skipped(why) = maintain_repository(&root, &TASKS).await {
                log_legacy!("[RepoMaintenance] Skipped {}: {why}", root.display());
            }
        }
    }
}

fn distinct(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    roots
        .into_iter()
        .filter(|root| seen.insert(root.canonicalize().unwrap_or_else(|_| root.clone())))
        .collect()
}

/// Run each of `tasks` the user has not turned off, one call per task. A task
/// git refuses or that fails is logged, and the others still run.
pub async fn maintain_repository(repo: &Path, tasks: &[&str]) -> RepoPass {
    match user_setting(repo, MAINTENANCE_AUTO).await {
        Err(e) => return RepoPass::Skipped(format!("cannot read {MAINTENANCE_AUTO}: {e}")),
        Ok(Some(false)) => return RepoPass::Skipped("the user turned maintenance off".into()),
        Ok(_) => {}
    }
    let mut wanted = Vec::new();
    for task in tasks {
        match user_setting(repo, &format!("maintenance.{task}.enabled")).await {
            Err(e) => return RepoPass::Skipped(format!("cannot read {task}'s setting: {e}")),
            Ok(Some(false)) => {}
            Ok(_) => wanted.push(*task),
        }
    }
    if wanted.is_empty() {
        return RepoPass::Skipped("the user turned every task off".into());
    }
    let (mut ran, mut failed) = (Vec::new(), Vec::new());
    for task in wanted {
        match run_task(repo, task).await {
            Ok(()) => ran.push(task.to_string()),
            Err(e) => {
                log_legacy!("[RepoMaintenance] {task} failed in {}: {e}", repo.display());
                failed.push(task.to_string());
            }
        }
    }
    RepoPass::Ran { ran, failed }
}

/// The one argv the pass gives git. It takes a single task, so no caller can
/// run `git maintenance run` bare.
fn maintenance_args(task: &str) -> [String; 4] {
    ["maintenance", "run", "--auto", &format!("--task={task}")].map(String::from)
}

async fn run_task(repo: &Path, task: &str) -> Result<(), String> {
    let args = maintenance_args(task);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let call = GitCall {
        timeout: TASK_TIMEOUT,
        whole_tree: true,
        ..GitCall::default()
    };
    let out = git_cmd_call(&args, repo, call).await;
    match out {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(e) => {
            report_left_lock(repo).await;
            Err(e)
        }
    }
}

/// The engine never deletes git's lock: it cannot tell whose it is.
async fn report_left_lock(repo: &Path) {
    let Ok(common) = git_common_dir(repo).await else {
        return;
    };
    let lock = common.join("objects/maintenance.lock");
    if tokio::fs::symlink_metadata(&lock).await.is_ok() {
        log_legacy!(
            "[RepoMaintenance] {} is still held after a stopped run. Later passes skip it until git releases it.",
            lock.display()
        );
    }
}

/// The user's own boolean setting for `key`, ignoring the values Lucidos passes
/// on the command line. `None` when unset.
async fn user_setting(repo: &Path, key: &str) -> Result<Option<bool>, String> {
    let out = git_cmd(
        &["config", "--type=bool", "--show-scope", "--get-all", key],
        repo,
    )
    .await?;
    if out.status.code() == Some(1) && out.stdout.is_empty() {
        return Ok(None);
    }
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .rfind(|(scope, _)| *scope != "command");
    match last {
        None => Ok(None),
        Some((_, "true")) => Ok(Some(true)),
        Some((_, "false")) => Ok(Some(false)),
        Some((_, other)) => Err(format!("git printed {other:?} for {key}")),
    }
}

#[cfg(test)]
#[path = "repo_maintenance_tests.rs"]
mod tests;
