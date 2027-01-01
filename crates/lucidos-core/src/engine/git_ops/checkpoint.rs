use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::{git_cmd, git_cmd_env, lucidos_identity_env};

pub const CHECKPOINT_RETENTION_SECS: i64 = 30 * 24 * 60 * 60;

const CHECKPOINT_REFS: &str = "refs/lucidos/command-checkpoints/";

/// INVARIANT: Older engines also wrote a second snapshot per command here. Nothing
/// writes or reads it now, so the sweep only reclaims it. Registered in
/// `docs/temporary-measures.md` under "Retired command post-image sweep".
const RETIRED_POST_IMAGE_REFS: &str = "refs/lucidos/command-post-images/";

pub fn command_checkpoint_ref(checkpoint_id: &str) -> String {
    format!("{CHECKPOINT_REFS}{checkpoint_id}")
}

/// INVARIANT: The command that brings `<path>` back from a checkpoint.
///
/// `--overlay` is load-bearing: without it, restoring a folder deletes every
/// tracked file that was added there after the checkpoint.
/// `--literal-pathspecs` is too: without it, `report[1].csv` also matches and
/// overwrites `report1.csv`.
pub fn command_checkpoint_restore_command(checkpoint_id: &str) -> String {
    format!(
        "git --literal-pathspecs restore --overlay --source={} --worktree -- <path>",
        command_checkpoint_ref(checkpoint_id)
    )
}

struct TempIndex(tempfile::TempDir);

impl TempIndex {
    fn new() -> Result<Self, String> {
        tempfile::Builder::new()
            .prefix("lucidos-checkpoint-")
            .tempdir()
            .map(TempIndex)
            .map_err(|e| format!("create a checkpoint index dir: {e}"))
    }

    fn path(&self) -> PathBuf {
        self.0.path().join("index")
    }
}

fn ok_stdout(out: std::process::Output, what: &str) -> Result<String, String> {
    if !out.status.success() {
        return Err(format!(
            "{what}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Snapshot the workspace's git-visible content onto the checkpoint's ref.
/// The message names the thread and tool, never the command, which may hold a
/// secret.
pub async fn create_command_checkpoint(
    repo_root: &Path,
    checkpoint_id: &str,
    thread_id: Uuid,
    tool_name: &str,
) -> Result<(), String> {
    prune_expired_checkpoints(
        repo_root,
        chrono::Utc::now().timestamp(),
        CHECKPOINT_RETENTION_SECS,
    )
    .await;

    let ref_name = command_checkpoint_ref(checkpoint_id);
    let message = format!("lucidos command checkpoint: thread {thread_id}, tool {tool_name}");
    let index = TempIndex::new()?;
    let tmp_index = index.path();
    let mut env = vec![("GIT_INDEX_FILE", tmp_index.as_os_str())];
    env.extend(lucidos_identity_env());
    let envs: &[(&str, &OsStr)] = &env;

    ok_stdout(
        git_cmd_env(&["add", "-A"], repo_root, envs).await?,
        "git add -A (checkpoint)",
    )?;
    let tree = ok_stdout(
        git_cmd_env(&["write-tree"], repo_root, envs).await?,
        "git write-tree (checkpoint)",
    )?;
    let head = git_cmd(&["rev-parse", "--verify", "HEAD"], repo_root)
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let mut commit_args = vec!["commit-tree", &tree, "-m", &message];
    if let Some(head) = &head {
        commit_args.extend(["-p", head]);
    }
    let commit = ok_stdout(
        git_cmd_env(&commit_args, repo_root, envs).await?,
        "git commit-tree (checkpoint)",
    )?;
    ok_stdout(
        git_cmd(&["update-ref", &ref_name, &commit], repo_root).await?,
        "git update-ref (checkpoint)",
    )?;
    Ok(())
}

pub async fn prune_expired_checkpoints(repo_root: &Path, now_unix: i64, max_age_secs: i64) {
    let Ok(out) = git_cmd(
        &[
            "for-each-ref",
            "--format=%(refname) %(committerdate:unix)",
            CHECKPOINT_REFS,
            RETIRED_POST_IMAGE_REFS,
        ],
        repo_root,
    )
    .await
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let listing = String::from_utf8_lossy(&out.stdout);
    let cutoff = now_unix - max_age_secs;
    let mut expired = 0u32;
    for line in listing.lines() {
        let Some((ref_name, date)) = line.rsplit_once(' ') else {
            continue;
        };
        let Ok(committed) = date.trim().parse::<i64>() else {
            continue;
        };
        if committed > cutoff {
            continue;
        }
        match git_cmd(&["update-ref", "-d", ref_name], repo_root).await {
            Ok(out) if out.status.success() => expired += 1,
            Ok(out) => crate::log_legacy!(
                "[CommandGuard] failed to delete checkpoint ref {}: {}",
                ref_name,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => crate::log_legacy!(
                "[CommandGuard] failed to delete checkpoint ref {}: {}",
                ref_name,
                e
            ),
        }
    }
    if expired > 0 {
        crate::log_legacy!("[CommandGuard] reclaimed {expired} expired checkpoint ref(s)");
    }
}
