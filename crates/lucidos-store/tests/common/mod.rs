#[allow(dead_code)]
pub(crate) fn migrator() -> &'static sqlx::migrate::Migrator {
    &lucidos_store::core::store::MIGRATOR
}

#[allow(dead_code)]
pub(crate) fn set_agent_database_url(url: String) {
    lucidos_store::core::set_agent_database_url(url);
}

#[allow(dead_code)]
pub mod threads;

#[allow(dead_code)]
#[path = "../../src/test_support_db.rs"]
mod db;

#[allow(dead_code)]
#[path = "../../src/test_support_git.rs"]
pub mod history;

#[allow(unused_imports)]
pub use db::{
    install_agent_database_url, offline_pool, setup_test_db, teardown_test_db, test_db_url,
    MockEventEmitter, AGENT_DATABASE_URL,
};
