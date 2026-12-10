//! The Copilot coding-agent driver (ADR 0881).

use lucidos_core::log_legacy;
use lucidos_engine::{core, engine, llm, runtime};

mod auth;
mod billing;
mod driver;
mod managed;
pub mod model_discovery;
pub mod models;
mod permissions;
pub mod prefs;
mod profile;
mod prompt;
#[path = "runtime.rs"]
mod runtime_driver;
mod side_question;
mod usage;

pub use driver::CopilotDriver;

#[cfg(test)]
use lucidos_engine::test_support;

#[cfg(test)]
mod tests {
    mod driver_contract;
    mod fake_copilot_integration;
}
