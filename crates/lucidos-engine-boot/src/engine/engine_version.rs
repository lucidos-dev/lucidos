//! Engine-version identity + "new version available" detection.
//!
//! The dev half of the unified *Switch to new version* flow (see
//! `docs/plans/2026-07-01-new-engine-version-switch-flow.md`). An *Apply*
//! rebuilds the engine binary on disk in the background. A running engine then
//! detects that the on-disk binary differs from the one it runs, and surfaces
//! the switch. Mirrors the gateway self-reload (`GATEWAY_BUILD_ID`,
//! `gateway_update_available`).
//!
//! Packaged builds never rebuild from source, so `update_available` is always
//! false here and `BuildState` stays `Idle`. Their "new version" source is the
//! release updater, `updater.rs`.

use super::background_build::{BackgroundBuild, BuildHost, FinishedBuild};
use super::build_source::BuildSource;
use super::event_bus::{BusEvent, EventBus, SystemEvent};
use super::frontend_refresh::FrontendRefreshExt;
use super::service::boot_service;
use super::store_frontend::StoreFrontend;
use super::LucidosEngine;
use crate::paths::published_engine_exe;
use crate::paths::published_launch_dir;
pub use lucidos_core::engine::boot_types::{
    BuildFailure, BuildFailureKind, BuildWatchRestart, CommitGroup, CommitGroupKind, DeferredBuild,
    FrontendBuildWatch, PendingCommits, QueuedBuild, VersionStatus, ENGINE_BUILD_LOG_PATH,
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a `source_behind_head` verdict is reused before the underlying
/// `git diff` is re-run. Events can prompt several clients to read; a shared TTL
/// bounds the git fork to at most one per interval regardless of client count.
/// Short enough that a freshly-merged engine change surfaces within a few seconds.
const SOURCE_BEHIND_TTL: Duration = Duration::from_secs(3);

/// How long a [`PendingCommits`] read is reused before `git log` is re-run.
/// Same rationale and the same window as [`SOURCE_BEHIND_TTL`].
const PENDING_COMMITS_TTL: Duration = Duration::from_secs(3);

/// How many commit descriptions each [`CommitGroup`] carries. PER GROUP, not
/// across the range: a flat cap let forty doc commits crowd out the one `feat`
/// the user actually wanted to read about. The rest are counted
/// ([`CommitGroup::total`]) rather than named, because the toast is a glance,
/// not a changelog.
const PENDING_COMMIT_DESCRIPTION_CAP: usize = 5;

/// Max background rebuilds the self-heal driver auto-triggers for a single HEAD
/// before giving up (until HEAD moves). Bounds a genuinely broken `main` so it
/// can't spin builds forever; an Apply or a manual rebuild is always still
/// available. Debug builds are ~1 min, so this is a few minutes of retrying.
const SELF_HEAL_MAX_ATTEMPTS_PER_HEAD: u32 = 5;

/// Dev background-rebuild state. `Idle` in packaged (no source rebuild) and
/// between Applies; the Phase-2 build orchestration drives the transitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BuildState {
    /// No rebuild running and none pending.
    #[default]
    Idle,
    /// A background `cargo build` is in progress; the old engine keeps serving.
    ///
    /// Carries the moment it started so the status toast can count up while it
    /// runs. In the variant rather than beside it, so "building, but nobody
    /// knows since when" is unrepresentable. In-memory only: a build dies with
    /// the engine, and a restart starts from `Idle`.
    Building { started_at: Instant },
    /// Checking the published executable after a successful build.
    Verifying,
    /// The published executable is newer than the running engine and covers HEAD.
    ///
    /// Carries the HEAD whose delivery was proved, rather than assuming that
    /// a successful script built everything present when it finished.
    Ready {
        built_head: Option<String>,
        deferred: Option<DeferredRequest>,
    },
    /// An automatic build waiting for coding threads.
    Deferred(DeferredRequest),
    /// The rebuild failed. The old engine keeps running.
    ///
    /// Carries WHY, for the same reason `Building` carries its instant. The
    /// toast has to tell the user something they can act on. "Failed, but
    /// nobody knows why" is not representable: a failure no recognizer names
    /// still reports its exit status and last output line.
    Failed { reason: BuildFailure },
}

/// Ephemeral waiting request. Ready may retain one without hiding Switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeferredRequest {
    pub since: Instant,
    pub retrying: Option<BuildFailure>,
}

/// Why a background build failed, reduced to what a toast can carry.
/// The fresh retry budget belongs to the observed HEAD, including unknown.
#[derive(Default)]
struct DeliveryRetry {
    attempted: std::collections::HashSet<Option<String>>,
}
impl DeliveryRetry {
    fn can_fresh(&self, head: Option<&str>) -> bool {
        !self.attempted.contains(&head.map(str::to_owned))
    }

    fn fresh_for(&mut self, head: Option<&str>) -> bool {
        let head = head.map(str::to_owned);
        self.attempted.insert(head)
    }
}

async fn uncached_engine_disk_build_id() -> Option<String> {
    disk_build_id_at(&published_engine_exe()?).await
}

/// INVARIANT: Only a program inside a source store runs here. An agent can
/// replace every file of a checkout, its launch folder included.
#[doc(hidden)]
pub async fn disk_build_id_at(exe: &std::path::Path) -> Option<String> {
    lucidos_home::source_builds::store_holding(exe)?;
    build_id_printed_by(exe).await
}

#[doc(hidden)]
pub async fn build_id_printed_by(exe: &std::path::Path) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(exe)
            .arg("--build-id")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let id = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!id.is_empty()).then_some(id)
}

/// Longest summary a toast should carry. Past this the line stops being
/// readable on a phone, which is the device this whole shape exists for.
const BUILD_FAILURE_SUMMARY_CAP: usize = 200;

/// Reduce a failed build's output to the one line worth showing, and decide
/// whether retrying could ever change the answer.
///
/// `previous_summary` is the failure the build being reported was retrying, or
/// `None` when it was not retrying one. It is half of what sets
/// [`BuildFailure::repeatable`]; the recognized shape is the other half, and
/// the body says why neither is sufficient alone.
///
/// Pure, so every recognizer is testable without running a build.
///
/// Three recognizers, tried most specific first: a build-script panic, a cargo
/// error line, then the wrapper script's own `ERROR:` for a build that died
/// before cargo ran. See [`script_error`] for why the last one exists.
///
/// `None` when the output carries no error line at all. This function never
/// invents a cause; the caller reports what it saw instead, through
/// [`unrecognized_build_failure`].
pub fn classify_build_failure(
    output: &str,
    previous_summary: Option<&str>,
) -> Option<BuildFailure> {
    // The `error:` line and the panic message are two different things, and
    // for a build script the panic is the informative one: cargo's own line
    // only ever says "failed to run custom build command".
    let error_line = output
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("error:") || l.starts_with("error["));
    let panic_message = output
        .lines()
        .skip_while(|l| !l.contains("panicked at"))
        .nth(1)
        .map(str::trim)
        .filter(|l| !l.is_empty());

    let summary = cap_summary(
        panic_message
            .or(error_line)
            .or_else(|| script_error(output))?,
    );

    // BOTH halves are required, and each answers a way the other is wrong.
    //
    // Repetition alone over-fires, because a summary is not an identity. Two
    // unrelated type errors both read `error[E0308]: mismatched types`, so a
    // user fixing one and meeting the next would lose the button mid-progress.
    //
    // The shape alone over-fires too. A build script reporting a missing file
    // may be missing a real input, which a rebuild fixes once it is back.
    //
    // Record a specific recognized failure observed to survive a retry.
    let remedy = stale_artifact_remedy(output);
    Some(BuildFailure {
        repeatable: remedy.is_some() && previous_summary == Some(summary.as_str()),
        remedy,
        summary,
        kind: None,
        review: None,
    })
}

/// The failure no recognizer names, described by what the engine saw: the exit
/// status, and the last line the build printed.
///
/// This is what keeps a silent failure honest. A build can die before it
/// prints anything, and the toast then said the output could not be read. The
/// output had been read; there was none. Pure, so both shapes are testable.
pub fn unrecognized_build_failure(exit: &str, last_line: Option<&str>) -> BuildFailure {
    let summary = match last_line {
        Some(line) => format!("the build stopped ({exit}) after printing \"{line}\""),
        None => format!("the build stopped ({exit}) without printing anything"),
    };
    BuildFailure::plain(cap_summary(&summary))
}

/// Trim a summary to [`BUILD_FAILURE_SUMMARY_CAP`] without splitting a
/// character.
pub(crate) fn cap_summary(summary: &str) -> String {
    summary
        .get(..summary.floor_char_boundary(BUILD_FAILURE_SUMMARY_CAP))
        .unwrap_or(summary)
        .trim_end()
        .to_string()
}

/// The wrapper script's own refusal, for a build that died before cargo ran.
///
/// `web-dev.sh --engine-build` is a shell script and can fail on its own terms.
/// A missing tool, a Docker daemon that is down, a preflight that refuses. Each
/// prints `ERROR:` at line start, the convention every `scripts/lib/*.sh` uses,
/// and none is a cargo diagnostic. The two recognizers above therefore find
/// nothing, while the script's own line names the cause.
///
/// RANKED LAST, after the panic and the cargo error, and that ordering is the
/// point. A compile failure is the more specific cause whenever both appear.
///
/// Returns the text AFTER the marker. `ERROR:` is how the script shouts, not
/// part of what it says, and the toast already frames the line as a failure. A
/// blank remainder is no answer, so it falls through to the next `ERROR:` line.
fn script_error(output: &str) -> Option<&str> {
    output
        .lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix("ERROR:"))
        .map(str::trim)
        .find(|l| !l.is_empty())
}

/// `cargo clean` for a build script that failed on a path which is not there.
/// That is the shape of a stale cached artifact (ADR 0079). Such a binary is
/// reused across checkouts sharing a target directory. It can therefore name a
/// tree that is gone, which cargo calls fresh forever.
///
/// A SUGGESTION, never a proof. The same output comes from a build script whose
/// input is genuinely missing. There a clean fixes nothing and restoring the
/// file fixes everything. So this names a likely fix beside the error, and
/// never decides whether Retry is offered.
fn stale_artifact_remedy(output: &str) -> Option<String> {
    let build_script_failed = output.contains("failed to run custom build command");
    let path_missing = output.contains("No such file or directory") || output.contains("NotFound");
    if !(build_script_failed && path_missing) {
        return None;
    }
    Some(match failing_package(output) {
        Some(pkg) => format!("cargo clean -p {pkg}"),
        None => "cargo clean".to_string(),
    })
}

/// The package name out of cargo's ``failed to run custom build command for
/// `name v1.2.3 (/path)` `` line, so the remedy can name `-p <package>`.
///
/// `None` rather than a guess when the line is not shaped as expected: a wrong
/// `-p` would send the user to clean a package that is not the broken one.
fn failing_package(output: &str) -> Option<&str> {
    let tail = output.split("custom build command for `").nth(1)?;
    let name = tail.split([' ', '`']).next()?;
    (!name.is_empty()).then_some(name)
}

impl BuildState {
    /// Kebab-case wire tag for the version-status response.
    pub fn as_wire(&self) -> &'static str {
        match self {
            BuildState::Idle => "idle",
            BuildState::Deferred(_) => "deferred",
            BuildState::Building { .. } => "building",
            BuildState::Verifying => "verifying",
            BuildState::Ready { .. } => "ready",
            BuildState::Failed { .. } => "failed",
        }
    }

    /// Why this build failed, or `None` when it is not a failed build.
    pub fn failure(&self) -> Option<&BuildFailure> {
        match self {
            BuildState::Failed { reason } => Some(reason),
            BuildState::Deferred(deferred) => deferred.retrying.as_ref(),
            _ => None,
        }
    }

    pub fn deferred(&self) -> Option<&DeferredRequest> {
        match self {
            Self::Deferred(deferred)
            | Self::Ready {
                deferred: Some(deferred),
                ..
            } => Some(deferred),
            _ => None,
        }
    }

    pub(crate) fn with_deferral(self) -> Self {
        if self.deferred().is_some() {
            return self;
        }
        let deferred = DeferredRequest {
            since: Instant::now(),
            retrying: self.failure().cloned(),
        };
        match self {
            Self::Ready { built_head, .. } => Self::Ready {
                built_head,
                deferred: Some(deferred),
            },
            _ => Self::Deferred(deferred),
        }
    }

    /// A fresh `Building` stamped with now. The one constructor, so every build
    /// start records its own clock rather than inheriting a caller's.
    pub fn building_now() -> Self {
        BuildState::Building {
            started_at: Instant::now(),
        }
    }

    /// How long this build has been running, or `None` when it isn't one.
    pub fn elapsed(&self) -> Option<Duration> {
        match self {
            BuildState::Building { started_at } => Some(started_at.elapsed()),
            _ => None,
        }
    }

    /// A finished build stamped with the HEAD it was started from. The one
    /// constructor for `Ready`, so a completion site cannot forget the stamp.
    pub fn ready_from(built_head: Option<String>) -> Self {
        BuildState::Ready {
            built_head,
            deferred: None,
        }
    }

    /// A failed build carrying why. The one constructor for `Failed`, matching
    /// its two siblings above.
    pub fn failed_with(reason: BuildFailure) -> Self {
        BuildState::Failed { reason }
    }
}

/// Memoized on-disk binary build id, keyed by the running binary's last-seen
/// mtime. A `None` mtime means "not yet checked"; a `None` `disk_build_id` means
/// the id couldn't be read (binary mid-rewrite / spawn failure / packaged).
#[derive(Default)]
pub struct UpdateCheck {
    last_mtime: Option<std::time::SystemTime>,
    disk_build_id: Option<String>,
}

/// May an observation that began at `started` replace the cached one, stamped
/// `stored`? Only when no later observation already wrote. A slow probe that
/// began before HEAD moved would otherwise overwrite the watcher's newer
/// verdict, and the watcher would never announce the change again.
fn observation_is_newest(stored: Option<Instant>, started: Instant) -> bool {
    stored.is_none_or(|at| at <= started)
}

struct InFlightProbe<T> {
    id: u64,
    rx: tokio::sync::watch::Receiver<Option<T>>,
}

struct SingleflightState<T> {
    /// When the last completed observation finished (monotonic; gates TTL).
    completed_at: Option<Instant>,
    /// When the read behind `value` started (gates out-of-order rejection).
    observed_at: Option<Instant>,
    /// Cached value, `None` when cold (never observed).
    value: Option<T>,
    next_id: u64,
    in_flight: Option<InFlightProbe<T>>,
}

impl<T> Default for SingleflightState<T> {
    fn default() -> Self {
        Self {
            completed_at: None,
            observed_at: None,
            value: None,
            next_id: 0,
            in_flight: None,
        }
    }
}

impl<T> SingleflightState<T> {
    /// Store a finished read unless a later-started read already stored its
    /// answer. Updates `completed_at` monotonically so slow probes never
    /// self-expire or regress a newer completion timestamp.
    fn record(&mut self, started: Instant, completed: Instant, value: T) {
        if observation_is_newest(self.observed_at, started) {
            self.observed_at = Some(started);
            self.value = Some(value);
            self.completed_at = Some(match self.completed_at {
                Some(prev) => prev.max(completed),
                None => completed,
            });
        }
    }
}

struct InFlightGuard<T> {
    state: Arc<std::sync::Mutex<SingleflightState<T>>>,
    id: u64,
    armed: bool,
}

impl<T> Drop for InFlightGuard<T> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.in_flight.as_ref().is_some_and(|f| f.id == self.id) {
                state.in_flight = None;
            }
        }
    }
}

enum ProbeAction<T, Fut> {
    Wait(tokio::sync::watch::Receiver<Option<T>>),
    Lead {
        id: u64,
        started: Instant,
        tx: tokio::sync::watch::Sender<Option<T>>,
        rx: tokio::sync::watch::Receiver<Option<T>>,
        fut: Fut,
    },
}

async fn wait_for_probe<T: Clone>(mut rx: tokio::sync::watch::Receiver<Option<T>>) -> Option<T> {
    loop {
        if let Some(val) = rx.borrow_and_update().as_ref() {
            return Some(val.clone());
        }
        if rx.changed().await.is_err() {
            return rx.borrow().clone();
        }
    }
}

/// Singleflight TTL cache shared by the version-status git probes.
///
/// In-flight ownership is tracked separately from TTL freshness
/// (`completed_at`). Each probe runs in a detached task so cancelling one
/// caller never orphans a duplicate git child. Freshness stamps monotonically
/// at completion so slow probes do not self-expire.
pub struct SingleflightTtlCache<T> {
    state: Arc<std::sync::Mutex<SingleflightState<T>>>,
}

impl<T> Default for SingleflightTtlCache<T> {
    fn default() -> Self {
        Self {
            state: Arc::new(std::sync::Mutex::new(SingleflightState::default())),
        }
    }
}

impl<T> Clone for SingleflightTtlCache<T> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<T> SingleflightTtlCache<T> {
    async fn get_or_refresh<F, Fut>(
        &self,
        ttl: Duration,
        stale_while_revalidate: bool,
        probe: F,
    ) -> T
    where
        T: Clone + Default + Send + Sync + 'static,
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = T> + Send + 'static,
    {
        let mut probe = Some(probe);
        loop {
            let action = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.completed_at.is_some_and(|at| at.elapsed() < ttl) {
                    if let Some(value) = &state.value {
                        return value.clone();
                    }
                }
                if let Some(in_flight) = &state.in_flight {
                    if stale_while_revalidate {
                        if let Some(value) = &state.value {
                            return value.clone();
                        }
                    }
                    ProbeAction::Wait(in_flight.rx.clone())
                } else if let Some(make_probe) = probe.take() {
                    let id = state.next_id;
                    state.next_id = state.next_id.wrapping_add(1);
                    let (tx, rx) = tokio::sync::watch::channel(None);
                    state.in_flight = Some(InFlightProbe { id, rx: rx.clone() });
                    let started = Instant::now();
                    ProbeAction::Lead {
                        id,
                        started,
                        tx,
                        rx,
                        fut: make_probe(),
                    }
                } else {
                    return state.value.clone().unwrap_or_default();
                }
            };

            match action {
                ProbeAction::Wait(rx) => {
                    if let Some(value) = wait_for_probe(rx).await {
                        return value;
                    }
                    // The previous leader task exited without publishing a value;
                    // loop to re-check freshness or take over if we still hold `probe`.
                }
                ProbeAction::Lead {
                    id,
                    started,
                    tx,
                    rx,
                    fut,
                } => {
                    let state_for_task = Arc::clone(&self.state);
                    tokio::spawn(async move {
                        let mut guard = InFlightGuard {
                            state: Arc::clone(&state_for_task),
                            id,
                            armed: true,
                        };
                        let value = fut.await;
                        let completed = Instant::now();
                        {
                            let mut state =
                                state_for_task.lock().unwrap_or_else(|e| e.into_inner());
                            state.record(started, completed, value.clone());
                            if state.in_flight.as_ref().is_some_and(|f| f.id == id) {
                                state.in_flight = None;
                            }
                        }
                        guard.armed = false;
                        let _ = tx.send(Some(value));
                    });
                    if let Some(value) = wait_for_probe(rx).await {
                        return value;
                    }
                    return self
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .value
                        .clone()
                        .unwrap_or_default();
                }
            }
        }
    }

    /// The answer changed just now, so the next caller probes again. A probe
    /// that runs already may have read the old state. No later caller joins it,
    /// and its answer is not kept.
    fn forget(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.completed_at = None;
        state.observed_at = Some(Instant::now());
        state.in_flight = None;
    }

    #[cfg(test)]
    fn record_for_test(&self, started: Instant, completed: Instant, value: T) {
        self.state.lock().unwrap().record(started, completed, value);
    }

    #[cfg(test)]
    fn set_completed_at_for_test(&self, completed_at: Option<Instant>) {
        self.state.lock().unwrap().completed_at = completed_at;
    }

    #[cfg(test)]
    fn completed_at_for_test(&self) -> Option<Instant> {
        self.state.lock().unwrap().completed_at
    }

    #[cfg(test)]
    fn value_for_test(&self) -> Option<T>
    where
        T: Clone,
    {
        self.state.lock().unwrap().value.clone()
    }
}

/// Throttled singleflight cache of the `source_behind_head` verdict (see
/// [`LucidosEngine::source_behind_head`]). TTL-gated by `SOURCE_BEHIND_TTL`.
pub type SourceBehindCache = SingleflightTtlCache<bool>;

/// Throttled singleflight cache of the checkout's HEAD sha (see
/// [`LucidosEngine::head_sha`]). A cached `None` is a cached UNKNOWN,
/// deliberately cached so a broken git is not re-forked on every poll.
pub type HeadShaCache = SingleflightTtlCache<Option<String>>;

/// Throttled singleflight cache of [`LucidosEngine::pending_commits`].
/// A cached `None` is a cached UNKNOWN, cached so a wedged git is not
/// re-forked per poll.
pub type PendingCommitsCache = SingleflightTtlCache<Option<PendingCommits>>;

/// How a DIFFERENT on-disk engine binary relates to the running one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiskRelation {
    /// On-disk commit is a strict ancestor of the running commit (downgrade).
    Older,
    /// Clean builds on different commits with no restart-requiring files
    /// changed between them (e.g. a peer workspace rebuilt HEAD after a
    /// frontend-only commit).
    NoEngineChange,
    /// A genuine upgrade (or indeterminate, which fails safe to upgrade).
    Upgrade,
}

/// Memoized upgrade relation for the on-disk binary (see
/// [`LucidosEngine::disk_binary_is_upgrade`]). Keyed by the on-disk build id
/// alone, because the RUNNING id is a compile-time constant.
#[derive(Default)]
pub struct DiskDirectionCache {
    disk_id: Option<String>,
    relation: Option<DiskRelation>,
}

/// The variable that pins an engine to the build it runs. Only
/// `scripts/lib/e2e.sh` sets it, so a commit landing in the checkout mid-run
/// cannot rebuild the e2e engine or raise a version toast over its specs.
pub const PIN_ENGINE_VERSION_ENV: &str = "LUCIDOS_PIN_ENGINE_VERSION";

/// Does this dev engine look past its own build for a newer version?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionTracking {
    /// A newer HEAD or on-disk binary is a new version, and self-heal rebuilds
    /// toward it. Every engine but the e2e one.
    FollowCheckout,
    /// The build this engine runs is the newest it will ever report. Nothing
    /// newer surfaces, and self-heal never rebuilds.
    PinnedToBuild,
}

impl VersionTracking {
    /// Read [`PIN_ENGINE_VERSION_ENV`]. Once, at construction: a run is pinned
    /// for its whole life or not at all.
    pub fn from_env() -> Self {
        Self::from_flag(std::env::var_os(PIN_ENGINE_VERSION_ENV).as_deref())
    }

    /// Only `1` pins, the convention `LUCIDOS_PACKAGED` uses. Anything else
    /// follows the checkout, so a stray value can never freeze a dev engine.
    fn from_flag(flag: Option<&std::ffi::OsStr>) -> Self {
        if flag.is_some_and(|v| v == "1") {
            VersionTracking::PinnedToBuild
        } else {
            VersionTracking::FollowCheckout
        }
    }
}

/// May an engine report a version newer than the one it runs?
///
/// The one gate three probes share: [`LucidosEngine::source_behind_head`]
/// (which also drives self-heal), the on-disk binary check, and the
/// served-frontend peer sync. Packaged engines learn of new versions from the
/// release updater instead, so they answer no too.
fn newer_version_visible(tracking: VersionTracking, packaged: bool) -> bool {
    tracking == VersionTracking::FollowCheckout && !packaged
}

/// Per-HEAD self-heal attempt bookkeeping (see
/// [`LucidosEngine::self_heal_engine_version_if_needed`]). `head` is the HEAD
/// the attempts were counted for; when HEAD moves the counter resets.
#[derive(Default)]
pub struct SelfHealState {
    head: Option<String>,
    attempts: u32,
}

impl SelfHealState {
    fn request(
        &mut self,
        head: Option<String>,
        state: &BuildState,
        deferral: &super::build_deferral::BuildDeferral,
    ) -> bool {
        if self.head != head {
            self.head = head;
            self.attempts = 0;
        }
        if self.attempts >= SELF_HEAL_MAX_ATTEMPTS_PER_HEAD
            || (self.attempts > 0 && state.failure().is_some())
            || matches!(state, BuildState::Building { .. } | BuildState::Verifying)
        {
            return false;
        }
        if matches!(deferral, super::build_deferral::BuildDeferral::Admit) {
            self.attempts += 1;
        }
        true
    }
}

/// Stands in for a holder that recorded no label.
const UNLABELLED_HOLDER: &str = "a build";

/// Is the build running in process group `our_group` queued for a slot?
///
/// Queued means every slot is held and no holder is in our group. A slot's
/// holder is the `lucidos build-slot` wrapper, which stays in the build's group
/// on purpose (ADR 0070). So a holder in our group means we compile.
/// Pure over the probe results, so each case is testable without a pool.
fn queued_behind(
    our_group: Option<u32>,
    slots: &[lucidos_build_slot::SlotState],
    group_of: impl Fn(u32) -> Option<u32>,
) -> Option<QueuedBuild> {
    let our_group = our_group?;
    if slots.is_empty() {
        return None;
    }
    let mut holders = Vec::with_capacity(slots.len());
    for slot in slots {
        let holder = slot.holder.as_ref()?;
        if holder.pid.and_then(&group_of) == Some(our_group) {
            return None;
        }
        holders.push(if holder.label.is_empty() {
            UNLABELLED_HOLDER.to_string()
        } else {
            holder.label.clone()
        });
    }
    Some(QueuedBuild { holders })
}

pub(crate) trait EngineVersionExt {
    fn newer_version_visible(&self) -> bool;
    async fn clear_failed_build_state(
        &self,
        generation: u64,
        reason: FailedBuildSupersession,
    ) -> bool;
    async fn running_covers_head(&self) -> bool;
    async fn failed_build_superseded(
        &self,
        update_available: bool,
        disk_build_id: Option<&str>,
    ) -> Option<FailedBuildSupersession>;
    async fn engine_disk_build_id(&self) -> Option<String>;
    async fn disk_binary_is_upgrade(&self) -> bool;
    async fn disk_binary_has_engine_upgrade(&self) -> bool;
    async fn disk_id_is_upgrade(&self, disk: Option<&str>) -> bool;
    async fn disk_id_has_engine_upgrade(&self, disk: Option<&str>) -> bool;
    async fn disk_relation(&self, disk_id: &str) -> DiskRelation;
    async fn source_behind_head(&self) -> bool;
    async fn only_unreviewed_work_is_new(&self) -> Option<BuildFailure>;
    async fn head_sha(&self) -> Option<String>;
    async fn running_is_ahead_of_head(&self) -> bool;
    async fn version_status(&self) -> VersionStatus;
    fn build_queued(&self) -> Option<QueuedBuild>;
    async fn engine_build_log_path(&self) -> std::path::PathBuf;
    fn forget_head(&self);
    async fn pending_commits(&self) -> Option<PendingCommits>;
    async fn self_heal_engine_version_if_needed(self: &Arc<Self>);
    fn join_or_start_background_rebuild(self: &Arc<Self>);
    async fn automatic_background_rebuild(self: &Arc<Self>)
        -> super::build_deferral::BuildDeferral;
    async fn start_deferred_build_if_admitted(self: &Arc<Self>);
    fn restart_background_rebuild(self: &Arc<Self>);
    async fn record_engine_version_activated(&self);
}

impl EngineVersionExt for LucidosEngine {
    /// [`newer_version_visible`] for this engine.
    fn newer_version_visible(&self) -> bool {
        newer_version_visible(
            boot_service(self).version_tracking,
            crate::runtime::is_packaged(),
        )
    }

    /// Clear `BuildState::Failed` back to `Idle` only if `generation` is still
    /// the current build generation, and announce the transition to connected
    /// clients. Guards against wiping a newer build's failure that landed while
    /// the async supersession probes ran.
    async fn clear_failed_build_state(
        &self,
        generation: u64,
        reason: FailedBuildSupersession,
    ) -> bool {
        let cleared = super::background_build::with_current_build(self, generation, || {
            clear_failed_build_state_in(&boot_service(self).build_state)
        })
        .unwrap_or(false);
        if !cleared {
            return false;
        }
        crate::log_legacy!(
            "[Rebuild] clearing stale build failure: {}",
            reason.detail()
        );
        self.emit_build_state_changed(&BuildState::Idle).await;
        true
    }

    /// Positive git proof that the running engine already covers HEAD. Returns
    /// `false` when git cannot answer or version tracking is disabled, so an
    /// unknown probe never wipes a real build failure.
    async fn running_covers_head(&self) -> bool {
        if !self.newer_version_visible() {
            return false;
        }
        self.engine_source_matches_head().await == Some(true)
            || self.running_is_ahead_of_head().await
    }

    /// Whether a recorded `BuildState::Failed` is superseded by current repo
    /// and on-disk state.
    async fn failed_build_superseded(
        &self,
        update_available: bool,
        disk_build_id: Option<&str>,
    ) -> Option<FailedBuildSupersession> {
        if self
            .build_state()
            .failure()
            .is_some_and(|f| f.needs_owner())
        {
            return None;
        }
        let running_covers = self.running_covers_head().await;
        if running_covers {
            return failed_build_supersession(true, update_available, None);
        }
        let (Some(head), Ok(source)) = (self.head_sha().await, BuildSource::current()) else {
            return None;
        };
        failed_build_supersession_in_repo(
            false,
            update_available,
            disk_build_id,
            Some(&head),
            &source,
        )
        .await
    }

    /// The on-disk engine binary's build id (dev), or `None` when packaged or the
    /// id can't be read (binary mid-rewrite / spawn failure). Cheap on the steady
    /// path: only forks `current_exe --build-id` when the binary's mtime has moved
    /// since the last check; otherwise reuses the cached id. Mirrors
    /// `gateway_update_available`'s memoization.
    async fn engine_disk_build_id(&self) -> Option<String> {
        if crate::runtime::is_packaged() {
            return None;
        }
        let exe = published_engine_exe()?;
        let mtime = std::fs::metadata(&exe).and_then(|m| m.modified()).ok();
        let boot = boot_service(self);
        {
            let cache = boot.update_check.lock().unwrap();
            if cache.last_mtime == mtime {
                return cache.disk_build_id.clone();
            }
        }
        let Some(disk_id) = uncached_engine_disk_build_id().await else {
            // Observation cache may retain its last value; delivery proof never does.
            return boot.update_check.lock().unwrap().disk_build_id.clone();
        };
        let disk_id = Some(disk_id);
        let mut cache = boot.update_check.lock().unwrap();
        cache.last_mtime = mtime;
        cache.disk_build_id = disk_id.clone();
        disk_id
    }

    /// Is the on-disk binary a genuine UPGRADE target for this running engine,
    /// so that switching onto it is a step FORWARD?
    ///
    /// The naive test is `disk_build_id != ENGINE_BUILD_ID`, but *different* is
    /// not *newer*. Co-located dev workspaces share one checkout and one
    /// published launch binary (ADR 0022 and 0063). The binary on disk is
    /// therefore written routinely by something other than this workspace. When
    /// what lands is OLDER, the difference test announces a **downgrade** as a
    /// new version. Switching then leaves the engine behind HEAD, so self-heal
    /// rebuilds and the pair ping-pongs forever.
    ///
    /// Direction is therefore decided by git ancestry over the two ids' commit
    /// prefixes. A disk commit that is a STRICT ANCESTOR of the running commit
    /// is provably older and vetoes the update. Everything indeterminate falls
    /// back to the difference test. That removes a false positive without adding
    /// a way to MISS a real update, which is the worse failure.
    ///
    /// The ancestry answer is memoized per on-disk build id, in
    /// [`DiskDirectionCache`], and only consulted when the ids differ. So
    /// `git merge-base` runs at most once per distinct on-disk binary.
    async fn disk_binary_is_upgrade(&self) -> bool {
        let disk = self.engine_disk_build_id().await;
        self.disk_id_is_upgrade(disk.as_deref()).await
    }

    /// Whether the on-disk binary has an engine upgrade over the running one,
    /// without the [`VersionTracking::PinnedToBuild`] announcement gate.
    /// Frontend refresh uses this so a pinned engine still vetoes a dirty peer
    /// binary at the same commit.
    async fn disk_binary_has_engine_upgrade(&self) -> bool {
        if crate::runtime::is_packaged() {
            return false;
        }
        let disk = self.engine_disk_build_id().await;
        self.disk_id_has_engine_upgrade(disk.as_deref()).await
    }

    /// [`Self::disk_binary_is_upgrade`] for an on-disk id the caller already
    /// read. `version_status` then reports the id and the verdict from ONE
    /// read, so they cannot straddle an mtime change and disagree.
    async fn disk_id_is_upgrade(&self, disk: Option<&str>) -> bool {
        if !self.newer_version_visible() {
            return false;
        }
        self.disk_id_has_engine_upgrade(disk).await
    }

    async fn disk_id_has_engine_upgrade(&self, disk: Option<&str>) -> bool {
        let Some(disk) = disk else {
            return false; // packaged or unreadable: nothing to switch onto
        };
        if disk == crate::build_identity().id {
            return false; // identical build, no git needed
        }
        disk_upgrade_verdict(
            Some(disk),
            crate::build_identity().id,
            self.disk_relation(disk).await,
        )
    }

    /// Cached relation between `disk_id` and the running engine's build id.
    /// Rejects both downgrades (on-disk commit is a strict ancestor) and
    /// clean-tree peer rebuilds where no restart-requiring file changed
    /// between the two commits. Logs the downgrade case once per distinct
    /// on-disk build id, so a downgrade is diagnosable from the engine log.
    async fn disk_relation(&self, disk_id: &str) -> DiskRelation {
        let boot = boot_service(self);
        {
            let cache = boot.disk_direction_cache.lock().unwrap();
            if cache.disk_id.as_deref() == Some(disk_id) {
                if let Some(relation) = cache.relation {
                    return relation;
                }
            }
        }
        let source = BuildSource::current().ok();
        let relation =
            probe_disk_relation(source.as_ref(), disk_id, crate::build_identity().id).await;
        if relation == DiskRelation::Older {
            crate::log_legacy!(
                "[Rebuild] on-disk engine binary ({}) is OLDER than the running engine ({}): \
                 not offering a downgrade as a new version. Something rebuilt an earlier checkout \
                 state over target/debug; `web-dev.sh -w <ws> -b` rebuilds it forward.",
                disk_id,
                crate::build_identity().id
            );
        }
        let mut cache = boot.disk_direction_cache.lock().unwrap();
        cache.disk_id = Some(disk_id.to_string());
        cache.relation = Some(relation);
        relation
    }

    /// Whether the engine SOURCE is behind HEAD by a restart-requiring change.
    /// A NEW engine version then exists in source even with no fresh binary on
    /// disk. Reuses [`Self::engine_source_matches_head`], the SAME git
    /// classifier the frontend-only-Apply veto uses, so this signal and that
    /// veto agree by construction. TTL-cached by [`SOURCE_BEHIND_TTL`].
    /// Dev-only: false packaged.
    ///
    /// Direction-guarded for the same reason [`Self::disk_binary_is_upgrade`]
    /// is. `engine_source_matches_head` compares the two trees with a two-dot
    /// `git diff <running-commit> HEAD`, which is symmetric: it reports a
    /// difference whether HEAD is ahead of the running engine or behind it. An
    /// engine running a commit that HEAD is an ancestor of is not behind
    /// anything. Claiming otherwise pins a permanent pending-version toast and a
    /// self-heal build storm on a workspace that is already current.
    ///
    /// Always false for a pinned engine, which is what keeps self-heal from
    /// rebuilding it: see [`VersionTracking::PinnedToBuild`].
    async fn source_behind_head(&self) -> bool {
        if !self.newer_version_visible() {
            return false;
        }
        let boot = boot_service(self);
        let head_sha_cache = boot.head_sha_cache.clone();
        boot.source_behind_cache
            .get_or_refresh(SOURCE_BEHIND_TTL, false, move || async move {
                // `Some(false)` means a restart-requiring change is pending between the
                // running engine's commit and HEAD. `Some(true)` (frontend-only) and
                // `None` (git unavailable) both read as not behind.
                if own_source_matches_head().await != Some(false) {
                    return false;
                }
                !running_is_ahead_of_head_with(&head_sha_cache).await
            })
            .await
    }

    /// Why a build now would compile nothing new: `main` has commits that wait
    /// for the owner, and the newest binary covers everything before them.
    async fn only_unreviewed_work_is_new(&self) -> Option<BuildFailure> {
        let source = BuildSource::current().ok()?;
        if !source.main_waits_for_the_owner().await {
            return None;
        }
        let head = source.head().await?;
        let newest = uncached_engine_disk_build_id()
            .await
            .unwrap_or_else(|| crate::build_identity().id.to_string());
        let covered = build_covers_commit(build_id_commit(&newest)?, &head, &source).await;
        (covered == Some(true)).then(|| {
            BuildFailure::delivery(
                BuildFailureKind::AwaitsReview,
                "main has commits to review before a build.",
            )
        })
    }

    /// The commit builds should reach, TTL-cached ([`SOURCE_BEHIND_TTL`]), or
    /// `None` when nothing could say.
    ///
    /// The version-status response and self-heal driver's per-HEAD budget
    /// share this cache. Uncached, that is a
    /// `git rev-parse` per caller per version-status read, on a
    /// question whose answer only changes when someone commits. Dev-only: no
    /// caller reaches it packaged.
    async fn head_sha(&self) -> Option<String> {
        cached_head_sha(&boot_service(self).head_sha_cache).await
    }

    /// The build target moved just now, so ask about it again.
    fn forget_head(&self) {
        let boot = boot_service(self);
        boot.source_behind_cache.forget();
        boot.head_sha_cache.forget();
    }

    /// Is the running engine's commit a strict DESCENDANT of HEAD, so that this
    /// engine is ahead of the checkout rather than behind it? The direction
    /// guard for [`Self::source_behind_head`]. `false` whenever git cannot tell,
    /// so an indeterminate answer changes nothing.
    async fn running_is_ahead_of_head(&self) -> bool {
        running_is_ahead_of_head_with(&boot_service(self).head_sha_cache).await
    }

    /// Full version status for `GET /api/v1/engine/version-status`. A newer
    /// engine is available when the on-disk binary is readable, differs from the
    /// running one, and is not provably OLDER than it. See
    /// [`Self::disk_binary_is_upgrade`], which is always false packaged.
    async fn version_status(&self) -> VersionStatus {
        let boot = boot_service(self);
        let disk_build_id = self.engine_disk_build_id().await;
        let (update_available, source_behind_head) = tokio::join!(
            self.disk_id_is_upgrade(disk_build_id.as_deref()),
            self.source_behind_head(),
        );
        // Fail-OPEN-to-false probe: an indeterminate answer must not read as "a
        // build is running", which would hide the Rebuild escape hatch.
        let shared_build_in_progress = !crate::runtime::is_packaged()
            && boot.engine_build_runner.shared_engine_build_lock_held();
        let generation = boot.background_build.generation();
        let mut build_state = self.build_state();
        if matches!(build_state, BuildState::Failed { .. }) {
            if let Some(reason) = self
                .failed_build_superseded(update_available, disk_build_id.as_deref())
                .await
            {
                self.clear_failed_build_state(generation, reason).await;
                build_state = self.build_state();
            }
        }
        let need_pending = wants_pending_commits(
            build_state.elapsed().is_some(),
            shared_build_in_progress,
            source_behind_head,
            update_available,
        );
        // The HEAD rides the SAME gate, for the same reason. It only ever
        // answers "which pending version is this?", so a workspace with nothing
        // pending has no question to answer.
        let (pending_commits, head_commit) = tokio::join!(
            async {
                if need_pending {
                    self.pending_commits().await
                } else {
                    None
                }
            },
            async {
                if source_behind_head {
                    self.head_sha().await
                } else {
                    None
                }
            },
        );
        let build_deferred = if let Some(deferred) = build_state.deferred() {
            match super::build_deferral::active_coding_threads(self.pool()).await {
                Ok(active) => Some(DeferredBuild {
                    coding_threads: active.count,
                    threads: active.threads,
                    deferred_ms: u64::try_from(deferred.since.elapsed().as_millis())
                        .unwrap_or(u64::MAX),
                }),
                Err(error) => {
                    super::build_deferral::log_unreadable_once(&error);
                    None
                }
            }
        } else {
            None
        };
        let message = super::owner_message::owner_message(self).await;
        let (build_state_wire, build_failure) = with_owner_message(&build_state, message);
        VersionStatus {
            build_id: crate::build_identity().id.to_string(),
            update_available,
            disk_build_id,
            packaged: crate::runtime::is_packaged(),
            build_state: build_state_wire,
            source_behind_head,
            head_commit,
            build_failure,
            shared_build_in_progress,
            build_elapsed_ms: build_state
                .elapsed()
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            build_queued: self.build_queued(),
            build_deferred,
            pending_commits,
            frontend_build_watch: boot.frontend_build_watch.lock().unwrap().clone(),
            frontend_refresh_elapsed_ms: self
                .frontend_refresh_elapsed()
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        }
    }

    /// Whether this engine's own rebuild is waiting for a build slot. Reads
    /// the pool only while a build of ours runs, so an idle engine probes
    /// nothing. An unreadable pool is not a queue.
    ///
    /// The build also runs steps that hold no slot, such as publishing and the
    /// SDK build. A priority waiter must be up, or those would read as queued.
    async fn engine_build_log_path(&self) -> std::path::PathBuf {
        let state = self.build_state();
        if state.elapsed().is_none() {
            if let Some(log) = super::owner_message::review_log().await {
                return log;
            }
        }
        build_log_path(
            state.failure().and_then(|failure| failure.kind.as_ref()),
            self.workspace_path(),
            StoreFrontend::current().as_ref(),
        )
    }

    fn build_queued(&self) -> Option<QueuedBuild> {
        if crate::runtime::is_packaged() {
            return None;
        }
        let group = boot_service(self)
            .build_process_group
            .load(Ordering::SeqCst);
        if group == 0 {
            return None;
        }
        let pool = lucidos_build_slot::BuildSlotPool::open().ok()?;
        if !pool.priority_waiting() {
            return None;
        }
        queued_behind(
            Some(group),
            &pool.status(),
            crate::runtime::spawn_env::process_group_of,
        )
    }

    /// The [`PendingCommits`] a switch would bring, or `None` when git could
    /// not answer. TTL-cached ([`PENDING_COMMITS_TTL`]) so the `git log` runs
    /// at most once per interval across all status readers. Warm refreshes
    /// serve the previous value while one probe runs; cold callers await it.
    async fn pending_commits(&self) -> Option<PendingCommits> {
        if crate::runtime::is_packaged() {
            return None;
        }
        let running = build_id_commit(crate::build_identity().id);
        let source = BuildSource::current().ok();
        let served = self.served_frontend_source_commit();
        boot_service(self)
            .pending_commits_cache
            .get_or_refresh(PENDING_COMMITS_TTL, true, move || async move {
                let (Some(running), Some(source)) = (running, source) else {
                    return None;
                };
                pending_commits_since(running, served.as_deref(), &source).await
            })
            .await
    }

    /// One periodic self-heal tick (dev only). Retriggers a background rebuild
    /// when the engine SOURCE is behind HEAD with no fresh binary on disk. The
    /// shared binary then advances and the Switch surfaces, with no manual
    /// `web-dev.sh -b`.
    ///
    /// Coordinated and bounded:
    /// - Skips when a co-located engine is already building (shared-lock probe),
    ///   so the N workspaces do not stampede the shared `target/`.
    /// - Skips when a genuine UPGRADE is already on disk
    ///   ([`Self::disk_binary_is_upgrade`]), since switching is next rather than
    ///   rebuilding. Deliberately the SAME question `update_available` asks, so
    ///   the two can never disagree. A bare `disk != running` here would read an
    ///   OLDER binary as fresh and suppress the rebuild that would fix it.
    /// - Bounded to [`SELF_HEAL_MAX_ATTEMPTS_PER_HEAD`] per HEAD, so a broken
    ///   `main` cannot spin builds forever. The count resets when HEAD moves.
    /// - Stops after a named failure for this HEAD; explicit Retry stays available.
    ///
    /// No-op packaged, in manual build mode, or when git is unavailable. Driven by the dev periodic
    /// loop in `frontend_tasks`.
    async fn self_heal_engine_version_if_needed(self: &Arc<Self>) {
        if crate::runtime::is_packaged() || !self.automatic_source_builds_enabled().await {
            return;
        }
        let boot = boot_service(self);
        if !self.source_behind_head().await {
            *boot.self_heal_state.lock().unwrap() = SelfHealState::default();
            let generation = boot.background_build.generation();
            if matches!(self.build_state(), BuildState::Failed { .. })
                && self.running_covers_head().await
            {
                self.clear_failed_build_state(
                    generation,
                    FailedBuildSupersession::RunningCoversHead,
                )
                .await;
            }
            return;
        }
        // `matches!` rather than `==`: `Building` carries its start instant, so
        // two in-flight builds are never equal to each other.
        if matches!(
            self.build_state(),
            BuildState::Building { .. } | BuildState::Verifying | BuildState::Deferred(_)
        ) {
            return;
        }
        // An unreadable disk id reads as "no upgrade" and falls through to the
        // rebuild, which is the safe direction: at worst we rebuild a binary
        // that was already fine, and the attempt cap bounds it.
        if self.disk_binary_is_upgrade().await {
            let generation = boot.background_build.generation();
            if matches!(self.build_state(), BuildState::Failed { .. }) {
                let disk_id = self.engine_disk_build_id().await;
                if let Some(reason) = self.failed_build_superseded(true, disk_id.as_deref()).await {
                    self.clear_failed_build_state(generation, reason).await;
                }
            }
            return;
        }
        // Share one admission result with the request: a hold spends no attempt.
        let deferral = super::build_deferral::automatic_build_deferral(self.pool()).await;
        let head = self.head_sha().await;
        // Read the build state at DECISION time, not before the awaits above. A
        // rebuild can start or finish during them, and judging "did my rebuild
        // succeed?" from a stale value gives up on a live build.
        let build_state = self.build_state();
        {
            // Racy probe; the in-build lock in `run_engine_build` is the real
            // guard. Synchronous, so no await is held across the state lock.
            if boot
                .engine_build_runner
                .engine_build_in_progress_elsewhere()
            {
                return;
            }
            if !boot
                .self_heal_state
                .lock()
                .unwrap()
                .request(head, &build_state, &deferral)
            {
                return;
            }
        }
        crate::log_legacy!(
            "[Rebuild] self-heal: engine source is behind HEAD with a stale binary, triggering a background rebuild"
        );
        super::background_build::automatic_with_deferral(self, deferral).await;
    }

    /// Kick off a background engine rebuild (dev only), the non-disruptive half
    /// of the *Switch to new version* flow. The running engine keeps serving.
    /// When the rebuild finishes, the on-disk build id differs from the running
    /// `ENGINE_BUILD_ID` and `version_status` surfaces the switch.
    ///
    /// For an explicit Build now request. A build in flight is **joined**, never
    /// aborted: it builds once more if HEAD moved past it (ADR 0412). No-op
    /// packaged.
    fn join_or_start_background_rebuild(self: &Arc<Self>) {
        if crate::runtime::is_packaged() {
            return;
        }
        crate::engine::background_build::join_or_start(self);
    }

    async fn automatic_background_rebuild(
        self: &Arc<Self>,
    ) -> super::build_deferral::BuildDeferral {
        if crate::runtime::is_packaged() {
            return super::build_deferral::BuildDeferral::Admit;
        }
        super::background_build::automatic(self).await
    }

    async fn start_deferred_build_if_admitted(self: &Arc<Self>) {
        super::background_build::start_deferred_build_if_admitted(self).await;
    }

    /// The explicit Rebuild (`POST /api/v1/engine/rebuild`): abort the build in
    /// flight, killing its whole process group, and start over. The user's
    /// escape from a hung build. No-op packaged.
    fn restart_background_rebuild(self: &Arc<Self>) {
        if crate::runtime::is_packaged() {
            return;
        }
        crate::engine::background_build::restart(self);
    }

    /// Record the running executable and the router's initial frontend once
    /// per process boot, before any peer refresh can replace that snapshot.
    async fn record_engine_version_activated(&self) {
        let identity = crate::build_identity();
        let frontend_source_commit = boot_service(self)
            .activated_frontend_commit
            .lock()
            .unwrap()
            .clone();
        self.event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::EngineVersionActivated {
                    build_id: identity.id.into(),
                    engine_version: identity.engine_version.into(),
                    release: identity.release.into(),
                    release_dirty: identity.release_dirty,
                    frontend_source_commit,
                }),
                "[Engine] EngineVersionActivated",
            )
            .await;
    }
}

/// Injectable build and delivery observations; production and regressions use
/// the same bounded loop rather than testing only the retry counter.
#[async_trait::async_trait]
trait DeliveryHost: BuildHost {
    async fn head(&self) -> Option<String>;
    async fn build(&self, previous_failure: Option<&str>, fresh: bool) -> EngineBuildRun;
    async fn delivered(&self, head: Option<&str>) -> Result<bool, BuildFailure>;
    /// Whether the build published a binary of `start` or a later snapshot.
    /// Looser than [`DeliveryHost::delivered`], so it only picks between a
    /// follow-up build and the fresh retry, and never makes a build `Ready`.
    async fn published_since(&self, start: Option<&str>) -> Result<bool, BuildFailure>;
}

fn delivery_probe_failure(cause: &str) -> BuildFailure {
    BuildFailure::plain(format!(
        "Could not verify engine delivery: {cause}. Retry build."
    ))
}

async fn publish_build_progress(host: &impl BuildHost, generation: u64, state: BuildState) {
    if super::background_build::with_current_build(host, generation, || {
        host.set_build_state(state.clone())
    })
    .is_some()
    {
        host.emit_build_state_changed(&state).await;
    }
}

const BUILD_HEAD_POLL: Duration = Duration::from_secs(2);
const BUILD_QUIET_WINDOW: Duration = Duration::from_secs(20);
const BUILD_QUIET_CAP: Duration = Duration::from_secs(120);

async fn wait_for_quiet_head(host: &impl DeliveryHost) {
    let quiet = async {
        let mut head = host.head().await;
        let mut stable_since = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(BUILD_HEAD_POLL).await;
            let observed = host.head().await;
            if observed.is_none() || observed != head {
                head = observed;
                stable_since = tokio::time::Instant::now();
            } else if stable_since.elapsed() >= BUILD_QUIET_WINDOW {
                break;
            }
        }
    };
    // The deadline also bounds time spent waiting for a slow git probe.
    let _deadline = tokio::time::timeout(BUILD_QUIET_CAP, quiet).await;
}

#[derive(Default)]
struct BuildMeasurements {
    builds: u64,
    last_build_ms: u64,
}

impl BuildMeasurements {
    fn record(&mut self, started_at: Option<Instant>) {
        if let Some(started_at) = started_at {
            self.builds += 1;
            self.last_build_ms = started_at.elapsed().as_millis() as u64;
        }
    }
}

async fn build_and_verify(
    host: &impl DeliveryHost,
    previous_failure: Option<&str>,
    generation: u64,
    wait_for_quiet: bool,
    measurements: &mut BuildMeasurements,
) -> FinishedBuild {
    if wait_for_quiet {
        wait_for_quiet_head(host).await;
    }
    let mut retry = DeliveryRetry::default();
    let mut fresh = false;
    // Bound HEAD churn too: a busy checkout must eventually yield a named
    // failure rather than keep this task rebuilding forever.
    for _ in 0..6 {
        let mut built_head = host.head().await;
        if fresh && built_head.is_none() {
            return FinishedBuild {
                state: BuildState::failed_with(delivery_probe_failure("cannot read checkout HEAD")),
                built_head,
            };
        }
        if fresh && !retry.fresh_for(built_head.as_deref()) {
            // Charge the HEAD actually built, since a checkout may advance or
            // return to an earlier HEAD after the retry was scheduled.
            return FinishedBuild {
                state: BuildState::failed_with(BuildFailure::delivery(
                    BuildFailureKind::NotDelivered,
                    "This HEAD already used its fresh build retry. Retry build to start a new attempt.",
                )),
                built_head,
            };
        }
        let run = host.build(previous_failure, fresh).await;
        let state = match run.outcome {
            EngineBuildOutcome::Succeeded => {
                publish_build_progress(host, generation, BuildState::Verifying).await;
                let build_head = built_head;
                built_head = host.head().await;
                let verification = async {
                    let delivered = host.delivered(built_head.as_deref()).await?;
                    let earlier_delivered = if !delivered
                        && built_head.is_some()
                        && built_head != build_head
                        && build_head.is_some()
                    {
                        host.published_since(build_head.as_deref()).await?
                    } else {
                        false
                    };
                    Ok((delivered, earlier_delivered))
                }
                .await;
                measurements.record(run.started_at);
                match verification {
                    Err(reason) => BuildState::failed_with(reason),
                    Ok((true, _)) => BuildState::ready_from(built_head.clone()),
                    Ok((false, earlier_delivered))
                        if earlier_delivered || retry.can_fresh(built_head.as_deref()) =>
                    {
                        fresh = !earlier_delivered;
                        publish_build_progress(host, generation, BuildState::building_now()).await;
                        continue;
                    }
                    Ok((false, _)) => BuildState::failed_with(BuildFailure::delivery(
                        BuildFailureKind::NotDelivered,
                        "The build did not publish a new executable covering HEAD after a fresh retry.",
                    )),
                }
            }
            EngineBuildOutcome::Failed(reason) => {
                measurements.record(run.started_at);
                BuildState::failed_with(reason)
            }
            EngineBuildOutcome::SkippedLocked => BuildState::Idle,
            EngineBuildOutcome::Superseded => {
                measurements.record(run.started_at);
                fresh = false;
                continue;
            }
        };
        return FinishedBuild { state, built_head };
    }
    FinishedBuild {
        state: BuildState::failed_with(BuildFailure::plain(
            "HEAD kept moving during the build. Retry build when the checkout settles.".into(),
        )),
        built_head: host.head().await,
    }
}

async fn run_recorded_build(
    host: &impl DeliveryHost,
    bus: &EventBus,
    previous_failure: Option<&str>,
    generation: u64,
    wait_for_quiet: bool,
) -> FinishedBuild {
    let started = Instant::now();
    let mut measurements = BuildMeasurements::default();
    let finished = build_and_verify(
        host,
        previous_failure,
        generation,
        wait_for_quiet,
        &mut measurements,
    )
    .await;
    let outcome = match &finished.state {
        BuildState::Ready { .. } => "succeeded",
        BuildState::Failed { .. } => "failed",
        BuildState::Idle => "skipped-locked",
        _ => unreachable!("build_and_verify returns a terminal state"),
    };
    let event = SystemEvent::EngineBuildCompleted {
        outcome: outcome.into(),
        duration_ms: started.elapsed().as_millis() as u64,
        builds: measurements.builds,
        last_build_ms: measurements.last_build_ms,
        built_head: match finished.state {
            BuildState::Idle => None,
            _ => finished.built_head.clone(),
        },
    };
    // A manual restart can abort the build task at an await. Once verification
    // finishes, the event write must survive cancellation of that task.
    let bus = bus.clone();
    let _ = tokio::spawn(async move {
        bus.emit_or_log(BusEvent::System(event), "[Rebuild] EngineBuildCompleted")
            .await;
    })
    .await;
    finished
}

#[async_trait::async_trait]
impl DeliveryHost for LucidosEngine {
    async fn head(&self) -> Option<String> {
        current_head_sha().await
    }
    async fn build(&self, previous_failure: Option<&str>, fresh: bool) -> EngineBuildRun {
        self.settle_source_main().await;
        if let Some(reason) = self.only_unreviewed_work_is_new().await {
            return EngineBuildRun {
                outcome: EngineBuildOutcome::Failed(reason),
                started_at: None,
            };
        }
        let boot = boot_service(self);
        let waiting = StoreFrontend::current().zip(
            published_engine_exe()
                .as_deref()
                .and_then(published_launch_dir),
        );
        if let (Some((frontend, launch_dir)), false) = (&waiting, fresh) {
            if frontend.staged_covers_target(launch_dir).await {
                let started_at = Some(Instant::now());
                return EngineBuildRun {
                    outcome: frontend
                        .deliver(launch_dir, &boot.build_process_group)
                        .await,
                    started_at,
                };
            }
        }
        let mut run = boot
            .engine_build_runner
            .run(
                self.workspace_path(),
                previous_failure,
                &boot.build_process_group,
                fresh,
            )
            .await;
        if let (Some((frontend, launch_dir)), EngineBuildOutcome::Succeeded) =
            (&waiting, &run.outcome)
        {
            run.outcome = frontend
                .deliver(launch_dir, &boot.build_process_group)
                .await;
        }
        run
    }
    async fn delivered(&self, head: Option<&str>) -> Result<bool, BuildFailure> {
        let head = head.ok_or_else(|| delivery_probe_failure("cannot read checkout HEAD"))?;
        let Some(commit) = newly_published_commit().await? else {
            return Ok(false);
        };
        let source = build_source()?;
        build_covers_commit(&commit, head, &source)
            .await
            .ok_or_else(|| delivery_probe_failure("source coverage probe failed"))
    }
    async fn published_since(&self, start: Option<&str>) -> Result<bool, BuildFailure> {
        let start = start.ok_or_else(|| delivery_probe_failure("cannot read checkout HEAD"))?;
        let Some(commit) = newly_published_commit().await? else {
            return Ok(false);
        };
        let source = build_source()?;
        snapshot_since(&commit, start, &source)
            .await
            .ok_or_else(|| delivery_probe_failure("source coverage probe failed"))
    }
}

/// The commit the published binary was built from, or `None` when the build
/// published nothing new: the running binary's id, or an unstamped one.
async fn newly_published_commit() -> Result<Option<String>, BuildFailure> {
    let disk = uncached_engine_disk_build_id()
        .await
        .ok_or_else(|| delivery_probe_failure("published executable build-ID probe failed"))?;
    if disk == crate::build_identity().id {
        return Ok(None);
    }
    Ok(build_id_commit(&disk).map(str::to_string))
}

fn build_source() -> Result<BuildSource, BuildFailure> {
    BuildSource::current().map_err(|why| delivery_probe_failure(&why))
}

/// Whether a binary built from `commit` serves `head`: the same commit, or no
/// restart-requiring file between them. `None` when git could not answer.
pub(crate) async fn build_covers_commit(
    commit: &str,
    head: &str,
    source: &BuildSource,
) -> Option<bool> {
    if head.starts_with(commit) {
        return Some(true);
    }
    no_restart_between(commit, head, source).await
}

/// Whether a binary built from `commit` is the snapshot of `start` or a later
/// one. The script snapshots the checkout as cargo starts, so a queued build
/// can publish a descendant of the HEAD the engine read (ADR 0668).
async fn snapshot_since(commit: &str, start: &str, source: &BuildSource) -> Option<bool> {
    if commit_is_strict_ancestor(source, start, commit).await == Some(true) {
        return Some(true);
    }
    build_covers_commit(commit, start, source).await
}

#[async_trait::async_trait]
impl BuildHost for LucidosEngine {
    async fn deferred_build_needed(&self) -> bool {
        if !self.source_behind_head().await {
            return false;
        }
        let (Some(built), Some(head), Ok(source)) = (
            uncached_engine_disk_build_id()
                .await
                .as_deref()
                .and_then(build_id_commit)
                .map(str::to_string),
            current_head_sha().await,
            BuildSource::current(),
        ) else {
            return true;
        };
        !build_covers_head(&built, &head, &source).await
    }

    fn background_build(&self) -> &BackgroundBuild {
        &boot_service(self).background_build
    }

    fn build_state(&self) -> BuildState {
        boot_service(self).build_state.read().unwrap().clone()
    }

    fn set_build_state(&self, state: BuildState) {
        *boot_service(self).build_state.write().unwrap() = state;
    }

    async fn emit_build_state_changed(&self, state: &BuildState) {
        self.event_bus
            .emit_or_log(
                crate::engine::event_bus::BusEvent::System(
                    crate::engine::event_bus::SystemEvent::EngineBuildStateChanged {
                        state: state.as_wire().to_string(),
                        sent_at_ms: crate::engine::now_epoch_millis(),
                    },
                ),
                "[Rebuild] EngineBuildStateChanged",
            )
            .await;
    }

    async fn automatic_deferral(&self) -> super::build_deferral::BuildDeferral {
        super::build_deferral::automatic_build_deferral(self.pool()).await
    }

    async fn run_build(
        &self,
        previous_failure: Option<&str>,
        generation: u64,
        wait_for_quiet: bool,
    ) -> FinishedBuild {
        let finished = run_recorded_build(
            self,
            &self.event_bus,
            previous_failure,
            generation,
            wait_for_quiet,
        )
        .await;
        if matches!(finished.state, BuildState::Failed { .. }) {
            let _ = super::background_build::with_current_build(self, generation, || {
                let mut sh = boot_service(self).self_heal_state.lock().unwrap();
                sh.head = finished.built_head.clone();
                sh.attempts = SELF_HEAL_MAX_ATTEMPTS_PER_HEAD;
            });
        }
        finished
    }

    async fn final_build_state(&self, state: BuildState) -> BuildState {
        if matches!(state, BuildState::Ready { .. }) {
            settle_ready_state(state, self.disk_binary_has_engine_upgrade().await)
        } else {
            state
        }
    }

    /// A success is judged by the binary it published, which the build
    /// script's late snapshot may have moved past `built_head`.
    async fn covers_head(&self, finished: &FinishedBuild) -> bool {
        let built = match &finished.state {
            // A peer holds the build lock and builds for us. Self-heal follows
            // that build up, as it did before any join.
            BuildState::Idle => return true,
            BuildState::Ready { .. } => uncached_engine_disk_build_id()
                .await
                .as_deref()
                .and_then(build_id_commit)
                .map(str::to_string),
            _ => finished.built_head.clone(),
        };
        let (Some(built), Some(head), Ok(source)) =
            (built, current_head_sha().await, BuildSource::current())
        else {
            return false;
        };
        build_covers_head(&built, &head, &source).await
    }
}

/// Whether a build of commit `built` already reflects `head`: the same commit,
/// or no restart-requiring file between them. An unknown answer reads as
/// "not covered", since one more build costs less than a binary behind HEAD.
async fn build_covers_head(built: &str, head: &str, source: &BuildSource) -> bool {
    build_covers_commit(built, head, source).await == Some(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailedBuildSupersession {
    RunningCoversHead,
    DiskCoversHead,
}

impl FailedBuildSupersession {
    fn detail(self) -> &'static str {
        match self {
            Self::RunningCoversHead => "running engine already covers HEAD",
            Self::DiskCoversHead => "on-disk binary already covers HEAD",
        }
    }
}

/// Clear `BuildState::Failed` back to `Idle` atomically under the lock without
/// clobbering any newer state (e.g. a concurrent `Building` transition).
fn clear_failed_build_state_in(slot: &std::sync::RwLock<BuildState>) -> bool {
    let mut guard = slot.write().unwrap();
    if matches!(*guard, BuildState::Failed { .. }) {
        *guard = BuildState::Idle;
        true
    } else {
        false
    }
}

/// Pure decision behind clearing a stale `BuildState::Failed`: either we have
/// positive git proof that the running engine already covers HEAD, or an
/// upgrade binary on disk already covers HEAD.
///
/// An unknown git probe (`None`) never clears a failure. An older upgrade on
/// disk (`disk_covers_head` is `Some(false)` or `None`) never clears a failure
/// for a newer HEAD.
fn failed_build_supersession(
    running_covers_head: bool,
    update_available: bool,
    disk_covers_head: Option<bool>,
) -> Option<FailedBuildSupersession> {
    if running_covers_head {
        return Some(FailedBuildSupersession::RunningCoversHead);
    }
    if update_available && disk_covers_head == Some(true) {
        return Some(FailedBuildSupersession::DiskCoversHead);
    }
    None
}

async fn failed_build_supersession_in_repo(
    running_covers_head: bool,
    update_available: bool,
    disk_build_id: Option<&str>,
    head: Option<&str>,
    source: &BuildSource,
) -> Option<FailedBuildSupersession> {
    let disk_covers = if !running_covers_head && update_available {
        match (disk_build_id.and_then(build_id_commit), head) {
            (Some(disk_commit), Some(head)) => build_covers_commit(disk_commit, head, source).await,
            _ => None,
        }
    } else {
        None
    };
    failed_build_supersession(running_covers_head, update_available, disk_covers)
}

/// What the client hears about the build, given what waits for the owner now.
/// The message comes first, since it can hold the fix of a failed build.
/// `AwaitsReview` in the build state only repeats it, and can outlive it.
fn with_owner_message(
    state: &BuildState,
    message: Option<BuildFailure>,
) -> (&'static str, Option<BuildFailure>) {
    let own = state.failure();
    if own.is_some_and(|f| f.kind == Some(BuildFailureKind::AwaitsReview)) {
        return (BuildState::Idle.as_wire(), message);
    }
    (state.as_wire(), message.or_else(|| own.cloned()))
}

/// A failed frontend has its own log, which every workspace of the store shares.
fn build_log_path(
    failure: Option<&BuildFailureKind>,
    workspace: &std::path::Path,
    frontend: Option<&StoreFrontend>,
) -> std::path::PathBuf {
    match (failure, frontend) {
        (Some(BuildFailureKind::FrontendFailed), Some(frontend)) => frontend.log_path(),
        _ => workspace.join(ENGINE_BUILD_LOG_PATH),
    }
}

/// Outcome of a background engine build. `SkippedLocked` is distinct from
/// `Failed`: a co-located engine holds the checkout-shared build lock, so THIS
/// engine deliberately did not build. Not a compile failure, so it must not
/// surface the "build failed" toast.
pub enum EngineBuildOutcome {
    Succeeded,
    /// Carries why, so the toast can say it.
    Failed(BuildFailure),
    SkippedLocked,
    /// Newer engine changes landed while the build waited for its frontend, so
    /// nothing can publish it any more.
    Superseded,
}

pub struct EngineBuildRun {
    pub outcome: EngineBuildOutcome,
    pub started_at: Option<Instant>,
}

#[async_trait::async_trait]
pub trait EngineBuildRunner: Send + Sync {
    async fn run(
        &self,
        workspace: &std::path::Path,
        previous_failure: Option<&str>,
        published_group: &AtomicU32,
        fresh: bool,
    ) -> EngineBuildRun;

    fn engine_build_in_progress_elsewhere(&self) -> bool;
    fn shared_engine_build_lock_held(&self) -> bool;
}

pub(super) struct UnregisteredEngineBuildRunner;

#[async_trait::async_trait]
impl EngineBuildRunner for UnregisteredEngineBuildRunner {
    async fn run(
        &self,
        _: &std::path::Path,
        _: Option<&str>,
        _: &AtomicU32,
        _: bool,
    ) -> EngineBuildRun {
        EngineBuildRun {
            outcome: EngineBuildOutcome::Failed(BuildFailure::plain(
                "No engine build runner registered.".into(),
            )),
            started_at: None,
        }
    }

    fn engine_build_in_progress_elsewhere(&self) -> bool {
        false
    }

    fn shared_engine_build_lock_held(&self) -> bool {
        false
    }
}

/// The commit prefix of an engine build id, or `None` when there isn't one.
///
/// `build.rs` stamps `<short-sha>` for a clean tree and `<short-sha>-<diffhash>`
/// when engine source is dirty, falling back to `src-<hash>` with no git. Only
/// the commit is comparable across two binaries, so split at the first `-` and
/// reject the no-git and unstamped forms.
pub(crate) fn build_id_commit(id: &str) -> Option<&str> {
    if id.is_empty() || id.starts_with("src") {
        return None;
    }
    let commit = id.split('-').next().unwrap_or("");
    (!commit.is_empty()).then_some(commit)
}

/// Is anyone going to read the pending range this poll? Pure, so the four
/// reasons are one expression rather than a condition inlined in
/// [`LucidosEngine::version_status`].
///
/// The range is read only when something will show it, since an at-rest
/// workspace would otherwise fork a `git log` per poll per connected client.
/// Each term names a surface that describes the range:
///
/// - `build_running`: this engine's own rebuild, narrated by the status toast.
/// - `shared_building`: a co-located peer's, which advances the same binary.
/// - `source_behind`: new code with nothing built behind it, the pending toast.
/// - `update_available`: a built version waiting to be switched onto. This is
///   the one the *new version* confirm reads, and it is not implied by any of
///   the others: a finished rebuild leaves nothing building, and a binary can
///   differ from the running one without the source being behind HEAD.
fn wants_pending_commits(
    build_running: bool,
    shared_building: bool,
    source_behind: bool,
    update_available: bool,
) -> bool {
    build_running || shared_building || source_behind || update_available
}

/// The [`PendingCommits`] a switch from the `running` commit would bring, or
/// `None` when git could not answer.
///
/// Every commit since `running` that the served client lacks. `served` is the
/// commit its snapshot was built from
/// (`LucidosEngine::served_frontend_source_commit`). Excluding both keeps the
/// list inside `running..HEAD` even when `served` is older. With no `served`
/// commit known, or one past an engine change, it lists everything since
/// `running`.
///
/// `--no-merges`: an Apply lands as a merge whose subject is the branch name,
/// and everything it merged is in this same range under its own subject.
async fn pending_commits_since(
    running: &str,
    served: Option<&str>,
    source: &BuildSource,
) -> Option<PendingCommits> {
    let served = match served {
        Some(commit) => compatible_served_commit(running, commit, source).await,
        None => None,
    };
    let mut args = vec![
        "log".to_string(),
        "--no-merges".to_string(),
        "--format=%s".to_string(),
        source.head().await?,
        format!("^{running}"),
    ];
    args.extend(served.map(|commit| format!("^{commit}")));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    classify_pending_commits(source.git(&args).await)
}

/// `candidate` when a client built from it runs on the `running` engine, else
/// `None`. That is INV-A's git test: no file `files_require_restart` flags
/// differs between the two commits.
///
/// Excluding a served commit only through this check means an engine change
/// is never left out of the list as already served.
async fn compatible_served_commit(
    running: &str,
    candidate: &str,
    source: &BuildSource,
) -> Option<String> {
    (no_restart_between(running, candidate, source).await == Some(true))
        .then(|| candidate.to_string())
}

/// Whether no file `files_require_restart` flags differs between `from` and
/// `to`. `None` when git could not answer: a failed spawn, the timeout, or a
/// commit this checkout does not know.
pub(crate) async fn no_restart_between(from: &str, to: &str, source: &BuildSource) -> Option<bool> {
    let out = source
        .git(&["diff", "--no-renames", "--name-only", from, to])
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let files: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    Some(!crate::engine::git_ops::files_require_restart(&files))
}

/// Settle a `Ready` build state back to `Idle` when the published binary has
/// no engine upgrade. A manual rebuild on a frontend-only commit would
/// otherwise strand `build_state` in `Ready` with no Switch offered and block
/// later frontend refreshes.
fn settle_ready_state(state: BuildState, disk_has_upgrade: bool) -> BuildState {
    if matches!(state, BuildState::Ready { .. }) && !disk_has_upgrade {
        BuildState::Idle
    } else {
        state
    }
}

/// Whether this binary still serves the engine source at HEAD: no file
/// `files_require_restart` flags differs between its build commit and HEAD.
/// `None` for an unstamped id, no checkout, or a git probe that could not run.
pub(crate) async fn own_source_matches_head() -> Option<bool> {
    let commit = build_id_commit(crate::build_identity().id)?;
    let source = BuildSource::current().ok()?;
    no_restart_between(commit, &source.head().await?, &source).await
}

/// What `lucidos-engine --build-id --source-state` prints.
///
/// The dev build script reads it after a publish to note when HEAD moved past
/// the snapshot by engine source (`note_head_moved_past`,
/// `scripts/lib/workspace.sh`). It never rebuilds on the answer.
pub async fn own_source_state() -> &'static str {
    source_state_word(own_source_matches_head().await)
}

fn source_state_word(no_restart: Option<bool>) -> &'static str {
    match no_restart {
        Some(true) => "current",
        Some(false) => "stale",
        None => "unknown",
    }
}

/// Classify a [`pending_commits_since`] run into the grouped commit list the
/// status toast shows, keeping "git could not answer" apart from "git answered
/// none".
///
/// `Err` is a spawn failure or the [`GIT_TIMEOUT`](crate::engine::git_ops)
/// ceiling, and a non-zero exit means git refused the range. Neither says
/// anything about what is pending, so both are `None`. Only a successful run
/// yields a verdict, and an empty one is a real `total: 0` with no groups.
/// Reading an unanswerable probe as "nothing is coming" is the failure this
/// split exists to prevent (`.claude/rules/rust.md`).
fn classify_pending_commits(
    result: Result<std::process::Output, String>,
) -> Option<PendingCommits> {
    match result {
        Ok(out) if out.status.success() => Some(group_commit_subjects(
            String::from_utf8_lossy(&out.stdout).lines(),
        )),
        Ok(_) | Err(_) => None,
    }
}

/// The order the toast lists the groups in. What the user is being GIVEN leads;
/// what was merely tidied trails.
const COMMIT_GROUP_ORDER: [CommitGroupKind; CommitGroupKind::COUNT] = [
    CommitGroupKind::New,
    CommitGroupKind::Fixed,
    CommitGroupKind::Improved,
    CommitGroupKind::Other,
    CommitGroupKind::Housekeeping,
];

/// Split a conventional-commit subject into its type, scope and description, or
/// `None` when it isn't one. Pure and deliberately strict: the type is `[a-z]+`
/// optionally followed by a `(scope)` and/or a breaking-change `!`, then `": "`.
/// A looser rule would read the colon in an ordinary English subject as a type
/// tag and eat the words before it, so "Note to self: don't" keeps its lead-in
/// and lands in [`CommitGroupKind::Other`] whole.
fn split_conventional(subject: &str) -> Option<(&str, &str, &str)> {
    let (head, rest) = subject.split_once(": ")?;
    let head = head.strip_suffix('!').unwrap_or(head);
    let (kind, scope) = match head.split_once('(') {
        Some((kind, scope)) => (kind, scope.strip_suffix(')')?),
        None => (head, ""),
    };
    if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    Some((kind, scope, rest))
}

/// Classify one commit subject into its group and the line the toast shows for
/// it. Pure, so the whole taxonomy is testable without a repository.
///
/// An unrecognized type keeps its WHOLE subject: we only strip a tag we
/// understood, since deleting a token we could not classify loses information
/// for nothing.
fn classify_commit_subject(subject: &str) -> (CommitGroupKind, String) {
    let Some((kind, scope, description)) = split_conventional(subject) else {
        return (CommitGroupKind::Other, subject.to_string());
    };
    let group = match kind {
        "feat" => CommitGroupKind::New,
        "fix" => CommitGroupKind::Fixed,
        "perf" | "refactor" | "style" => CommitGroupKind::Improved,
        "docs" | "chore" | "test" | "ci" | "build" | "harden" => CommitGroupKind::Housekeeping,
        _ => return (CommitGroupKind::Other, subject.to_string()),
    };
    let line = if scope.is_empty() {
        description.to_string()
    } else {
        format!("{scope}: {description}")
    };
    (group, line)
}

/// Group commit subjects (newest first) into the list the status toast shows.
/// Pure so the taxonomy, the per-group cap, the counts and the ordering are
/// testable without a repository.
///
/// Blank subjects are dropped: they would render as an empty bullet, and they
/// would inflate the count of what the user is waiting for. Empty groups are
/// omitted, so no heading is ever rendered over nothing.
fn group_commit_subjects<'a>(subjects: impl IntoIterator<Item = &'a str>) -> PendingCommits {
    let mut totals = [0usize; CommitGroupKind::COUNT];
    let mut descriptions: [Vec<String>; CommitGroupKind::COUNT] = Default::default();
    for subject in subjects
        .into_iter()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        let (kind, line) = classify_commit_subject(subject);
        let slot = kind.slot();
        totals[slot] += 1;
        // Housekeeping is counted only, so it collects no lines to send.
        if kind != CommitGroupKind::Housekeeping
            && descriptions[slot].len() < PENDING_COMMIT_DESCRIPTION_CAP
        {
            descriptions[slot].push(line);
        }
    }
    PendingCommits::from_groups(
        COMMIT_GROUP_ORDER
            .into_iter()
            .zip(totals)
            .zip(descriptions)
            .filter(|((_, total), _)| *total > 0)
            .map(|((kind, total), descriptions)| CommitGroup {
                kind,
                total,
                descriptions,
            })
            .collect(),
    )
}

/// Is `id` a clean commit build id (no `-<diffhash>` dirty suffix, not
/// `src-…`, not empty)?
fn is_clean_commit_id(id: &str) -> bool {
    build_id_commit(id) == Some(id)
}

/// Probe how a different on-disk build id relates to the running one.
///
/// - If the disk commit is a strict ancestor of the running commit, it is
///   [`DiskRelation::Older`] (downgrade).
/// - Clean builds on different commits with no restart-requiring diff return
///   [`DiskRelation::NoEngineChange`]. This reuses [`no_restart_between`] so a
///   peer rebuild after a frontend-only commit offers no Switch.
/// - Dirty builds (`<sha>-<diffhash>`), same-commit rebuilds, and indeterminate
///   git answers fall back to [`DiskRelation::Upgrade`] so a real update is
///   never missed.
async fn probe_disk_relation(
    source: Option<&BuildSource>,
    disk_id: &str,
    running_id: &str,
) -> DiskRelation {
    let (Some(disk_commit), Some(running_commit)) =
        (build_id_commit(disk_id), build_id_commit(running_id))
    else {
        return DiskRelation::Upgrade;
    };
    if disk_commit == running_commit {
        return DiskRelation::Upgrade;
    }
    let Some(source) = source else {
        return DiskRelation::Upgrade;
    };
    if commit_is_strict_ancestor(source, disk_commit, running_commit).await == Some(true) {
        return DiskRelation::Older;
    }
    if is_clean_commit_id(disk_id)
        && is_clean_commit_id(running_id)
        && no_restart_between(running_commit, disk_commit, source).await == Some(true)
    {
        return DiskRelation::NoEngineChange;
    }
    DiskRelation::Upgrade
}

/// Is the on-disk binary a genuine upgrade, given its id, the running id, and
/// its probed [`DiskRelation`]?
///
/// An upgrade is a readable, DIFFERENT id that is neither provably older nor
/// identical in restart-requiring engine source. Indeterminate probes return
/// [`DiskRelation::Upgrade`], because stranding the user on an old engine
/// with no Switch is the worse failure.
fn disk_upgrade_verdict(disk_id: Option<&str>, running_id: &str, relation: DiskRelation) -> bool {
    match disk_id {
        Some(disk) => disk != running_id && relation == DiskRelation::Upgrade,
        None => false,
    }
}

/// Is `ancestor` a STRICT ancestor of `descendant`? That is `git merge-base
/// --is-ancestor` plus the two being different commits. `None` when git cannot
/// answer, so callers can tell "provably older" from "don't know".
///
/// The gateway carries a hand-synced copy of this and of [`build_id_commit`] in
/// `crates/lucidos-gateway-base/src/build_id.rs`. ADR 0014 keeps that crate free of
/// any dependency on the engine, so **keep the two in step**.
///
/// Takes `source` rather than resolving it internally so the tests can drive it
/// against a throwaway repo.
///
/// STRICT is enforced here, not by git: `git merge-base --is-ancestor X X`
/// exits 0, so the same commit must be screened out first. The screen is
/// prefix-aware because build ids carry git's SHORT sha while
/// `current_head_sha` returns the full one.
pub(crate) async fn commit_is_strict_ancestor(
    source: &BuildSource,
    ancestor: &str,
    descendant: &str,
) -> Option<bool> {
    if ancestor.starts_with(descendant) || descendant.starts_with(ancestor) {
        return Some(false); // same commit, possibly abbreviated, so not OLDER
    }
    let out = source
        .git(&["merge-base", "--is-ancestor", ancestor, descendant])
        .await
        .ok()?;
    match out.status.code() {
        Some(0) => Some(true),  // is an ancestor
        Some(1) => Some(false), // is not an ancestor
        // Any other code is an error (bad object, not a repo), not a verdict.
        _ => None,
    }
}

async fn cached_head_sha(cache: &HeadShaCache) -> Option<String> {
    cache
        .get_or_refresh(SOURCE_BEHIND_TTL, false, current_head_sha)
        .await
}

async fn running_is_ahead_of_head_with(head_sha_cache: &HeadShaCache) -> bool {
    let Some(running_commit) = build_id_commit(crate::build_identity().id) else {
        return false; // `src-…` or unstamped id: no commit to compare
    };
    let Ok(source) = BuildSource::current() else {
        return false;
    };
    let Some(head) = cached_head_sha(head_sha_cache).await else {
        return false;
    };
    commit_is_strict_ancestor(&source, &head, running_commit).await == Some(true)
}

/// The commit builds should reach ([`BuildSource::head`]), or `None` when
/// nothing could say. Keys the self-heal attempt counter so a broken `main` gives up
/// per-HEAD and retries once new work lands.
async fn current_head_sha() -> Option<String> {
    BuildSource::current().ok()?.head().await
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_older_observation_never_replaces_a_newer_one() {
        let older = std::time::Instant::now();
        let newer = older + std::time::Duration::from_millis(5);
        assert!(super::observation_is_newest(None, older));
        assert!(super::observation_is_newest(Some(older), newer));
        assert!(!super::observation_is_newest(Some(newer), older));
    }

    /// A read that finishes while a later completion timestamp exists must
    /// still replace an older answer and never regress `completed_at`.
    #[test]
    fn pending_commits_serve_the_newest_finished_read() {
        let first = std::time::Instant::now();
        let second = first + std::time::Duration::from_millis(5);
        let third = second + std::time::Duration::from_millis(5);
        let cache = super::PendingCommitsCache::default();
        cache.record_for_test(first, first, None);
        cache.set_completed_at_for_test(Some(third));
        cache.record_for_test(
            second,
            second,
            Some(super::PendingCommits::from_groups(Vec::new())),
        );
        assert!(cache.value_for_test().flatten().is_some());
        cache.record_for_test(first, third + std::time::Duration::from_millis(5), None);
        assert!(cache.value_for_test().flatten().is_some());
        assert_eq!(cache.completed_at_for_test(), Some(third));
    }

    #[tokio::test]
    async fn slow_probe_deduplicates_past_ttl_and_retains_completion_ttl() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use std::time::Duration;

        let ttl = Duration::from_millis(40);
        let cache = super::SourceBehindCache::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Notify::new());
        let entered = Arc::new(tokio::sync::Notify::new());

        let c1 = cache.clone();
        let calls1 = Arc::clone(&calls);
        let release1 = Arc::clone(&release);
        let entered1 = Arc::clone(&entered);
        let leader = tokio::spawn(async move {
            c1.get_or_refresh(ttl, false, move || async move {
                calls1.fetch_add(1, Ordering::SeqCst);
                entered1.notify_one();
                release1.notified().await;
                true
            })
            .await
        });

        entered.notified().await;
        // Sleep longer than the TTL while the leader probe is still in flight.
        tokio::time::sleep(Duration::from_millis(60)).await;

        let c2 = cache.clone();
        let calls2 = Arc::clone(&calls);
        let follower = tokio::spawn(async move {
            c2.get_or_refresh(ttl, false, move || async move {
                calls2.fetch_add(1, Ordering::SeqCst);
                false
            })
            .await
        });

        // Give follower a chance to register on the in-flight probe.
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        release.notify_waiters();
        assert!(leader.await.unwrap());
        assert!(follower.await.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Immediately after completion, the cache must still be fresh (stamped
        // at completion, not start) so a third caller does not re-probe.
        let calls3 = Arc::clone(&calls);
        let third = cache
            .get_or_refresh(ttl, false, move || async move {
                calls3.fetch_add(1, Ordering::SeqCst);
                false
            })
            .await;
        assert!(third);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_forgotten_cache_neither_joins_nor_keeps_a_probe_already_running() {
        use std::sync::Arc;

        let ttl = std::time::Duration::from_secs(60);
        let cache = super::SourceBehindCache::default();
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let (old, entered_old, release_old) = (cache.clone(), entered.clone(), release.clone());
        let before = tokio::spawn(async move {
            old.get_or_refresh(ttl, false, move || async move {
                entered_old.notify_one();
                release_old.notified().await;
                false
            })
            .await
        });
        entered.notified().await;

        cache.forget();
        let after = cache.get_or_refresh(ttl, false, || async { true });
        let after = tokio::time::timeout(std::time::Duration::from_secs(5), after).await;
        assert_eq!(after, Ok(true), "a caller after forget() asks for itself");

        release.notify_one();
        assert!(!before.await.unwrap());
        assert!(cache.get_or_refresh(ttl, false, || async { false }).await);
    }

    #[tokio::test]
    async fn cancelling_leader_keeps_single_probe_and_wakes_follower() {
        use std::sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc,
        };
        use std::time::Duration;

        let ttl = Duration::from_secs(5);
        let cache = super::HeadShaCache::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());

        let c1 = cache.clone();
        let calls1 = Arc::clone(&calls);
        let finished1 = Arc::clone(&finished);
        let entered1 = Arc::clone(&entered);
        let release1 = Arc::clone(&release);
        let leader = tokio::spawn(async move {
            c1.get_or_refresh(ttl, false, move || async move {
                calls1.fetch_add(1, Ordering::SeqCst);
                entered1.notify_one();
                release1.notified().await;
                finished1.store(true, Ordering::SeqCst);
                Some("abc1234".to_string())
            })
            .await
        });

        entered.notified().await;

        let c2 = cache.clone();
        let calls2 = Arc::clone(&calls);
        let follower = tokio::spawn(async move {
            c2.get_or_refresh(ttl, false, move || async move {
                calls2.fetch_add(1, Ordering::SeqCst);
                Some("duplicate".to_string())
            })
            .await
        });
        tokio::task::yield_now().await;

        // Cancel the leader caller (simulating a dropped HTTP request).
        leader.abort();
        let _ = leader.await;

        // Probe stays singleflight; no duplicate probe is spawned.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!finished.load(Ordering::SeqCst));

        release.notify_waiters();
        assert_eq!(follower.await.unwrap().as_deref(), Some("abc1234"));
        assert!(finished.load(Ordering::SeqCst));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn panicking_probe_releases_in_flight_so_follower_takes_over() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use std::time::Duration;

        let ttl = Duration::from_secs(5);
        let cache = super::SourceBehindCache::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());

        let c1 = cache.clone();
        let calls1 = Arc::clone(&calls);
        let entered1 = Arc::clone(&entered);
        let release1 = Arc::clone(&release);
        let leader = tokio::spawn(async move {
            c1.get_or_refresh(ttl, false, move || async move {
                calls1.fetch_add(1, Ordering::SeqCst);
                entered1.notify_one();
                release1.notified().await;
                panic!("simulated probe failure");
            })
            .await
        });

        entered.notified().await;

        let c2 = cache.clone();
        let calls2 = Arc::clone(&calls);
        let follower = tokio::spawn(async move {
            c2.get_or_refresh(ttl, false, move || async move {
                calls2.fetch_add(1, Ordering::SeqCst);
                true
            })
            .await
        });
        tokio::task::yield_now().await;

        release.notify_waiters();
        let _ = leader.await;
        assert!(follower.await.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn pending_commits_awaits_when_cold_and_serves_stale_while_revalidating_when_warm() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use std::time::Duration;

        let ttl = Duration::from_millis(30);
        let cache = super::PendingCommitsCache::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());

        // Cold cache: concurrent follower must await the active probe rather than reading None.
        let c1 = cache.clone();
        let calls1 = Arc::clone(&calls);
        let entered1 = Arc::clone(&entered);
        let release1 = Arc::clone(&release);
        let cold_leader = tokio::spawn(async move {
            c1.get_or_refresh(ttl, true, move || async move {
                calls1.fetch_add(1, Ordering::SeqCst);
                entered1.notify_one();
                release1.notified().await;
                Some(super::PendingCommits::from_groups(Vec::new()))
            })
            .await
        });

        entered.notified().await;
        let c2 = cache.clone();
        let calls2 = Arc::clone(&calls);
        let cold_follower = tokio::spawn(async move {
            c2.get_or_refresh(ttl, true, move || async move {
                calls2.fetch_add(1, Ordering::SeqCst);
                None
            })
            .await
        });
        tokio::task::yield_now().await;
        release.notify_waiters();
        assert!(cold_leader.await.unwrap().is_some());
        assert!(cold_follower.await.unwrap().is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Expire TTL, start warm refresh, verify follower gets stale value without blocking.
        tokio::time::sleep(Duration::from_millis(45)).await;
        let entered_warm = Arc::new(tokio::sync::Notify::new());
        let release_warm = Arc::new(tokio::sync::Notify::new());
        let c3 = cache.clone();
        let calls3 = Arc::clone(&calls);
        let entered3 = Arc::clone(&entered_warm);
        let release3 = Arc::clone(&release_warm);
        let warm_leader = tokio::spawn(async move {
            c3.get_or_refresh(ttl, true, move || async move {
                calls3.fetch_add(1, Ordering::SeqCst);
                entered3.notify_one();
                release3.notified().await;
                None
            })
            .await
        });

        entered_warm.notified().await;
        let stale = cache.get_or_refresh(ttl, true, || async { None }).await;
        assert!(stale.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        release_warm.notify_waiters();
        assert!(warm_leader.await.unwrap().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn version_status_wire_keeps_deferred_details_beside_ready() {
        use super::*;
        let deferred = DeferredBuild {
            coding_threads: 2,
            threads: Vec::new(),
            deferred_ms: 840_000,
        };
        for state in ["deferred", "ready"] {
            let status = VersionStatus {
                build_id: "test".into(),
                update_available: state == "ready",
                disk_build_id: None,
                packaged: false,
                build_state: state,
                source_behind_head: true,
                shared_build_in_progress: false,
                head_commit: None,
                build_failure: None,
                build_elapsed_ms: None,
                build_queued: None,
                build_deferred: Some(deferred.clone()),
                pending_commits: None,
                frontend_refresh_elapsed_ms: None,
                frontend_build_watch: None,
            };
            let wire = serde_json::to_value(&status).unwrap();
            assert_eq!(wire["build_state"], state);
            assert_eq!(wire["build_deferred"]["coding_threads"], 2);
            assert_eq!(wire["build_deferred"]["deferred_ms"], 840_000);
            assert_eq!(wire["build_deferred"]["threads"], serde_json::json!([]));
        }
    }

    #[test]
    fn self_heal_holds_spend_no_attempts_and_cannot_bypass_exhaustion() {
        use super::{BuildState, SelfHealState, SELF_HEAL_MAX_ATTEMPTS_PER_HEAD};
        use crate::engine::build_deferral::{ActiveThreads, BuildDeferral};
        let deferral = BuildDeferral::Defer(ActiveThreads {
            count: 1,
            threads: vec![],
        });
        let mut budget = SelfHealState::default();
        let head = Some("head-a".to_string());
        for _ in 0..100 {
            assert!(budget.request(head.clone(), &BuildState::Idle, &deferral));
        }
        assert_eq!(budget.attempts, 0);
        for _ in 0..SELF_HEAL_MAX_ATTEMPTS_PER_HEAD {
            assert!(budget.request(head.clone(), &BuildState::Idle, &BuildDeferral::Admit));
        }
        assert!(!budget.request(head.clone(), &BuildState::Idle, &deferral));
        assert!(!budget.request(head, &BuildState::Idle, &BuildDeferral::Admit));
        assert!(budget.request(Some("head-b".into()), &BuildState::Idle, &deferral));
        assert_eq!(budget.attempts, 0);
    }

    use super::{
        build_covers_commit, build_id_commit, classify_build_failure, classify_commit_subject,
        classify_pending_commits, commit_is_strict_ancestor, compatible_served_commit,
        disk_upgrade_verdict, group_commit_subjects, newer_version_visible, no_restart_between,
        pending_commits_since, probe_disk_relation, queued_behind, settle_ready_state,
        snapshot_since, source_state_word, unrecognized_build_failure, wants_pending_commits,
        BuildFailure, BuildState, CommitGroupKind, DiskRelation, QueuedBuild, VersionTracking,
        BUILD_FAILURE_SUMMARY_CAP, COMMIT_GROUP_ORDER, PENDING_COMMIT_DESCRIPTION_CAP,
        UNLABELLED_HOLDER,
    };
    use crate::engine::thread_events::MessageOrigin;
    use lucidos_engine::engine::engine_version::{open_teardown, stash_first_restart_actor};

    // ── Why a build failed ───────────────────────────────────────────────────

    /// The real output from the incident that produced this code path: a build
    /// script carrying a path into a checkout that had been deleted.
    const STALE_BUILD_SCRIPT_OUTPUT: &str = "\
   Compiling lucidos-engine v0.1.0 (/repo/crates/lucidos-engine)
error: failed to run custom build command for `lucidos-engine v0.1.0 (/repo/crates/lucidos-engine)`

Caused by:
  process didn't exit successfully: `/repo/target/debug/build/lucidos-engine-7d7f/build-script-build` (exit status: 101)
  --- stderr

  thread 'main' (11466974) panicked at crates/lucidos-engine/build.rs:52:45:
  Failed to create default VERSION: Os { code: 2, kind: NotFound, message: \"No such file or directory\" }
  note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
";

    #[test]
    fn the_stale_build_script_failure_is_named_with_its_likely_remedy() {
        // The class this whole change exists for: the panic message is the
        // cause, and cargo's own line only says "custom build command".
        let f = classify_build_failure(STALE_BUILD_SCRIPT_OUTPUT, None)
            .expect("a build-script panic must classify");
        assert!(
            f.summary.contains("Failed to create default VERSION"),
            "the panic message is the cause, not cargo's generic line: {}",
            f.summary
        );
        assert_eq!(f.remedy.as_deref(), Some("cargo clean -p lucidos-engine"));
    }

    #[test]
    fn a_recognized_shape_alone_never_retires_the_retry_button() {
        // The shape is a GUESS. A build script reporting a missing file may be
        // missing a real input, which a rebuild fixes once it is back, and
        // `cargo clean` does not. So a first sighting keeps Retry.
        let f = classify_build_failure(STALE_BUILD_SCRIPT_OUTPUT, None).expect("must classify");
        assert!(
            !f.repeatable,
            "a pattern is not proof; only a repeat is: {f:?}"
        );
    }

    #[test]
    fn an_identical_repeat_is_recorded_for_diagnostics() {
        // Record the repeated artifact failure without withholding Retry.
        let first = classify_build_failure(STALE_BUILD_SCRIPT_OUTPUT, None).expect("must classify");
        let second = classify_build_failure(STALE_BUILD_SCRIPT_OUTPUT, Some(&first.summary))
            .expect("must classify");
        assert!(second.repeatable);
    }

    #[test]
    fn a_repeating_generic_error_line_never_retires_retry_on_its_own() {
        // A summary is not an identity. Two unrelated type errors both read
        // `error[E0308]: mismatched types`. Fix one, meet the next, and the
        // button would go while the user is making progress. So repetition
        // only counts for a failure we actually recognize.
        let out = "error[E0308]: mismatched types\n --> src/b.rs:9:1\n";
        let f = classify_build_failure(out, Some("error[E0308]: mismatched types"))
            .expect("must classify");
        assert!(
            !f.repeatable,
            "a repeated generic line is not a repeated failure: {f:?}"
        );
    }

    #[test]
    fn a_build_that_fails_differently_re_arms_retry() {
        // Something changed between the two attempts, so the next one is
        // worth taking. A restored input lands here.
        let previous = "error[E0308]: mismatched types";
        let f = classify_build_failure(STALE_BUILD_SCRIPT_OUTPUT, Some(previous))
            .expect("must classify");
        assert!(!f.repeatable);
    }

    #[test]
    fn an_ordinary_compile_error_keeps_the_retry_button() {
        let f = classify_build_failure(
            "error[E0308]: mismatched types\n --> crates/lucidos-engine/src/foo.rs:12:5\n",
            None,
        )
        .expect("a compile error must classify");
        assert_eq!(f.summary, "error[E0308]: mismatched types");
        assert_eq!(f.remedy, None);
        assert!(!f.repeatable);
    }

    #[test]
    fn output_with_no_error_line_is_not_given_a_cause() {
        // The classifier never invents a cause. The caller describes what it
        // saw instead, through `unrecognized_build_failure`.
        assert!(classify_build_failure("", None).is_none());
        assert!(classify_build_failure("   Compiling lucidos-engine v0.1.0\n", None).is_none());
    }

    #[test]
    fn a_missing_path_outside_a_build_script_gets_no_clean_remedy() {
        // `cargo clean` is not the fix for a source file that genuinely is not
        // there, so the recognizer must not claim it.
        let f = classify_build_failure(
            "error: couldn't read src/gone.rs: No such file or directory (os error 2)\n",
            None,
        )
        .expect("must classify");
        assert_eq!(f.remedy, None);
    }

    #[test]
    fn an_unparseable_package_line_falls_back_to_a_bare_clean() {
        // A wrong `-p` would send the user to clean the wrong package. So an
        // unrecognized line drops the flag rather than guess at a name.
        let out = "error: failed to run custom build command\n\
                   No such file or directory\n";
        let f = classify_build_failure(out, None).expect("must classify");
        assert_eq!(f.remedy.as_deref(), Some("cargo clean"));
    }

    #[test]
    fn a_runaway_error_line_is_capped_without_splitting_a_character() {
        // The summary goes in a toast on a phone. Capping by BYTE index would
        // panic on a multi-byte character straddling the boundary.
        let long = format!("error: {}", "\u{e9}".repeat(400));
        let f = classify_build_failure(&long, None).expect("must classify");
        assert!(f.summary.len() <= BUILD_FAILURE_SUMMARY_CAP);
    }

    /// The real output from the incident that produced the script recognizer: a
    /// background rebuild that died in the port allocator, before cargo. The
    /// workspace path is a placeholder; everything else is verbatim.
    const PORT_ALLOCATOR_OUTPUT: &str = "\
ports.sh: refusing to signal protected host pid 39004
ERROR: pinned port for workspace '/Users/me/workspaces/dev' is occupied: vite 5173 (pid 39004)
       Source: lucidos.toml vite=5173 (vite=5173, vite-internal=3000).
       Free that port or change the pin in /Users/me/workspaces/dev/lucidos.toml.
";

    #[test]
    fn a_build_that_died_before_cargo_still_names_its_cause() {
        // The class this recognizer exists for. The output WAS captured, and
        // its first error line said what went wrong. No cargo diagnostic
        // appeared, so the toast reported the cause as unreadable.
        let f = classify_build_failure(PORT_ALLOCATOR_OUTPUT, None)
            .expect("a script refusal must classify");
        assert!(
            f.summary.starts_with("pinned port for workspace"),
            "the marker is how the script shouts, not part of the cause: {}",
            f.summary
        );
        assert_eq!(f.remedy, None);
        assert!(
            !f.repeatable,
            "no remedy recognized, so Retry stays offered"
        );
    }

    #[test]
    fn a_repeated_script_refusal_still_keeps_the_retry_button() {
        // Same rule as every other unrecognized shape: repetition alone is not
        // proof. Retiring Retry takes a recognized remedy AND an observed
        // repeat, and this recognizer deliberately offers no remedy.
        let first = classify_build_failure(PORT_ALLOCATOR_OUTPUT, None).expect("must classify");
        let second = classify_build_failure(PORT_ALLOCATOR_OUTPUT, Some(&first.summary))
            .expect("must classify");
        assert!(!second.repeatable, "{second:?}");
    }

    #[test]
    fn a_compile_error_beats_a_script_error_line() {
        // Ordering is the point. A script that shouts on its way out while
        // cargo has already said what is wrong must not replace the diagnosis.
        let out = "ERROR: the build slot broker went away\n\
                   error[E0433]: failed to resolve: use of undeclared crate `foo`\n";
        let f = classify_build_failure(out, None).expect("must classify");
        assert_eq!(
            f.summary,
            "error[E0433]: failed to resolve: use of undeclared crate `foo`"
        );
    }

    #[test]
    fn a_build_script_panic_beats_a_script_error_line_too() {
        // The panic outranks both, unchanged by this recognizer.
        let out = format!("ERROR: something the wrapper shouted\n{STALE_BUILD_SCRIPT_OUTPUT}");
        let f = classify_build_failure(&out, None).expect("must classify");
        assert!(
            f.summary.contains("Failed to create default VERSION"),
            "{}",
            f.summary
        );
    }

    #[test]
    fn a_bare_marker_with_nothing_after_it_is_not_a_cause() {
        // "ERROR:" alone says nothing, and a blank summary would render as a
        // toast with an empty cause. Fall through to the line that talks.
        let out = "ERROR:\nERROR:   the real problem\n";
        let f = classify_build_failure(out, None).expect("must classify");
        assert_eq!(f.summary, "the real problem");

        // ...and with no talking line at all, the cause stays unknown.
        assert!(classify_build_failure("ERROR:\nERROR:    \n", None).is_none());
    }

    #[test]
    fn a_marker_mid_line_is_prose_and_is_never_claimed() {
        // The marker is how these scripts shout, at line start. A sentence
        // mentioning one is not a diagnosis.
        assert!(classify_build_failure("the build hit an ERROR: somewhere\n", None).is_none());
    }

    #[test]
    fn a_silent_failure_says_it_printed_nothing() {
        // The incident: exit 1 in under a second, zero bytes. The output WAS
        // read; there was none. Saying it could not be read was the lie.
        let f = unrecognized_build_failure("exit status: 1", None);
        assert_eq!(
            f.summary,
            "the build stopped (exit status: 1) without printing anything"
        );
        assert_eq!(f.remedy, None);
        assert!(!f.repeatable, "an unknown cause never retires Retry");
    }

    #[test]
    fn an_unrecognized_failure_quotes_its_last_line() {
        let f = unrecognized_build_failure("signal: 9 (SIGKILL)", Some("Building engine..."));
        assert_eq!(
            f.summary,
            "the build stopped (signal: 9 (SIGKILL)) after printing \"Building engine...\""
        );
        let long = "\u{e9}".repeat(400);
        let f = unrecognized_build_failure("exit status: 1", Some(&long));
        assert!(f.summary.len() <= BUILD_FAILURE_SUMMARY_CAP);
    }

    #[test]
    fn the_failure_rides_in_the_variant_and_only_the_failed_variant_has_one() {
        // Same argument as `Building` carrying its instant: "failed, but nobody
        // knows why" should not be reachable through the state.
        let f = classify_build_failure(STALE_BUILD_SCRIPT_OUTPUT, None).expect("must classify");
        let state = BuildState::failed_with(f);
        assert_eq!(state.as_wire(), "failed");
        assert!(state.failure().is_some());
        assert!(BuildState::Idle.failure().is_none());
        assert!(BuildState::ready_from(None).failure().is_none());
        assert!(BuildState::building_now().failure().is_none());
    }

    // ── The restart-actor stash ──────────────────────────────────────────────

    fn device(id: &str) -> Option<MessageOrigin> {
        Some(MessageOrigin::Device {
            device_id: id.to_string(),
        })
    }

    fn device_id_of(slot: &Option<MessageOrigin>) -> Option<&str> {
        match slot {
            Some(MessageOrigin::Device { device_id, .. }) => Some(device_id.as_str()),
            _ => None,
        }
    }

    #[test]
    fn the_first_restart_actor_wins_and_a_later_one_cannot_overwrite_it() {
        // The in-workspace Switch stashes the device that clicked it, then asks
        // the gateway to respawn the stack; the gateway notifies back before it
        // signals, so the SAME restart tries to stash twice. The click's own
        // actor is the one that must survive.
        let mut slot = None;
        assert!(stash_first_restart_actor(&mut slot, device("the-click")));
        assert!(
            !stash_first_restart_actor(&mut slot, device("the-notify")),
            "a second stash must report that it did not store"
        );
        assert_eq!(device_id_of(&slot), Some("the-click"));
    }

    #[test]
    fn stashing_none_never_erases_an_actor_and_never_fills_an_empty_slot() {
        // `None` is the absence of an answer, not an answer. The notify path
        // skips itself when it has no device to name, and nothing else may turn
        // that silence into a cleared stash.
        let mut slot = device("the-click");
        assert!(!stash_first_restart_actor(&mut slot, None));
        assert_eq!(device_id_of(&slot), Some("the-click"));

        let mut empty = None;
        assert!(!stash_first_restart_actor(&mut empty, None));
        assert!(empty.is_none());
    }

    #[test]
    fn a_taken_slot_accepts_the_next_restarts_actor() {
        // First-writer-wins is per restart, not for the engine's lifetime, and
        // this is the half that makes the rule safe. `take_restart_actor` empties
        // the slot both at teardown and when a restart request FAILS before the
        // engine was signalled (`restart_engine` undoing its own stash), and the
        // freed slot has to be writable again: otherwise one abandoned stash
        // would refuse every later restart's actor for the life of the process.
        let mut slot = None;
        assert!(stash_first_restart_actor(&mut slot, device("first")));
        slot.take();
        assert!(stash_first_restart_actor(&mut slot, device("second")));
        assert_eq!(device_id_of(&slot), Some("second"));
    }

    // ── Opening the teardown ─────────────────────────────────────────────────

    #[test]
    fn opening_the_teardown_spends_the_stash_and_keeps_a_copy_for_every_later_emit() {
        // The pre-emit is not the only thing that emits an `EngineShutdown`
        // abort during a teardown: `shutdown_active_threads` and
        // `emit_stop_terminal`'s abort arm run after it, for threads that
        // became in-flight after its snapshot. All three must attribute the
        // teardown the same way. A `Device` actor is half the switch
        // fingerprint, so it decides the `paused` verdict and the auto-resume.
        // Handing the only copy to the first reader splits sibling threads
        // between "Paused by restart" and a manual Continue.
        let mut restart = device("the-click");
        let mut teardown = None;

        let returned = open_teardown(&mut restart, &mut teardown, &Default::default());

        assert_eq!(
            device_id_of(&returned),
            Some("the-click"),
            "the pre-emit still gets the actor as its argument"
        );
        assert_eq!(
            device_id_of(&teardown),
            Some("the-click"),
            "and every later emit in the same teardown can still read it"
        );
        assert!(
            restart.is_none(),
            "the stash is still SPENT: a later teardown nobody asked for must \
             not inherit this device actor and auto-resume on the strength of it"
        );
    }

    #[test]
    fn a_teardown_nobody_requested_opens_with_no_actor() {
        // A bare `stop.sh`, an external SIGUSR1, ctrl-c. Every emit site falls
        // back to `MessageOrigin::system()`, so the threads settle `failed` and
        // keep their manual Continue: work that may have crashed the engine
        // can't be looped.
        let mut restart = None;
        let mut teardown = None;

        assert!(open_teardown(&mut restart, &mut teardown, &Default::default()).is_none());
        assert!(teardown.is_none());
    }

    #[test]
    fn only_a_teardown_that_promises_a_resume_hands_the_agents_processes_over() {
        // A Switch auto-resumes its threads, so their agents' processes (an
        // early `/harden` suite run) must outlive it (ADR 0478). Any other
        // teardown ends the work, so ADR 0391's sweep still reaps.
        let api = MessageOrigin::Api {
            user_agent: None,
            mode: crate::engine::thread_events::ActorMode::Human,
            source_thread_id: None,
            emitting_trigger_id: None,
        };
        for (actor, hands_over) in [
            (device("the-click"), true),
            (None, false),
            (Some(api), false),
        ] {
            let mut restart = actor.clone();
            let handover = crate::runtime::agent_run_marker::TeardownHandover::default();
            open_teardown(&mut restart, &mut None, &handover);
            assert_eq!(handover.is_handed_over(), hands_over, "actor {actor:?}");
        }
    }

    #[test]
    fn a_non_device_actor_is_still_stashable_by_this_rule() {
        // The device-only requirement is enforced at the HTTP boundary (the
        // restart-intent handler 400s a non-device caller), NOT here: the
        // in-workspace Switch legitimately stashes whatever `user_actor`
        // gave it, and downstream reads the actor's kind for itself. Pinned so a
        // later "tighten the stash" edit has to notice it would change that path.
        let mut slot = None;
        let api = Some(MessageOrigin::Api {
            user_agent: Some("curl".to_string()),
            mode: crate::engine::thread_events::ActorMode::Human,
            source_thread_id: None,
            emitting_trigger_id: None,
        });
        assert!(stash_first_restart_actor(&mut slot, api));
        assert!(slot.is_some());
    }

    #[derive(Default)]
    struct DeliveryStub {
        background: super::BackgroundBuild,
        states: std::sync::Mutex<Vec<BuildState>>,
        fresh: std::sync::Mutex<Vec<bool>>,
        delivered: bool,
        probe_failure: bool,
        skip_locked: bool,
        superseded: std::sync::atomic::AtomicUsize,
        delivered_head: Option<String>,
        published_since: Option<String>,
        timed_heads: Option<(tokio::time::Instant, Vec<u64>)>,
        launches: std::sync::Mutex<Vec<(u64, String)>>,

        heads: std::sync::Mutex<std::collections::VecDeque<Option<String>>>,
    }

    impl DeliveryStub {
        fn timed_head(&self) -> Option<(u64, String)> {
            let (start, lands) = self.timed_heads.as_ref()?;
            let elapsed = start.elapsed().as_secs();
            let head = lands.iter().rev().find(|&&land| land <= elapsed)?;
            Some((elapsed, head.to_string()))
        }
    }

    #[async_trait::async_trait]
    impl super::BuildHost for DeliveryStub {
        async fn deferred_build_needed(&self) -> bool {
            true
        }
        fn background_build(&self) -> &super::BackgroundBuild {
            &self.background
        }
        fn build_state(&self) -> BuildState {
            self.states
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        }
        fn set_build_state(&self, state: BuildState) {
            self.states.lock().unwrap().push(state);
        }
        async fn emit_build_state_changed(&self, _: &BuildState) {}
        async fn automatic_deferral(&self) -> crate::engine::build_deferral::BuildDeferral {
            crate::engine::build_deferral::BuildDeferral::Admit
        }
        async fn run_build(
            &self,
            previous: Option<&str>,
            generation: u64,
            wait_for_quiet: bool,
        ) -> super::FinishedBuild {
            super::build_and_verify(
                self,
                previous,
                generation,
                wait_for_quiet,
                &mut super::BuildMeasurements::default(),
            )
            .await
        }
        async fn covers_head(&self, _: &super::FinishedBuild) -> bool {
            true
        }
    }

    #[async_trait::async_trait]
    impl super::DeliveryHost for DeliveryStub {
        async fn head(&self) -> Option<String> {
            if let Some((_, head)) = self.timed_head() {
                return Some(head);
            }
            self.heads
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Some("head1".into()))
        }
        async fn build(&self, _: Option<&str>, fresh: bool) -> super::EngineBuildRun {
            self.fresh.lock().unwrap().push(fresh);
            if self.skip_locked {
                return super::EngineBuildRun {
                    outcome: super::EngineBuildOutcome::SkippedLocked,
                    started_at: None,
                };
            }
            let started_at = Some(super::Instant::now());
            let left = self.superseded.load(super::Ordering::SeqCst);
            if left > 0 {
                self.superseded.store(left - 1, super::Ordering::SeqCst);
                return super::EngineBuildRun {
                    outcome: super::EngineBuildOutcome::Superseded,
                    started_at,
                };
            }
            if let Some(launch) = self.timed_head() {
                self.launches.lock().unwrap().push(launch);
                return super::EngineBuildRun {
                    outcome: super::EngineBuildOutcome::Succeeded,
                    started_at,
                };
            }
            // A real successful process that publishes nothing, the original
            // false-success contract. It must never be enough to report Ready.
            let status = tokio::process::Command::new("sh")
                .args(["-c", "true"])
                .status()
                .await
                .unwrap();
            assert!(status.success());
            super::EngineBuildRun {
                outcome: super::EngineBuildOutcome::Succeeded,
                started_at,
            }
        }
        async fn delivered(&self, head: Option<&str>) -> Result<bool, super::BuildFailure> {
            if self.probe_failure {
                return Err(super::BuildFailure::plain(
                    "Delivery probe unavailable.".into(),
                ));
            }
            Ok(self.delivered
                || self
                    .delivered_head
                    .as_deref()
                    .is_some_and(|covered| head == Some(covered)))
        }
        async fn published_since(&self, start: Option<&str>) -> Result<bool, super::BuildFailure> {
            Ok(self.published_since.is_some() && self.published_since.as_deref() == start)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn apply_burst_builds_the_last_head_once() {
        let host = timed_delivery(vec![0, 7, 12]);
        crate::engine::background_build::automatic(&host).await;
        tokio::time::sleep(super::Duration::from_secs(7)).await;
        crate::engine::background_build::automatic(&host).await;
        tokio::time::sleep(super::Duration::from_secs(5)).await;
        crate::engine::background_build::automatic(&host).await;
        assert!(matches!(
            super::BuildHost::build_state(host.as_ref()),
            BuildState::Building { .. }
        ));
        tokio::time::sleep(super::Duration::from_secs(21)).await;
        assert_eq!(*host.launches.lock().unwrap(), [(32, "12".into())]);
        assert!(matches!(
            super::BuildHost::build_state(host.as_ref()),
            BuildState::Ready { .. }
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn continuous_lands_hit_the_wait_cap() {
        let host = timed_delivery((0..=120).collect());
        crate::engine::background_build::automatic(&host).await;
        tokio::time::sleep(super::Duration::from_secs(121)).await;
        assert_eq!(*host.launches.lock().unwrap(), [(120, "120".into())]);
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_restart_builds_immediately() {
        let host = timed_delivery(vec![0]);
        crate::engine::background_build::restart(&host);
        tokio::time::sleep(super::Duration::from_secs(1)).await;
        assert_eq!(*host.launches.lock().unwrap(), [(0, "0".into())]);
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_build_now_starts_immediately() {
        let host = timed_delivery(vec![0]);
        crate::engine::background_build::join_or_start(&host);
        tokio::time::sleep(super::Duration::from_secs(1)).await;
        assert_eq!(*host.launches.lock().unwrap(), [(0, "0".into())]);
    }

    fn timed_delivery(lands: Vec<u64>) -> std::sync::Arc<DeliveryStub> {
        std::sync::Arc::new(DeliveryStub {
            timed_heads: Some((tokio::time::Instant::now(), lands)),
            delivered: true,
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn a_superseded_build_runs_again_without_a_fresh_retry() {
        let host = DeliveryStub {
            delivered: true,
            superseded: 1.into(),
            ..Default::default()
        };
        let finished = assert_engine_build_fact(&host, "succeeded", Some("head1"), 2).await;
        assert!(matches!(finished.state, BuildState::Ready { .. }));
        assert_eq!(*host.fresh.lock().unwrap(), [false, false]);
    }

    #[test]
    fn what_waits_for_the_owner_shows_beside_any_build_state() {
        use super::{with_owner_message, BuildFailure, BuildFailureKind, BuildState};
        let review = BuildFailure::delivery(BuildFailureKind::AwaitsReview, "review");
        let broken = BuildFailure::plain("error: boom".into());
        let failed = |why: &BuildFailure| BuildState::failed_with(why.clone());
        let (idle, some) = ("idle", Some(review.clone()));
        assert_eq!(
            with_owner_message(&BuildState::Idle, some.clone()),
            (idle, some.clone())
        );
        assert_eq!(
            with_owner_message(&failed(&broken), some.clone()),
            ("failed", some)
        );
        assert_eq!(
            with_owner_message(&failed(&broken), None),
            ("failed", Some(broken))
        );
        assert_eq!(with_owner_message(&failed(&review), None), (idle, None));
    }

    #[test]
    fn a_failed_frontend_shows_its_own_log() {
        let workspace = std::path::Path::new("/ws");
        let own = workspace.join(super::ENGINE_BUILD_LOG_PATH);
        for failure in [None, Some(super::BuildFailureKind::NotDelivered)] {
            assert_eq!(
                super::build_log_path(failure.as_ref(), workspace, None),
                own
            );
        }
        let frontend = super::BuildFailureKind::FrontendFailed;
        assert_eq!(super::build_log_path(Some(&frontend), workspace, None), own);
    }

    #[tokio::test]
    async fn engine_build_fact_records_lock_skip_without_a_head() {
        assert_engine_build_fact(
            &DeliveryStub {
                skip_locked: true,
                ..Default::default()
            },
            "skipped-locked",
            None,
            0,
        )
        .await;
    }

    async fn assert_engine_build_fact(
        host: &DeliveryStub,
        outcome: &str,
        built_head: Option<&str>,
        builds: u64,
    ) -> super::FinishedBuild {
        use crate::test_support::{setup_test_db, teardown_test_db};

        let (pool, db) = setup_test_db().await;
        let (bus, _) = super::EventBus::new(pool.clone());
        let finished = super::run_recorded_build(host, &bus, None, 0, false).await;
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload->'data' FROM events WHERE event_type = 'EngineBuildCompleted'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["outcome"], outcome);
        assert_eq!(rows[0]["built_head"], serde_json::json!(built_head));
        assert_eq!(rows[0]["builds"], builds);
        assert!(
            rows[0]["last_build_ms"].as_u64().unwrap() <= rows[0]["duration_ms"].as_u64().unwrap()
        );
        drop(bus);
        teardown_test_db(&db).await;
        finished
    }

    #[tokio::test]
    async fn unavailable_delivery_probe_fails_without_cleaning_or_claiming_non_delivery() {
        let host = DeliveryStub {
            probe_failure: true,
            ..Default::default()
        };
        let finished = assert_engine_build_fact(&host, "failed", Some("head1"), 1).await;
        let failure = finished.state.failure().unwrap();
        assert_eq!(failure.kind, None);
        assert!(failure.summary.contains("probe unavailable"));
        assert_eq!(*host.fresh.lock().unwrap(), [false]);
    }

    #[tokio::test]
    async fn losing_head_before_a_fresh_build_does_not_clean_unknown_source() {
        let host = DeliveryStub::default();
        *host.heads.lock().unwrap() = [Some("head1".into()), Some("head1".into()), None]
            .into_iter()
            .collect();
        let finished = super::BuildHost::run_build(&host, None, 0, false).await;
        let failure = finished.state.failure().unwrap();
        assert_eq!(failure.kind, None);
        assert!(failure.summary.contains("cannot read checkout HEAD"));
        assert_eq!(*host.fresh.lock().unwrap(), [false]);
    }

    #[tokio::test]
    async fn successful_script_without_delivery_verifies_retries_once_and_fails() {
        let host = DeliveryStub::default();
        for _ in 0..2 {
            // A manual retry starts a new delivery budget.
            let finished = super::BuildHost::run_build(&host, None, 0, false).await;
            assert_eq!(
                finished.state.failure().unwrap().kind,
                Some(super::BuildFailureKind::NotDelivered)
            );
            assert_eq!(finished.built_head.as_deref(), Some("head1"));
        }
        assert_eq!(*host.fresh.lock().unwrap(), [false, true, false, true]);
        let states = host.states.lock().unwrap();
        assert_eq!(
            states
                .iter()
                .filter(|s| matches!(s, BuildState::Verifying))
                .count(),
            4
        );
        assert!(!states.iter().any(|s| matches!(s, BuildState::Ready { .. })));
    }

    #[tokio::test]
    async fn head_moving_after_script_success_rebuilds_incrementally_before_cleaning() {
        let host = DeliveryStub {
            published_since: Some("old".into()),
            ..Default::default()
        };
        *host.heads.lock().unwrap() = ["old", "head1", "head1", "head1"]
            .into_iter()
            .map(|head| Some(head.to_owned()))
            .collect();
        let finished = super::BuildHost::run_build(&host, None, 0, false).await;
        assert_eq!(
            finished.state.failure().unwrap().kind,
            Some(super::BuildFailureKind::NotDelivered)
        );
        assert_eq!(*host.fresh.lock().unwrap(), [false, false, true]);
    }

    #[tokio::test]
    async fn late_snapshot_covering_head_is_ready_without_another_compile() {
        let host = DeliveryStub {
            delivered_head: Some("snapshot".into()),
            ..Default::default()
        };
        *host.heads.lock().unwrap() = ["start", "snapshot"]
            .into_iter()
            .map(|head| Some(head.to_owned()))
            .collect();
        let finished = super::BuildHost::run_build(&host, None, 0, false).await;
        assert!(matches!(finished.state, BuildState::Ready { .. }));
        assert_eq!(finished.built_head.as_deref(), Some("snapshot"));
        assert_eq!(*host.fresh.lock().unwrap(), [false]);
    }

    #[tokio::test]
    async fn late_snapshot_behind_head_gets_one_incremental_follow_up_then_ready() {
        let host = DeliveryStub {
            published_since: Some("start".into()),
            delivered_head: Some("latest".into()),
            ..Default::default()
        };
        *host.heads.lock().unwrap() = ["start", "past-snapshot", "latest", "latest"]
            .into_iter()
            .map(|head| Some(head.to_owned()))
            .collect();
        let finished = assert_engine_build_fact(&host, "succeeded", Some("latest"), 2).await;
        assert!(matches!(finished.state, BuildState::Ready { .. }));
        assert_eq!(finished.built_head.as_deref(), Some("latest"));
        assert_eq!(*host.fresh.lock().unwrap(), [false, false]);
    }

    #[tokio::test]
    async fn head_moving_during_an_undelivered_build_still_gets_a_fresh_retry() {
        let host = DeliveryStub::default();
        *host.heads.lock().unwrap() = ["old", "head1", "head1", "head1"]
            .into_iter()
            .map(|head| Some(head.to_owned()))
            .collect();
        let finished = super::BuildHost::run_build(&host, None, 0, false).await;
        assert_eq!(
            finished.state.failure().unwrap().kind,
            Some(super::BuildFailureKind::NotDelivered)
        );
        assert_eq!(*host.fresh.lock().unwrap(), [false, true]);
    }

    #[tokio::test]
    async fn verified_delivery_is_ready_without_a_fresh_build() {
        let host = DeliveryStub {
            delivered: true,
            ..Default::default()
        };
        let finished = assert_engine_build_fact(&host, "succeeded", Some("head1"), 1).await;
        assert!(matches!(finished.state, BuildState::Ready { .. }));
        assert_eq!(*host.fresh.lock().unwrap(), [false]);
    }

    #[tokio::test]
    async fn returning_to_a_previously_cleaned_head_does_not_clean_it_again() {
        let host = DeliveryStub::default();
        *host.heads.lock().unwrap() = ["head1", "head1", "head1", "head2", "head1", "head2"]
            .into_iter()
            .map(|head| Some(head.to_owned()))
            .collect();
        let finished = super::BuildHost::run_build(&host, None, 0, false).await;
        assert_eq!(
            finished.state.failure().unwrap().kind,
            Some(super::BuildFailureKind::NotDelivered)
        );
        assert_eq!(*host.fresh.lock().unwrap(), [false, true]);
    }

    #[tokio::test]
    async fn head_advancing_before_fresh_build_consumes_its_retry_budget() {
        let host = DeliveryStub::default();
        *host.heads.lock().unwrap() = ["old", "old", "head1", "head1"]
            .into_iter()
            .map(|head| Some(head.to_owned()))
            .collect();
        let finished = super::BuildHost::run_build(&host, None, 0, false).await;
        assert_eq!(
            finished.state.failure().unwrap().kind,
            Some(super::BuildFailureKind::NotDelivered)
        );
        assert_eq!(*host.fresh.lock().unwrap(), [false, true]);
    }

    #[test]
    fn launch_directory_requires_the_published_layout() {
        let published =
            std::path::Path::new("/checkout/.launch/release/real-embedder-tests/lucidos-engine");
        assert_eq!(
            super::published_launch_dir(published),
            published.parent().map(std::path::Path::to_path_buf)
        );
        assert_eq!(
            super::published_launch_dir(std::path::Path::new(
                "/checkout/target/debug/lucidos-engine"
            )),
            None
        );
        assert_eq!(
            super::published_launch_dir(std::path::Path::new(
                "/checkout/.launch/plain/lucidos-engine"
            )),
            None
        );
    }

    #[test]
    fn verification_and_delivery_failure_have_distinct_wire_states() {
        assert_eq!(BuildState::Verifying.as_wire(), "verifying");
        let failure =
            BuildFailure::delivery(super::BuildFailureKind::NotDelivered, "stale executable");
        assert_eq!(
            serde_json::to_value(&failure).unwrap()["kind"],
            "not-delivered"
        );
        assert!(!failure.repeatable);
        assert_eq!(BuildState::failed_with(failure).as_wire(), "failed");
    }

    #[test]
    fn delivery_retry_is_bounded_and_rearms_for_a_new_head() {
        let mut retry = super::DeliveryRetry::default();
        assert!(retry.fresh_for(Some("head1")));
        assert!(!retry.fresh_for(Some("head1")));
        assert!(retry.fresh_for(Some("head2")));
        assert!(!retry.fresh_for(Some("head2")));
        assert!(!retry.fresh_for(Some("head1")));
        // Unknown HEAD must not open an unlimited retry budget.
        assert!(retry.fresh_for(None));
        assert!(!retry.fresh_for(None));
    }

    fn held(pid: u32, label: &str) -> lucidos_build_slot::SlotState {
        lucidos_build_slot::SlotState {
            index: 0,
            holder: Some(lucidos_build_slot::SlotHolder {
                pid: Some(pid),
                label: label.to_string(),
                ..Default::default()
            }),
        }
    }

    fn free() -> lucidos_build_slot::SlotState {
        lucidos_build_slot::SlotState {
            index: 0,
            holder: None,
        }
    }

    /// Pids 1xx are in group 100 (ours), 2xx in group 200.
    fn group_of(pid: u32) -> Option<u32> {
        Some(pid / 100 * 100)
    }

    #[test]
    fn a_build_is_queued_when_every_slot_is_held_by_someone_else() {
        let slots = [
            held(201, "make lint"),
            held(202, ""),
            held(203, "engine tests"),
        ];
        assert_eq!(
            queued_behind(Some(100), &slots, group_of),
            Some(QueuedBuild {
                holders: vec![
                    "make lint".into(),
                    UNLABELLED_HOLDER.into(),
                    "engine tests".into()
                ]
            })
        );
    }

    #[test]
    fn a_build_is_not_queued_while_it_holds_a_slot_or_one_is_free() {
        let ours = [held(201, "make lint"), held(101, "engine build")];
        assert_eq!(
            queued_behind(Some(100), &ours, group_of),
            None,
            "it compiles"
        );
        let room = [held(201, "make lint"), free()];
        assert_eq!(
            queued_behind(Some(100), &room, group_of),
            None,
            "a slot is free"
        );
    }

    #[test]
    fn no_build_of_ours_or_no_pool_is_never_queued() {
        let full = [held(201, "make lint")];
        assert_eq!(queued_behind(None, &full, group_of), None, "idle");
        assert_eq!(queued_behind(Some(100), &[], group_of), None, "no pool");
    }

    #[test]
    fn a_holder_whose_group_cannot_be_read_is_someone_else() {
        let slots = [held(101, "engine build")];
        assert_eq!(
            queued_behind(Some(100), &slots, |_| None),
            Some(QueuedBuild {
                holders: vec!["engine build".into()]
            })
        );
    }

    #[test]
    fn build_id_commit_takes_the_sha_and_rejects_the_no_git_forms() {
        assert_eq!(build_id_commit("aa7075ee2"), Some("aa7075ee2"));
        // Dirty tree, `<sha>-<diffhash>`: only the sha is comparable.
        assert_eq!(
            build_id_commit("aa7075ee2-0badc0ffee123456"),
            Some("aa7075ee2")
        );
        // No git (shipped build) or unstamped: nothing to compare.
        assert_eq!(build_id_commit("src-0123456789abcdef"), None);
        assert_eq!(build_id_commit(""), None);
        assert_eq!(build_id_commit("-abc"), None);
    }

    /// The build script matches these words exactly, so a rename strands it on
    /// the old behaviour of rebuilding after every move of HEAD.
    #[test]
    fn source_state_word_keeps_the_three_words_the_build_script_reads() {
        assert_eq!(source_state_word(Some(true)), "current");
        assert_eq!(source_state_word(Some(false)), "stale");
        assert_eq!(source_state_word(None), "unknown");
    }

    /// End to end over a real repo: a move by a stylesheet keeps a binary
    /// current, and a move by engine source makes it stale.
    #[tokio::test]
    async fn no_restart_between_passes_a_css_move_and_stops_a_rust_move() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let source = super::BuildSource::from(dir.as_path());
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        let commit_file = |path: &str| {
            let full = dir.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, uuid::Uuid::new_v4().to_string()).unwrap();
            git(&["add", "."]);
            git(&["commit", "-qm", path]);
            git(&["rev-parse", "--short", "HEAD"])
        };
        let built = commit_file("README.md");
        commit_file("crates/lucidos-app/src/styles/header-mark.css");
        assert_eq!(
            no_restart_between(&built, "HEAD", &source).await,
            Some(true)
        );
        commit_file("crates/lucidos-engine/src/lib.rs");
        assert_eq!(
            no_restart_between(&built, "HEAD", &source).await,
            Some(false)
        );
        assert_eq!(
            no_restart_between("0123456789ab", "HEAD", &source).await,
            None
        );
    }

    /// A late snapshot past the start HEAD, even by engine source, counts as
    /// published since that start. An older binary does not, so it keeps the
    /// fresh retry, and `build_covers_commit` stays strict for `Ready`.
    #[tokio::test]
    async fn a_later_snapshot_is_published_since_its_start_but_does_not_cover_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let source = super::BuildSource::from(dir.as_path());
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        let commit_file = |path: &str| {
            let full = dir.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, uuid::Uuid::new_v4().to_string()).unwrap();
            git(&["add", "."]);
            git(&["commit", "-qm", path]);
            git(&["rev-parse", "--short", "HEAD"])
        };
        let older = commit_file("crates/lucidos-engine/src/a.rs");
        let start = commit_file("crates/lucidos-engine/src/b.rs");
        let later = commit_file("crates/lucidos-engine/src/c.rs");
        assert_eq!(snapshot_since(&start, &start, &source).await, Some(true));
        assert_eq!(snapshot_since(&later, &start, &source).await, Some(true));
        assert_eq!(snapshot_since(&older, &start, &source).await, Some(false));
        assert_eq!(
            build_covers_commit(&later, &start, &source).await,
            Some(false)
        );
        assert_eq!(snapshot_since("0123456789ab", &start, &source).await, None);
    }

    #[test]
    fn only_the_value_one_pins_the_engine_version() {
        use std::ffi::OsStr;
        assert_eq!(
            VersionTracking::from_flag(Some(OsStr::new("1"))),
            VersionTracking::PinnedToBuild
        );
        for unpinned in [None, Some(""), Some("0"), Some("true"), Some("yes")] {
            assert_eq!(
                VersionTracking::from_flag(unpinned.map(OsStr::new)),
                VersionTracking::FollowCheckout,
                "{unpinned:?} must leave a dev engine following its checkout"
            );
        }
    }

    /// The e2e engine's regression: a commit landing mid-run made it rebuild
    /// itself and raise a version toast over unrelated specs.
    #[test]
    fn a_pinned_engine_never_sees_a_newer_version() {
        assert!(!newer_version_visible(
            VersionTracking::PinnedToBuild,
            false
        ));
        assert!(newer_version_visible(
            VersionTracking::FollowCheckout,
            false
        ));
        assert!(!newer_version_visible(
            VersionTracking::FollowCheckout,
            true
        ));
        assert!(!newer_version_visible(VersionTracking::PinnedToBuild, true));
    }

    /// The gate only pins anything if every probe asks it first. Self-heal and
    /// the pending toast read `source_behind_head`, the Switch reads the disk
    /// probe, and the peer sync raises the Refresh toast. A probe that skips
    /// the gate re-opens a mid-run rebuild or toast.
    #[test]
    fn every_newer_version_probe_asks_the_gate_first() {
        // Split so this test's own source is not a match.
        let gate = concat!("if !self.newer_version", "_visible() {");
        for (src, probe) in [
            (
                include_str!("engine_version.rs"),
                "async fn source_behind_head(&self) -> bool {",
            ),
            (
                include_str!("engine_version.rs"),
                "async fn disk_id_is_upgrade(&self, disk: Option<&str>) -> bool {",
            ),
            (
                include_str!("frontend_refresh.rs"),
                "async fn sync_served_frontend_if_safe(self: &Arc<Self>) {",
            ),
        ] {
            let start = src.find(probe).expect("probe exists") + probe.len();
            let first_line = src[start..]
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .expect("probe has a body");
            assert_eq!(first_line, gate, "{probe} must ask the pin gate first");
        }
    }

    /// A DIFFERENT on-disk binary is an update only when it is neither provably
    /// OLDER nor identical in restart-requiring engine source. Everything
    /// indeterminate maps to [`DiskRelation::Upgrade`], so this can only remove
    /// false positives.
    #[test]
    fn disk_upgrade_verdict_offers_only_a_step_forward() {
        // The downgrade: disk `71c8d39b1` is an ancestor of running `aa7075ee2`.
        assert!(
            !disk_upgrade_verdict(Some("71c8d39b1"), "aa7075ee2", DiskRelation::Older),
            "an older on-disk binary is a DOWNGRADE and must not be offered"
        );
        // Peer rebuilt HEAD after a frontend/docs/test-only commit: no engine
        // change between running and disk, so no Switch is warranted.
        assert!(
            !disk_upgrade_verdict(Some("bb1122334"), "aa7075ee2", DiskRelation::NoEngineChange),
            "a peer rebuild with no restart-requiring change must not be offered"
        );
        // The normal case: a newer binary with engine changes was built.
        assert!(disk_upgrade_verdict(
            Some("bb1122334"),
            "aa7075ee2",
            DiskRelation::Upgrade
        ));
        // Same id: nothing to switch onto, whatever the relation says.
        assert!(!disk_upgrade_verdict(
            Some("aa7075ee2"),
            "aa7075ee2",
            DiskRelation::Upgrade
        ));
        // Unreadable disk id (packaged, mid-rewrite): no update.
        assert!(!disk_upgrade_verdict(
            None,
            "aa7075ee2",
            DiskRelation::Upgrade
        ));
        // Same commit, different uncommitted diff: a real rebuild.
        assert!(disk_upgrade_verdict(
            Some("aa7075ee2-0badc0ffee123456"),
            "aa7075ee2",
            DiskRelation::Upgrade
        ));
    }

    /// Reproduces the multi-workspace false restart notice. Workspace A runs a
    /// clean build, a frontend-only commit lands, and peer workspace B rebuilds
    /// HEAD. Workspace A must see `NoEngineChange` (no Switch). A Rust change
    /// or dirty rebuild stays `Upgrade`, and an older commit stays `Older`.
    #[tokio::test]
    async fn probe_disk_relation_ignores_non_restart_rebuilds_and_keeps_real_upgrades() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let source = super::BuildSource::from(dir.as_path());
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .expect("git runs in the test environment");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);

        std::fs::create_dir_all(dir.join("crates/lucidos-engine/src")).unwrap();
        std::fs::create_dir_all(dir.join("crates/lucidos-app/src")).unwrap();
        std::fs::write(dir.join("crates/lucidos-engine/src/lib.rs"), "fn a() {}\n").unwrap();
        std::fs::write(
            dir.join("crates/lucidos-app/src/main.ts"),
            "export const v = 1;\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let base = git(&["rev-parse", "--short", "HEAD"]);

        // Frontend-only commit (no restart-requiring files).
        std::fs::write(
            dir.join("crates/lucidos-app/src/main.ts"),
            "export const v = 2;\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "fix(chat): frontend only"]);
        let frontend_only = git(&["rev-parse", "--short", "HEAD"]);

        // Engine Rust commit (requires restart).
        std::fs::write(
            dir.join("crates/lucidos-engine/src/lib.rs"),
            "fn a() { 1; }\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "fix(engine): rust change"]);
        let engine_change = git(&["rev-parse", "--short", "HEAD"]);

        assert_eq!(
            probe_disk_relation(Some(&source), &frontend_only, &base).await,
            DiskRelation::NoEngineChange,
            "a clean peer rebuild after a frontend-only commit must not offer a Switch"
        );
        assert_eq!(
            probe_disk_relation(Some(&source), &engine_change, &base).await,
            DiskRelation::Upgrade,
            "a binary that includes a Rust change must offer a Switch"
        );
        assert_eq!(
            probe_disk_relation(Some(&source), &base, &frontend_only).await,
            DiskRelation::Older,
            "an older binary is still a downgrade"
        );
        // Dirty build on the frontend-only commit has uncommitted engine edits
        // that `git diff` cannot see, so it must remain an Upgrade.
        let dirty_frontend = format!("{frontend_only}-0badc0ffee123456");
        assert_eq!(
            probe_disk_relation(Some(&source), &dirty_frontend, &base).await,
            DiskRelation::Upgrade,
            "a dirty on-disk build cannot be skipped via clean-commit diff"
        );
        // Dirty running engine vs clean frontend-only disk build must also
        // stay an Upgrade (the running engine has uncommitted edits).
        let dirty_base = format!("{base}-0badc0ffee123456");
        assert_eq!(
            probe_disk_relation(Some(&source), &frontend_only, &dirty_base).await,
            DiskRelation::Upgrade,
            "a dirty running engine cannot skip a clean on-disk build via commit diff"
        );
        // Unknown commit or missing repo root fails safe to Upgrade.
        assert_eq!(
            probe_disk_relation(Some(&source), "deadbeef99", &base).await,
            DiskRelation::Upgrade
        );
        assert_eq!(
            probe_disk_relation(None, &frontend_only, &base).await,
            DiskRelation::Upgrade
        );

        // Moving a restart-requiring file into an ignored path must still
        // count as an engine change (--no-renames exposes the deleted source).
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(
            dir.join("migrations/001_init.sql"),
            "CREATE TABLE t (id INT);\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "add migration"]);
        let with_migration = git(&["rev-parse", "--short", "HEAD"]);

        std::fs::create_dir_all(dir.join("docs/archive")).unwrap();
        std::fs::rename(
            dir.join("migrations/001_init.sql"),
            dir.join("docs/archive/001_init.sql"),
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "archive migration"]);
        let archived_migration = git(&["rev-parse", "--short", "HEAD"]);

        assert_eq!(
            probe_disk_relation(Some(&source), &archived_migration, &with_migration).await,
            DiskRelation::Upgrade,
            "moving a migration to docs/ must still trigger a Switch"
        );
    }

    #[test]
    fn settle_ready_state_clears_equivalent_rebuild_without_hiding_real_ones() {
        assert_eq!(
            settle_ready_state(BuildState::ready_from(Some("head1".into())), false),
            BuildState::Idle
        );
        assert!(matches!(
            settle_ready_state(BuildState::ready_from(Some("head1".into())), true),
            BuildState::Ready { .. }
        ));
        let failed = BuildState::failed_with(BuildFailure::plain("boom".into()));
        assert_eq!(settle_ready_state(failed.clone(), false), failed);
    }

    /// The real git probe behind the direction check, against a throwaway repo:
    /// ancestor → `Some(true)`, the reverse → `Some(false)`, an unknown object →
    /// `None` (so an unresolvable id can't be mistaken for "provably older").
    #[tokio::test]
    async fn commit_is_strict_ancestor_reads_history_direction() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let source = super::BuildSource::from(dir.as_path());
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .expect("git runs in the test environment")
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        let first = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(dir.join("a.txt"), "two").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "second"]);
        let second = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();

        assert_eq!(
            commit_is_strict_ancestor(&source, &first, &second).await,
            Some(true),
            "the earlier commit IS a strict ancestor of the later one"
        );
        assert_eq!(
            commit_is_strict_ancestor(&source, &second, &first).await,
            Some(false),
            "the later commit is NOT an ancestor of the earlier one"
        );
        assert_eq!(
            commit_is_strict_ancestor(&source, &first, &first).await,
            Some(false),
            "a commit is not a STRICT ancestor of itself"
        );
        // The abbreviation trap. Build ids carry the SHORT sha while HEAD
        // arrives full, and `git merge-base --is-ancestor X X` exits 0. Without
        // the prefix-aware screen the same commit reads as provably older.
        assert_eq!(
            commit_is_strict_ancestor(&source, &second[..9], &second).await,
            Some(false),
            "the same commit abbreviated is still not a strict ancestor of itself"
        );
        assert_eq!(
            commit_is_strict_ancestor(&source, "0000000000000000000000000000000000000000", &second)
                .await,
            None,
            "an unknown object is indeterminate, never 'provably older'"
        );
    }

    /// The two halves of the group indexing have to agree: `slot()` is what
    /// tallies are counted into and `COMMIT_GROUP_ORDER` is what they are read
    /// back out as, so a kind counted at one index and emitted at another would
    /// silently attribute every `feat` to the wrong heading. The compiler
    /// already forces a new variant to answer `slot()`; this forces it into the
    /// order array at the matching position.
    #[test]
    fn every_group_reads_back_out_at_the_index_it_was_counted_into() {
        for (index, kind) in COMMIT_GROUP_ORDER.into_iter().enumerate() {
            assert_eq!(kind.slot(), index, "{kind:?} is misplaced in the order");
        }
    }

    /// The taxonomy: each conventional-commit type lands in the group the toast
    /// describes it under, the type tag is stripped, and the scope is kept as a
    /// lead-in so the line names its area.
    #[test]
    fn classify_commit_subject_maps_the_type_and_keeps_the_scope() {
        let cases = [
            (
                "feat(memory): one cache per user",
                CommitGroupKind::New,
                "memory: one cache per user",
            ),
            ("feat: no scope here", CommitGroupKind::New, "no scope here"),
            (
                "feat(api)!: a breaking one",
                CommitGroupKind::New,
                "api: a breaking one",
            ),
            (
                "fix(ui): the trash is sized by its ink",
                CommitGroupKind::Fixed,
                "ui: the trash is sized by its ink",
            ),
            (
                "style(triggers): the actions stack",
                CommitGroupKind::Improved,
                "triggers: the actions stack",
            ),
            (
                "perf: fewer probes",
                CommitGroupKind::Improved,
                "fewer probes",
            ),
            (
                "refactor: one writer",
                CommitGroupKind::Improved,
                "one writer",
            ),
            (
                "docs(plans): a plan",
                CommitGroupKind::Housekeeping,
                "plans: a plan",
            ),
            (
                "harden(ui): pinned",
                CommitGroupKind::Housekeeping,
                "ui: pinned",
            ),
        ];
        for (subject, kind, line) in cases {
            assert_eq!(
                classify_commit_subject(subject),
                (kind, line.to_string()),
                "{subject}"
            );
        }
    }

    /// A subject we could not classify keeps every word of itself. Stripping a
    /// tag we did not understand would lose information for nothing, and the
    /// commit that is hardest to categorize is often the interesting one.
    #[test]
    fn classify_commit_subject_leaves_an_unrecognized_subject_whole() {
        for subject in [
            "Merge branch 'main' into some-branch",
            "wip: an unknown type",
            "Revert \"feat(ui): a thing\"",
            "no colon at all",
            "Note to self: not a conventional type",
        ] {
            assert_eq!(
                classify_commit_subject(subject),
                (CommitGroupKind::Other, subject.to_string()),
                "{subject}"
            );
        }
    }

    /// Each group's list is capped so the toast stays glanceable, but the COUNTS
    /// are not: "and N more" is only honest if every commit was seen. The cap is
    /// PER GROUP, which is what stops a pile of doc commits from crowding out
    /// the one feature. Blank lines are dropped rather than counted, since an
    /// empty subject would both render as an empty bullet and inflate what the
    /// user is waiting for.
    #[test]
    fn group_commit_subjects_groups_and_caps_each_list_but_not_the_counts() {
        let mut log = String::new();
        for i in 1..=8 {
            log.push_str(&format!("fix: bug {i}\n"));
        }
        log.push_str("feat: the one feature\n");
        for i in 1..=4 {
            log.push_str(&format!("docs: page {i}\n"));
        }
        let parsed = group_commit_subjects(log.lines());

        assert_eq!(parsed.total, 13, "every commit counts toward the total");
        assert_eq!(
            parsed.total,
            parsed.groups.iter().map(|g| g.total).sum::<usize>(),
            "the headline count reconciles with the groups under it"
        );
        assert_eq!(
            parsed.groups.iter().map(|g| g.kind).collect::<Vec<_>>(),
            vec![
                CommitGroupKind::New,
                CommitGroupKind::Fixed,
                CommitGroupKind::Housekeeping,
            ],
            "listed in display order, and a group with nothing in it is omitted"
        );

        let fixed = &parsed.groups[1];
        assert_eq!(fixed.total, 8);
        assert_eq!(fixed.descriptions.len(), PENDING_COMMIT_DESCRIPTION_CAP);
        assert_eq!(
            fixed.descriptions[0], "bug 1",
            "git log order is preserved (newest first)"
        );
        assert_eq!(
            parsed.groups[0].descriptions,
            vec!["the one feature"],
            "the lone feature survives eight fixes ahead of it"
        );

        let housekeeping = &parsed.groups[2];
        assert_eq!(housekeeping.total, 4);
        assert!(
            housekeeping.descriptions.is_empty(),
            "housekeeping is counted, never listed"
        );

        // Blank and whitespace-only subjects are not commits.
        let ragged = group_commit_subjects(["fix: one", "", "   ", "fix: two"]);
        assert_eq!(ragged.total, 2);
        assert_eq!(ragged.groups[0].descriptions, vec!["one", "two"]);

        // A genuinely empty range is a real answer: zero, with nothing to list.
        let none = group_commit_subjects([]);
        assert_eq!(none.total, 0);
        assert!(none.groups.is_empty());
    }

    /// A ready version is its own reason to read the range. The confirm behind
    /// *Switch to new version* lists what the switch brings, and that state
    /// implies none of the other three: the build has finished, no peer is
    /// building, and a binary can differ from the running one while the source
    /// is level with HEAD.
    #[test]
    fn a_switch_on_offer_wants_the_range_on_its_own() {
        assert!(wants_pending_commits(false, false, false, true));
        // ...and an at-rest workspace still forks no git.
        assert!(!wants_pending_commits(false, false, false, false));
        // The three pre-existing reasons are unchanged.
        assert!(wants_pending_commits(true, false, false, false));
        assert!(wants_pending_commits(false, true, false, false));
        assert!(wants_pending_commits(false, false, true, false));
    }

    /// The distinction the whole field rests on: git saying "no commits" is
    /// `Some(total: 0)`, git failing to say anything is `None`. Collapsing the
    /// second into the first would tell the user nothing is coming while a build
    /// is running (`.claude/rules/rust.md`: unknown is never a no).
    #[test]
    fn classify_pending_commits_keeps_unknown_apart_from_none() {
        // A spawn failure or the git timeout is unknowable, so it is no verdict.
        assert_eq!(
            classify_pending_commits(Err("git log timed out after 30s".to_string())),
            None
        );
    }

    /// Elapsed exists exactly while a build does, so the toast cannot show a
    /// timer for work that is not running.
    #[test]
    fn build_state_reports_elapsed_only_while_building() {
        assert!(BuildState::building_now().elapsed().is_some());
        assert!(BuildState::Idle.elapsed().is_none());
        assert!(BuildState::ready_from(None).elapsed().is_none());
        assert!(
            BuildState::failed_with(BuildFailure::plain("error: boom".into()))
                .elapsed()
                .is_none()
        );
        assert_eq!(BuildState::building_now().as_wire(), "building");
        // The verified HEAD is internal bookkeeping; the wire state stays ready.
        assert_eq!(BuildState::ready_from(None).as_wire(), "ready");
        assert_eq!(
            BuildState::ready_from(Some("head1".into())).as_wire(),
            "ready"
        );
    }

    /// The real range against a throwaway repo, landed the way Apply lands: the
    /// branch merges the trunk in, then the trunk fast-forwards. The served
    /// client's commit decides: what it carries is left out, everything else
    /// since the running commit is listed. No MERGE subject is listed, and an
    /// unresolvable range is UNKNOWN.
    #[tokio::test]
    async fn pending_commits_leave_out_what_the_served_client_carries() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let source = super::BuildSource::from(dir.as_path());
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .expect("git runs in the test environment")
        };
        let stdout = |args: &[&str]| {
            String::from_utf8(git(args).stdout)
                .unwrap()
                .trim()
                .to_string()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "running: the version in use"]);
        let running = stdout(&["rev-parse", "HEAD"]);
        // `init.defaultBranch` is the user's config, so read the trunk's name.
        let trunk = stdout(&["symbolic-ref", "--short", "HEAD"]);
        let apply = |branch: &str, base: &str, commits: &[(&str, &str)]| {
            git(&["checkout", "-q", "-b", branch, base]);
            for (subject, file) in commits {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, subject).unwrap();
                git(&["add", "."]);
                git(&["commit", "-qm", subject]);
            }
            git(&["merge", "-q", "--no-edit", &trunk]);
            git(&["checkout", "-q", &trunk]);
            git(&["merge", "-q", "--ff-only", branch]);
        };
        apply(
            "a",
            &running,
            &[("feat(ui): live, landed before any engine change", "app.tsx")],
        );
        // INV-A lets the served client advance to here, and no further.
        let served = stdout(&["rev-parse", "HEAD"]);
        assert_eq!(
            compatible_served_commit(&running, &served, &source).await,
            Some(served.clone()),
            "a frontend-only landing can count as served"
        );
        apply(
            "b",
            &running,
            &[("fix(engine): the engine change", "src/lib.rs")],
        );
        apply(
            "c",
            &running,
            &[("feat(ui): held behind the engine change", "app2.tsx")],
        );
        apply(
            "d",
            &trunk,
            &[
                ("feat(ui): a frontend step", "app3.tsx"),
                ("feat: the newer one", "src/new.rs"),
            ],
        );

        // The served commit arrives as the snapshot's stamp, the way the
        // engine reads it.
        let snapshot = dir.join("snapshot");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(
            snapshot.join(crate::codegen_inputs::SOURCE_COMMIT_FILE),
            format!("{served}\n"),
        )
        .unwrap();
        let stamped = crate::engine::frontend_snapshot::read_source_commit(&snapshot);
        assert_eq!(stamped.as_deref(), Some(served.as_str()));
        let commits = pending_commits_since(&running, stamped.as_deref(), &source)
            .await
            .expect("a resolvable range is a real answer");
        assert_eq!(
            commits.total, 4,
            "the engine change and every landing after it wait for the switch; \
             the served frontend commit and the merges do not"
        );
        let group = |kind| {
            commits
                .groups
                .iter()
                .find(|g| g.kind == kind)
                .unwrap_or_else(|| panic!("{kind:?} group is present"))
        };
        // Sorted: commits made within one second share a date, so `git log`
        // order between them is not fixed.
        let mut new = group(CommitGroupKind::New).descriptions.clone();
        new.sort();
        assert_eq!(
            new,
            vec![
                "the newer one",
                "ui: a frontend step",
                "ui: held behind the engine change"
            ],
            "a frontend commit landed after the engine change waits for the switch"
        );
        assert_eq!(
            group(CommitGroupKind::Fixed).descriptions,
            vec!["engine: the engine change"]
        );
        assert!(
            !commits
                .groups
                .iter()
                .flat_map(|g| g.descriptions.iter())
                .any(|d| d.contains("Merge branch")),
            "no merge subject reaches the toast"
        );

        // The served client never advanced (a failed rebuild, or no served
        // commit known): the frontend commit is listed too.
        for served in [Some(running.as_str()), None] {
            let all = pending_commits_since(&running, served, &source).await;
            assert_eq!(all.map(|c| c.total), Some(5), "served {served:?}");
        }

        // Running at HEAD: a real, empty answer.
        let head = stdout(&["rev-parse", "HEAD"]);
        assert_eq!(
            compatible_served_commit(&running, &head, &source).await,
            None,
            "a commit past an engine change never counts as served"
        );
        // A snapshot stamped past the engine change: a client for the new
        // engine. The switch still brings the engine change, so all five show.
        let past_engine = pending_commits_since(&running, Some(&head), &source).await;
        assert_eq!(
            past_engine.map(|c| c.total),
            Some(5),
            "an engine change is never left out as already served"
        );
        let level = pending_commits_since(&head, Some(&head), &source).await;
        assert_eq!(level.map(|c| c.total), Some(0), "nothing to bring");

        // A range git refuses (unknown object) exits non-zero: unknown, not empty.
        assert_eq!(
            pending_commits_since("0000000000000000000000000000000000000000", None, &source).await,
            None,
            "a range git cannot resolve says nothing about what is pending"
        );
    }

    #[test]
    fn failed_build_supersession_requires_positive_proof() {
        use super::{failed_build_supersession, FailedBuildSupersession};

        // Positive proof that the running engine already covers HEAD.
        assert_eq!(
            failed_build_supersession(true, false, None),
            Some(FailedBuildSupersession::RunningCoversHead)
        );
        assert_eq!(
            failed_build_supersession(true, false, Some(false)),
            Some(FailedBuildSupersession::RunningCoversHead)
        );

        // Peer or manual build published an upgrade that covers HEAD.
        assert_eq!(
            failed_build_supersession(false, true, Some(true)),
            Some(FailedBuildSupersession::DiskCoversHead)
        );

        // Older upgrade already sat on disk, then a newer HEAD failed to build.
        assert_eq!(failed_build_supersession(false, true, Some(false)), None);
        assert_eq!(failed_build_supersession(false, true, None), None);

        // No upgrade binary on disk yet, or unknown git probe.
        assert_eq!(failed_build_supersession(false, false, Some(true)), None);
        assert_eq!(failed_build_supersession(false, false, None), None);
    }

    #[test]
    fn clear_failed_build_state_only_replaces_failed() {
        use super::clear_failed_build_state_in;
        use std::sync::RwLock;

        let failed = RwLock::new(BuildState::failed_with(BuildFailure::plain(
            "error[E0425]".into(),
        )));
        assert!(clear_failed_build_state_in(&failed));
        assert_eq!(*failed.read().unwrap(), BuildState::Idle);
        assert!(!clear_failed_build_state_in(&failed));

        for active in [
            BuildState::building_now(),
            BuildState::Verifying,
            BuildState::ready_from(Some("abc".into())),
            BuildState::Idle.with_deferral(),
        ] {
            let wire = active.as_wire();
            let slot = RwLock::new(active);
            assert!(
                !clear_failed_build_state_in(&slot),
                "must not clobber {wire}"
            );
            assert_eq!(slot.read().unwrap().as_wire(), wire);
        }
    }

    #[tokio::test]
    async fn peer_build_covering_head_supersedes_stale_failed_build() {
        use super::{failed_build_supersession_in_repo, FailedBuildSupersession};

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let source = super::BuildSource::from(dir.as_path());
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);

        let commit_file = |rel: &str, body: &str| {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            git(&["add", rel]);
            git(&["commit", "-m", "step"]);
            git(&["rev-parse", "HEAD"])
        };

        let older_disk = commit_file("crates/lucidos-engine/src/a.rs", "fn a() {}\n");
        let fixed_head = commit_file("crates/lucidos-engine/src/a.rs", "fn a() { 1; }\n");
        let frontend_head = commit_file("crates/lucidos-app/src/a.ts", "export const x = 1;\n");

        let fixed_short = &fixed_head[..10];
        let older_short = &older_disk[..10];

        // Peer built exact HEAD: stale failure is superseded.
        assert_eq!(
            failed_build_supersession_in_repo(
                false,
                true,
                Some(fixed_short),
                Some(&fixed_head),
                &source,
            )
            .await,
            Some(FailedBuildSupersession::DiskCoversHead)
        );

        // Peer built `fixed_head`, then a frontend-only commit landed: still covered.
        assert_eq!(
            failed_build_supersession_in_repo(
                false,
                true,
                Some(fixed_short),
                Some(&frontend_head),
                &source,
            )
            .await,
            Some(FailedBuildSupersession::DiskCoversHead)
        );

        // Older upgrade on disk while HEAD has a newer Rust change: failure stands.
        assert_eq!(
            failed_build_supersession_in_repo(
                false,
                true,
                Some(older_short),
                Some(&fixed_head),
                &source,
            )
            .await,
            None
        );

        // No upgrade on disk yet: failure stands.
        assert_eq!(
            failed_build_supersession_in_repo(
                false,
                false,
                Some(fixed_short),
                Some(&fixed_head),
                &source,
            )
            .await,
            None
        );

        // Unknown / unresolvable disk id: failure stands.
        assert_eq!(
            failed_build_supersession_in_repo(
                false,
                true,
                Some("0000000000"),
                Some(&fixed_head),
                &source,
            )
            .await,
            None
        );

        // Positive proof that running engine already covers HEAD: superseded.
        assert_eq!(
            failed_build_supersession_in_repo(true, false, None, None, &source).await,
            Some(FailedBuildSupersession::RunningCoversHead)
        );
    }
}
