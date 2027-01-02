//! Which local sockets a sandboxed process may connect to.

use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::fs::Metadata;
use std::io;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use super::{proc, NAME};
use crate::{beneath, docker, Policy};

/// Parts of the names of programs whose server opens a shell for whoever
/// connects. A packager can add to a name, as in `.tmux-wrapped`.
const MULTIPLEXERS: [&str; 5] = ["tmux", "screen", "zellij", "dtach", "abduco"];

pub struct Judge {
    policy: Arc<Policy>,
    digest: String,
    uid: u32,
    /// Listeners that no outside multiplexer holds. An entry on disk belongs to
    /// one listener for life, and the kernel numbers each listener anew.
    cleared: Mutex<HashSet<u32>>,
}

type EntryId = (u64, u64);

fn id_of(path: &Path) -> Option<EntryId> {
    let entry = std::fs::metadata(path).ok()?;
    Some((entry.dev(), entry.ino()))
}

impl Judge {
    /// `policy` is a resolved one.
    pub fn new(policy: Arc<Policy>, digest: String) -> Judge {
        Judge {
            policy,
            digest,
            // SAFETY: getuid has no preconditions.
            uid: unsafe { libc::getuid() },
            cleared: Mutex::default(),
        }
    }

    pub fn refuses_abstract(&self, name: &[u8]) -> bool {
        self.policy
            .refused_abstract_sockets
            .iter()
            .any(|refused| refused == name)
    }

    pub fn refuses_port(&self, port: u16) -> bool {
        self.policy.refused_ports.contains(&port)
    }

    pub fn refuses_listening_on(&self, port: u16) -> bool {
        self.refuses_port(port) || self.policy.reserved_ports.contains(&port)
    }

    /// Whether `address` is a refused port of this machine.
    pub fn refuses_address(&self, address: SocketAddr) -> bool {
        self.refuses_port(address.port()) && docker::is_own(address)
    }

    /// Whether a socket of the type `kind` may connect to `entry`, a handle to
    /// one entry on disk. The error is the caller's.
    ///
    /// INVARIANT: The entry decides, not the name the caller used for it.
    pub fn check(&self, handle: &OwnedFd, kind: i32) -> Result<(), i32> {
        let lost = |error: io::Error| error.raw_os_error().unwrap_or(libc::EACCES);
        let held = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
        let entry = std::fs::metadata(&held).map_err(lost)?;
        let id = (entry.dev(), entry.ino());
        let is_one_of = |paths: &[PathBuf]| paths.iter().any(|path| id_of(path) == Some(id));
        if is_one_of(&self.policy.connectable_sockets) {
            return Ok(());
        }
        let real = std::fs::read_link(&held).map_err(lost)?;
        if self.policy.path_is_hidden(&real)
            || self.refuses_name(&real)
            || is_one_of(&self.policy.refused_sockets)
            || is_one_of(&self.policy.refused_entries)
        {
            return Err(libc::EACCES);
        }
        self.check_server(handle, &real, &entry, kind)
    }

    fn refuses_name(&self, name: &Path) -> bool {
        let below = |refused: &PathBuf| beneath(name, refused);
        self.policy.refused_sockets.iter().any(below)
            || self.policy.refused_entries.iter().any(|one| one == name)
    }

    /// Refuses a multiplexer's server that runs outside this sandbox.
    ///
    /// INVARIANT: The kernel names the listener. A moved or linked socket keeps
    /// its entry, and only its first path is on record.
    fn check_server(
        &self,
        handle: &OwnedFd,
        real: &Path,
        entry: &Metadata,
        kind: i32,
    ) -> Result<(), i32> {
        let bound = sockets_on(entry.ino()).ok();
        if let Some(bound) = bound.as_ref().filter(|_| kind != libc::SOCK_DGRAM) {
            // INVARIANT: The kernel lists the sockets of this network namespace only. A new
            // socket gets a new entry, so nothing here can still take this one.
            let Some(first) = bound.first() else {
                is_served(handle)?;
                return self.check_elsewhere(entry.uid());
            };
            // INVARIANT: A moved socket keeps the name that its server gave it.
            let names = bound.iter().map(|socket| &socket.name);
            if names.into_iter().any(|name| self.refuses_name(name)) {
                return Err(libc::EACCES);
            }
            // INVARIANT: The server can start to listen right after this look, so the
            // kernel is not asked again.
            if !bound.iter().any(|socket| socket.listens) {
                let same_kind = i32::from(first.kind) == kind;
                return Err(if same_kind {
                    libc::ECONNREFUSED
                } else {
                    libc::EPROTOTYPE
                });
            }
        }
        let listeners = bound.map(|bound| {
            let listening = bound.into_iter().filter(|socket| socket.listens);
            listening.map(|socket| socket.number).collect::<Vec<u32>>()
        });
        if let Some(listeners) = &listeners {
            let cleared = self.cleared();
            if listeners.iter().all(|listener| cleared.contains(listener)) {
                return Ok(());
            }
        }
        let outside: Vec<i32> = proc::all()
            .filter(|pid| is_multiplexer(*pid) && !self.is_ours(*pid))
            .collect();
        let serves = |pid: &i32| match (&listeners, open_sockets(*pid)) {
            (Some(listeners), Some(open)) => listeners.iter().any(|one| open.contains(one)),
            (Some(_), None) => self.is_a_default_place(real),
            (None, _) => true,
        };
        if outside.iter().any(serves) {
            return Err(libc::EACCES);
        }
        self.cleared().extend(listeners.into_iter().flatten());
        Ok(())
    }

    /// Refuses the socket that `owner` made in another network namespace while a
    /// multiplexer of that user runs in one.
    ///
    /// INVARIANT: No connection is made to learn who serves it. A server that takes
    /// one client would then have none left for the caller.
    fn check_elsewhere(&self, owner: u32) -> Result<(), i32> {
        let may_serve = |pid: i32| {
            is_multiplexer(pid)
                && proc::runs_as(pid, owner)
                && !shares_our_network(pid)
                && !self.is_ours(pid)
        };
        match proc::all().any(may_serve) {
            true => Err(libc::EACCES),
            false => Ok(()),
        }
    }

    fn cleared(&self) -> MutexGuard<'_, HashSet<u32>> {
        self.cleared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `pid` runs below a helper with this same policy. A server under
    /// another policy could do what this one forbids.
    fn is_ours(&self, pid: i32) -> bool {
        proc::line_from(pid).any(|above| {
            proc::name(above).as_deref() == Some(NAME)
                && std::fs::read(proc::path(above, "cmdline")).is_ok_and(|line| {
                    line.split(|byte| *byte == 0).nth(1) == Some(self.digest.as_bytes())
                })
        })
    }

    /// For a server this process may not look into, as under an outer sandbox.
    fn is_a_default_place(&self, real: &Path) -> bool {
        let tmux = format!("tmux-{}", self.uid);
        real.components().any(|part| {
            let part = part.as_os_str().as_bytes();
            part == tmux.as_bytes() || part == b"screen" || part == b".screen"
        })
    }
}

fn is_multiplexer(pid: i32) -> bool {
    proc::name(pid).is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        MULTIPLEXERS.iter().any(|program| name.contains(program))
    })
}

fn open_sockets(pid: i32) -> Option<HashSet<u32>> {
    let open = std::fs::read_dir(proc::path(pid, "fd")).ok()?;
    Some(
        open.filter_map(|entry| {
            let target = std::fs::read_link(entry.ok()?.path()).ok()?;
            let target = target.to_str()?.strip_prefix("socket:[")?;
            target.strip_suffix(']')?.parse().ok()
        })
        .collect(),
    )
}

fn shares_our_network(pid: i32) -> bool {
    let ours = std::fs::read_link("/proc/self/ns/net").ok();
    ours.is_some() && ours == std::fs::read_link(proc::path(pid, "ns/net")).ok()
}

/// The address of exactly the entry behind `entry`.
pub fn address_of(entry: &OwnedFd) -> Vec<u8> {
    let mut address = (libc::AF_UNIX as u16).to_ne_bytes().to_vec();
    address.extend(format!("/proc/self/fd/{}\0", entry.as_raw_fd()).bytes());
    address
}

/// Fails with the caller's error where no socket in any network namespace is bound
/// to `entry` for connections.
///
/// INVARIANT: No server takes this for a client. The kernel first finds the socket,
/// and then refuses one of another type. A datagram server is not told of a connect.
fn is_served(entry: &OwnedFd) -> Result<(), i32> {
    let flags = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
    // SAFETY: integer arguments only; the result is checked.
    let raw = unsafe { libc::socket(libc::AF_UNIX, flags, 0) };
    let number = |error: io::Error| error.raw_os_error().unwrap_or(libc::EACCES);
    let probe = owned(raw.into()).map_err(number)?;
    let address = address_of(entry);
    let length = address.len() as libc::socklen_t;
    // SAFETY: an open descriptor, and a buffer of the length passed.
    let rc = unsafe { libc::connect(probe.as_raw_fd(), address.as_ptr().cast(), length) };
    match number(io::Error::last_os_error()) {
        error if rc != 0 && error != libc::EPROTOTYPE => Err(error),
        _ => Ok(()),
    }
}

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const LISTENING: u8 = 10;
/// Bound or not, and neither listening nor connected.
const IDLE: u8 = 7;
const SHOW_NAME: u32 = 1;
const SHOW_ENTRY: u32 = 2;
const BOUND_NAME: u16 = 0;
const ENTRY: u16 = 1;

#[repr(C)]
struct DiagRequest {
    header: libc::nlmsghdr,
    family: u8,
    protocol: u8,
    pad: u16,
    states: u32,
    inode: u32,
    show: u32,
    cookie: [u32; 2],
}

/// Sizes of the kernel's `nlmsghdr` and `unix_diag_msg`.
const HEADER: usize = 16;
const MESSAGE: usize = 16;

/// A socket bound to an entry on disk.
struct Bound {
    /// The kernel's own number for the socket.
    number: u32,
    /// The path as its server spelled it.
    name: PathBuf,
    kind: u8,
    listens: bool,
}

/// The unconnected sockets bound to the entry with inode `entry`. The kernel
/// answers with the low half of `entry` only.
fn sockets_on(entry: u64) -> io::Result<Vec<Bound>> {
    // SAFETY: integer arguments only; the result is checked.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `socket` just returned this descriptor to us.
    let kernel = unsafe { OwnedFd::from_raw_fd(raw) };
    let request = DiagRequest {
        header: libc::nlmsghdr {
            nlmsg_len: std::mem::size_of::<DiagRequest>() as u32,
            nlmsg_type: SOCK_DIAG_BY_FAMILY,
            nlmsg_flags: (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16,
            nlmsg_seq: 1,
            nlmsg_pid: 0,
        },
        family: libc::AF_UNIX as u8,
        protocol: 0,
        pad: 0,
        states: 1 << LISTENING | 1 << IDLE,
        inode: 0,
        show: SHOW_NAME | SHOW_ENTRY,
        cookie: [0; 2],
    };
    // SAFETY: `request` outlives the call and its size is passed.
    let sent = unsafe {
        libc::send(
            kernel.as_raw_fd(),
            (&request as *const DiagRequest).cast(),
            std::mem::size_of::<DiagRequest>(),
            0,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        // SAFETY: the buffer and its length match.
        let got = unsafe {
            libc::recv(
                kernel.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        if got <= 0 {
            return Err(io::Error::last_os_error());
        }
        if read_answers(&buffer[..got as usize], entry as u32, &mut found)? {
            return Ok(found);
        }
    }
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// Collects the sockets on `entry` from one datagram. `true` after the last.
fn read_answers(mut bytes: &[u8], entry: u32, found: &mut Vec<Bound>) -> io::Result<bool> {
    let cut = || io::Error::other("the kernel's socket list is cut short");
    while !bytes.is_empty() {
        let length = word(bytes, 0).ok_or_else(cut)? as usize;
        let message = bytes.get(..length).filter(|m| m.len() >= HEADER);
        let message = message.ok_or_else(cut)?;
        match i32::from(half(message, 4).ok_or_else(cut)?) {
            libc::NLMSG_DONE => return Ok(true),
            libc::NLMSG_ERROR => return Err(io::Error::other("the kernel lists no sockets")),
            _ => {}
        }
        let number = word(message, HEADER + 4).ok_or_else(cut)?;
        let [_, socket_kind, state, ..] = message[HEADER..] else {
            return Err(cut());
        };
        let mut attributes = message.get(HEADER + MESSAGE..).unwrap_or_default();
        let (mut name, mut is_on_entry) = (PathBuf::new(), false);
        while let (Some(length), Some(kind)) = (half(attributes, 0), half(attributes, 2)) {
            match kind {
                ENTRY => is_on_entry = word(attributes, 4) == Some(entry),
                BOUND_NAME => {
                    let text = attributes.get(4..length.into()).unwrap_or_default();
                    let text = text.split(|byte| *byte == 0).next().unwrap_or_default();
                    name = OsStr::from_bytes(text).into();
                }
                _ => {}
            }
            let next = usize::from(length).max(4).next_multiple_of(4);
            attributes = attributes.get(next..).unwrap_or_default();
        }
        if is_on_entry {
            found.push(Bound {
                number,
                name,
                kind: socket_kind,
                listens: state == LISTENING,
            });
        }
        bytes = bytes.get(length.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(false)
}

/// Opens what `name` means to the thread `tid`, as a handle that only names it.
pub fn open_as(tid: i32, name: &[u8]) -> io::Result<OwnedFd> {
    let name = own_proc(tid, name);
    if !name.starts_with(b"/") {
        let mut path = format!("/proc/{tid}/cwd/").into_bytes();
        path.extend_from_slice(&name);
        return open(&path);
    }
    if shares_our_view(tid) {
        return open(&name);
    }
    let root = proc::path(tid, "root");
    open_in(&open(root.as_os_str().as_bytes())?, &name)
}

/// Opens the folder that `name` means to the thread `tid`, seen from its
/// descriptor `base` or from its working folder.
///
/// INVARIANT: The answer is wrong for a thread that [`shares_our_view`] refuses.
pub fn open_folder(tid: i32, base: Option<i32>, name: &[u8]) -> Option<OwnedFd> {
    let mut path = own_proc(tid, name);
    if !path.starts_with(b"/") {
        let from = base.map_or("cwd".to_string(), |base| format!("fd/{base}"));
        path = [format!("/proc/{tid}/{from}/").as_bytes(), &path].concat();
    }
    open(&path).ok()
}

/// Whether `tid` has the mounts and the root folder that this process has.
pub fn shares_our_view(tid: i32) -> bool {
    ["ns/mnt", "root"].into_iter().all(|entry| {
        let ours = std::fs::read_link(format!("/proc/self/{entry}")).ok();
        ours.is_some() && ours == std::fs::read_link(proc::path(tid, entry)).ok()
    })
}

/// `/proc/self` means the caller, and this process reads it for the caller.
fn own_proc(tid: i32, name: &[u8]) -> Vec<u8> {
    for own in ["/proc/self/", "/proc/thread-self/"] {
        if let Some(rest) = name.strip_prefix(own.as_bytes()) {
            let mut path = format!("/proc/{tid}/").into_bytes();
            path.extend_from_slice(rest);
            return path;
        }
    }
    name.to_vec()
}

fn open(path: &[u8]) -> io::Result<OwnedFd> {
    let path = CString::new(path)?;
    // SAFETY: a NUL-terminated path; the result is checked.
    let raw = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    owned(raw.into())
}

fn open_in(root: &OwnedFd, path: &[u8]) -> io::Result<OwnedFd> {
    let path = CString::new(path)?;
    // SAFETY: `open_how` is a plain C struct for which zero is valid.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_IN_ROOT;
    // SAFETY: an open root, a NUL-terminated path, and `how` with its own size.
    let raw = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &how as *const libc::open_how,
            std::mem::size_of::<libc::open_how>(),
        )
    };
    owned(raw)
}

fn owned(raw: libc::c_long) -> io::Result<OwnedFd> {
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel just returned this descriptor to us.
    Ok(unsafe { OwnedFd::from_raw_fd(raw as i32) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        (dir, top)
    }

    fn refuses(policy: Policy, path: &Path) -> bool {
        let judge = Judge::new(Arc::new(policy.resolved()), "digest".into());
        let me = std::process::id() as i32;
        let socket = open_as(me, path.as_os_str().as_bytes()).unwrap();
        judge.check(&socket, libc::SOCK_STREAM) == Err(libc::EACCES)
    }

    #[test]
    fn the_kernel_names_the_listener_of_a_moved_socket() {
        let (_dir, top) = scratch();
        let _server = UnixListener::bind(top.join("s")).unwrap();
        let _other = UnixListener::bind(top.join("other")).unwrap();
        std::fs::rename(top.join("s"), top.join("moved")).unwrap();
        let inode = std::fs::metadata(top.join("moved")).unwrap().ino();
        let bound = sockets_on(inode).unwrap();
        assert_eq!(bound.len(), 1);
        assert!(bound[0].listens);
        assert_eq!(bound[0].name, top.join("s"));
        let mine = open_sockets(std::process::id() as i32).unwrap();
        assert!(mine.contains(&bound[0].number));
    }

    #[test]
    fn a_socket_is_judged_by_its_entry() {
        let (_dir, top) = scratch();
        for dir in ["hidden", "launch", "open"] {
            std::fs::create_dir(top.join(dir)).unwrap();
        }
        let socket = |name: &str| UnixListener::bind(top.join(name)).unwrap();
        let _servers = ["hidden/db", "hidden/near", "launch/bus", "open/own"].map(socket);
        std::fs::hard_link(top.join("launch/bus"), top.join("open/linked")).unwrap();
        std::os::unix::fs::symlink(top.join("hidden/near"), top.join("open/link")).unwrap();
        let policy = Policy {
            hidden: vec![top.join("hidden")],
            connectable_sockets: vec![top.join("hidden/db")],
            refused_sockets: vec![top.join("launch/bus")],
            ..Policy::default()
        };
        for (name, refused) in [
            ("hidden/db", false),
            ("open/own", false),
            ("hidden/near", true),
            ("open/link", true),
            ("launch/bus", true),
            ("open/linked", true),
        ] {
            assert_eq!(refuses(policy.clone(), &top.join(name)), refused, "{name}");
        }
    }

    #[test]
    fn a_refused_entry_is_refused_wherever_it_went_and_covers_nothing_below() {
        let (_dir, top) = scratch();
        std::fs::create_dir(top.join("vm")).unwrap();
        let socket = |name: &str| UnixListener::bind(top.join(name)).unwrap();
        let _servers = ["moved", "linked", "vm/other"].map(socket);
        let policy = Policy {
            refused_entries: ["moved", "linked", "vm"].map(|name| top.join(name)).into(),
            ..Policy::default()
        };
        std::fs::rename(top.join("moved"), top.join("away")).unwrap();
        std::fs::hard_link(top.join("linked"), top.join("second")).unwrap();
        std::fs::remove_file(top.join("linked")).unwrap();
        assert!(refuses(policy.clone(), &top.join("away")));
        assert!(refuses(policy.clone(), &top.join("second")));
        assert!(!refuses(policy, &top.join("vm/other")));
    }

    #[test]
    fn a_refused_port_is_refused_on_this_machine_only() {
        let policy = Policy {
            refused_ports: vec![2375],
            ..Policy::default()
        };
        let judge = Judge::new(Arc::new(policy), "digest".into());
        for (address, refused) in [
            ("127.0.0.1:2375", true),
            ("127.9.9.9:2375", true),
            ("0.0.0.0:2375", true),
            ("[::1]:2375", true),
            ("[::ffff:127.0.0.1]:2375", true),
            ("127.0.0.1:2374", false),
            ("192.0.2.1:2375", false),
        ] {
            let address = address.parse().unwrap();
            assert_eq!(judge.refuses_address(address), refused, "{address}");
        }
    }

    /// A stream socket bound to `path`, and a handle to its entry.
    fn bound_at(path: &Path) -> (OwnedFd, OwnedFd) {
        // SAFETY: integer arguments only; the result is checked.
        let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        let server = owned(raw.into()).unwrap();
        let mut address = (libc::AF_UNIX as u16).to_ne_bytes().to_vec();
        address.extend(path.as_os_str().as_bytes());
        let length = address.len() as libc::socklen_t;
        // SAFETY: an open descriptor, and a buffer of the length passed.
        let rc = unsafe { libc::bind(raw, address.as_ptr().cast(), length) };
        assert_eq!(rc, 0);
        let me = std::process::id() as i32;
        (server, open_as(me, path.as_os_str().as_bytes()).unwrap())
    }

    fn listen(server: &OwnedFd) {
        // SAFETY: an open descriptor.
        assert_eq!(unsafe { libc::listen(server.as_raw_fd(), 1) }, 0);
    }

    fn check(entry: &OwnedFd, kind: i32) -> Result<(), i32> {
        Judge::new(Arc::default(), "digest".into()).check(entry, kind)
    }

    /// A server that has not begun to listen yet may be a multiplexer's.
    #[test]
    fn a_bound_socket_is_refused_until_its_server_listens() {
        let (_dir, top) = scratch();
        let (server, entry) = bound_at(&top.join("s"));
        assert_eq!(check(&entry, libc::SOCK_STREAM), Err(libc::ECONNREFUSED));
        assert_eq!(check(&entry, libc::SOCK_SEQPACKET), Err(libc::EPROTOTYPE));
        listen(&server);
        assert_eq!(check(&entry, libc::SOCK_STREAM), Ok(()));
    }

    /// An outer sandbox answers the connect that asks the kernel, so this needs none.
    #[test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    fn asking_whether_a_socket_is_served_takes_no_place() {
        let (_dir, top) = scratch();
        let (server, entry) = bound_at(&top.join("s"));
        listen(&server);
        assert_eq!(is_served(&entry), Ok(()));
        // SAFETY: an open descriptor. Without a client, `accept` fails at once.
        let client = unsafe {
            libc::fcntl(server.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
            libc::accept(
                server.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(client, -1, "the question took a client's place");
        drop(server);
        // A child that another test is starting holds the socket until it runs.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while is_served(&entry).is_ok() && std::time::Instant::now() < end {
            std::thread::yield_now();
        }
        assert_eq!(is_served(&entry), Err(libc::ECONNREFUSED));
        assert_eq!(check(&entry, libc::SOCK_STREAM), Err(libc::ECONNREFUSED));
    }

    #[test]
    fn own_proc_names_mean_the_caller() {
        assert_eq!(own_proc(7, b"/proc/self/cwd/s"), b"/proc/7/cwd/s");
        assert_eq!(own_proc(7, b"/proc/selfish"), b"/proc/selfish");
    }
}
