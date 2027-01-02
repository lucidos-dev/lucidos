//! The engine side of the shared build-watch: its state on every device, the
//! Restart build-watch request and the OK acknowledgement.
//!
//! The state derives from `.build-watch/` on a 10 s task with no version gate,
//! so a restart settles in e2e as in production (`frontend_tasks.rs`). Only a
//! plain stop notice keeps the version gate, as it had before restarts.

use super::build_watch_restart::{
    self as restart, decide, derive, read_record, same_inputs, timed_out, with_record, Derived,
    FirstBuild, LeaderState, Observation, Readiness, Step, TimingOut, WatcherMatch,
};
use super::engine_version::{
    BuildWatchRestart, EngineVersionExt, FrontendBuildWatch, VersionTracking,
};
use super::event_bus::{BusEvent, SystemEvent};
use super::frontend_refresh::{
    read_build_watch_exit_cause, BuildWatchState, BuildWatchTracker, BUILD_WATCH_IDENTITY,
};
use super::service::boot_service;
use super::LucidosEngine;
use lucidos_core::engine::thread_events::MessageOrigin;
use lucidos_owner_lock::{build_watch, OwnerLock};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The scripts this module runs, relative to the app directory.
const BUILD_WATCH_START: &str = "../../scripts/build-watch-start.sh";
const BUILD_WATCH_STOP: &str = "../../scripts/build-watch-stop.sh";

const IDENTITY_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(60);

/// An app folder whose build-watch scripts this engine may run.
///
/// INVARIANT: That is a folder of a source store, or the harness's own checkout
/// for its pinned engine. Agents can write the scripts of any other checkout.
#[derive(Clone, Debug)]
pub(crate) struct WatchedApp(PathBuf);

impl WatchedApp {
    pub(crate) fn at(app: &Path, tracking: VersionTracking) -> Option<Self> {
        let protected = lucidos_home::source_builds::store_holding(app).is_some();
        (protected || tracking == VersionTracking::PinnedToBuild).then(|| Self(app.to_path_buf()))
    }

    /// Run one of the scripts, named relative to the app folder.
    ///
    /// INVARIANT: It starts in the app folder. The workspace is agent-writable,
    /// and an interpreter loads modules from the folder it starts in.
    pub(crate) fn script(&self, script: &str) -> std::io::Result<tokio::process::Command> {
        let mut cmd = tokio::process::Command::from(lucidos_home::programs::system("bash")?);
        cmd.arg(self.0.join(script))
            .current_dir(&self.0)
            .stdin(std::process::Stdio::null());
        Ok(cmd)
    }

    /// [`Self::script`] for one that needs the system's own tools alone. It runs
    /// outside the sandbox, so it finds none that an agent can replace.
    pub(crate) fn system_script(&self, script: &str) -> std::io::Result<tokio::process::Command> {
        let mut cmd = self.script(script)?;
        cmd.env("PATH", lucidos_home::programs::fixed_path());
        Ok(cmd)
    }
}

impl std::ops::Deref for WatchedApp {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

/// The app folder of the build-watch that this engine's frontend comes from.
fn build_watch_app(engine: &LucidosEngine) -> Option<WatchedApp> {
    let boot = boot_service(engine);
    let app = boot.served_frontend_source.get()?.parent()?;
    let watched = app.join(build_watch::SCRIPT).is_file();
    WatchedApp::at(app, boot.version_tracking).filter(|_| watched)
}

/// One answer from the identity helper, or none when it could not run in time.
async fn identity(app: &WatchedApp, args: &[&std::ffi::OsStr]) -> Option<String> {
    let mut helper = app.system_script(BUILD_WATCH_IDENTITY).ok()?;
    helper
        .args(args)
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(IDENTITY_TIMEOUT, helper.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        }
        _ => None,
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Which build `dist/` holds. In a store `dist` is a link to a folder that never
/// changes, so the marker sits beside it.
fn published_marker(app: &Path) -> PathBuf {
    if app.join("dist").is_symlink() {
        build_watch::dir(app).join("published")
    } else {
        app.join("dist/.published")
    }
}

/// What `.build-watch/` and `dist/` show now. `watcher` is a restart's
/// recorded watcher, checked against its start token.
pub(crate) async fn observe(app: &WatchedApp, watcher: Option<(u32, &str)>) -> Observation {
    let dir = build_watch::dir(app);
    let dir_arg = dir.as_os_str();
    let leader = identity(app, &["state".as_ref(), dir_arg])
        .await
        .map_or(LeaderState::Unknown, |state| LeaderState::parse(&state));
    let readiness = identity(app, &["ready".as_ref(), dir_arg])
        .await
        .map_or(Readiness::Waiting, |ready| Readiness::parse(&ready));
    let leads = leader == LeaderState::Alive;
    let pid_file = read_trimmed(&dir.join("pid")).and_then(|pid| pid.parse().ok());
    let leader_pid = pid_file.filter(|_| leads);
    let leader_token = leads
        .then(|| read_trimmed(&dir.join("pid.start")))
        .flatten();
    let first_build = std::fs::read_to_string(dir.join("first-build.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<FirstBuild>(&text).ok());
    let watcher = match watcher {
        Some((pid, token)) => {
            let pid_arg = pid.to_string();
            let probe = identity(app, &["token".as_ref(), pid_arg.as_ref()]).await;
            WatcherMatch::from_probe(probe.as_deref(), token, pid, leader, pid_file)
        }
        None => WatcherMatch::Unknown,
    };
    Observation {
        leader,
        leader_pid,
        leader_token,
        readiness,
        first_build,
        published: read_trimmed(&published_marker(app)),
        dist_servable: app.join("dist/index.html").is_file(),
        stop_id: restart::stop_id(&dir),
        watcher,
    }
}

/// Put the last good `dist/` back when a watcher died between the publish
/// renames. It holds `watch.lock` through the rename, so no new watcher can
/// publish meanwhile, and does nothing while a watcher owns `dist/`.
pub(crate) fn restore_last_good_dist(app: &Path) {
    let dist = app.join("dist");
    let prev = app.join("dist.prev");
    if dist.join("index.html").is_file() || !prev.join("index.html").is_file() {
        return;
    }
    let Ok(Some(lock)) = OwnerLock::try_acquire(&build_watch::watch_lock_path(app)) else {
        return;
    };
    if !dist.exists() {
        match std::fs::rename(&prev, &dist) {
            Ok(()) => crate::log_legacy!("[BuildWatch] restored the last good dist/"),
            Err(e) => crate::log_legacy!("[BuildWatch] could not restore dist/: {e}"),
        }
    }
    drop(lock);
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(std::io::Error::other)?
}

/// Run the stop on a restart's own recorded watcher. Returns whether a
/// process outside the record still holds the lock.
async fn stop_restart_watcher(app: &WatchedApp, pid: u32, token: &str) -> bool {
    let mut stop = match app.system_script(BUILD_WATCH_STOP) {
        Ok(stop) => stop,
        Err(e) => {
            crate::log_legacy!("[BuildWatch] could not run the stop: {e}");
            return false;
        }
    };
    stop.arg(build_watch::dir(app))
        .arg(pid.to_string())
        .arg(token)
        .kill_on_drop(true);
    match tokio::time::timeout(STOP_TIMEOUT, stop.output()).await {
        Ok(Ok(out)) => {
            let report = String::from_utf8_lossy(&out.stderr);
            !out.status.success() && report.contains("lock still held")
        }
        Ok(Err(e)) => {
            crate::log_legacy!("[BuildWatch] could not run the stop: {e}");
            false
        }
        Err(_) => {
            crate::log_legacy!("[BuildWatch] the stop did not finish in time");
            false
        }
    }
}

/// Settle an unsettled restart, if this tick can. Every engine on the checkout
/// runs this, and the record's lock lets exactly one write each outcome.
pub(crate) async fn settle_restart(app: &WatchedApp) -> std::io::Result<()> {
    let dir = build_watch::dir(app);
    let Some(seen) = read_record(&dir).filter(|record| record.unsettled()) else {
        return Ok(());
    };
    let watcher = seen.watcher_pid.zip(seen.watcher_started_at.clone());
    let obs = observe(app, watcher.as_ref().map(|(pid, t)| (*pid, t.as_str()))).await;
    let now_ms = crate::engine::now_epoch_millis();
    let step = {
        let (dir, seen, obs) = (dir.clone(), seen.clone(), obs.clone());
        blocking(move || {
            with_record(&dir, |record| {
                let Some(current) = record.as_mut().filter(|r| r.unsettled()) else {
                    return Step::Wait;
                };
                if !same_inputs(&seen, current) {
                    return Step::Wait;
                }
                let step = decide(current, &obs, now_ms);
                match &step {
                    Step::Settle(outcome) => current.outcome = Some(outcome.clone()),
                    Step::ClaimTimeout => {
                        current.timing_out = Some(TimingOut {
                            claimed_at_ms: now_ms,
                        })
                    }
                    Step::Wait => {}
                }
                step
            })
        })
        .await?
    };
    if step != Step::ClaimTimeout {
        return Ok(());
    }
    let own_watcher = watcher.filter(|(pid, _)| obs.leader_pid.is_none_or(|leader| leader == *pid));
    let lock_still_held = match &own_watcher {
        Some((pid, token)) => stop_restart_watcher(app, *pid, token).await,
        None => false,
    };
    let after = observe(app, None).await;
    let settled_at = crate::engine::now_epoch_millis();
    blocking(move || {
        with_record(&dir, |record| {
            if let Some(current) = record
                .as_mut()
                .filter(|r| r.unsettled() && r.timing_out.is_some())
            {
                current.outcome = Some(timed_out(lock_still_held, &after, settled_at));
            }
        })
    })
    .await
}

/// Spawn the start script for a new restart, in its own process group. A
/// signal to the engine's group then never reaches it or its watcher.
fn spawn_start(app: &WatchedApp, restart: &BuildWatchRestart) {
    let now_ms = crate::engine::now_epoch_millis();
    let wait_secs = ((restart.deadline_ms - now_ms) / 1000).max(1);
    let mut start = match app.script(BUILD_WATCH_START) {
        Ok(start) => start,
        Err(e) => {
            let id = &restart.restart_id;
            crate::log_legacy!("[BuildWatch] restart {id}: the start script did not start: {e}");
            return;
        }
    };
    start
        .arg(&**app)
        .env("LUCIDOS_BUILD_WATCH_RESTART_ID", &restart.restart_id)
        .env("LUCIDOS_BUILD_WATCH_WAIT_SECS", wait_secs.to_string())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    if let Some(cli_dir) = lucidos_engine::runtime::lucidos_cli::lucidos_cli_dir() {
        start.env(
            "LUCIDOS_CLI_BIN",
            cli_dir.join(lucidos_engine::runtime::lucidos_cli::LUCIDOS_BIN_NAME),
        );
    }
    let restart_id = restart.restart_id.clone();
    match start.spawn() {
        Ok(child) => {
            tokio::spawn(async move {
                match child.wait_with_output().await {
                    Ok(out) => crate::log_legacy!(
                        "[BuildWatch] restart {restart_id}: the start script exited {} ({}{})",
                        out.status,
                        String::from_utf8_lossy(&out.stdout).trim(),
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                    Err(e) => {
                        crate::log_legacy!("[BuildWatch] restart {restart_id}: wait failed: {e}")
                    }
                }
            });
        }
        Err(e) => crate::log_legacy!(
            "[BuildWatch] restart {restart_id}: could not run the start script: {e}"
        ),
    }
}

/// The notice a derived state shows, before acks. `stop` is the stop report
/// once its grace passed and the version gate allows it.
pub(crate) fn notice_for(
    derived: Derived,
    stop: Option<(i64, Option<String>)>,
    stop_id: &str,
) -> Option<FrontendBuildWatch> {
    match derived {
        Derived::Running => None,
        Derived::Stopped => stop.map(|(since_ms, cause)| FrontendBuildWatch::Stopped {
            notice_id: format!("stop:{stop_id}"),
            since_ms,
            cause,
            acknowledged: false,
        }),
        Derived::Restarting {
            restart_id,
            deadline_ms,
        } => Some(FrontendBuildWatch::Restarting {
            restart_id,
            deadline_ms,
        }),
        Derived::FirstBuildFailed { restart_id } => Some(FrontendBuildWatch::FirstBuildFailed {
            notice_id: format!("restart:{restart_id}"),
            restart_id,
            acknowledged: false,
        }),
        Derived::RestartFailed { restart_id, reason } => Some(FrontendBuildWatch::RestartFailed {
            notice_id: format!("restart:{restart_id}"),
            restart_id,
            reason,
            acknowledged: false,
        }),
    }
}

#[async_trait::async_trait]
pub(crate) trait BuildWatchExt {
    async fn track_build_watch(&self, tracker: &mut BuildWatchTracker);
    async fn build_watch_notice_acknowledged(&self, notice_id: &str) -> bool;
    async fn publish_build_watch(&self, next: Option<FrontendBuildWatch>);
    async fn request_build_watch_restart(
        &self,
        actor: MessageOrigin,
    ) -> Result<Option<BuildWatchRestart>, String>;
    async fn acknowledge_build_watch_notice(
        &self,
        notice_id: String,
        actor: MessageOrigin,
    ) -> Result<(), String>;
    fn build_watch_log_path(&self) -> Option<PathBuf>;
}

#[async_trait::async_trait]
impl BuildWatchExt for LucidosEngine {
    async fn track_build_watch(&self, tracker: &mut BuildWatchTracker) {
        let Some(app) = build_watch_app(self) else {
            return;
        };
        if !build_watch::dir(&app).is_dir() {
            return;
        }
        {
            let app = app.clone();
            let _ = tokio::task::spawn_blocking(move || restore_last_good_dist(&app)).await;
        }
        if let Err(e) = settle_restart(&app).await {
            crate::log_legacy!("[BuildWatch] could not settle the restart: {e}");
        }
        let obs = observe(&app, None).await;
        let derived = derive(read_record(&build_watch::dir(&app)).as_ref(), &obs);
        let state = match (&derived, obs.leader) {
            (Derived::Stopped, _) => BuildWatchState::Stopped,
            (_, LeaderState::Unknown) => BuildWatchState::Unknown,
            _ => BuildWatchState::Running,
        };
        let cause = (state == BuildWatchState::Stopped)
            .then(|| read_build_watch_exit_cause(&app.join("dist")))
            .flatten();
        let now_ms = crate::engine::now_epoch_millis();
        let stop = tracker
            .observe(state, Instant::now(), now_ms, cause)
            .filter(|_| self.newer_version_visible())
            .map(|report| (report.since_ms, report.cause));
        let mut next = notice_for(derived, stop, &obs.stop_id);
        if let Some(notice) = next.as_mut() {
            if let Some(id) = notice.notice_id() {
                if self.build_watch_notice_acknowledged(id).await {
                    notice.acknowledge();
                }
            }
        }
        self.publish_build_watch(next).await;
    }

    async fn build_watch_notice_acknowledged(&self, notice_id: &str) -> bool {
        let found = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM events \
             WHERE event_type = 'FrontendBuildWatchNoticeAcknowledged' \
             AND payload->'data'->>'notice_id' = $1)",
        )
        .bind(notice_id)
        .fetch_one(&self.pool)
        .await;
        match found {
            Ok(found) => found,
            Err(e) => {
                crate::log_legacy!("[BuildWatch] could not read the notice acks: {e}");
                false
            }
        }
    }

    async fn publish_build_watch(&self, next: Option<FrontendBuildWatch>) {
        {
            let mut current = boot_service(self).frontend_build_watch.lock().unwrap();
            if *current == next {
                return;
            }
            *current = next;
        }
        self.event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::FrontendBuildWatchStateChanged {
                    sent_at_ms: crate::engine::now_epoch_millis(),
                }),
                "[BuildWatch] FrontendBuildWatchStateChanged",
            )
            .await;
    }

    async fn request_build_watch_restart(
        &self,
        actor: MessageOrigin,
    ) -> Result<Option<BuildWatchRestart>, String> {
        let Some(app) = build_watch_app(self) else {
            return Ok(None);
        };
        let dir = build_watch::dir(&app);
        let workspace = self.workspace_path().display().to_string();
        let now_ms = crate::engine::now_epoch_millis();
        let (restart, created) = blocking(move || {
            std::fs::create_dir_all(&dir)?;
            restart::request(&dir, &workspace, now_ms)
        })
        .await
        .map_err(|e| format!("could not record the restart: {e}"))?;
        if created {
            spawn_start(&app, &restart);
        }
        self.event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::FrontendBuildWatchRestartRequested {
                    restart_id: restart.restart_id.clone(),
                    actor: Some(actor),
                }),
                "[BuildWatch] FrontendBuildWatchRestartRequested",
            )
            .await;
        self.publish_build_watch(Some(FrontendBuildWatch::Restarting {
            restart_id: restart.restart_id.clone(),
            deadline_ms: restart.deadline_ms,
        }))
        .await;
        Ok(Some(restart))
    }

    async fn acknowledge_build_watch_notice(
        &self,
        notice_id: String,
        actor: MessageOrigin,
    ) -> Result<(), String> {
        self.event_bus
            .emit(BusEvent::System(
                SystemEvent::FrontendBuildWatchNoticeAcknowledged {
                    notice_id: notice_id.clone(),
                    actor: Some(actor),
                },
            ))
            .await
            .map_err(|e| format!("could not save the acknowledgement: {e}"))?;
        let next = {
            let current = boot_service(self).frontend_build_watch.lock().unwrap();
            current.clone().map(|mut notice| {
                if notice.notice_id() == Some(notice_id.as_str()) {
                    notice.acknowledge();
                }
                notice
            })
        };
        self.publish_build_watch(next).await;
        Ok(())
    }

    fn build_watch_log_path(&self) -> Option<PathBuf> {
        build_watch_app(self).map(|app| build_watch::dir(&app).join("log"))
    }
}

#[cfg(test)]
#[path = "build_watch_tracking_tests.rs"]
mod tests;
