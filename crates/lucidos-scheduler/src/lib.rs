#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub use async_trait;
pub use lucidos_core::{log, log_legacy};
pub use tokio_util;

#[cfg(any(test, feature = "test-support"))]
pub use lucidos_core::axum;
pub mod core {
    pub use lucidos_content::core::*;
    pub use lucidos_content::core::{
        base_path, credentials, data_prefixes, secret_store, technical_literacy,
    };
    pub use lucidos_core::core::*;
}
pub use lucidos_core::engine;
pub use lucidos_core::gateway_auth;
pub use lucidos_core::gateway_users;
pub use lucidos_core::lucidos_gateway_constants;
pub use lucidos_core::lucidos_local_token;
pub use lucidos_core::lucidos_tailscale;
pub use lucidos_core::ports;
#[cfg(any(test, feature = "test-support"))]
pub use lucidos_core::test_support;
pub use lucidos_llm::llm;

pub mod scheduler;
pub mod triggers;

pub type SharedHost = std::sync::Arc<dyn lucidos_core::ports::scheduler::SchedulerHost>;
