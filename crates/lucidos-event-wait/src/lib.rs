#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub use lucidos_core::{log_legacy, log_line};
#[cfg(any(test, feature = "test-support"))]
pub use lucidos_engine::test_support;
#[cfg(any(test, feature = "test-support"))]
pub use lucidos_engine::test_support as engine_test_support;
pub use lucidos_engine::{core, gateway_users, internal_faults, llm, runtime, scheduler, triggers};

pub mod engine;
pub mod service;

pub use service::{EventWaitServiceImpl, EventWaitState};
