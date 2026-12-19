#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_store;

pub use lucidos_store::{log, log_legacy};

pub mod core {
    pub mod backup;
    pub mod snapshot;
}
