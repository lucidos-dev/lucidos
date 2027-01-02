//! A folder held open, so every step below it names one entry and follows no
//! link. The live side of a history copy is writable by agents.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawMode};

use crate::core::pinned_path::PinnedPath;

const NO_FOLLOW: OFlags = OFlags::NOFOLLOW.union(OFlags::CLOEXEC);

pub(super) struct Folder(OwnedFd);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Folder,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Entry {
    pub(super) kind: Kind,
    pub(super) len: u64,
    pub(super) mode: u32,
    pub(super) modified: (i64, i64),
}

/// `None` stands for "nothing there". Every other failure stays an error.
fn if_there<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Folder {
    /// `rel` below `root`. Only `root` itself may be reached through a link.
    pub(super) fn open(root: &Path, rel: impl AsRef<Path>) -> io::Result<Option<Self>> {
        let Some(at) = PinnedPath::resolve(root)?.descend(rel.as_ref()) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        Ok(if_there(at.open_folder())?.map(Self))
    }

    /// A place that was resolved and checked before.
    pub(super) fn at(place: &PinnedPath) -> io::Result<Option<Self>> {
        Ok(if_there(place.open_folder())?.map(Self))
    }

    pub(super) fn open_or_create(root: &Path, rel: impl AsRef<Path>) -> io::Result<Self> {
        let Some(at) = PinnedPath::resolve(root)?.descend(rel.as_ref()) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        at.create_folder()?;
        at.open_folder().map(Self)
    }

    pub(super) fn again(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    pub(super) fn child(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Self>> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | NO_FOLLOW;
        let opened = rustix::fs::openat(&self.0, name.as_ref(), flags, Mode::empty());
        Ok(if_there(opened.map_err(io::Error::from))?.map(Self))
    }

    pub(super) fn child_or_create(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let name = name.as_ref();
        match rustix::fs::mkdirat(&self.0, name, Mode::from_raw_mode(0o777)) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        self.child(name)?
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    pub(super) fn names(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.0)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if !matches!(name, b"." | b"..") {
                names.push(OsStr::from_bytes(name).to_os_string());
            }
        }
        Ok(names)
    }

    pub(super) fn entry(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Entry>> {
        let stat = rustix::fs::statat(&self.0, name.as_ref(), AtFlags::SYMLINK_NOFOLLOW);
        Ok(if_there(stat.map_err(io::Error::from))?.map(|s| read_stat(&s)))
    }

    pub(super) fn own_entry(&self) -> io::Result<Entry> {
        Ok(read_stat(&rustix::fs::fstat(&self.0)?))
    }

    /// Give the file a second name in `to`. A link planted at `name` is refused.
    pub(super) fn link(&self, name: &OsStr, to: &Self) -> io::Result<()> {
        rustix::fs::linkat(&self.0, name, &to.0, name, AtFlags::empty())?;
        if to.entry(name)?.is_some_and(|e| e.kind == Kind::File) {
            return Ok(());
        }
        to.remove_file(name)?;
        Err(not_a_file(name))
    }

    /// Copy the bytes, for a disk that has no hard links.
    pub(super) fn copy(&self, name: &OsStr, to: &Self) -> io::Result<()> {
        let mut from = self.open_file(name)?;
        let mode = std::os::unix::fs::PermissionsExt::mode(&from.metadata()?.permissions());
        to.replace_file(name, &mut from, mode & 0o777, None)
    }

    pub(super) fn open_file(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
        let name = name.as_ref();
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | NO_FOLLOW;
        let file = File::from(rustix::fs::openat(&self.0, name, flags, Mode::empty())?);
        if !file.metadata()?.is_file() {
            return Err(not_a_file(name));
        }
        Ok(file)
    }

    pub(super) fn read(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Vec<u8>>> {
        let Some(mut file) = if_there(self.open_file(name))? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    pub(super) fn write(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<()> {
        self.replace_file(name.as_ref(), &mut &bytes[..], 0o600, None)
    }

    /// Write a temporary file and rename it into place, so no reader and no
    /// crash ever finds half of it.
    pub(super) fn replace_file(
        &self,
        name: &OsStr,
        from: &mut impl Read,
        mode: u32,
        modified: Option<(i64, i64)>,
    ) -> io::Result<()> {
        let tmp = OsString::from(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | NO_FOLLOW;
        let mode = Mode::from_raw_mode((mode | 0o600) as RawMode);
        let mut file = File::from(rustix::fs::openat(&self.0, &tmp, flags, mode)?);
        let written = io::copy(from, &mut file)
            .and_then(|_| file.flush())
            .and_then(|()| match modified {
                Some(time) => set_modified(&file, time),
                None => Ok(()),
            })
            .and_then(|()| Ok(rustix::fs::renameat(&self.0, &tmp, &self.0, name)?));
        if written.is_err() {
            let _ = rustix::fs::unlinkat(&self.0, &tmp, AtFlags::empty());
        }
        written
    }

    /// Take the write permission away, so `>` cannot empty the shared content.
    pub(super) fn make_read_only(&self, name: &OsStr) -> io::Result<()> {
        let file = self.open_file(name)?;
        let mode = rustix::fs::fstat(&file)?.st_mode & !0o222;
        Ok(rustix::fs::fchmod(&file, Mode::from_raw_mode(mode))?)
    }

    pub(super) fn remove_file(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(
            &self.0,
            name.as_ref(),
            AtFlags::empty(),
        )?)
    }
}

fn set_modified(file: &File, (secs, nanos): (i64, i64)) -> io::Result<()> {
    let time = rustix::fs::Timespec {
        tv_sec: secs as _,
        tv_nsec: nanos as _,
    };
    let times = rustix::fs::Timestamps {
        last_access: time,
        last_modification: time,
    };
    Ok(rustix::fs::futimens(file, &times)?)
}

#[allow(clippy::unnecessary_cast)] // The field widths differ between macOS and Linux.
fn read_stat(stat: &rustix::fs::Stat) -> Entry {
    let kind = match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile => Kind::File,
        FileType::Directory => Kind::Folder,
        _ => Kind::Other,
    };
    Entry {
        kind,
        len: stat.st_size as u64,
        mode: stat.st_mode as u32 & 0o7777,
        modified: (stat.st_mtime as i64, stat.st_mtime_nsec as i64),
    }
}

fn not_a_file(name: &OsStr) -> io::Error {
    let message = format!("'{}' is not a regular file", name.to_string_lossy());
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
