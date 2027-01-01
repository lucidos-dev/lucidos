//! The engine's one pseudo-terminal module (ADRs 0356 and 0820).
//!
//! INVARIANT: Every PTY the engine opens comes from `open`. A thread terminal
//! spawns through `spawn_shell`, the only `pre_exec` spawn in this crate,
//! because a controlling terminal needs `setsid` and `TIOCSCTTY` in the child.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl Size {
    pub const DEFAULT: Size = Size { cols: 80, rows: 24 };

    pub fn clamped(cols: u16, rows: u16) -> Size {
        Size {
            cols: cols.clamp(2, 1000),
            rows: rows.clamp(1, 500),
        }
    }
}

pub struct ShellSpec {
    pub program: PathBuf,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub size: Size,
}

pub struct Shell {
    pub child: std::process::Child,
    pub master: OwnedFd,
}

/// Open a PTY pair sized `size`. Both ends are close-on-exec from the open
/// call, so a concurrent spawn never inherits either end.
pub fn open(size: Size) -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::fs::{open, Mode, OFlags};
    use rustix::pty::{grantpt, unlockpt};

    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let master = open(c"/dev/ptmx", flags, Mode::empty())?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let slave = shell_side(&master)?;
    resize(&slave, size)?;
    Ok((master, slave))
}

pub fn resize(fd: &impl AsFd, size: Size) -> io::Result<()> {
    rustix::termios::tcsetwinsize(
        fd,
        rustix::termios::Winsize {
            ws_col: size.cols,
            ws_row: size.rows,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    Ok(())
}

/// Drop the input that waits in the terminal and that no program has read. It
/// also frees a write to `master` that waits for room.
///
/// INVARIANT: The flush goes through the shell's side, since one through the
/// master frees nothing. That side is open only briefly: held open, it would
/// hide the end of the shell from the reader.
pub fn flush_input(master: &impl AsFd) -> io::Result<()> {
    rustix::termios::tcflush(&shell_side(master)?, rustix::termios::QueueSelector::IFlush)?;
    Ok(())
}

/// How many unread input bytes a program can read from the terminal now. It
/// goes through the shell's side, open only briefly, as [`flush_input`]
/// explains.
pub fn readable_input(master: &impl AsFd) -> io::Result<usize> {
    use rustix::termios::{tcgetattr, LocalModes, SpecialCodeIndex};

    let side = shell_side(master)?;
    let waiting = rustix::io::ioctl_fionread(&side)?;
    let modes = tcgetattr(&side)?;
    Ok(readable(
        usize::try_from(waiting).unwrap_or(usize::MAX),
        modes.local_modes.contains(LocalModes::ICANON),
        modes.special_codes[SpecialCodeIndex::VMIN],
        modes.special_codes[SpecialCodeIndex::VTIME],
    ))
}

/// How many of `waiting` unread bytes a read can take now. Without `ICANON`
/// and with no `VTIME`, it takes none until `VMIN` bytes wait. The kernel's
/// own readiness check says the same, on Linux and macOS alike.
fn readable(waiting: usize, canonical: bool, min: u8, time: u8) -> usize {
    if !canonical && time == 0 && waiting < usize::from(min) {
        0
    } else {
        waiting
    }
}

/// Whether a write to `master` would not wait for room now.
pub fn has_room(master: &impl AsFd) -> bool {
    use std::os::fd::AsRawFd;

    let mut probe = libc::pollfd {
        fd: master.as_fd().as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: poll reads one pollfd that lives on this stack frame, and a
    // zero timeout never blocks.
    let ready = unsafe { libc::poll(&mut probe, 1, 0) };
    ready == 1 && probe.revents & libc::POLLOUT != 0
}

/// What the terminal itself does with a key now, rather than hand it to the
/// program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalKey {
    /// It raises a signal and drops the input no program has read. That is
    /// `VINTR`, and `VQUIT` or `VSUSP` unless `NOFLSH` is set.
    DropsInput,
    /// It acts at once and keeps unread input. That is `VQUIT` or `VSUSP`
    /// under `NOFLSH`, and `VSTART` or `VSTOP` under `IXON`.
    JumpsQueue,
}

/// What the terminal does with `key` now. An unknown answer counts as a plain
/// key.
pub fn terminal_key(master: &impl AsFd, key: u8) -> Option<TerminalKey> {
    use rustix::termios::{tcgetattr, InputModes, LocalModes, SpecialCodeIndex};

    if key == libc::_POSIX_VDISABLE {
        return None;
    }
    let modes = shell_side(master)
        .and_then(|side| Ok(tcgetattr(&side)?))
        .ok()?;
    let is = |index: SpecialCodeIndex| modes.special_codes[index] == key;
    let signals = modes.local_modes.contains(LocalModes::ISIG);
    let signal_drops = if modes.local_modes.contains(LocalModes::NOFLSH) {
        TerminalKey::JumpsQueue
    } else {
        TerminalKey::DropsInput
    };
    if signals && is(SpecialCodeIndex::VINTR) {
        Some(TerminalKey::DropsInput)
    } else if signals && (is(SpecialCodeIndex::VQUIT) || is(SpecialCodeIndex::VSUSP)) {
        Some(signal_drops)
    } else if modes.input_modes.contains(InputModes::IXON)
        && (is(SpecialCodeIndex::VSTART) || is(SpecialCodeIndex::VSTOP))
    {
        Some(TerminalKey::JumpsQueue)
    } else {
        None
    }
}

fn shell_side(master: &impl AsFd) -> io::Result<OwnedFd> {
    use rustix::fs::{open, Mode, OFlags};

    let name = rustix::pty::ptsname(master, Vec::new())?;
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    Ok(open(name.as_c_str(), flags, Mode::empty())?)
}

/// The user's login shell from the account database, never a hardcoded one.
/// An unusable entry falls back as ADR 0326 does.
pub fn login_shell() -> PathBuf {
    account_shell()
        .filter(|path| is_executable(path))
        .unwrap_or_else(|| {
            PathBuf::from(if cfg!(target_os = "macos") {
                "/bin/zsh"
            } else {
                "/bin/sh"
            })
        })
}

fn account_shell() -> Option<PathBuf> {
    // SAFETY: getpwuid returns a pointer into static storage or null. The
    // string is copied before any other passwd call can overwrite it.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_shell.is_null() {
            return None;
        }
        let shell = std::ffi::CStr::from_ptr((*entry).pw_shell);
        use std::os::unix::ffi::OsStrExt;
        let path = PathBuf::from(OsStr::from_bytes(shell.to_bytes()));
        (!path.as_os_str().is_empty()).then_some(path)
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_absolute()
        && std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Spawn `spec.program` as a login shell on a new PTY.
///
/// The child becomes a session leader with the PTY as its controlling
/// terminal. It starts with default signal dispositions and an empty mask,
/// since an ignored SIGHUP would survive exec and defeat the hang-up. It runs
/// at the engine's nice + 5 (ADR 0341).
pub fn spawn_shell(spec: ShellSpec) -> io::Result<Shell> {
    let (master, slave) = open(spec.size)?;
    let name = spec
        .program
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sh".to_owned());
    let nice = below_engine_nice();
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.arg0(format!("-{name}"))
        .env_clear()
        .envs(spec.env)
        .current_dir(&spec.cwd)
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: the closure runs between fork and exec and calls only
    // async-signal-safe functions on plain integers.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut empty: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut empty);
            libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
            for signal in 1..65 {
                if signal != libc::SIGKILL && signal != libc::SIGSTOP {
                    libc::signal(signal, libc::SIG_DFL);
                }
            }
            libc::setpriority(libc::PRIO_PROCESS, 0, nice);
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    Ok(Shell { child, master })
}

fn below_engine_nice() -> libc::c_int {
    const BELOW_ENGINE_NICE: libc::c_int = 5;
    const MAX_NICE: libc::c_int = 19;
    // SAFETY: getpriority reads this process's own priority.
    let engine = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    (engine + BELOW_ENGINE_NICE).min(MAX_NICE)
}

/// Whether the shell itself holds the terminal's foreground. An unknown
/// answer counts as busy, so a suggestion is never typed into a program.
pub fn shell_in_foreground(master: &impl AsFd, shell_pid: u32) -> bool {
    rustix::termios::tcgetpgrp(master)
        .is_ok_and(|group| group.as_raw_nonzero().get() as u32 == shell_pid)
}

/// The process group in the terminal's foreground, when the kernel reports one.
pub fn foreground_group(master: &impl AsFd) -> Option<u32> {
    rustix::termios::tcgetpgrp(master)
        .ok()
        .map(|group| group.as_raw_nonzero().get() as u32)
}

/// Every live process whose session id is `session`, the engine excluded.
pub fn session_members(session: u32) -> Vec<u32> {
    let own = std::process::id();
    all_pids()
        .into_iter()
        .filter(|&pid| pid != own && pid != 0)
        // SAFETY: getsid only reads the kernel's record of `pid`.
        .filter(|&pid| unsafe { libc::getsid(pid as libc::pid_t) } == session as libc::pid_t)
        .collect()
}

/// SIGKILL every process in `session`, including ones forked while it dies.
/// It blocks for up to `FREEZE_BUDGET`, so async code runs it off the runtime.
pub fn kill_session(session: u32) {
    let deadline = Instant::now() + FREEZE_BUDGET;
    freeze_then_kill(
        || Instant::now() < deadline,
        || session_members(session),
        process_state,
        |pid, signal| {
            // SAFETY: the pid still belongs to the shell's own session, which
            // `setsid` made apart from the engine's. The check right before
            // the signal leaves alone a pid reused since the listing.
            unsafe {
                if libc::getsid(pid as libc::pid_t) == session as libc::pid_t {
                    libc::kill(pid as libc::pid_t, signal);
                }
            }
        },
    );
}

const FREEZE_BUDGET: Duration = Duration::from_secs(2);
const SETTLE_POLL: Duration = Duration::from_millis(1);

/// What a process can still do to the session, least first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Proc {
    Dead,
    Stopped,
    Running,
}

/// A signal lands when its target next returns to user mode. A member in
/// `fork` still creates its child after SIGSTOP or SIGKILL is sent. The
/// kernel may not list that child yet. So no listing counts until every
/// member it follows is stopped, or dead once killed.
///
/// A stopped process cannot fork, so freeze every member until a listing
/// taken after all are stopped finds nobody new, then kill the frozen set.
/// The shell's exit can orphan a stopped group, and the kernel then resumes
/// it. So keep listing until every killed member is dead and a listing finds
/// nobody new. When the budget ends, kill the rest, then a last listing.
fn freeze_then_kill(
    mut within_budget: impl FnMut() -> bool,
    mut members: impl FnMut() -> Vec<u32>,
    mut state: impl FnMut(u32) -> Proc,
    mut signal: impl FnMut(u32, libc::c_int),
) {
    let mut seen: Vec<u32> = Vec::new();
    let mut unkilled: Vec<u32> = Vec::new();
    let mut killed: Vec<u32> = Vec::new();
    while within_budget() {
        let settled = unkilled.iter().all(|&pid| state(pid) != Proc::Running)
            && killed.iter().all(|&pid| state(pid) == Proc::Dead);
        let fresh: Vec<u32> = members()
            .into_iter()
            .filter(|pid| !seen.contains(pid))
            .collect();
        if !fresh.is_empty() {
            for &pid in &fresh {
                signal(pid, libc::SIGSTOP);
            }
            seen.extend(&fresh);
            unkilled.extend(fresh);
        } else if !settled {
            std::thread::sleep(SETTLE_POLL);
        } else if unkilled.is_empty() {
            return;
        } else {
            for &pid in &unkilled {
                signal(pid, libc::SIGKILL);
            }
            killed.append(&mut unkilled);
        }
    }
    for &pid in &unkilled {
        signal(pid, libc::SIGKILL);
    }
    for pid in members().into_iter().filter(|pid| !seen.contains(pid)) {
        signal(pid, libc::SIGKILL);
    }
}

/// Send `signal` to a process group.
pub fn signal_group(group: u32, signal: libc::c_int) {
    if group > 1 && group != std::process::id() {
        // SAFETY: a negative pid addresses one process group, which belongs
        // to the shell's session and never contains the engine.
        unsafe { libc::kill(-(group as libc::pid_t), signal) };
    }
}

/// A refused probe still names a live process.
#[cfg(test)]
pub fn is_alive(pid: u32) -> bool {
    // SAFETY: signal 0 probes for existence and delivers nothing.
    pid > 0
        && (unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// When `pid` started, as text that no later process with the same id shares.
/// Linux counts from the boot, so the boot id goes with it.
#[cfg(target_os = "linux")]
pub fn start_mark(pid: u32) -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    Some(format!("{} {}", boot.trim(), stat_start_ticks(&stat)?))
}

#[cfg(target_os = "macos")]
pub fn start_mark(pid: u32) -> Option<String> {
    let info = bsd_info(pid).ok()?;
    Some(format!(
        "{}.{:06}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn start_mark(_pid: u32) -> Option<String> {
    None
}

/// Field 22 of the stat line. The state after the command name is field 3.
#[cfg(any(target_os = "linux", test))]
fn stat_start_ticks(stat: &[u8]) -> Option<u64> {
    let close = stat.iter().rposition(|&byte| byte == b')')?;
    std::str::from_utf8(&stat[close + 1..])
        .ok()?
        .split_ascii_whitespace()
        .nth(22 - 3)?
        .parse()
        .ok()
}

/// A record that vanished means dead. Any other failure to read it means
/// the process may still run.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn gone_or_running(error: &std::io::Error) -> Proc {
    if error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH) {
        Proc::Dead
    } else {
        Proc::Running
    }
}

/// The leader's state alone says nothing of its other threads, so the
/// process counts as the most active of its threads.
#[cfg(target_os = "linux")]
fn process_state(pid: u32) -> Proc {
    match std::fs::read_dir(format!("/proc/{pid}/task")) {
        Ok(threads) => threads
            .map(|thread| match thread {
                Ok(thread) => thread_state(&thread.path().join("stat")),
                Err(e) => gone_or_running(&e),
            })
            .max()
            .unwrap_or(Proc::Dead),
        Err(e) => gone_or_running(&e),
    }
}

#[cfg(target_os = "linux")]
fn thread_state(stat: &Path) -> Proc {
    match std::fs::read(stat) {
        Ok(stat) => stat_state(&stat),
        Err(e) => gone_or_running(&e),
    }
}

/// The command name sits in parentheses. It is raw bytes and may hold
/// spaces or a `)`, so the state is the first field after the last `)`.
#[cfg(any(target_os = "linux", test))]
fn stat_state(stat: &[u8]) -> Proc {
    let state = stat
        .iter()
        .rposition(|&byte| byte == b')')
        .and_then(|close| {
            stat[close + 1..]
                .iter()
                .find(|byte| !byte.is_ascii_whitespace())
        });
    match state {
        Some(b'T' | b't') => Proc::Stopped,
        Some(b'Z' | b'X' | b'x') => Proc::Dead,
        _ => Proc::Running,
    }
}

#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> io::Result<libc::proc_bsdinfo> {
    // SAFETY: proc_pidinfo fills at most `size` bytes of the struct we own.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let written = libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::addr_of_mut!(info).cast(),
            size,
        );
        if written < size {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }
}

#[cfg(target_os = "macos")]
fn process_state(pid: u32) -> Proc {
    let info = match bsd_info(pid) {
        Ok(info) => info,
        Err(e) => return gone_or_running(&e),
    };
    match info.pbi_status {
        libc::SSTOP => Proc::Stopped,
        libc::SZOMB => Proc::Dead,
        _ => Proc::Running,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_state(_pid: u32) -> Proc {
    Proc::Dead
}

#[cfg(target_os = "linux")]
fn all_pids() -> Vec<u32> {
    std::fs::read_dir("/proc")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn all_pids() -> Vec<u32> {
    // SAFETY: the first call sizes the buffer; the second fills it and
    // returns how many pids it wrote.
    unsafe {
        let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if count <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0 as libc::c_int; count as usize + 64];
        let bytes = (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int;
        let written = libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes);
        if written <= 0 {
            return Vec::new();
        }
        pids.truncate(written as usize);
        pids.into_iter()
            .filter(|&pid| pid > 0)
            .map(|pid| pid as u32)
            .collect()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn all_pids() -> Vec<u32> {
    Vec::new()
}

#[cfg(test)]
#[path = "pty_tests.rs"]
mod tests;
