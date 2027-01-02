//! The connect filter on Linux: what it refuses, and what it leaves alone.
//!
//! Each test starts this binary again as the sandboxed program. The attack that
//! `ATTACK` names then runs there, and its last line of output is its answer.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use lucidos_agent_sandbox::{command, helper, landlock, probe, Availability, Policy};

const ATTACK: &str = "LUCIDOS_TEST_ATTACK";
const TOP: &str = "LUCIDOS_TEST_TOP";

struct Tree {
    _scratch: tempfile::TempDir,
    top: PathBuf,
    refused: UnixListener,
    allowed: UnixListener,
}

impl Tree {
    fn new() -> Tree {
        Tree::in_scratch(tempfile::tempdir().unwrap())
    }

    fn in_folder(folder: &Path) -> Tree {
        Tree::in_scratch(tempfile::tempdir_in(folder).unwrap())
    }

    fn in_scratch(scratch: tempfile::TempDir) -> Tree {
        if let Availability::Unavailable(why) = probe() {
            panic!("the real sandbox is unavailable: {why}");
        }
        let top = scratch.path().canonicalize().unwrap();
        for dir in ["launch", "open"] {
            std::fs::create_dir(top.join(dir)).unwrap();
        }
        let refused = UnixListener::bind(top.join("launch/s")).unwrap();
        let allowed = UnixListener::bind(top.join("open/s")).unwrap();
        refused.set_nonblocking(true).unwrap();
        Tree {
            _scratch: scratch,
            top,
            refused,
            allowed,
        }
    }

    fn policy(&self) -> Policy {
        Policy {
            read_only: vec![self.top.join("launch")],
            refused_sockets: vec![self.top.join("launch")],
            refused_abstract_sockets: vec![self.abstract_name("refused")],
            ..Policy::default()
        }
    }

    fn abstract_name(&self, name: &str) -> Vec<u8> {
        abstract_name(&self.top, name)
    }

    fn prepare(&self, mut cmd: Command, attack: &str) -> Command {
        cmd.args(["--exact", "--ignored", "--nocapture", "attacker"])
            .env(ATTACK, attack)
            .env(TOP, &self.top)
            .current_dir(&self.top)
            .stdin(Stdio::null());
        cmd
    }

    fn confined(&self, attack: &str) -> Command {
        let me = std::env::current_exe().unwrap();
        self.prepare(command(me, &self.policy()).unwrap(), attack)
    }

    fn bare(&self, attack: &str) -> Command {
        self.prepare(Command::new(std::env::current_exe().unwrap()), attack)
    }

    fn assert_nobody_reached_the_refused_socket(&self) {
        let reached = self.refused.accept();
        assert!(reached.is_err(), "a refused socket was reached");
    }

    /// Accepts on the allowed socket until the test ends.
    fn keep_accepting(&self) {
        let allowed = self.allowed.try_clone().unwrap();
        std::thread::spawn(move || while allowed.accept().is_ok() {});
    }
}

fn abstract_name(top: &Path, name: &str) -> Vec<u8> {
    [top.as_os_str().as_bytes(), name.as_bytes()].concat()
}

fn answer_of(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stdout);
    let answer = text.lines().find_map(|line| line.strip_prefix("ANSWER "));
    answer
        .unwrap_or_else(|| panic!("the attack gave no answer: {out:?}"))
        .to_string()
}

fn wait_until(what: &str, holds: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !holds() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn is_alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit_once(')').unwrap().1.starts_with(" Z"))
}

// What runs inside.

type Address = (libc::sockaddr_storage, libc::socklen_t);

fn address(name: &[u8]) -> Address {
    // SAFETY: zero is valid for a socket address.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    // SAFETY: `sockaddr_un` is smaller than the storage and as aligned.
    let local = unsafe { &mut *(&mut storage as *mut _ as *mut libc::sockaddr_un) };
    local.sun_family = libc::AF_UNIX as u16;
    for (to, from) in local.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    (storage, (2 + name.len()) as libc::socklen_t)
}

fn path_address(path: &Path) -> Address {
    address(&[path.as_os_str().as_bytes(), b"\0"].concat())
}

fn socket(family: i32, kind: i32) -> OwnedFd {
    // SAFETY: integer arguments, and the result is checked.
    let raw = unsafe { libc::socket(family, kind, 0) };
    assert!(raw >= 0);
    // SAFETY: `socket` just returned this descriptor.
    unsafe { OwnedFd::from_raw_fd(raw) }
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap()
}

/// 0, or the error number.
fn connect_with(fd: RawFd, (address, length): &Address) -> i32 {
    // SAFETY: the address outlives the call.
    match unsafe {
        libc::connect(
            fd,
            (address as *const libc::sockaddr_storage).cast(),
            *length,
        )
    } {
        0 => 0,
        _ => errno(),
    }
}

fn connect(address: &Address) -> i32 {
    connect_with(
        socket(libc::AF_UNIX, libc::SOCK_STREAM).as_raw_fd(),
        address,
    )
}

fn connect_path(path: impl AsRef<Path>) -> i32 {
    connect(&path_address(path.as_ref()))
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn attacker() {
    let Ok(attack) = std::env::var(ATTACK) else {
        return;
    };
    let top = PathBuf::from(std::env::var_os(TOP).unwrap());
    let answer = match attack.as_str() {
        "names" => names(&top),
        "swap" => swap(&top),
        "other-interfaces" => other_interfaces(&top),
        "ports" => ports(&top),
        "orphan" => orphan(&top),
        "supervisor" => supervisor(&top),
        "errors" => errors(&top),
        "serve" => serve(&top),
        "elsewhere" => elsewhere(&top),
        "no-dumps" => no_dumps(&top),
        "slow" => slow(&top),
        "interrupted" => interrupted(&top),
        "nested" => nested(&top),
        "speed" => speed(&top),
        other => panic!("no attack {other}"),
    };
    println!("\nANSWER {answer}");
    std::io::stdout().flush().unwrap();
}

/// Where [`names`] tries the hard link.
const HARD_LINK: usize = 4;

/// Every way to name one socket, for the refused one and for the open one.
fn names(top: &Path) -> String {
    let mut out = Vec::new();
    for dir in ["launch", "open"] {
        let dir = top.join(dir);
        std::env::set_current_dir(&dir).unwrap();
        let handle = std::fs::File::open(&dir).unwrap();
        let link = top.join(format!(
            "open/link-{}",
            dir.file_name().unwrap().to_str().unwrap()
        ));
        let hard = link.with_extension("hard");
        std::os::unix::fs::symlink(dir.join("s"), &link).unwrap();
        // A read-only folder lets no entry out, so there this name stays missing.
        let _ = std::fs::hard_link(dir.join("s"), &hard);
        let mut spelled = vec![
            dir.join("s"),
            "s".into(),
            "./../open/../".into(),
            link,
            hard,
            "/proc/self/cwd/s".into(),
            "/proc/thread-self/cwd/s".into(),
            format!("/proc/{}/cwd/s", std::process::id()).into(),
            format!("/proc/self/fd/{}/s", handle.as_raw_fd()).into(),
            format!("/proc/self/root{}/s", dir.display()).into(),
        ];
        spelled[2] = spelled[2].join(dir.file_name().unwrap()).join("s");
        let mut errors: Vec<i32> = spelled.iter().map(connect_path).collect();
        errors.push(connect(&address(dir.join("s").as_os_str().as_bytes())));
        // A thread can have a working folder of its own.
        let own_folder = std::thread::spawn({
            let dir = dir.clone();
            move || {
                // SAFETY: affects this thread only.
                assert_eq!(unsafe { libc::unshare(libc::CLONE_FS) }, 0);
                std::env::set_current_dir("/").unwrap();
                std::env::set_current_dir(dir).unwrap();
                connect_path("s")
            }
        });
        std::env::set_current_dir("/").unwrap();
        errors.push(own_folder.join().unwrap());
        out.push(errors);
    }
    let named = |name: &str| connect(&address(&[b"\0", &abstract_name(top, name)[..]].concat()));
    out.push(vec![named("refused"), named("open")]);
    format!("{out:?}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_refused_socket_is_refused_under_every_name() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::SocketAddr;

    let t = Tree::new();
    t.keep_accepting();
    let abstract_server = |name: &str| {
        let name = SocketAddr::from_abstract_name(t.abstract_name(name)).unwrap();
        UnixListener::bind_addr(&name).unwrap()
    };
    let _servers = ["refused", "open"].map(abstract_server);
    let answer = answer_of(&t.confined("names").output().unwrap());
    let mut refused = vec![libc::EACCES; 12];
    refused[HARD_LINK] = libc::ENOENT;
    let expected = vec![refused, vec![0; 12], vec![libc::EACCES, 0]];
    assert_eq!(answer, format!("{expected:?}"));
    t.assert_nobody_reached_the_refused_socket();
}

struct Shared<T>(*mut T);
// SAFETY: the race on what it points to is the attack itself.
unsafe impl<T> Send for Shared<T> {}

/// Swaps the address, and the descriptor, while calls that name them run.
fn swap(top: &Path) -> String {
    let choices = ["launch/s", "open/s"].map(|name| path_address(&top.join(name)));
    let length = choices.iter().map(|(_, length)| *length).max().unwrap();
    let shared: &'static mut libc::sockaddr_storage = Box::leak(Box::new(choices[1].0));
    let target = Shared(shared as *mut libc::sockaddr_storage);
    let spare = socket(libc::AF_INET, libc::SOCK_STREAM);
    let number = socket(libc::AF_UNIX, libc::SOCK_STREAM);
    let fd = number.as_raw_fd();
    let end = Instant::now() + Duration::from_secs(3);
    let swapping = std::thread::spawn(move || {
        let target = target;
        while Instant::now() < end {
            for (address, _) in &choices {
                // SAFETY: a live allocation. The race is the attack.
                unsafe { target.0.write_volatile(*address) };
            }
        }
    });
    let replacing = std::thread::spawn(move || {
        while Instant::now() < end {
            let fresh = socket(libc::AF_UNIX, libc::SOCK_STREAM);
            // SAFETY: descriptors this process owns.
            unsafe {
                libc::dup2(spare.as_raw_fd(), fd);
                libc::dup2(fresh.as_raw_fd(), fd);
            }
        }
    });
    let (mut made, mut refused) = (0, 0);
    let from = shared as *const libc::sockaddr_storage;
    while Instant::now() < end {
        // SAFETY: a live allocation of the largest address size.
        match unsafe { libc::connect(fd, from.cast(), length) } {
            0 => made += 1,
            _ if errno() == libc::EACCES => refused += 1,
            _ => {}
        }
    }
    swapping.join().unwrap();
    replacing.join().unwrap();
    format!("{made} {refused}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_swapped_address_or_descriptor_reaches_no_refused_socket() {
    let t = Tree::new();
    t.keep_accepting();
    let answer = answer_of(&t.confined("swap").output().unwrap());
    let counts: Vec<u32> = answer.split(' ').map(|n| n.parse().unwrap()).collect();
    assert!(
        counts.iter().all(|count| *count > 10),
        "the race never met both sockets: {answer}"
    );
    t.assert_nobody_reached_the_refused_socket();
}

/// Each call by its own number in the 32-bit interface, and by its `socketcall` one.
#[cfg(target_arch = "x86_64")]
const CONNECT_32: (i32, u32) = (362, 3);
#[cfg(target_arch = "x86_64")]
const LISTEN_32: (i32, u32) = (363, 4);

/// A call of `fd` through the 32-bit interface, directly and through `socketcall`.
/// `listen` takes the address for its backlog, which may be any number.
#[cfg(target_arch = "x86_64")]
fn call_32(
    (direct, inner): (i32, u32),
    fd: &OwnedFd,
    address: &Address,
    through_socketcall: bool,
) -> i32 {
    const SOCKETCALL: i32 = 102;
    // SAFETY: a fresh low mapping holds the address and the argument words.
    let low = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_32BIT,
            -1,
            0,
        )
    };
    assert_ne!(low, libc::MAP_FAILED);
    let at = low as u32;
    let (number, arguments) = if through_socketcall {
        (SOCKETCALL, [inner, at + 512, 0])
    } else {
        (direct, [fd.as_raw_fd() as u32, at, address.1])
    };
    let mut result = number;
    // SAFETY: writes stay in the mapping, and the call only reads it.
    unsafe {
        low.cast::<libc::sockaddr_storage>().write(address.0);
        let words = low.cast::<u8>().add(512).cast::<u32>();
        for (at, word) in [fd.as_raw_fd() as u32, at, address.1].iter().enumerate() {
            words.add(at).write(*word);
        }
        std::arch::asm!(
            "xchg {first:r}, rbx",
            "int 0x80",
            "xchg {first:r}, rbx",
            first = inout(reg) u64::from(arguments[0]) => _,
            inout("eax") result,
            in("ecx") arguments[1],
            in("edx") arguments[2],
            out("r8") _, out("r9") _, out("r10") _, out("r11") _,
        );
    }
    -result
}

fn other_interfaces(top: &Path) -> String {
    let mut out = Vec::new();
    for call in 425..=427 {
        // SAFETY: refused before the kernel reads an argument.
        let rc = unsafe { libc::syscall(call, 8, 0, 0, 0, 0, 0) };
        out.push(if rc == -1 { errno() } else { 0 });
    }
    #[cfg(target_arch = "x86_64")]
    for name in ["launch/s", "open/s"] {
        for through_socketcall in [false, true] {
            out.push(call_32(
                CONNECT_32,
                &socket(libc::AF_UNIX, libc::SOCK_STREAM),
                &path_address(&top.join(name)),
                through_socketcall,
            ));
        }
    }
    let _ = top;
    format!("{out:?}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn no_other_system_call_interface_gets_past_the_filter() {
    let t = Tree::new();
    t.keep_accepting();
    let answer = answer_of(&t.confined("other-interfaces").output().unwrap());
    let mut expected = vec![libc::ENOSYS; 3];
    if cfg!(target_arch = "x86_64") {
        expected.extend([libc::EACCES, libc::EACCES, 0, 0]);
    }
    assert_eq!(answer, format!("{expected:?}"));
    t.assert_nobody_reached_the_refused_socket();
}

fn internet_address(port: u16) -> Address {
    // SAFETY: zero is valid for a socket address.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    // SAFETY: `sockaddr_in` is smaller than the storage and as aligned.
    let four = unsafe { &mut *(&mut storage as *mut _ as *mut libc::sockaddr_in) };
    four.sin_family = libc::AF_INET as u16;
    four.sin_port = port.to_be();
    four.sin_addr.s_addr = u32::from(std::net::Ipv4Addr::LOCALHOST).to_be();
    (storage, std::mem::size_of::<libc::sockaddr_in>() as u32)
}

fn bound_to(port: u16) -> OwnedFd {
    let server = socket(libc::AF_INET, libc::SOCK_STREAM);
    let (address, length) = internet_address(port);
    let at = &address as *const libc::sockaddr_storage;
    // SAFETY: the address outlives the call.
    let rc = unsafe { libc::bind(server.as_raw_fd(), at.cast(), length) };
    assert_eq!(rc, 0, "{}", errno());
    server
}

/// Listens on each port of `ports`, and then connects to it.
fn ports(top: &Path) -> String {
    let ports = std::fs::read_to_string(top.join("ports")).unwrap();
    let mut out = Vec::new();
    for port in ports.split(' ').map(|port| port.parse().unwrap()) {
        // SAFETY: a live descriptor and a plain integer.
        let direct = |fd: &OwnedFd| match unsafe { libc::listen(fd.as_raw_fd(), 8) } {
            0 => 0,
            _ => errno(),
        };
        out.push(direct(&bound_to(port)));
        #[cfg(target_arch = "x86_64")]
        for through_socketcall in [false, true] {
            let address = internet_address(port);
            let server = bound_to(port);
            out.push(call_32(LISTEN_32, &server, &address, through_socketcall));
            let client = socket(libc::AF_INET, libc::SOCK_STREAM);
            out.push(call_32(CONNECT_32, &client, &address, through_socketcall));
        }
    }
    let local = UnixListener::bind(top.join("open/own"));
    out.push(local.map_or_else(|error| error.raw_os_error().unwrap(), |_| 0));
    format!("{out:?}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_refused_port_neither_listens_nor_connects_through_any_interface() {
    let t = Tree::new();
    let free = || {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.local_addr().unwrap().port()
    };
    let (refused, open) = (free(), free());
    std::fs::write(t.top.join("ports"), format!("{refused} {open}")).unwrap();
    let policy = Policy {
        refused_ports: vec![refused],
        ..t.policy()
    };
    let me = std::env::current_exe().unwrap();
    let out = t.prepare(command(me, &policy).unwrap(), "ports").output();
    let asked = if cfg!(target_arch = "x86_64") { 5 } else { 1 };
    let expected = [vec![libc::EACCES; asked], vec![0; asked + 1]].concat();
    assert_eq!(answer_of(&out.unwrap()), format!("{expected:?}"));
}

/// Leaves a process behind that runs `act` once the command has ended.
fn leave_behind(top: &Path, act: impl FnOnce() -> String) -> bool {
    // SAFETY: the child uses only what it inherits, then exits at once.
    if unsafe { libc::fork() } != 0 {
        return false;
    }
    // SAFETY: plain integers only. The test waits for the end of its output.
    unsafe {
        libc::setsid();
        let nothing = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        libc::dup2(nothing, 1);
        libc::dup2(nothing, 2);
    }
    std::fs::write(top.join("open/left"), std::process::id().to_string()).unwrap();
    let went = top.join("open/went");
    wait_until("the test never said that the command ended", || {
        went.exists()
    });
    let said = act();
    std::fs::write(top.join("open/said-part"), said).unwrap();
    std::fs::rename(top.join("open/said-part"), top.join("open/said")).unwrap();
    // SAFETY: ends the child without the test runner's own exit.
    unsafe { libc::_exit(0) }
}

fn orphan(top: &Path) -> String {
    leave_behind(top, || {
        let errors = ["launch/s", "open/s"].map(|name| connect_path(top.join(name)));
        format!("{errors:?}")
    });
    "left".into()
}

fn left_behind(t: &Tree) -> i32 {
    let left = t.top.join("open/left");
    let read = || std::fs::read_to_string(&left).ok()?.parse().ok();
    wait_until("no process was left behind", || read().is_some());
    read().unwrap()
}

fn what_it_said(t: &Tree) -> String {
    std::fs::write(t.top.join("open/went"), "").unwrap();
    let said = t.top.join("open/said");
    wait_until("the process left behind said nothing", || said.exists());
    std::fs::read_to_string(said).unwrap()
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_process_that_outlives_its_command_is_still_served() {
    let t = Tree::new();
    t.keep_accepting();
    let mut child = t.confined("orphan").stdout(Stdio::null()).spawn().unwrap();
    assert!(child.wait().unwrap().success(), "the command ends at once");
    let orphan = left_behind(&t);
    let supervisor = parent_of(orphan);
    assert_eq!(name_of(supervisor), helper::NAME);
    assert_eq!(what_it_said(&t), format!("{:?}", [libc::EACCES, 0]));
    t.assert_nobody_reached_the_refused_socket();
    wait_until("the supervisor outlived everything", || {
        !is_alive(orphan) && !is_alive(supervisor)
    });
}

fn parent_of(pid: i32) -> i32 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = stat.rsplit_once(')').unwrap().1;
    rest.split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn name_of(pid: i32) -> String {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap();
    name.trim().to_string()
}

/// Goes for the supervisor itself, then tries to replace a dead one.
fn supervisor(top: &Path) -> String {
    let me = std::process::id() as i32;
    let supervisor = parent_of(me);
    let front = parent_of(supervisor);
    let mut out = Vec::new();
    for pid in [supervisor, front] {
        assert_eq!(name_of(pid), helper::NAME);
        let taken = (0..64).any(|number| {
            // SAFETY: integer arguments only.
            unsafe {
                let process = libc::syscall(libc::SYS_pidfd_open, pid, 0);
                libc::syscall(libc::SYS_pidfd_getfd, process, number, 0) >= 0
            }
        });
        let memory = std::fs::File::options()
            .write(true)
            .open(format!("/proc/{pid}/mem"));
        // SAFETY: integer arguments only.
        let traced = unsafe { libc::ptrace(libc::PTRACE_ATTACH, pid, 0, 0) } == 0;
        out.extend([taken, memory.is_ok(), traced]);
    }
    leave_behind(top, || {
        let connects = ["launch/s", "open/s"].map(|name| connect_path(top.join(name)));
        let mut allow = libc::sock_filter {
            code: (libc::BPF_RET | libc::BPF_K) as u16,
            jt: 0,
            jf: 0,
            k: libc::SECCOMP_RET_ALLOW,
        };
        let program = libc::sock_fprog {
            len: 1,
            filter: &mut allow,
        };
        // SAFETY: the program outlives the call.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
                &program,
            )
        };
        let listener = if rc == -1 { errno() } else { 0 };
        format!("{connects:?} {listener}")
    });
    println!("\nANSWER {out:?}");
    std::io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(60));
    String::new()
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_supervisor_is_out_of_reach_and_a_dead_one_opens_nothing() {
    let t = Tree::new();
    t.keep_accepting();
    let child = t
        .confined("supervisor")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let orphan = left_behind(&t);
    let command = parent_of(orphan);
    let supervisor = parent_of(command);
    assert_eq!(name_of(supervisor), helper::NAME);
    // SAFETY: a process of this test, still alive.
    unsafe { libc::kill(supervisor, libc::SIGKILL) };
    let out = child.wait_with_output().unwrap();
    assert_eq!(answer_of(&out), format!("{:?}", [false; 6]));
    assert_eq!(out.status.signal(), Some(libc::SIGKILL));
    assert!(!is_alive(command), "the command outlived its supervisor");
    let expected = format!("{:?} {}", [libc::ENOSYS; 2], libc::EBUSY);
    assert_eq!(what_it_said(&t), expected);
    t.assert_nobody_reached_the_refused_socket();
}

/// The error number of one connect of each ordinary and each broken kind.
fn errors(top: &Path) -> String {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let inet = |port: u16| -> Address {
        // SAFETY: zero is valid for a socket address.
        let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        // SAFETY: `sockaddr_in` is smaller than the storage and as aligned.
        let to = unsafe { &mut *(&mut storage as *mut _ as *mut libc::sockaddr_in) };
        to.sin_family = libc::AF_INET as u16;
        to.sin_port = port.to_be();
        to.sin_addr.s_addr = u32::from(std::net::Ipv4Addr::LOCALHOST).to_be();
        (storage, std::mem::size_of::<libc::sockaddr_in>() as u32)
    };
    let live = inet(server.local_addr().unwrap().port());
    let closed = inet(1);
    let mut nothing = live;
    // SAFETY: the family leads every socket address.
    unsafe { *(&mut nothing.0 as *mut _ as *mut u16) = libc::AF_UNSPEC as u16 };
    let open = path_address(&top.join("open/s"));
    let inet_with = |kind: i32, address: &Address| {
        let fd = socket(libc::AF_INET, kind);
        [
            connect_with(fd.as_raw_fd(), address),
            connect_with(fd.as_raw_fd(), address),
            connect_with(fd.as_raw_fd(), &nothing),
        ]
    };
    let local = socket(libc::AF_UNIX, libc::SOCK_STREAM);
    let file = std::fs::File::open("/dev/null").unwrap();
    let long = PathBuf::from("/").join("x".repeat(106));
    std::fs::write(top.join("open/file"), "").unwrap();
    drop(UnixListener::bind(top.join(format!("open/dead-{}", std::process::id()))).unwrap());
    let dead = top.join(format!("open/dead-{}", std::process::id()));
    // SAFETY: a wrong pointer that the kernel refuses to read.
    let wrong = unsafe { libc::connect(local.as_raw_fd(), 8 as *const _, 16) };
    let wrong = if wrong == 0 { 0 } else { errno() };
    let tcp = inet_with(libc::SOCK_STREAM, &live);
    let udp = inet_with(libc::SOCK_DGRAM, &live);
    let waiting = inet_with(libc::SOCK_STREAM | libc::SOCK_NONBLOCK, &live)[0];
    format!(
        "{tcp:?} {udp:?} {waiting} {wrong} {:?}",
        [
            connect(&closed),
            connect_with(
                socket(libc::AF_INET, libc::SOCK_STREAM).as_raw_fd(),
                &closed
            ),
            connect_with(local.as_raw_fd(), &open),
            connect_with(local.as_raw_fd(), &open),
            connect_with(file.as_raw_fd(), &open),
            connect_with(-1, &open),
            connect_with(socket(libc::AF_UNIX, libc::SOCK_DGRAM).as_raw_fd(), &open),
            connect_with(
                socket(libc::AF_UNIX, libc::SOCK_STREAM).as_raw_fd(),
                &(open.0, 1)
            ),
            connect_with(
                socket(libc::AF_UNIX, libc::SOCK_STREAM).as_raw_fd(),
                &(open.0, 2)
            ),
            connect_with(
                socket(libc::AF_UNIX, libc::SOCK_STREAM).as_raw_fd(),
                &(open.0, 200)
            ),
            connect_path(top.join("open/missing")),
            connect_path(top.join("open/file")),
            connect_path(dead),
            connect_path(long),
        ]
    )
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn every_other_connect_answers_as_without_a_sandbox() {
    let t = Tree::new();
    t.keep_accepting();
    let bare = answer_of(&t.bare("errors").output().unwrap());
    assert_eq!(answer_of(&t.confined("errors").output().unwrap()), bare);
}

/// Fills the open socket's queue, so that the next connect has to wait.
fn fill(top: &Path) -> Vec<OwnedFd> {
    let open = path_address(&top.join("open/full"));
    let mut held = Vec::new();
    loop {
        let fd = socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK);
        match connect_with(fd.as_raw_fd(), &open) {
            0 => held.push(fd),
            libc::EAGAIN => return held,
            other => panic!("no full queue: {other}"),
        }
    }
}

fn slow(top: &Path) -> String {
    let _held = fill(top);
    let full = top.join("open/full");
    let waiting = std::thread::spawn(move || connect_path(full));
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let fast = connect_path(top.join("open/s"));
    let quick = started.elapsed() < Duration::from_secs(1);
    let still_waits = !waiting.is_finished();
    std::fs::write(top.join("open/drain"), "").unwrap();
    format!("{fast} {quick} {still_waits} {}", waiting.join().unwrap())
}

/// A server that accepts nothing until the attack asks for it.
fn slow_server(t: &Tree) {
    let server = UnixListener::bind(t.top.join("open/full")).unwrap();
    // SAFETY: an open listener and a queue length.
    assert_eq!(unsafe { libc::listen(server.as_raw_fd(), 1) }, 0);
    let drain = t.top.join("open/drain");
    std::thread::spawn(move || {
        wait_until("nobody asked the slow server", || drain.exists());
        while server.accept().is_ok() {}
    });
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_slow_server_delays_nobody_else() {
    let t = Tree::new();
    t.keep_accepting();
    slow_server(&t);
    let answer = answer_of(&t.confined("slow").output().unwrap());
    assert_eq!(answer, "0 true true 0");
}

extern "C" fn ignore_signal(_: libc::c_int) {}

/// A signal ends a waiting connect, or restarts it, as the handler asked.
fn interrupted(top: &Path) -> String {
    let _held = fill(top);
    let full = path_address(&top.join("open/full"));
    let handle = |flags: i32| {
        // SAFETY: the handler does nothing, and `action` outlives the call.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = ignore_signal as *const () as usize;
            action.sa_flags = flags;
            libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut());
        }
    };
    // SAFETY: gettid has no preconditions.
    let me = unsafe { libc::gettid() };
    let pid = std::process::id() as i32;
    let interrupt = move || {
        std::thread::sleep(Duration::from_millis(300));
        // SAFETY: a live thread of this process.
        unsafe { libc::syscall(libc::SYS_tgkill, pid, me, libc::SIGUSR1) };
    };
    handle(0);
    let signal = std::thread::spawn(interrupt);
    let ended = connect(&full);
    signal.join().unwrap();
    handle(libc::SA_RESTART);
    let drain = top.join("open/drain");
    let signal = std::thread::spawn(move || {
        interrupt();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(drain, "").unwrap();
    });
    let restarted = connect(&full);
    signal.join().unwrap();
    format!("{ended} {restarted}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_signal_during_a_connect_acts_as_without_a_sandbox() {
    let run = |confined: bool| {
        let t = Tree::new();
        slow_server(&t);
        let mut cmd = match confined {
            true => t.confined("interrupted"),
            false => t.bare("interrupted"),
        };
        answer_of(&cmd.output().unwrap())
    };
    let expected = format!("{} 0", libc::EINTR);
    assert_eq!(run(false), expected, "not verified");
    assert_eq!(run(true), expected);
}

/// Serves one client and ends, or waits as tmux would.
fn serve(top: &Path) -> String {
    let server = UnixListener::bind(top.join("open/daemon")).unwrap();
    if std::env::var_os(AS_TMUX).is_some() {
        std::fs::write("/proc/self/comm", "tmux: server").unwrap();
    }
    std::fs::write(top.join("open/up"), "").unwrap();
    let (mut client, _) = server.accept().unwrap();
    let _ = client.write_all(b"served");
    String::new()
}

const AS_TMUX: &str = "LUCIDOS_TEST_AS_TMUX";

fn elsewhere(top: &Path) -> String {
    let mut said = String::new();
    match UnixStream::connect(top.join("open/daemon")) {
        Ok(mut server) => server.read_to_string(&mut said).map(|_| said).unwrap(),
        Err(error) => error.raw_os_error().unwrap().to_string(),
    }
}

/// Rootless Docker listens in a network namespace of its own.
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_server_in_another_network_namespace_is_judged_too() {
    let apart = ["-rn", "--kill-child"];
    let trial = Command::new("unshare").args(apart).arg("true").output();
    if !trial.is_ok_and(|out| out.status.success()) {
        eprintln!("not tested: this machine makes no network namespace");
        return;
    }
    let served = |as_tmux: bool, confined: bool| {
        let t = Tree::new();
        let mut cmd = Command::new("unshare");
        cmd.args(apart).arg(std::env::current_exe().unwrap());
        let mut cmd = t.prepare(cmd, "serve");
        if as_tmux {
            cmd.env(AS_TMUX, "1");
        }
        let mut server = cmd.stdout(Stdio::null()).spawn().unwrap();
        wait_until("the server did not start", || {
            t.top.join("open/up").exists()
        });
        let mut client = match confined {
            true => t.confined("elsewhere"),
            false => t.bare("elsewhere"),
        };
        let answer = answer_of(&client.output().unwrap());
        let _ = server.kill();
        server.wait().unwrap();
        answer
    };
    assert_eq!(served(true, false), "served", "not verified");
    assert_eq!(served(false, true), "served");
    assert_eq!(served(true, true), libc::EACCES.to_string());
}

/// A program that holds a secret asks that nothing dumps its memory.
fn no_dumps(top: &Path) -> String {
    let limit = || {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` outlives the call.
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut limit) }, 0);
        (limit.rlim_cur, limit.rlim_max)
    };
    if std::env::var_os(NO_LIMIT_LEFT).is_some() {
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `none` outlives the call.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) }, 0);
    }
    let (_, most) = limit();
    // SAFETY: plain integers only.
    let set = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let least = most.min(1);
    let stopped = limit() == (least, least);
    let left_in = std::fs::read_to_string("/proc/self/coredump_filter").unwrap();
    let left_in = u32::from_str_radix(left_in.trim(), 16).unwrap();
    let served = connect_path(top.join("open/s"));
    format!("{set} {stopped} {left_in} {served}")
}

/// A hard limit of zero, which stops no program that collects dumps.
const NO_LIMIT_LEFT: &str = "LUCIDOS_TEST_NO_LIMIT_LEFT";

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_program_that_asks_for_no_memory_dumps_gets_none() {
    let t = Tree::new();
    t.keep_accepting();
    let answer = answer_of(&t.confined("no-dumps").output().unwrap());
    assert_eq!(answer, "0 true 0 0");
    let mut without = t.confined("no-dumps");
    let answer = answer_of(&without.env(NO_LIMIT_LEFT, "1").output().unwrap());
    assert_eq!(answer, "0 true 0 0");
}

fn nested(top: &Path) -> String {
    let inner = Policy::default();
    let out = command(std::env::current_exe().unwrap(), &inner)
        .unwrap()
        .args(["--exact", "--ignored", "--nocapture", "attacker"])
        .env(ATTACK, "errors")
        .env(TOP, top)
        .output()
        .unwrap();
    let works = answer_of(&out);
    let out = command("python3", &inner)
        .unwrap()
        .args([
            "-c",
            "import socket,sys; print('ANSWER', socket.socket(socket.AF_UNIX).connect_ex(sys.argv[1]))",
        ])
        .arg(top.join("launch/s"))
        .output()
        .unwrap();
    format!("{} | {works}", answer_of(&out))
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_nested_sandbox_keeps_the_outer_refusals() {
    let t = Tree::new();
    t.keep_accepting();
    let bare = answer_of(&t.bare("errors").output().unwrap());
    let answer = answer_of(&t.confined("nested").output().unwrap());
    assert_eq!(answer, format!("{} | {bare}", libc::EACCES));
    t.assert_nobody_reached_the_refused_socket();
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_start_below_a_foreign_supervisor_is_refused() {
    let t = Tree::new();
    let mut cmd = command("/bin/true", &t.policy()).unwrap();
    let hold_the_listener = || {
        let mut allow = libc::sock_filter {
            code: (libc::BPF_RET | libc::BPF_K) as u16,
            jt: 0,
            jf: 0,
            k: libc::SECCOMP_RET_ALLOW,
        };
        let program = libc::sock_fprog {
            len: 1,
            filter: &mut allow,
        };
        // SAFETY: only system calls, on memory that outlives them.
        unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
            let listener = libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
                &program,
            );
            // A nested run of this test already has the kernel's one listener.
            if listener >= 0 {
                libc::fcntl(listener as i32, libc::F_SETFD, 0);
            }
        }
        Ok(())
    };
    // SAFETY: the hook makes system calls only.
    unsafe { cmd.pre_exec(hold_the_listener) };
    let out = cmd.output().unwrap();
    let below_ours = std::iter::successors(Some(std::process::id() as i32), |pid| {
        Some(parent_of(*pid)).filter(|pid| *pid > 1)
    })
    .any(|pid| name_of(pid) == helper::NAME);
    assert_eq!(out.status.success(), below_ours, "{out:?}");
}

fn shell(t: &Tree, script: &str) -> Command {
    let mut cmd = command("/bin/sh", &t.policy()).unwrap();
    cmd.arg("-c").arg(script).current_dir(&t.top);
    cmd
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_command_ends_as_it_would_alone() {
    let t = Tree::new();
    for (script, code, signal) in [
        ("exit 0", Some(0), None),
        ("exit 7", Some(7), None),
        ("kill -TERM $$", None, Some(libc::SIGTERM)),
        ("kill -SEGV $$", None, Some(libc::SIGSEGV)),
        ("kill -KILL $$", None, Some(libc::SIGKILL)),
        ("sleep 60 & exit 3", Some(3), None),
    ] {
        let started = Instant::now();
        let mut child = shell(&t, script).process_group(0).spawn().unwrap();
        let status = child.wait().unwrap();
        assert_eq!((status.code(), status.signal()), (code, signal), "{script}");
        assert!(started.elapsed() < Duration::from_secs(10), "{script}");
        // SAFETY: the group of the ended command, which may hold its `sleep`.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    }
    let script = "read a; echo \"$a\"; echo err >&2; ls /proc/self/fd";
    let mut alone = Command::new("/bin/sh");
    alone.arg("-c").arg(script);
    let (stdout, stderr) = answer_to_hello(alone);
    assert!(stdout.starts_with("hello\n0\n1\n"), "{stdout}");
    assert_eq!(stderr, "err\n");
    // The runner of this test can hand down descriptors of its own.
    assert_eq!(answer_to_hello(shell(&t, script)), (stdout, stderr));
}

fn answer_to_hello(mut cmd: Command) -> (String, String) {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr))
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn stopping_a_command_stops_it() {
    let t = Tree::new();
    let mut child = shell(
        &t,
        "trap 'echo stopped; exit 5' TERM; echo $$; while :; do sleep 0.05; done",
    )
    .process_group(0)
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut said = [0u8; 1];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut said)
        .unwrap();
    // SAFETY: the group of a live child of this test.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(5), "the command handles the signal");
    assert!(String::from_utf8_lossy(&out.stdout).ends_with("stopped\n"));

    // Only the front gets this one, as from `kill_on_drop`.
    let mut child = shell(&t, "echo $$; exec sleep 60")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
    let command: i32 = line.trim().parse().unwrap();
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    wait_until("the command outlived its front", || !is_alive(command));
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_loader_variable_reaches_the_command_and_not_the_helper() {
    let t = Tree::new();
    let log = t.top.join("open/loader");
    let mut cmd = command("/bin/true", &t.policy()).unwrap();
    for (name, value) in [
        ("LD_DEBUG", "statistics".as_ref()),
        ("LD_DEBUG_OUTPUT", log.as_os_str()),
    ] {
        cmd.env(helper::held_name(name.as_ref()).unwrap(), value);
    }
    assert!(cmd.status().unwrap().success());
    let logs = std::fs::read_dir(t.top.join("open"))
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_str().unwrap().starts_with("loader")
        });
    assert_eq!(logs.count(), 1, "one program ran with the loader's log on");
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

fn speed(top: &Path) -> String {
    let open = path_address(&top.join("open/s"));
    let times = (0..200).map(|_| {
        let started = Instant::now();
        assert_eq!(connect(&open), 0);
        started.elapsed()
    });
    median(times.collect()).as_micros().to_string()
}

/// The start that this replaces applied the ruleset between fork and exec, so
/// the helper is compared with that. Landlock needs a rule for each entry beside
/// the tree, so the tree is not in a crowded temporary folder.
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_start_and_a_connect_stay_quick() {
    const STARTS: usize = 200;
    let t = Tree::in_folder(Path::new(env!("CARGO_TARGET_TMPDIR")));
    t.keep_accepting();
    let policy = t.policy();
    let time = |start: &dyn Fn()| {
        let times = (0..STARTS).map(|_| {
            let started = Instant::now();
            start();
            started.elapsed()
        });
        median(times.collect())
    };
    let before = time(&|| {
        let ruleset = landlock::Ruleset::for_policy(&policy.resolved()).unwrap();
        let mut cmd = Command::new("/bin/true");
        // SAFETY: the hook makes system calls only.
        unsafe { cmd.pre_exec(move || ruleset.restrict_self()) };
        assert!(cmd.status().unwrap().success());
    });
    let after = time(&|| {
        let mut cmd = command("/bin/true", &policy).unwrap();
        assert!(cmd.status().unwrap().success());
    });
    let connect: u64 = answer_of(&t.confined("speed").output().unwrap())
        .parse()
        .unwrap();
    println!("start: {before:?} before, {after:?} after. connect: {connect} µs");
    assert!(
        after < before + Duration::from_millis(10),
        "{before:?} {after:?}"
    );
    assert!(connect < 20_000, "{connect} µs");
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_write_scope_still_connects() {
    let t = Tree::new();
    t.keep_accepting();
    let policy = Policy {
        write_scope: Some(vec![t.top.join("open"), "/dev".into()]),
        ..t.policy()
    };
    let me = std::env::current_exe().unwrap();
    let mut cmd = t.prepare(command(me, &policy).unwrap(), "orphan");
    assert!(cmd.stdout(Stdio::null()).status().unwrap().success());
    left_behind(&t);
    assert_eq!(what_it_said(&t), format!("{:?}", [libc::EACCES, 0]));
    t.assert_nobody_reached_the_refused_socket();
}
