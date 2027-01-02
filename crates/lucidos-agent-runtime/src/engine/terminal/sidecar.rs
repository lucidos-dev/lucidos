use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::environment::TERMINAL_ID_VAR;
use crate::runtime::{agent_run_marker, pty};

/// The `reason` slug a refusal carries while the switch is off. A client
/// shows the off state for it, never a retry.
pub const DISABLED_REASON: &str = "terminal-disabled";

/// Whether the workspace has the thread terminal turned on. Read from the
/// store on every call, so a flip binds the next request.
pub async fn switch_is_on(pool: &sqlx::PgPool) -> bool {
    crate::core::prefs::TERMINAL_ENABLED.read(pool).await
}

/// The latest bracketed-paste switch in `data`, keeping a short tail so a
/// sequence split across two reads still counts.
pub fn bracketed_paste_change(tail: &mut Vec<u8>, data: &[u8]) -> Option<bool> {
    const ON: &[u8] = b"\x1b[?2004h";
    const OFF: &[u8] = b"\x1b[?2004l";
    let mut window = std::mem::take(tail);
    window.extend_from_slice(data);
    let last = |needle: &[u8]| window.windows(needle.len()).rposition(|w| w == needle);
    let change = match (last(ON), last(OFF)) {
        (Some(on), Some(off)) => Some(on > off),
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        (None, None) => None,
    };
    let keep = window.len().saturating_sub(ON.len() - 1);
    *tail = window.split_off(keep);
    change
}

fn sidecar_dir(workspace: &Path) -> PathBuf {
    workspace.join(".lucidos").join("terminals")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Sidecar {
    thread_id: Uuid,
    pid: u32,
    /// The shell's `pty::start_mark`. Absent in a record an older engine wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started: Option<String>,
}

/// Record a live shell so boot recovery can sweep it after a crash.
pub fn write_sidecar(workspace: &Path, terminal_id: Uuid, thread_id: Uuid, pid: u32) {
    let dir = sidecar_dir(workspace);
    let written = std::fs::create_dir_all(&dir).and_then(|()| {
        let record = Sidecar {
            thread_id,
            pid,
            started: pty::start_mark(pid),
        };
        let body = serde_json::to_vec(&record).map_err(std::io::Error::other)?;
        std::fs::write(dir.join(format!("{terminal_id}.json")), body)
    });
    if let Err(e) = written {
        crate::log!(
            "[Terminal] could not write the sidecar for {}: {}",
            terminal_id,
            lucidos_diagnostic_log::private(e.to_string())
        );
    }
}

pub fn remove_sidecar(workspace: &Path, terminal_id: Uuid) {
    let path = sidecar_dir(workspace).join(format!("{terminal_id}.json"));
    if let Err(e) = std::fs::remove_file(&path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            crate::log!(
                "[Terminal] could not remove the sidecar for {}: {}",
                terminal_id,
                lucidos_diagnostic_log::private(e.to_string())
            );
        }
    }
}

/// Sweep shells a crashed engine left behind, and any job that outlived its
/// shell in the same session. A session with no proof that it is ours is
/// never signalled.
pub fn sweep_orphaned_shells(workspace: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(sidecar_dir(workspace)) else {
        return 0;
    };
    let mut swept = 0;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if let Some((terminal_id, sidecar)) = read_record(&path) {
            if session_is_ours(terminal_id, &sidecar) {
                pty::kill_session(sidecar.pid);
                swept += 1;
            } else if !pty::session_members(sidecar.pid).is_empty() {
                crate::log!(
                    "[Terminal] left session {} alone: nothing proves it is terminal {}",
                    sidecar.pid,
                    terminal_id
                );
            }
        }
        if let Err(e) = std::fs::remove_file(&path) {
            crate::log!(
                "[Terminal] could not remove {}: {}",
                lucidos_diagnostic_log::private(path.display().to_string()),
                lucidos_diagnostic_log::private(e.to_string())
            );
        }
    }
    swept
}

fn read_record(path: &Path) -> Option<(Uuid, Sidecar)> {
    let terminal_id = path.file_stem()?.to_str()?.parse().ok()?;
    let sidecar = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some((terminal_id, sidecar))
}

/// INVARIANT: The kernel reuses process ids, so a matching id proves nothing.
/// The leader must have the recorded start, or a member must carry the
/// terminal's id. A session id stays taken while the session has members, so
/// one proven member proves them all.
fn session_is_ours(terminal_id: Uuid, sidecar: &Sidecar) -> bool {
    let pid = sidecar.pid;
    // SAFETY: getsid only reads the kernel's record of a pid.
    let (own_session, sid) = unsafe { (libc::getsid(0), libc::getsid(pid as libc::pid_t)) };
    if pid <= 1 || pid as libc::pid_t == own_session {
        return false;
    }
    let leads = sid == pid as libc::pid_t;
    let entry = format!("{TERMINAL_ID_VAR}={terminal_id}");
    (leads && sidecar.started.is_some() && pty::start_mark(pid) == sidecar.started)
        || pty::session_members(pid)
            .into_iter()
            .any(|member| agent_run_marker::started_with(member, entry.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracketed_paste_follows_the_last_switch_even_across_reads() {
        let mut tail = Vec::new();
        assert_eq!(
            bracketed_paste_change(&mut tail, b"prompt \x1b[?2004h$ "),
            Some(true)
        );
        assert_eq!(bracketed_paste_change(&mut tail, b"ls\r\n\x1b[?20"), None);
        assert_eq!(
            bracketed_paste_change(&mut tail, b"04l output"),
            Some(false)
        );
        assert_eq!(
            bracketed_paste_change(&mut tail, b"\x1b[?2004l\x1b[?2004h"),
            Some(true)
        );
    }

    #[test]
    fn a_sidecar_whose_pid_no_longer_leads_a_session_is_removed_unsignalled() {
        let dir = tempfile::tempdir().unwrap();
        let own = std::process::id();
        write_sidecar(dir.path(), Uuid::new_v4(), Uuid::new_v4(), own);
        assert_eq!(sweep_orphaned_shells(dir.path()), 0);
        assert_eq!(
            std::fs::read_dir(sidecar_dir(dir.path())).unwrap().count(),
            0
        );
    }

    /// A shell in its own session, ended when the test ends.
    struct TestShell {
        shell: pty::Shell,
    }

    impl TestShell {
        fn start(cwd: &Path, terminal_id: Option<Uuid>) -> TestShell {
            let mut env = vec![("PATH".into(), "/usr/bin:/bin".into())];
            if let Some(id) = terminal_id {
                env.push((TERMINAL_ID_VAR.into(), id.to_string().into()));
            }
            let shell = pty::spawn_shell(pty::ShellSpec {
                program: "/bin/sh".into(),
                cwd: cwd.to_owned(),
                env,
                size: pty::Size::DEFAULT,
            })
            .unwrap();
            let mut reader = std::fs::File::from(shell.master.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut reader, &mut std::io::sink()));
            TestShell { shell }
        }

        fn pid(&self) -> u32 {
            self.shell.child.id()
        }

        fn type_line(&self, line: &str) {
            let mut master = std::fs::File::from(self.shell.master.try_clone().unwrap());
            std::io::Write::write_all(&mut master, line.as_bytes()).unwrap();
        }
    }

    impl Drop for TestShell {
        fn drop(&mut self) {
            pty::kill_session(self.pid());
            let _ = self.shell.child.wait();
        }
    }

    const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

    /// A record as an engine without start times wrote it.
    fn write_old_record(workspace: &Path, terminal_id: Uuid, pid: u32) {
        let dir = sidecar_dir(workspace);
        std::fs::create_dir_all(&dir).unwrap();
        let body = serde_json::json!({ "thread_id": Uuid::new_v4(), "pid": pid });
        std::fs::write(dir.join(format!("{terminal_id}.json")), body.to_string()).unwrap();
    }

    #[test]
    fn a_leftover_shell_is_swept_by_its_start_time_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut shell = TestShell::start(dir.path(), None);
        write_sidecar(dir.path(), Uuid::new_v4(), Uuid::new_v4(), shell.pid());
        assert_eq!(sweep_orphaned_shells(dir.path()), 1);
        shell.shell.child.wait().unwrap();
        assert_eq!(records_left(dir.path()), 0);
    }

    fn records_left(workspace: &Path) -> usize {
        std::fs::read_dir(sidecar_dir(workspace)).unwrap().count()
    }

    #[test]
    fn a_session_that_reused_the_pid_survives_and_its_record_goes() {
        let dir = tempfile::tempdir().unwrap();
        let mut stranger = TestShell::start(dir.path(), None);
        write_old_record(dir.path(), Uuid::new_v4(), stranger.pid());
        assert_eq!(sweep_orphaned_shells(dir.path()), 0);
        assert!(stranger.shell.child.try_wait().unwrap().is_none());
        assert_eq!(records_left(dir.path()), 0);
    }

    #[test]
    #[ignore = "the job test runs it as a job that outlives its shell"]
    fn job_body() {
        let Some(ready) = std::env::var_os(JOB_READY_VAR) else {
            return;
        };
        std::fs::write(ready, b"").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    const JOB_READY_VAR: &str = "LUCIDOS_TEST_JOB_READY";

    /// INVARIANT: The job is this test binary, never a system one. macOS hides
    /// a platform binary's environment, so a `sleep` job carries no provable
    /// terminal id there.
    #[test]
    fn a_job_that_outlived_its_shell_is_swept_by_its_terminal_id() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut shell = TestShell::start(dir.path(), Some(id));
        let job = std::env::current_exe().unwrap();
        let ready = dir.path().join("job-ready");
        shell.type_line(&format!(
            "trap '' HUP; {JOB_READY_VAR}='{}' '{}' --ignored --exact \
             engine::terminal::sidecar::tests::job_body >/dev/null 2>&1 &\n",
            ready.display(),
            job.display()
        ));
        let deadline = std::time::Instant::now() + LIMIT;
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline, "the job never ran");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        shell.type_line("exit\n");
        shell.shell.child.wait().unwrap();
        assert!(!pty::session_members(shell.pid()).is_empty());
        write_old_record(dir.path(), id, shell.pid());
        assert_eq!(sweep_orphaned_shells(dir.path()), 1);
        let deadline = std::time::Instant::now() + LIMIT;
        while !pty::session_members(shell.pid()).is_empty() {
            assert!(std::time::Instant::now() < deadline, "the job survived");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
