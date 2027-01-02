//! The OS sandbox around every agent-steered spawn (ADR 0645).
//!
//! A caller holding the pool resolves a [`Sandbox`] once, with
//! [`Sandbox::resolve`]. That is where it fails closed: where this machine
//! cannot sandbox and the owner has not opted out, nothing starts. The spawn
//! site then mints each [`SandboxedCommand`] from it. The backends live in the
//! `lucidos-agent-sandbox` crate. This module decides what they deny.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use lucidos_agent_sandbox::{
    docker, ps_shim, push_unique, start_up, temp_dirs, Availability, Placement, Policy,
    PolicyEntries,
};
pub use lucidos_agent_sandbox::{ExactWriteScopeUnavailable, MountNamespaceCause};
use lucidos_home::saved_docker::SavedDocker;
use lucidos_home::write_refusal::OTHER_WORKSPACE_REFUSED;
pub use lucidos_home::write_refusal::{OtherWorkspaces, OTHER_WORKSPACES_ENV};
use sqlx::PgPool;

use crate::core::git::{append_git_config, AUTO_MAINTENANCE_OFF};
use crate::core::pinned_path::PinnedPath;
use crate::core::prefs;
use crate::engine::event_bus::{BusEvent, EventEmitter, SystemEvent};
use crate::engine::thread_events::permission::{Action, PermissionRow};

pub use crate::core::sandboxed_command::{apply_private_defaults, CommandSetup, SandboxedCommand};

mod apparmor;
mod scratch;
pub use scratch::ThreadScratch;

pub use apparmor::AppArmorAdvice;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug)]
pub struct LinuxSandboxUnavailable(pub String);

impl std::fmt::Display for LinuxSandboxUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} What the sandbox allows: the knowhow system-knowhow/agent-sandbox.",
            refusal(&self.0)
        )
    }
}

impl std::error::Error for LinuxSandboxUnavailable {}

/// Set on every sandboxed child. An engine that finds it already runs inside
/// a Lucidos sandbox, as when an agent starts a test engine.
pub const SANDBOXED_ENV: &str = "LUCIDOS_AGENT_SANDBOXED";

/// Whether agent-steered spawns run sandboxed here, and why not.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SandboxStatus {
    Enforced,
    /// This engine runs inside another Lucidos sandbox that cannot nest
    /// (macOS). Its children stay inside that one, which guards the outer
    /// home, not this engine's own.
    Inherited,
    /// This machine cannot apply the sandbox, so every covered spawn refuses.
    Unavailable {
        reason: String,
    },
    /// The owner turned on `agents_unsandboxed`.
    OwnerOptedOut,
}

/// What this machine can do, before the owner preference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Machine {
    Available,
    Inherited,
    Unavailable(String),
}

/// The machine fact from a probe result. A failed probe under the marker means
/// an outer seatbelt refused to nest, not a machine without one. Landlock
/// nests, so on Linux the probe passes and the marker never decides.
pub fn machine_from(probe: Availability, marked: bool) -> Machine {
    match probe {
        Availability::Available => Machine::Available,
        Availability::Unavailable(_) if marked => Machine::Inherited,
        Availability::Unavailable(reason) => Machine::Unavailable(reason),
    }
}

/// The status from the machine fact and the owner preference. The preference
/// wins, so an opted-out machine never refuses.
pub fn status_from(machine: &Machine, opted_out: bool) -> SandboxStatus {
    match (opted_out, machine) {
        (true, _) => SandboxStatus::OwnerOptedOut,
        (false, Machine::Available) => SandboxStatus::Enforced,
        (false, Machine::Inherited) => SandboxStatus::Inherited,
        (false, Machine::Unavailable(reason)) => SandboxStatus::Unavailable {
            reason: reason.clone(),
        },
    }
}

/// This machine's status, read fresh from the preference each call.
pub async fn status(pool: &PgPool) -> SandboxStatus {
    status_from(&machine().await, owner_opted_out(pool).await)
}

/// The owner preference, read fresh. The program resolver learns it here too.
pub async fn owner_opted_out(pool: &PgPool) -> bool {
    let opted_out = prefs::AGENTS_UNSANDBOXED.read(pool).await;
    lucidos_home::programs::set_agents_unsandboxed(opted_out);
    opted_out
}

/// Why this machine cannot sandbox agents, or `None` when it can. A machine
/// fact, unlike [`status`]: the owner preference does not change it.
pub async fn unavailable_reason() -> Option<String> {
    match machine().await {
        Machine::Available | Machine::Inherited => None,
        Machine::Unavailable(reason) => Some(reason),
    }
}

/// Whether this machine's sandbox lets an agent empty a file it protects:
/// Linux below Landlock ABI 3. A machine fact, like [`unavailable_reason`].
pub async fn truncation_unguarded() -> bool {
    confines_agents().await && !lucidos_agent_sandbox::guards_truncation()
}

/// Whether a trigger's write scope leaves metadata outside it open:
/// permissions, owners, times and xattrs. Linux under Landlock alone, where
/// the kernel refuses an unprivileged user namespace. A machine fact.
pub async fn metadata_report() -> MetadataReport {
    if !confines_agents().await {
        return MetadataReport::default();
    }
    match metadata_report_on_available_host().await {
        Ok(report) => report,
        Err(e) => {
            crate::log_legacy!("[AgentSandbox] Metadata probe did not finish: {e}");
            MetadataReport {
                unguarded: true,
                apparmor: None,
            }
        }
    }
}

#[derive(Default)]
pub struct MetadataReport {
    pub unguarded: bool,
    pub apparmor: Option<AppArmorAdvice>,
}

async fn metadata_report_on_available_host() -> Result<MetadataReport, BoxError> {
    if !lucidos_agent_sandbox::guards_truncation() {
        return Ok(MetadataReport::default());
    }
    tokio::task::spawn_blocking(|| match lucidos_agent_sandbox::metadata_protection() {
        Ok(()) => Ok(MetadataReport::default()),
        Err(cause @ MountNamespaceCause::ProbeIncomplete) => {
            Err(ExactWriteScopeUnavailable::MountNamespaceUnavailable(cause).into())
        }
        Err(cause) => Ok(MetadataReport {
            unguarded: true,
            apparmor: AppArmorAdvice::for_executable(
                cause,
                crate::paths::published_engine_exe().as_deref(),
            ),
        }),
    })
    .await?
}

pub fn exact_write_scope_guidance(reason: &ExactWriteScopeUnavailable) -> String {
    let ExactWriteScopeUnavailable::MountNamespaceUnavailable(
        MountNamespaceCause::AppArmorMissingProfile | MountNamespaceCause::AppArmorProfile { .. },
    ) = reason
    else {
        return reason.to_string();
    };
    let executable = crate::paths::published_engine_exe()
        .as_deref()
        .map_or_else(|| "lucidos-engine".into(), apparmor::display_executable);
    format!(
        "{reason} Engine: {executable}. See {}.",
        apparmor::SETTINGS_PAGE
    )
}

/// Whether this machine can apply the sandbox. A machine fact, like
/// [`unavailable_reason`].
pub async fn confines_agents() -> bool {
    matches!(machine().await, Machine::Available)
}

/// Where work that belongs to no thread finds Docker: the workspace's own socket
/// of the *Docker relay*. Unset until the engine opens it.
static WORKSPACE_DOCKER: OnceLock<Arc<Path>> = OnceLock::new();

pub fn set_workspace_docker(relay: &Path) {
    WORKSPACE_DOCKER.get_or_init(|| relay.into());
}

static MACHINE: OnceLock<Machine> = OnceLock::new();

/// The probe, run once per engine. A kernel or OS cannot gain or lose the
/// sandbox while the engine runs.
pub async fn machine() -> Machine {
    if let Some(known) = MACHINE.get() {
        return known.clone();
    }
    let probed = tokio::task::spawn_blocking(lucidos_agent_sandbox::probe)
        .await
        .unwrap_or_else(|e| Availability::Unavailable(format!("the probe did not finish: {e}")));
    let machine = machine_from(probed, std::env::var_os(SANDBOXED_ENV).is_some());
    MACHINE.get_or_init(|| machine).clone()
}

/// What every covered spawn of one caller runs under. Only [`Sandbox::resolve`]
/// makes one that sandboxes, so a site that takes it cannot skip the gate.
#[derive(Debug, Clone)]
pub struct Sandbox(Mode);

pub use crate::engine::thread_events::SandboxMode;

#[derive(Debug, Clone)]
enum Mode {
    Enforced {
        policy: Arc<Policy>,
        writes: WriteBoundary,
        /// The folders its children may create in a *guarded folder*. A narrower
        /// policy never carries it over.
        placement: Option<Arc<Placement>>,
        /// The *Docker relay* socket its children get in place of the daemon.
        docker: Option<Arc<Path>>,
    },
    /// Children run bare, inside the outer sandbox this engine inherited.
    Inherited,
    OwnerOptedOut,
    /// Children run bare under a live `run-confinement-tests` permission.
    PermittedOutside,
}

#[derive(Debug, Clone)]
enum WriteBoundary {
    Standard,
    Agent(ThreadScratch),
    /// An agent whose writes `writes_only_under` narrowed.
    ConfinedAgent(ThreadScratch),
    Minimum(ThreadScratch),
    Confined,
    StrictReview,
}

impl Sandbox {
    /// The mode of this resolved value, without reading preferences again.
    pub fn mode(&self) -> SandboxMode {
        match self.0 {
            Mode::Enforced {
                writes: WriteBoundary::Minimum(_),
                ..
            } => SandboxMode::OwnerOptedOut,
            Mode::Enforced { .. } => SandboxMode::Enforced,
            Mode::Inherited => SandboxMode::Inherited,
            Mode::OwnerOptedOut => SandboxMode::OwnerOptedOut,
            Mode::PermittedOutside => SandboxMode::PermittedOutside,
        }
    }

    /// The policy of this executing process. Bare processes use current hidden
    /// roots for early refusal, but their mode cannot reopen any subtree.
    pub fn policy_for_execution(&self, workspace: &Path) -> Policy {
        match &self.0 {
            Mode::Enforced {
                policy,
                writes: WriteBoundary::Minimum(_),
                ..
            } => {
                let mut guard = (**policy).clone();
                let owner = policy_for(workspace);
                guard.private.extend(owner.private);
                for path in owner.hidden {
                    push_unique(&mut guard.hidden, path);
                }
                guard
            }
            Mode::Enforced { policy, .. } => (**policy).clone(),
            _ => policy_for(workspace),
        }
    }

    /// The sandbox for an agent of the workspace at `workspace`. Refuses with
    /// an error naming the preference when this machine cannot apply it.
    pub async fn resolve(pool: &PgPool, workspace: &Path) -> Result<Sandbox, BoxError> {
        resolve_under(
            pool,
            NOTICE_BUS.get().map(|b| b.as_ref()),
            &machine().await,
            workspace,
        )
        .await
    }

    /// A passive binary probe uses the workspace policy without publishing a
    /// refusal notice. It needs no workspace writes.
    pub async fn resolve_for_probe(pool: &PgPool, workspace: &Path) -> Result<Sandbox, BoxError> {
        Ok(resolve_under(pool, None, &machine().await, workspace)
            .await?
            .writes_only_under(&[]))
    }

    /// No sandbox, for the confinement tests, which apply their own. Only a live
    /// `run-confinement-tests` permission builds it, and only the confinement
    /// route asks: it is the one bare spawn the engine makes for an agent.
    pub fn outside_for_confinement(permission: &PermissionRow) -> Option<Sandbox> {
        permission
            .is_live_for(Action::RunConfinementTests)
            .then_some(Sandbox(Mode::PermittedOutside))
    }

    /// No sandbox at all, for tests that spawn a fake.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unsandboxed() -> Sandbox {
        Sandbox(Mode::OwnerOptedOut)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn enforced_for_test(policy: Policy) -> Sandbox {
        Sandbox(Mode::Enforced {
            policy: Arc::new(policy),
            writes: WriteBoundary::Standard,
            placement: None,
            docker: None,
        })
    }

    /// This sandbox for a new thread, with real private scratch of its own.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_new_scratch_for_test(self) -> Sandbox {
        let scratch = ThreadScratch::acquire(uuid::Uuid::new_v4()).unwrap();
        self.with_thread_scratch(scratch).unwrap()
    }

    /// The inherited mode, for tests of what an active sandbox changes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inherited() -> Sandbox {
        Sandbox(Mode::Inherited)
    }

    /// `program` under this sandbox. Add arguments, environment and stdio to
    /// it as to any other command.
    pub fn command(&self, program: impl AsRef<OsStr>) -> std::io::Result<SandboxedCommand> {
        let program = program.as_ref();
        let mut cmd = match &self.0 {
            Mode::Enforced {
                policy,
                placement,
                docker,
                ..
            } => {
                watch_refused_writes(policy);
                let mut policy = Cow::Borrowed(&**policy);
                if let Some(relay) = docker {
                    push_unique(
                        &mut policy.to_mut().connectable_sockets,
                        relay.to_path_buf(),
                    );
                }
                let cmd = match placement {
                    Some(placement) => {
                        lucidos_agent_sandbox::command_placing(program, &policy, placement)?
                    }
                    None => lucidos_agent_sandbox::command(program, &policy)?,
                };
                SandboxedCommand::confined(cmd.into(), program, docker.clone())
            }
            Mode::Inherited | Mode::OwnerOptedOut | Mode::PermittedOutside => {
                SandboxedCommand::bare(tokio::process::Command::new(program))
            }
        };
        if self.is_active() {
            cmd.env(SANDBOXED_ENV, "1");
        }
        if !matches!(self.0, Mode::Inherited) {
            match self.other_workspaces().env_value() {
                Some(named) => cmd.env(OTHER_WORKSPACES_ENV, named),
                None => cmd.env_remove(OTHER_WORKSPACES_ENV),
            };
        }
        if let Some(root) = self.thread_scratch() {
            cmd.private_defaults(root, self.compile_wrapper());
        }
        append_git_config(&mut cmd, &AUTO_MAINTENANCE_OFF);
        Ok(cmd)
    }

    /// The workspaces it closes to its children, to explain a refusal there.
    pub fn other_workspaces(&self) -> OtherWorkspaces {
        match &self.0 {
            Mode::Enforced { policy, .. } if !policy.other_workspaces.is_empty() => {
                let resolved = policy.resolved();
                OtherWorkspaces::new(
                    resolved.other_workspaces,
                    resolved.writable_within_read_only,
                )
            }
            _ => OtherWorkspaces::default(),
        }
    }

    pub async fn for_thread(
        pool: &PgPool,
        workspace: &Path,
        cwd: &Path,
        id: uuid::Uuid,
    ) -> Result<Self, BoxError> {
        match machine().await {
            Machine::Available => (),
            Machine::Inherited => return Err("Cannot start a coding agent under an inherited sandbox. Run the engine outside the sandbox.".into()),
            Machine::Unavailable(reason) => {
                if let Some(bus) = NOTICE_BUS.get() {
                    notify_refusal(pool, bus.as_ref(), &reason).await;
                }
                return Err(Box::new(LinuxSandboxUnavailable(reason)));
            }
        }
        require_exact_write_scope().await?;
        for path in [
            workspace,
            cwd,
            &workspace.join(crate::core::DATA_DIR),
            &workspace.join(".lucidos"),
        ] {
            if temp_dirs::is_shared(path) {
                return Err(format!(
                    "{} Move {} outside shared temporary storage.",
                    temp_dirs::SHARED_REFUSAL,
                    path.display()
                )
                .into());
            }
        }
        let base = Self::resolve(pool, workspace).await?;
        let workspace = workspace.to_owned();
        let cwd = cwd.to_owned();
        tokio::task::spawn_blocking(move || {
            let scratch = ThreadScratch::acquire(id)?;
            for path in [&workspace, &cwd] {
                let root = path.canonicalize()?;
                if root.starts_with(scratch.path()) || scratch.path().starts_with(&root) {
                    return Err(std::io::Error::other(
                        "Private scratch overlaps the workspace or checkout",
                    ));
                }
            }
            if matches!(base.0, Mode::OwnerOptedOut) {
                prepare_home();
            }
            base.with_thread_scratch(scratch)
        })
        .await?
        .map_err(|error| format!("Cannot prepare private temporary storage: {error}").into())
    }

    fn with_thread_scratch(self, scratch: ThreadScratch) -> std::io::Result<Self> {
        let (mut policy, writes, docker) = match self.0 {
            Mode::Enforced { policy, docker, .. } => (
                Arc::unwrap_or_clone(policy),
                WriteBoundary::Agent(scratch.clone()),
                docker,
            ),
            Mode::OwnerOptedOut => {
                let mut policy = Policy::default();
                if let Some(roots) = start_up::Roots::for_machine() {
                    start_up::guard_launchers(&mut policy, &roots);
                }
                if let Some(home) = lucidos_home::path() {
                    policy.hidden.push(spare_folders_in(&home));
                }
                (policy, WriteBoundary::Minimum(scratch.clone()), None)
            }
            _ => {
                return Err(std::io::Error::other(
                    "A coding agent needs a fresh sandbox",
                ))
            }
        };
        policy.protect_shared_temp()?;
        scratch::isolate(&mut policy, scratch.path())?;
        Ok(Self(Mode::Enforced {
            policy: Arc::new(policy),
            writes,
            placement: None,
            docker,
        })
        .placing_folders())
    }

    pub fn confinement_scratch(
        &self,
        id: Option<uuid::Uuid>,
    ) -> std::io::Result<Option<ThreadScratch>> {
        if !matches!(self.0, Mode::PermittedOutside) {
            return Ok(None);
        }
        let id = id.ok_or_else(|| std::io::Error::other("Missing confinement thread"))?;
        ThreadScratch::acquire(id).map(Some)
    }

    pub fn thread_scratch(&self) -> Option<&Path> {
        match &self.0 {
            Mode::Enforced {
                writes:
                    WriteBoundary::Agent(scratch)
                    | WriteBoundary::ConfinedAgent(scratch)
                    | WriteBoundary::Minimum(scratch),
                ..
            } => Some(scratch.path()),
            Mode::Enforced {
                policy,
                writes: WriteBoundary::StrictReview,
                ..
            } => policy.write_scope.as_ref()?.first().map(PathBuf::as_path),
            _ => None,
        }
    }

    /// This sandbox, whose children may also create folders in `~/.config` and
    /// the like on Linux. Landlock alone refuses that beside a protected path.
    ///
    /// INVARIANT: Only a start under the policy that every agent shares asks for it.
    pub fn placing_folders(&self) -> Sandbox {
        let mut placing = self.clone();
        if let Mode::Enforced { placement, .. } = &mut placing.0 {
            *placement = folder_placement().map(Arc::new);
        }
        placing
    }

    fn without_new_folders(&self) -> Sandbox {
        let mut plain = self.clone();
        if let Mode::Enforced { placement, .. } = &mut plain.0 {
            *placement = None;
        }
        plain
    }

    /// Confine writes to `roots`, scratch and `/dev`. Reads stay as they were.
    pub fn writes_only_under(&self, roots: &[PathBuf]) -> Sandbox {
        match &self.0 {
            Mode::Enforced {
                policy,
                writes,
                docker,
                ..
            } => Sandbox(Mode::Enforced {
                policy: Arc::new({
                    let mut scope = roots.to_vec();
                    if let Some(root) = self.thread_scratch() {
                        scope.push(root.to_owned());
                    }
                    policy.confine_writes(&scope)
                }),
                writes: match writes {
                    WriteBoundary::Agent(scratch) => WriteBoundary::ConfinedAgent(scratch.clone()),
                    WriteBoundary::ConfinedAgent(_)
                    | WriteBoundary::Minimum(_)
                    | WriteBoundary::StrictReview => writes.clone(),
                    _ => WriteBoundary::Confined,
                },
                placement: None,
                docker: docker.clone(),
            }),
            other => Sandbox(other.clone()),
        }
    }

    /// Like `writes_only_under`, but `roots` replace the caller's own write scope
    /// instead of narrowing it. For engine setup the caller could not do itself.
    pub fn for_setup_under(&self, roots: &[PathBuf]) -> Sandbox {
        let mut wider = self.without_new_folders();
        let Mode::Enforced { policy, .. } = &mut wider.0 else {
            return wider;
        };
        Arc::make_mut(policy).write_scope = None;
        wider.writes_only_under(roots)
    }

    /// Every review sub-thread runs under this exact write scope, or refuses to
    /// start. Unlike `writes_only_under`, it grants no ambient temp roots.
    pub async fn for_review(&self, private: &impl AsRef<Path>) -> std::io::Result<Sandbox> {
        self.for_review_with_probe(private, require_exact_write_scope().await)
    }

    /// Create a private scratch directory for a review sub-thread, verified to
    /// sit outside the workspace, snapshot, main checkout, and git common dir.
    pub async fn prepare_review_tempdir(
        thread_id: uuid::Uuid,
        workspace: &Path,
        worktree: &Path,
    ) -> std::io::Result<ThreadScratch> {
        let private = ThreadScratch::acquire(thread_id)?;
        let root = private.path().canonicalize()?;
        let workspace = workspace.canonicalize()?;
        let snapshot = worktree.canonicalize()?;
        let git_dir = crate::core::git::git_common_dir(&snapshot)
            .await
            .map_err(std::io::Error::other)?
            .canonicalize()?;
        let checkout = crate::core::git::git_main_worktree(&snapshot)
            .await
            .map_err(std::io::Error::other)?
            .canonicalize()?;
        if [workspace, snapshot, checkout, git_dir]
            .iter()
            .any(|tree| root.starts_with(tree) || tree.starts_with(&root))
        {
            return Err(std::io::Error::other(
                "Review could not create private state outside the workspace and repository.",
            ));
        }
        Ok(private)
    }

    pub(crate) fn for_review_with_probe(
        &self,
        private: &impl AsRef<Path>,
        exact_write_scope: std::io::Result<()>,
    ) -> std::io::Result<Sandbox> {
        let Mode::Enforced { policy, .. } = &self.0 else {
            let reason = match self.0 {
                Mode::OwnerOptedOut => {
                    "Review sub-threads require the OS sandbox; re-enable the agent sandbox to run reviews."
                }
                Mode::Inherited => {
                    "Review sub-threads cannot enforce an exact write policy inside an inherited sandbox."
                }
                Mode::PermittedOutside => {
                    "Review sub-threads cannot run outside the OS sandbox."
                }
                Mode::Enforced { .. } => unreachable!(),
            };
            return Err(std::io::Error::other(reason));
        };
        if self.mode() == SandboxMode::OwnerOptedOut {
            return Err(std::io::Error::other("Review sub-threads require the OS sandbox; re-enable the agent sandbox to run reviews."));
        }
        exact_write_scope?;
        let mut policy = (**policy).clone();
        policy.protect_shared_temp()?;
        let root = private.as_ref().canonicalize()?;
        scratch::isolate(&mut policy, &root)?;
        policy.write_scope = Some(vec![root, PathBuf::from("/dev/null")]);
        Ok(Sandbox(Mode::Enforced {
            policy: Arc::new(policy),
            writes: WriteBoundary::StrictReview,
            placement: None,
            docker: None,
        }))
    }

    pub fn is_strict_review(&self) -> bool {
        matches!(
            self.0,
            Mode::Enforced {
                writes: WriteBoundary::StrictReview,
                ..
            }
        )
    }

    /// This sandbox with `dir` readable inside a hidden root, and never writable.
    /// A pi process sees its own profile through it.
    pub fn opening_read_only(&self, dir: &Path) -> Sandbox {
        let mut opened = self.clone();
        if let Mode::Enforced { policy, .. } = &mut opened.0 {
            *policy = Arc::new(policy.open_read_only(dir));
        }
        opened
    }

    /// This sandbox with `dir` writable inside a read-only root, without
    /// widening `AGENT_WRITABLE_SUBPATHS` for other agent spawns.
    /// Used by the frontend preview for its dedicated Unix socket directory.
    pub fn opening_writable(&self, dir: &Path) -> Sandbox {
        let mut opened = self.clone();
        if let Mode::Enforced { policy, .. } = &mut opened.0 {
            *policy = Arc::new(policy.open_writable(dir));
        }
        opened
    }

    /// This sandbox for the thread that works in `worktree`, a folder of
    /// `workspace`. Every other worktree stays read-only.
    pub fn for_worktree(&self, workspace: &Path, worktree: &Path) -> Sandbox {
        match worktree_around(workspace, worktree) {
            Some(own) => self.opening_writable(&own),
            None => self.clone(),
        }
    }

    /// The sandbox of the compile server, which builds in the worktrees that
    /// `scope` names. An error where this sandbox confines nothing itself.
    ///
    /// INVARIANT: It sees no thread's private scratch, and refuses what an agent
    /// may not write in shared temporary storage.
    pub fn for_compile_server(&self, scope: &CompileServerScope) -> std::io::Result<Sandbox> {
        if !self.is_enforced() {
            return Err(std::io::Error::other("the sandbox confines nothing"));
        }
        let mut policy = policy_for_compile_server(scope);
        policy.protect_shared_temp()?;
        push_unique(&mut policy.hidden, scratch::account_parent()?);
        Ok(Sandbox(Mode::Enforced {
            policy: Arc::new(policy),
            writes: WriteBoundary::Standard,
            placement: None,
            docker: None,
        }))
    }

    /// The program its children compile Rust through, or `None` for the plain
    /// compiler. Only the engine starts the server behind it.
    pub fn compile_wrapper(&self) -> Option<PathBuf> {
        (self.is_enforced() && self.compile_cache() == AgentSandbox::Shared)
            .then(compile_server_wrapper)
            .flatten()
    }

    /// This sandbox for engine git, which works in every worktree.
    pub fn for_engine_git(&self, workspace: &Path) -> Sandbox {
        self.opening_writable(&workspace.join(crate::paths::WORKTREES_SUBPATH))
    }

    pub async fn for_hook_choices(&self) -> std::io::Result<Sandbox> {
        let exact_write_scope = if self.is_enforced() {
            require_exact_write_scope().await
        } else {
            Ok(())
        };
        self.for_hook_choices_with_probe(exact_write_scope)
    }

    fn for_hook_choices_with_probe(
        &self,
        exact_write_scope: std::io::Result<()>,
    ) -> std::io::Result<Sandbox> {
        let Mode::Enforced { policy, .. } = &self.0 else {
            return Err(std::io::Error::other(
                "Hook choices need a sandbox that confines file contents and metadata.",
            ));
        };
        exact_write_scope?;
        let mut policy = (**policy).clone();
        policy.write_scope = Some(vec![PathBuf::from("/dev")]);
        Ok(Sandbox(Mode::Enforced {
            policy: Arc::new(policy),
            writes: WriteBoundary::Confined,
            placement: None,
            docker: None,
        }))
    }

    pub fn for_trigger(&self, workspace: &Path, folders: &[PathBuf]) -> Sandbox {
        self.with_trigger_write_scope(
            workspace,
            folders,
            lucidos_agent_sandbox::guards_truncation(),
        )
    }

    fn with_trigger_write_scope(
        &self,
        workspace: &Path,
        folders: &[PathBuf],
        supported: bool,
    ) -> Sandbox {
        let mut narrowed = self.without_new_folders();
        let Mode::Enforced { policy, writes, .. } = &mut narrowed.0 else {
            return narrowed;
        };
        if !supported {
            return narrowed;
        }
        Arc::make_mut(policy).write_scope = Some(
            std::iter::once(
                workspace
                    .canonicalize()
                    .unwrap_or_else(|_| workspace.to_path_buf()),
            )
            .chain(temp_dirs::roots().iter().cloned())
            .chain(folders.iter().cloned())
            // `/dev/shm`, `/dev/fd` and `/dev/stderr` need it, as under
            // `Policy::confine_writes`.
            .chain([PathBuf::from("/dev")])
            .collect(),
        );
        if matches!(writes, WriteBoundary::StrictReview) {
            *writes = WriteBoundary::Confined;
        }
        narrowed
    }

    /// Whether its children reach Docker only through the *Docker relay*. An
    /// owner who turned the sandbox off keeps their own Docker, even under the
    /// scratch boundary every coding agent gets.
    pub fn takes_docker_relay(&self) -> bool {
        self.is_enforced() && self.mode() == SandboxMode::Enforced
    }

    /// This sandbox, whose children find Docker at the *Docker relay* socket
    /// `relay` instead of the workspace's own. A review stays without one.
    pub fn reaching_docker_through(&self, relay: &Path) -> Sandbox {
        let mut reaching = self.clone();
        if !self.takes_docker_relay() {
            return reaching;
        }
        if let Mode::Enforced { docker, .. } = &mut reaching.0 {
            *docker = Some(relay.into());
        }
        reaching
    }

    pub fn has_trigger_write_scope(&self) -> bool {
        matches!(&self.0, Mode::Enforced { policy, .. } if policy.write_scope.is_some())
    }

    /// Best-effort Seatbelt denials, one per line, for a trigger subprocess, from the stream
    /// [`Self::command`] started. Only the launch PID and timestamps match.
    pub async fn seatbelt_write_refusal(
        &self,
        pid: Option<u32>,
        started: chrono::DateTime<chrono::Utc>,
    ) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            let pid = pid.filter(|_| self.has_trigger_write_scope())?;
            let refused = lucidos_agent_sandbox::seatbelt_log::refused_writes(pid, started).await;
            let lines: Vec<String> = refused
                .iter()
                .map(|path| format!("{}{path}", lucidos_home::write_refusal::REFUSED_WRITE))
                .collect();
            (!lines.is_empty()).then(|| lines.join("\n"))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (pid, started);
            None
        }
    }

    /// What a trigger subprocess that exited 0 left about refused writes: its
    /// output and any Seatbelt denial. A script can catch a refusal and still
    /// succeed, so its output is the only trace on Linux.
    pub async fn refusal_evidence(
        &self,
        pid: Option<u32>,
        started: chrono::DateTime<chrono::Utc>,
        output: String,
    ) -> Option<String> {
        if !self.has_trigger_write_scope() {
            return None;
        }
        Some(match self.seatbelt_write_refusal(pid, started).await {
            Some(denial) => format!("{output}\n{denial}"),
            None => output,
        })
    }

    /// Whether this sandbox's own policy keeps its children from reading
    /// `path`. An inherited sandbox guards another home, so it says no.
    pub fn hides(&self, path: &Path) -> bool {
        match &self.0 {
            Mode::Enforced { policy, .. } => policy.hides(path),
            Mode::Inherited | Mode::OwnerOptedOut | Mode::PermittedOutside => false,
        }
    }

    /// What this sandbox lets its children write in the tree at `root`, a path
    /// with no link in it. `None` when it confines nothing itself.
    pub fn guarded_tree(&self, root: &Path) -> Option<GuardedTree> {
        // INVARIANT: Landlock grants by folder. Seatbelt judges each path.
        self.guarded_tree_where(root, cfg!(target_os = "linux"))
    }

    /// [`Self::guarded_tree`] for a system that grants by folder, or for one
    /// that judges each path.
    pub fn guarded_tree_where(&self, root: &Path, by_folder: bool) -> Option<GuardedTree> {
        let Mode::Enforced { policy, .. } = &self.0 else {
            return None;
        };
        let policy = policy.resolved();
        let folders = match by_folder {
            true => lucidos_agent_sandbox::landlock::guarded_folders(&policy, root),
            false => Vec::new(),
        };
        Some(GuardedTree {
            root: root.to_path_buf(),
            entries: PolicyEntries::below(&policy, root),
            policy,
            folders,
        })
    }

    /// Whether this sandbox's own policy confines its children.
    pub fn is_enforced(&self) -> bool {
        matches!(self.0, Mode::Enforced { .. })
    }

    /// Whether its children run inside a Lucidos sandbox, this engine's own
    /// or one it inherited. No seatbelt nests inside then.
    pub fn is_active(&self) -> bool {
        matches!(self.0, Mode::Enforced { .. } | Mode::Inherited)
    }

    /// The dir to prepend to a child's `PATH` so `ps` resolves to the `lucidos
    /// ps` stand-in, when this sandbox is active on macOS.
    pub fn ps_shim_dir(&self, workspace: &Path, cli_dir: Option<&Path>) -> Option<PathBuf> {
        ps_shim_dir_if(self.is_active(), workspace, cli_dir)
    }

    /// How this sandbox shapes an agent's compile cache (ADR 0567).
    pub fn compile_cache(&self) -> AgentSandbox {
        match self.0 {
            Mode::Enforced {
                writes:
                    WriteBoundary::Confined
                    | WriteBoundary::StrictReview
                    | WriteBoundary::ConfinedAgent(_)
                    | WriteBoundary::Minimum(_),
                ..
            } => AgentSandbox::WritesConfined,
            Mode::Enforced { .. } | Mode::Inherited => AgentSandbox::Shared,
            Mode::OwnerOptedOut => AgentSandbox::Unsandboxed,
            Mode::PermittedOutside => AgentSandbox::WritesConfined,
        }
    }
}

/// The `cc` crate recognizes a compiler wrapper by this file name.
pub const COMPILE_WRAPPER: &str = "sccache";

/// The compile server's wrapper. `None` before the first server, and in an
/// engine that runs inside a sandbox itself.
pub fn compile_server_wrapper() -> Option<PathBuf> {
    if std::env::var_os(SANDBOXED_ENV).is_some() {
        return None;
    }
    lucidos_home::path()
        .map(|home| lucidos_home::compile_server_dir_in(&home).join(COMPILE_WRAPPER))
        .filter(|wrapper| wrapper.is_file())
}

/// The folder that holds the private scratch of every thread.
pub fn scratch_parent() -> std::io::Result<PathBuf> {
    scratch::account_parent()
}

async fn require_exact_write_scope() -> std::io::Result<()> {
    tokio::task::spawn_blocking(lucidos_agent_sandbox::require_exact_write_scope)
        .await
        .map_err(std::io::Error::other)?
        .map_err(std::io::Error::other)
}

/// [`Sandbox::resolve`] with the machine fact and the notice bus given.
async fn resolve_under(
    pool: &PgPool,
    bus: Option<&dyn EventEmitter>,
    machine: &Machine,
    workspace: &Path,
) -> Result<Sandbox, BoxError> {
    let status = status_from(machine, owner_opted_out(pool).await);
    if let Some(bus) = bus {
        let inside_sandbox = std::env::var_os(SANDBOXED_ENV).is_some();
        if let SandboxStatus::Unavailable { reason } = &status {
            notify_refusal(pool, bus, reason).await;
        } else {
            static CHECKED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
            if let Err(e) =
                apparmor::notify(&CHECKED, pool, bus, &status, inside_sandbox, || async {
                    Ok(metadata_report_on_available_host().await?.apparmor)
                })
                .await
            {
                crate::log_legacy!("[AgentSandbox] AppArmor notice failed: {e}");
            }
        }
    }
    from_status(status, workspace, async {
        let Some((_, url)) = crate::core::lucidos_database_url_env() else {
            return Ok(None);
        };
        let Some(socket) = database_socket(&url)? else {
            return Ok(None);
        };
        verify_database_socket(
            pool,
            socket,
            &crate::core::database_url(),
            crate::core::database_is_gateway_managed(),
        )
        .await
        .map(Some)
    })
    .await
}

/// The sandbox `status` allows. `admit` is the database admission check
/// (ADR 0720). It runs for each status that starts a sandboxed child.
async fn from_status(
    status: SandboxStatus,
    workspace: &Path,
    admit: impl std::future::Future<Output = Result<Option<VerifiedDatabaseSocket>, BoxError>>,
) -> Result<Sandbox, BoxError> {
    match status {
        SandboxStatus::OwnerOptedOut => Ok(Sandbox(Mode::OwnerOptedOut)),
        SandboxStatus::Unavailable { reason } => {
            let error = LinuxSandboxUnavailable(reason);
            if cfg!(target_os = "linux") {
                Err(Box::new(error))
            } else {
                Err(error.to_string().into())
            }
        }
        SandboxStatus::Inherited => {
            admit.await?;
            Ok(Sandbox(Mode::Inherited))
        }
        SandboxStatus::Enforced => {
            let socket = admit.await?;
            let workspace = workspace.to_path_buf();
            let policy = tokio::task::spawn_blocking(move || {
                prepare_home();
                prepare_workspace(&workspace);
                policy_for_database(&workspace, socket)
            })
            .await?;
            Ok(Sandbox(Mode::Enforced {
                policy: Arc::new(policy),
                writes: WriteBoundary::Standard,
                placement: None,
                docker: WORKSPACE_DOCKER.get().cloned(),
            }))
        }
    }
}

/// How long one passed admission check covers later git calls.
const ADMISSION_REUSE: std::time::Duration = std::time::Duration::from_secs(60);

/// What engine git runs under: an agent's policy, with no database handle.
pub struct GitSandbox {
    pool: PgPool,
    workspace: PathBuf,
    admin_url: String,
    managed: bool,
    admitted_at: tokio::sync::Mutex<Option<std::time::Instant>>,
}

impl GitSandbox {
    /// `admin_url` is the engine's own database URL, and `managed` says the
    /// gateway provisioned that database.
    pub fn new(pool: PgPool, workspace: PathBuf, admin_url: String, managed: bool) -> Self {
        Self {
            pool,
            workspace,
            admin_url,
            managed,
            admitted_at: tokio::sync::Mutex::new(None),
        }
    }

    pub async fn resolve(&self) -> Result<Sandbox, BoxError> {
        self.resolve_on(&machine().await).await
    }

    async fn resolve_on(&self, machine: &Machine) -> Result<Sandbox, BoxError> {
        let read = owner_opted_out(&self.pool);
        let opted_out = tokio::time::timeout(std::time::Duration::from_secs(5), read)
            .await
            .unwrap_or(false);
        from_status(status_from(machine, opted_out), &self.workspace, async {
            self.admit().await.map(|()| None)
        })
        .await
        .map(|sandbox| sandbox.for_engine_git(&self.workspace))
    }

    /// INVARIANT: Only a pass is reused. Each call after a failure checks again.
    async fn admit(&self) -> Result<(), BoxError> {
        let Some(socket) = database_socket(&self.admin_url)? else {
            return Ok(());
        };
        let mut admitted_at = self.admitted_at.lock().await;
        if admitted_at.is_some_and(|at| at.elapsed() < ADMISSION_REUSE) {
            return Ok(());
        }
        *admitted_at = None;
        verify_database_socket(&self.pool, socket, &self.admin_url, self.managed).await?;
        *admitted_at = Some(std::time::Instant::now());
        Ok(())
    }
}

/// The child policy, including the authenticated database handle it is given.
fn policy_for_database(workspace: &Path, socket: Option<VerifiedDatabaseSocket>) -> Policy {
    let mut policy = policy_for(workspace);
    if let Some(socket) = socket {
        push_unique(&mut policy.connectable_sockets, socket.0);
    }
    policy
}

/// The agent URL is authoritative for socket location and port, including relocated homes.
fn database_socket(url: &str) -> Result<Option<PathBuf>, BoxError> {
    let url = lucidos_pg_url::PgUrl::parse(url)?;
    Ok(match url.host {
        lucidos_pg_url::Host::Socket(dir) => Some(dir.join(format!(".s.PGSQL.{}", url.port))),
        lucidos_pg_url::Host::Tcp(_) => None,
    })
}

/// The file check is necessary, but disk rules alone do not prove what Postgres loaded.
async fn local_auth_requires_password(pool: &PgPool) -> Result<bool, BoxError> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM pg_catalog.pg_hba_file_rules WHERE error IS NOT NULL \
         OR (type = 'local' AND (auth_method IS NULL OR auth_method NOT IN \
         ('scram-sha-256', 'md5', 'password', 'reject'))))",
    )
    .fetch_one(pool)
    .await?)
}

struct VerifiedDatabaseSocket(PathBuf);

/// A failed verification refuses the process on Linux too, where socket connects are not gated.
async fn verify_database_socket(
    pool: &PgPool,
    socket: PathBuf,
    admin_url: &str,
    managed: bool,
) -> Result<VerifiedDatabaseSocket, BoxError> {
    if !managed {
        return Err("Lucidos did not start this process: sandboxed Unix database access requires a gateway-managed bundled database. Use Switch to new version for an older engine; external Unix databases require the owner's explicit sandbox opt-out.".into());
    }
    if database_socket(admin_url)? != Some(socket.clone()) {
        return Err("The agent database socket differs from the engine's database socket".into());
    }
    let safe = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        if !local_auth_requires_password(pool).await? {
            return Ok(false);
        }
        password_auth_is_effective(admin_url).await
    })
    .await
    .map_err(|_| -> BoxError {
        "Timed out verifying local database authentication; no agent process was started".into()
    })??;
    if !safe {
        return Err(
            "Lucidos did not start this process: the local database permits passwordless access. \
             Switch older engines to new version, or correct the cluster's authentication."
                .into(),
        );
    }
    Ok(VerifiedDatabaseSocket(socket))
}

/// Probe a fresh connection with a random incorrect password, never the engine's password.
async fn password_auth_is_effective(admin_url: &str) -> Result<bool, BoxError> {
    use sqlx::{ConnectOptions as _, Connection as _};
    let url = lucidos_pg_url::PgUrl::parse(admin_url)
        .map_err(|_| "The database authentication probe URL is invalid")?;
    let user = url
        .user
        .as_deref()
        .ok_or("The database authentication probe needs an explicit role")?;
    let host = match &url.host {
        lucidos_pg_url::Host::Socket(dir) => dir.to_string_lossy().into_owned(),
        lucidos_pg_url::Host::Tcp(host) => host.clone(),
    };
    let wrong_password = format!("lucidos-auth-check-{}", lucidos_local_token::mint_hex(32)?);
    let options = sqlx::postgres::PgConnectOptions::new()
        .host(&host)
        .port(url.port)
        .username(user)
        .database(&url.database)
        .password(&wrong_password)
        .ssl_mode(sqlx::postgres::PgSslMode::Disable)
        .application_name("lucidos-auth-check")
        .disable_statement_logging();
    match sqlx::PgConnection::connect_with(&options).await {
        Ok(connection) => {
            connection.close().await.map_err(|_| "Could not close the database authentication probe")?;
            Ok(false)
        }
        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("28P01") => Ok(true),
        Err(error) => Err(format!(
            "Could not verify password rejection from the local database ({}); no agent process was started",
            probe_failure_cause(&error)
        )
        .into()),
    }
}

/// The server's own words, or the transport error. The probe built its
/// options field by field, so no URL or password can appear in either.
fn probe_failure_cause(error: &sqlx::Error) -> String {
    match error {
        sqlx::Error::Database(db) => match db.code() {
            Some(code) => format!("{}, SQLSTATE {code}", db.message()),
            None => db.message().to_string(),
        },
        other => other.to_string(),
    }
}

/// macOS names a refused write only in the system log, so a confined command
/// needs the reader running first.
fn watch_refused_writes(_policy: &Policy) {
    #[cfg(target_os = "macos")]
    if _policy.write_scope.is_some() {
        lucidos_agent_sandbox::seatbelt_log::ensure(
            LONGEST_CONFINED_COMMAND,
            seatbelt_stream_problem,
        );
    }
}

const SETTING: &str = "Settings → Permissions → Agent sandbox → Sandbox agents";

fn refusal(reason: &str) -> String {
    let key = prefs::AGENTS_UNSANDBOXED.spec.key;
    format!(
        "Lucidos did not start this process: agents run in an OS sandbox, and this machine \
         cannot apply it ({reason}). To run agents without it, the owner turns off {SETTING} \
         (preference {key}=true)."
    )
}

/// The bus refusal notices go out on, set once the engine has one.
static NOTICE_BUS: OnceLock<Arc<dyn EventEmitter>> = OnceLock::new();

/// Let refusal notices reach the owner. Engine construction calls this.
pub fn install_notice_bus(bus: &(impl EventEmitter + Clone + 'static)) {
    NOTICE_BUS.get_or_init(|| Arc::new(bus.clone()));
}

/// Fixed namespace for the refusal notice id, so one reason notifies once per
/// workspace, across restarts.
const REFUSAL_NOTICE_NAMESPACE: uuid::Uuid = uuid::uuid!("4f0c6a52-9d1e-4b7a-8a51-6c2b1f0e9a37");

async fn notify_refusal(pool: &PgPool, bus: &dyn EventEmitter, reason: &str) {
    let id = uuid::Uuid::new_v5(&REFUSAL_NOTICE_NAMESPACE, reason.as_bytes()).to_string();
    let exists = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'NotificationCreated' \
         AND payload->'data'->>'id' = $1)",
    )
    .bind(&id)
    .fetch_one(pool)
    .await;
    match exists {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => crate::log_legacy!("[AgentSandbox] Refusal notice lookup failed: {e}"),
    }
    bus.emit_or_log(
        BusEvent::System(SystemEvent::NotificationCreated {
            id,
            title: "Agents cannot run sandboxed here".to_string(),
            message: refusal(reason),
            task_id: None,
            app_id: None,
            thread_id: None,
            event_id: None,
            tap: crate::engine::thread_events::notification::SettingsPage::PERMISSIONS.tap(),
            actor: None,
            audience: None,
            push_group: None,
        }),
        "[AgentSandbox] NotificationCreated",
    )
    .await;
}

/// Folders in `$HOME` that common tools write beneath. Landlock lets a child
/// write inside a folder that existed at spawn, never create one directly in
/// `$HOME` (decision 11 of
/// `docs/plans/2026-11-10-os-sandbox-for-agent-subprocesses.md`).
#[cfg(target_os = "linux")]
const HOME_FOLDERS: [&str; 7] = [
    ".cache",
    ".config",
    ".local",
    ".local/bin",
    ".local/lib",
    ".local/share",
    ".local/state",
];

/// Where a start keeps its spare folders, in a folder that every release hides.
fn spare_folders_in(lucidos_home: &Path) -> PathBuf {
    lucidos_home::private::path_in(lucidos_home).join("spare-folders")
}

/// `None` where the sandbox needs no help with new folders.
fn folder_placement() -> Option<Placement> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let pool = spare_folders_in(&lucidos_home::path()?);
    Some(start_up::Roots::for_machine()?.placement(pool))
}

/// Prepare writable home directories before Landlock walks the filesystem.
fn prepare_home() {
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        prepare_home_in(Path::new(&home));
    }
}

#[cfg(target_os = "linux")]
pub fn prepare_home_in(home: &Path) {
    use std::os::unix::fs::DirBuilderExt;

    for name in HOME_FOLDERS {
        if let Err(e) = std::fs::create_dir_all(home.join(name)) {
            crate::log_legacy!("[AgentSandbox] Could not create ~/{name}: {e}");
        }
    }

    let lucidos_home = lucidos_home::path_in(home);
    for own in [
        // Landlock only grants list access to the e2e root's parent.
        lucidos_home.join(lucidos_home::E2E_ROOT_DIR_NAME),
        spare_folders_in(&lucidos_home),
    ] {
        if let Err(e) = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(lucidos_home::STORAGE_ROOT_MODE)
            .create(&own)
        {
            crate::log_legacy!("[AgentSandbox] Could not create {}: {e}", own.display());
        }
    }
    if let Err(e) = start_up::prepare_known_hosts(&home.join(".ssh")) {
        crate::log_legacy!("[AgentSandbox] Could not create ~/.ssh/known_hosts: {e}");
    }
    let own = own_docker();
    if let Err(e) = docker::prepare_config(&home.join(".docker"), own.as_ref().map(own_daemon)) {
        crate::log_legacy!("[AgentSandbox] Could not create ~/.docker/buildx: {e}");
    }
}

/// The worktree of `workspace` that holds `path`. `None` for a path elsewhere,
/// and for a worktree folder that is only a link.
fn worktree_around(workspace: &Path, path: &Path) -> Option<PathBuf> {
    let trees = workspace
        .join(crate::paths::WORKTREES_SUBPATH)
        .canonicalize()
        .ok()?;
    let path = path.canonicalize().ok()?;
    let name = path.strip_prefix(&trees).ok()?.components().next()?;
    Some(trees.join(name))
}

/// Create the worktrees folder and [`AGENT_WRITABLE_SUBPATHS`] in `workspace`.
/// Landlock opens a folder that exists at spawn, and the read-only `.lucidos/`
/// refuses a new one.
fn prepare_workspace(workspace: &Path) {
    for writable in std::iter::once(crate::paths::WORKTREES_SUBPATH).chain(AGENT_WRITABLE_SUBPATHS)
    {
        if let Err(e) = std::fs::create_dir_all(workspace.join(writable)) {
            crate::log_legacy!("[AgentSandbox] Could not create {writable}: {e}");
        }
    }
}

/// What the sandbox protects on this machine, for an agent of `workspace`.
pub fn policy_for(workspace: &Path) -> Policy {
    let mut policy = topology_policy(&crate::paths::gateway_data_dirs(), workspace);
    if let Some(port) = own_database_port() {
        policy.reserved_ports.push(port);
        if let Err(error) = remember_database_port(port) {
            crate::log_legacy!("[AgentSandbox] Cannot save the database port: {error}");
        }
    }
    with_owner_paths(policy, lucidos_home::private::effective_paths(workspace))
}

/// What the compile server may reach. A server keeps the scope it started with,
/// so a different one means it has to be replaced.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompileServerScope {
    /// The workspaces whose worktrees it builds in.
    pub workspaces: BTreeSet<PathBuf>,
    /// The workspaces without a worktrees folder, where it builds nothing.
    pub closed: BTreeSet<PathBuf>,
    /// The owner's private paths, over all those workspaces.
    pub private: BTreeSet<PathBuf>,
}

impl CompileServerScope {
    pub fn all(&self) -> BTreeSet<PathBuf> {
        self.workspaces.union(&self.closed).cloned().collect()
    }

    /// Every registered workspace, `active` and the `known` ones that still
    /// exist. An engine of another install may know others.
    pub fn on_this_machine(
        active: &Path,
        known: &BTreeSet<PathBuf>,
    ) -> std::io::Result<CompileServerScope> {
        let registered =
            crate::paths::registered_workspace_dirs(&crate::paths::gateway_data_dirs());
        let mut scope = CompileServerScope::default();
        for ws in registered
            .iter()
            .chain(known)
            .map(PathBuf::as_path)
            .chain([active])
        {
            if !ws.is_dir() {
                continue;
            }
            let ws = ws.canonicalize()?;
            scope
                .private
                .extend(lucidos_home::private::effective_paths(&ws)?.configured);
            match ws.join(crate::paths::WORKTREES_SUBPATH).is_dir() {
                true => scope.workspaces.insert(ws),
                false => scope.closed.insert(ws),
            };
        }
        Ok(scope)
    }
}

fn policy_for_compile_server(scope: &CompileServerScope) -> Policy {
    let data_dirs = crate::paths::gateway_data_dirs();
    let workspaces: Vec<PathBuf> = scope.all().into_iter().collect();
    let mut policy =
        Policy::for_topology(&data_dirs, &workspaces, &[crate::paths::WORKTREES_SUBPATH]);
    for ws in &workspaces {
        policy.close_workspace(ws);
        for legacy in crate::paths::workspace_roots(&data_dirs, Some(ws)).1 {
            push_unique(&mut policy.open_within_hidden, legacy);
        }
    }
    let private = lucidos_home::private::machine_paths().map(|mut paths| {
        paths.configured = scope.private.iter().cloned().collect();
        paths
    });
    with_owner_paths(policy, private)
}

/// The port of Lucidos's own database. While that is stopped, whoever listens
/// there instead would receive its password.
fn own_database_port() -> Option<u16> {
    let url = lucidos_pg_url::PgUrl::parse(&crate::core::database_url()).ok()?;
    url.loopback_port()
}

/// The database ports of every workspace that ran here, in the private folder.
const DATABASE_PORTS: &str = "database-ports";

fn remember_database_port(port: u16) -> std::io::Result<()> {
    remember_port_in(&lucidos_home::ensure_private_entry(DATABASE_PORTS)?, port)
}

/// INVARIANT: A write only appends, since engines share the file. The line break
/// before a port ends a line that a crash cut short.
fn remember_port_in(file: &Path, port: u16) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    if remembered_ports(file)?.contains(&port) {
        return Ok(());
    }
    let mut opening = std::fs::File::options();
    let mut file = opening.append(true).create(true).mode(0o600).open(file)?;
    file.write_all(format!("\n{port}\n").as_bytes())
}

fn remembered_ports(file: &Path) -> std::io::Result<Vec<u16>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(text.lines().filter_map(|line| line.parse().ok()).collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// The policy of a start that is tied to no workspace.
///
/// It runs before any workspace or database exists, so all it guards comes from
/// files. An owner's opt-out never reaches it.
fn policy_for_no_workspace() -> Policy {
    let data_dirs = crate::paths::gateway_data_dirs();
    let workspaces = crate::paths::registered_workspace_dirs(&data_dirs);
    let mut policy = Policy::for_topology(&data_dirs, &workspaces, &[]);
    let ports = lucidos_home::private_entry(DATABASE_PORTS);
    match ports.map_or(Ok(Vec::new()), |file| remembered_ports(&file)) {
        Ok(ports) => policy.reserved_ports.extend(ports),
        Err(error) => {
            crate::log_legacy!("[AgentSandbox] Cannot read the database ports: {error}");
            policy.private.push(PathBuf::from("/"));
        }
    }
    with_owner_paths(policy, lucidos_home::private::machine_paths())
}

/// The command that reads the owner's login shell environment (ADR 0326).
///
/// A machine that cannot apply the sandbox runs `shell` bare. Agents run there
/// only after the owner opts out, so nothing was planted from inside one.
pub fn login_shell_command(shell: &Path) -> std::io::Result<std::process::Command> {
    login_shell_command_on(&lucidos_agent_sandbox::probe(), shell)
}

fn login_shell_command_on(
    machine: &Availability,
    shell: &Path,
) -> std::io::Result<std::process::Command> {
    let mut cmd = match machine {
        Availability::Available => {
            if let Some(roots) = start_up::Roots::for_machine() {
                roots.prepare_runtime();
            }
            lucidos_agent_sandbox::command(shell, &policy_for_no_workspace())?
        }
        Availability::Unavailable(_) => std::process::Command::new(shell),
    };
    append_git_config(&mut cmd, &AUTO_MAINTENANCE_OFF);
    Ok(cmd)
}

/// The command that starts `program`, which an agent can replace, for Lucidos
/// itself. It is refused where nothing can confine it.
pub fn replaceable_program_command(program: &Path) -> std::io::Result<std::process::Command> {
    let marked = std::env::var_os(SANDBOXED_ENV).is_some();
    replaceable_program_command_on(
        machine_from(lucidos_agent_sandbox::probe(), marked),
        program,
    )
}

fn replaceable_program_command_on(
    machine: Machine,
    program: &Path,
) -> std::io::Result<std::process::Command> {
    match machine {
        Machine::Available => {
            let mut command = lucidos_agent_sandbox::command(program, &policy_for_no_workspace())?;
            command.env(SANDBOXED_ENV, "1");
            append_git_config(&mut command, &AUTO_MAINTENANCE_OFF);
            Ok(command)
        }
        Machine::Inherited => Ok(std::process::Command::new(program)),
        Machine::Unavailable(reason) => Err(std::io::Error::other(format!(
            "an agent can replace it, and this machine cannot confine it: {reason}"
        ))),
    }
}

/// Adds what every sandboxed process is kept from: the managed agents, the
/// installed programs, the private paths and the owner's start-up machinery.
fn with_owner_paths(
    mut policy: Policy,
    private: std::io::Result<lucidos_home::private::EffectivePaths>,
) -> Policy {
    match scratch::account_parent() {
        Ok(parent) => {
            if let Some(own) = scratch::own(&parent) {
                push_unique(&mut policy.open_within_hidden, own);
            }
            push_unique(&mut policy.hidden, parent);
        }
        Err(error) => {
            crate::log_legacy!("[AgentSandbox] Agent scratch unavailable: {error}");
        }
    }
    if let Some(home) = lucidos_home::path() {
        guard_managed_agents(&mut policy, &home);
    }
    match crate::paths::installed_program_dirs() {
        Ok(dirs) => guard_installed_programs(&mut policy, dirs),
        Err(error) => {
            crate::log_legacy!("[AgentSandbox] Cannot load the install records: {error}");
            policy.private.push(PathBuf::from("/"));
        }
    }
    match private {
        Ok(paths) => {
            policy.hidden.splice(..0, paths.built_in);
            policy.private.extend(paths.configured);
        }
        Err(error) => {
            crate::log_legacy!("[AgentSandbox] Cannot load private paths: {error}");
            policy.private.push(PathBuf::from("/"));
        }
    }
    start_up::guard(&mut policy, start_up::Roots::for_machine());
    let memory = lucidos_home::private_entry(DOCKER_DAEMONS);
    let own = own_docker();
    let own = own.as_ref().map(own_daemon);
    if let Err(error) = docker::guard(&mut policy, memory.as_deref(), own) {
        crate::log_legacy!("[AgentSandbox] Cannot tell where Docker listens: {error}");
        policy.private.push(PathBuf::from("/"));
    }
    policy
}

/// The daemon that Lucidos itself uses.
fn own_docker() -> Option<SavedDocker> {
    match lucidos_installs::docker_setup::saved_or_owners() {
        Ok(saved) => Some(saved),
        Err(error) => {
            crate::log_legacy!("[AgentSandbox] Cannot read which Docker Lucidos uses: {error}");
            None
        }
    }
}

fn own_daemon(saved: &SavedDocker) -> docker::Own<'_> {
    docker::Own {
        host: &saved.host,
        keys: saved.tls.as_ref().map(|tls| tls.folder.as_path()),
    }
}

/// Every Docker daemon of this machine that was ever named, in the private folder.
const DOCKER_DAEMONS: &str = "docker-daemons";

pub(crate) fn topology_policy(data_dirs: &[PathBuf], workspace: &Path) -> Policy {
    let (workspaces, legacy) = crate::paths::workspace_roots(data_dirs, Some(workspace));
    let mut policy = Policy::for_topology_with_active(
        data_dirs,
        workspace,
        &workspaces,
        &AGENT_WRITABLE_SUBPATHS,
    );
    policy.open_within_hidden = legacy;
    // A workspace can lie in a worktree of another one, as a test workspace does.
    for around in workspaces
        .iter()
        .filter_map(|outer| worktree_around(outer, workspace))
    {
        push_unique(&mut policy.writable_within_read_only, around);
    }
    policy
}

/// INVARIANT: Agents cannot write managed executables or reset the verdict serial floor.
/// Pi and Copilot profiles stay hidden until [`Sandbox::opening_read_only`] opens one.
fn guard_managed_agents(policy: &mut Policy, lucidos_home: &Path) {
    policy
        .read_only
        .extend(lucidos_home::managed_agent_dirs_in(lucidos_home));
    let real_home = lucidos_home.canonicalize();
    policy.read_only.extend([
        lucidos_home::coding_agent_updates_cache_path_in(lucidos_home),
        lucidos_home.join(lucidos_home::CODING_AGENT_UPDATES_LOCK),
        lucidos_home::compile_server_dir_in(lucidos_home),
        lucidos_home::coding_agent_verdicts_dir_in(real_home.as_deref().unwrap_or(lucidos_home)),
    ]);
    policy.hidden.extend([
        lucidos_home::managed_pi_profiles_dir_in(lucidos_home),
        lucidos_home::managed_copilot_profiles_dir_in(lucidos_home),
    ]);
}

/// INVARIANT: Agents cannot write a program that an installed gateway or engine runs.
fn guard_installed_programs(policy: &mut Policy, program_dirs: Vec<PathBuf>) {
    for dir in program_dirs {
        push_unique(&mut policy.read_only, dir);
    }
}

/// Resolved sandbox policy for in-process file reads and writes.
pub struct FileAccessCheck {
    policy: Policy,
}

impl FileAccessCheck {
    pub fn for_workspace(workspace: &Path) -> Self {
        Self {
            policy: policy_for(workspace).resolved(),
        }
    }

    /// For what the engine itself writes in a worktree.
    pub fn for_worktrees_of(workspace: &Path) -> Self {
        let trees = workspace.join(crate::paths::WORKTREES_SUBPATH);
        Self {
            policy: policy_for(workspace).open_writable(&trees).resolved(),
        }
    }

    pub fn check_read(&self, path: &Path) -> Result<(), String> {
        refuse_hidden(self.policy.hides_resolved(path))
    }

    pub fn check_write(&self, path: &Path) -> Result<(), String> {
        self.check_read(path)?;
        self.refuse_protected(path, self.policy.forbids_write_resolved(path))
    }

    /// INVARIANT: The path that will be opened is judged as written. A link
    /// swapped during the check changes only what resolving again would see.
    pub fn check_pinned_read(&self, path: &PinnedPath) -> Result<(), String> {
        self.check_read(path.named())?;
        refuse_hidden(self.policy.path_is_hidden(path.real()))
    }

    pub fn check_pinned_write(&self, path: &PinnedPath) -> Result<(), String> {
        self.check_write(path.named())?;
        self.check_exact_write(path.real())
    }

    /// Judge the name a delete removes, never the target of a final link. A
    /// folder goes with everything in it, so a workspace inside refuses it.
    pub fn check_pinned_remove(&self, path: &PinnedPath) -> Result<(), String> {
        let Some(entry) = path.entry() else {
            return Ok(());
        };
        if (self.policy.other_workspaces.iter()).any(|ws| ws.starts_with(entry)) {
            return Err(OTHER_WORKSPACE_REFUSED.into());
        }
        self.check_exact_write(entry)
    }

    fn check_exact_write(&self, path: &Path) -> Result<(), String> {
        refuse_hidden(self.policy.path_is_hidden(path))?;
        self.refuse_protected(path, self.policy.path_is_read_only(path))
    }

    fn refuse_protected(&self, path: &Path, protected: bool) -> Result<(), String> {
        if !protected {
            return Ok(());
        }
        Err(match self.policy.is_in_other_workspace(path) {
            true => OTHER_WORKSPACE_REFUSED.into(),
            false => "Writing to a protected path is blocked.".into(),
        })
    }
}

fn refuse_hidden(hidden: bool) -> Result<(), String> {
    if hidden {
        return Err("Access to a private path is blocked.".into());
    }
    Ok(())
}

/// Why no session can work on the repository at `repo`. It lies in another
/// workspace, where neither the agent nor engine git may write. `None` where no
/// sandbox applies.
pub async fn repository_refusal(pool: &PgPool, workspace: &Path, repo: &Path) -> Option<String> {
    if status(pool).await != SandboxStatus::Enforced {
        return None;
    }
    repository_refusal_under(&policy_for(workspace), repo)
}

fn repository_refusal_under(policy: &Policy, repo: &Path) -> Option<String> {
    policy.resolved().is_in_other_workspace(repo).then(|| {
        format!(
            "The repository {} is inside another workspace, which the sandbox keeps read-only. \
                 Start the thread in that workspace, or move the repository out of it.",
            repo.display()
        )
    })
}

/// The engine's file tools use the workspace policy, not a process-specific exception.
pub fn private_file_check(workspace: &Path) -> impl Fn(&Path) -> Result<(), String> + use<> {
    let access = FileAccessCheck::for_workspace(workspace);
    move |path| access.check_read(path)
}

/// Folders inside a workspace's `.lucidos/` that all its agents may write: pi and
/// Copilot sessions, the python venv (`runtime/`), and tool scratch trees.
///
/// INVARIANT: The worktrees are not among them. [`Sandbox::for_worktree`] opens
/// the one a thread works in.
pub const AGENT_WRITABLE_SUBPATHS: [&str; 6] = [
    crate::paths::PI_SESSIONS_SUBPATH,
    crate::paths::COPILOT_SESSIONS_SUBPATH,
    ".lucidos/runtime",
    ".lucidos/tmp",
    ".lucidos/exhaust",
    ".lucidos/staging",
];

/// Where the engine writes the `ps` shim. It sits in the read-only
/// `.lucidos/` and not in [`AGENT_WRITABLE_SUBPATHS`], so an agent cannot
/// replace what its own `ps` runs.
pub const PS_SHIM_SUBPATH: &str = ".lucidos/sandbox-bin";

/// The dir holding the `ps` shim that runs the CLI in `cli_dir`, written fresh
/// so a moved CLI never leaves it stale. `None` where the machine or the
/// sandbox mode wants no shim, and when the shim cannot be written: an agent
/// then runs the system `ps`.
fn ps_shim_dir_if(
    sandbox_active: bool,
    workspace: &Path,
    cli_dir: Option<&Path>,
) -> Option<PathBuf> {
    if !ps_shim::wanted(sandbox_active, cfg!(target_os = "macos")) {
        return None;
    }
    let cli = cli_dir?.join(LUCIDOS_BIN_NAME);
    if !cli.is_file() {
        return None;
    }
    let dir = workspace.join(PS_SHIM_SUBPATH);
    match ps_shim::write(&dir, &ps_shim::script(&cli)) {
        Ok(()) => Some(dir),
        Err(e) => {
            crate::log_legacy!("[AgentSandbox] Could not write the ps shim in {dir:?}: {e}");
            None
        }
    }
}

/// [`Sandbox::ps_shim_dir`] for a caller with no [`Sandbox`], such as the env
/// of a script. It reads the status the same way a spawn would.
pub async fn ps_shim_dir_for_workspace(
    pool: &PgPool,
    workspace: &Path,
    cli_dir: Option<&Path>,
) -> Option<PathBuf> {
    let active = matches!(
        status(pool).await,
        SandboxStatus::Enforced | SandboxStatus::Inherited
    );
    ps_shim_dir_if(active, workspace, cli_dir)
}

/// A tree a confined process works in, with its protected paths and its *guarded
/// folders*. Only the engine can place an entry in one of those.
#[derive(Debug)]
pub struct GuardedTree {
    root: PathBuf,
    policy: Policy,
    entries: PolicyEntries,
    folders: Vec<PathBuf>,
}

impl GuardedTree {
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether some entry here is out of reach for git, though an agent may
    /// write it.
    pub fn needs_placement(&self) -> bool {
        !self.folders.is_empty()
    }

    pub fn is_guarded(&self, path: &Path) -> bool {
        self.folders.iter().any(|folder| folder == path)
    }

    /// The deepest guarded folder above `path`.
    pub fn folder_above<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.ancestors()
            .skip(1)
            .find(|folder| self.is_guarded(folder))
    }

    /// Whether an agent may not write the name `path` itself, however it is
    /// spelled.
    pub fn protects(&self, path: &Path) -> bool {
        let path = &self.entries.spell(path);
        self.policy.path_is_hidden(path) || self.policy.path_is_read_only(path)
    }
}

/// The machine facts a policy is built from.
pub struct PolicyInputs {
    pub lucidos_home: Option<PathBuf>,
    pub data_dirs: Vec<PathBuf>,
    pub workspaces: Vec<PathBuf>,
}

/// The policy over `inputs`:
///
/// - **Hidden:** the private subtree, legacy private entries, every gateway data
///   dir, and managed pi and Copilot profiles.
/// - **No compatibility exception:** this policy has no verified active workspace.
/// - **Read-only:** the machine-wide managed agents and each workspace's `.lucidos/`,
///   which holds its grant files,
///   except [`AGENT_WRITABLE_SUBPATHS`].
pub fn policy_from(inputs: &PolicyInputs) -> Policy {
    let mut policy = Policy::for_topology(
        &inputs.data_dirs,
        &inputs.workspaces,
        &AGENT_WRITABLE_SUBPATHS,
    );
    if let Some(home) = &inputs.lucidos_home {
        guard_managed_agents(&mut policy, home);
    }
    policy.hidden.extend(lucidos_home::private::built_in_paths(
        inputs.lucidos_home.as_deref(),
    ));
    policy
}

/// A tool call or a trigger script, with a minute of slack.
#[cfg(target_os = "macos")]
const LONGEST_CONFINED_COMMAND: std::time::Duration =
    std::time::Duration::from_secs(crate::core::pref_domain::TOOL_MAX_TIMEOUT_SECS + 60);

#[cfg(target_os = "macos")]
fn seatbelt_stream_problem(problem: lucidos_agent_sandbox::seatbelt_log::StreamProblem) {
    use lucidos_agent_sandbox::seatbelt_log::StreamProblem;
    match problem {
        StreamProblem::NotRenewed => {
            crate::log!("[Sandbox] The Seatbelt denial stream could not renew")
        }
        StreamProblem::NotStarted => crate::log!(
            "[Sandbox] The Seatbelt denial stream did not start, so folder grants rely on command output"
        ),
    }
}

#[cfg(test)]
#[path = "../runtime/agent_sandbox_tests.rs"]
mod tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "../runtime/agent_sandbox_env_tests.rs"]
pub mod env_guard_tests;

/// How the OS confines an agent's processes, as its compile cache sees it.
/// Read from [`Sandbox::compile_cache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSandbox {
    Unsandboxed,
    /// The policy every sandboxed agent shares.
    Shared,
    /// Writes confined to the agent's own roots (exec-protocol sandbox).
    WritesConfined,
}

#[cfg(windows)]
pub(crate) const LUCIDOS_BIN_NAME: &str = "lucidos.exe";
#[cfg(not(windows))]
pub const LUCIDOS_BIN_NAME: &str = "lucidos";
