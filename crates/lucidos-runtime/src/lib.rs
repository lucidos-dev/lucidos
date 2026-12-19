#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub use lucidos_core::{log_legacy, module_label, net_config, paths};
pub use lucidos_engine::{core, engine, llm};

#[cfg(test)]
pub(crate) mod test_support {
    pub use lucidos_engine::test_support::*;
}

pub mod backend;
pub mod runtime;

pub use backend::LocalAgentBackend;
