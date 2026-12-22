//! The checkout-wide build-watch restart and the build-watch state.
//!
//! A restart lives in `.build-watch/restart.json`, beside the watcher it
//! restarts, because two workspaces can serve one checkout (ADR 0438). Every
//! engine on the checkout derives the same state from that directory, and any
//! of them settles a restart, exactly once.
//!
//! Every read-modify-write holds `restart.lock`, for one read and one atomic
//! rename. Nothing waits on another lock while holding it. The start script
//! and the wrapper share the record through `scripts/lib/build_watch_restart.pl`.

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// How long a restart may take to produce its first build.
pub(crate) const RESTART_DEADLINE: Duration = Duration::from_secs(180);

/// A restart that recorded no watcher, with no lock holder, this long after
/// its request, has a start script that died before it spawned one.
const NO_WATCHER_GRACE_MS: i64 = 10_000;

/// A timeout claim this old with no settle means its engine died mid-cleanup.
const STALE_TIMEOUT_CLAIM_MS: i64 = 30_000;

pub(crate) const RECORD_FILE: &str = "restart.json";
const LOCK_FILE: &str = "restart.lock";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct RestartRecord {
    pub restart_id: String,
    pub requested_at_ms: i64,
    pub deadline_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watcher_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watcher_started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_out: Option<TimingOut>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    /// Keys another writer added, kept on every rewrite.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl RestartRecord {
    pub(crate) fn unsettled(&self) -> bool {
        self.outcome.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct TimingOut {
    pub claimed_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OutcomeKind {
    Running,
    FirstBuildFailed,
    RestartFailed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub kind: OutcomeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub settled_at_ms: i64,
    /// The start token of the watcher a `running` or `first_build_failed`
    /// outcome settled on. The outcome governs the notice only while that
    /// watcher leads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watcher_token: Option<String>,
    /// The leader state and stop identity when a `restart_failed` settled. The
    /// failure replaces the stop notice only while both are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_id: Option<String>,
}

/// Why a restart failed, as the toast names it.
pub(crate) mod reason {
    pub const WATCHER_EXITED: &str = "watcher_exited";
    pub const HELD_OUTSIDE: &str = "held_outside";
    pub const TIMED_OUT: &str = "timed_out";
    pub const LOCK_STILL_HELD: &str = "lock_still_held";
}

/// The leader states `build_watch_identity.sh state` prints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LeaderState {
    Alive,
    Orphaned,
    Legacy,
    HeldOutside,
    Gone,
    #[default]
    Unknown,
}

impl LeaderState {
    pub(crate) fn parse(text: &str) -> Self {
        match text.trim() {
            "alive" => Self::Alive,
            "orphaned" => Self::Orphaned,
            "legacy" => Self::Legacy,
            "held_outside" => Self::HeldOutside,
            "gone" => Self::Gone,
            _ => Self::Unknown,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Alive => "alive",
            Self::Orphaned => "orphaned",
            Self::Legacy => "legacy",
            Self::HeldOutside => "held_outside",
            Self::Gone => "gone",
            Self::Unknown => "unknown",
        }
    }

    /// A watcher that publishes builds runs. An unreadable state is never
    /// read as a stop.
    pub(crate) fn runs(self) -> bool {
        matches!(self, Self::Alive | Self::Legacy | Self::Unknown)
    }
}

/// The readiness rule `build_watch_identity.sh ready` prints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Readiness {
    Ready,
    ReadyFailed,
    #[default]
    Waiting,
}

impl Readiness {
    pub(crate) fn parse(text: &str) -> Self {
        match text.trim() {
            "ready" => Self::Ready,
            "ready_failed" => Self::ReadyFailed,
            _ => Self::Waiting,
        }
    }
}

/// `.build-watch/first-build.json`, written once per watcher.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct FirstBuild {
    pub pid: u32,
    pub ok: bool,
    #[serde(default)]
    pub build_id: Option<String>,
}

/// What the engine saw in `.build-watch/` and `dist/` on one tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Observation {
    pub leader: LeaderState,
    pub leader_pid: Option<u32>,
    pub leader_token: Option<String>,
    pub readiness: Readiness,
    pub first_build: Option<FirstBuild>,
    pub published: Option<String>,
    pub dist_servable: bool,
    pub stop_id: String,
    pub watcher: WatcherMatch,
}

/// Whether a restart's recorded watcher still runs as the recorded process.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum WatcherMatch {
    Matches,
    Exited,
    /// The probe could not answer, so the tick waits rather than settle.
    #[default]
    Unknown,
}

impl WatcherMatch {
    /// Reads the token probe for `pid`. A probe that failed proves an exit
    /// only when the leader state says so for a pid file naming `pid`.
    pub(crate) fn from_probe(
        probe: Option<&str>,
        token: &str,
        pid: u32,
        leader: LeaderState,
        pid_file: Option<u32>,
    ) -> Self {
        match probe {
            Some(now) if now == token => Self::Matches,
            Some(_) => Self::Exited,
            None if pid_file == Some(pid)
                && matches!(leader, LeaderState::Gone | LeaderState::Orphaned) =>
            {
                Self::Exited
            }
            None => Self::Unknown,
        }
    }
}

/// What one settle tick does to an unsettled record.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Step {
    Wait,
    Settle(Outcome),
    ClaimTimeout,
}

fn failed(reason: &str, obs: &Observation, now_ms: i64) -> Outcome {
    Outcome {
        kind: OutcomeKind::RestartFailed,
        reason: Some(reason.to_owned()),
        settled_at_ms: now_ms,
        watcher_token: None,
        leader_state: Some(obs.leader.as_str().to_owned()),
        stop_id: Some(obs.stop_id.clone()),
    }
}

fn built(kind: OutcomeKind, token: Option<String>, now_ms: i64) -> Outcome {
    Outcome {
        kind,
        reason: None,
        settled_at_ms: now_ms,
        watcher_token: token,
        leader_state: None,
        stop_id: None,
    }
}

/// The next step for an unsettled `record`, from what this tick observed.
/// Past the deadline, only a build the watcher finished still settles, so
/// a build that beat the timeout claim is never stopped.
pub(crate) fn decide(record: &RestartRecord, obs: &Observation, now_ms: i64) -> Step {
    if let Some(claim) = &record.timing_out {
        return if now_ms - claim.claimed_at_ms >= STALE_TIMEOUT_CLAIM_MS {
            Step::ClaimTimeout
        } else {
            Step::Wait
        };
    }
    let step = progress(record, obs, now_ms);
    if now_ms < record.deadline_ms {
        return step;
    }
    match step {
        Step::Settle(outcome) if outcome.kind != OutcomeKind::RestartFailed => {
            Step::Settle(outcome)
        }
        _ => Step::ClaimTimeout,
    }
}

fn progress(record: &RestartRecord, obs: &Observation, now_ms: i64) -> Step {
    if let Some(pid) = record.watcher_pid {
        match obs.watcher {
            WatcherMatch::Matches => {}
            WatcherMatch::Exited => {
                return Step::Settle(failed(reason::WATCHER_EXITED, obs, now_ms));
            }
            WatcherMatch::Unknown => return Step::Wait,
        }
        let Some(first) = obs.first_build.as_ref().filter(|first| first.pid == pid) else {
            return Step::Wait;
        };
        let token = record.watcher_started_at.clone();
        if !first.ok {
            return Step::Settle(built(OutcomeKind::FirstBuildFailed, token, now_ms));
        }
        let first_is_served = first.build_id.is_some() && first.build_id == obs.published;
        if obs.dist_servable && (first_is_served || obs.readiness == Readiness::Ready) {
            return Step::Settle(built(OutcomeKind::Running, token, now_ms));
        }
        return Step::Wait;
    }
    if let Some(pid) = record.reused_pid {
        let leads = obs.leader_pid == Some(pid)
            && matches!(obs.leader, LeaderState::Alive | LeaderState::Legacy);
        if !leads {
            return Step::Settle(failed(reason::WATCHER_EXITED, obs, now_ms));
        }
        let token = obs.leader_token.clone();
        return match obs.readiness {
            Readiness::Ready => Step::Settle(built(OutcomeKind::Running, token, now_ms)),
            Readiness::ReadyFailed => {
                Step::Settle(built(OutcomeKind::FirstBuildFailed, token, now_ms))
            }
            Readiness::Waiting => Step::Wait,
        };
    }
    if now_ms - record.requested_at_ms < NO_WATCHER_GRACE_MS {
        return Step::Wait;
    }
    match obs.leader {
        LeaderState::HeldOutside => Step::Settle(failed(reason::HELD_OUTSIDE, obs, now_ms)),
        LeaderState::Gone | LeaderState::Orphaned => {
            Step::Settle(failed(reason::WATCHER_EXITED, obs, now_ms))
        }
        LeaderState::Alive | LeaderState::Legacy | LeaderState::Unknown => Step::Wait,
    }
}

/// The settle that ends a claimed timeout, once the stop has run.
pub(crate) fn timed_out(lock_still_held: bool, obs: &Observation, now_ms: i64) -> Outcome {
    let why = if lock_still_held {
        reason::LOCK_STILL_HELD
    } else {
        reason::TIMED_OUT
    };
    failed(why, obs, now_ms)
}

/// The build-watch's state before notice ids, the stop grace and acks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Derived {
    Running,
    Stopped,
    Restarting {
        restart_id: String,
        deadline_ms: i64,
    },
    FirstBuildFailed {
        restart_id: String,
    },
    RestartFailed {
        restart_id: String,
        reason: String,
    },
}

/// The state every engine on the checkout reads, in the plan's order:
/// 1. an unsettled restart;
/// 2. a built outcome, while its own watcher leads;
/// 3. a failed outcome, while the leader state and stop identity it saw hold;
/// 4. the live leader state.
pub(crate) fn derive(record: Option<&RestartRecord>, obs: &Observation) -> Derived {
    let live = if obs.leader.runs() {
        Derived::Running
    } else {
        Derived::Stopped
    };
    let Some(record) = record else {
        return live;
    };
    let Some(outcome) = &record.outcome else {
        return Derived::Restarting {
            restart_id: record.restart_id.clone(),
            deadline_ms: record.deadline_ms,
        };
    };
    match outcome.kind {
        OutcomeKind::Running | OutcomeKind::FirstBuildFailed => {
            let own_watcher_leads = obs.leader == LeaderState::Alive
                && outcome.watcher_token.is_some()
                && outcome.watcher_token == obs.leader_token;
            if own_watcher_leads
                && outcome.kind == OutcomeKind::FirstBuildFailed
                && obs.readiness != Readiness::Ready
            {
                Derived::FirstBuildFailed {
                    restart_id: record.restart_id.clone(),
                }
            } else {
                live
            }
        }
        OutcomeKind::RestartFailed => {
            let unchanged = outcome.leader_state.as_deref() == Some(obs.leader.as_str())
                && outcome.stop_id.as_deref() == Some(obs.stop_id.as_str());
            if unchanged {
                Derived::RestartFailed {
                    restart_id: record.restart_id.clone(),
                    reason: outcome.reason.clone().unwrap_or_default(),
                }
            } else {
                live
            }
        }
    }
}

/// The stop identity: the dead watcher's pid file, by pid and modification
/// time. It changes only when a new watcher starts, and survives restarts.
pub(crate) fn stop_id(dir: &Path) -> String {
    let path = dir.join("pid");
    let pid = std::fs::read_to_string(&path).unwrap_or_default();
    let mtime_ms = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|at| at.as_millis());
    match (pid.trim(), mtime_ms) {
        ("", _) | (_, None) => "none".to_owned(),
        (pid, Some(at)) => format!("{pid}@{at}"),
    }
}

pub(crate) fn read_record(dir: &Path) -> Option<RestartRecord> {
    let text = std::fs::read_to_string(dir.join(RECORD_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_record(dir: &Path, record: &RestartRecord) -> std::io::Result<()> {
    let path = dir.join(RECORD_FILE);
    let tmp = dir.join(format!("{RECORD_FILE}.{}.tmp", std::process::id()));
    let mut text = serde_json::to_string(record).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)
}

/// Under `restart.lock`, hand the record to `update`, and write it back when
/// `update` changed it.
pub(crate) fn with_record<T>(
    dir: &Path,
    update: impl FnOnce(&mut Option<RestartRecord>) -> T,
) -> std::io::Result<T> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LOCK_FILE))?;
    lock.lock_exclusive()?;
    let before = read_record(dir);
    let mut record = before.clone();
    let answer = update(&mut record);
    if record != before {
        if let Some(record) = &record {
            write_record(dir, record)?;
        }
    }
    drop(lock);
    Ok(answer)
}

/// Join the unsettled restart, or record a new one. Returns the restart and
/// whether this call created it, so only the creator spawns the start.
pub(crate) fn request(
    dir: &Path,
    workspace: &str,
    now_ms: i64,
) -> std::io::Result<(
    lucidos_engine::engine::engine_version::BuildWatchRestart,
    bool,
)> {
    with_record(dir, |record| {
        if let Some(current) = record.as_ref().filter(|current| current.unsettled()) {
            return (
                lucidos_engine::engine::engine_version::BuildWatchRestart {
                    restart_id: current.restart_id.clone(),
                    deadline_ms: current.deadline_ms,
                },
                false,
            );
        }
        let fresh = RestartRecord {
            restart_id: uuid::Uuid::new_v4().to_string(),
            requested_at_ms: now_ms,
            deadline_ms: now_ms + RESTART_DEADLINE.as_millis() as i64,
            workspace: Some(workspace.to_owned()),
            ..RestartRecord::default()
        };
        let answer = lucidos_engine::engine::engine_version::BuildWatchRestart {
            restart_id: fresh.restart_id.clone(),
            deadline_ms: fresh.deadline_ms,
        };
        *record = Some(fresh);
        (answer, true)
    })
}

/// Whether two reads of a record agree on everything a decision reads. A
/// writer that moved in between makes this tick wait for the next one.
pub(crate) fn same_inputs(seen: &RestartRecord, now: &RestartRecord) -> bool {
    seen.restart_id == now.restart_id
        && seen.watcher_pid == now.watcher_pid
        && seen.watcher_started_at == now.watcher_started_at
        && seen.reused_pid == now.reused_pid
        && seen.timing_out == now.timing_out
        && seen.outcome == now.outcome
}

#[cfg(test)]
#[path = "build_watch_restart_tests.rs"]
mod tests;
