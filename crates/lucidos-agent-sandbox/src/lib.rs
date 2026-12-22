use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

pub mod landlock;
pub mod mount_ns;
pub mod ps_shim;
pub mod seatbelt;
pub mod seatbelt_log;
pub mod temp_dirs;
pub mod write_refusal;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    pub hidden: Vec<PathBuf>,
    pub private: Vec<PathBuf>,
    pub open_within_hidden: Vec<PathBuf>,
    pub connectable_sockets: Vec<PathBuf>,
    pub read_only: Vec<PathBuf>,
    pub writable_within_read_only: Vec<PathBuf>,
    pub write_scope: Option<Vec<PathBuf>>,
}

impl Policy {
    pub fn resolved(&self) -> Policy {
        let both = |paths: &[PathBuf]| -> Vec<PathBuf> {
            let mut out = UniquePaths::default();
            for path in paths {
                out.push(path.clone());
                if let Ok(real) = std::fs::canonicalize(path) {
                    out.push(real);
                }
            }
            out.into_vec()
        };
        let mut resolved = Policy {
            hidden: both(&self.hidden),
            private: both(&self.private),
            connectable_sockets: both(&self.connectable_sockets),
            open_within_hidden: both(&self.open_within_hidden),
            read_only: both(&self.read_only),
            writable_within_read_only: Vec::new(),
            write_scope: self.write_scope.clone(),
        };
        let mut writable = UniquePaths::default();
        for path in &self.writable_within_read_only {
            if resolved.hides_resolved(path) {
                continue;
            }
            if !resolved.path_is_hidden(path) {
                writable.push(path.clone());
            }
            if let Ok(real) = std::fs::canonicalize(path) {
                if !resolved.path_is_hidden(&real) {
                    writable.push(real);
                }
            }
        }
        resolved.writable_within_read_only = writable.into_vec();
        resolved
    }

    pub(crate) fn path_is_hidden(&self, path: &Path) -> bool {
        if self.private.iter().any(|root| beneath(path, root)) {
            return true;
        }
        let hidden_depth = self
            .hidden
            .iter()
            .filter(|root| beneath(path, root))
            .map(|root| root.components().count())
            .max();
        let Some(hidden_depth) = hidden_depth else {
            return false;
        };
        let open_depth = self
            .open_within_hidden
            .iter()
            .filter(|root| beneath(path, root))
            .map(|root| root.components().count())
            .max();
        open_depth.is_none_or(|d| d < hidden_depth)
    }

    pub fn hides(&self, path: &Path) -> bool {
        self.resolved().hides_resolved(path)
    }

    pub fn hides_resolved(&self, path: &Path) -> bool {
        let target = resolve_deepest(path);
        self.private
            .iter()
            .any(|root| target.starts_with(root) || path.starts_with(root))
            || self.path_is_hidden(&target)
    }

    pub(crate) fn path_is_read_only(&self, path: &Path) -> bool {
        let read_only_depth = self
            .read_only
            .iter()
            .filter(|root| beneath(path, root))
            .map(|root| root.components().count())
            .max();
        if let Some(ro_depth) = read_only_depth {
            let writable_depth = self
                .writable_within_read_only
                .iter()
                .filter(|root| beneath(path, root))
                .map(|root| root.components().count())
                .max();
            if writable_depth.is_none_or(|d| d < ro_depth) {
                return true;
            }
        }
        self.write_scope
            .as_deref()
            .is_some_and(|roots| !roots.iter().any(|root| beneath(path, root)))
    }

    pub fn forbids_write(&self, path: &Path) -> bool {
        self.resolved().forbids_write_resolved(path)
    }

    pub fn forbids_write_resolved(&self, path: &Path) -> bool {
        if self.hides_resolved(path) {
            return true;
        }
        let target = resolve_deepest(path);
        self.path_is_read_only(&target)
    }

    pub fn for_topology(
        data_dirs: &[PathBuf],
        workspaces: &[PathBuf],
        writable: &[&str],
    ) -> Policy {
        let mut hidden = UniquePaths::default();
        for data in data_dirs {
            hidden.push(data.clone());
        }
        let (mut read_only, mut writable_within) = (UniquePaths::default(), UniquePaths::default());
        for ws in workspaces {
            read_only.push(ws.join(".lucidos"));
            for subpath in writable {
                writable_within.push(ws.join(subpath));
            }
        }
        Policy {
            hidden: hidden.into_vec(),
            read_only: read_only.into_vec(),
            writable_within_read_only: writable_within.into_vec(),
            ..Policy::default()
        }
    }

    /// This policy with `dir` readable though it sits inside a hidden root, and
    /// never writable.
    ///
    /// INVARIANT: `dir` is named as open and as read-only. Landlock gives the deepest
    /// root its class and lets read-only win a tie, and Seatbelt denies writes
    /// after it reopens reads.
    pub fn open_read_only(&self, dir: &Path) -> Policy {
        let mut opened = self.clone();
        push_unique(&mut opened.open_within_hidden, dir.to_path_buf());
        push_unique(&mut opened.read_only, dir.to_path_buf());
        opened
    }

    /// This policy with `dir` writable inside a read-only root.
    ///
    /// INVARIANT: Only widens `writable_within_read_only`. Hidden roots, private
    /// paths, and any active `write_scope` still govern.
    pub fn open_writable(&self, dir: &Path) -> Policy {
        let mut opened = self.clone();
        push_unique(&mut opened.writable_within_read_only, dir.to_path_buf());
        opened
    }

    pub fn confine_writes(&self, roots: &[PathBuf]) -> Policy {
        let mut confined = self.clone();
        push_unique(&mut confined.read_only, PathBuf::from("/"));
        for open in &self.open_within_hidden {
            push_unique(&mut confined.read_only, open.clone());
        }
        confined.writable_within_read_only.clear();
        for root in roots
            .iter()
            .cloned()
            .chain(temp_dirs::roots().iter().cloned())
            .chain([PathBuf::from("/dev")])
        {
            push_unique(&mut confined.writable_within_read_only, root);
        }
        confined
    }
}

/// Paths in first-seen order without repeats. A registry of many workspaces
/// builds lists in the thousands, where `push_unique` is quadratic.
#[derive(Default)]
struct UniquePaths {
    seen: HashSet<PathBuf>,
    paths: Vec<PathBuf>,
}

impl UniquePaths {
    fn push(&mut self, path: PathBuf) {
        if self.seen.insert(path.clone()) {
            self.paths.push(path);
        }
    }

    fn into_vec(self) -> Vec<PathBuf> {
        self.paths
    }
}

pub fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Available,
    Unavailable(String),
}

pub fn probe() -> Availability {
    probe_platform()
}

#[cfg(target_os = "macos")]
fn probe_platform() -> Availability {
    seatbelt::probe()
}

#[cfg(target_os = "linux")]
fn probe_platform() -> Availability {
    landlock::probe()
}

pub fn guards_truncation() -> bool {
    #[cfg(target_os = "linux")]
    {
        landlock::guards_truncation()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

pub fn guards_metadata() -> bool {
    #[cfg(target_os = "linux")]
    {
        mount_ns::supported()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn probe_platform() -> Availability {
    Availability::Unavailable("this operating system has no supported sandbox".to_string())
}

/// The protection missing from a sandbox that must confine every write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExactWriteScopeUnavailable {
    MissingLandlockTruncate,
    MountNamespaceUnavailable,
}

impl std::fmt::Display for ExactWriteScopeUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::MissingLandlockTruncate =>
                "Landlock truncation protection is missing. Use Linux 6.2 or later with Landlock enabled.",
            Self::MountNamespaceUnavailable =>
                "The sandbox could not enter a mount namespace. If AppArmor blocks unprivileged user namespaces, allow them for the Lucidos binary in its AppArmor profile or set kernel.apparmor_restrict_unprivileged_userns=0.",
        })
    }
}

impl std::error::Error for ExactWriteScopeUnavailable {}

/// Probe the protections required to confine writes to an exact set of paths.
pub fn require_exact_write_scope() -> Result<(), ExactWriteScopeUnavailable> {
    check_exact_write_scope(guards_truncation(), guards_metadata)
}

fn check_exact_write_scope(
    truncation_protected: bool,
    metadata_protected: impl FnOnce() -> bool,
) -> Result<(), ExactWriteScopeUnavailable> {
    if !truncation_protected {
        return Err(ExactWriteScopeUnavailable::MissingLandlockTruncate);
    }
    if !metadata_protected() {
        return Err(ExactWriteScopeUnavailable::MountNamespaceUnavailable);
    }
    Ok(())
}

pub fn command(program: impl AsRef<OsStr>, policy: &Policy) -> io::Result<std::process::Command> {
    command_platform(program.as_ref(), &policy.resolved())
}

#[cfg(target_os = "macos")]
fn command_platform(program: &OsStr, policy: &Policy) -> io::Result<std::process::Command> {
    let mut cmd = std::process::Command::new(seatbelt::SANDBOX_EXEC);
    cmd.arg("-p").arg(seatbelt::profile(policy)).arg(program);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn command_platform(program: &OsStr, policy: &Policy) -> io::Result<std::process::Command> {
    use std::os::unix::process::CommandExt as _;
    let ruleset = landlock::Ruleset::for_policy(policy)?;
    let mut mounts = match &policy.write_scope {
        Some(roots) if mount_ns::supported() => mount_ns::ReadOnlyOutside::new(roots)?,
        _ => None,
    };
    let mut cmd = std::process::Command::new(program);
    // SAFETY: the hook makes syscalls on descriptors and buffers the parent
    // built. It allocates nothing and takes no lock, so it is safe between
    // fork and exec in a multithreaded parent.
    unsafe {
        cmd.pre_exec(move || {
            if let Some(mounts) = &mut mounts {
                mounts.enter()?;
            }
            ruleset.restrict_self()
        });
    }
    Ok(cmd)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn command_platform(_program: &OsStr, _policy: &Policy) -> io::Result<std::process::Command> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this operating system has no supported sandbox",
    ))
}

fn beneath(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

fn resolve_deepest(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let suffix = path.strip_prefix(ancestor).ok()?;
            Some(ancestor.canonicalize().ok()?.join(suffix))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_hidden_only_outside_every_reopened_folder() {
        let policy = Policy {
            hidden: vec!["/h/gw".into()],
            open_within_hidden: vec!["/h/gw/workspaces".into()],
            ..Policy::default()
        };
        assert!(policy.hides(Path::new("/h/gw/tls/key.pem")));
        assert!(!policy.hides(Path::new("/h/gw/workspaces/ws/cert.pem")));
        assert!(!policy.hides(Path::new("/h/certs/key.pem")));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_a_hidden_folder_is_judged_by_its_target() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        for dir in ["hidden", "open"] {
            std::fs::create_dir(top.join(dir)).unwrap();
        }
        std::fs::write(top.join("open/key.pem"), "k").unwrap();
        std::fs::write(top.join("hidden/own.pem"), "k").unwrap();
        std::os::unix::fs::symlink(top.join("open/key.pem"), top.join("hidden/key.pem")).unwrap();
        std::os::unix::fs::symlink(top.join("hidden/own.pem"), top.join("open/own.pem")).unwrap();
        let policy = Policy {
            hidden: vec![top.join("hidden")],
            ..Policy::default()
        };
        assert!(!policy.hides(&top.join("hidden/key.pem")));
        assert!(policy.hides(&top.join("open/own.pem")));
    }

    #[cfg(unix)]
    #[test]
    fn forbids_write_enforces_read_only_writable_subpaths_symlinks_and_scope() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        let ws = top.join("ws");
        std::fs::create_dir_all(ws.join(".lucidos/worktrees/wt")).unwrap();
        std::fs::write(ws.join(".lucidos/grants.json"), "{}").unwrap();
        std::fs::write(ws.join("README.md"), "ok").unwrap();
        std::os::unix::fs::symlink(
            ws.join(".lucidos/grants.json"),
            ws.join(".lucidos/worktrees/wt/grant-link"),
        )
        .unwrap();

        let policy = Policy::for_topology(
            &[top.join("gw")],
            std::slice::from_ref(&ws),
            &[".lucidos/worktrees"],
        );
        assert!(policy.forbids_write(&ws.join(".lucidos/grants.json")));
        assert!(policy.forbids_write(&ws.join(".lucidos/worktrees/wt/grant-link")));
        assert!(policy.forbids_write(&top.join("gw/config.json")));
        assert!(!policy.forbids_write(&ws.join("README.md")));
        assert!(!policy.forbids_write(&ws.join(".lucidos/worktrees/wt/file.rs")));

        let mut scoped = policy.clone();
        scoped.write_scope = Some(vec![ws.join(".lucidos/worktrees")]);
        assert!(scoped.forbids_write(&ws.join("README.md")));
        assert!(!scoped.forbids_write(&ws.join(".lucidos/worktrees/wt/file.rs")));
    }

    #[cfg(unix)]
    #[test]
    fn resolved_keeps_both_the_given_and_the_real_spelling() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        std::fs::create_dir(top.join("real")).unwrap();
        std::os::unix::fs::symlink(top.join("real"), top.join("link")).unwrap();
        let policy = Policy {
            hidden: vec![top.join("link")],
            read_only: vec![top.join("link")],
            ..Policy::default()
        };
        let resolved = policy.resolved();
        for paths in [&resolved.hidden, &resolved.read_only] {
            assert_eq!(paths, &vec![top.join("link"), top.join("real")]);
        }
    }

    #[test]
    fn confined_writes_reopen_only_the_given_roots() {
        let policy = Policy::for_topology(
            &[PathBuf::from("/h/.lucidos/gateway")],
            &[PathBuf::from("/w")],
            &[".lucidos/worktrees"],
        );
        let confined = policy.confine_writes(&[PathBuf::from("/w/.lucidos/worktrees/t1")]);
        assert!(confined.read_only.contains(&PathBuf::from("/")));
        assert!(confined
            .read_only
            .iter()
            .all(|path| !path.starts_with("/h/.lucidos/gateway")));
        assert!(confined
            .writable_within_read_only
            .contains(&PathBuf::from("/w/.lucidos/worktrees/t1")));
        assert!(
            !confined
                .writable_within_read_only
                .contains(&PathBuf::from("/w/.lucidos/worktrees")),
            "a sibling worktree stays read-only"
        );
        assert_eq!(confined.hidden, policy.hidden);
    }

    #[test]
    fn confinement_uses_the_shared_scratch_roots() {
        let policy = Policy::default().confine_writes(&[]);
        for root in temp_dirs::roots() {
            assert!(root.is_absolute());
            assert!(
                policy.writable_within_read_only.contains(root),
                "{}",
                root.display()
            );
        }
        assert!(temp_dirs::roots().contains(&PathBuf::from("/tmp")));
    }

    #[cfg(unix)]
    #[test]
    fn resolved_drops_writable_exceptions_targeting_a_hidden_root() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        std::fs::create_dir(top.join("hidden")).unwrap();
        std::fs::create_dir(top.join("real")).unwrap();
        std::os::unix::fs::symlink(top.join("hidden"), top.join("link")).unwrap();
        std::os::unix::fs::symlink(top.join("real"), top.join("alias")).unwrap();
        let policy = Policy {
            hidden: vec![top.join("hidden"), top.join("alias/missing-gw")],
            ..Policy::default()
        }
        .open_writable(&top.join("link"))
        .open_writable(&top.join("link/missing-sub"))
        .open_writable(&top.join("alias/missing-gw/sub"));
        let resolved = policy.resolved();
        assert!(resolved.writable_within_read_only.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn resolved_keeps_canonical_writable_path_when_open_within_hidden_uses_real_spelling() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        std::fs::create_dir_all(top.join("real/gw/workspaces/ws/.lucidos/frontend-preview"))
            .unwrap();
        std::os::unix::fs::symlink(top.join("real"), top.join("alias")).unwrap();
        let policy = Policy {
            hidden: vec![top.join("alias/gw")],
            open_within_hidden: vec![top.join("real/gw/workspaces")],
            read_only: vec![top.join("real/gw/workspaces/ws/.lucidos")],
            ..Policy::default()
        }
        .open_writable(&top.join("alias/gw/workspaces/ws/.lucidos/frontend-preview"));
        let resolved = policy.resolved();
        let expected = top.join("real/gw/workspaces/ws/.lucidos/frontend-preview");
        assert!(
            resolved.writable_within_read_only.contains(&expected),
            "{:?}",
            resolved.writable_within_read_only
        );
        assert!(
            !resolved
                .writable_within_read_only
                .contains(&top.join("alias/gw/workspaces/ws/.lucidos/frontend-preview")),
            "{:?}",
            resolved.writable_within_read_only
        );
    }

    /// The `push_unique` builds `for_topology` and `resolved` replaced.
    fn reference_topology(data: &[PathBuf], workspaces: &[PathBuf], writable: &[&str]) -> Policy {
        let mut policy = Policy::default();
        for dir in data {
            push_unique(&mut policy.hidden, dir.clone());
        }
        for ws in workspaces {
            push_unique(&mut policy.read_only, ws.join(".lucidos"));
            for subpath in writable {
                push_unique(&mut policy.writable_within_read_only, ws.join(subpath));
            }
        }
        policy
    }

    fn reference_resolved(policy: &Policy) -> Policy {
        let both = |paths: &[PathBuf]| -> Vec<PathBuf> {
            let mut out = Vec::new();
            for path in paths {
                push_unique(&mut out, path.clone());
                if let Ok(real) = std::fs::canonicalize(path) {
                    push_unique(&mut out, real);
                }
            }
            out
        };
        let mut resolved = Policy {
            hidden: both(&policy.hidden),
            private: both(&policy.private),
            connectable_sockets: both(&policy.connectable_sockets),
            open_within_hidden: both(&policy.open_within_hidden),
            read_only: both(&policy.read_only),
            writable_within_read_only: Vec::new(),
            write_scope: policy.write_scope.clone(),
        };
        for path in &policy.writable_within_read_only {
            if resolved.hides_resolved(path) {
                continue;
            }
            if !resolved.path_is_hidden(path) {
                push_unique(&mut resolved.writable_within_read_only, path.clone());
            }
            if let Ok(real) = std::fs::canonicalize(path) {
                if !resolved.path_is_hidden(&real) {
                    push_unique(&mut resolved.writable_within_read_only, real);
                }
            }
        }
        resolved
    }

    #[cfg(unix)]
    #[test]
    fn deduplicated_policies_match_the_push_unique_builds_in_order() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        for dir in ["gw", "gw/workspaces/a/.lucidos/worktrees", "b/.lucidos"] {
            std::fs::create_dir_all(top.join(dir)).unwrap();
        }
        std::os::unix::fs::symlink(top.join("gw"), top.join("gw-link")).unwrap();
        std::os::unix::fs::symlink(top.join("b"), top.join("b-link")).unwrap();
        let a = top.join("gw/workspaces/a");
        let data = [top.join("gw-link"), top.join("gw"), top.join("gw-link")];
        let workspaces = [
            top.join("b-link"),
            a.clone(),
            top.join("b"),
            top.join("missing"),
            top.join("b-link"),
            top.join("gw-link/workspaces/a"),
            a,
        ];
        let writable = [
            ".lucidos/worktrees",
            ".lucidos/runtime",
            ".lucidos/worktrees",
        ];

        let policy = Policy::for_topology(&data, &workspaces, &writable);
        assert_eq!(policy, reference_topology(&data, &workspaces, &writable));

        let mut policy = policy;
        policy.open_within_hidden = vec![top.join("gw-link/workspaces"), top.join("gw/workspaces")];
        policy.private = vec![top.join("b-link/secret"), top.join("b-link/secret")];
        assert_eq!(policy.resolved(), reference_resolved(&policy));
        assert_eq!(
            policy.resolved().hidden,
            [top.join("gw-link"), top.join("gw")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolved_does_not_synthesize_missing_writable_path_beneath_a_symlinked_file() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        let gw = top.join("gw");
        let workspaces = gw.join("workspaces");
        std::fs::create_dir_all(&workspaces).unwrap();
        let target_file = top.join("plain-file");
        std::fs::write(&target_file, "x").unwrap();
        std::os::unix::fs::symlink(&target_file, workspaces.join("file-entry")).unwrap();
        let policy = Policy::for_topology(&[gw], &[], &[".lucidos/runtime"]).resolved();
        assert!(
            !policy
                .writable_within_read_only
                .iter()
                .any(|p| p.starts_with(&target_file)),
            "{:?}",
            policy.writable_within_read_only
        );
        crate::landlock::grants_from(&top, &policy).unwrap();
    }
}

#[cfg(test)]
mod exact_write_scope_tests {
    use super::*;

    #[test]
    fn exact_write_scope_requires_both_protections() {
        use ExactWriteScopeUnavailable::*;
        assert_eq!(
            check_exact_write_scope(false, || false),
            Err(MissingLandlockTruncate)
        );
        assert_eq!(
            check_exact_write_scope(false, || true),
            Err(MissingLandlockTruncate)
        );
        assert_eq!(
            check_exact_write_scope(true, || false),
            Err(MountNamespaceUnavailable)
        );
        assert_eq!(check_exact_write_scope(true, || true), Ok(()));
    }

    #[test]
    fn exact_write_scope_errors_name_the_check_and_host_fix() {
        use ExactWriteScopeUnavailable::*;
        assert_eq!(MissingLandlockTruncate.to_string(),
            "Landlock truncation protection is missing. Use Linux 6.2 or later with Landlock enabled.");
        assert_eq!(MountNamespaceUnavailable.to_string(),
            "The sandbox could not enter a mount namespace. If AppArmor blocks unprivileged user namespaces, allow them for the Lucidos binary in its AppArmor profile or set kernel.apparmor_restrict_unprivileged_userns=0.");
    }
}
