use super::{push_unique, PinnedPath, Policy};
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use uuid::Uuid;

const PARENT: &str = ".lucidos-s";
const SOCKET_SUFFIX: usize = 32;
const MARKER: &str = ".lucidos-thread-scratch";

fn account_home() -> io::Result<PathBuf> {
    // Keep hiding the same parent if a later account lookup would fail.
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(home) = HOME.get() {
        return Ok(home.clone());
    }
    let mut buffer = vec![0; 16384];
    let mut entry = std::mem::MaybeUninit::uninit();
    let mut found = std::ptr::null_mut();
    // SAFETY: the record and backing buffer stay alive until we copy pw_dir.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    if found.is_null() {
        return Err(io::Error::other("No home for the engine account"));
    }
    // SAFETY: a successful lookup returns a nul-terminated directory in buffer.
    let bytes = unsafe { CStr::from_ptr((*found).pw_dir) }.to_bytes();
    let home = Path::new(OsStr::from_bytes(bytes));
    if !home.is_absolute() {
        return Err(io::Error::other("Invalid account home"));
    }
    let resolved = home.canonicalize()?;
    Ok(HOME.get_or_init(|| resolved).clone())
}

pub(super) fn account_parent() -> io::Result<PathBuf> {
    Ok(account_home()?.join(PARENT))
}

fn is_scratch_name(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 17 && bytes[0] == b't' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn open_private_dir(path: &Path) -> io::Result<File> {
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: open returns an owned descriptor on success. Never follow a final link.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_RDONLY,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this is the only owner of the newly opened descriptor.
    let folder = unsafe { File::from_raw_fd(fd) };
    let meta = folder.metadata()?;
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(io::Error::other(
            "Scratch storage must be private to the engine account",
        ));
    }
    Ok(folder)
}

fn child(parent: &File, name: &OsStr, create: bool) -> io::Result<File> {
    let name = CString::new(name.as_bytes())?;
    // SAFETY: the directory and single-component name are live for both calls.
    if create && unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists || name.as_bytes() != PARENT.as_bytes() {
            return Err(error);
        }
    }
    // SAFETY: openat returns an owned descriptor on success. Never follow a planted link.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_RDONLY,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this is the only owner of the newly opened descriptor.
    let folder = unsafe { File::from_raw_fd(fd) };
    let meta = folder.metadata()?;
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(io::Error::other(
            "Scratch storage must be private to the engine account",
        ));
    }
    Ok(folder)
}

#[derive(Debug, Clone)]
pub struct ThreadScratch(Arc<Scratch>);

impl ThreadScratch {
    #[cfg(target_os = "linux")]
    pub fn private_state() -> io::Result<File> {
        let home = account_home()?;
        if super::temp_dirs::is_shared(&home) {
            return Err(io::Error::other(
                "Account home is in shared temporary storage",
            ));
        }
        let home_fd = File::from(PinnedPath::resolve(home)?.open_folder()?);
        child(&home_fd, PARENT.as_ref(), true)
    }

    #[cfg(test)]
    pub(super) fn fixture(home: &Path) -> Self {
        Self(Arc::new(Scratch::create(home, usize::MAX).unwrap()))
    }

    pub(super) fn acquire(id: Uuid) -> io::Result<Self> {
        Scratch::acquire(id).map(Self)
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<Path> for ThreadScratch {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

#[derive(Debug)]
struct Scratch {
    path: PinnedPath,
    lease: File,
}

impl Scratch {
    pub(super) fn acquire(id: Uuid) -> io::Result<Arc<Self>> {
        static LIVE: LazyLock<Mutex<std::collections::HashMap<Uuid, Weak<Scratch>>>> =
            LazyLock::new(Mutex::default);
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(held) = live.get(&id).and_then(Weak::upgrade) {
            return Ok(held);
        }
        live.retain(|_, entry| entry.strong_count() > 0);
        let scratch = Arc::new(Self::create(
            &account_home()?,
            if cfg!(target_os = "macos") { 103 } else { 107 } - SOCKET_SUFFIX,
        )?);
        live.insert(id, Arc::downgrade(&scratch));
        Ok(scratch)
    }

    fn create(home: &Path, max: usize) -> io::Result<Self> {
        let parent = home.join(PARENT);
        let name = format!("t{:016x}", Uuid::new_v4().as_u128() as u64);
        let path = parent.join(&name);
        if path.as_os_str().len() > max {
            return Err(io::Error::other(
                "Account home is too long for private temporary sockets",
            ));
        }
        if super::temp_dirs::is_shared(&path) {
            return Err(io::Error::other(
                "Account home is in shared temporary storage",
            ));
        }
        let home_fd = File::from(PinnedPath::resolve(home)?.open_folder()?);
        let root = child(&home_fd, PARENT.as_ref(), true)?;
        fs2::FileExt::lock_exclusive(&root)?;
        let pinned = PinnedPath::resolve(&parent)?;
        if pinned.real() != parent {
            return Err(io::Error::other("Private scratch parent moved"));
        }
        for entry in std::fs::read_dir(&parent)? {
            let name = match entry {
                Ok(entry) => entry.file_name(),
                Err(error) => {
                    crate::log_legacy!("[Scratch] Cannot inspect orphan: {error}");
                    continue;
                }
            };
            if !is_scratch_name(&name) {
                continue;
            }
            let reclaim = || -> io::Result<()> {
                let stale = child(&root, &name, false)?;
                fs2::FileExt::try_lock_exclusive(&stale)?;
                child(&stale, MARKER.as_ref(), false)?;
                pinned.child(&name).unwrap().remove_all()?;
                Ok(())
            };
            if let Err(error) = reclaim() {
                if !matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::WouldBlock
                ) {
                    crate::log_legacy!("[Scratch] Cannot reclaim {name:?}: {error}");
                }
            }
        }
        let lease = child(&root, name.as_ref(), true)?;
        fs2::FileExt::lock_exclusive(&lease)?;
        let scratch = Self {
            path: pinned.child(name.as_ref()).unwrap(),
            lease,
        };
        child(&scratch.lease, MARKER.as_ref(), true)?;
        Ok(scratch)
    }

    pub fn path(&self) -> &Path {
        self.path.real()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let (Ok(held), Ok(current)) =
            (self.lease.metadata(), self.path.real().symlink_metadata())
        {
            if (held.dev(), held.ino()) == (current.dev(), current.ino()) {
                if let Err(error) = self.path.remove_all() {
                    crate::log_legacy!("[Scratch] Cannot remove {:?}: {error}", self.path.real());
                }
            }
        }
    }
}

/// The leased scratch this process runs in, named by its `TMPDIR`. Only code
/// running inside a coding-agent sandbox (`SANDBOXED_ENV`) has one (ADR 0982).
pub(super) fn own(parent: &Path) -> Option<PathBuf> {
    std::env::var_os(super::SANDBOXED_ENV)?;
    own_in(parent, Path::new(&std::env::var_os("TMPDIR")?))
}

fn own_in(parent: &Path, tmpdir: &Path) -> Option<PathBuf> {
    let named = tmpdir.is_absolute()
        && tmpdir.canonicalize().ok()? == tmpdir
        && tmpdir.parent() == Some(parent)
        && is_scratch_name(tmpdir.file_name()?);
    if !named {
        return None;
    }
    let folder = open_private_dir(tmpdir).ok()?;
    child(&folder, MARKER.as_ref(), false).ok()?;
    Some(tmpdir.components().collect())
}

pub(super) fn isolate(policy: &mut Policy, dir: &Path) -> io::Result<()> {
    let parent = dir
        .parent()
        .ok_or_else(|| io::Error::other("Missing private scratch parent"))?;
    push_unique(&mut policy.scratch_roots, dir.to_path_buf());
    push_unique(&mut policy.hidden, parent.to_path_buf());
    push_unique(&mut policy.open_within_hidden, dir.to_path_buf());
    push_unique(&mut policy.writable_within_read_only, dir.to_path_buf());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_links_and_long_socket_paths_before_allocating() {
        let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let home = home.path().canonicalize().unwrap();
        assert!(Scratch::create(&home, 1).is_err());
        assert!(!home.join(PARENT).exists());
        std::os::unix::fs::symlink(&home, home.join(PARENT)).unwrap();
        assert!(Scratch::create(&home, usize::MAX).is_err());
        assert_eq!(std::fs::read_dir(home).unwrap().count(), 1);
    }

    #[test]
    fn sweep_only_reclaims_marked_orphans() {
        let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let home = home.path().canonicalize().unwrap();
        let first = Scratch::create(&home, usize::MAX).unwrap();
        let path = first.path().to_owned();
        let root = File::open(home.join(PARENT)).unwrap();
        let other = "t0000000000000000";
        child(&root, other.as_ref(), true).unwrap();
        fs2::FileExt::unlock(&first.lease).unwrap();
        let _next = Scratch::create(&home, usize::MAX).unwrap();
        assert!(!path.exists());
        assert!(home.join(PARENT).join(other).exists());
    }

    #[test]
    fn damaged_sibling_does_not_block_a_new_lease() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let first = Scratch::create(home.path(), usize::MAX).unwrap();
        std::fs::set_permissions(first.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let second = Scratch::create(home.path(), usize::MAX).unwrap();
        assert_ne!(first.path(), second.path());
        assert!(first.path().exists());
    }

    #[test]
    fn simultaneous_leases_survive_sweeps_and_drop_independently() {
        let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let home = home.path().canonicalize().unwrap();
        let first = Scratch::create(&home, usize::MAX).unwrap();
        let path = first.path().to_owned();
        let second = Scratch::create(&home, usize::MAX).unwrap();
        assert_ne!(path, second.path());
        assert!(path.exists());
        drop(first);
        assert!(!path.exists());
        assert!(second.path().exists());
    }

    fn leased_home() -> (tempfile::TempDir, PathBuf, Scratch, Scratch) {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let home = dir.path().canonicalize().unwrap();
        let own = Scratch::create(&home, usize::MAX).unwrap();
        let sibling = Scratch::create(&home, usize::MAX).unwrap();
        (dir, home.join(PARENT), own, sibling)
    }

    #[test]
    fn only_a_leased_tmpdir_is_the_processes_own_scratch() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, parent, own, _sibling) = leased_home();
        assert_eq!(own_in(&parent, own.path()), Some(own.path().to_owned()));
        let spelled_as_a_folder = PathBuf::from(format!("{}/", own.path().display()));
        assert_eq!(
            own_in(&parent, &spelled_as_a_folder),
            Some(own.path().to_owned())
        );

        let deeper = own.path().join("t0000000000000000");
        std::fs::create_dir_all(deeper.join(MARKER)).unwrap();
        let unmarked = parent.join("t1111111111111111");
        std::fs::create_dir(&unmarked).unwrap();
        let misnamed = parent.join("scratch");
        std::fs::create_dir_all(misnamed.join(MARKER)).unwrap();
        let link = parent.parent().unwrap().join("link");
        std::os::unix::fs::symlink(own.path(), &link).unwrap();
        let outside = parent.parent().unwrap().join("t2222222222222222");
        std::fs::create_dir_all(outside.join(MARKER)).unwrap();
        let shared = parent.join("t4444444444444444");
        std::fs::create_dir_all(shared.join(MARKER)).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        for refused in [
            Path::new("relative/t3333333333333333"),
            &parent,
            &deeper,
            &unmarked,
            &misnamed,
            &link,
            &outside,
            &shared,
        ] {
            assert_eq!(own_in(&parent, refused), None, "{}", refused.display());
        }
    }

    #[test]
    fn opening_the_own_scratch_keeps_siblings_and_the_parent_closed() {
        let (_dir, parent, own, sibling) = leased_home();
        let closed = Policy {
            hidden: vec![parent.clone()],
            ..Policy::default()
        };
        let mut opened = closed.clone();
        opened
            .open_within_hidden
            .push(own_in(&parent, own.path()).unwrap());

        let inside = own.path().join("fixture");
        for path in [own.path(), inside.as_path()] {
            assert!(!opened.hides(path), "{}", path.display());
            assert!(!opened.forbids_write(path), "{}", path.display());
        }
        let beside = sibling.path().join("fixture");
        for path in [parent.as_path(), sibling.path(), beside.as_path()] {
            assert_eq!(opened.hides(path), closed.hides(path), "{}", path.display());
            assert!(opened.hides(path), "{}", path.display());
            assert!(opened.forbids_write(path), "{}", path.display());
        }
    }
}
