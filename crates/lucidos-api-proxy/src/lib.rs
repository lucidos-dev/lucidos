#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_engine;

pub use lucidos_engine::*;
pub mod api;
pub mod port;

pub use port::ApiProxyPort;

#[cfg(test)]
#[doc(hidden)]
pub mod test_support {
    pub use lucidos_engine::test_support::*;

    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_engine::test_support::setup_test_db().await
    }
}
