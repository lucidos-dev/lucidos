//! Claude Code coding-agent driver, runtime, settings, and model discovery.
//!
//! Tier-7 leaf crate: only `lucidos-engine-bin` may depend on this crate.

pub(crate) use lucidos_core::log_legacy;
pub(crate) use lucidos_engine::core;
pub(crate) use lucidos_engine::engine;
pub(crate) use lucidos_engine::llm;
pub(crate) use lucidos_engine::runtime;
#[cfg(test)]
pub(crate) use lucidos_engine::test_support;

pub mod auto_compact_trial;
pub mod billing;
pub mod cc_settings;
pub mod claude_code;
#[cfg(target_os = "linux")]
mod claude_profile;
pub mod driver;
mod managed;
pub mod model_discovery;
pub mod models;
pub mod notes;
pub(crate) mod parse;
pub mod prefs;
pub mod prompt;
pub(crate) mod renewal_diagnostics;
pub mod repo_directory_grants;
pub(crate) mod startup_instructions;

pub use claude_code::ClaudeCodeRuntime;
pub use driver::ClaudeCodeDriver;

#[cfg(test)]
mod auto_compact_family_tests;

#[cfg(test)]
mod tests {
    mod driver_contract;
}
