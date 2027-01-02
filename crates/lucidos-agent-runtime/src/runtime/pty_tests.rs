use super::*;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Session {
    shell: Shell,
    output: mpsc::Receiver<Vec<u8>>,
    seen: Vec<u8>,
    input: std::fs::File,
}

impl Session {
    fn start(program: &str, cwd: &Path) -> Session {
        let env = vec![
            (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
            (OsString::from("HOME"), cwd.as_os_str().to_owned()),
            (OsString::from("TERM"), OsString::from("dumb")),
            (OsString::from("PS1"), OsString::from("$ ")),
            (OsString::from("ENV"), OsString::from("/dev/null")),
        ];
        let shell = spawn_shell(ShellSpec {
            program: PathBuf::from(program),
            cwd: cwd.to_owned(),
            env,
            size: Size::DEFAULT,
        })
        .expect("spawn shell");
        let mut reader = std::fs::File::from(shell.master.try_clone().unwrap());
        let input = std::fs::File::from(shell.master.try_clone().unwrap());
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Session {
            shell,
            output,
            seen: Vec::new(),
            input,
        }
    }

    fn send(&mut self, text: &str) {
        self.input.write_all(text.as_bytes()).unwrap();
    }

    fn wait_for(&mut self, needle: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if String::from_utf8_lossy(&self.seen).contains(needle) {
                return true;
            }
            if let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(100)) {
                self.seen.extend(chunk);
            }
        }
        false
    }

    fn wait_for_job(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let text = String::from_utf8_lossy(&self.seen).into_owned();
            if text
                .split("job=")
                .last()
                .and_then(|rest| rest.split('.').next())
                .is_some_and(|pid| pid.parse::<u32>().is_ok())
            {
                return true;
            }
            if let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(100)) {
                self.seen.extend(chunk);
            }
        }
        false
    }

    fn pid(&self) -> u32 {
        self.shell.child.id()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        kill_session(self.pid());
        let _ = self.shell.child.wait();
    }
}

#[test]
fn the_shell_runs_in_the_requested_folder_as_a_session_leader() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::start("/bin/sh", dir.path());
    session.send("pwd; echo sid=$(ps -o sess= -p $$ 2>/dev/null || echo none)\n");
    let canonical = dir.path().canonicalize().unwrap();
    assert!(session.wait_for(&canonical.file_name().unwrap().to_string_lossy()));
    // SAFETY: getsid reads the kernel record of our own child.
    let sid = unsafe { libc::getsid(session.pid() as libc::pid_t) };
    assert_eq!(sid as u32, session.pid(), "the shell leads its own session");
}

#[test]
fn the_shell_holds_the_foreground_until_a_program_takes_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::start("/bin/sh", dir.path());
    session.send("echo re\"\"ady\n");
    assert!(session.wait_for("ready"));
    assert!(shell_in_foreground(&session.shell.master, session.pid()));
    session.send("sleep 30\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    while shell_in_foreground(&session.shell.master, session.pid()) {
        assert!(Instant::now() < deadline, "sleep never took the foreground");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_ignored_sighup_in_the_engine_does_not_reach_the_shell() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::start("/bin/sh", dir.path());
    // The engine may inherit SIG_IGN from whatever launched it. The child
    // must reset it, so a background job still dies on SIGHUP.
    // An interactive bash expands `!` from history before the line runs.
    session.send("set +H\n");
    session.send("trap - HUP; sleep 60 & echo jo\"\"b=$!.\n");
    assert!(
        session.wait_for_job(),
        "no job pid in {:?}",
        String::from_utf8_lossy(&session.seen)
    );
    let text = String::from_utf8_lossy(&session.seen).into_owned();
    let pid: u32 = text
        .split("job=")
        .last()
        .and_then(|rest| rest.split('.').next())
        .and_then(|value| value.parse().ok())
        .expect("job pid");
    // SAFETY: SIGHUP to our own grandchild.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGHUP) };
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_alive(pid) && Instant::now() < deadline {
        session.send(":\n");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!is_alive(pid), "the background job survived SIGHUP");
}

#[test]
fn the_shell_runs_below_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::start("/bin/sh", dir.path());
    // SAFETY: getpriority reads a process's priority.
    let engine = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    let shell = unsafe { libc::getpriority(libc::PRIO_PROCESS, session.pid() as libc::id_t) };
    assert_eq!(shell, (engine + 5).min(19));
}

#[test]
fn killing_the_session_leaves_no_member_behind() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::start("/bin/sh", dir.path());
    session.send("trap '' HUP; (trap '' HUP; sleep 60) & sleep 60 & echo sta\"\"rted\n");
    assert!(session.wait_for("started"));
    let sid = session.pid();
    assert!(
        session_members(sid).len() >= 3,
        "shell and two jobs share the session"
    );
    kill_session(sid);
    let _ = session.shell.child.wait();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session_members(sid).is_empty() {
        assert!(Instant::now() < deadline, "a session member survived");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Runs the sweep over scripted listings. Every member is stopped at once and
/// dead once killed, unless `state` says otherwise.
fn sweep(
    listings: Vec<Vec<u32>>,
    mut state: impl FnMut(u32, &[(u32, libc::c_int)]) -> Proc,
) -> Vec<(u32, libc::c_int)> {
    let mut listings = listings.into_iter();
    let sent = std::cell::RefCell::new(Vec::new());
    freeze_then_kill(
        polls(1_000),
        || listings.next().unwrap_or_default(),
        |pid| state(pid, &sent.borrow()),
        |pid, signal| sent.borrow_mut().push((pid, signal)),
    );
    sent.into_inner()
}

fn obedient(pid: u32, sent: &[(u32, libc::c_int)]) -> Proc {
    if sent.contains(&(pid, libc::SIGKILL)) {
        Proc::Dead
    } else {
        Proc::Stopped
    }
}

#[test]
fn a_member_forked_during_the_sweep_is_frozen_then_killed() {
    let sent = sweep(vec![vec![10], vec![10, 11], vec![10, 11]], obedient);
    assert_eq!(
        sent,
        vec![
            (10, libc::SIGSTOP),
            (11, libc::SIGSTOP),
            (10, libc::SIGKILL),
            (11, libc::SIGKILL),
        ]
    );
}

#[test]
fn a_child_forked_by_a_resumed_member_after_the_kill_is_killed_too() {
    let sent = sweep(
        vec![vec![10, 11], vec![10, 11], vec![12], vec![12]],
        obedient,
    );
    assert_eq!(
        sent,
        vec![
            (10, libc::SIGSTOP),
            (11, libc::SIGSTOP),
            (10, libc::SIGKILL),
            (11, libc::SIGKILL),
            (12, libc::SIGSTOP),
            (12, libc::SIGKILL),
        ]
    );
}

#[test]
fn a_member_still_forking_when_signalled_gets_its_child_listed_before_the_kill() {
    // Member 10 keeps running for two more polls after its SIGSTOP. Its child
    // 11 is in the kernel's fork and shows up only in the third listing.
    let mut polls_after_stop = 0;
    let sent = sweep(
        vec![vec![10], vec![10], vec![10], vec![10, 11], vec![10, 11]],
        |pid, sent| {
            if pid == 10 && !sent.contains(&(10, libc::SIGKILL)) {
                polls_after_stop += 1;
                if polls_after_stop <= 2 {
                    return Proc::Running;
                }
            }
            obedient(pid, sent)
        },
    );
    assert_eq!(
        sent,
        vec![
            (10, libc::SIGSTOP),
            (11, libc::SIGSTOP),
            (10, libc::SIGKILL),
            (11, libc::SIGKILL),
        ]
    );
}

#[test]
fn a_killed_member_that_is_still_dying_may_yet_leave_a_child() {
    // Member 10 is SIGKILLed but still unwinds a fork for two more polls. The
    // listing after the kill sees nothing until 11 appears.
    let mut dying_polls = 0;
    let sent = sweep(
        vec![vec![10], vec![10], vec![], vec![], vec![11], vec![11]],
        |pid, sent| {
            if pid == 10 && sent.contains(&(10, libc::SIGKILL)) {
                dying_polls += 1;
                if dying_polls <= 2 {
                    return Proc::Running;
                }
            }
            obedient(pid, sent)
        },
    );
    assert_eq!(
        sent,
        vec![
            (10, libc::SIGSTOP),
            (10, libc::SIGKILL),
            (11, libc::SIGSTOP),
            (11, libc::SIGKILL),
        ]
    );
}

/// A budget that lasts `polls` checks.
fn polls(mut polls: usize) -> impl FnMut() -> bool {
    move || {
        let within = polls > 0;
        polls = polls.saturating_sub(1);
        within
    }
}

#[test]
fn a_session_that_keeps_forking_is_killed_when_the_budget_ends() {
    let mut next = 0;
    let mut sent = Vec::new();
    freeze_then_kill(
        polls(3),
        || {
            next += 1;
            vec![next]
        },
        |_| Proc::Stopped,
        |pid, signal| sent.push((pid, signal)),
    );
    assert_eq!(
        sent,
        vec![
            (1, libc::SIGSTOP),
            (2, libc::SIGSTOP),
            (3, libc::SIGSTOP),
            (1, libc::SIGKILL),
            (2, libc::SIGKILL),
            (3, libc::SIGKILL),
            (4, libc::SIGKILL),
        ]
    );
}

#[test]
fn a_member_that_never_stops_is_killed_when_the_budget_ends() {
    let mut sent = Vec::new();
    freeze_then_kill(
        polls(5),
        || vec![10],
        |_| Proc::Running,
        |pid, signal| sent.push((pid, signal)),
    );
    assert_eq!(sent, vec![(10, libc::SIGSTOP), (10, libc::SIGKILL)]);
}

#[test]
fn a_child_that_appears_as_the_budget_ends_is_killed() {
    let mut listings = vec![vec![10], vec![10], vec![10, 11]].into_iter();
    let mut sent = Vec::new();
    freeze_then_kill(
        polls(2),
        || listings.next().unwrap_or_default(),
        |_| Proc::Running,
        |pid, signal| sent.push((pid, signal)),
    );
    assert_eq!(
        sent,
        vec![
            (10, libc::SIGSTOP),
            (10, libc::SIGKILL),
            (11, libc::SIGKILL)
        ]
    );
}

#[test]
fn the_state_is_the_field_after_the_last_parenthesis() {
    assert_eq!(stat_state(b"42 (sleep) S 1 42"), Proc::Running);
    assert_eq!(stat_state(b"42 (a) T (b) R 1 42"), Proc::Running);
    assert_eq!(stat_state(b"42 (odd) name) T 1 42"), Proc::Stopped);
    assert_eq!(stat_state(b"42 (job) t 1 42"), Proc::Stopped);
    assert_eq!(stat_state(b"42 (job) Z 1 42"), Proc::Dead);
    assert_eq!(stat_state(b"42 (job) X 1 42"), Proc::Dead);
}

#[test]
fn a_name_cut_inside_a_character_still_yields_its_state() {
    assert_eq!(stat_state(b"42 (caf\xc3) T 1 42"), Proc::Stopped);
    assert_eq!(stat_state(b"42 (caf\xc3) R 1 42"), Proc::Running);
}

#[test]
fn an_unreadable_record_counts_as_running_and_a_vanished_one_as_dead() {
    let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
    let vanished = std::io::Error::from_raw_os_error(libc::ESRCH);
    let denied = std::io::Error::from_raw_os_error(libc::EACCES);
    assert_eq!(gone_or_running(&missing), Proc::Dead);
    assert_eq!(gone_or_running(&vanished), Proc::Dead);
    assert_eq!(gone_or_running(&denied), Proc::Running);
}

/// A child killed and reaped on drop, so a failed assertion leaks nothing.
struct Reaped(std::process::Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_process_reads_running_then_stopped_then_dead() {
    let child = Reaped(
        std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap(),
    );
    let pid = child.0.id();
    let settles_to = |want: Proc| {
        (0..2_000).any(|_| {
            std::thread::sleep(Duration::from_millis(1));
            process_state(pid) == want
        })
    };
    assert!(settles_to(Proc::Running));
    // SAFETY: the pid is our own child, not yet reaped.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGSTOP) };
    assert!(settles_to(Proc::Stopped));
    drop(child);
    assert_eq!(process_state(pid), Proc::Dead);
}

#[test]
fn the_shell_inherits_only_the_given_environment() {
    assert!(
        std::env::var_os("CARGO_PKG_NAME").is_some(),
        "cargo sets it for tests"
    );
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::start("/bin/sh", dir.path());
    session.send("echo sec\"\"ret=[${CARGO_PKG_NAME}] term=[$TERM]\n");
    assert!(session.wait_for("term=[dumb]"));
    assert!(String::from_utf8_lossy(&session.seen).contains("secret=[]"));
}

#[test]
fn a_size_is_set_before_the_shell_starts_and_can_change() {
    let (master, slave) = open(Size {
        cols: 120,
        rows: 40,
    })
    .unwrap();
    let size = rustix::termios::tcgetwinsize(&slave).unwrap();
    assert_eq!((size.ws_col, size.ws_row), (120, 40));
    resize(&master, Size { cols: 90, rows: 30 }).unwrap();
    let size = rustix::termios::tcgetwinsize(&slave).unwrap();
    assert_eq!((size.ws_col, size.ws_row), (90, 30));
}

#[test]
fn the_login_shell_is_an_executable_absolute_path() {
    let shell = login_shell();
    assert!(shell.is_absolute());
    assert!(is_executable(&shell));
}

#[test]
fn a_process_we_may_not_signal_is_alive() {
    assert!(is_alive(1));
    assert!(!is_alive(0));
}

#[test]
fn a_start_mark_holds_for_one_process_only() {
    let own = start_mark(std::process::id()).expect("our own start");
    assert_eq!(start_mark(std::process::id()).as_ref(), Some(&own));
    assert_ne!(start_mark(1), Some(own));
    assert_eq!(start_mark(u32::MAX >> 1), None);
}

#[test]
fn start_ticks_survive_a_command_name_with_spaces_and_parentheses() {
    let stat = b"7 (a) b (c)) S 1 7 7 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 98765 1 1";
    assert_eq!(stat_start_ticks(stat), Some(98765));
    assert_eq!(stat_start_ticks(b"7 (sh) S 1"), None);
}

#[test]
fn a_read_short_of_vmin_with_no_vtime_takes_nothing() {
    assert_eq!(readable(4, false, 8, 0), 0);
    assert_eq!(readable(8, false, 8, 0), 8);
    assert_eq!(readable(4, false, 8, 1), 4);
    assert_eq!(readable(4, true, 8, 0), 4);
    assert_eq!(readable(1, false, 1, 0), 1);
}
