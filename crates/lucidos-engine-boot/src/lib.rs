#[macro_use]
extern crate lucidos_core;

pub use lucidos_core::{log_legacy, log_line};
#[cfg(test)]
pub use lucidos_engine::test_support;
pub use lucidos_engine::{
    codegen_inputs, core, gateway_users, mcp, paths, runtime, scheduler, triggers,
};

pub mod codegen;
pub mod config_change_notifications;
pub mod construction;
pub mod db_health_probe;
pub mod engine;
mod engine_build;
pub mod follow_main;
pub mod frontend_tasks;
pub mod host_setup;
#[cfg(unix)]
pub mod login_shell;
pub mod preflight;
pub mod provider_context;
pub mod release_notice_boot;
pub mod restore_archive;
#[cfg(unix)]
pub mod sandboxed_program;
pub mod secrets;
pub mod snapshot;
pub mod stored_variables;
pub mod version_watch;

pub use engine::frontend_refresh::{register_as_build_watch_consumer, BuildWatchTracker};
pub use engine::service::{register, register_with_checkout_runner, BootService};
pub use engine::store_frontend::choose_boot_frontend;

#[cfg(any(test, feature = "test-support"))]
pub async fn advance_served_snapshot_for_test(
    engine: &lucidos_engine::LucidosEngine,
    source: &std::path::Path,
) {
    engine::frontend_refresh::FrontendRefreshExt::advance_served_snapshot_for_test(engine, source)
        .await;
}

pub(crate) fn build_identity() -> &'static lucidos_engine::BuildIdentity {
    let identity = lucidos_engine::build_identity();
    if !identity.release.is_empty() {
        return identity;
    }
    #[cfg(test)]
    {
        static TEST_BUILD: lucidos_engine::BuildIdentity = lucidos_engine::BuildIdentity {
            id: "",
            release: include_str!("../../../RELEASE").trim_ascii_end(),
            release_dirty: false,
            engine_version: "",
        };
        &TEST_BUILD
    }
    #[cfg(not(test))]
    identity
}
