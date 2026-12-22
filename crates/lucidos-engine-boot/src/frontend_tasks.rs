use crate::engine::build_watch_tracking::BuildWatchExt;
use crate::engine::engine_version::EngineVersionExt;
use crate::engine::frontend_preview::{reap_orphaned_preview, FrontendPreviewExt};
use crate::engine::frontend_refresh::{BuildWatchTracker, FrontendRefreshExt};
use lucidos_engine::{runtime, LucidosEngine};
use std::sync::Arc;
use std::time::Duration;

const SERVED_FRONTEND_SYNC_INTERVAL: Duration = Duration::from_secs(10);

const BUILD_WATCH_TRACKING_INTERVAL: Duration = Duration::from_secs(10);

const LIVENESS_INTERVAL: Duration = Duration::from_secs(60);

pub fn spawn_served_frontend_sync(engine: Arc<LucidosEngine>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if runtime::is_packaged() {
            return;
        }
        let mut ticker = tokio::time::interval(SERVED_FRONTEND_SYNC_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            engine.sync_served_frontend_if_safe().await;
            engine.start_deferred_build_if_admitted().await;
            engine.self_heal_engine_version_if_needed().await;
        }
    })
}

/// Track the shared build-watch on its own task, so a slow served-frontend
/// sync never delays a restart's settle. No version gate applies here.
pub fn spawn_build_watch_tracking(engine: Arc<LucidosEngine>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if runtime::is_packaged() {
            return;
        }
        let mut tracker = BuildWatchTracker::default();
        let mut ticker = tokio::time::interval(BUILD_WATCH_TRACKING_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            engine.track_build_watch(&mut tracker).await;
        }
    })
}

pub fn init_frontend_preview(engine: Arc<LucidosEngine>) {
    if runtime::is_packaged() {
        return;
    }
    reap_orphaned_preview(engine.workspace_path());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(LIVENESS_INTERVAL).await;
            engine.reconcile_frontend_preview().await;
        }
    });
}

#[cfg(test)]
mod guard_tests {
    #[test]
    fn frontend_tick_syncs_before_admitting_deferred_builds_and_self_healing() {
        let source = include_str!("frontend_tasks.rs");
        let call = |method| source.find(&format!("engine.{method}().await")).unwrap();
        let sync = call("sync_served_frontend_if_safe");
        let admit = call("start_deferred_build_if_admitted");
        let heal = call("self_heal_engine_version_if_needed");
        assert!(sync < admit && admit < heal);
    }
}
