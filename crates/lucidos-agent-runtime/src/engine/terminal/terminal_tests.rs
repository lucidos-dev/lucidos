use super::*;
use crate::test_support::{seed_chat_thread, setup_test_db, teardown_test_db};
use std::ffi::OsString;
use std::time::{Duration, Instant};

struct Bench {
    pool: sqlx::PgPool,
    db: String,
    bus: crate::test_support::MockEventEmitter,
    registry: TerminalRegistry,
    workspace: tempfile::TempDir,
}

impl Bench {
    async fn new() -> Bench {
        let (pool, db) = setup_test_db().await;
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
        Bench {
            pool,
            db,
            bus,
            registry: TerminalRegistry::new(),
            workspace: tempfile::tempdir().unwrap(),
        }
    }

    fn spec(&self, thread_id: Uuid) -> OpenSpec {
        let home = self.workspace.path().as_os_str().to_owned();
        OpenSpec {
            thread_id,
            program: pty::login_shell(),
            cwd: self.workspace.path().to_owned(),
            env: vec![
                (OsString::from("HOME"), home.clone()),
                (OsString::from("ZDOTDIR"), home),
                (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
                (OsString::from("TERM"), OsString::from("dumb")),
            ],
            size: Size::DEFAULT,
            actor: None,
        }
    }

    async fn open(&self, thread_id: Uuid) -> Arc<Terminal> {
        self.open_spec(self.spec(thread_id)).await
    }

    async fn open_shell(&self, thread_id: Uuid, program: &Path) -> Arc<Terminal> {
        let spec = OpenSpec {
            program: program.to_owned(),
            ..self.spec(thread_id)
        };
        self.open_spec(spec).await
    }

    async fn open_spec(&self, spec: OpenSpec) -> Arc<Terminal> {
        self.registry
            .open(&self.bus, self.workspace.path(), spec, || async { true })
            .await
            .expect("open")
    }

    async fn count(&self, thread_id: Uuid, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2")
            .bind(thread_id)
            .bind(event_type)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn exit_cause(&self, thread_id: Uuid) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let cause: Option<String> = sqlx::query_scalar(
                "SELECT payload->>'cause' FROM events WHERE thread_id = $1 AND event_type = 'TerminalExited'",
            )
            .bind(thread_id)
            .fetch_optional(&self.pool)
            .await
            .unwrap();
            if cause.is_some() {
                return cause;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        None
    }

    async fn finish(self) {
        self.registry.teardown(Duration::from_secs(5)).await;
        self.pool.close().await;
        teardown_test_db(&self.db).await;
    }
}

/// INVARIANT: A failed test must still end its shells. The runtime waits for
/// each shell's `child.wait()` on drop, so a live shell hangs the test binary.
impl Drop for Bench {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        for session in recorded_sessions(self.workspace.path()) {
            pty::signal_group(session, libc::SIGKILL);
        }
    }
}

/// An open held at its last step, after the shell started and before the
/// terminal is published.
struct HeldOpen {
    request: tokio::task::JoinHandle<Result<Arc<Terminal>, OpenError>>,
    release: Arc<tokio::sync::Semaphore>,
    session: u32,
}

impl HeldOpen {
    async fn start(bench: &Bench, thread_id: Uuid) -> HeldOpen {
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let reached = Arc::new(tokio::sync::Semaphore::new(0));
        let switch_on = {
            let (release, reached) = (release.clone(), reached.clone());
            move || {
                let (release, reached) = (release.clone(), reached.clone());
                async move {
                    reached.add_permits(1);
                    release.acquire().await.unwrap().forget();
                    true
                }
            }
        };
        let (registry, bus) = (bench.registry.clone(), bench.bus.clone());
        let workspace = bench.workspace.path().to_owned();
        let spec = bench.spec(thread_id);
        let request =
            tokio::spawn(async move { registry.open(&bus, &workspace, spec, switch_on).await });
        tokio::time::timeout(Duration::from_secs(10), reached.acquire())
            .await
            .expect("the open never reached its last step")
            .unwrap()
            .forget();
        HeldOpen {
            request,
            release,
            session: recorded_session(bench.workspace.path()),
        }
    }

    fn release(&self) {
        self.release.add_permits(1);
    }
}

/// The process id in each sidecar of the workspace.
fn recorded_sessions(workspace: &Path) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(workspace.join(".lucidos/terminals")) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| std::fs::read(entry.ok()?.path()).ok())
        .filter_map(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())
        .filter_map(|sidecar| u32::try_from(sidecar["pid"].as_u64()?).ok())
        .collect()
}

fn recorded_session(workspace: &Path) -> u32 {
    let sessions = recorded_sessions(workspace);
    assert_eq!(sessions.len(), 1, "expected one running shell");
    sessions[0]
}

async fn assert_session_ends(session: u32, limit: Duration) {
    let deadline = Instant::now() + limit;
    while !pty::session_members(session).is_empty() {
        if Instant::now() >= deadline {
            pty::kill_session(session);
            panic!("the shell outlived its end");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn read_until(attachment: &mut Attachment, needle: &str) -> String {
    let mut seen = match &attachment.catch_up {
        CatchUp::Bytes { data, .. } | CatchUp::Reset { data, .. } => data.clone(),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !String::from_utf8_lossy(&seen).contains(needle) {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "never saw {needle:?} in {:?}",
            String::from_utf8_lossy(&seen)
        );
        match tokio::time::timeout(left, attachment.output.recv()).await {
            Ok(Ok(Output::Bytes { data, .. })) => seen.extend_from_slice(&data),
            Ok(Ok(Output::Exited(_))) => break,
            Ok(Ok(Output::Resized { .. } | Output::Attachments { .. })) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&seen).into_owned()
}

#[tokio::test]
async fn two_opens_of_one_thread_share_one_terminal() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let (a, b) = tokio::join!(bench.open(thread_id), bench.open(thread_id));
    assert_eq!(a.id, b.id);
    assert_eq!(bench.count(thread_id, "TerminalOpened").await, 1);
    bench.finish().await;
}

#[tokio::test]
async fn the_shell_outlives_its_last_attachment_and_a_resume_is_exact() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut first = terminal.attach(None);
    terminal.write(b"echo fi''rst\n").unwrap();
    read_until(&mut first, "first").await;
    let held = terminal.ring.lock().unwrap().end();
    drop(first);
    assert_eq!(terminal.attachment_count(), 0);
    terminal.write(b"echo sec''ond\n").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        pty::is_alive(terminal.pid()),
        "dropping every attachment ended the shell"
    );
    let mut again = terminal.attach(Some(held));
    assert!(matches!(again.catch_up, CatchUp::Bytes { offset, .. } if offset == held));
    let text = read_until(&mut again, "second").await;
    assert!(
        !text.contains("first"),
        "the resume repeated bytes: {text:?}"
    );
    bench.finish().await;
}

#[tokio::test]
async fn ending_a_terminal_leaves_no_process_in_its_session() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut view = terminal.attach(None);
    terminal
        .write(b"trap '' HUP; (trap '' HUP; sleep 120) & echo bac''kground\n")
        .unwrap();
    read_until(&mut view, "background").await;
    let session = terminal.pid();
    assert!(
        bench
            .registry
            .end(thread_id, TerminalExitCause::Killed)
            .await
    );
    assert_eq!(bench.exit_cause(thread_id).await.as_deref(), Some("killed"));
    let deadline = Instant::now() + END_GRACE + Duration::from_secs(5);
    while !pty::session_members(session).is_empty() {
        assert!(
            Instant::now() < deadline,
            "a session member survived the end"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!bench.registry.has_live(thread_id).await);
    bench.finish().await;
}

#[tokio::test]
async fn teardown_sweeps_a_session_still_waiting_out_its_end_grace() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut view = terminal.attach(None);
    terminal
        .write(b"trap '' HUP; (trap '' HUP; sleep 120) & echo bac''kground\n")
        .unwrap();
    read_until(&mut view, "background").await;
    let session = terminal.pid();
    assert!(
        bench
            .registry
            .end(thread_id, TerminalExitCause::Killed)
            .await
    );
    bench.registry.teardown(Duration::from_secs(3)).await;
    // A killed job can linger as a zombie until its new parent reaps it.
    let deadline = Instant::now() + Duration::from_secs(1);
    while !pty::session_members(session).is_empty() {
        assert!(
            Instant::now() < deadline,
            "teardown left the graced session alive"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bench.finish().await;
}

#[tokio::test]
async fn a_shell_that_exits_by_itself_records_exited_and_signals_nothing() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut view = terminal.attach(None);
    let marker = bench.workspace.path().join("survivor.pid");
    // The outer `sh -c` keeps the job out of the login shell's job table, so
    // zsh's running-jobs warning cannot refuse the `exit`.
    let command = format!(
        "sh -c \"nohup sh -c 'echo \\$\\$ > {}; exec sleep 30' </dev/null >/dev/null 2>&1 &\"; echo st''arted\n",
        marker.display()
    );
    terminal.write(command.as_bytes()).unwrap();
    read_until(&mut view, "started").await;
    terminal.write(b"exit\n").unwrap();
    assert_eq!(bench.exit_cause(thread_id).await.as_deref(), Some("exited"));
    let deadline = Instant::now() + Duration::from_secs(10);
    let survivor: u32 = loop {
        if let Some(pid) = std::fs::read_to_string(&marker)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "the nohup job never wrote its pid"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(pty::is_alive(survivor), "a natural exit killed a nohup job");
    // SAFETY: the test's own grandchild.
    unsafe { libc::kill(survivor as libc::pid_t, libc::SIGKILL) };
    bench.finish().await;
}

#[tokio::test]
async fn a_switch_turned_off_during_the_spawn_ends_the_new_shell() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let result = bench
        .registry
        .open(
            &bench.bus,
            bench.workspace.path(),
            bench.spec(thread_id),
            || async { false },
        )
        .await;
    assert!(matches!(result, Err(OpenError::Disabled)));
    assert!(!bench.registry.has_live(thread_id).await);
    assert_eq!(
        bench.exit_cause(thread_id).await.as_deref(),
        Some("disabled")
    );
    bench.finish().await;
}

#[tokio::test]
async fn an_archive_during_the_spawn_ends_the_new_shell() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let registry = bench.registry.clone();
    let result = bench
        .registry
        .open(
            &bench.bus,
            bench.workspace.path(),
            bench.spec(thread_id),
            move || {
                let registry = registry.clone();
                async move {
                    assert!(registry.end(thread_id, TerminalExitCause::Archived).await);
                    true
                }
            },
        )
        .await;
    assert!(result.is_ok());
    assert!(!bench.registry.has_live(thread_id).await);
    assert_eq!(
        bench.exit_cause(thread_id).await.as_deref(),
        Some("archived")
    );
    bench.finish().await;
}

#[tokio::test]
async fn a_canceled_open_still_finishes_and_the_shell_stays_under_control() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let held = HeldOpen::start(&bench, thread_id).await;
    held.request.abort();
    held.release();
    let again = tokio::time::timeout(Duration::from_secs(10), bench.open(thread_id)).await;
    let Ok(terminal) = again else {
        pty::kill_session(held.session);
        panic!("the canceled open still blocks the thread's terminal");
    };
    assert_eq!(
        terminal.pid(),
        held.session,
        "the next open finds the shell"
    );
    assert!(
        bench
            .registry
            .end(thread_id, TerminalExitCause::Archived)
            .await
    );
    assert_session_ends(held.session, END_GRACE + Duration::from_secs(5)).await;
    bench.finish().await;
}

#[tokio::test]
async fn an_open_canceled_before_its_shell_starts_leaves_no_stuck_slot() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    {
        let open = bench.open(thread_id);
        tokio::pin!(open);
        assert!(futures::poll!(open.as_mut()).is_pending());
    }
    tokio::time::timeout(Duration::from_secs(10), bench.open(thread_id))
        .await
        .expect("the canceled open still blocks the thread's terminal");
    bench.finish().await;
}

#[tokio::test]
async fn the_off_switch_reaches_a_shell_that_is_still_opening() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let held = HeldOpen::start(&bench, thread_id).await;
    held.request.abort();
    bench.registry.end_all(TerminalExitCause::Disabled).await;
    held.release();
    assert_session_ends(held.session, END_GRACE + Duration::from_secs(5)).await;
    assert_eq!(
        bench.exit_cause(thread_id).await.as_deref(),
        Some("disabled")
    );
    bench.finish().await;
}

#[tokio::test]
async fn an_engine_stop_kills_a_shell_that_is_still_opening() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let held = HeldOpen::start(&bench, thread_id).await;
    bench.registry.teardown(Duration::from_secs(1)).await;
    assert_session_ends(held.session, Duration::from_secs(1)).await;
    held.release();
    assert!(held.request.await.unwrap().is_err());
    assert!(!bench.registry.has_live(thread_id).await);
    bench.finish().await;
}

#[tokio::test]
async fn an_open_after_an_engine_stop_began_starts_no_shell() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    bench.registry.teardown(Duration::from_secs(1)).await;
    let refused = bench
        .registry
        .open(
            &bench.bus,
            bench.workspace.path(),
            bench.spec(thread_id),
            || async { true },
        )
        .await;
    assert!(matches!(refused, Err(OpenError::EngineStopping)));
    assert_eq!(bench.count(thread_id, "TerminalOpened").await, 0);
    bench.finish().await;
}

#[tokio::test]
async fn an_open_that_panics_ends_its_shell_and_frees_the_slot() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let (registry, bus) = (bench.registry.clone(), bench.bus.clone());
    let workspace = bench.workspace.path().to_owned();
    let spec = bench.spec(thread_id);
    let (started, session) = std::sync::mpsc::channel();
    let broken = tokio::spawn(async move {
        let folder = workspace.clone();
        registry
            .open(&bus, &workspace, spec, move || {
                started.send(recorded_session(&folder)).unwrap();
                async { panic!("a broken read") }
            })
            .await
    });
    assert!(!matches!(broken.await, Ok(Ok(_))));
    let session = session.recv().unwrap();
    assert_session_ends(session, END_GRACE + Duration::from_secs(5)).await;
    tokio::time::timeout(Duration::from_secs(10), bench.open(thread_id))
        .await
        .expect("the broken open still blocks the thread's terminal");
    bench.finish().await;
}

#[tokio::test]
async fn a_suggestion_is_typed_at_the_prompt_and_never_run() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut view = terminal.attach(None);
    terminal.write(b"echo re''ady\n").unwrap();
    read_until(&mut view, "ready").await;
    let marker = bench.workspace.path().join("ran");
    let command = format!("touch {}", marker.display());
    terminal.type_suggestion(&command).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!marker.exists(), "the suggestion ran without Enter");
    terminal.write(b"\x15sleep 30\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while terminal.shell_in_foreground() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(terminal.type_suggestion("ls"), Err(TypeError::Busy));
    assert!(matches!(
        terminal.type_suggestion("ls\nrm -rf /"),
        Err(TypeError::Refused(suggestion::Refusal::Unprintable))
    ));
    bench.finish().await;
}

/// Start a program that reads nothing, and wait until it holds the terminal.
async fn start_deaf_program(terminal: &Terminal) {
    terminal.write(b"sleep 60\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while terminal.shell_in_foreground() {
        assert!(Instant::now() < deadline, "sleep never took the foreground");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Shell lines that each leave a file in `folder`, `bytes` long or a little more.
fn marking_paste(folder: &Path, bytes: usize) -> Vec<u8> {
    let mut paste = String::new();
    while paste.len() < bytes {
        paste.push_str(&format!("touch {}/mark{}\n", folder.display(), paste.len()));
    }
    paste.into_bytes()
}

async fn await_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(Instant::now() < deadline, "{} never came", path.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn input_for_a_busy_shell_never_holds_the_caller() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    start_deaf_program(&terminal).await;
    let (done, returned) = std::sync::mpsc::channel();
    let writer = terminal.clone();
    std::thread::spawn(move || {
        let _ = writer.write(&b"a\n".repeat(150 * 1024));
        let _ = done.send(());
    });
    let returned =
        tokio::task::spawn_blocking(move || returned.recv_timeout(Duration::from_secs(3)))
            .await
            .unwrap();
    assert!(returned.is_ok(), "the caller waited for the shell");
    assert_eq!(terminal.type_suggestion("ls"), Err(TypeError::Busy));
    bench.finish().await;
}

/// Paste many lines raw, ending each with `line_end`, and check every one ran.
async fn assert_a_raw_paste_runs_whole(bench: &Bench, terminal: &Terminal, line_end: u8) {
    let folder = bench.workspace.path().join("marks");
    std::fs::create_dir(&folder).unwrap();
    let mut paste = marking_paste(&folder, 20 * 1024);
    let lines = paste.iter().filter(|&&byte| byte == b'\n').count();
    let finished = bench.workspace.path().join("finished");
    paste.extend(format!("touch {}\n", finished.display()).as_bytes());
    for byte in paste.iter_mut().filter(|byte| **byte == b'\n') {
        *byte = line_end;
    }
    terminal.write(&paste).unwrap();
    await_file(&finished).await;
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), lines);
}

#[tokio::test]
async fn a_large_raw_paste_reaches_the_login_shell_whole() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    assert_a_raw_paste_runs_whole(&bench, &terminal, b'\n').await;
    bench.finish().await;
}

/// The bytes xterm sends for a paste end each line with CR. Bash reads
/// ahead and discards what it read, and macOS bash never brackets a paste.
#[tokio::test]
async fn a_paste_as_xterm_sends_it_reaches_bash_whole() {
    let bash = Path::new("/bin/bash");
    let program = if bash.exists() {
        bash
    } else {
        Path::new("/bin/sh")
    };
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open_shell(thread_id, program).await;
    assert_a_raw_paste_runs_whole(&bench, &terminal, b'\r').await;
    bench.finish().await;
}

/// With `min 8 time 0`, a read sees nothing until eight bytes wait, so the
/// writer must not hold the second line until the first is read.
#[tokio::test]
async fn a_raw_paste_reaches_a_program_that_reads_eight_bytes_at_a_time() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut view = terminal.attach(None);
    let got = bench.workspace.path().join("got");
    let command = format!(
        "stty -icanon -echo min 8 time 0; echo re''ady; head -c 8 > {0}.part; stty sane; mv {0}.part {0}\n",
        got.display()
    );
    terminal.write(command.as_bytes()).unwrap();
    read_until(&mut view, "ready").await;
    terminal.write(b"abc\rdef\r").unwrap();
    await_file(&got).await;
    assert_eq!(std::fs::read(&got).unwrap(), b"abc\ndef\n");
    bench.finish().await;
}

#[tokio::test]
async fn ctrl_z_stops_a_program_that_reads_nothing_and_drops_the_waiting_paste() {
    const CTRL_Z: u8 = 0x1a;
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let folder = bench.workspace.path().join("marks");
    std::fs::create_dir(&folder).unwrap();
    start_deaf_program(&terminal).await;
    let paste = format!("touch {0}/one\rtouch {0}/two\r", folder.display());
    terminal.write(paste.as_bytes()).unwrap();
    terminal.write(&[CTRL_Z]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !terminal.shell_in_foreground() {
        assert!(
            Instant::now() < deadline,
            "Ctrl-Z never stopped the program"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let alive = bench.workspace.path().join("alive");
    write_when_ready(&terminal, &format!("touch {}\n", alive.display())).await;
    await_file(&alive).await;
    assert_eq!(
        std::fs::read_dir(&folder).unwrap().count(),
        0,
        "a line of the paste ran after the Ctrl-Z"
    );
    bench.finish().await;
}

/// Type `line` once the terminal takes input again.
async fn write_when_ready(terminal: &Terminal, line: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while terminal.write(line.as_bytes()).is_err() {
        assert!(Instant::now() < deadline, "the terminal never took input");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn ctrl_c_drops_a_waiting_paste_and_leaves_a_working_shell() {
    for size in [2 * 1024, 8 * 1024, 105 * 1024] {
        let bench = Bench::new().await;
        let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
        let terminal = bench.open(thread_id).await;
        let folder = bench.workspace.path().join("marks");
        std::fs::create_dir(&folder).unwrap();
        start_deaf_program(&terminal).await;
        terminal.write(&marking_paste(&folder, size)).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        terminal.write(b"\x03").unwrap();
        let alive = bench.workspace.path().join("alive");
        write_when_ready(&terminal, &format!("touch {}\n", alive.display())).await;
        await_file(&alive).await;
        assert_eq!(
            std::fs::read_dir(&folder).unwrap().count(),
            0,
            "a line of the {size} byte paste ran"
        );
        bench.finish().await;
    }
}

#[tokio::test]
async fn a_program_that_reads_ctrl_c_as_a_key_gets_it_in_order() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut view = terminal.attach(None);
    let got = bench.workspace.path().join("got");
    let command = format!(
        "stty raw -echo; echo re''ady; head -c 3 > {0}.part; stty sane; mv {0}.part {0}\n",
        got.display()
    );
    terminal.write(command.as_bytes()).unwrap();
    read_until(&mut view, "ready").await;
    for key in [b"a", b"\x03", b"b"] {
        terminal.write(key).unwrap();
    }
    await_file(&got).await;
    assert_eq!(std::fs::read(&got).unwrap(), b"a\x03b");
    bench.finish().await;
}

#[tokio::test]
async fn no_terminal_byte_reaches_the_events_table() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut view = terminal.attach(None);
    terminal.write(b"echo zq''xmarker\n").unwrap();
    read_until(&mut view, "zqxmarker").await;
    bench
        .registry
        .end(thread_id, TerminalExitCause::Killed)
        .await;
    bench.exit_cause(thread_id).await;
    let leaked: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE payload::text LIKE '%zqx%'")
            .fetch_one(&bench.pool)
            .await
            .unwrap();
    assert_eq!(leaked, 0);
    bench.finish().await;
}

#[tokio::test]
async fn teardown_ends_every_terminal_within_the_wait() {
    let bench = Bench::new().await;
    let one = seed_chat_thread(&bench.bus, "one").await;
    let two = seed_chat_thread(&bench.bus, "two").await;
    bench.open(one).await;
    bench.open(two).await;
    assert_eq!(bench.registry.teardown(Duration::from_secs(3)).await, 2);
    assert!(bench.registry.is_empty().await);
    assert_eq!(
        bench.exit_cause(one).await.as_deref(),
        Some("engine-stopped")
    );
    bench.finish().await;
}

#[tokio::test]
async fn the_workspace_cap_refuses_one_terminal_too_many() {
    let bench = Bench::new().await;
    for n in 0..WORKSPACE_CAP {
        let thread_id = seed_chat_thread(&bench.bus, &format!("t{n}")).await;
        bench.open(thread_id).await;
    }
    let extra = seed_chat_thread(&bench.bus, "extra").await;
    let refused = bench
        .registry
        .open(
            &bench.bus,
            bench.workspace.path(),
            bench.spec(extra),
            || async { true },
        )
        .await;
    assert!(matches!(refused, Err(OpenError::CapReached)));
    bench.finish().await;
}

#[tokio::test]
async fn a_slow_attachment_redraws_while_a_fast_one_stays_current() {
    let bench = Bench::new().await;
    let thread_id = seed_chat_thread(&bench.bus, "terminal").await;
    let terminal = bench.open(thread_id).await;
    let mut fast = terminal.attach(None);
    let mut slow = terminal.attach(None);
    let mut expected = match &fast.catch_up {
        CatchUp::Bytes { offset, data } | CatchUp::Reset { offset, data } => {
            offset + data.len() as u64
        }
    };
    // One small round at a time, each read in full by the fast attachment,
    // until the unread slow one holds more than the channel keeps.
    let mut round = 0;
    while slow.output.len() <= BROADCAST_CHUNKS {
        round += 1;
        assert!(round < 2000, "the slow attachment never filled its channel");
        let marker = format!("round{round}.");
        terminal
            .write(format!("echo round{round}''.\n").as_bytes())
            .unwrap();
        let mut tail = Vec::new();
        while !String::from_utf8_lossy(&tail).contains(&marker) {
            tail.extend_from_slice(&next_bytes(&mut fast, &mut expected).await);
        }
    }
    assert!(
        matches!(
            slow.output.recv().await,
            Err(broadcast::error::RecvError::Lagged(_))
        ),
        "the slow attachment never read, so it lagged"
    );
    let CatchUp::Reset { offset, data } = slow.redraw() else {
        panic!("a lagged attachment redraws from the ring");
    };
    let redrawn_to = offset + data.len() as u64;
    while expected < redrawn_to {
        next_bytes(&mut fast, &mut expected).await;
    }
    assert_eq!(redrawn_to, expected, "the redraw ends where the stream is");
    bench.finish().await;
}

/// The next output chunk, which must start exactly at `expected`.
async fn next_bytes(attachment: &mut Attachment, expected: &mut u64) -> Arc<[u8]> {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), attachment.output.recv()).await {
            Ok(Ok(Output::Bytes { offset, data })) => {
                assert_eq!(offset, *expected, "the fast attachment saw a gap");
                *expected += data.len() as u64;
                return data;
            }
            Ok(Ok(_)) => {}
            other => panic!("the fast attachment fell behind: {other:?}"),
        }
    }
}
