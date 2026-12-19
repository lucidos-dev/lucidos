//! Codex coding-agent driver, app-server protocol, and side-question runner.
//!
//! Tier-7 leaf crate: only `lucidos-engine-bin` may depend on this crate.

pub(crate) use lucidos_core::log_legacy;
pub(crate) use lucidos_engine::core;
pub(crate) use lucidos_engine::engine;
pub(crate) use lucidos_engine::llm;
pub(crate) use lucidos_engine::runtime;

pub mod billing;
pub mod codex;
pub(crate) mod codex_app_server;
pub(crate) mod codex_app_server_parse;
pub(crate) mod codex_error;
pub(crate) mod codex_parse;
pub mod codex_side_question;
pub mod driver;
mod managed;
pub mod models;
pub mod prefs;
pub mod prompt;

pub use codex::CodexRuntime;
pub use driver::CodexDriver;

#[cfg(test)]
mod tests {
    mod driver_contract;
}
