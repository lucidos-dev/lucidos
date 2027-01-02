//! The helper that starts a sandboxed command on Linux and serves its connects.
//!
//! A start runs this same program again under the name [`NAME`]. The library
//! takes over before `main`, so no install can miss the helper or hold one of
//! another version. Three processes follow:
//!
//! - the *front*, which the engine started. It ends as the command ended.
//! - the *supervisor*, which outlives the front while the command left
//!   anything running. It adopts orphans, since the kernel lets it read only
//!   its descendants.
//! - the *command*, which confines itself and then becomes the program.

use std::ffi::{CStr, OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitStatus};

use crate::{landlock, mount_ns, Placement, Policy};

mod filter;
mod placing;
mod proc;
mod sockets;
mod supervisor;
mod wire;

/// The helper's process name. The kernel keeps 15 bytes of one.
pub const NAME: &str = "lucidos-confine";

const CANNOT_START: i32 = 126;
const NOT_FOUND: i32 = 127;
const CANNOT: &str = "Lucidos could not start this command: ";

/// Variables that make the dynamic loader run code before `main`.
const LOADER: &[u8] = b"LD_";
const HELD: &[u8] = b"LUCIDOS_HELD_";

/// The name under which a start must set the variable `name`, when that is not
/// `name` itself. The command gets it back under its own name.
///
/// INVARIANT: The helper starts outside the sandbox, so a caller's loader
/// variable would run code there.
pub fn held_name(name: &OsStr) -> Option<OsString> {
    name.as_bytes()
        .starts_with(LOADER)
        .then(|| OsString::from_vec([HELD, name.as_bytes()].concat()))
}

/// A command that starts `program` under `policy`, by way of the helper.
pub fn command(program: &OsStr, policy: &Policy, placement: Option<&Placement>) -> Command {
    let own_mounts = policy.write_scope.is_some() && crate::guards_metadata();
    let mut cmd = helper();
    cmd.args(wire::encode(policy, placement, own_mounts))
        .arg(program);
    cmd
}

fn helper() -> Command {
    // INVARIANT: The entry below lives in a library, and the linker drops one
    // that nothing names.
    std::hint::black_box(&ENTRY);
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg0(NAME);
    cmd
}

/// Starts a trial that makes one checked connect, and says why it failed.
pub fn probe() -> Result<(), String> {
    let out = helper()
        .args(wire::encode_trial())
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let why = said.lines().find_map(|line| line.strip_prefix(CANNOT));
    Err(why.map_or_else(|| out.status.to_string(), str::to_string))
}

/// Connects to a socket of its own, so the supervisor has one to check.
fn try_out() -> io::Result<()> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener};

    let name = format!("{NAME}-{}", std::process::id());
    let address = SocketAddr::from_abstract_name(name)?;
    let _server = UnixListener::bind_addr(&address)?;
    UnixStream::connect_addr(&address)?;
    Ok(())
}

#[used]
#[link_section = ".init_array"]
static ENTRY: extern "C" fn() = entry;

/// Runs before `main` in every program that holds this library.
extern "C" fn entry() {
    let Some(args) = arguments() else {
        return;
    };
    match wire::decode(&args) {
        Some(request) => front(request),
        None => fail(CANNOT_START, "the start request is not readable"),
    }
}

/// The arguments after [`NAME`], or `None` in any other program.
fn arguments() -> Option<Vec<OsString>> {
    let mut file = std::fs::File::open("/proc/self/cmdline").ok()?;
    let mut line = vec![0; NAME.len() + 1];
    file.read_exact(&mut line).ok()?;
    if line.strip_suffix(&[0]) != Some(NAME.as_bytes()) {
        return None;
    }
    line.clear();
    if file.read_to_end(&mut line).is_err() {
        fail(CANNOT_START, "the start request is not readable");
    }
    line.pop();
    Some(
        line.split(|byte| *byte == 0)
            .map(|arg| OsStr::from_bytes(arg).to_os_string())
            .collect(),
    )
}

fn leave(code: i32) -> ! {
    // SAFETY: ends the process without running the host program's destructors.
    unsafe { libc::_exit(code) }
}

fn fail(code: i32, why: impl std::fmt::Display) -> ! {
    let _ = writeln!(io::stderr(), "{CANNOT}{why}");
    leave(code)
}

fn or_fail<T>(result: io::Result<T>, what: &str) -> T {
    result.unwrap_or_else(|error| fail(CANNOT_START, format_args!("{what}: {error}")))
}

fn check(rc: libc::c_int) -> io::Result<libc::c_int> {
    match rc {
        -1 => Err(io::Error::last_os_error()),
        rc => Ok(rc),
    }
}

/// INVARIANT: This process has one thread, so the child may do anything.
fn fork() -> libc::pid_t {
    // SAFETY: one thread, as above.
    or_fail(check(unsafe { libc::fork() }), "no new process")
}

fn front(request: wire::Request) -> ! {
    // SAFETY: getppid has no preconditions.
    let above = unsafe { libc::getppid() };
    retitle(&request.digest);
    let policy = request.policy.resolved();
    let ruleset = or_fail(landlock::Ruleset::for_policy(&policy), "no sandbox");
    let spares = request.placement.as_ref().and_then(|placement| {
        let spares = placing::Spares::make(placement, &policy)?;
        for path in spares.paths() {
            or_fail(ruleset.open(&path), "no sandbox");
        }
        Some(spares)
    });
    let scope = policy.write_scope.as_deref().filter(|_| request.own_mounts);
    let mounts = or_fail(
        mount_ns::ReadOnlyOutside::for_policy(
            scope,
            &policy.mandatory_read_only,
            &policy.scratch_roots,
        ),
        "cannot protect temporary directories",
    );
    let start = Start {
        above,
        ruleset,
        mounts,
        spares,
        request,
        policy,
        signals: hold_signals(),
    };
    let (mut status, reports) = or_fail(UnixStream::pair(), "no channel");
    if fork() == 0 {
        drop(status);
        supervise(start, reports);
    }
    drop(reports);
    let_go(&[status.as_raw_fd()]);
    let mut raw = [0; 4];
    match status.read_exact(&mut raw) {
        Ok(()) => end_as(ExitStatus::from_raw(i32::from_ne_bytes(raw))),
        // The supervisor was killed, and the kernel killed the command with it.
        Err(_) => end_as(ExitStatus::from_raw(libc::SIGKILL)),
    }
}

/// INVARIANT: The helper answers no signal but SIGKILL. The command is in the
/// front's group and gets each group signal itself, so none is passed on.
/// Answers what was blocked before, which the command starts with.
fn hold_signals() -> libc::sigset_t {
    // SAFETY: both sets are written before they are read.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_SETMASK, &all, &mut before);
        before
    }
}

fn end_as(status: ExitStatus) -> ! {
    let Some(signal) = status.signal() else {
        leave(status.code().unwrap_or(CANNOT_START));
    };
    // The command left its own core file, and this process must not add one.
    let _ = supervisor::stop_dumps(0);
    // SAFETY: plain integers and a set written before it is read.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
        let mut one: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut one);
        libc::sigaddset(&mut one, signal);
        libc::sigprocmask(libc::SIG_UNBLOCK, &one, std::ptr::null_mut());
    }
    leave(128 + signal)
}

struct Start {
    /// The process above the front.
    above: libc::pid_t,
    ruleset: landlock::Ruleset,
    mounts: Option<mount_ns::ReadOnlyOutside>,
    spares: Option<placing::Spares>,
    request: wire::Request,
    policy: Policy,
    signals: libc::sigset_t,
}

fn supervise(start: Start, reports: UnixStream) -> ! {
    // SAFETY: plain integers only.
    let adopts = check(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) });
    or_fail(adopts, "no supervisor");
    let (from_command, to_supervisor) = or_fail(UnixStream::pair(), "no channel");
    // SAFETY: getpid has no preconditions.
    let supervisor = unsafe { libc::getpid() };
    let command = fork();
    if command == 0 {
        drop((from_command, reports));
        start.run(supervisor, to_supervisor);
    }
    drop(to_supervisor);
    // INVARIANT: A signal to the command's group must not reach the supervisor,
    // since a process that left that group still needs it.
    // SAFETY: plain integers only.
    or_fail(check(unsafe { libc::setpgid(0, 0) }), "no supervisor");
    blank(Region::Environment, b"");
    let listener = receive_listener(&from_command);
    drop((from_command, start.ruleset));
    let mut keep = vec![reports.as_raw_fd()];
    keep.extend(listener.as_ref().map(OwnedFd::as_raw_fd));
    keep.extend(start.spares.iter().flat_map(placing::Spares::descriptors));
    let_go(&keep);
    let policy = std::sync::Arc::new(start.policy);
    let supervisor = match listener {
        Some(listener) => {
            let judge = sockets::Judge::new(policy.clone(), start.request.digest);
            let placer = start
                .spares
                .map(|spares| placing::Placer::new(spares, policy));
            Some(supervisor::Supervisor::new(listener, judge, placer))
        }
        None => {
            if let Some(spares) = &start.spares {
                spares.remove();
            }
            None
        }
    };
    serve(command, reports, supervisor)
}

/// Runs until no process is left to serve.
fn serve(
    command: libc::pid_t,
    mut reports: UnixStream,
    supervisor: Option<std::sync::Arc<supervisor::Supervisor>>,
) -> ! {
    let children = or_fail(child_signals(), "no supervisor");
    let mut command = Some(command);
    let watch = |fd: RawFd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut watched = [
        watch(children.as_raw_fd()),
        watch(reports.as_raw_fd()),
        watch(supervisor.as_ref().map_or(-1, |s| s.listener().as_raw_fd())),
    ];
    loop {
        // SAFETY: the array and its length match.
        unsafe { libc::poll(watched.as_mut_ptr(), watched.len() as libc::nfds_t, -1) };
        if watched[2].revents & libc::POLLIN != 0 {
            if let Some(supervisor) = &supervisor {
                supervisor.serve_one();
            }
        } else if watched[2].revents != 0 {
            watched[2].fd = -1;
        }
        if watched[1].revents != 0 {
            // The front is gone. It ends first only when it was killed.
            watched[1].fd = -1;
            if let Some(command) = command {
                // SAFETY: a child not yet reaped, so the number is still its own.
                unsafe { libc::kill(command, libc::SIGKILL) };
            }
        }
        if watched[0].revents != 0 {
            let mut seen = [0u8; 128];
            // SAFETY: the buffer and its length match.
            unsafe { libc::read(children.as_raw_fd(), seen.as_mut_ptr().cast(), seen.len()) };
            reap(&mut command, &mut reports, supervisor.as_deref());
        }
    }
}

fn reap(
    command: &mut Option<libc::pid_t>,
    reports: &mut UnixStream,
    supervisor: Option<&supervisor::Supervisor>,
) {
    loop {
        let mut status = 0;
        // SAFETY: `status` outlives the call.
        match unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) } {
            0 => return,
            -1 => {
                supervisor.inspect(|supervisor| supervisor.end());
                leave(0)
            }
            pid if Some(pid) == *command => {
                *command = None;
                let _ = reports.write_all(&status.to_ne_bytes());
            }
            _ => {}
        }
    }
}

fn child_signals() -> io::Result<OwnedFd> {
    // SAFETY: `one` is written before it is read, and the result is checked.
    unsafe {
        let mut one: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut one);
        libc::sigaddset(&mut one, libc::SIGCHLD);
        let raw = check(libc::signalfd(
            -1,
            &one,
            libc::SFD_CLOEXEC | libc::SFD_NONBLOCK,
        ))?;
        Ok(OwnedFd::from_raw_fd(raw))
    }
}

impl Start {
    fn run(mut self, supervisor: libc::pid_t, to_supervisor: UnixStream) -> ! {
        if let Err(error) = self.confine(supervisor, to_supervisor) {
            fail(CANNOT_START, format_args!("no sandbox: {error}"));
        }
        if self.request.trial {
            or_fail(
                try_out(),
                "Lucidos may not check the connections of its child processes. A container \
                 profile without pidfd_getfd, or kernel.yama.ptrace_scope above 1, causes this",
            );
            leave(0);
        }
        for (name, value) in std::env::vars_os() {
            if let Some(own) = name.as_bytes().strip_prefix(HELD) {
                std::env::remove_var(&name);
                std::env::set_var(OsStr::from_bytes(own), value);
            }
        }
        // SAFETY: a set that `hold_signals` filled.
        unsafe { libc::sigprocmask(libc::SIG_SETMASK, &self.signals, std::ptr::null_mut()) };
        let program = &self.request.program;
        let error = Command::new(program).args(&self.request.args).exec();
        let code = match error.kind() {
            io::ErrorKind::NotFound => NOT_FOUND,
            _ => CANNOT_START,
        };
        fail(code, format_args!("{}: {error}", program.to_string_lossy()))
    }

    fn confine(&mut self, supervisor: libc::pid_t, to_supervisor: UnixStream) -> io::Result<()> {
        if let Some(mounts) = &mut self.mounts {
            mounts.enter()?;
        }
        // SAFETY: plain integers only.
        check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) })?;
        // SAFETY: getppid has no preconditions.
        if unsafe { libc::getppid() } != supervisor {
            return Err(io::Error::other("its supervisor is gone"));
        }
        self.ruleset.restrict_self()?;
        let needs = filter::Needs {
            places_folders: self.spares.is_some(),
            closes_socketcall_sends: proc::listens_on(&self.policy.refused_ports),
        };
        match filter::enter(needs)? {
            Some(listener) => send_listener(&to_supervisor, &listener),
            // INVARIANT: Another program may hold the kernel's one listener. Only
            // an outer helper of ours checks the connects of this command.
            None if proc::line_from(self.above)
                .any(|pid| proc::name(pid).as_deref() == Some(NAME)) =>
            {
                Ok(())
            }
            None => Err(io::Error::other(
                "another program on this machine already supervises its system calls",
            )),
        }
    }
}

/// Closes every descriptor but `keep`, and the caller's folder with them.
fn let_go(keep: &[RawFd]) {
    let open: Vec<RawFd> = std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    // SAFETY: nothing here uses a descriptor outside `keep` again. The standard
    // three are replaced, so no later one takes their numbers.
    unsafe {
        let nothing = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        // INVARIANT: `nothing` can reuse the number of the listing's own
        // descriptor, so the list may name it.
        for fd in open {
            if fd > 2 && fd != nothing && !keep.contains(&fd) {
                libc::close(fd);
            }
        }
        for fd in 0..3 {
            libc::dup2(nothing, fd);
        }
        libc::close(nothing);
        libc::chdir(c"/".as_ptr());
    }
}

const ONE_DESCRIPTOR: u32 = std::mem::size_of::<RawFd>() as u32;

/// Room for one passed descriptor, aligned as the kernel wants it.
type Control = [u64; 4];

fn with_message<T>(
    control: &mut Control,
    act: impl FnOnce(&mut libc::msghdr) -> io::Result<T>,
) -> io::Result<T> {
    let mut byte = [0u8];
    let mut body = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: `msghdr` is a plain C struct for which zero is valid.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut body;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    // SAFETY: a size computation.
    message.msg_controllen = unsafe { libc::CMSG_SPACE(ONE_DESCRIPTOR) } as _;
    act(&mut message)
}

fn send_listener(channel: &UnixStream, listener: &OwnedFd) -> io::Result<()> {
    with_message(&mut [0; 4], |message| {
        // SAFETY: `message` has room for one header and one descriptor.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(ONE_DESCRIPTOR) as _;
            libc::CMSG_DATA(header)
                .cast::<RawFd>()
                .write_unaligned(listener.as_raw_fd());
            match libc::sendmsg(channel.as_raw_fd(), message, 0) {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            }
        }
    })
}

/// `None` when the command sent none and closed the channel.
fn receive_listener(channel: &UnixStream) -> Option<OwnedFd> {
    with_message(&mut [0; 4], |message| {
        // SAFETY: the kernel fills `message` within the sizes it holds, and a
        // received descriptor is ours.
        unsafe {
            if libc::recvmsg(channel.as_raw_fd(), message, libc::MSG_CMSG_CLOEXEC) != 1 {
                return Ok(None);
            }
            let header = libc::CMSG_FIRSTHDR(message);
            if header.is_null() || (*header).cmsg_type != libc::SCM_RIGHTS {
                return Ok(None);
            }
            let raw = libc::CMSG_DATA(header).cast::<RawFd>().read_unaligned();
            Ok(Some(OwnedFd::from_raw_fd(raw)))
        }
    })
    .ok()
    .flatten()
}

enum Region {
    Arguments,
    Environment,
}

/// Overwrites what `/proc` shows of this process with `text` and then zeros.
fn blank(region: Region, text: &[u8]) {
    let (from, to) = match region {
        Region::Arguments => (48, 49),
        Region::Environment => (50, 51),
    };
    let Some(stat) = proc::Stat::read("self") else {
        return;
    };
    let (Some(from), Some(to)) = (stat.field::<usize>(from), stat.field::<usize>(to)) else {
        return;
    };
    if from == 0 || to <= from {
        return;
    }
    // SAFETY: the kernel put this region on our stack at start, and nothing here
    // reads an argument or a variable from it again.
    let region = unsafe { std::slice::from_raw_parts_mut(from as *mut u8, to - from) };
    region.fill(0);
    let kept = text.len().min(region.len().saturating_sub(1));
    region[..kept].copy_from_slice(&text[..kept]);
}

/// Shows the helper's name and policy digest in place of a long command line,
/// which would also answer a search for the command itself.
fn retitle(digest: &str) {
    blank(Region::Arguments, format!("{NAME}\0{digest}").as_bytes());
    let mut name = NAME.as_bytes().to_vec();
    name.push(0);
    if let Ok(name) = CStr::from_bytes_with_nul(&name) {
        // SAFETY: a NUL-terminated name that outlives the call.
        unsafe { libc::prctl(libc::PR_SET_NAME, name.as_ptr(), 0, 0, 0) };
    }
}
