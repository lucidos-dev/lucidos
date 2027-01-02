//! The signal handler, its fixed ring and the self-pipe that wakes the
//! consumer.
//!
//! INVARIANT: Everything reachable from `on_signal` is async-signal-safe:
//! atomics, the static ring, stack buffers, raw `open`/`read`/`close`/`write`
//! and, on macOS, one `sysctl` (see `read_parent`). No allocation, no lock.

use std::io;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) const RING_SLOTS: usize = 8;
const NAME_BYTES: usize = 32;

const EMPTY: u8 = 0;
const WRITING: u8 = 1;
const FILLED: u8 = 2;

const PARENT_NOT_READ: u8 = 0;
const PARENT_FOUND: u8 = 1;
const PARENT_SENDER_GONE: u8 = 2;
const PARENT_LOOKUP_FAILED: u8 = 3;

struct Slot {
    state: AtomicU8,
    signal: AtomicI32,
    sender_pid: AtomicI32,
    sender_uid: AtomicU32,
    parent: AtomicU8,
    parent_pid: AtomicI32,
    name_len: AtomicU8,
    name: [AtomicU8; NAME_BYTES],
}

impl Slot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(EMPTY),
            signal: AtomicI32::new(0),
            sender_pid: AtomicI32::new(0),
            sender_uid: AtomicU32::new(0),
            parent: AtomicU8::new(PARENT_NOT_READ),
            parent_pid: AtomicI32::new(0),
            name_len: AtomicU8::new(0),
            name: [const { AtomicU8::new(0) }; NAME_BYTES],
        }
    }

    fn claim(&self) -> bool {
        self.state
            .compare_exchange(EMPTY, WRITING, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    fn store_name(&self, name: &[u8]) {
        let len = name.len().min(NAME_BYTES);
        for (cell, byte) in self.name.iter().zip(&name[..len]) {
            cell.store(*byte, Ordering::Relaxed);
        }
        self.name_len.store(len as u8, Ordering::Relaxed);
    }

    fn take(&self) -> Option<CapturedSignal> {
        if self.state.load(Ordering::Acquire) != FILLED {
            return None;
        }
        let len = usize::from(self.name_len.load(Ordering::Relaxed));
        let name: Vec<u8> = self.name[..len]
            .iter()
            .map(|cell| cell.load(Ordering::Relaxed))
            .collect();
        let parent_pid = self.parent_pid.load(Ordering::Relaxed);
        let captured = CapturedSignal {
            signal: self.signal.load(Ordering::Relaxed),
            sender_pid: self.sender_pid.load(Ordering::Relaxed),
            sender_uid: self.sender_uid.load(Ordering::Relaxed),
            sender_name: (!name.is_empty()).then(|| String::from_utf8_lossy(&name).into_owned()),
            sender_parent: match self.parent.load(Ordering::Relaxed) {
                PARENT_FOUND => ParentAtDelivery::Found(parent_pid),
                PARENT_SENDER_GONE => ParentAtDelivery::SenderGone,
                PARENT_LOOKUP_FAILED => ParentAtDelivery::LookupFailed,
                _ => ParentAtDelivery::NotRead,
            },
        };
        self.state.store(EMPTY, Ordering::Release);
        Some(captured)
    }
}

static RING: [Slot; RING_SLOTS] = [const { Slot::new() }; RING_SLOTS];
static OVERFLOW: AtomicU64 = AtomicU64::new(0);
static WAKE_FAILURES: AtomicU64 = AtomicU64::new(0);
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

/// What the handler learned about the sender's parent while it ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParentAtDelivery {
    NotRead,
    Found(i32),
    SenderGone,
    LookupFailed,
}

/// One handler delivery, as the ring held it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedSignal {
    pub signal: i32,
    pub sender_pid: i32,
    pub sender_uid: u32,
    pub sender_name: Option<String>,
    pub sender_parent: ParentAtDelivery,
}

/// Every record one wake drained, with the counters since the last drain.
#[derive(Debug, Default)]
pub struct Drained {
    pub records: Vec<CapturedSignal>,
    pub overflow: u64,
    pub wake_failures: u64,
}

impl Drained {
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.overflow == 0 && self.wake_failures == 0
    }
}

/// The consumer's end of the self-pipe. One exists per process.
pub struct Watch {
    read_fd: i32,
}

static WATCH: OnceLock<Watch> = OnceLock::new();

/// Install the recording handler for SIGTERM. The handler replaces the
/// default action, so the process ignores SIGTERM from here on.
pub fn install_sigterm() -> io::Result<&'static Watch> {
    if let Some(watch) = WATCH.get() {
        return Ok(watch);
    }
    let (read_fd, write_fd) = nonblocking_pipe()?;
    let watch = WATCH.get_or_init(|| Watch { read_fd });
    if watch.read_fd != read_fd {
        close_fd(read_fd);
        close_fd(write_fd);
        return Ok(watch);
    }
    WAKE_FD.store(write_fd, Ordering::Release);
    // SAFETY: `on_signal` only calls async-signal-safe code (module invariant).
    unsafe { signal_hook_registry::register_sigaction(libc::SIGTERM, on_signal) }?;
    Ok(watch)
}

impl Watch {
    /// Wait up to `timeout` for a wake byte, then drain the pipe and every
    /// filled slot. A timeout still reads the ring, so a record whose wake
    /// byte was lost drains within one `timeout`.
    pub fn wait(&self, timeout: Duration) -> Drained {
        let mut poll_fd = libc::pollfd {
            fd: self.read_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one valid pollfd, owned by this frame.
        unsafe { libc::poll(&mut poll_fd, 1, millis) };
        self.drain()
    }

    /// Drain the pipe fully first, then the ring. A byte written after the
    /// ring read stays in the pipe and wakes the next wait.
    pub fn drain(&self) -> Drained {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: a valid fd and a buffer owned by this frame.
            let n = unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
        Drained {
            records: RING.iter().filter_map(Slot::take).collect(),
            overflow: OVERFLOW.swap(0, Ordering::Relaxed),
            wake_failures: WAKE_FAILURES.swap(0, Ordering::Relaxed),
        }
    }
}

/// Put counters back when no record drained with them, so they ride on
/// the next record instead of vanishing.
pub(crate) fn carry_counts(drained: &Drained) {
    OVERFLOW.fetch_add(drained.overflow, Ordering::Relaxed);
    WAKE_FAILURES.fetch_add(drained.wake_failures, Ordering::Relaxed);
}

/// Replace the handler's wake fd and return the old one. Tests use it to
/// fill the pipe, or to make the wake write fail.
#[doc(hidden)]
pub fn swap_wake_fd(fd: i32) -> i32 {
    WAKE_FD.swap(fd, Ordering::AcqRel)
}

fn nonblocking_pipe() -> io::Result<(i32, i32)> {
    let mut fds = [0i32; 2];
    // SAFETY: `pipe` writes two fds into the array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: fcntl on fds this function just opened.
        let ok = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
                && libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0
        };
        if !ok {
            let err = io::Error::last_os_error();
            fds.into_iter().for_each(close_fd);
            return Err(err);
        }
    }
    Ok((fds[0], fds[1]))
}

fn close_fd(fd: i32) {
    // SAFETY: closing an fd this crate opened and nothing else holds.
    unsafe { libc::close(fd) };
}

fn on_signal(info: &libc::siginfo_t) {
    let saved_errno = errno();
    // SAFETY: SA_SIGINFO delivery fills the sender fields for SIGTERM.
    let (sender_pid, sender_uid) = unsafe { (info.si_pid(), info.si_uid()) };
    match RING.iter().find(|slot| slot.claim()) {
        Some(slot) => {
            slot.signal.store(info.si_signo, Ordering::Relaxed);
            slot.sender_pid.store(sender_pid, Ordering::Relaxed);
            slot.sender_uid.store(sender_uid, Ordering::Relaxed);
            let mut name = [0u8; NAME_BYTES];
            let (parent, parent_pid, name_len) = read_parent(sender_pid, &mut name);
            slot.parent.store(parent, Ordering::Relaxed);
            slot.parent_pid.store(parent_pid, Ordering::Relaxed);
            slot.store_name(&name[..name_len]);
            slot.state.store(FILLED, Ordering::Release);
        }
        None => {
            OVERFLOW.fetch_add(1, Ordering::Relaxed);
        }
    }
    wake();
    set_errno(saved_errno);
}

fn wake() {
    let fd = WAKE_FD.load(Ordering::Acquire);
    let byte = 1u8;
    for attempt in 0..2 {
        // SAFETY: `write` is async-signal-safe; the byte lives on this stack.
        if unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) } == 1 {
            return;
        }
        match errno() {
            libc::EAGAIN => return,
            libc::EINTR if attempt == 0 => continue,
            _ => break,
        }
    }
    WAKE_FAILURES.fetch_add(1, Ordering::Relaxed);
}

#[cfg(target_os = "macos")]
fn errno_location() -> *mut i32 {
    // SAFETY: returns the calling thread's errno cell.
    unsafe { libc::__error() }
}

#[cfg(target_os = "linux")]
fn errno_location() -> *mut i32 {
    // SAFETY: returns the calling thread's errno cell.
    unsafe { libc::__errno_location() }
}

fn errno() -> i32 {
    // SAFETY: the thread's own errno cell is always valid.
    unsafe { *errno_location() }
}

fn set_errno(value: i32) {
    // SAFETY: the thread's own errno cell is always valid.
    unsafe { *errno_location() = value };
}

/// `struct kinfo_proc` from `<sys/sysctl.h>`, which the libc crate does not
/// bind on macOS. Offsets hold on both arm64 and x86_64, which share LP64.
/// `kinfo_layout_matches_this_kernel` checks them against the live kernel.
#[cfg(target_os = "macos")]
pub(crate) mod kinfo {
    pub const SIZE: usize = 648;
    pub const COMM_OFFSET: usize = 243;
    pub const COMM_BYTES: usize = 17;
    pub const PARENT_PID_OFFSET: usize = 560;
}

/// Returns the parent code, the parent pid and the length of the sender's
/// short name written into `name`.
///
/// `sysctl(KERN_PROC_PID)` still answers for a zombie, which
/// `proc_pidinfo` does not. Apple's Libc `gen/FreeBSD/sysctl.c` sends any
/// `CTL_KERN` name but `KERN_EXEC` straight to the `__sysctl` syscall.
#[cfg(target_os = "macos")]
fn read_parent(pid: i32, name: &mut [u8; NAME_BYTES]) -> (u8, i32, usize) {
    if pid <= 0 {
        return (PARENT_LOOKUP_FAILED, 0, 0);
    }
    let mut buf = [0u8; kinfo::SIZE];
    let mut size: libc::size_t = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    // SAFETY: the buffer holds `size` bytes and lives on this stack.
    let status = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            4,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return (PARENT_LOOKUP_FAILED, 0, 0);
    }
    if size == 0 {
        return (PARENT_SENDER_GONE, 0, 0);
    }
    if size != kinfo::SIZE {
        return (PARENT_LOOKUP_FAILED, 0, 0);
    }
    let mut parent = [0u8; 4];
    parent.copy_from_slice(&buf[kinfo::PARENT_PID_OFFSET..kinfo::PARENT_PID_OFFSET + 4]);
    let comm = &buf[kinfo::COMM_OFFSET..kinfo::COMM_OFFSET + kinfo::COMM_BYTES];
    let mut len = 0;
    for (slot, byte) in name.iter_mut().zip(comm) {
        if *byte == 0 {
            break;
        }
        *slot = *byte;
        len += 1;
    }
    (PARENT_FOUND, i32::from_ne_bytes(parent), len)
}

#[cfg(target_os = "linux")]
fn read_parent(pid: i32, name: &mut [u8; NAME_BYTES]) -> (u8, i32, usize) {
    if pid <= 0 {
        return (PARENT_LOOKUP_FAILED, 0, 0);
    }
    let mut path = [0u8; 32];
    proc_stat_path(pid, &mut path);
    // SAFETY: `path` is NUL-terminated and lives on this stack.
    let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return match errno() {
            libc::ENOENT | libc::ESRCH => (PARENT_SENDER_GONE, 0, 0),
            _ => (PARENT_LOOKUP_FAILED, 0, 0),
        };
    }
    let mut buf = [0u8; 512];
    // SAFETY: a valid fd and a buffer owned by this frame.
    let read = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    close_fd(fd);
    if read <= 0 {
        return (PARENT_SENDER_GONE, 0, 0);
    }
    match crate::proc_stat::parse(&buf[..read as usize]) {
        Some(stat) => {
            let len = stat.name.len().min(NAME_BYTES);
            name[..len].copy_from_slice(&stat.name[..len]);
            (PARENT_FOUND, stat.parent_pid, len)
        }
        None => (PARENT_LOOKUP_FAILED, 0, 0),
    }
}

/// Writes `/proc/<pid>/stat` plus a NUL into `out` without allocating.
#[cfg(target_os = "linux")]
fn proc_stat_path(pid: i32, out: &mut [u8; 32]) {
    let mut digits = [0u8; 10];
    let mut n = pid as u32;
    let mut count = 0;
    loop {
        digits[count] = b'0' + (n % 10) as u8;
        count += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let mut len = 0;
    for byte in b"/proc/" {
        out[len] = *byte;
        len += 1;
    }
    for i in (0..count).rev() {
        out[len] = digits[i];
        len += 1;
    }
    for byte in b"/stat\0" {
        out[len] = *byte;
        len += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinfo_layout_matches_this_kernel() {
        let mut name = [0u8; NAME_BYTES];
        let (code, parent, len) = read_parent(std::process::id() as i32, &mut name);
        assert_eq!(code, PARENT_FOUND);
        // SAFETY: getppid has no preconditions.
        assert_eq!(parent, unsafe { libc::getppid() });
        assert!(len > 0);
    }

    #[test]
    fn an_exited_child_not_yet_reaped_still_names_its_parent() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id() as i32;
        let mut name = [0u8; NAME_BYTES];
        let start = std::time::Instant::now();
        let mut found = read_parent(pid, &mut name);
        while start.elapsed() < std::time::Duration::from_secs(2) {
            std::thread::sleep(std::time::Duration::from_millis(20));
            found = read_parent(pid, &mut name);
        }
        child.wait().unwrap();
        assert_eq!(found.0, PARENT_FOUND, "a zombie still resolves");
        assert_eq!(found.1, std::process::id() as i32);
        assert_eq!(&name[..found.2], b"true");
    }
}
