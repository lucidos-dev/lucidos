#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub(crate) use lucidos_core::core;

#[cfg(test)]
pub(crate) mod test_support {
    pub use lucidos_core::test_support::*;
}

pub mod engine;
pub mod service;

pub use lucidos_core::ports::git::{register_main_landed_hook, register_main_push_hook};
pub use service::LiveGitService;
