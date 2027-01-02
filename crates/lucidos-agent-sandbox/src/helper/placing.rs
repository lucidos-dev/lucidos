//! Places the new folders that Landlock refuses an agent (`Placement`).
//!
//! A start makes a few empty *spare folders*, each with its own grant. A grant
//! follows its folder, so a spare moved to a new name is open to that agent.

use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{check, proc, sockets};
use crate::{beneath, landlock, Placement, Policy};

/// How many folders one start can place on one disk.
pub const SPARES: usize = 8;

type EntryId = (u64, u64);

/// The spare folders of one start, one set for each disk.
pub struct Spares {
    sets: Vec<Set>,
    parents: Vec<Parent>,
    filters: u32,
}

/// Spare folders that sit together in a folder of their own. That one stays
/// locked for as long as anything may still place one.
struct Set {
    lock: File,
    path: PathBuf,
    disk: u64,
}

struct Parent {
    real: PathBuf,
    id: EntryId,
}

impl Spares {
    /// The spares of the start that this process, which has no filter of that
    /// start yet, carries out. `None` where nothing may or can be placed.
    pub fn make(placement: &Placement, policy: &Policy) -> Option<Spares> {
        // INVARIANT: A write scope promises that nothing new appears outside it.
        if policy.write_scope.is_some() {
            return None;
        }
        let filters = proc::filters("self")? + 1;
        let parents = placement.parents.iter().filter_map(|parent| {
            let real = parent.canonicalize().ok()?;
            let id = id_of(&real.metadata().ok()?);
            Some(Parent { real, id })
        });
        let parents: Vec<Parent> = parents.collect();
        let mut sets: Vec<Set> = Vec::new();
        for pool in &placement.pools {
            // INVARIANT: Only a pool closed to writes keeps one agent's spare from
            // another.
            if !policy.path_is_hidden(pool) && !policy.path_is_read_only(pool) {
                continue;
            }
            // The user runtime folder starts empty at each login.
            let _ = new_folder(pool);
            // INVARIANT: No link leads the removal below to other folders.
            let Ok(disk) = open_own(pool).and_then(|own| Ok(own.metadata()?.dev())) else {
                continue;
            };
            let known = sets.iter().any(|set| set.disk == disk);
            let needed = parents.iter().any(|parent| parent.id.0 == disk);
            if needed && !known {
                remove_abandoned(pool);
                sets.extend(Set::make(pool, disk));
            }
        }
        (!sets.is_empty()).then_some(Spares {
            sets,
            parents,
            filters,
        })
    }

    pub fn paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.sets.iter().flat_map(Set::paths)
    }

    pub fn descriptors(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.sets.iter().map(|set| set.lock.as_raw_fd())
    }

    /// Removes what is left of the sets. A failure leaves one to a later start.
    pub fn remove(&self) {
        self.sets.iter().for_each(Set::remove);
    }
}

impl Set {
    fn make(pool: &Path, disk: u64) -> Option<Set> {
        let (path, lock) = new_set(pool).ok()?;
        let set = Set { lock, path, disk };
        if set.paths().all(|path| new_folder(&path).is_ok()) {
            return Some(set);
        }
        set.remove();
        None
    }

    fn paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        (0..SPARES).map(|number| self.path.join(number.to_string()))
    }

    fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn id_of(entry: &std::fs::Metadata) -> EntryId {
    (entry.dev(), entry.ino())
}

fn new_folder(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

fn open_own(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

fn new_set(pool: &Path) -> io::Result<(PathBuf, File)> {
    const TRIES: usize = 3;
    for _ in 0..TRIES {
        let path = pool.join(uuid::Uuid::new_v4().simple().to_string());
        new_folder(&path)?;
        let Ok(set) = open_own(&path) else {
            continue;
        };
        set.lock()?;
        // Another start can take a set for abandoned until it is locked.
        if path.symlink_metadata().is_ok() {
            return Ok((path, set));
        }
    }
    Err(io::Error::other("no spare folders"))
}

/// The folders in the set at `path`, or `None` where it holds anything but unused
/// spares. The user runtime folder is no folder of Lucidos's own.
fn unused_in(path: &Path) -> Option<Vec<PathBuf>> {
    let name = path.file_name()?.to_str()?;
    if name.len() != uuid::fmt::Simple::LENGTH || uuid::Uuid::try_parse(name).is_err() {
        return None;
    }
    let unused = |entry: io::Result<std::fs::DirEntry>| {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let is_spare = (0..SPARES).any(|number| name == *number.to_string());
        let is_folder = entry.file_type().ok()?.is_dir();
        let path = entry.path();
        let is_unused = is_spare && is_folder && path.read_dir().ok()?.next().is_none();
        is_unused.then_some(path)
    };
    path.read_dir().ok()?.map(unused).collect()
}

/// Removes the sets whose supervisor was killed. Nobody holds their lock.
///
/// INVARIANT: The lock is held until the set is gone. A start that has just made
/// the set then waits for it, and finds the set missing.
///
/// INVARIANT: Only empty folders are ever removed, so no file is lost here.
fn remove_abandoned(pool: &Path) {
    for entry in std::fs::read_dir(pool).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(set) = open_own(&path) else {
            continue;
        };
        if set.try_lock().is_err() {
            continue;
        }
        let Some(unused) = unused_in(&path) else {
            continue;
        };
        for folder in unused.into_iter().chain([path]) {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// One `mkdir` or `mkdirat`, as its caller made it.
pub struct Ask<'a> {
    pub tid: i32,
    /// The descriptor that a relative path starts from, or `None` for the
    /// caller's working folder.
    pub base: Option<i32>,
    pub path: &'a [u8],
    pub mode: u32,
}

pub struct Placer {
    spares: Spares,
    policy: Arc<Policy>,
    left: Mutex<Left>,
}

struct Left {
    /// Each spare that still waits in its set, with the disk it is on.
    waiting: Vec<(u64, PathBuf)>,
    /// When the caller of each placed folder was answered, if it was. A signal
    /// makes it ask again, and the folder then stands already.
    placed: HashMap<(i32, EntryId), Option<Instant>>,
}

/// How long a caller can still ask again after its answer. The kernel takes an
/// answer that a signal has just overtaken, and says nothing of it.
const OVERTAKEN: Duration = Duration::from_millis(5);

impl Left {
    fn forget_the_answered(&mut self) {
        self.placed
            .retain(|_, answered| answered.is_none_or(|at| at.elapsed() < OVERTAKEN));
    }
}

impl Placer {
    pub fn new(spares: Spares, policy: Arc<Policy>) -> Placer {
        let waiting = spares
            .sets
            .iter()
            .flat_map(|set| set.paths().map(|path| (set.disk, path)))
            .collect();
        Placer {
            spares,
            policy,
            left: Mutex::new(Left {
                waiting,
                placed: HashMap::new(),
            }),
        }
    }

    pub fn remove_spares(&self) {
        self.spares.remove();
    }

    fn left(&self) -> MutexGuard<'_, Left> {
        self.left.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether every further `mkdir` is the kernel's to judge.
    pub fn is_spent(&self) -> bool {
        let mut left = self.left();
        left.forget_the_answered();
        left.waiting.is_empty() && left.placed.is_empty()
    }

    pub fn answered(&self, tid: i32, placed: EntryId) {
        let answered = Some(Instant::now());
        self.left().placed.insert((tid, placed), answered);
    }

    /// Creates the folder that `ask` names, when it is one to place. `None`
    /// leaves the call to the kernel, which refuses what the policy refuses.
    ///
    /// INVARIANT: `waits` says whether the caller still waits. Its thread number
    /// means nobody else until then.
    pub fn place(&self, ask: &Ask, waits: impl Fn() -> bool) -> Option<EntryId> {
        let (folder, name) = split(ask.path)?;
        let handle = File::from(sockets::open_folder(ask.tid, ask.base, folder)?);
        let id = id_of(&handle.metadata().ok()?);
        // Nearly every `mkdir` ends here, so what costs more comes after.
        let parent = self.spares.parents.iter().find(|parent| parent.id == id)?;
        let tid = ask.tid.to_string();
        // INVARIANT: An inner sandbox has a policy that this process cannot see, and
        // a caller's own mounts can close a folder that is open here.
        if proc::filters(&tid)? != self.spares.filters || !sockets::shares_our_view(ask.tid) {
            return None;
        }
        let umask = u32::from_str_radix(&proc::status(&tid, "Umask")?, 8).ok()?;
        if !waits() {
            return None;
        }
        // INVARIANT: The lock is held until the folder has its grant. A second
        // caller then never finds the name taken by a folder it cannot use yet.
        let mut left = self.left();
        let entry = |name: &OsStr| {
            let path = held(&handle).join(name);
            Some(id_of(&path.symlink_metadata().ok()?))
        };
        left.forget_the_answered();
        if let Some(stands) = entry(name) {
            let asked_again = left.placed.contains_key(&(ask.tid, stands));
            return asked_again.then_some(stands);
        }
        let real = parent.real.join(name);
        // INVARIANT: The folder must still be the one the policy knows by this path.
        if std::fs::read_link(held(&handle)).ok()? != parent.real
            || !landlock::opens_in_full(&self.policy, &real)
            || !waits()
        {
            return None;
        }
        let next = left.waiting.iter().position(|(disk, _)| *disk == id.0)?;
        let spare = &left.waiting[next].1;
        let mode = ask.mode & 0o1777 & !umask;
        let placed = self.move_spare(spare, mode, &handle, name, &parent.real)?;
        left.waiting.swap_remove(next);
        left.placed.insert((ask.tid, placed), None);
        Some(placed)
    }

    /// Moves the folder `spare` to `name` in `folder`, over an empty folder that
    /// this process makes first.
    ///
    /// INVARIANT: Making it is what claims the name, so nothing that stood there is
    /// replaced. The disk then says whether a protected path means it too.
    fn move_spare(
        &self,
        spare: &Path,
        mode: u32,
        folder: &File,
        name: &OsStr,
        real: &Path,
    ) -> Option<EntryId> {
        let moving = open_own(spare).ok()?;
        let placed = id_of(&moving.metadata().ok()?);
        let target = held(folder).join(name);
        new_folder(&target).ok()?;
        let moved = !self.is_protected(real, &target) && rename(spare, &target).is_ok();
        if !moved {
            let _ = std::fs::remove_dir(&target);
            return None;
        }
        // The kernel moves no folder that its owner may not write to, so the
        // caller's mode comes last.
        let _ = moving.set_permissions(PermissionsExt::from_mode(mode));
        Some(placed)
    }

    /// Whether the entry `made` in `folder` also answers to the name of a
    /// protected path or of a folder above one. A disk may ignore case.
    fn is_protected(&self, folder: &Path, made: &Path) -> bool {
        let Ok(made) = made.symlink_metadata() else {
            return true;
        };
        let policy = &self.policy;
        [
            &policy.hidden,
            &policy.private,
            &policy.read_only,
            &policy.kept_links,
        ]
        .into_iter()
        .flatten()
        .filter(|path| beneath(path, folder))
        .filter_map(|path| path.strip_prefix(folder).ok()?.components().next())
        .any(|first| {
            let entry = folder.join(first).symlink_metadata();
            entry.is_ok_and(|entry| id_of(&entry) == id_of(&made))
        })
    }
}

/// The path that names the folder behind `handle`, whatever happens to its name.
fn held(handle: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()))
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let [from, to] = [from, to].map(|path| CString::new(path.as_os_str().as_bytes()));
    let (from, to) = (from?, to?);
    // SAFETY: two NUL-terminated paths that outlive the call.
    check(unsafe { libc::rename(from.as_ptr(), to.as_ptr()) }).map(|_| ())
}

/// The folder part of `path` and the one new name in it.
fn split(path: &[u8]) -> Option<(&[u8], &OsStr)> {
    let end = path.iter().rposition(|byte| *byte != b'/')? + 1;
    let path = &path[..end];
    let start = path.iter().rposition(|byte| *byte == b'/');
    let start = start.map_or(0, |slash| slash + 1);
    let name = OsStr::from_bytes(&path[start..]);
    let one = matches!(
        Path::new(name).components().next(),
        Some(Component::Normal(_))
    );
    one.then_some((&path[..start], name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_splits_into_its_folder_and_one_name() {
        let split = |path: &str| {
            split(path.as_bytes()).map(|(folder, name)| {
                let folder = std::str::from_utf8(folder).unwrap().to_string();
                (folder, name.to_str().unwrap().to_string())
            })
        };
        let some = |folder: &str, name: &str| Some((folder.to_string(), name.to_string()));
        assert_eq!(split("/a/b"), some("/a/", "b"));
        assert_eq!(split("/a/b//"), some("/a/", "b"));
        assert_eq!(split("b"), some("", "b"));
        assert_eq!(split("a/../b"), some("a/../", "b"));
        for none in ["", "/", "//", "/a/..", "/a/.", ".."] {
            assert_eq!(split(none), None, "{none}");
        }
    }

    fn pool() -> (tempfile::TempDir, Placement, Policy) {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        for name in ["pool", "config"] {
            std::fs::create_dir(top.join(name)).unwrap();
        }
        let placement = Placement {
            pools: vec![top.join("pool")],
            parents: vec![top.join("config"), top.join("missing")],
        };
        let policy = Policy {
            hidden: vec![top.join("pool")],
            ..Policy::default()
        };
        (dir, placement, policy)
    }

    fn sets(placement: &Placement) -> usize {
        std::fs::read_dir(&placement.pools[0]).unwrap().count()
    }

    #[test]
    fn a_start_clears_abandoned_spares_and_leaves_those_in_use() {
        let (_dir, placement, policy) = pool();
        let first = Spares::make(&placement, &policy).unwrap();
        assert_eq!(first.parents.len(), 1, "a missing parent is no parent");
        let second = Spares::make(&placement, &policy).unwrap();
        assert_eq!(sets(&placement), 2);
        assert!(first.paths().all(|path| path.is_dir()));
        drop(first);
        second.remove();
        assert_eq!(sets(&placement), 1);
        let third = Spares::make(&placement, &policy).unwrap();
        assert_eq!(sets(&placement), 1);
        assert!(third.paths().all(|path| path.is_dir()));
    }

    #[test]
    fn a_write_scope_or_an_open_pool_gets_no_spares() {
        let (_dir, placement, policy) = pool();
        let scoped = Policy {
            write_scope: Some(vec![]),
            ..policy
        };
        for policy in [scoped, Policy::default()] {
            assert!(Spares::make(&placement, &policy).is_none());
        }
        assert_eq!(sets(&placement), 0);
    }

    #[test]
    fn a_pool_serves_only_its_own_disk_and_one_serves_each() {
        let (_dir, mut placement, mut policy) = pool();
        let near = placement.pools[0].with_file_name("near");
        policy.read_only.push(near.clone());
        placement.pools.push(near);
        let spares = Spares::make(&placement, &policy).unwrap();
        assert_eq!(spares.paths().count(), SPARES, "one set for one disk");
        placement.parents = vec!["/proc".into()];
        assert!(Spares::make(&placement, &policy).is_none());
    }

    #[test]
    fn a_link_in_place_of_a_pool_is_left_alone() {
        let (_dir, mut placement, mut policy) = pool();
        let link = placement.pools[0].with_file_name("link");
        std::fs::create_dir(placement.pools[0].join("other")).unwrap();
        std::os::unix::fs::symlink(&placement.pools[0], &link).unwrap();
        policy.read_only.push(link.clone());
        let real = std::mem::replace(&mut placement.pools, vec![link]);
        assert!(Spares::make(&placement, &policy).is_none());
        assert!(real[0].join("other").is_dir());
    }

    #[test]
    fn only_a_set_is_ever_removed_from_a_pool() {
        let (_dir, placement, policy) = pool();
        let pool = &placement.pools[0];
        let set = |digit: &str| pool.join(digit.repeat(uuid::fmt::Simple::LENGTH));
        let kept = [
            pool.join("mine"),
            pool.join("12/0"),
            set("a").join("notes"),
            set("b").join("0/notes"),
        ];
        let abandoned = [set("c").join("0"), set("d")];
        let [with_file, with_link] = [set("e"), set("f")];
        let mixed = [with_file.join("0"), with_link.join("0")];
        for folder in kept.iter().chain(&abandoned).chain(&mixed) {
            std::fs::create_dir_all(folder).unwrap();
        }
        let elsewhere = pool.with_file_name("config");
        std::fs::write(with_file.join("1"), "mine").unwrap();
        std::os::unix::fs::symlink(elsewhere, with_link.join("1")).unwrap();
        Spares::make(&placement, &policy).unwrap().remove();
        for folder in kept.iter().chain(&mixed) {
            assert!(folder.is_dir(), "{folder:?}");
        }
        assert!(with_file.join("1").is_file() && with_link.join("1").is_dir());
        assert_eq!(sets(&placement), 6);
    }

    /// A start makes its set while another start removes abandoned ones.
    #[test]
    fn a_set_that_was_just_made_is_never_removed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_dir, placement, _) = pool();
        let pool = &placement.pools[0];
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    remove_abandoned(pool);
                }
            });
            let lost = (0..2000).filter(|_| {
                // Three lost tries in a row only cost this start its spares.
                let Ok((path, _lock)) = new_set(pool) else {
                    return false;
                };
                let mut folders = (0..50).map(|number| path.join(number.to_string()));
                let kept = folders.all(|folder| new_folder(&folder).is_ok());
                let _ = std::fs::remove_dir_all(&path);
                !kept
            });
            let lost = lost.count();
            done.store(true, Ordering::Relaxed);
            assert_eq!(lost, 0);
        });
    }

    /// A second name for one folder stands in for a disk that ignores case.
    #[test]
    fn a_folder_that_answers_to_a_protected_name_is_known() {
        let (_dir, placement, policy) = pool();
        let config = placement.parents[0].clone();
        let policy = Policy {
            read_only: vec![config.join("containers/systemd")],
            ..policy
        };
        let spares = Spares::make(&placement, &policy).unwrap();
        let placer = Placer::new(spares, Arc::new(policy));
        std::fs::create_dir(config.join("containers")).unwrap();
        std::fs::create_dir(config.join("tool")).unwrap();
        assert!(placer.is_protected(&config, &config.join("containers")));
        assert!(!placer.is_protected(&config, &config.join("tool")));
    }
}
