#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub(crate) use lucidos_core::gateway_users;
#[cfg(test)]
pub(crate) use lucidos_core::log_legacy;
#[cfg(test)]
pub(crate) use lucidos_core::net_config;
pub(crate) use lucidos_engine::core;
pub(crate) use lucidos_engine::engine;
pub(crate) use lucidos_engine::llm;
#[cfg(test)]
pub(crate) use lucidos_engine::runtime;
pub(crate) use lucidos_engine::scheduler;

#[cfg(test)]
pub(crate) mod test_support {
    pub use lucidos_engine::test_support::*;

    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_core::test_support::setup_test_db().await
    }
}

pub mod voice;

pub use voice::host::LiveVoiceCallHost;
