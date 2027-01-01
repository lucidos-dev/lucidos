//! Process-group isolation and teardown helpers shared across engine crates.

use crate::core::command_setup::CommandSetup;

#[cfg(unix)]
pub fn isolate_in_process_group(cmd: &mut impl CommandSetup) {
    cmd.process_group(0);
}

#[cfg(not(unix))]
pub fn isolate_in_process_group(_cmd: &mut impl CommandSetup) {}

#[cfg(unix)]
fn process_group_target(pid: u32) -> Option<i32> {
    match i32::try_from(pid) {
        Ok(0) => None,
        Ok(p) => Some(-p),
        Err(_) => None,
    }
}

/// Signal the child's process group (negative pid).
///
/// INVARIANT: Call only while the child is still unreaped, so a recycled pid
/// never signals an unrelated group.
#[cfg(unix)]
pub fn signal_child_process_group(pid: u32, signal: i32) {
    let Some(target) = process_group_target(pid) else {
        crate::warn_legacy!("[SpawnEnv] Refusing to signal process group for pid {pid}");
        return;
    };
    // SAFETY: `kill(2)` with a negative pid and integer signal has no pointers.
    unsafe {
        libc::kill(target, signal);
    }
}

#[cfg(not(unix))]
pub fn signal_child_process_group(_pid: u32, _signal: i32) {}

/// Poll interval while waiting for a SIGTERM'd process-group leader to exit.
#[cfg(unix)]
const GROUP_LEADER_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);

/// Observe whether `pid` has exited without reaping it.
///
/// `WNOWAIT` leaves the zombie intact so its pid and process group stay
/// reserved until the caller reaps it. The following SIGKILL therefore cannot
/// hit a recycled group.
#[cfg(unix)]
fn leader_has_exited_unreaped(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: `siginfo_t` is a plain C struct. Zeroing sets `si_signo` to 0 so
    // POSIX `WNOHANG` distinguishes a running child from an exited zombie
    // portably on macOS and Linux.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    rc == 0 && info.si_signo != 0
}

/// Check whether any process other than `leader_pid` is still in process group
/// `leader_pid`. Fails closed (`true`) on OS query error so descendants keep
/// their SIGTERM grace.
#[cfg(target_os = "macos")]
fn group_has_other_members(leader_pid: u32) -> bool {
    // From macOS `<sys/proc_info.h>`: `#define PROC_PGRP_ONLY 2`.
    const PROC_PGRP_ONLY: u32 = 2;
    let bytes = unsafe { libc::proc_listpids(PROC_PGRP_ONLY, leader_pid, std::ptr::null_mut(), 0) };
    if bytes < 0 {
        return true;
    }
    if bytes == 0 {
        return false;
    }
    let cap = (bytes as usize) / std::mem::size_of::<libc::pid_t>() + 16;
    let mut pids = vec![0 as libc::pid_t; cap];
    let written = unsafe {
        libc::proc_listpids(
            PROC_PGRP_ONLY,
            leader_pid,
            pids.as_mut_ptr().cast(),
            (cap * std::mem::size_of::<libc::pid_t>()) as libc::c_int,
        )
    };
    if written < 0 {
        return true;
    }
    let count = (written as usize) / std::mem::size_of::<libc::pid_t>();
    pids[..count]
        .iter()
        .any(|&p| p > 0 && p != leader_pid as libc::pid_t)
}

#[cfg(target_os = "linux")]
fn group_has_other_members(leader_pid: u32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true;
    };
    for entry in entries.flatten() {
        let Some(other_pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if other_pid == leader_pid {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(after_comm) = stat.rfind(')') else {
            continue;
        };
        // Fields after `)`: state (0), ppid (1), pgrp (2).
        if stat[after_comm + 1..]
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.parse::<u32>().ok())
            == Some(leader_pid)
        {
            return true;
        }
    }
    false
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn group_has_other_members(_leader_pid: u32) -> bool {
    true
}

#[cfg(unix)]
async fn wait_for_group_drained_unreaped(pid: u32) {
    loop {
        if leader_has_exited_unreaped(pid) && !group_has_other_members(pid) {
            return;
        }
        tokio::time::sleep(GROUP_LEADER_POLL_INTERVAL).await;
    }
}

/// Gracefully tear down a child's process group with SIGTERM, then SIGKILL.
///
/// Ends the grace early once `waitid(..., WEXITED | WNOWAIT | WNOHANG)`
/// observes the group leader has exited and no other processes remain in its
/// process group, without reaping the leader.
///
/// INVARIANT: Call only while the child is still unreaped.
#[cfg(unix)]
pub async fn graceful_kill_child_process_group(pid: u32, grace: std::time::Duration) {
    graceful_kill_child_process_group_or_sooner(pid, grace, std::future::pending()).await;
}

#[cfg(not(unix))]
pub async fn graceful_kill_child_process_group(_pid: u32, _grace: std::time::Duration) {}

#[cfg(unix)]
pub async fn graceful_kill_child_process_group_or_sooner(
    pid: u32,
    grace: std::time::Duration,
    sooner: impl std::future::Future<Output = ()>,
) {
    signal_child_process_group(pid, libc::SIGTERM);
    if !grace.is_zero() {
        tokio::select! {
            _ = tokio::time::sleep(grace) => {}
            _ = wait_for_group_drained_unreaped(pid) => {}
            _ = sooner => {}
        }
    }
    signal_child_process_group(pid, libc::SIGKILL);
}

#[cfg(not(unix))]
pub async fn graceful_kill_child_process_group_or_sooner(
    _pid: u32,
    _grace: std::time::Duration,
    _sooner: impl std::future::Future<Output = ()>,
) {
}

/// Synchronously SIGKILL a child's process group.
///
/// INVARIANT: Call only while the child is still unreaped.
pub fn kill_child_process_group_now(pid: u32) {
    signal_child_process_group(pid, KILL_SIGNAL);
}

/// Kills an isolated child's process group if the caller stops waiting for it.
///
/// INVARIANT: Declare this after the child so it drops first on cancellation.
/// Disarm it as soon as the child is reaped, before its PID can be reused.
#[must_use]
pub struct ProcessGroupGuard(Option<u32>);

impl ProcessGroupGuard {
    pub fn new(pid: Option<u32>) -> Self {
        Self(pid)
    }

    pub fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_child_process_group_now(pid);
        }
    }
}

/// Collect an isolated child's output, killing its group on cancellation.
///
/// INVARIANT: Drain both pipes before reaping the leader. A descendant can
/// hold a pipe open after the leader exits, so cleanup must still be armed.
pub async fn wait_with_group_output(
    mut child: tokio::process::Child,
    input: Option<&[u8]>,
) -> std::io::Result<std::process::Output> {
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

    async fn drain(pipe: Option<impl AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            pipe.read_to_end(&mut bytes).await?;
        }
        Ok(bytes)
    }

    let mut group = ProcessGroupGuard::new(child.id());
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        // INVARIANT: An early interpreter exit can close stdin. Keep its exit status.
        let _ = stdin.write_all(input).await;
    }
    let (stdout, stderr) =
        tokio::try_join!(drain(child.stdout.take()), drain(child.stderr.take()))?;
    let status = child.wait().await;
    group.disarm();
    Ok(std::process::Output {
        status: status?,
        stdout,
        stderr,
    })
}

#[cfg(unix)]
const KILL_SIGNAL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const KILL_SIGNAL: i32 = 9;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, BufReader};

    fn spawn_isolated(program: &str, args: &[&str]) -> tokio::process::Child {
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        isolate_in_process_group(&mut cmd);
        cmd.kill_on_drop(true);
        cmd.spawn().expect("spawn isolated child")
    }

    #[tokio::test]
    async fn dropping_group_guard_kills_the_leader() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = spawn_isolated("sleep", &["60"]);
        drop(ProcessGroupGuard::new(child.id()));
        let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .expect("group guard should kill the child")
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    #[tokio::test]
    async fn disarmed_group_guard_leaves_the_child_running() {
        // Use a controlled child exit rather than racing a signal against try_wait.
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true);
        isolate_in_process_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut guard = ProcessGroupGuard::new(child.id());
        guard.disarm();
        drop(guard);
        tokio::io::AsyncWriteExt::write_all(child.stdin.as_mut().unwrap(), b"exit\n")
            .await
            .unwrap();
        let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    async fn graceful_kill_ends_early_when_leader_exits_on_sigterm() {
        let mut child = spawn_isolated("sleep", &["60"]);
        let pid = child.id().expect("child pid");
        let start = Instant::now();
        graceful_kill_child_process_group(pid, Duration::from_secs(3)).await;
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_secs(1),
            "expected early exit well under 3s grace, took {elapsed:?}"
        );
        // INVARIANT: `WNOWAIT` must not have reaped the leader.
        let status = child
            .try_wait()
            .expect("try_wait must not fail with ECHILD")
            .expect("leader should have exited and remain unreaped until caller waits");
        assert!(!status.success());
    }

    #[tokio::test]
    async fn graceful_kill_waits_full_grace_when_leader_ignores_sigterm() {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "trap '' TERM; echo ready; exec sleep 60"]);
        cmd.stdout(std::process::Stdio::piped());
        isolate_in_process_group(&mut cmd);
        cmd.kill_on_drop(true);
        let mut child = cmd.spawn().expect("spawn sigterm-ignoring child");
        let pid = child.id().expect("child pid");

        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        assert_eq!(stdout.next_line().await.unwrap().as_deref(), Some("ready"));

        let grace = Duration::from_millis(300);
        let start = Instant::now();
        graceful_kill_child_process_group(pid, grace).await;
        let elapsed = start.elapsed();

        assert!(
            elapsed >= Duration::from_millis(250),
            "live leader ignoring SIGTERM must keep the full grace, took {elapsed:?}"
        );
        let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .expect("leader should be reaped after SIGKILL")
            .expect("wait status");
        assert!(!status.success());
    }

    #[tokio::test]
    async fn graceful_kill_kills_descendant_in_group_after_leader_exits() {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args([
            "-c",
            "sh -c 'trap \"\" TERM; printf \"%s\\n\" \"$$\"; exec sleep 60' & exec sleep 60",
        ]);
        cmd.stdout(std::process::Stdio::piped());
        isolate_in_process_group(&mut cmd);
        cmd.kill_on_drop(true);
        let mut child = cmd.spawn().expect("spawn group with descendant");
        let pid = child.id().expect("leader pid");

        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let desc_pid: i32 = stdout
            .next_line()
            .await
            .unwrap()
            .expect("descendant pid line")
            .trim()
            .parse()
            .expect("valid descendant pid");

        let start = Instant::now();
        graceful_kill_child_process_group(pid, Duration::from_millis(300)).await;
        let elapsed = start.elapsed();

        assert!(
            elapsed >= Duration::from_millis(250),
            "stubborn descendant in group must keep the full grace before SIGKILL; took {elapsed:?}"
        );

        // Leader must still be unreaped for the caller.
        let status = child
            .try_wait()
            .expect("leader must still be unreaped")
            .expect("leader should be a zombie ready to reap");
        assert!(!status.success());

        // Descendant must be dead after the group SIGKILL.
        let mut alive = true;
        for _ in 0..40 {
            let rc = unsafe { libc::kill(desc_pid, 0) };
            if rc != 0 {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            !alive,
            "descendant pid {desc_pid} should have been killed by group SIGKILL"
        );
    }

    #[tokio::test]
    async fn graceful_kill_grants_descendant_sigterm_grace_then_ends_early() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("cleaned");
        let script = format!(
            "sh -c 'trap \"sleep 0.15; printf ok > $1; exit 0\" TERM; echo ready; while :; do sleep 0.05; done' _ \"{}\"",
            marker.display()
        );
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", &format!("{script} & exec sleep 60")]);
        cmd.stdout(std::process::Stdio::piped());
        isolate_in_process_group(&mut cmd);
        cmd.kill_on_drop(true);
        let mut child = cmd.spawn().expect("spawn group with cleaning descendant");
        let pid = child.id().expect("leader pid");

        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        assert_eq!(stdout.next_line().await.unwrap().as_deref(), Some("ready"));

        let start = Instant::now();
        graceful_kill_child_process_group(pid, Duration::from_secs(3)).await;
        let elapsed = start.elapsed();

        assert_eq!(
            std::fs::read_to_string(&marker).ok().as_deref(),
            Some("ok"),
            "descendant must get its SIGTERM grace to finish cleanup"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "grace must end early once both leader and descendant exit; took {elapsed:?}"
        );
        let status = child
            .try_wait()
            .expect("leader must still be unreaped")
            .expect("leader should be a zombie ready to reap");
        assert!(!status.success());
    }
}
