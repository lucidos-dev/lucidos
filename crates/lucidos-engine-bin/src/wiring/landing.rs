//! Root registration wiring for `lucidos-landing` (Wave C).

use std::sync::Arc;

use lucidos_engine::LucidosEngine;
use lucidos_landing::LandingServiceImpl;

pub fn register(engine: &Arc<LucidosEngine>) -> Arc<LandingServiceImpl> {
    lucidos_git::register_main_landed_hook(lucidos_landing::landing_gateway::report_main_landed);
    lucidos_landing::engine::source_trust::note_own_pushes();
    LandingServiceImpl::register(engine)
}

pub fn start_early_drivers(landing: &Arc<LandingServiceImpl>) {
    landing.start_apply_all_driver();
    landing.start_landing_lane_driver();
    lucidos_landing::landing_gateway::enable();
}

pub fn start_post_follow_main_drivers(landing: &Arc<LandingServiceImpl>) {
    landing.start_standing_apply_resolver();
}

pub async fn recover(
    landing: &Arc<LandingServiceImpl>,
    boot_stages: &mut lucidos_engine::boot_report::BootStageTimer,
) {
    landing.recover_apply_all_batches().await;
    boot_stages.sublap("apply all batches");
    landing.recover_landing_lane().await;
    boot_stages.sublap("landing lane");
    landing.recover_interrupted_applies().await;
    boot_stages.sublap("interrupted applies");
    landing.recover_standing_applies().await;
    boot_stages.sublap("standing applies");
}
