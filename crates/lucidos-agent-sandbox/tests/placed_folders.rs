//! The folders that the helper places on Linux, below the engine's own tests.
//!
//! Each test starts this binary again as the sandboxed program, as in
//! `launcher_filter.rs`.
#![cfg(target_os = "linux")]

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use lucidos_agent_sandbox::{command, command_placing, probe, Availability, Placement, Policy};

const TASK: &str = "LUCIDOS_TEST_TASK";
const TOP: &str = "LUCIDOS_TEST_TOP";

struct Tree {
    _scratch: tempfile::TempDir,
    top: PathBuf,
}

impl Tree {
    /// The tree sits in the build folder, since Landlock needs a rule for each
    /// entry beside it and a temporary folder can be crowded.
    fn new() -> Tree {
        if let Availability::Unavailable(why) = probe() {
            panic!("the real sandbox is unavailable: {why}");
        }
        let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let top = scratch.path().canonicalize().unwrap();
        for dir in ["config", "pool", "open"] {
            std::fs::create_dir(top.join(dir)).unwrap();
        }
        Tree {
            _scratch: scratch,
            top,
        }
    }

    fn policy(&self) -> Policy {
        Policy {
            hidden: vec![self.top.join("pool")],
            read_only: vec![self.top.join("config/systemd")],
            ..Policy::default()
        }
    }

    fn placement(&self) -> Placement {
        Placement {
            pools: vec![self.top.join("pool")],
            parents: vec![self.top.join("config")],
        }
    }

    fn task(&self, name: &str) -> Command {
        let me = std::env::current_exe().unwrap();
        let mut cmd = command_placing(me, &self.policy(), &self.placement()).unwrap();
        as_task(&mut cmd, name, &self.top);
        cmd
    }

    fn sets(&self) -> usize {
        std::fs::read_dir(self.top.join("pool")).unwrap().count()
    }
}

fn as_task(cmd: &mut Command, name: &str, top: &Path) {
    cmd.args(["--exact", "--ignored", "--nocapture", "sandboxed"])
        .env(TASK, name)
        .env(TOP, top)
        .stdin(Stdio::null());
}

fn answer_of(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stdout);
    let answer = text.lines().find_map(|line| line.strip_prefix("ANSWER "));
    let answer = answer.unwrap_or_else(|| panic!("no answer: {out:?}"));
    answer.to_string()
}

fn wait_until(what: &str, holds: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !holds() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 0, or the error number.
fn mkdir(path: &Path) -> i32 {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: a NUL-terminated path that outlives the call.
    match unsafe { libc::mkdir(path.as_ptr(), 0o755) } {
        0 => 0,
        _ => std::io::Error::last_os_error().raw_os_error().unwrap(),
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn sandboxed() {
    let Ok(task) = std::env::var(TASK) else {
        return;
    };
    let top = PathBuf::from(std::env::var_os(TOP).unwrap());
    let answer = match task.as_str() {
        "many" => many(&top),
        "together" => together(&top),
        "two-disks" => two_disks(&top),
        "interrupted" => interrupted(&top),
        "nested" => nested(&top),
        "one" => mkdir(&top.join("config/inner")).to_string(),
        "speed" => speed(&top),
        "wait" => {
            std::fs::write(top.join("open/up"), "").unwrap();
            std::thread::sleep(Duration::from_secs(60));
            String::new()
        }
        other => panic!("no task {other}"),
    };
    println!("\nANSWER {answer}");
}

fn many(top: &Path) -> String {
    let made: Vec<i32> = (0..12)
        .map(|number| mkdir(&top.join(format!("config/tool-{number}"))))
        .collect();
    std::thread::sleep(Duration::from_millis(50));
    let again = mkdir(&top.join("config/tool-0"));
    let beside = mkdir(&top.join("open/tool"));
    format!("{made:?} {again} {beside}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_start_runs_out_of_spare_folders_and_then_acts_as_before() {
    let t = Tree::new();
    let answer = answer_of(&t.task("many").output().unwrap());
    let mut made = vec![0; 8];
    made.extend([libc::EACCES; 4]);
    assert_eq!(answer, format!("{made:?} {} 0", libc::EEXIST));
    assert!(!t.top.join("config/tool-8").exists());
}

fn two_disks(top: &Path) -> String {
    let other = PathBuf::from(std::env::var_os(OTHER).unwrap());
    let made = [top.join("config/tool"), other.join("tool")].map(|folder| {
        let error = mkdir(&folder);
        (error, std::fs::write(folder.join("file"), "").is_ok())
    });
    let file = std::fs::write(other.join("file"), "").is_ok();
    let spare = std::fs::write(other.join("pool/file"), "").is_ok();
    format!("{made:?} {file} {spare}")
}

const OTHER: &str = "LUCIDOS_TEST_OTHER";

/// The user runtime folder is a disk of its own, and it starts without a pool.
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn each_disk_has_a_pool_of_its_own() {
    use std::os::unix::fs::MetadataExt;
    let t = Tree::new();
    let scratch = tempfile::tempdir_in("/dev/shm").unwrap();
    let other = scratch.path().canonicalize().unwrap();
    let disk = |path: &Path| path.metadata().unwrap().dev();
    assert_ne!(disk(&other), disk(&t.top), "not verified");
    let mut policy = t.policy();
    policy
        .read_only
        .extend(["systemd", "pool"].map(|name| other.join(name)));
    let mut placement = t.placement();
    placement.pools.push(other.join("pool"));
    placement.parents.push(other.clone());
    let me = std::env::current_exe().unwrap();
    let mut cmd = command_placing(me, &policy, &placement).unwrap();
    as_task(&mut cmd, "two-disks", &t.top);
    let answer = answer_of(&cmd.env(OTHER, &other).output().unwrap());
    assert_eq!(answer, "[(0, true), (0, true)] false false");
    assert!(other.join("tool/file").exists());
}

/// Threads that all create the same folder. One does, and each can use it at once.
fn together(top: &Path) -> String {
    let mut wrong = Vec::new();
    for round in 0..8 {
        let folder = top.join(format!("config/shared-{round}"));
        let tries: Vec<_> = (0..8)
            .map(|number| {
                let folder = folder.clone();
                std::thread::spawn(move || {
                    let error = mkdir(&folder);
                    let wrote = std::fs::write(folder.join(number.to_string()), "").is_ok();
                    (error, wrote)
                })
            })
            .collect();
        let tries: Vec<_> = tries.into_iter().map(|t| t.join().unwrap()).collect();
        let made = tries.iter().filter(|(error, _)| *error == 0).count();
        let usable = tries
            .iter()
            .all(|(error, wrote)| *wrote && [0, libc::EEXIST].contains(error));
        if made != 1 || !usable {
            wrong.push(tries);
        }
    }
    format!("{wrong:?}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn callers_that_race_for_one_folder_can_all_use_it() {
    let t = Tree::new();
    assert_eq!(answer_of(&t.task("together").output().unwrap()), "[]");
}

extern "C" fn ignore_signal(_: libc::c_int) {}

/// Creates folders while another thread interrupts nearly every call.
fn interrupted(top: &Path) -> String {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);

    // SAFETY: the handler does nothing, and `action` outlives the call.
    let me = unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = ignore_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut());
        libc::gettid()
    };
    let interrupting = std::thread::spawn(move || {
        while !DONE.load(Ordering::Relaxed) {
            // SAFETY: a live thread of this process.
            unsafe { libc::syscall(libc::SYS_tgkill, std::process::id(), me, libc::SIGUSR1) };
            std::thread::sleep(Duration::from_micros(150));
        }
    });
    let made: Vec<i32> = (0..8)
        .map(|number| mkdir(&top.join(format!("config/tool-{number}"))))
        .collect();
    DONE.store(true, Ordering::Relaxed);
    interrupting.join().unwrap();
    format!("{made:?}")
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_signal_never_makes_a_new_folder_look_old() {
    for _ in 0..20 {
        let t = Tree::new();
        let answer = answer_of(&t.task("interrupted").output().unwrap());
        assert_eq!(answer, format!("{:?}", [0; 8]));
    }
}

/// Starts two sandboxes inside, shaped as for a trigger and for hook choices.
fn nested(top: &Path) -> String {
    let policy = |scope: Option<Vec<PathBuf>>| Policy {
        read_only: vec![top.join("config/other")],
        write_scope: scope,
        ..Policy::default()
    };
    let scopes = [
        None,
        Some(vec!["/dev".into()]),
        Some(vec![top.join("open"), "/dev".into()]),
    ];
    let inner = scopes.map(|scope| {
        let mut cmd = command(std::env::current_exe().unwrap(), &policy(scope)).unwrap();
        as_task(&mut cmd, "one", top);
        answer_of(&cmd.output().unwrap())
    });
    format!("{inner:?} {}", mkdir(&top.join("config/outer")))
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_nested_sandbox_gets_no_folder_from_the_outer_helper() {
    let t = Tree::new();
    let answer = answer_of(&t.task("nested").output().unwrap());
    let refused = [libc::EACCES; 3].map(|error| error.to_string());
    assert_eq!(answer, format!("{refused:?} 0"));
    assert!(!t.top.join("config/inner").exists());
    assert!(t.top.join("config/outer").is_dir());
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn spare_folders_go_with_the_command_or_with_the_next_start() {
    let t = Tree::new();
    assert!(t.task("one").status().unwrap().success());
    wait_until("spare folders were left behind", || t.sets() == 0);

    let mut child = t.task("wait").stdout(Stdio::null()).spawn().unwrap();
    wait_until("the command did not start", || {
        t.top.join("open/up").exists()
    });
    let children = format!("/proc/{0}/task/{0}/children", child.id());
    let supervisor = std::fs::read_to_string(children).unwrap();
    // SAFETY: the supervisor of a live child of this test.
    unsafe { libc::kill(supervisor.trim().parse().unwrap(), libc::SIGKILL) };
    child.wait().unwrap();
    assert_eq!(t.sets(), 1, "a killed supervisor tidies nothing");
    assert!(t.task("one").status().unwrap().success());
    wait_until("the next start left the old spares", || t.sets() == 0);
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

/// The usual time of one ordinary `mkdir`, in microseconds.
fn speed(top: &Path) -> String {
    let times = (0..500).map(|number| {
        let folder = top.join(format!("open/{number}"));
        let started = Instant::now();
        assert_eq!(mkdir(&folder), 0);
        started.elapsed()
    });
    median(times.collect()).as_micros().to_string()
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_start_with_spares_and_an_ordinary_folder_stay_quick() {
    const STARTS: usize = 200;
    let t = Tree::new();
    let time = |start: &dyn Fn() -> Command| {
        let times = (0..STARTS).map(|_| {
            let started = Instant::now();
            assert!(start().status().unwrap().success());
            started.elapsed()
        });
        median(times.collect())
    };
    let without = time(&|| command("/bin/true", &t.policy()).unwrap());
    let with = time(&|| command_placing("/bin/true", &t.policy(), &t.placement()).unwrap());
    let folder: u64 = answer_of(&t.task("speed").output().unwrap())
        .parse()
        .unwrap();
    println!("start: {without:?} without, {with:?} with spares. mkdir: {folder} µs");
    assert!(
        with < without + Duration::from_millis(5),
        "{without:?} {with:?}"
    );
    assert!(folder < 5_000, "{folder} µs");
}
