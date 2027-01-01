use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use uuid::Uuid;

pub use crate::core::environment_variables::AGENT_RUN_ENV;

/// INVARIANT: sccache sets this in the environment of the daemon it forks. The agents'
/// daemon is shared by every session, so it is never reaped, even when the
/// agent that forked it passed its marker on.
const SHARED_DAEMON_ENTRY: &[u8] = b"SCCACHE_START_SERVER=1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunMarker(String);

impl AgentRunMarker {
    pub fn mint() -> Self {
        Self::from_uuid(Uuid::new_v4())
    }

    fn parse(value: &str) -> Option<Self> {
        Uuid::try_parse(value).ok().map(Self::from_uuid)
    }

    fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid.simple().to_string())
    }

    pub fn value(&self) -> &str {
        &self.0
    }

    fn entry(&self) -> Vec<u8> {
        format!("{AGENT_RUN_ENV}={}", self.0).into_bytes()
    }
}

/// INVARIANT: Set once a teardown promises its threads an auto-resume. From then on an
/// agent's end leaves its marked processes running for the session that
/// resumes it. The engine owns one, and every thread's [`AgentRun`] shares it.
#[derive(Clone, Debug, Default)]
pub struct TeardownHandover(Arc<AtomicBool>);

impl TeardownHandover {
    pub fn hand_over(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_handed_over(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug)]
pub struct AgentRun {
    marker: AgentRunMarker,
    handover: TeardownHandover,
    thread_id: Option<Uuid>,
}

impl AgentRun {
    pub fn unrecorded() -> Self {
        Self {
            marker: AgentRunMarker::mint(),
            handover: TeardownHandover::default(),
            thread_id: None,
        }
    }

    /// INVARIANT: The thread's own agent session. It adopts the marker an earlier engine
    /// recorded for the thread, else mints one, then records its marker.
    ///
    /// Only a record another engine process wrote is adopted. In this engine
    /// the previous session's sweep may still be running, and would reach the
    /// new session too.
    ///
    /// So a session adopts only once its own record replaced the old one. A
    /// failed write leaves the old record in place for the next session too.
    /// The session then mints a fresh marker and loses only the handover.
    pub fn for_thread(workspace: &Path, thread_id: Uuid, handover: TeardownHandover) -> Self {
        let path = record_path(workspace, thread_id);
        let mut marker = std::fs::read_to_string(&path)
            .ok()
            .and_then(|record| marker_from_another_engine(&record))
            .unwrap_or_else(AgentRunMarker::mint);
        if let Err(e) = write_record(&path, &marker) {
            crate::log_legacy!(
                "[AgentRunMarker] could not record the marker of thread {thread_id}, so a restart cannot hand its processes on: {e}"
            );
            marker = AgentRunMarker::mint();
        }
        Self {
            marker,
            handover,
            thread_id: Some(thread_id),
        }
    }

    pub fn marker(&self) -> &AgentRunMarker {
        &self.marker
    }

    pub async fn finish(self, grace: Duration) {
        let whose = match self.thread_id {
            Some(thread_id) => format!("thread {thread_id}"),
            None => "an unrecorded run".to_string(),
        };
        if self.handover.is_handed_over() {
            let groups = scan_groups(&self.marker).await;
            if !groups.is_empty() {
                crate::log_legacy!(
                    "[AgentRunMarker] leaving process groups {groups:?} of {whose} ({}) to the session that resumes it",
                    self.marker.value()
                );
            }
            return;
        }
        reap_marked_groups(self.marker, &whose, grace).await;
    }
}

static ENGINE_BOOT: LazyLock<String> = LazyLock::new(|| Uuid::new_v4().simple().to_string());

fn record_path(workspace: &Path, thread_id: Uuid) -> PathBuf {
    workspace
        .join(".lucidos/agent-runs")
        .join(thread_id.to_string())
}

fn marker_from_another_engine(record: &str) -> Option<AgentRunMarker> {
    let (boot, marker) = record.trim_end().split_once(' ')?;
    if boot == ENGINE_BOOT.as_str() {
        return None;
    }
    AgentRunMarker::parse(marker)
}

/// INVARIANT: Replace the record in one rename, so a reader never sees half of one.
fn write_record(path: &Path, marker: &AgentRunMarker) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(
        &mut file,
        format!("{} {}\n", ENGINE_BOOT.as_str(), marker.value()).as_bytes(),
    )?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// INVARIANT: Tear down every process group holding a process that carries `marker`:
/// SIGTERM, `grace`, then SIGKILL for what a fresh scan still finds.
///
/// Call it once the agent child is gone. The second scan is what makes the
/// SIGKILL safe: a group id from the first scan may have been recycled.
async fn reap_marked_groups(marker: AgentRunMarker, whose: &str, grace: Duration) {
    let groups = scan_groups(&marker).await;
    if groups.is_empty() {
        return;
    }
    crate::log_legacy!(
        "[AgentRunMarker] process groups {groups:?} outlived the agent of {whose} ({}), sending SIGTERM",
        marker.value()
    );
    signal_groups(&groups, SIGTERM);
    tokio::time::sleep(grace).await;
    let left = scan_groups(&marker).await;
    if !left.is_empty() {
        crate::log_legacy!(
            "[AgentRunMarker] process groups {left:?} of {whose} ignored SIGTERM ({}), sending SIGKILL",
            marker.value()
        );
        signal_groups(&left, SIGKILL);
    }
}

#[cfg(unix)]
const SIGTERM: i32 = libc::SIGTERM;
#[cfg(unix)]
const SIGKILL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const SIGTERM: i32 = 15;
#[cfg(not(unix))]
const SIGKILL: i32 = 9;

fn signal_groups(groups: &BTreeSet<i32>, signal: i32) {
    for &group in groups {
        // INVARIANT: `groups_to_signal` admits only ids above 1, so the cast is lossless.
        super::spawn_env::signal_child_process_group(group as u32, signal);
    }
}

async fn scan_groups(marker: &AgentRunMarker) -> BTreeSet<i32> {
    let entry = marker.entry();
    let found = match tokio::task::spawn_blocking(move || platform::marked_processes(&entry)).await
    {
        Ok(found) => found,
        Err(e) => {
            crate::log_legacy!("[AgentRunMarker] process scan failed, reaping nothing: {e}");
            Vec::new()
        }
    };
    groups_to_signal(&found, platform::own_group())
}

fn groups_to_signal(found: &[(i32, i32)], own_group: i32) -> BTreeSet<i32> {
    found
        .iter()
        .map(|&(_, group)| group)
        .filter(|&group| group > 1 && group != own_group)
        .collect()
}

/// Whether `pid` started with `entry`, a `NAME=value`, in its environment. An
/// environment the system hides counts as no.
pub(crate) fn started_with(pid: u32, entry: &[u8]) -> bool {
    i32::try_from(pid)
        .is_ok_and(|pid| platform::environment_passes(pid, |entries| entries.contains(&entry)))
}

fn reapable(entries: &[&[u8]], marker_entry: &[u8]) -> bool {
    entries.contains(&marker_entry) && !entries.contains(&SHARED_DAEMON_ENTRY)
}

#[cfg(any(target_os = "macos", test))]
fn procargs2_environment(buf: &[u8]) -> Option<Vec<&[u8]>> {
    let argc = usize::try_from(i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?)).ok()?;
    let rest = buf.get(4..)?;
    let rest = &rest[rest.iter().position(|&b| b == 0)?..];
    let rest = &rest[rest.iter().position(|&b| b != 0)?..];
    let mut strings = rest.split(|&b| b == 0);
    for _ in 0..argc {
        strings.next()?;
    }
    Some(strings.take_while(|s| !s.is_empty()).collect())
}

#[cfg(any(target_os = "linux", test))]
fn environ_entries(buf: &[u8]) -> Vec<&[u8]> {
    buf.split(|&b| b == 0).filter(|s| !s.is_empty()).collect()
}

#[cfg(target_os = "macos")]
mod platform {
    pub(super) fn own_group() -> i32 {
        // SAFETY: getpgrp takes no arguments and cannot fail.
        unsafe { libc::getpgrp() }
    }

    pub(super) fn marked_processes(marker_entry: &[u8]) -> Vec<(i32, i32)> {
        let own = std::process::id() as i32;
        all_pids()
            .into_iter()
            .filter(|&pid| pid > 1 && pid != own)
            .filter(|&pid| environment_passes(pid, |env| super::reapable(env, marker_entry)))
            .filter_map(|pid| group_of(pid).map(|group| (pid, group)))
            .collect()
    }

    pub(super) fn environment_passes(pid: i32, test: impl Fn(&[&[u8]]) -> bool) -> bool {
        raw_procargs(pid)
            .is_some_and(|buf| super::procargs2_environment(&buf).is_some_and(|env| test(&env)))
    }

    fn group_of(pid: i32) -> Option<i32> {
        // SAFETY: getpgid takes a plain pid and reports failure as -1.
        let group = unsafe { libc::getpgid(pid) };
        (group > 0).then_some(group)
    }

    fn all_pids() -> Vec<i32> {
        // SAFETY: a null buffer asks only for the current count.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let Ok(count) = usize::try_from(count) else {
            crate::log_legacy!("[AgentRunMarker] could not list processes, reaping nothing");
            return Vec::new();
        };
        let mut pids = vec![0i32; count + 64];
        let Ok(bytes) = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())) else {
            return Vec::new();
        };
        // SAFETY: the buffer is `bytes` long and writable; the call writes at
        // most that many bytes and returns how many pids it wrote.
        let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        pids.truncate(usize::try_from(written).unwrap_or(0));
        pids
    }

    fn raw_procargs(pid: i32) -> Option<Vec<u8>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size: libc::size_t = 0;
        // SAFETY: a null old-value pointer asks only for the size into `size`.
        let sized = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if sized != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` is `size` bytes long and writable, and the kernel
        // writes at most `size` bytes, updating it to the length written.
        let read = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if read != 0 {
            return None;
        }
        buf.truncate(size);
        Some(buf)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    pub(super) fn own_group() -> i32 {
        // SAFETY: getpgrp takes no arguments and cannot fail.
        unsafe { libc::getpgrp() }
    }

    pub(super) fn marked_processes(marker_entry: &[u8]) -> Vec<(i32, i32)> {
        let own = std::process::id() as i32;
        let Ok(dir) = std::fs::read_dir("/proc") else {
            crate::log_legacy!("[AgentRunMarker] could not list /proc, reaping nothing");
            return Vec::new();
        };
        dir.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .filter(|&pid| pid > 1 && pid != own)
            .filter(|&pid| environment_passes(pid, |env| super::reapable(env, marker_entry)))
            .filter_map(|pid| {
                // SAFETY: getpgid takes a plain pid and reports failure as -1.
                let group = unsafe { libc::getpgid(pid) };
                (group > 0).then_some((pid, group))
            })
            .collect()
    }

    pub(super) fn environment_passes(pid: i32, test: impl Fn(&[&[u8]]) -> bool) -> bool {
        std::fs::read(format!("/proc/{pid}/environ"))
            .is_ok_and(|buf| test(&super::environ_entries(&buf)))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    pub(super) fn own_group() -> i32 {
        0
    }

    pub(super) fn marked_processes(_marker_entry: &[u8]) -> Vec<(i32, i32)> {
        Vec::new()
    }

    pub(super) fn environment_passes(_pid: i32, _test: impl Fn(&[&[u8]]) -> bool) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "agent_run_marker_tests.rs"]
mod tests;
