//! The Pi coding-agent driver and its workspace model routes.

use lucidos_core::{core, llm, log_legacy, net_config, paths};
use lucidos_engine::{engine, runtime};
use runtime::{agent_runtime, lucidos_cli, spawn_env};

mod billing;
mod driver;
mod install_pin;
mod managed;
pub mod models;
mod pi;
mod pi_gate;
mod pi_install;
mod pi_model_route;
mod pi_parse;
mod pi_profile;
mod pi_session_keys;
mod pi_side_question;
pub mod prefs;
mod prompt;

pub use driver::PiDriver;
pub use lucidos_pi_tools;

#[cfg(test)]
use lucidos_engine::test_support;

#[cfg(test)]
use runtime::agent_sandbox;

#[cfg(test)]
mod tests {
    mod driver_contract;
}
