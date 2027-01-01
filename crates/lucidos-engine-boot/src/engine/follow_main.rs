use lucidos_core::core::prefs;
use lucidos_core::engine::event_bus::{BusEvent, SystemEvent};
use lucidos_core::engine::git_ops::{follow_origin_main, FollowOutcome, LandingOrder, MAIN_LOCKS};
use lucidos_core::engine::thread_events::landing_lane::LandingSetting;
use lucidos_core::log_legacy;
use lucidos_engine::engine::ports::landing::{any_handed_off, LaneSnapshot};
use lucidos_engine::engine::LucidosEngine;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

#[doc(hidden)]
pub use async_trait::async_trait;

pub async fn follow_source_main(repo_root: &Path) -> FollowOutcome {
    follow_origin_main(&MAIN_LOCKS, repo_root).await
}

#[async_trait]
pub trait FollowHost: Send + Sync + 'static {
    fn follow_repo(&self) -> &Path;
    async fn follow_interval(&self) -> Duration;
    async fn automatic_builds_enabled(&self) -> bool;
    async fn landing_order(&self) -> LandingOrder;
    fn follow_nudge(&self) -> &Notify;
    /// INVARIANT: Whether a change of this workspace waits for another host to land it.
    /// No nudge is promised for its landing, so the follow task asks sooner.
    async fn changes_handed_off(&self) -> bool;
    fn origin_answered(&self);
    async fn start_build(self: &Arc<Self>);
    async fn follow_refused(&self, reason: String);
    /// INVARIANT: Record that `main` followed `origin`, which the main check reads as a
    /// landing.
    async fn main_followed(&self, from: String, to: String);
    /// INVARIANT: Runs before a build starts, which compiles trusted `main` only.
    async fn settle_main(&self);
    /// INVARIANT: An origin-isolated e2e engine never runs `follow_main`.
    fn is_origin_isolated(&self) -> bool {
        false
    }
}

/// INVARIANT: Under Another host every waiting change counts, since origin can fail before
/// the hand-off is recorded. Under Here only a recorded hand-off does.
async fn waits_for_another_host(pool: &sqlx::PgPool, lane: &LaneSnapshot) -> bool {
    if lane.setting == LandingSetting::AnotherHost {
        return !lane.waiting.is_empty();
    }
    handoff_recorded(pool, lane).await
}

async fn handoff_recorded(pool: &sqlx::PgPool, lane: &LaneSnapshot) -> bool {
    any_handed_off(pool, &lane.waiting)
        .await
        .unwrap_or_else(|error| {
            log_legacy!("[FollowMain] could not read the hand-offs: {}", error);
            false
        })
}

#[async_trait]
impl FollowHost for LucidosEngine {
    fn follow_repo(&self) -> &Path {
        self.repo_root()
    }

    async fn follow_interval(&self) -> Duration {
        let minutes = prefs::FOLLOW_MAIN_INTERVAL_MINUTES.read(self.pool()).await;
        Duration::from_secs_f64(minutes * 60.0)
    }

    async fn automatic_builds_enabled(&self) -> bool {
        self.automatic_source_builds_enabled().await
    }

    async fn landing_order(&self) -> LandingOrder {
        match self.landing_setting().await {
            Ok(LandingSetting::AnotherHost) => LandingOrder::OriginFirst,
            // INVARIANT: An atomic push can land on origin even if its response is lost.
            // Keep following main while a remote member awaits reconciliation.
            Ok(_) if !self.landing_lane_snapshot().remote_members.is_empty() => {
                LandingOrder::OriginFirst
            }
            // INVARIANT: Another host lands a handed-off change on origin, so this one
            // follows origin until it does, even after a switch to Here. The snapshot's
            // setting can lag that switch, so only a recorded hand-off counts.
            Ok(_) if handoff_recorded(self.pool(), &self.landing_lane_snapshot()).await => {
                LandingOrder::OriginFirst
            }
            Ok(_) => LucidosEngine::landing_order(self).await,
            Err(error) => LandingOrder::Unknown(error),
        }
    }

    fn follow_nudge(&self) -> &Notify {
        self.follow_main_nudge()
    }

    async fn changes_handed_off(&self) -> bool {
        waits_for_another_host(self.pool(), &self.landing_lane_snapshot()).await
    }

    fn origin_answered(&self) {
        self.notify_origin_answered();
    }

    async fn start_build(self: &Arc<Self>) {
        self.automatic_background_rebuild().await;
    }

    async fn follow_refused(&self, reason: String) {
        self.event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::MainFollowRefused {
                    repo: self.repo_root().display().to_string(),
                    reason,
                }),
                "[FollowMain] MainFollowRefused",
            )
            .await;
    }

    async fn main_followed(&self, from: String, to: String) {
        self.event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::MainFollowed {
                    repo: self.repo_root().display().to_string(),
                    from_sha: from,
                    to_sha: to,
                }),
                "[FollowMain] MainFollowed",
            )
            .await;
    }

    async fn settle_main(&self) {
        self.settle_source_main().await;
    }

    fn is_origin_isolated(&self) -> bool {
        self.origin_isolated
    }
}

#[cfg(test)]
#[path = "follow_main_tests.rs"]
mod tests;
