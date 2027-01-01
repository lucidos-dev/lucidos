//! Answers each `connect()` of the processes it serves, by connecting for them.
//! It answers a `mkdir` too, where the start may place folders, and a request
//! for a process without memory dumps.
//!
//! INVARIANT: The caller's address and descriptor are each copied once, and only
//! the copies are used. Letting the call go on after a check would be a race.

use std::collections::HashSet;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard};

use super::filter::{Calls, INTERFACES};
use super::placing::{Ask, Placer};
use super::sockets::{address_of, open_as, Judge};

/// The largest `seccomp_notif` or `seccomp_notif_resp` a kernel may write.
const LARGEST: usize = 64;

/// `seccomp_notif`, up to its last argument.
#[repr(C)]
#[derive(Clone, Copy)]
struct Notice {
    id: u64,
    pid: u32,
    flags: u32,
    number: i32,
    arch: u32,
    instruction: u64,
    args: [u64; 6],
}

#[repr(C)]
union Received {
    notice: Notice,
    room: [u64; LARGEST],
}

/// `seccomp_notif_resp`.
#[repr(C)]
struct Answer {
    id: u64,
    value: i64,
    error: i32,
    flags: u32,
}

const fn request_code(direction: u64, number: u64, size: usize) -> u64 {
    (direction << 30) | ((size as u64) << 16) | ((b'!' as u64) << 8) | number
}
const RECEIVE: u64 = request_code(3, 0, std::mem::size_of::<Notice>());
const SEND: u64 = request_code(3, 1, std::mem::size_of::<Answer>());
const IS_WAITING: u64 = request_code(1, 2, std::mem::size_of::<u64>());

/// The largest socket address, as the kernel limits it.
const LARGEST_ADDRESS: usize = 128;

/// The longest path the kernel reads, with its closing zero.
const LONGEST_PATH: usize = libc::PATH_MAX as usize;

/// Lets the kernel carry out the call as if nobody had asked.
const GO_ON: u32 = 1;

const STACK: usize = 128 * 1024;

pub struct Supervisor {
    listener: OwnedFd,
    judge: Judge,
    placer: Option<Placer>,
    /// Sockets whose connect was made and not yet answered, by their cookie. A
    /// signal makes the caller ask again for a connect that already happened.
    unanswered: Mutex<HashSet<u64>>,
}

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

fn number_of(error: io::Error) -> i32 {
    error.raw_os_error().unwrap_or(libc::EACCES)
}

impl Supervisor {
    pub fn new(listener: OwnedFd, judge: Judge, placer: Option<Placer>) -> Arc<Supervisor> {
        Arc::new(Supervisor {
            listener,
            judge,
            placer,
            unanswered: Mutex::default(),
        })
    }

    pub fn listener(&self) -> &OwnedFd {
        &self.listener
    }

    /// Tidies up once no process is left to serve.
    pub fn end(&self) {
        if let Some(placer) = &self.placer {
            placer.remove_spares();
        }
    }

    /// Takes one waiting call and answers it on a thread of its own, so a slow
    /// host delays nobody else.
    pub fn serve_one(self: &Arc<Self>) {
        let mut received = Received { room: [0; LARGEST] };
        // SAFETY: the kernel writes at most the size of `received`, zeroed above.
        let rc = unsafe {
            libc::ioctl(
                self.listener.as_raw_fd(),
                RECEIVE as _,
                &mut received as *mut Received,
            )
        };
        if rc != 0 {
            return;
        }
        // SAFETY: every bit pattern is a valid `Notice`.
        let notice = unsafe { received.notice };
        if calls_of(&notice).is_some_and(|calls| calls.prctl == notice.number as u32) {
            self.serve_no_dumps(&notice);
            return;
        }
        let new_folder = NewFolder::of(&notice);
        if new_folder.is_some() && self.placer.as_ref().is_none_or(Placer::is_spent) {
            self.leave_to_the_kernel(notice.id);
            return;
        }
        let worker = Arc::clone(self);
        let started =
            std::thread::Builder::new()
                .stack_size(STACK)
                .spawn(move || match new_folder {
                    Some(new_folder) => worker.serve_folder(&notice, &new_folder),
                    None => worker.serve_connect(&notice),
                });
        if started.is_err() {
            self.answer(notice.id, libc::EAGAIN);
        }
    }

    /// The caller asks that nothing dumps its memory.
    fn serve_no_dumps(&self, notice: &Notice) {
        let stopped = stop_dumps(notice.pid as i32);
        self.answer(notice.id, stopped.err().unwrap_or(0));
    }

    fn serve_folder(&self, notice: &Notice, new: &NewFolder) {
        let tid = notice.pid as i32;
        let placed = self.placer.as_ref().and_then(|placer| {
            let path = read_text(tid, new.path)?;
            let ask = Ask {
                tid,
                base: new.base,
                path: &path,
                mode: new.mode,
            };
            let placed = placer.place(&ask, || self.is_waiting(notice.id))?;
            Some((placer, placed))
        });
        let Some((placer, placed)) = placed else {
            return self.leave_to_the_kernel(notice.id);
        };
        if self.answer(notice.id, 0) {
            placer.answered(tid, placed);
        }
    }

    fn serve_connect(&self, notice: &Notice) {
        let mut made = None;
        let error = self.connect(notice, &mut made).err().unwrap_or(0);
        if self.answer(notice.id, error) {
            if let Some(cookie) = made {
                self.unanswered().remove(&cookie);
            }
        }
    }

    fn unanswered(&self) -> MutexGuard<'_, HashSet<u64>> {
        self.unanswered.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `false` when the caller no longer waits.
    fn answer(&self, id: u64, error: i32) -> bool {
        self.send(id, -error, 0)
    }

    /// INVARIANT: Only for a call that the kernel's own rules judge. It reads the
    /// arguments again, so a check made here would prove nothing.
    fn leave_to_the_kernel(&self, id: u64) {
        self.send(id, 0, GO_ON);
    }

    fn send(&self, id: u64, error: i32, flags: u32) -> bool {
        let answer = Answer {
            id,
            value: 0,
            error,
            flags,
        };
        // SAFETY: `answer` outlives the call and has the size the request names.
        unsafe { libc::ioctl(self.listener.as_raw_fd(), SEND as _, &answer) == 0 }
    }

    /// Whether the call still waits, so its thread is still the one we read.
    fn is_waiting(&self, id: u64) -> bool {
        // SAFETY: `id` outlives the call.
        unsafe { libc::ioctl(self.listener.as_raw_fd(), IS_WAITING as _, &id) == 0 }
    }

    fn connect(&self, notice: &Notice, made: &mut Option<u64>) -> Result<(), i32> {
        let tid = notice.pid as i32;
        let (descriptor, address, length) = arguments(notice).ok_or(libc::ENOSYS)??;
        let length = usize::try_from(length).map_err(|_| libc::EINVAL)?;
        if length > LARGEST_ADDRESS {
            return Err(libc::EINVAL);
        }
        let mut buffer = [0u8; LARGEST_ADDRESS];
        read_memory(tid, address, &mut buffer[..length])?;
        let socket = take_descriptor(tid, descriptor)?;
        if !self.is_waiting(notice.id) {
            return Err(libc::EINTR);
        }
        let address = &buffer[..length];
        let Some(name) = local_name(address) else {
            return self.make(&socket, address, made);
        };
        if let Some(name) = name.strip_prefix(&[0]) {
            if self.judge.refuses_abstract(name) {
                return Err(libc::EACCES);
            }
            return self.make(&socket, address, made);
        }
        let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
        let entry = open_as(tid, name).map_err(number_of)?;
        let kind = option::<i32>(&socket, libc::SO_TYPE).ok_or(libc::ENOTSOCK)?;
        self.judge.check(&entry, kind)?;
        self.make(&socket, &address_of(&entry), made)
    }

    fn make(&self, socket: &OwnedFd, address: &[u8], made: &mut Option<u64>) -> Result<(), i32> {
        let cookie = option(socket, libc::SO_COOKIE);
        let asked_again = cookie.is_some_and(|cookie| !self.unanswered().insert(cookie));
        *made = cookie;
        // SAFETY: an open descriptor, and a buffer of the length passed.
        let rc = unsafe {
            libc::connect(
                socket.as_raw_fd(),
                address.as_ptr().cast(),
                address.len() as libc::socklen_t,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        match errno() {
            libc::EISCONN if asked_again => Ok(()),
            libc::EALREADY if asked_again => Err(libc::EINPROGRESS),
            error => Err(error),
        }
    }
}

fn calls_of(notice: &Notice) -> Option<&'static Calls> {
    INTERFACES.iter().find(|calls| calls.arch == notice.arch)
}

/// Keeps the kernel from dumping the memory of the process of `tid`, or of this
/// one for 0. A limit of one byte also stops a program that collects dumps, which
/// a limit of zero does not.
///
/// INVARIANT: The filter leaves all memory out of a dump. It alone counts where the
/// limit cannot be one, or where the kernel sends dumps to a socket.
pub fn stop_dumps(tid: i32) -> Result<(), i32> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` outlives both calls, and each result is checked.
    unsafe {
        if libc::prlimit(tid, libc::RLIMIT_CORE, std::ptr::null(), &mut limit) != 0 {
            return Err(errno());
        }
        // Nobody may raise a hard limit of zero, so that one stays.
        limit.rlim_max = limit.rlim_max.min(1);
        limit.rlim_cur = limit.rlim_max;
        if libc::prlimit(tid, libc::RLIMIT_CORE, &limit, std::ptr::null_mut()) != 0 {
            return Err(errno());
        }
    }
    let process = if tid == 0 {
        "self".into()
    } else {
        tid.to_string()
    };
    match std::fs::write(format!("/proc/{process}/coredump_filter"), "0") {
        // A kernel without this file writes no dumps.
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(number_of(error)),
        _ => Ok(()),
    }
}

/// The arguments of a `mkdir` or a `mkdirat`.
struct NewFolder {
    base: Option<i32>,
    path: u64,
    mode: u32,
}

impl NewFolder {
    /// `None` for another call.
    fn of(notice: &Notice) -> Option<NewFolder> {
        let calls = calls_of(notice)?;
        let number = notice.number as u32;
        let [first, second, third, ..] = notice.args;
        if calls.mkdir == Some(number) {
            return Some(NewFolder {
                base: None,
                path: first,
                mode: second as u32,
            });
        }
        (number == calls.mkdirat).then_some(NewFolder {
            base: Some(first as i32).filter(|base| *base != libc::AT_FDCWD),
            path: second,
            mode: third as u32,
        })
    }
}

type Arguments = (i32, u64, i32);

/// The three arguments of a `connect`. `None` for another call.
fn arguments(notice: &Notice) -> Option<Result<Arguments, i32>> {
    let calls = calls_of(notice)?;
    let number = notice.number as u32;
    if number == calls.connect {
        let [descriptor, address, length, ..] = notice.args;
        return Some(Ok((descriptor as i32, address, length as i32)));
    }
    calls.socketcall.filter(|call| *call == number)?;
    let mut words = [0u8; 12];
    if let Err(error) = read_memory(notice.pid as i32, notice.args[1], &mut words) {
        return Some(Err(error));
    }
    let word =
        |at: usize| u32::from_ne_bytes([words[at], words[at + 1], words[at + 2], words[at + 3]]);
    Some(Ok((word(0) as i32, word(4).into(), word(8) as i32)))
}

/// The bytes after the family of a local address. `None` for another family,
/// and for an address that names nothing.
fn local_name(address: &[u8]) -> Option<&[u8]> {
    let (family, name) = address.split_at_checked(2)?;
    let local = i32::from(u16::from_ne_bytes([family[0], family[1]])) == libc::AF_UNIX;
    (local && !name.is_empty()).then_some(name)
}

fn read_memory(tid: i32, from: u64, into: &mut [u8]) -> Result<(), i32> {
    if into.is_empty() {
        return Ok(());
    }
    let local = libc::iovec {
        iov_base: into.as_mut_ptr().cast(),
        iov_len: into.len(),
    };
    let remote = libc::iovec {
        iov_base: from as *mut libc::c_void,
        iov_len: into.len(),
    };
    // SAFETY: `local` is our own buffer. The kernel checks `remote` itself.
    let read = unsafe { libc::process_vm_readv(tid, &local, 1, &remote, 1, 0) };
    match usize::try_from(read) {
        Ok(read) if read == into.len() => Ok(()),
        Ok(_) => Err(libc::EFAULT),
        Err(_) => Err(errno()),
    }
}

/// The bytes from `from` up to a zero. `None` where the kernel would refuse them.
fn read_text(tid: i32, from: u64) -> Option<Vec<u8>> {
    const PAGE: u64 = 4096;
    let mut text = Vec::new();
    while text.len() < LONGEST_PATH {
        let at = from.checked_add(text.len() as u64)?;
        // The next page need not exist, so one read never crosses into it.
        let mut part = vec![0; (PAGE - at % PAGE) as usize];
        read_memory(tid, at, &mut part).ok()?;
        if let Some(end) = part.iter().position(|byte| *byte == 0) {
            text.extend_from_slice(&part[..end]);
            return (text.len() < LONGEST_PATH).then_some(text);
        }
        text.extend(part);
    }
    None
}

/// A copy of the caller's descriptor `number`.
fn take_descriptor(tid: i32, number: i32) -> Result<OwnedFd, i32> {
    let process = open_process(tid)?;
    // SAFETY: integer arguments only; the result is checked.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), number, 0) };
    match raw {
        -1 => Err(errno()),
        // SAFETY: the kernel just returned this descriptor to us.
        raw => Ok(unsafe { OwnedFd::from_raw_fd(raw as i32) }),
    }
}

/// A handle on the thread itself, since a thread can hold descriptors of its
/// own. Before Linux 6.9 only a whole process has one.
fn open_process(tid: i32) -> Result<OwnedFd, i32> {
    const PIDFD_THREAD: i32 = libc::O_EXCL;
    let open = |pid: i32, flags: i32| {
        // SAFETY: integer arguments only; the result is checked.
        match unsafe { libc::syscall(libc::SYS_pidfd_open, pid, flags) } {
            -1 => Err(errno()),
            // SAFETY: the kernel just returned this descriptor to us.
            raw => Ok(unsafe { OwnedFd::from_raw_fd(raw as i32) }),
        }
    };
    open(tid, PIDFD_THREAD).or_else(|_| open(process_of(tid).ok_or(libc::ESRCH)?, 0))
}

fn process_of(tid: i32) -> Option<i32> {
    super::proc::status(&tid.to_string(), "Tgid")?.parse().ok()
}

/// The option `name` of a socket, a plain integer of the type `T`.
fn option<T: Copy + Default>(socket: &OwnedFd, name: i32) -> Option<T> {
    let mut value = T::default();
    let mut size = std::mem::size_of::<T>() as libc::socklen_t;
    // SAFETY: `value` and `size` match, and the kernel writes no more than that.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            name,
            (&mut value as *mut T).cast(),
            &mut size,
        )
    };
    (rc == 0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_codes_are_the_kernels() {
        assert_eq!(RECEIVE, 0xC050_2100);
        assert_eq!(SEND, 0xC018_2101);
        assert_eq!(IS_WAITING, 0x4008_2102);
    }

    #[test]
    fn a_text_is_read_across_pages_and_only_up_to_its_end() {
        let me = std::process::id() as i32;
        let long = [vec![b'x'; 4000], vec![0]].concat();
        assert_eq!(read_text(me, long.as_ptr() as u64).unwrap(), &long[..4000]);
        let endless = vec![b'x'; 3 * 4096];
        assert_eq!(read_text(me, endless.as_ptr() as u64), None);
        assert_eq!(read_text(me, 8), None);
    }

    #[test]
    fn only_a_local_address_with_a_name_is_judged() {
        let address = |family: i32, rest: &[u8]| [&(family as u16).to_ne_bytes(), rest].concat();
        assert_eq!(
            local_name(&address(libc::AF_UNIX, b"/s\0")),
            Some(&b"/s\0"[..])
        );
        assert_eq!(local_name(&address(libc::AF_UNIX, b"")), None);
        assert_eq!(local_name(&address(libc::AF_INET, b"/s\0")), None);
        assert_eq!(local_name(b"\x01"), None);
    }
}
