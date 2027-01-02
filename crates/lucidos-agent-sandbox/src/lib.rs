use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

pub mod docker;
#[cfg(target_os = "linux")]
pub mod helper;
pub mod landlock;
pub mod mount_ns;
pub mod ps_shim;
pub mod seatbelt;
pub mod seatbelt_log;
pub mod start_up;
pub mod temp_dirs;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    pub hidden: Vec<PathBuf>,
    pub private: Vec<PathBuf>,
    pub open_within_hidden: Vec<PathBuf>,
    pub connectable_sockets: Vec<PathBuf>,
    pub read_only: Vec<PathBuf>,
    /// No writable exception can reopen these trees, even under a broader scope.
    pub mandatory_read_only: Vec<PathBuf>,
    /// A Linux mount protects the hidden parent while preserving the leased directory.
    pub scratch_roots: Vec<PathBuf>,
    /// Links that no process may replace, move or remove. What lies beyond one
    /// is judged where it really is.
    pub kept_links: Vec<PathBuf>,
    pub writable_within_read_only: Vec<PathBuf>,
    pub write_scope: Option<Vec<PathBuf>>,
    /// Sockets, and folders of them, whose server starts programs on request.
    pub refused_sockets: Vec<PathBuf>,
    /// The same, for names in the kernel's own socket namespace.
    pub refused_abstract_sockets: Vec<Vec<u8>>,
    /// Workspaces of other agents, which `read_only` closes. Only the text of a
    /// refusal reads this, so no backend and no helper gets it.
    pub other_workspaces: Vec<PathBuf>,
    /// Sockets refused by their exact name. An agent may have picked such a name,
    /// so it never covers what lies below it.
    pub refused_entries: Vec<PathBuf>,
    /// TCP ports of this machine that no process connects to or listens on.
    pub refused_ports: Vec<u16>,
    /// TCP ports of this machine that no process listens on. One may connect.
    pub reserved_ports: Vec<u16>,
}

/// `path` with its nearest existing ancestor resolved, and the missing rest kept.
fn resolve_existing_prefix(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|ancestor| {
        let real = std::fs::canonicalize(ancestor).ok()?;
        let missing = path.strip_prefix(ancestor).ok()?;
        Some(match missing.as_os_str().is_empty() {
            true => real,
            false => real.join(missing),
        })
    })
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
        // INVARIANT: A refusal also covers a path that does not exist yet, spelled as its
        // nearest existing ancestor resolves. A grant never follows a link that way.
        let refused = |paths: &[PathBuf]| -> Vec<PathBuf> {
            let mut out = UniquePaths::default();
            for path in paths {
                out.push(path.clone());
                if let Some(real) = resolve_existing_prefix(path) {
                    out.push(real);
                }
            }
            out.into_vec()
        };
        let mut resolved = Policy {
            hidden: refused(&self.hidden),
            private: refused(&self.private),
            connectable_sockets: both(&self.connectable_sockets),
            open_within_hidden: both(&self.open_within_hidden),
            read_only: refused(&self.read_only),
            mandatory_read_only: refused(&self.mandatory_read_only),
            scratch_roots: self.scratch_roots.clone(),
            kept_links: self.kept_links.clone(),
            writable_within_read_only: Vec::new(),
            write_scope: self.write_scope.clone(),
            refused_sockets: refused(&self.refused_sockets),
            refused_abstract_sockets: self.refused_abstract_sockets.clone(),
            other_workspaces: refused(&self.other_workspaces),
            refused_entries: refused(&self.refused_entries),
            refused_ports: self.refused_ports.clone(),
            reserved_ports: self.reserved_ports.clone(),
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
        resolved.writable_within_read_only.retain(|p| {
            !resolved
                .mandatory_read_only
                .iter()
                .any(|root| p.starts_with(root))
        });
        resolved
    }

    /// Judge `path` as written, on a resolved policy. No link is followed.
    pub fn path_is_hidden(&self, path: &Path) -> bool {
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

    /// Judge `path` as written, on a resolved policy. No link is followed.
    pub fn path_is_read_only(&self, path: &Path) -> bool {
        if self
            .mandatory_read_only
            .iter()
            .any(|root| path.starts_with(root))
        {
            return true;
        }
        if self.kept_links.iter().any(|link| link == path) {
            return true;
        }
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

    /// Whether `path` lies in another agent's workspace, on a resolved policy.
    pub fn is_in_other_workspace(&self, path: &Path) -> bool {
        let target = resolve_deepest(path);
        let deepest = |roots: &[PathBuf]| {
            roots
                .iter()
                .filter(|root| beneath(&target, root))
                .map(|root| root.components().count())
                .max()
        };
        deepest(&self.other_workspaces) > deepest(&self.writable_within_read_only)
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

    /// Build a topology policy where every other workspace is read-only, and so
    /// is the `.lucidos` of `active`, except its `writable` carve-outs.
    ///
    /// INVARIANT: The deepest folder decides. An `active` inside another
    /// workspace is opened again, and one around it keeps the inner one closed.
    ///
    /// When `active` sits inside another workspace's writable subpath, keep
    /// that enclosing subpath writable. Otherwise the enclosing `.lucidos`
    /// deny would seal off the active workspace's own parent tree.
    pub fn for_topology_with_active(
        data_dirs: &[PathBuf],
        active: &Path,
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
        }
        read_only.push(active.join(".lucidos"));
        for subpath in writable {
            writable_within.push(active.join(subpath));
        }
        let other_workspaces: Vec<PathBuf> = workspaces
            .iter()
            .filter(|ws| !same_folder(ws, active) && !holds_shared_folder(ws))
            .cloned()
            .collect();
        for closed in other_workspaces
            .iter()
            .flat_map(|ws| std::iter::once(ws.clone()).chain(linked_data(ws, active)))
        {
            if encloses(&closed, active) {
                writable_within.push(active.to_path_buf());
            }
            read_only.push(closed);
        }
        let active_real = active.canonicalize().ok();
        let nested_in_lucidos = has_lucidos_component(active)
            || active_real.as_deref().is_some_and(has_lucidos_component);
        if nested_in_lucidos {
            for ws in workspaces {
                let ws_real = ws.canonicalize().ok();
                let ws_lucidos = ws.join(".lucidos");
                let ws_lucidos_real = ws_lucidos.canonicalize().ok();
                for subpath in writable {
                    let candidate = ws.join(subpath);
                    let candidate_real = candidate.canonicalize().ok();
                    let widens_root = candidate_real.as_deref().is_some_and(|cr| {
                        beneath(&ws_lucidos, cr)
                            || ws_lucidos_real.as_deref().is_some_and(|lr| beneath(lr, cr))
                    });
                    if widens_root {
                        continue;
                    }
                    let encloses_raw = beneath(active, &candidate);
                    let encloses_real = active_real.as_deref().is_some_and(|ar| {
                        beneath(ar, &candidate)
                            || candidate_real.as_deref().is_some_and(|cr| beneath(ar, cr))
                            || ws_real
                                .as_deref()
                                .is_some_and(|wr| beneath(ar, &wr.join(subpath)))
                    });
                    if encloses_raw || encloses_real {
                        writable_within.push(candidate);
                    }
                }
            }
        }
        Policy {
            hidden: hidden.into_vec(),
            read_only: read_only.into_vec(),
            writable_within_read_only: writable_within.into_vec(),
            other_workspaces,
            ..Policy::default()
        }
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

    /// This policy with the workspace at `ws` read-only, its linked `data` too.
    /// A workspace around the home folder or a temp root keeps only its
    /// `.lucidos` closed.
    pub fn close_workspace(&mut self, ws: &Path) {
        for closed in [ws.to_path_buf(), resolve_deepest(&ws.join("data"))] {
            if !holds_shared_folder(&closed) {
                push_unique(&mut self.read_only, closed);
            }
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

    pub fn protect_shared_temp(&mut self) -> io::Result<()> {
        for name in temp_dirs::SHARED {
            let root = std::fs::canonicalize(name)
                .map_err(|error| io::Error::other(format!("Cannot protect {name}: {error}")))?;
            if root.parent().is_none() || !root.is_dir() {
                return Err(io::Error::other(format!(
                    "Unsafe temporary directory: {name}"
                )));
            }
            push_unique(&mut self.mandatory_read_only, root);
        }
        Ok(())
    }

    /// This policy with writes only under `roots`, the temp roots and `/dev`.
    ///
    /// INVARIANT: It only narrows. A root this policy closes stays closed.
    pub fn confine_writes(&self, roots: &[PathBuf]) -> Policy {
        let base = self.resolved();
        let mut confined = self.clone();
        push_unique(&mut confined.read_only, PathBuf::from("/"));
        for open in &self.open_within_hidden {
            push_unique(&mut confined.read_only, open.clone());
        }
        confined.writable_within_read_only.clear();
        for root in roots
            .iter()
            .cloned()
            .chain(
                temp_dirs::roots()
                    .iter()
                    .filter(|_| self.mandatory_read_only.is_empty())
                    .cloned(),
            )
            .chain([PathBuf::from("/dev")])
            .filter(|root| !base.forbids_write_resolved(root))
        {
            push_unique(&mut confined.writable_within_read_only, root);
        }
        confined
    }
}

/// How an agent on Linux still gets new folders in a *guarded folder*.
/// Seatbelt takes exact paths, so macOS needs none of this.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Placement {
    /// Where a start keeps its spare folders, with one pool for each disk. The
    /// policy must close each one to writes.
    pub pools: Vec<PathBuf>,
    /// The folders that may gain a new one.
    pub parents: Vec<PathBuf>,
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

/// Whether both paths lead to one folder, through a link or a second mount too.
fn same_folder(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let (Ok(a), Ok(b)) = (a.canonicalize(), b.canonicalize()) else {
        return false;
    };
    a == b || entry_id(&a).is_some_and(|id| entry_id(&b) == Some(id))
}

/// Whether `inner` is `outer` or lies in it, as written or as the disk resolves it.
fn encloses(outer: &Path, inner: &Path) -> bool {
    beneath(inner, outer) || beneath(&resolve_deepest(inner), &resolve_deepest(outer))
}

/// Whether `dir` holds the home folder or a temp root, which every agent writes.
/// Such a workspace keeps only its `.lucidos` closed.
pub fn holds_shared_folder(dir: &Path) -> bool {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    home.iter()
        .chain(temp_dirs::roots())
        .any(|shared| encloses(dir, shared))
}

/// The `data` of `ws` when it is a link, since what it leads to lies elsewhere.
/// `None` when agents share that folder or it is part of `active`.
fn linked_data(ws: &Path, active: &Path) -> Option<PathBuf> {
    let data = ws.join("data");
    let is_link = std::fs::symlink_metadata(&data).is_ok_and(|meta| meta.is_symlink());
    let target = is_link.then(|| data.canonicalize().ok()).flatten()?;
    let shared = holds_shared_folder(&target)
        || encloses(active, &target)
        || active
            .join("data")
            .canonicalize()
            .is_ok_and(|own| own == target);
    (!shared).then_some(target)
}

fn has_lucidos_component(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == ".lucidos")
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
    match landlock::probe() {
        Availability::Available => match helper::probe() {
            Ok(()) => Availability::Available,
            Err(why) => Availability::Unavailable(why),
        },
        missing => missing,
    }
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

pub use mount_ns::{MountNamespaceCause, MountStep};

pub fn guards_metadata() -> bool {
    metadata_protection().is_ok()
}

pub fn metadata_protection() -> Result<(), MountNamespaceCause> {
    #[cfg(target_os = "linux")]
    {
        mount_ns::availability()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn probe_platform() -> Availability {
    Availability::Unavailable("this operating system has no supported sandbox".to_string())
}

/// The protection missing from a sandbox that must confine every write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExactWriteScopeUnavailable {
    MissingLandlockTruncate,
    MountNamespaceUnavailable(MountNamespaceCause),
}

impl std::fmt::Display for ExactWriteScopeUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingLandlockTruncate => f.write_str(
                "Landlock truncation protection is missing. Use Linux 6.2 or later with Landlock enabled.",
            ),
            Self::MountNamespaceUnavailable(MountNamespaceCause::AppArmorMissingProfile) =>
                f.write_str("AppArmor blocked the sandbox from entering a mount namespace."),
            Self::MountNamespaceUnavailable(MountNamespaceCause::AppArmorProfile {
                profile, step, starting_profile,
            }) => {
                write!(f, "AppArmor profile {profile} refused {step} while setting up the sandbox.")?;
                if let Some(starting_profile) = starting_profile {
                    write!(f, " The engine started under {starting_profile}.")?;
                }
                Ok(())
            }
            Self::MountNamespaceUnavailable(MountNamespaceCause::ProbeIncomplete) =>
                f.write_str("Lucidos could not finish testing the mount namespace. Try again."),
            Self::MountNamespaceUnavailable(MountNamespaceCause::Other) => f.write_str(
                "The sandbox could not enter a mount namespace. No AppArmor block was detected.",
            ),
        }
    }
}

impl std::error::Error for ExactWriteScopeUnavailable {}

/// Probe the protections required to confine writes to an exact set of paths.
pub fn require_exact_write_scope() -> Result<(), ExactWriteScopeUnavailable> {
    check_exact_write_scope(guards_truncation(), metadata_protection)
}

fn check_exact_write_scope(
    truncation_protected: bool,
    metadata_protected: impl FnOnce() -> Result<(), MountNamespaceCause>,
) -> Result<(), ExactWriteScopeUnavailable> {
    if !truncation_protected {
        return Err(ExactWriteScopeUnavailable::MissingLandlockTruncate);
    }
    metadata_protected().map_err(ExactWriteScopeUnavailable::MountNamespaceUnavailable)
}

/// A command for `program` that runs under `policy`.
///
/// INVARIANT: On Linux a caller sets a variable that [`held_name`] renames under
/// that name. No hook runs here, so a start never copies this process.
pub fn command(program: impl AsRef<OsStr>, policy: &Policy) -> io::Result<std::process::Command> {
    command_platform(program.as_ref(), policy, None)
}

/// [`command`], for a program that may also create the folders of `placement`.
pub fn command_placing(
    program: impl AsRef<OsStr>,
    policy: &Policy,
    placement: &Placement,
) -> io::Result<std::process::Command> {
    command_platform(program.as_ref(), policy, Some(placement))
}

/// See `helper::held_name`. Nothing is renamed where no helper runs.
pub fn held_name(name: &OsStr) -> Option<std::ffi::OsString> {
    #[cfg(target_os = "linux")]
    {
        helper::held_name(name)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = name;
        None
    }
}

#[cfg(target_os = "macos")]
fn command_platform(
    program: &OsStr,
    policy: &Policy,
    _placement: Option<&Placement>,
) -> io::Result<std::process::Command> {
    let mut cmd = std::process::Command::new(seatbelt::SANDBOX_EXEC);
    cmd.arg("-p")
        .arg(seatbelt::profile(&policy.resolved()))
        .arg(program);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn command_platform(
    program: &OsStr,
    policy: &Policy,
    placement: Option<&Placement>,
) -> io::Result<std::process::Command> {
    Ok(helper::command(program, policy, placement))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn command_platform(
    _program: &OsStr,
    _policy: &Policy,
    _placement: Option<&Placement>,
) -> io::Result<std::process::Command> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this operating system has no supported sandbox",
    ))
}

/// The paths a policy names below one folder, by the disk's own identity.
///
/// INVARIANT: The disk says which names mean one entry. A disk that ignores case,
/// as the macOS default does, finds one folder under many spellings.
#[derive(Debug)]
pub struct PolicyEntries(HashMap<EntryId, PathBuf>);

type EntryId = (u64, u64);

impl PolicyEntries {
    /// The entries that `policy`, a resolved one, names below `folder`.
    pub fn below(policy: &Policy, folder: &Path) -> Self {
        let named = [
            &policy.private,
            &policy.hidden,
            &policy.open_within_hidden,
            &policy.read_only,
            &policy.writable_within_read_only,
        ];
        let below = named
            .into_iter()
            .flatten()
            .filter(|path| beneath(path, folder) && path.as_path() != folder);
        Self(
            below
                .filter_map(|path| Some((entry_id(path)?, path.clone())))
                .collect(),
        )
    }

    /// `path` as the policy spells it, for a judge that compares spellings.
    pub fn spell(&self, path: &Path) -> PathBuf {
        if self.0.is_empty() {
            return path.to_path_buf();
        }
        path.ancestors()
            .find_map(|named| {
                let known = self.0.get(&entry_id(named)?)?;
                let rest = path.strip_prefix(named).ok()?;
                Some(known.components().chain(rest.components()).collect())
            })
            .unwrap_or_else(|| path.to_path_buf())
    }
}

/// `None` when nothing stands at `path`. A link counts as itself.
fn entry_id(path: &Path) -> Option<EntryId> {
    use std::os::unix::fs::MetadataExt as _;
    let entry = std::fs::symlink_metadata(path).ok()?;
    Some((entry.dev(), entry.ino()))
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

    /// A link gives any disk a second name for the folders below its target.
    #[test]
    fn a_policy_entry_is_known_under_another_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let guarded = root.join("ws/.lucidos");
        std::fs::create_dir_all(guarded.join("worktrees/one")).unwrap();
        std::os::unix::fs::symlink(root.join("ws"), root.join("other")).unwrap();
        let policy = Policy {
            read_only: vec![guarded.clone()],
            writable_within_read_only: vec![guarded.join("worktrees")],
            ..Policy::default()
        };
        let entries = PolicyEntries::below(&policy, &root);
        let spelled = |rel: &str| entries.spell(&root.join("other").join(rel));

        assert_eq!(spelled(".lucidos/new/file"), guarded.join("new/file"));
        assert!(policy.path_is_read_only(&spelled(".lucidos/new/file")));
        assert!(!policy.path_is_read_only(&spelled(".lucidos/worktrees/one/file")));
        assert_eq!(spelled("data/file"), root.join("other/data/file"));
        assert_eq!(spelled(".lucidos"), guarded);
    }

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

    #[cfg(unix)]
    #[test]
    fn a_refused_path_that_does_not_exist_yet_keeps_its_real_spelling() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        std::fs::create_dir(top.join("real")).unwrap();
        std::os::unix::fs::symlink(top.join("real"), top.join("link")).unwrap();
        let missing = top.join("link/ws/.lucidos");
        let policy = Policy {
            read_only: vec![missing.clone()],
            ..Policy::default()
        }
        .open_writable(&top.join("link/ws/.lucidos/open"))
        .resolved();
        assert_eq!(
            policy.read_only,
            vec![missing, top.join("real/ws/.lucidos")]
        );
        assert!(policy.forbids_write_resolved(&top.join("real/ws/.lucidos/protected")));
        assert_eq!(
            policy.writable_within_read_only,
            vec![top.join("link/ws/.lucidos/open")],
            "a grant keeps only the spelling it was given"
        );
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
    fn coding_agent_scope_never_reopens_shared_temp() {
        let mut policy = Policy::default();
        policy.protect_shared_temp().unwrap();
        let scope = policy
            .confine_writes(&["/tmp/explicit".into(), "/var".into()])
            .resolved();
        for path in ["/tmp/new", "/tmp/explicit/child", "/var/tmp/helper.py"] {
            assert!(scope.forbids_write(Path::new(path)), "{path}");
        }
        assert!(!scope.forbids_write(Path::new("/var/other")));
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
        let refused = |paths: &[PathBuf]| -> Vec<PathBuf> {
            let mut out = Vec::new();
            for path in paths {
                push_unique(&mut out, path.clone());
                for ancestor in path.ancestors() {
                    if let Ok(real) = std::fs::canonicalize(ancestor) {
                        let missing = path.strip_prefix(ancestor).unwrap();
                        let spelled = match missing.as_os_str().is_empty() {
                            true => real,
                            false => real.join(missing),
                        };
                        push_unique(&mut out, spelled);
                        break;
                    }
                }
            }
            out
        };
        let mut resolved = Policy {
            hidden: refused(&policy.hidden),
            private: refused(&policy.private),
            connectable_sockets: both(&policy.connectable_sockets),
            open_within_hidden: both(&policy.open_within_hidden),
            read_only: refused(&policy.read_only),
            mandatory_read_only: refused(&policy.mandatory_read_only),
            scratch_roots: policy.scratch_roots.clone(),
            kept_links: policy.kept_links.clone(),
            writable_within_read_only: Vec::new(),
            write_scope: policy.write_scope.clone(),
            refused_sockets: refused(&policy.refused_sockets),
            refused_abstract_sockets: policy.refused_abstract_sockets.clone(),
            other_workspaces: refused(&policy.other_workspaces),
            refused_entries: refused(&policy.refused_entries),
            refused_ports: policy.refused_ports.clone(),
            reserved_ports: policy.reserved_ports.clone(),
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

    #[test]
    fn for_topology_with_active_grants_writable_subpaths_only_to_active_workspace() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        let data = [top.join("gateway")];
        let active = top.join("workspaces/active");
        let inactive: Vec<PathBuf> = (0..200)
            .map(|i| top.join(format!("workspaces/inactive-{i}")))
            .collect();
        let mut all = vec![active.clone()];
        all.extend(inactive.iter().cloned());
        let writable = [".lucidos/worktrees", ".lucidos/runtime", ".lucidos/tmp"];

        let policy = Policy::for_topology_with_active(&data, &active, &all, &writable);
        assert_eq!(policy.read_only.len(), 201 + inactive.len());
        assert!(!policy.forbids_write(&active.join("data/note")));
        assert!(!policy.read_only.contains(&active));
        assert!(policy.read_only.contains(&active.join(".lucidos")));
        for ws in &inactive {
            assert!(policy.read_only.contains(&ws.join(".lucidos")));
            assert!(policy.read_only.contains(ws));
        }
        assert_eq!(policy.other_workspaces, inactive);
        assert_eq!(policy.writable_within_read_only.len(), writable.len());
        for sub in writable {
            assert!(policy.writable_within_read_only.contains(&active.join(sub)));
            assert!(!policy.forbids_write(&active.join(sub).join("probe")));
            assert!(policy.forbids_write(&inactive[0].join(sub).join("probe")));
        }
        assert!(policy.forbids_write(&active.join(".lucidos/protected")));
    }

    #[test]
    fn for_topology_with_active_protects_active_even_when_omitted_from_workspaces() {
        let active = PathBuf::from("/tmp/active-ws");
        let other = PathBuf::from("/tmp/other-ws");
        let policy = Policy::for_topology_with_active(
            &[],
            &active,
            std::slice::from_ref(&other),
            &[".lucidos/tmp"],
        );
        assert!(policy.read_only.contains(&active.join(".lucidos")));
        assert!(policy.read_only.contains(&other.join(".lucidos")));
        assert_eq!(
            policy.writable_within_read_only,
            vec![active.join(".lucidos/tmp")]
        );
    }

    fn two_workspaces() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        let (own, other) = (top.join("own"), top.join("other"));
        for ws in [&own, &other] {
            std::fs::create_dir_all(ws.join("data")).unwrap();
        }
        (scratch, own, other)
    }

    fn for_agent_of(own: &Path, workspaces: &[&Path]) -> Policy {
        let workspaces: Vec<PathBuf> = workspaces.iter().map(|ws| ws.to_path_buf()).collect();
        Policy::for_topology_with_active(&[], own, &workspaces, &[".lucidos/worktrees"])
    }

    #[test]
    fn another_workspace_is_readable_and_closed_to_writes() {
        let (_scratch, own, other) = two_workspaces();
        let policy = for_agent_of(&own, &[&own, &other]);
        assert!(!policy.hides(&other.join("data/note")));
        for path in ["", "data", "data/note", ".git/HEAD", ".lucidos/worktrees/t"] {
            assert!(policy.forbids_write(&other.join(path)), "{path}");
        }
        for path in ["", "data/note", ".git/HEAD", ".lucidos/worktrees/t"] {
            assert!(!policy.forbids_write(&own.join(path)), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_registered_under_a_second_name_stays_own() {
        let (scratch, own, _other) = two_workspaces();
        let alias = scratch.path().join("alias");
        std::os::unix::fs::symlink(&own, &alias).unwrap();
        for (active, registered) in [(&own, &alias), (&alias, &own)] {
            let policy = for_agent_of(active, &[active, registered]);
            assert!(!policy.forbids_write(&own.join("data/note")));
            assert!(!policy.forbids_write(&alias.join("data/note")));
            assert!(policy.other_workspaces.is_empty());
        }
    }

    #[test]
    fn the_deepest_of_two_nested_workspaces_decides() {
        let (_scratch, outer, _other) = two_workspaces();
        let inner = outer.join("data/inner");
        std::fs::create_dir_all(inner.join("data")).unwrap();
        let from_inner = for_agent_of(&inner, &[&inner, &outer]);
        assert!(!from_inner.forbids_write(&inner.join("data/note")));
        assert!(from_inner.forbids_write(&inner.join(".lucidos/grants")));
        assert!(!from_inner.forbids_write(&inner.join(".lucidos/worktrees/t")));
        assert!(from_inner.forbids_write(&outer.join("data/note")));
        let resolved = from_inner.resolved();
        assert!(resolved.is_in_other_workspace(&outer.join("data/note")));
        assert!(!resolved.is_in_other_workspace(&inner.join(".lucidos/worktrees/t")));
        let from_outer = for_agent_of(&outer, &[&outer, &inner]);
        assert!(!from_outer.forbids_write(&outer.join("data/note")));
        assert!(from_outer.forbids_write(&inner.join("data/note")));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_data_folder_of_another_workspace_is_closed_where_it_lies() {
        let (scratch, own, other) = two_workspaces();
        let elsewhere = scratch.path().canonicalize().unwrap().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::remove_dir(other.join("data")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, other.join("data")).unwrap();
        assert!(for_agent_of(&own, &[&own, &other]).forbids_write(&elsewhere.join("note")));

        std::fs::remove_dir(own.join("data")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, own.join("data")).unwrap();
        let shared = for_agent_of(&own, &[&own, &other]);
        assert!(!shared.forbids_write(&own.join("data/note")));
    }

    #[test]
    fn a_workspace_around_a_temp_root_closes_only_its_records() {
        let own = Path::new("/elsewhere/own");
        let policy = for_agent_of(own, &[own, Path::new("/")]);
        assert!(policy.other_workspaces.is_empty());
        assert!(!policy.forbids_write(Path::new("/tmp/scratch")));
        assert!(policy.forbids_write(Path::new("/.lucidos/grants")));
    }

    #[test]
    fn confined_writes_never_reopen_another_workspace() {
        let (_scratch, own, other) = two_workspaces();
        let confined = for_agent_of(&own, &[&own, &other])
            .confine_writes(&[own.join("data"), other.join("data")]);
        assert!(!confined.forbids_write(&own.join("data/note")));
        assert!(confined.forbids_write(&other.join("data/note")));
    }

    #[test]
    fn for_topology_with_active_keeps_enclosing_writable_subpath_for_nested_active() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        let host = top.join("workspaces/dev");
        let other = top.join("workspaces/other");
        let nested_top = host.join(".lucidos/worktrees/thread-1/target/debug/tmp");
        let active = nested_top.join("ws");
        let sibling_repo = nested_top.join("repo");
        std::fs::create_dir_all(active.join(".lucidos/worktrees")).unwrap();
        std::fs::create_dir_all(&sibling_repo).unwrap();

        let writable = [".lucidos/worktrees", ".lucidos/tmp"];
        let policy = Policy::for_topology_with_active(
            &[],
            &active,
            &[active.clone(), host.clone(), other.clone()],
            &writable,
        );

        assert!(policy
            .writable_within_read_only
            .contains(&host.join(".lucidos/worktrees")));
        assert!(!policy
            .writable_within_read_only
            .contains(&host.join(".lucidos/tmp")));
        assert!(!policy
            .writable_within_read_only
            .contains(&other.join(".lucidos/worktrees")));
        assert!(!policy.forbids_write(&sibling_repo.join(".git/index.lock")));
        assert!(policy.forbids_write(&host.join(".lucidos/protected")));
        assert!(policy.forbids_write(&active.join(".lucidos/protected")));
        assert!(!policy.forbids_write(&active.join(".lucidos/worktrees/child")));

        // Also match when the host's writable subpath is itself a symlink.
        let linked_host = top.join("workspaces/linked-host");
        let physical_trees = linked_host.join(".lucidos/trees");
        let linked_active = physical_trees.join("thread-2/ws");
        std::fs::create_dir_all(linked_active.join(".lucidos/worktrees")).unwrap();
        std::os::unix::fs::symlink(&physical_trees, linked_host.join(".lucidos/worktrees"))
            .unwrap();
        let linked_policy = Policy::for_topology_with_active(
            &[],
            &linked_active,
            &[linked_active.clone(), linked_host.clone()],
            &writable,
        );
        assert!(linked_policy
            .writable_within_read_only
            .contains(&linked_host.join(".lucidos/worktrees")));
        assert!(!linked_policy.forbids_write(&physical_trees.join("thread-2/repo/.git/lock")));
        assert!(linked_policy.forbids_write(&linked_host.join(".lucidos/protected")));

        // Never widen the host's protected .lucidos root when worktrees aliases it.
        let alias_host = top.join("workspaces/alias-host");
        let alias_active = alias_host.join(".lucidos/thread-3/ws");
        std::fs::create_dir_all(alias_active.join(".lucidos/worktrees")).unwrap();
        std::os::unix::fs::symlink(
            alias_host.join(".lucidos"),
            alias_host.join(".lucidos/worktrees"),
        )
        .unwrap();
        let alias_policy = Policy::for_topology_with_active(
            &[],
            &alias_active,
            &[alias_active.clone(), alias_host.clone()],
            &writable,
        );
        assert!(!alias_policy
            .writable_within_read_only
            .contains(&alias_host.join(".lucidos/worktrees")));
        assert!(alias_policy.forbids_write(&alias_host.join(".lucidos/protected")));
    }
}

#[cfg(test)]
mod exact_write_scope_tests {
    use super::*;

    #[test]
    fn exact_write_scope_requires_both_protections() {
        use ExactWriteScopeUnavailable::*;
        assert_eq!(
            check_exact_write_scope(false, || panic!("must check truncation first")),
            Err(MissingLandlockTruncate)
        );
        assert_eq!(
            check_exact_write_scope(true, || Err(MountNamespaceCause::AppArmorMissingProfile)),
            Err(MountNamespaceUnavailable(
                MountNamespaceCause::AppArmorMissingProfile
            ))
        );
        assert_eq!(check_exact_write_scope(true, || Ok(())), Ok(()));
    }

    #[test]
    fn exact_write_scope_errors_name_the_check_and_host_fix() {
        use ExactWriteScopeUnavailable::*;
        assert_eq!(MissingLandlockTruncate.to_string(),
            "Landlock truncation protection is missing. Use Linux 6.2 or later with Landlock enabled.");
        assert!(MountNamespaceUnavailable(MountNamespaceCause::Other)
            .to_string()
            .contains("No AppArmor block was detected"));
    }
}
