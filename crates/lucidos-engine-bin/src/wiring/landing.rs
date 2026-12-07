//! Root registration wiring for `lucidos-landing` (Wave C).

use std::sync::Arc;

use lucidos_engine::LucidosEngine;
use lucidos_landing::LandingServiceImpl;

pub fn register(engine: &Arc<LucidosEngine>) -> Arc<LandingServiceImpl> {
    lucidos_git::register_main_landed_hook(lucidos_landing::landing_gateway::report_main_landed);
    LandingServiceImpl::register(engine)
}

pub fn start_early_drivers(landing: &Arc<LandingServiceImpl>) {
    landing.start_apply_all_driver();
    landing.start_landing_lane_driver();
    lucidos_landing::landing_gateway::enable();
}

pub fn start_post_follow_main_drivers(landing: &Arc<LandingServiceImpl>) {
    landing.start_main_check_driver();
    landing.start_standing_apply_resolver();
}

pub async fn recover(landing: &Arc<LandingServiceImpl>) {
    landing.recover_apply_all_batches().await;
    landing.recover_landing_lane().await;
    landing.recover_main_check();
    landing.recover_standing_applies().await;
}
