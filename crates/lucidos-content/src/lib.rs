#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_store;

pub use lucidos_store::{log, log_legacy, log_line, log_stamp, module_label, typed_log_line};

pub mod core;
pub mod engine;

pub(crate) use lucidos_events::llm;
pub(crate) use lucidos_store::net_config;
#[cfg(test)]
pub(crate) use lucidos_store::paths;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;
