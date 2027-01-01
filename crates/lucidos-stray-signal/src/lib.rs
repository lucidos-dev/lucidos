//! Names the sender of every SIGTERM a Lucidos process ignores.
//!
//! The handler (`capture`) records the sender's pid, uid, short name and
//! parent pid into a fixed ring, then wakes the consumer through a
//! self-pipe. The consumer (`attribute`) walks the parent chain outside
//! the handler.

use serde::{Deserialize, Serialize};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod capture;
#[cfg(target_os = "linux")]
mod proc_stat;
#[cfg(all(test, target_os = "macos"))]
mod proc_stat;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod process_info;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use capture::{
    install_sigterm, swap_wake_fd, CapturedSignal, Drained, ParentAtDelivery, Watch,
};

/// How far the sender's parent chain resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainOutcome {
    Resolved,
    SenderGone,
    LookupFailed,
}

impl std::fmt::Display for ChainOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Resolved => "resolved",
            Self::SenderGone => "sender_gone",
            Self::LookupFailed => "lookup_failed",
        })
    }
}

/// One process in the chain. An allowlist: never argv.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessHop {
    pub pid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The sender first, then up to `MAX_ANCESTORS` of its ancestors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderChain {
    pub outcome: ChainOutcome,
    pub hops: Vec<ProcessHop>,
}

pub const MAX_ANCESTORS: usize = 5;

/// What one delivery names, safe to persist and to share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StraySignal {
    pub signal: String,
    pub sender_pid: i32,
    pub sender_uid: u32,
    pub chain: SenderChain,
    /// Deliveries the full ring could not hold since the last drain.
    pub overflow: u64,
    /// Wake bytes the handler failed to write since the last drain.
    pub wake_failures: u64,
    /// The kernel merges a SIGTERM that arrives while one is pending, so a
    /// burst can hold more senders than records.
    pub merged_deliveries_possible: bool,
}

/// One hop's argv. Kept apart from `StraySignal` so no persisted or shared
/// record can carry it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HopArgv {
    pub pid: i32,
    pub argv: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attributed {
    pub record: StraySignal,
    pub argv: Vec<HopArgv>,
}

pub fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGTERM => "SIGTERM".into(),
        other => format!("signal {other}"),
    }
}

/// Resolve every drained record. The batch counters ride on the first
/// record, so each count is reported once.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn attribute(drained: Drained) -> Vec<Attributed> {
    if drained.records.is_empty() {
        capture::carry_counts(&drained);
        return Vec::new();
    }
    let burst = drained.records.len() > 1 || drained.overflow > 0;
    let mut overflow = drained.overflow;
    let mut wake_failures = drained.wake_failures;
    drained
        .records
        .into_iter()
        .map(|captured| {
            let (chain, argv) = resolve_chain(&captured);
            let record = StraySignal {
                signal: signal_name(captured.signal),
                sender_pid: captured.sender_pid,
                sender_uid: captured.sender_uid,
                chain,
                overflow: std::mem::take(&mut overflow),
                wake_failures: std::mem::take(&mut wake_failures),
                merged_deliveries_possible: burst,
            };
            Attributed { record, argv }
        })
        .collect()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn resolve_chain(captured: &CapturedSignal) -> (SenderChain, Vec<HopArgv>) {
    use process_info::LookupError;

    let pid = captured.sender_pid;
    let now = (pid > 0).then(|| process_info::read(pid));
    let (outcome, parent_pid) = match captured.sender_parent {
        ParentAtDelivery::Found(parent) => (ChainOutcome::Resolved, Some(parent)),
        ParentAtDelivery::SenderGone => (ChainOutcome::SenderGone, None),
        ParentAtDelivery::LookupFailed => (ChainOutcome::LookupFailed, None),
        ParentAtDelivery::NotRead => match &now {
            Some(Ok(info)) => (ChainOutcome::Resolved, Some(info.parent_pid)),
            Some(Err(LookupError::Gone)) => (ChainOutcome::SenderGone, None),
            _ => (ChainOutcome::LookupFailed, None),
        },
    };
    // The sender may have exited and its pid been reused. Trust a fresh read
    // only when it still names the parent the handler saw.
    let still_sender = match (&now, parent_pid) {
        (Some(Ok(info)), Some(parent)) if info.parent_pid == parent => Some(info.clone()),
        _ => None,
    };
    let mut argv = Vec::new();
    if let Some(args) = still_sender.as_ref().and_then(|info| info.argv.clone()) {
        argv.push(HopArgv { pid, argv: args });
    }
    let mut hops = vec![ProcessHop {
        pid,
        parent_pid,
        uid: Some(captured.sender_uid),
        exe: still_sender.as_ref().and_then(|info| info.exe.clone()),
        name: captured
            .sender_name
            .clone()
            .or_else(|| still_sender.as_ref().and_then(|info| info.name.clone())),
    }];
    let mut next = parent_pid;
    for _ in 0..MAX_ANCESTORS {
        let Some(current) = next.filter(|pid| *pid > 0) else {
            break;
        };
        let Ok(info) = process_info::read(current) else {
            break;
        };
        if let Some(args) = info.argv.clone() {
            argv.push(HopArgv {
                pid: current,
                argv: args,
            });
        }
        next = (info.parent_pid != current).then_some(info.parent_pid);
        hops.push(ProcessHop {
            pid: current,
            parent_pid: Some(info.parent_pid),
            uid: info.uid,
            exe: info.exe,
            name: info.name,
        });
    }
    (SenderChain { outcome, hops }, argv)
}

/// Run the consumer on its own thread for the life of the process. It
/// wakes on every delivery, and once a second as a backstop.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn spawn_consumer(
    watch: &'static Watch,
    on_signal: impl Fn(Attributed) + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("stray-signal".into())
        .spawn(move || loop {
            let drained = watch.wait(std::time::Duration::from_secs(1));
            if drained.is_empty() {
                continue;
            }
            attribute(drained).into_iter().for_each(&on_signal);
        })
}
