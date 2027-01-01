//! The primitives every gateway crate shares (ADR 0738): the `log!` macros,
//! auth, atomic files, the build ID, the operation lock and the registry.
//! Put code here only when two gateway crates need it. A feature lands in
//! storage, releases, diagnostics or the binary instead.

#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::diagnostic_log::typed(::lucidos_diagnostic_log::line!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_legacy {
    ($($arg:tt)*) => {
        $crate::diagnostic_log::legacy(format!($($arg)*))
    };
}

pub mod atomic_file;
pub mod auth;
pub mod boot_failure;
pub mod boot_phase;
pub mod build_id;
pub mod cleanup_audit;
pub mod cleanup_process;
pub mod diagnostic_log;
pub mod disposable;
pub mod engine_hop;
pub mod error;
pub mod file_backup;
pub mod gateway_event_log;
pub mod gateway_identity;
#[cfg(any(test, feature = "test-support"))]
pub mod gateway_sources;
pub mod installs;
pub mod next_boot;
pub mod offline_git;
pub mod operation_lock;
pub mod registry;
pub mod update_channels;

pub const LUCIDOS_RELEASE: &str = {
    let raw = include_str!("../../../RELEASE").as_bytes();
    let trimmed = raw.trim_ascii_end();
    // SAFETY: input is ASCII (digits + '.' + whitespace); trim keeps valid UTF-8.
    match std::str::from_utf8(trimmed) {
        Ok(s) => s,
        Err(_) => panic!("RELEASE file must be valid UTF-8"),
    }
};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
