//! The seccomp filter that hands each `connect()` and `listen()` to the supervisor.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd};

use libc::{sock_filter, sock_fprog};

#[cfg(target_arch = "x86_64")]
const ARCH_X86_64: u32 = 0xC000_003E;
#[cfg(target_arch = "x86_64")]
const ARCH_I386: u32 = 0x4000_0003;
#[cfg(target_arch = "aarch64")]
const ARCH_AARCH64: u32 = 0xC000_00B7;
#[cfg(target_arch = "aarch64")]
const ARCH_ARM: u32 = 0x4000_0028;

/// The `socketcall` call number that means `connect`.
pub const SOCKETCALL_CONNECT: u32 = 3;

/// The same for `listen`, and for the calls that can name an address to send to.
pub const SOCKETCALL_LISTEN: u32 = 4;
const SOCKETCALL_SENDS: [u32; 3] = [11, 16, 20];

/// What this filter needs to know about one system call interface.
pub struct Calls {
    pub arch: u32,
    pub connect: u32,
    pub listen: u32,
    /// `sendto`, `sendmsg` and `sendmmsg`, each with the place of its flags.
    sends: [(u32, u32); 3],
    pub socketcall: Option<u32>,
    pub mkdir: Option<u32>,
    pub mkdirat: u32,
    pub prctl: u32,
    seccomp: u32,
}

#[cfg(target_arch = "x86_64")]
pub const INTERFACES: [Calls; 2] = [
    Calls {
        arch: ARCH_X86_64,
        connect: 42,
        listen: 50,
        sends: [(44, 3), (46, 2), (307, 3)],
        socketcall: None,
        mkdir: Some(83),
        mkdirat: 258,
        prctl: 157,
        seccomp: 317,
    },
    Calls {
        arch: ARCH_I386,
        connect: 362,
        listen: 363,
        sends: [(369, 3), (370, 2), (345, 3)],
        socketcall: Some(102),
        mkdir: Some(39),
        mkdirat: 296,
        prctl: 172,
        seccomp: 354,
    },
];

#[cfg(target_arch = "aarch64")]
pub const INTERFACES: [Calls; 2] = [
    Calls {
        arch: ARCH_AARCH64,
        connect: 203,
        listen: 201,
        sends: [(206, 3), (211, 2), (269, 3)],
        socketcall: None,
        mkdir: None,
        mkdirat: 34,
        prctl: 167,
        seccomp: 277,
    },
    Calls {
        arch: ARCH_ARM,
        connect: 283,
        listen: 284,
        sends: [(290, 3), (296, 2), (374, 3)],
        socketcall: None,
        mkdir: Some(39),
        mkdirat: 323,
        prctl: 172,
        seccomp: 383,
    },
];

/// `io_uring_setup`, `io_uring_enter` and `io_uring_register`, on every
/// interface. A ring could connect without a system call to filter.
const IO_URING: [u32; 3] = [425, 426, 427];

/// Set in every call number of the x32 interface.
const X32: u32 = 0x4000_0000;

const NUMBER: u32 = 0;
const ARCH: u32 = 4;
const fn argument(index: u32) -> u32 {
    16 + 8 * index
}

const LOAD: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
const EQUAL: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
const AT_LEAST: u32 = libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K;
const HAS_BIT: u32 = libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K;
const ANSWER: u32 = libc::BPF_RET | libc::BPF_K;

fn load(offset: u32) -> sock_filter {
    step(LOAD, offset, 0, 0)
}

fn answer(value: u32) -> sock_filter {
    step(ANSWER, value, 0, 0)
}

fn fail(errno: i32) -> sock_filter {
    answer(libc::SECCOMP_RET_ERRNO | errno as u32)
}

fn step(code: u32, k: u32, jt: u8, jf: u8) -> sock_filter {
    sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    }
}

/// `body` runs when the loaded word equals `value`, and must end in an answer.
fn when(value: u32, body: Vec<sock_filter>) -> Vec<sock_filter> {
    let mut out = vec![step(EQUAL, value, 0, body.len() as u8)];
    out.extend(body);
    out
}

fn allow() -> sock_filter {
    answer(libc::SECCOMP_RET_ALLOW)
}

fn ask() -> sock_filter {
    answer(libc::SECCOMP_RET_USER_NOTIF)
}

/// What a start asks of its filter.
#[derive(Debug, Clone, Copy, Default)]
pub struct Needs {
    /// Asks about each new folder.
    pub places_folders: bool,
    /// Closes the sends of `socketcall`, whose flags no filter can read.
    pub closes_socketcall_sends: bool,
}

fn rules(calls: &Calls, needs: Needs) -> Vec<sock_filter> {
    let mut out = vec![load(NUMBER)];
    out.extend([step(AT_LEAST, X32, 0, 1), fail(libc::ENOSYS)]);
    out.extend(when(calls.connect, vec![ask()]));
    out.extend(when(calls.listen, vec![ask()]));
    // INVARIANT: A send with this flag opens a connection that no `connect` names.
    for (send, flags) in calls.sends {
        out.extend(when(
            send,
            vec![
                load(argument(flags)),
                step(HAS_BIT, libc::MSG_FASTOPEN as u32, 0, 1),
                fail(libc::EOPNOTSUPP),
                allow(),
            ],
        ));
    }
    if needs.places_folders {
        for number in calls.mkdir.into_iter().chain([calls.mkdirat]) {
            out.extend(when(number, vec![ask()]));
        }
    }
    if let Some(socketcall) = calls.socketcall {
        let mut body = vec![load(argument(0))];
        body.extend(when(SOCKETCALL_CONNECT, vec![ask()]));
        body.extend(when(SOCKETCALL_LISTEN, vec![ask()]));
        if needs.closes_socketcall_sends {
            for send in SOCKETCALL_SENDS {
                body.extend(when(send, vec![fail(libc::ENOSYS)]));
            }
        }
        body.push(allow());
        out.extend(when(socketcall, body));
    }
    for number in IO_URING {
        out.extend(when(number, vec![fail(libc::ENOSYS)]));
    }
    // INVARIANT: No process below adds a listener. Once the supervisor is gone
    // the kernel would take one, and it could then allow its own connects.
    out.extend(when(
        calls.seccomp,
        vec![
            load(argument(0)),
            step(EQUAL, libc::SECCOMP_SET_MODE_FILTER, 1, 0),
            allow(),
            load(argument(1)),
            step(HAS_BIT, NEW_LISTENER as u32, 0, 1),
            fail(libc::EBUSY),
            allow(),
        ],
    ));
    // INVARIANT: No process marks itself unreadable. The supervisor could not read its
    // address then, and it would lose the network. The supervisor stops its dumps.
    out.extend(when(
        calls.prctl,
        vec![
            load(argument(0)),
            step(EQUAL, libc::PR_SET_DUMPABLE as u32, 1, 0),
            allow(),
            load(argument(1)),
            step(EQUAL, 0, 0, 1),
            ask(),
            allow(),
        ],
    ));
    out.push(allow());
    out
}

fn program(needs: Needs) -> Vec<sock_filter> {
    let mut out = vec![load(ARCH)];
    for calls in &INTERFACES {
        out.extend(when(calls.arch, rules(calls, needs)));
    }
    out.push(fail(libc::ENOSYS));
    out
}

const NEW_LISTENER: libc::c_ulong = libc::SECCOMP_FILTER_FLAG_NEW_LISTENER;
/// Without it, a kernel before 5.16 slows the process down for speculation safety.
const KEEP_SPEED: libc::c_ulong = libc::SECCOMP_FILTER_FLAG_SPEC_ALLOW;

fn apply(filter: &mut [sock_filter], flags: libc::c_ulong) -> io::Result<libc::c_long> {
    let program = sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: `program` and the filter behind it outlive the call.
    let answer = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            flags,
            &program as *const sock_fprog,
        )
    };
    match answer {
        -1 => Err(io::Error::last_os_error()),
        answer => Ok(answer),
    }
}

/// Filter this process, and answer the listener for its supervisor. `None`
/// when an outer supervisor already serves it, since the kernel takes one only.
///
/// INVARIANT: Each start adds one filter, also below an outer supervisor. That
/// one places no folder for a process with more filters than its own command.
pub fn enter(needs: Needs) -> io::Result<Option<OwnedFd>> {
    match apply(&mut program(needs), NEW_LISTENER | KEEP_SPEED) {
        // SAFETY: the kernel just returned this descriptor to us.
        Ok(listener) => Ok(Some(unsafe { OwnedFd::from_raw_fd(listener as i32) })),
        Err(error) if error.raw_os_error() == Some(libc::EBUSY) => {
            apply(&mut [allow()], KEEP_SPEED)?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(arch: u32, number: u32, args: [u32; 2]) -> u32 {
        run(&program(Needs::default()), arch, number, args)
    }

    /// Runs the filter on one call, as the kernel would.
    fn run(program: &[sock_filter], arch: u32, number: u32, args: [u32; 2]) -> u32 {
        let words = |offset: u32| match offset {
            NUMBER => number,
            ARCH => arch,
            offset if offset == argument(0) => args[0],
            offset if offset == argument(1) => args[1],
            offset if offset == argument(2) || offset == argument(3) => args[1],
            other => panic!("reads offset {other}"),
        };
        let (mut at, mut word) = (0, 0);
        loop {
            let step = &program[at];
            let holds = match u32::from(step.code) {
                LOAD => {
                    word = words(step.k);
                    at += 1;
                    continue;
                }
                ANSWER => return step.k,
                EQUAL => word == step.k,
                AT_LEAST => word >= step.k,
                HAS_BIT => word & step.k != 0,
                other => panic!("unknown step {other}"),
            };
            at += 1 + usize::from(if holds { step.jt } else { step.jf });
        }
    }

    const ASK: u32 = libc::SECCOMP_RET_USER_NOTIF;
    const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
    const fn error(errno: i32) -> u32 {
        libc::SECCOMP_RET_ERRNO | errno as u32
    }

    #[test]
    fn every_interface_asks_about_connect() {
        for calls in &INTERFACES {
            assert_eq!(verdict(calls.arch, calls.connect, [5, 0]), ASK);
            assert_eq!(verdict(calls.arch, 1, [5, 0]), ALLOW);
            if let Some(socketcall) = calls.socketcall {
                assert_eq!(
                    verdict(calls.arch, socketcall, [SOCKETCALL_CONNECT, 0]),
                    ASK
                );
                assert_eq!(verdict(calls.arch, socketcall, [1, 0]), ALLOW);
            }
        }
    }

    #[test]
    fn every_interface_asks_about_listen() {
        for calls in &INTERFACES {
            assert_eq!(verdict(calls.arch, calls.listen, [5, 0]), ASK);
            if let Some(socketcall) = calls.socketcall {
                let listen = [SOCKETCALL_LISTEN, 0];
                assert_eq!(verdict(calls.arch, socketcall, listen), ASK);
            }
        }
    }

    #[test]
    fn a_send_opens_no_connection() {
        let fast = libc::MSG_FASTOPEN as u32;
        let closed = program(Needs {
            closes_socketcall_sends: true,
            ..Needs::default()
        });
        for calls in &INTERFACES {
            for (send, _) in calls.sends {
                let refused = verdict(calls.arch, send, [5, fast | 1]);
                assert_eq!(refused, error(libc::EOPNOTSUPP));
                assert_eq!(verdict(calls.arch, send, [5, 1]), ALLOW);
            }
            if let Some(socketcall) = calls.socketcall {
                for send in SOCKETCALL_SENDS {
                    assert_eq!(verdict(calls.arch, socketcall, [send, 0]), ALLOW);
                    let refused = run(&closed, calls.arch, socketcall, [send, 0]);
                    assert_eq!(refused, error(libc::ENOSYS));
                }
            }
        }
    }

    #[test]
    fn a_new_folder_is_asked_about_only_where_folders_are_placed() {
        let places = Needs {
            places_folders: true,
            ..Needs::default()
        };
        let (with, without) = (program(places), program(Needs::default()));
        for calls in &INTERFACES {
            for number in calls.mkdir.into_iter().chain([calls.mkdirat]) {
                assert_eq!(run(&with, calls.arch, number, [0, 0]), ASK);
                assert_eq!(run(&without, calls.arch, number, [0, 0]), ALLOW);
            }
            assert_eq!(run(&with, calls.arch, calls.connect, [5, 0]), ASK);
            assert_eq!(run(&with, calls.arch, 1, [5, 0]), ALLOW);
        }
    }

    #[test]
    fn ways_past_the_filter_are_refused() {
        for calls in &INTERFACES {
            for ring in IO_URING {
                assert_eq!(verdict(calls.arch, ring, [0, 0]), error(libc::ENOSYS));
            }
            let listener = [libc::SECCOMP_SET_MODE_FILTER, NEW_LISTENER as u32 | 1];
            assert_eq!(
                verdict(calls.arch, calls.seccomp, listener),
                error(libc::EBUSY)
            );
            let plain = [libc::SECCOMP_SET_MODE_FILTER, 1];
            assert_eq!(verdict(calls.arch, calls.seccomp, plain), ALLOW);
        }
        let x32 = X32 | INTERFACES[0].connect;
        assert_eq!(
            verdict(INTERFACES[0].arch, x32, [0, 0]),
            error(libc::ENOSYS)
        );
        assert_eq!(verdict(0x1234, 1, [0, 0]), error(libc::ENOSYS));
    }

    #[test]
    fn only_hiding_from_the_supervisor_is_asked_about() {
        for calls in &INTERFACES {
            let set = libc::PR_SET_DUMPABLE as u32;
            assert_eq!(verdict(calls.arch, calls.prctl, [set, 0]), ASK);
            assert_eq!(verdict(calls.arch, calls.prctl, [set, 1]), ALLOW);
            assert_eq!(verdict(calls.arch, calls.prctl, [15, 0]), ALLOW);
        }
    }
}
