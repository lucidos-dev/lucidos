use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawMode};

/// INVARIANT: A path whose links were followed once, when it was checked. Every
/// use walks the resolved path from `/` again and refuses any link on the way.
/// So a link swapped in after the check is an error, never a new target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPath {
    named: PathBuf,
    real: PathBuf,
    entry: Option<PathBuf>,
}

impl PinnedPath {
    pub fn resolve(named: impl Into<PathBuf>) -> io::Result<Self> {
        let named = named.into();
        let real = super::contained_path::follow_links(&named).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "the path has an unusable link")
        })?;
        let entry = resolved_entry(&named, &real);
        Ok(Self { named, real, entry })
    }

    pub(super) fn within(root: &Path, named: PathBuf) -> Option<Self> {
        let mut pinned = Self::resolve(named).ok()?;
        pinned.entry = pinned.entry.filter(|entry| entry.starts_with(root));
        pinned.real.starts_with(root).then_some(pinned)
    }

    /// One name in this folder, as it stands. A link there is not followed.
    pub fn child(&self, name: &OsStr) -> Option<Self> {
        let mut parts = Path::new(name).components();
        let (Some(Component::Normal(only)), None) = (parts.next(), parts.next()) else {
            return None;
        };
        let real = self.real.join(only);
        Some(Self {
            named: self.named.join(only),
            entry: Some(real.clone()),
            real,
        })
    }

    /// `rel` below this folder, exactly as spelled. A link on the way is not
    /// followed, and the first use refuses it.
    pub fn descend(&self, rel: &Path) -> Option<Self> {
        rel.components()
            .try_fold(self.clone(), |at, part| at.child(part.as_os_str()))
    }

    /// The path as the caller spelled it. It is for messages and ownership only.
    pub fn named(&self) -> &Path {
        &self.named
    }

    /// The one path every read and write here opens.
    pub fn real(&self) -> &Path {
        &self.real
    }

    /// What a delete removes: the final name itself, even when it is a link.
    /// `None` when its folder lies outside the root this path was held to.
    pub fn entry(&self) -> Option<&Path> {
        self.entry.as_deref()
    }

    pub fn open(&self) -> io::Result<File> {
        run_swap_hooks(&self.real);
        let (parent, name) = open_parent(&self.real, Missing::Refuse)?;
        open_regular(parent.as_fd(), name, OFlags::RDONLY)
    }

    /// Open the folder itself, for a caller that walks it one name at a time.
    pub fn open_folder(&self) -> io::Result<OwnedFd> {
        run_swap_hooks(&self.real);
        let (parent, name) = open_parent(&self.real, Missing::Refuse)?;
        open_child_dir(parent.as_fd(), name, OFlags::RDONLY)
    }

    /// Open what stands at the final name itself, without following a link there.
    pub fn open_entry(&self) -> io::Result<PinnedEntry> {
        let entry = self.held_entry()?;
        run_swap_hooks(entry);
        let (parent, name) = open_parent(entry, Missing::Refuse)?;
        if is_type(parent.as_fd(), name, FileType::Symlink) {
            let target = rustix::fs::readlinkat(&parent, name, Vec::new())?;
            let target = OsStr::from_bytes(target.to_bytes());
            return Ok(PinnedEntry::Link(target.into()));
        }
        if is_type(parent.as_fd(), name, FileType::Directory) {
            return Ok(PinnedEntry::Folder);
        }
        open_regular(parent.as_fd(), name, OFlags::RDONLY).map(PinnedEntry::File)
    }

    pub fn read(&self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open()?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub fn read_to_string(&self) -> io::Result<String> {
        let mut text = String::new();
        self.open()?.read_to_string(&mut text)?;
        Ok(text)
    }

    pub fn write(&self, bytes: impl AsRef<[u8]>) -> io::Result<()> {
        self.open_for_write()?.write_all(bytes.as_ref())
    }

    /// Open the file emptied for writing, and create it and its folders if
    /// missing. An existing file keeps its mode.
    pub fn open_for_write(&self) -> io::Result<File> {
        run_swap_hooks(&self.real);
        let (parent, name) = open_parent(&self.real, Missing::Create)?;
        let file = open_regular(parent.as_fd(), name, OFlags::WRONLY | OFlags::CREATE)?;
        file.set_len(0)?;
        Ok(file)
    }

    /// Open the file to add to its end, and create it and its folders if
    /// missing. Two writers at once keep each other's lines.
    pub fn open_for_append(&self) -> io::Result<File> {
        run_swap_hooks(&self.real);
        let (parent, name) = open_parent(&self.real, Missing::Create)?;
        let append = OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND;
        open_regular(parent.as_fd(), name, append)
    }

    /// Write a temporary file beside this path, then rename it into place. A
    /// reader never sees half a file, and an existing file is replaced whole.
    pub fn write_atomic(&self, bytes: &[u8]) -> io::Result<()> {
        self.replace_whole(&mut &bytes[..], None)
    }

    /// [`Self::write_atomic`] for a file that must end with exactly `mode`.
    pub fn write_atomic_with_mode(&self, bytes: &[u8], mode: u32) -> io::Result<()> {
        self.copy_atomic_with_mode(&mut &bytes[..], mode)
    }

    /// [`Self::write_atomic_with_mode`] for content too big to hold in memory.
    pub fn copy_atomic_with_mode(&self, from: &mut impl Read, mode: u32) -> io::Result<()> {
        self.replace_whole(from, Some(Mode::from_raw_mode(mode as RawMode)))
    }

    fn replace_whole(&self, from: &mut impl Read, mode: Option<Mode>) -> io::Result<()> {
        run_swap_hooks(&self.real);
        let (parent, name) = open_parent(&self.real, Missing::Create)?;
        let tmp = temporary_name();
        let mut file = create_new(parent.as_fd(), &tmp, mode.unwrap_or(NEW_FILE))?;
        let written = match mode {
            // The umask may have taken bits away.
            Some(mode) => rustix::fs::fchmod(&file, mode).map_err(io::Error::from),
            None => Ok(()),
        }
        .and_then(|()| io::copy(from, &mut file).map(drop));
        put_in_place(parent.as_fd(), &tmp, name, written)
    }

    /// Put a link to `target` at the final name in one step. A file or a link
    /// that stands there is replaced, and a folder is an error.
    pub fn place_symlink(&self, target: &Path) -> io::Result<()> {
        let entry = self.held_entry()?;
        run_swap_hooks(entry);
        let (parent, name) = open_parent(entry, Missing::Create)?;
        let tmp = temporary_name();
        rustix::fs::symlinkat(target, &parent, &tmp)?;
        put_in_place(parent.as_fd(), &tmp, name, Ok(()))
    }

    /// Move the folder `staged` to the final name. Whatever was planted there is
    /// an error, except an empty folder. Both must be on one disk.
    pub fn place_folder(&self, staged: &PinnedPath) -> io::Result<()> {
        let (from, to) = (staged.held_entry()?, self.held_entry()?);
        run_swap_hooks(to);
        let (from, from_name) = open_parent(from, Missing::Refuse)?;
        let (to, to_name) = open_parent(to, Missing::Refuse)?;
        Ok(rustix::fs::renameat(from, from_name, to, to_name)?)
    }

    /// Create an empty folder at the final name. A folder that stands there is
    /// kept, and a file or a link is an error.
    pub fn create_folder(&self) -> io::Result<()> {
        let entry = self.held_entry()?;
        run_swap_hooks(entry);
        let (parent, name) = open_parent(entry, Missing::Create)?;
        match rustix::fs::mkdirat(&parent, name, Mode::from_raw_mode(0o777)) {
            Err(rustix::io::Errno::EXIST) => open_child_dir(parent.as_fd(), name, WALK).map(drop),
            made => Ok(made?),
        }
    }

    /// Remove the folder at the final name, only when it is empty.
    pub fn remove_empty_folder(&self) -> io::Result<()> {
        let entry = self.held_entry()?;
        run_swap_hooks(entry);
        let (parent, name) = open_parent(entry, Missing::Refuse)?;
        Ok(rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?)
    }

    /// Create the folders above this path, for a tool that writes by name.
    pub fn create_parent_dirs(&self) -> io::Result<()> {
        run_swap_hooks(&self.real);
        open_parent(&self.real, Missing::Create).map(drop)
    }

    pub fn remove_file(&self) -> io::Result<()> {
        let entry = self.held_entry()?;
        run_swap_hooks(entry);
        let (parent, name) = open_parent(entry, Missing::Refuse)?;
        Ok(rustix::fs::unlinkat(parent, name, AtFlags::empty())?)
    }

    /// Remove a file, a link itself, or a folder with everything in it.
    pub fn remove_all(&self) -> io::Result<()> {
        let entry = self.held_entry()?;
        run_swap_hooks(entry);
        let (parent, name) = open_parent(entry, Missing::Refuse)?;
        remove_tree(parent.as_fd(), name)
    }

    fn held_entry(&self) -> io::Result<&Path> {
        self.entry().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "its folder lies outside its tree through a symlink",
            )
        })
    }
}

/// What [`PinnedPath::open_entry`] found at the final name.
#[derive(Debug)]
pub enum PinnedEntry {
    File(File),
    Link(PathBuf),
    Folder,
}

fn resolved_entry(named: &Path, real: &Path) -> Option<PathBuf> {
    let is_link = std::fs::symlink_metadata(named).is_ok_and(|m| m.file_type().is_symlink());
    if !is_link {
        return Some(real.to_path_buf());
    }
    let parent = super::contained_path::follow_links(named.parent()?)?;
    Some(parent.join(named.file_name()?))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Missing {
    Refuse,
    Create,
}

/// INVARIANT: Search permission is enough. A home folder may be `0o711`.
#[cfg(any(target_os = "linux", target_os = "android"))]
const WALK: OFlags = OFlags::PATH.union(OFlags::DIRECTORY);
#[cfg(target_vendor = "apple")]
const WALK: OFlags = OFlags::from_bits_retain(libc::O_SEARCH as _);

const NO_FOLLOW: OFlags = OFlags::NOFOLLOW.union(OFlags::CLOEXEC);

fn open_dir(path: &Path, missing: Missing) -> io::Result<OwnedFd> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(not_plain(path));
    }
    let mut dir = rustix::fs::open("/", WALK | OFlags::CLOEXEC, Mode::empty())?;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(not_plain(path));
        };
        dir = match open_child_dir(dir.as_fd(), name, WALK) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && missing == Missing::Create => {
                match rustix::fs::mkdirat(&dir, name, Mode::from_raw_mode(0o777)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                open_child_dir(dir.as_fd(), name, WALK)?
            }
            other => other?,
        };
    }
    Ok(dir)
}

fn open_parent(path: &Path, missing: Missing) -> io::Result<(OwnedFd, &OsStr)> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(not_plain(path));
    };
    Ok((open_dir(parent, missing)?, name))
}

fn open_child_dir(dir: BorrowedFd<'_>, name: &OsStr, flags: OFlags) -> io::Result<OwnedFd> {
    rustix::fs::openat(
        dir,
        name,
        flags | OFlags::DIRECTORY | NO_FOLLOW,
        Mode::empty(),
    )
    .map_err(|e| refused(dir, name, e))
}

fn temporary_name() -> OsString {
    OsString::from(format!(".tmp-{}", uuid::Uuid::new_v4().simple()))
}

/// Rename the finished `tmp` to `name`, or remove it when a step failed.
fn put_in_place(
    dir: BorrowedFd<'_>,
    tmp: &OsStr,
    name: &OsStr,
    finished: io::Result<()>,
) -> io::Result<()> {
    let placed = finished.and_then(|()| Ok(rustix::fs::renameat(dir, tmp, dir, name)?));
    if placed.is_err() {
        let _ = rustix::fs::unlinkat(dir, tmp, AtFlags::empty());
    }
    placed
}

const NEW_FILE: Mode = Mode::from_raw_mode(0o666);

/// INVARIANT: The file never exists with a wider mode than `mode`. Another user
/// could open it before a later chmod and keep reading it.
fn create_new(dir: BorrowedFd<'_>, name: &OsStr, mode: Mode) -> io::Result<File> {
    let new = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
    open_regular_as(dir, name, new, mode)
}

fn open_regular(dir: BorrowedFd<'_>, name: &OsStr, flags: OFlags) -> io::Result<File> {
    open_regular_as(dir, name, flags, NEW_FILE)
}

/// INVARIANT: `NONBLOCK` keeps a planted FIFO from hanging the engine.
fn open_regular_as(
    dir: BorrowedFd<'_>,
    name: &OsStr,
    flags: OFlags,
    mode: Mode,
) -> io::Result<File> {
    let flags = flags | OFlags::NONBLOCK | NO_FOLLOW;
    let fd = rustix::fs::openat(dir, name, flags, mode).map_err(|e| refused(dir, name, e))?;
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

fn remove_tree(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    if !is_type(dir, name, FileType::Directory) {
        return Ok(rustix::fs::unlinkat(dir, name, AtFlags::empty())?);
    }
    let child = open_child_dir(dir, name, OFlags::RDONLY)?;
    let names = rustix::fs::Dir::read_from(&child)?
        .map(|entry| entry.map(|e| e.file_name().to_owned()))
        .collect::<Result<Vec<_>, _>>()?;
    for name in names {
        if !matches!(name.to_bytes(), b"." | b"..") {
            remove_tree(child.as_fd(), OsStr::from_bytes(name.to_bytes()))?;
        }
    }
    Ok(rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?)
}

fn is_type(dir: BorrowedFd<'_>, name: &OsStr, wanted: FileType) -> bool {
    rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == wanted)
}

fn refused(dir: BorrowedFd<'_>, name: &OsStr, error: rustix::io::Errno) -> io::Error {
    if is_type(dir, name, FileType::Symlink) {
        return io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("'{}' was replaced by a symlink", name.to_string_lossy()),
        );
    }
    error.into()
}

fn not_plain(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("'{}' is not a plain absolute path", path.display()),
    )
}

#[cfg(not(any(test, feature = "test-support")))]
fn run_swap_hooks(_path: &Path) {}

#[cfg(any(test, feature = "test-support"))]
use swap_hook::run as run_swap_hooks;

/// Lets a test act in the window between a path's check and its use.
#[cfg(any(test, feature = "test-support"))]
pub mod swap_hook {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    type Hook = (PathBuf, Box<dyn FnOnce() + Send>);
    static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());

    /// Run `swap` once, just before the next use of the pinned path `real`.
    pub fn before_next_use(real: &Path, swap: impl FnOnce() + Send + 'static) {
        let parent = real.parent().unwrap().canonicalize().unwrap();
        let real = parent.join(real.file_name().unwrap());
        HOOKS.lock().unwrap().push((real, Box::new(swap)));
    }

    /// [`before_next_use`] for use number `nth`, counted from 0.
    pub fn before_use(real: &Path, nth: usize, swap: impl FnOnce() + Send + 'static) {
        arm(real.to_path_buf(), nth, Box::new(swap));
    }

    fn arm(real: PathBuf, nth: usize, swap: Box<dyn FnOnce() + Send>) {
        let again = real.clone();
        before_next_use(&real, move || match nth {
            0 => swap(),
            _ => arm(again, nth - 1, swap),
        });
    }

    pub(super) fn run(path: &Path) {
        let due = {
            let mut hooks = HOOKS.lock().unwrap();
            let at = hooks.iter().position(|(real, _)| real == path);
            at.map(|at| hooks.remove(at).1)
        };
        if let Some(swap) = due {
            swap();
        }
    }
}

#[cfg(test)]
#[path = "pinned_path_tests.rs"]
mod tests;
