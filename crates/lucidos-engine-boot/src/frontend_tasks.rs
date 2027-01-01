use crate::engine::build_watch_tracking::BuildWatchExt;
use crate::engine::checkout_refresh::CheckoutRefresh;
use crate::engine::engine_version::EngineVersionExt;
use crate::engine::frontend_preview::{reap_orphaned_preview, FrontendPreviewExt};
use crate::engine::frontend_refresh::{BuildWatchTracker, FrontendRefreshExt};
use crate::engine::store_frontend::StoreFrontend;
use lucidos_core::engine::worktree_provision::setup_sandbox;
use lucidos_engine::{runtime, LucidosEngine};
use std::sync::Arc;
use std::time::Duration;

const SERVED_FRONTEND_SYNC_INTERVAL: Duration = Duration::from_secs(10);

const STORE_UPKEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Old frontends cost only disk, so they can wait.
const UPKEEPS_PER_CLEANUP: u32 = 10;

const MAIN_REVIEW_INTERVAL: Duration = Duration::from_secs(10);

/// A commit that waits is judged again now and then, since origin can answer
/// later and the owner can repair the checkout.
const LOOKS_PER_RECHECK: u32 = 6;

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

/// Refresh what the checkout holds from the store, and remove the store's old
/// frontends. Every engine of the store may do it, and the locks let one at a
/// time.
pub fn spawn_store_upkeep(engine: Arc<LucidosEngine>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if runtime::is_packaged() {
            return;
        }
        let mut refresh = CheckoutRefresh::default();
        for upkeep in (1..=UPKEEPS_PER_CLEANUP).cycle() {
            tokio::time::sleep(STORE_UPKEEP_INTERVAL).await;
            let Some(frontend) = StoreFrontend::current() else {
                continue;
            };
            if let Ok(checkout) = crate::paths::repo_root() {
                if let Some(due) = refresh.due(&frontend, &checkout).await {
                    let sandbox = setup_sandbox(engine.pool(), engine.workspace_path()).await;
                    refresh.run(due, sandbox.as_ref()).await;
                }
            }
            if upkeep != UPKEEPS_PER_CLEANUP {
                continue;
            }
            if let Err(e) = frontend.clean_up().await {
                lucidos_engine::log_legacy!("[Frontend] could not remove old frontends: {e}");
            }
        }
    })
}

/// Notice a commit that Lucidos did not land, and ask about it. No Apply and no
/// build settles such a commit.
pub fn spawn_main_review(engine: Arc<LucidosEngine>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if runtime::is_packaged() {
            return;
        }
        for look in (0..LOOKS_PER_RECHECK).cycle() {
            tokio::time::sleep(MAIN_REVIEW_INTERVAL).await;
            if crate::engine::owner_message::main_needs_settling(look == 0).await {
                engine.settle_source_main().await;
            }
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
