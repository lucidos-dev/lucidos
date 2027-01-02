use super::*;
use std::path::Path;

fn script(dir: &Path, body: &str) -> tokio::process::Command {
    let path = dir.join("fake-git.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.arg(&path)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::core::process_group::isolate_in_process_group(&mut cmd);
    cmd
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .status()
        .unwrap()
        .success()
}

async fn eventually(check: impl Fn() -> bool) -> bool {
    for _ in 0..200 {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test]
async fn a_finished_call_returns_its_output() {
    let dir = tempfile::tempdir().unwrap();
    let child = script(dir.path(), "echo done").spawn().unwrap();
    let out = wait(child, Duration::from_secs(10), Duration::from_secs(1))
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
}

#[tokio::test]
async fn a_timeout_stops_the_grandchild_too() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("grandchild.pid");
    let body = format!(
        "sleep 600 >/dev/null 2>&1 &\necho $! > '{pid}.tmp'\nmv '{pid}.tmp' '{pid}'\nwait",
        pid = pid_file.display()
    );
    let child = script(dir.path(), &body).spawn().unwrap();
    assert!(eventually(|| pid_file.exists()).await);
    let err = wait(child, Duration::from_millis(500), Duration::from_secs(5))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert!(
        eventually(|| !alive(&pid)).await,
        "grandchild {pid} survived"
    );
}

#[tokio::test]
async fn a_child_that_ignores_sigterm_is_killed_after_the_grace() {
    let dir = tempfile::tempdir().unwrap();
    let child = script(dir.path(), "trap '' TERM\nwhile :; do sleep 1; done")
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    let err = wait(
        child,
        Duration::from_millis(300),
        Duration::from_millis(500),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn git_that_honors_sigterm_leaves_no_lock_after_a_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("maintenance.lock");
    let body = format!(
        "trap 'rm -f \"{lock}\"; exit 143' TERM\ntouch '{lock}'\nwhile :; do sleep 1; done",
        lock = lock.display()
    );
    let child = script(dir.path(), &body).spawn().unwrap();
    assert!(eventually(|| lock.exists()).await);
    let err = wait(child, Duration::from_millis(500), Duration::from_secs(10))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(!lock.exists(), "git kept its lock past SIGTERM");
}

#[tokio::test]
async fn dropping_the_call_sends_sigterm_so_git_removes_its_lock() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("maintenance.lock");
    let body = format!(
        "trap 'rm -f \"{lock}\"; exit 143' TERM\ntouch '{lock}'\nwhile :; do sleep 1; done",
        lock = lock.display()
    );
    let child = script(dir.path(), &body).spawn().unwrap();
    assert!(eventually(|| lock.exists()).await);
    let call = wait(child, Duration::from_secs(600), Duration::from_secs(30));
    assert!(tokio::time::timeout(Duration::from_millis(200), call)
        .await
        .is_err());
    assert!(
        eventually(|| !lock.exists()).await,
        "dropping the call left git's lock behind"
    );
}
