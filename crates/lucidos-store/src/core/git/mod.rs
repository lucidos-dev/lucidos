mod conflict_probe;
mod sandbox;
pub use conflict_probe::{predict_merge_into_main, probe_merge, MergeProbe};
#[cfg(any(test, feature = "test-support"))]
pub use sandbox::with_git_sandbox;
pub use sandbox::{guarded_checkout, install_git_sandbox, Opening, ResolvedGit};

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

/// INVARIANT: Canonical absolute repo root, as the DB key of a per-branch marker.
///
/// Resolves symlinks, so the git hook and the engine produce the same row. The
/// hook derives its path from `git rev-parse --git-common-dir`, which can
/// answer relatively or through a symlink. An unresolved path would key a
/// second row nothing reads.
///
/// One definition for all three readers of those tables: the harden marker, the
/// plan marker, and the sweep a thread delete runs over both. It lived twice,
/// once per marker module, and a third copy in `api::threads::delete` would
/// have keyed its DELETEs on a path the writers never wrote.
pub fn canonical_repo_root(repo_root: &Path) -> String {
    repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf())
        .to_string_lossy()
        .to_string()
}

pub const GIT_TIMEOUT: Duration = Duration::from_secs(30);
pub const WORKTREE_CHECKOUT_TIMEOUT: Duration = Duration::from_secs(90);

/// INVARIANT: The git binary the engine launches, resolved once per process.
///
/// On macOS `/usr/bin/git` is the `xcrun` shim, which launches the real git as
/// a second process. Every launch costs tens of milliseconds there, so the shim
/// doubles the price of each call. The shim's git names its exec path, whose
/// `git` is the binary behind it.
///
/// Lazy, so it resolves after `core::user_path::augment_process_path` has set
/// the PATH it reads.
pub(crate) async fn git_program() -> &'static Path {
    static PROGRAM: tokio::sync::OnceCell<PathBuf> = tokio::sync::OnceCell::const_new();
    PROGRAM
        .get_or_init(|| async {
            if !is_xcrun_git_shim(git_on_path().as_deref(), cfg!(target_os = "macos")) {
                return PathBuf::from("git");
            }
            let probe = async {
                let git = lucidos_home::programs::unprivileged("git")?;
                tokio::process::Command::from(git)
                    .arg("--exec-path")
                    .output()
                    .await
            };
            let exec_path = match tokio::time::timeout(GIT_TIMEOUT, probe).await {
                Ok(Ok(o)) if o.status.success() => Some(o.stdout),
                _ => None,
            };
            git_program_from_exec_path(exec_path.as_deref())
        })
        .await
}

pub(super) fn git_on_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
}

/// INVARIANT: Only the `xcrun` shim is bypassed. Another `git` on PATH may be a wrapper
/// that injects config, credentials or auditing. Launching the binary behind
/// it would skip all of that.
fn is_xcrun_git_shim(path_git: Option<&Path>, macos: bool) -> bool {
    macos && path_git == Some(Path::new("/usr/bin/git"))
}

fn git_program_from_exec_path(stdout: Option<&[u8]>) -> PathBuf {
    let dir = stdout.map(|s| String::from_utf8_lossy(s).trim().to_string());
    match dir.filter(|d| !d.is_empty()) {
        Some(dir) if Path::new(&dir).join("git").is_file() => Path::new(&dir).join("git"),
        _ => PathBuf::from("git"),
    }
}

/// INVARIANT: Run a git command with the [`GIT_TIMEOUT`] ceiling. Always prepends
/// `-c core.quotepath=false` so non-ASCII paths come back as raw UTF-8 instead
/// of git's default `"...\NNN..."` form — every caller treats output as a path.
/// It also prepends [`AUTO_MAINTENANCE_OFF`] as `-c` pairs.
pub async fn git_cmd(args: &[&str], dir: &Path) -> Result<std::process::Output, String> {
    git_cmd_env(args, dir, &[]).await
}

pub async fn git_ran_ok(args: &[&str], dir: &Path) -> Result<(), String> {
    match git_cmd(args, dir).await {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e),
    }
}

pub async fn git_common_dir(dir: &Path) -> Result<PathBuf, String> {
    let out = git_cmd(&["rev-parse", "--git-common-dir"], dir).await?;
    if !out.status.success() {
        return Err(format!(
            "git rev-parse --git-common-dir failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return Err("git rev-parse --git-common-dir returned nothing".to_string());
    }
    Ok(dir.join(raw))
}

pub async fn git_main_worktree(dir: &Path) -> Result<PathBuf, String> {
    let out = git_cmd(&["worktree", "list", "--porcelain"], dir).await?;
    if !out.status.success() {
        return Err(format!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut first = stdout.lines().take_while(|line| !line.is_empty());
    let path = first
        .next()
        .and_then(|line| line.strip_prefix("worktree "))
        .ok_or("git worktree list named no worktree")?;
    if first.any(|line| line == "bare") {
        return Err("the repo is bare, so it has no main working tree".to_string());
    }
    let main = PathBuf::from(path);
    let same = |a: &Path, b: &Path| std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok();
    if same(&main, &git_common_dir(dir).await?) {
        return Err("git records no main working tree for this repo".to_string());
    }
    Ok(main)
}

pub fn lucidos_identity_env() -> Vec<(&'static str, &'static OsStr)> {
    vec![
        ("GIT_AUTHOR_NAME", OsStr::new("Lucidos")),
        ("GIT_AUTHOR_EMAIL", OsStr::new("lucidos@localhost")),
        ("GIT_COMMITTER_NAME", OsStr::new("Lucidos")),
        ("GIT_COMMITTER_EMAIL", OsStr::new("lucidos@localhost")),
    ]
}

pub async fn git_cmd_env(
    args: &[&str],
    dir: &Path,
    envs: &[(&str, &OsStr)],
) -> Result<std::process::Output, String> {
    git_cmd_env_timeout(args, dir, envs, GIT_TIMEOUT).await
}

pub async fn git_cmd_env_timeout(
    args: &[&str],
    dir: &Path,
    envs: &[(&str, &OsStr)],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let call = GitCall {
        envs,
        timeout,
        ..GitCall::default()
    };
    git_cmd_call(args, dir, call).await
}

/// INVARIANT: [`git_cmd`] for a command the engine may SIGKILL the moment it stops
/// waiting. Opt-in, because leaving a timed-out process alone is the right
/// default. Killing a half-written `commit` or `merge` strands a lock file over
/// a command that would have finished.
///
/// The opposite case is the pair `WORKTREE_ADMIN_MUTEX` guards.
/// Both write `$GIT_DIR/worktrees/<id>`, and a timeout releases that guard
/// while the process writes on. Whichever spawn holds the guard next then
/// races the one that gave up. Neither destroys anything pre-existing when
/// killed: a prune is idempotent, and an add owns only what this attempt is
/// creating.
pub async fn git_cmd_kill_on_timeout(
    args: &[&str],
    dir: &Path,
) -> Result<std::process::Output, String> {
    git_cmd_kill_on_timeout_with(args, dir, GIT_TIMEOUT).await
}

pub async fn git_cmd_kill_on_timeout_with(
    args: &[&str],
    dir: &Path,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let call = GitCall {
        timeout,
        kill_on_timeout: true,
        ..GitCall::default()
    };
    git_cmd_call(args, dir, call).await
}

/// How one git call differs from a plain [`git_cmd`].
pub struct GitCall<'a> {
    pub envs: &'a [(&'a str, &'a OsStr)],
    pub timeout: Duration,
    pub kill_on_timeout: bool,
    /// The one folder this call reaches beyond the git sandbox.
    pub opening: Opening<'a>,
    /// The sandbox to run under, when the caller resolved it already.
    pub resolved: Option<&'a ResolvedGit>,
    /// What git reads. Without it, git shares the engine's own stdin.
    pub stdin: Option<std::fs::File>,
    /// Where git writes its output instead of the returned [`std::process::Output`].
    pub stdout: Option<std::fs::File>,
    /// Run git in its own process group. A timeout stops the whole group,
    /// `SIGTERM` first, and dropping the call sends only `SIGTERM`, so git
    /// can remove its lock files.
    pub whole_tree: bool,
}

impl Default for GitCall<'_> {
    fn default() -> Self {
        Self {
            envs: &[],
            timeout: GIT_TIMEOUT,
            kill_on_timeout: false,
            opening: Opening::Nothing,
            resolved: None,
            stdin: None,
            stdout: None,
            whole_tree: false,
        }
    }
}

/// INVARIANT: Run `program` in the git sandbox, falling back to PATH's `git` when
/// `program` is gone.
///
/// The resolved binary can vanish under a running engine: a Homebrew upgrade
/// deletes the versioned keg its exec path named, while PATH's `git` follows
/// the upgrade. The check comes first, because a wrapped launch reports a
/// missing program as an ordinary exit.
async fn run_git(
    program: &Path,
    args: &[&str],
    dir: &Path,
    call: GitCall<'_>,
) -> std::io::Result<std::process::Output> {
    let program = if program.is_absolute() && !program.is_file() {
        PathBuf::from("git")
    } else {
        program.to_path_buf()
    };
    let sandbox = sandbox::for_call(args, call.opening, call.resolved)
        .await
        .map_err(std::io::Error::other)?;
    let mut cmd = sandbox.command(program)?;
    cmd.args(args)
        .current_dir(dir)
        .kill_on_drop(call.kill_on_timeout);
    if call.whole_tree {
        crate::runtime::process_group::isolate_in_process_group(&mut cmd);
    }
    // INVARIANT: `git status` refreshes a stale index under `index.lock`. That
    // lock makes a concurrent `git add` or `git commit` in the same worktree
    // die. Mandatory locks are unaffected. `git diff` ignores this
    // setting, so a probe uses the plumbing `diff-files` instead.
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    // INVARIANT: `dir` alone names the repository. A caller that needs one of
    // these passes it in `envs`.
    for var in REPOSITORY_SELECTING_VARS {
        cmd.env_remove(var);
    }
    for name in sandbox::withheld_env() {
        cmd.env_remove(name);
    }
    cmd.envs(call.envs.iter().copied());
    if let Some(stdin) = call.stdin {
        cmd.stdin(stdin);
    }
    cmd.stdout(
        call.stdout
            .map_or_else(std::process::Stdio::piped, Into::into),
    )
    .stderr(std::process::Stdio::piped());
    let child = cmd.spawn()?;
    if call.whole_tree {
        process_group_wait::wait(child, call.timeout, STOP_GRACE).await
    } else {
        child.wait_with_output().await
    }
}

pub async fn git_cmd_call(
    args: &[&str],
    dir: &Path,
    call: GitCall<'_>,
) -> Result<std::process::Output, String> {
    let maintenance_off: Vec<String> = AUTO_MAINTENANCE_OFF
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let mut full_args: Vec<&str> = Vec::with_capacity(args.len() + 2 + 2 * maintenance_off.len());
    full_args.push("-c");
    full_args.push("core.quotepath=false");
    // INVARIANT: `-c` reaches git before 2.31, which ignores the
    // `GIT_CONFIG_*` pairs the sandbox adds.
    for pair in &maintenance_off {
        full_args.push("-c");
        full_args.push(pair);
    }
    full_args.extend_from_slice(args);
    let (timeout, whole_tree) = (call.timeout, call.whole_tree);
    let run = run_git(git_program().await, &full_args, dir, call);
    let timed_out = || {
        format!(
            "git {} timed out after {}s",
            args.join(" "),
            timeout.as_secs()
        )
    };
    let finished = if whole_tree {
        Ok(run.await)
    } else {
        tokio::time::timeout(timeout, run).await
    };
    match finished {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::TimedOut => Err(timed_out()),
        Ok(Err(e)) => Err(format!("git {} failed: {}", args.join(" "), e)),
        Err(_) => Err(timed_out()),
    }
}

#[cfg(test)]
mod program_tests;
#[cfg(test)]
mod sandbox_tests;

use lucidos_events::core::git::REPOSITORY_SELECTING_VARS;
pub use lucidos_events::core::git::{AUTO_MAINTENANCE_OFF, MAINTENANCE_AUTO};
pub use lucidos_events::core::git_config_env::{
    append_git_config, git_config_vars, keep_auto_maintenance_off,
    keep_auto_maintenance_off_after_clear,
};
use lucidos_events::core::process_group_wait;

/// How long git gets to remove its lock files after `SIGTERM`.
pub const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(30);
pub use lucidos_events::core::git::{
    clear_inherited_repository, is_plan_file, lands_plan_files_only, needs_hardening,
};

pub const LANE_BRANCH_PREFIX: &str = "lane/";

pub fn lane_branch(batch_id: Uuid) -> String {
    format!("{LANE_BRANCH_PREFIX}{batch_id}")
}

pub fn lane_branch_batch(branch: &str) -> Option<Uuid> {
    branch
        .strip_prefix(LANE_BRANCH_PREFIX)
        .and_then(|id| Uuid::parse_str(id).ok())
}

pub fn is_lane_branch(branch: &str) -> bool {
    lane_branch_batch(branch).is_some()
}

pub const LANE_BRANCH_IS_NOT_A_CHANGE: &str =
    "A lane batch's integration branch lands through the landing lane, never as a change.";

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

/// INVARIANT: Directories whose files feed the served client bundle. Mirrors `watchDirs`
/// in `crates/lucidos-app/dev-build-watch.mjs`.
pub const CLIENT_BUNDLE_DIRS: &[&str] = &[
    "crates/lucidos-app/src/",
    "crates/lucidos-app/public/",
    "crates/lucidos-app/vite/",
    "packages/lucidos-sdk/src/",
];

/// INVARIANT: Single files that feed the served client bundle. Mirrors `watchFiles` in
/// `crates/lucidos-app/dev-build-watch.mjs`.
pub const CLIENT_BUNDLE_FILES: &[&str] = &[
    "crates/lucidos-app/index.html",
    "crates/lucidos-app/vite.config.ts",
    "crates/lucidos-app/atomic-dist.mjs",
    "crates/lucidos-app/package.json",
    "package.json",
    "package-lock.json",
];

pub fn files_have_client_update(files: &[String]) -> bool {
    files.iter().any(|f| {
        CLIENT_BUNDLE_FILES.contains(&f.as_str())
            || CLIENT_BUNDLE_DIRS.iter().any(|dir| f.starts_with(dir))
    })
}
