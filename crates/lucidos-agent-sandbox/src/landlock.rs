use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use crate::{beneath, Policy};

pub const EXECUTE: u64 = 1 << 0;
pub const WRITE_FILE: u64 = 1 << 1;
pub const READ_FILE: u64 = 1 << 2;
pub const READ_DIR: u64 = 1 << 3;
pub const ABI1_RIGHTS: u64 = (1 << 13) - 1;
pub const REFER: u64 = 1 << 13;
pub const TRUNCATE: u64 = 1 << 14;
pub const IOCTL_DEV: u64 = 1 << 15;
pub const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;

pub fn handled_rights(abi: u32) -> u64 {
    let mut rights = ABI1_RIGHTS;
    if abi >= 2 {
        rights |= REFER;
    }
    if abi >= 3 {
        rights |= TRUNCATE;
    }
    if abi >= 5 {
        rights |= IOCTL_DEV;
    }
    rights
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grant {
    Full,
    Read,
    ListOnly,
}

impl Grant {
    pub fn rights(self, handled: u64) -> u64 {
        match self {
            Grant::Full => handled,
            Grant::Read => (EXECUTE | READ_FILE | READ_DIR) & handled,
            Grant::ListOnly => READ_DIR & handled,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Open,
    ReadOnly,
    Hidden,
}

impl Class {
    /// What an entry of this class gets when no policy path lies below it.
    fn grant(self) -> Option<Grant> {
        match self {
            Class::Open => Some(Grant::Full),
            Class::ReadOnly => Some(Grant::Read),
            Class::Hidden => None,
        }
    }
}

/// A folder above a policy path, with what it and its entries get.
pub struct FolderGrants {
    pub path: PathBuf,
    pub own: Option<Grant>,
    pub entries: Vec<EntryGrant>,
}

/// One entry with no policy path below it.
pub struct EntryGrant {
    pub name: OsString,
    /// As the listing of the folder said, which may be out of date.
    pub is_dir: bool,
    pub grant: Grant,
}

pub fn grants_below(top: &Path, policy: &Policy) -> io::Result<Vec<FolderGrants>> {
    let mut out = Vec::new();
    Walk::new(policy).descend(top, &mut out)?;
    Ok(out)
}

/// The same grants as one list of paths.
#[cfg(test)]
pub(crate) fn grants_from(top: &Path, policy: &Policy) -> io::Result<Vec<(PathBuf, Grant)>> {
    let folders = grants_below(top, policy)?;
    Ok(folders
        .into_iter()
        .flat_map(|FolderGrants { path, own, entries }| {
            let below: Vec<_> = entries
                .into_iter()
                .map(|entry| (path.join(entry.name), entry.grant))
                .collect();
            own.map(|grant| (path, grant)).into_iter().chain(below)
        })
        .collect())
}

/// The *guarded folders* at or below `tree`: open to an agent, but above a
/// protected path. A grant covers a whole folder, so these get none to write
/// with, and no confined process adds or removes an entry there.
pub fn guarded_folders(policy: &Policy, tree: &Path) -> Vec<PathBuf> {
    let walk = Walk::new(policy);
    let above: BTreeSet<&Path> = walk
        .rooted
        .iter()
        .flat_map(|(root, _)| root.ancestors().skip(1))
        .filter(|dir| beneath(dir, tree))
        .collect();
    above
        .into_iter()
        .filter(|dir| walk.class(dir) == Class::Open)
        .filter(|dir| walk.ancestor_grant(dir) != Some(Grant::Full))
        .map(Path::to_path_buf)
        .collect()
}

/// Whether `path` would be open to an agent in full, with no protected path at
/// or below it. It need not exist.
pub fn opens_in_full(policy: &Policy, path: &Path) -> bool {
    Walk::new(policy).ancestor_grant(path) == Some(Grant::Full)
}

struct Walk<'a> {
    policy: &'a Policy,
    rooted: Vec<(&'a Path, Class)>,
}

impl<'a> Walk<'a> {
    fn new(policy: &'a Policy) -> Self {
        let mut rooted = Vec::new();
        for (paths, class) in [
            (&policy.hidden, Class::Hidden),
            (&policy.open_within_hidden, Class::Open),
            (&policy.read_only, Class::ReadOnly),
            (&policy.mandatory_read_only, Class::ReadOnly),
            (&policy.kept_links, Class::ReadOnly),
        ] {
            rooted.extend(paths.iter().map(|p| (p.as_path(), class)));
        }
        rooted.extend(
            policy
                .writable_within_read_only
                .iter()
                .filter(|p| !policy.path_is_hidden(p))
                .map(|p| (p.as_path(), Class::Open)),
        );
        rooted.extend(
            policy
                .private
                .iter()
                .map(|path| (path.as_path(), Class::Hidden)),
        );
        Walk { policy, rooted }
    }

    fn class(&self, path: &Path) -> Class {
        #[cfg(test)]
        tests::count_a_judgement();
        if self.policy.path_is_hidden(path) {
            return Class::Hidden;
        }
        if self
            .policy
            .mandatory_read_only
            .iter()
            .any(|root| beneath(path, root))
        {
            return Class::ReadOnly;
        }
        let base = self
            .rooted
            .iter()
            .filter(|(root, _)| beneath(path, root))
            .max_by_key(|(root, _)| root.components().count())
            .map_or(Class::Open, |(_, class)| *class);
        if base == Class::Open
            && self
                .policy
                .write_scope
                .as_deref()
                .is_some_and(|roots| !roots.iter().any(|root| beneath(path, root)))
        {
            Class::ReadOnly
        } else {
            base
        }
    }

    fn has_root_beneath(&self, path: &Path) -> bool {
        self.rooted
            .iter()
            .any(|(root, _)| *root != path && beneath(root, path))
            || self
                .policy
                .write_scope
                .as_deref()
                .is_some_and(|roots| roots.iter().any(|root| root != path && beneath(root, path)))
    }

    fn ancestor_grant(&self, dir: &Path) -> Option<Grant> {
        let below = |class: Class| {
            self.rooted
                .iter()
                .any(|(root, _)| *root != dir && beneath(root, dir) && self.class(root) == class)
        };
        match self.class(dir) {
            Class::Hidden => None,
            _ if below(Class::Hidden) => Some(Grant::ListOnly),
            Class::ReadOnly => Some(Grant::Read),
            _ if below(Class::ReadOnly) => Some(Grant::Read),
            Class::Open => Some(Grant::Full),
        }
    }

    /// The entries of `dir` that are, or lead to, a path the policy names.
    fn named_in(&self, dir: &Path) -> HashSet<&'a OsStr> {
        let scope = self.policy.write_scope.iter().flatten();
        self.rooted
            .iter()
            .map(|(root, _)| *root)
            .chain(scope.map(PathBuf::as_path))
            .filter_map(|root| root.strip_prefix(dir).ok()?.iter().next())
            .collect()
    }

    fn descend(&self, dir: &Path, out: &mut Vec<FolderGrants>) -> io::Result<()> {
        let listing = std::fs::read_dir(dir).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot list {} for the sandbox: {e}", dir.display()),
            )
        })?;
        // INVARIANT: only a named entry can differ from its folder's own class.
        // A new list of paths in the policy must reach `named_in`.
        let named = self.named_in(dir);
        let unnamed = self.class(dir).grant();
        let mut entries = Vec::new();
        let mut above_a_root = Vec::new();
        for entry in listing {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let grant = if named.contains(name.as_os_str()) {
                let child = dir.join(&name);
                if self.has_root_beneath(&child) {
                    above_a_root.push(child);
                    continue;
                }
                self.class(&child).grant()
            } else {
                unnamed
            };
            entries.extend(grant.map(|grant| EntryGrant {
                name,
                is_dir: kind.is_dir(),
                grant,
            }));
        }
        out.push(FolderGrants {
            path: dir.to_path_buf(),
            own: self.ancestor_grant(dir),
            entries,
        });
        for child in above_a_root {
            self.descend(&child, out)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub use sys::{guards_truncation, probe, Ruleset};

#[cfg(target_os = "linux")]
mod sys {
    use std::ffi::{CString, OsStr};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use super::{grants_below, handled_rights, FolderGrants, FILE_RIGHTS};
    use crate::{Availability, Policy};

    const CREATE_RULESET_VERSION: u32 = 1 << 0;
    const RULE_PATH_BENEATH: libc::c_int = 1;
    const SYS_CREATE_RULESET: libc::c_long = 444;
    const SYS_ADD_RULE: libc::c_long = 445;
    const SYS_RESTRICT_SELF: libc::c_long = 446;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    fn abi() -> io::Result<u32> {
        // SAFETY: the version query takes no attribute pointer.
        let v = unsafe {
            libc::syscall(
                SYS_CREATE_RULESET,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                CREATE_RULESET_VERSION,
            )
        };
        if v < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(v as u32)
    }

    pub fn probe() -> Availability {
        match abi() {
            Ok(v) if v >= 1 => Availability::Available,
            Ok(v) => Availability::Unavailable(format!("Landlock reports ABI {v}")),
            Err(e) => Availability::Unavailable(match e.raw_os_error() {
                Some(libc::ENOSYS) => "this kernel has no Landlock (Linux 5.13 or later)".into(),
                Some(libc::EOPNOTSUPP) => {
                    "Landlock is built but disabled: it is missing from the lsm= boot list".into()
                }
                _ => format!("the Landlock probe failed: {e}"),
            }),
        }
    }

    pub fn guards_truncation() -> bool {
        abi().is_ok_and(|v| handled_rights(v) & super::TRUNCATE != 0)
    }

    pub struct Ruleset {
        fd: OwnedFd,
    }

    /// The entry itself, never what a link points at. `None` when it is gone.
    fn open_entry(dir: RawFd, name: &OsStr, flags: libc::c_int) -> io::Result<Option<OwnedFd>> {
        let c_name = CString::new(name.as_bytes())?;
        let flags = flags | libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: a NUL-terminated name; the result is checked.
        let raw = unsafe { libc::openat(dir, c_name.as_ptr(), flags) };
        if raw < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOENT) => Ok(None),
                _ => Err(err),
            };
        }
        // SAFETY: `openat` just returned this descriptor to us.
        Ok(Some(unsafe { OwnedFd::from_raw_fd(raw) }))
    }

    fn is_folder(target: &OwnedFd) -> io::Result<bool> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `stat` is written by fstat before it is read.
        if unsafe { libc::fstat(target.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fstat succeeded, so `stat` is initialized.
        Ok(unsafe { stat.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFDIR)
    }

    impl Ruleset {
        pub fn for_policy(policy: &Policy) -> io::Result<Self> {
            let handled = handled_rights(abi()?);
            let attr = RulesetAttr {
                handled_access_fs: handled,
            };
            // SAFETY: `attr` outlives the call and its size is passed.
            let raw = unsafe {
                libc::syscall(
                    SYS_CREATE_RULESET,
                    &attr as *const RulesetAttr,
                    std::mem::size_of::<RulesetAttr>(),
                    0u32,
                )
            };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the kernel just returned this descriptor to us.
            let ruleset = Ruleset {
                fd: unsafe { OwnedFd::from_raw_fd(raw as i32) },
            };
            for folder in grants_below(Path::new("/"), policy)? {
                ruleset.add_folder(&folder, handled)?;
            }
            Ok(ruleset)
        }

        /// Opens the folder at `path` in full, wherever it is moved later.
        pub fn open(&self, path: &Path) -> io::Result<()> {
            match open_entry(libc::AT_FDCWD, path.as_os_str(), 0)? {
                Some(target) => self.add(&target, true, handled_rights(abi()?), || path.into()),
                None => Ok(()),
            }
        }

        fn add_folder(&self, folder: &FolderGrants, handled: u64) -> io::Result<()> {
            let path = folder.path.as_os_str();
            let Some(dir) = open_entry(libc::AT_FDCWD, path, libc::O_DIRECTORY)? else {
                return Ok(());
            };
            if let Some(grant) = folder.own {
                self.add(&dir, true, grant.rights(handled), || folder.path.clone())?;
            }
            for entry in &folder.entries {
                if let Some(target) = open_entry(dir.as_raw_fd(), &entry.name, 0)? {
                    let rights = entry.grant.rights(handled);
                    self.add(&target, entry.is_dir, rights, || {
                        folder.path.join(&entry.name)
                    })?;
                }
            }
            Ok(())
        }

        /// `is_dir` may be out of date. The kernel refuses folder rights on
        /// anything else, and only then is the real kind read.
        fn add(
            &self,
            target: &OwnedFd,
            is_dir: bool,
            rights: u64,
            path: impl Fn() -> PathBuf,
        ) -> io::Result<()> {
            let as_file = rights & FILE_RIGHTS;
            let mut added = self.add_rule(target, if is_dir { rights } else { as_file });
            if is_dir
                && matches!(&added, Err(e) if e.raw_os_error() == Some(libc::EINVAL))
                && !is_folder(target)?
            {
                added = self.add_rule(target, as_file);
            }
            added.map_err(|e| {
                io::Error::other(format!(
                    "Landlock refused a rule for {}: {e}",
                    path().display()
                ))
            })
        }

        fn add_rule(&self, target: &OwnedFd, rights: u64) -> io::Result<()> {
            if rights == 0 {
                return Ok(());
            }
            let attr = PathBeneathAttr {
                allowed_access: rights,
                parent_fd: target.as_raw_fd(),
            };
            // SAFETY: `attr` outlives the call; both descriptors are open.
            let rc = unsafe {
                libc::syscall(
                    SYS_ADD_RULE,
                    self.fd.as_raw_fd(),
                    RULE_PATH_BENEATH,
                    &attr as *const PathBeneathAttr,
                    0u32,
                )
            };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn restrict_self(&self) -> io::Result<()> {
            // SAFETY: prctl with integer arguments only.
            if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: an open ruleset descriptor and no flags.
            if unsafe { libc::syscall(SYS_RESTRICT_SELF, self.fd.as_raw_fd(), 0u32) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "landlock_tests.rs"]
mod tests;
