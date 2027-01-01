//! Waiting on a child that runs in its own process group.

use std::time::Duration;

use crate::core::process_group::{graceful_kill_child_process_group, signal_child_process_group};

/// Collect `child`'s output. Past `timeout`, stop its whole group with
/// `SIGTERM`, then `SIGKILL` after `grace`, reap it, and answer `TimedOut`.
///
/// INVARIANT: The pipes drain in their own tasks, which outlive a timeout and
/// a drop. A closed pipe turns git's next write into `SIGPIPE`, which ends it
/// before it can handle the `SIGTERM`.
///
/// INVARIANT: Only `child.wait()` reaps, and the group is signalled before it
/// returns, so a reused process group id is never signalled.
///
/// INVARIANT: Dropping this future sends `SIGTERM` to the group, never
/// `SIGKILL`. An engine shutdown drops it with no time for a grace period, and
/// git removes its `maintenance.lock` only when it can catch the signal.
pub async fn wait(
    mut child: tokio::process::Child,
    timeout: Duration,
    grace: Duration,
) -> std::io::Result<std::process::Output> {
    let mut on_drop = TerminateOnDrop(child.id());
    let mut stdout = tokio::spawn(drain(child.stdout.take()));
    let mut stderr = tokio::spawn(drain(child.stderr.take()));
    let collect = async {
        let status = child.wait().await;
        on_drop.0 = None;
        (status, (&mut stdout).await, (&mut stderr).await)
    };
    match tokio::time::timeout(timeout, collect).await {
        Ok((status, stdout, stderr)) => Ok(std::process::Output {
            status: status?,
            stdout: stdout.map_err(std::io::Error::other)??,
            stderr: stderr.map_err(std::io::Error::other)??,
        }),
        Err(_) => {
            if let Some(pid) = on_drop.0 {
                graceful_kill_child_process_group(pid, grace).await;
            }
            let reaped = child.wait().await;
            on_drop.0 = None;
            stdout.abort();
            stderr.abort();
            reaped?;
            Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
        }
    }
}

async fn drain(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

/// INVARIANT: Disarm once the child is reaped, before its pid can be reused.
struct TerminateOnDrop(Option<u32>);

impl Drop for TerminateOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            #[cfg(unix)]
            signal_child_process_group(pid, libc::SIGTERM);
            #[cfg(not(unix))]
            signal_child_process_group(pid, 15);
        }
    }
}

#[cfg(test)]
#[path = "process_group_wait_tests.rs"]
mod tests;
