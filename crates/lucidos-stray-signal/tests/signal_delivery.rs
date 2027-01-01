//! Delivery scenarios for the SIGTERM recorder, run in order in one process.
//! The main thread blocks SIGTERM between scenarios. Helper threads inherit
//! that mask, so each scenario picks the thread that takes a delivery.

use lucidos_stray_signal::{attribute, install_sigterm, swap_wake_fd, ChainOutcome, Watch};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

type Scenario = (&'static str, fn(&'static Watch));

const PARENT_ROLE_ENV: &str = "STRAY_SIGNAL_TEST_PARENT_OF";

fn main() {
    if let Ok(target) = std::env::var(PARENT_ROLE_ENV) {
        run_as_named_parent(&target);
        return;
    }
    set_sigterm_blocked(true);
    let watch = install_sigterm().expect("install the recorder");
    let scenarios: [Scenario; 9] = [
        (
            "sigterm leaves the process running",
            sigterm_leaves_the_process_running,
        ),
        (
            "an eager consumer drains its record",
            eager_consumer_drains_its_record,
        ),
        (
            "a full pipe never blocks the handler",
            a_full_pipe_never_blocks_the_handler,
        ),
        (
            "a lost wake drains within the backstop",
            a_lost_wake_drains_within_the_backstop,
        ),
        ("two senders fill two slots", two_senders_fill_two_slots),
        (
            "a short-lived sender names its parent",
            short_lived_sender_names_its_parent,
        ),
        (
            "a reaped sender reads sender_gone",
            a_reaped_sender_reads_sender_gone,
        ),
        (
            "a full ring counts its overflow",
            a_full_ring_counts_its_overflow,
        ),
        (
            "the handler survives contention",
            handler_survives_contention,
        ),
    ];
    for (name, scenario) in scenarios {
        watch.drain();
        scenario(watch);
        println!("ok: {name}");
    }
    println!("{} scenarios passed", scenarios.len());
}

fn set_sigterm_blocked(blocked: bool) {
    // SAFETY: a mask built on this stack, applied to the calling thread.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        let how = if blocked {
            libc::SIG_BLOCK
        } else {
            libc::SIG_UNBLOCK
        };
        assert_eq!(libc::pthread_sigmask(how, &set, std::ptr::null_mut()), 0);
    }
}

fn with_delivery<T>(run: impl FnOnce() -> T) -> T {
    set_sigterm_blocked(false);
    let out = run();
    set_sigterm_blocked(true);
    out
}

fn own_pid() -> i32 {
    std::process::id() as i32
}

fn kill_self() {
    // SAFETY: signals this process, whose SIGTERM handler is installed.
    assert_eq!(unsafe { libc::kill(own_pid(), libc::SIGTERM) }, 0);
}

fn raise_sigterm() {
    // SAFETY: signals the calling thread, which takes it before returning.
    assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
}

/// `linger` keeps the sender alive past delivery. Without it, the kernel
/// may reap the sender before the handler runs, because this process is
/// the sender's parent.
fn kill_from_child(linger: &str) -> i32 {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(format!("kill -TERM {}; sleep {linger}", own_pid()))
        .spawn()
        .expect("spawn the sender");
    let pid = child.id() as i32;
    assert!(child.wait().expect("reap the sender").success());
    pid
}

fn sigterm_leaves_the_process_running(watch: &'static Watch) {
    with_delivery(kill_self);
    let drained = watch.drain();
    assert_eq!(drained.records.len(), 1);
    assert_eq!(drained.records[0].sender_pid, own_pid());
    assert_eq!(drained.records[0].signal, libc::SIGTERM);
}

fn eager_consumer_drains_its_record(watch: &'static Watch) {
    let (tx, rx) = mpsc::channel();
    let consumer = std::thread::spawn(move || {
        tx.send(watch.wait(Duration::from_secs(30))).unwrap();
    });
    std::thread::sleep(Duration::from_millis(50));
    let sent = Instant::now();
    with_delivery(kill_self);
    let drained = rx.recv_timeout(Duration::from_secs(5)).expect("woken");
    consumer.join().unwrap();
    assert!(
        sent.elapsed() < Duration::from_millis(900),
        "a pipe wake, not a timeout"
    );
    assert_eq!(drained.records.len(), 1, "published before the wake");
}

fn a_full_pipe_never_blocks_the_handler(watch: &'static Watch) {
    let wake_fd = swap_wake_fd(-1);
    swap_wake_fd(wake_fd);
    let byte = 1u8;
    // SAFETY: writes to the recorder's own non-blocking pipe until it fills.
    while unsafe { libc::write(wake_fd, (&byte as *const u8).cast(), 1) } == 1 {}
    with_delivery(|| (0..3).for_each(|_| raise_sigterm()));
    let drained = watch.drain();
    assert_eq!(drained.records.len(), 3);
    assert_eq!(
        drained.wake_failures, 0,
        "a full pipe means a wake is pending"
    );
}

fn a_lost_wake_drains_within_the_backstop(watch: &'static Watch) {
    let wake_fd = swap_wake_fd(-1);
    let (tx, rx) = mpsc::channel();
    let consumer = std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let drained = watch.wait(Duration::from_secs(1));
            if !drained.records.is_empty() {
                tx.send(drained).unwrap();
                return;
            }
        }
    });
    with_delivery(raise_sigterm);
    let drained = rx.recv_timeout(Duration::from_secs(5)).expect("drained");
    consumer.join().unwrap();
    swap_wake_fd(wake_fd);
    assert_eq!(drained.records.len(), 1);
    assert_eq!(drained.wake_failures, 1);
}

fn two_senders_fill_two_slots(watch: &'static Watch) {
    let senders = with_delivery(|| [kill_from_child("0.3"), kill_from_child("0.3")]);
    let drained = watch.drain();
    let mut pids: Vec<i32> = drained.records.iter().map(|r| r.sender_pid).collect();
    pids.sort_unstable();
    let mut expected = senders.to_vec();
    expected.sort_unstable();
    assert_eq!(pids, expected);
    for attributed in attribute(drained) {
        let chain = &attributed.record.chain;
        assert_eq!(chain.outcome, ChainOutcome::Resolved);
        assert_eq!(chain.hops[0].parent_pid, Some(own_pid()));
    }
}

const OPAQUE_FIXTURE: &str = "opaque-fixture-7f3a91";

/// The `sh` sender exits at once. The parent reaps it half a second later,
/// so the handler meets an exited sender, as a busy host often does.
fn run_as_named_parent(target: &str) {
    let mut sender = Command::new("sh")
        .arg("-c")
        .arg(format!("kill -TERM {target}"))
        .spawn()
        .expect("run the sender");
    std::thread::sleep(Duration::from_millis(500));
    sender.wait().expect("reap the sender");
    std::thread::sleep(Duration::from_millis(500));
}

fn short_lived_sender_names_its_parent(watch: &'static Watch) {
    let dir = tempfile::tempdir().unwrap();
    let parent_exe = dir.path().join("stray-parent");
    std::fs::copy(std::env::current_exe().unwrap(), &parent_exe).unwrap();
    let mut parent = Command::new(&parent_exe)
        .arg(OPAQUE_FIXTURE)
        .env(PARENT_ROLE_ENV, own_pid().to_string())
        .spawn()
        .expect("spawn the named parent");
    let parent_pid = parent.id() as i32;
    let drained = with_delivery(|| {
        let start = Instant::now();
        let mut drained = watch.drain();
        while drained.records.is_empty() && start.elapsed() < Duration::from_secs(5) {
            drained = watch.wait(Duration::from_millis(100));
        }
        drained
    });
    let attributed = attribute(drained);
    parent.wait().unwrap();
    assert_eq!(attributed.len(), 1);
    let record = &attributed[0].record;
    assert_ne!(record.sender_pid, parent_pid);
    assert_eq!(record.chain.outcome, ChainOutcome::Resolved);
    let hop = &record.chain.hops[1];
    assert_eq!(hop.pid, parent_pid);
    assert_eq!(hop.name.as_deref(), Some("stray-parent"));
    assert!(hop.exe.as_deref().unwrap_or("").ends_with("stray-parent"));
    let persisted = serde_json::to_string(record).unwrap();
    assert!(
        !persisted.contains(OPAQUE_FIXTURE),
        "argv never reaches the record"
    );
    assert!(
        attributed[0]
            .argv
            .iter()
            .any(|hop| hop.pid == parent_pid && hop.argv.contains(OPAQUE_FIXTURE)),
        "argv stays available for the local log"
    );
}

fn a_reaped_sender_reads_sender_gone(watch: &'static Watch) {
    let sender = kill_from_child("0");
    with_delivery(|| {});
    let attributed = attribute(watch.drain());
    assert_eq!(attributed.len(), 1);
    assert_eq!(attributed[0].record.sender_pid, sender);
    assert_eq!(attributed[0].record.chain.outcome, ChainOutcome::SenderGone);
}

fn a_full_ring_counts_its_overflow(watch: &'static Watch) {
    with_delivery(|| (0..11).for_each(|_| raise_sigterm()));
    let drained = watch.drain();
    assert_eq!(drained.records.len(), 8);
    assert_eq!(drained.overflow, 3);
    let attributed = attribute(drained);
    assert_eq!(attributed[0].record.overflow, 3);
    assert!(attributed.iter().skip(1).all(|a| a.record.overflow == 0));
    assert!(attributed
        .iter()
        .all(|a| a.record.merged_deliveries_possible));
}

fn handler_survives_contention(watch: &'static Watch) {
    let done = Arc::new(AtomicBool::new(false));
    let log_lock = Arc::new(Mutex::new(Vec::<String>::new()));
    let watchdog_done = done.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(30));
        if !watchdog_done.load(Ordering::SeqCst) {
            eprintln!("deadlock: the handler stalled under contention");
            std::process::abort();
        }
    });
    let unblocked = Arc::new(Barrier::new(5));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let done = done.clone();
            let log_lock = log_lock.clone();
            let unblocked = unblocked.clone();
            std::thread::spawn(move || {
                set_sigterm_blocked(false);
                unblocked.wait();
                while !done.load(Ordering::SeqCst) {
                    let mut held = log_lock.lock().unwrap();
                    held.push("x".repeat(64));
                    if held.len() > 1024 {
                        held.clear();
                    }
                }
            })
        })
        .collect();
    let consumer = std::thread::spawn(move || {
        let start = Instant::now();
        let mut records = 0;
        while records == 0 && start.elapsed() < Duration::from_secs(10) {
            records += watch.wait(Duration::from_millis(50)).records.len();
        }
        records
    });
    unblocked.wait();
    for _ in 0..500 {
        kill_self();
        std::thread::yield_now();
    }
    let records = consumer.join().unwrap();
    done.store(true, Ordering::SeqCst);
    workers.into_iter().for_each(|w| w.join().unwrap());
    assert!(records > 0);
}
