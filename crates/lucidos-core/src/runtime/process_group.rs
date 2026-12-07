//! Process-group isolation and teardown helpers shared across engine crates.

#[cfg(unix)]
pub fn isolate_in_process_group(cmd: &mut tokio::process::Command) {
    cmd.process_group(0);
}

#[cfg(not(unix))]
pub fn isolate_in_process_group(_cmd: &mut tokio::process::Command) {}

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
        crate::log_legacy!("[SpawnEnv] Refusing to signal process group for pid {pid}");
        return;
    };
    // SAFETY: `kill(2)` with a negative pid and integer signal has no pointers.
    unsafe {
        libc::kill(target, signal);
    }
}

#[cfg(not(unix))]
pub fn signal_child_process_group(_pid: u32, _signal: i32) {}

/// Gracefully tear down a child's process group with SIGTERM, then SIGKILL.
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
    tokio::select! {
        _ = tokio::time::sleep(grace) => {}
        _ = sooner => {}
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

#[cfg(unix)]
const KILL_SIGNAL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const KILL_SIGNAL: i32 = 9;
