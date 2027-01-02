//! The *git sandbox*: every git command the engine starts runs under it.
//!
//! A repository's config, hooks, filters and drivers name programs, and an
//! agent can write all of them. Git starts them during a plain `status`, so
//! git itself runs inside the sandbox and they inherit it.

use std::path::Path;
use std::sync::OnceLock;

use crate::core::agent_sandbox::{GitSandbox, GuardedTree, Sandbox};
use crate::core::subprocess_secrets;

/// The one folder a git call reaches beyond an agent's own policy.
#[derive(Debug, Clone, Copy, Default)]
pub enum Opening<'a> {
    #[default]
    Nothing,
    /// Writable inside a read-only root.
    Writable(&'a Path),
    /// Readable inside a hidden root.
    ReadOnly(&'a Path),
}

/// INVARIANT: Tokens that `gh` and `glab` document for a git host. Git LFS and partial
/// clones download during `checkout` and `merge`, and their helpers read these.
const GIT_HOST_TOKENS: [&str; 7] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GITLAB_TOKEN",
    "GITLAB_ACCESS_TOKEN",
    "OAUTH_TOKEN",
];

/// Tests build many engines in one process, so none of them installs here.
/// They use [`with_git_sandbox`].
const TEST_BUILD: bool = cfg!(any(test, feature = "test-support"));

static INSTALLED: OnceLock<GitSandbox> = OnceLock::new();

/// Let this process run git. Each process calls it once, before its first git
/// command.
pub fn install_git_sandbox(sandbox: GitSandbox) {
    if !TEST_BUILD && INSTALLED.set(sandbox).is_err() {
        crate::log_legacy!("[Git] The git sandbox was already installed; keeping the first one");
    }
}

/// The git sandbox, resolved in async code for a blocking thread. Hold it for
/// one task only, because it keeps the policy it was resolved with.
#[derive(Debug, Clone)]
pub struct ResolvedGit(Sandbox);

impl ResolvedGit {
    pub async fn new() -> Result<Self, String> {
        Ok(Self(current(&[]).await?))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn under(sandbox: Sandbox) -> Self {
        Self(sandbox)
    }

    /// Run git from a thread that has no runtime to wait on. A caller inside
    /// one may block here too, because the work gets a thread of its own.
    pub fn run_blocking(
        &self,
        args: &[&str],
        dir: &Path,
        call: super::GitCall<'_>,
    ) -> Result<std::process::Output, String> {
        let call = super::GitCall {
            resolved: Some(self),
            ..call
        };
        let run = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?
                .block_on(super::git_cmd_call(args, dir, call))
        };
        std::thread::scope(|scope| scope.spawn(run).join())
            .unwrap_or_else(|_| Err("the git thread panicked".to_string()))
    }
}

pub(super) async fn for_call(
    args: &[&str],
    opening: Opening<'_>,
    resolved: Option<&ResolvedGit>,
) -> Result<Sandbox, String> {
    let sandbox = match resolved {
        Some(ResolvedGit(sandbox)) => sandbox.clone(),
        None => current(args).await?,
    };
    Ok(match opening {
        Opening::Nothing => sandbox,
        Opening::Writable(dir) => sandbox.opening_writable(dir),
        Opening::ReadOnly(dir) => sandbox.opening_read_only(dir),
    })
}

/// What the sandbox guards in the checkout at `repo`, or `None` when git runs
/// unconfined. An error means the sandbox itself could not be read.
///
/// INVARIANT: `core.worktree` can name another folder as the checkout, and an
/// agent can write that setting. Git then works alone, inside its sandbox.
pub async fn guarded_checkout(repo: &Path) -> Result<Option<GuardedTree>, String> {
    let sandbox = current(&[]).await?;
    if !sandbox.is_enforced() {
        return Ok(None);
    }
    let named = repo.to_path_buf();
    let guarded = tokio::task::spawn_blocking(move || {
        let root = named.canonicalize()?;
        Ok::<_, std::io::Error>(sandbox.guarded_tree(&root))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("cannot read {}: {e}", repo.display()))?;
    let Some(guarded) = guarded else {
        return Ok(None);
    };
    let top = super::git_cmd(&["rev-parse", "--show-toplevel"], repo).await?;
    if !top.status.success() {
        return Err(String::from_utf8_lossy(&top.stderr).trim().to_string());
    }
    let top = String::from_utf8_lossy(&top.stdout);
    Ok((Path::new(top.trim_end_matches('\n')) == guarded.root()).then_some(guarded))
}

#[cfg(not(any(test, feature = "test-support")))]
async fn current(_args: &[&str]) -> Result<Sandbox, String> {
    installed(INSTALLED.get()).await
}

pub(super) async fn installed(sandbox: Option<&GitSandbox>) -> Result<Sandbox, String> {
    sandbox
        .ok_or("this process installed no git sandbox")?
        .resolve()
        .await
        .map_err(|e| e.to_string())
}

/// The inherited variables git must not hand to a program it starts.
pub(super) fn withheld_env() -> impl Iterator<Item = &'static str> {
    without_host_tokens(subprocess_secrets::withheld_env())
}

pub(super) fn without_host_tokens<'a>(
    names: impl Iterator<Item = &'a str>,
) -> impl Iterator<Item = &'a str> {
    names.filter(|name| !GIT_HOST_TOKENS.contains(&name.to_ascii_uppercase().as_str()))
}

#[cfg(any(test, feature = "test-support"))]
type ForTest = std::sync::Arc<dyn Fn(&[&str]) -> Result<Sandbox, String> + Send + Sync>;

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    static FOR_TEST: ForTest;
}

/// Run `work` with each git command under the sandbox `choose` picks from its
/// arguments. An `Err` refuses the command, as an unavailable machine does.
#[cfg(any(test, feature = "test-support"))]
pub async fn with_git_sandbox<T>(
    choose: impl Fn(&[&str]) -> Result<Sandbox, String> + Send + Sync + 'static,
    work: impl std::future::Future<Output = T>,
) -> T {
    FOR_TEST.scope(std::sync::Arc::new(choose), work).await
}

#[cfg(any(test, feature = "test-support"))]
async fn current(args: &[&str]) -> Result<Sandbox, String> {
    match FOR_TEST.try_with(|choose| choose(args)) {
        Ok(chosen) => chosen,
        Err(_) if INSTALLED.get().is_some() => installed(INSTALLED.get()).await,
        Err(_) => Ok(Sandbox::unsandboxed()),
    }
}
