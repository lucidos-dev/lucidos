#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use uuid::Uuid;

pub mod boot_report;
pub mod capability_manifest;
pub mod core;
pub mod engine;
pub mod engine_runtime;
pub mod internal_faults;
pub mod llm;
pub mod stray_signal;

/// INVARIANT: The Providers page as copy names it: the one definition for engine strings.
/// A macro, not a `const`, so `concat!` can take it in `const` strings and
/// `match` arms. The frontend's twin is `PROVIDERS_SETTINGS_PATH`.
#[macro_export]
macro_rules! providers_settings {
    () => {
        "Settings → Providers"
    };
}

#[macro_export]
macro_rules! restore_floor_sql {
    () => {
        "COALESCE((SELECT event_sequence FROM snapshot_restore_boundary WHERE singleton), 0)"
    };
}

type LogHook = fn(&'static str, String);

static LOG_HOOK: OnceLock<LogHook> = OnceLock::new();

pub fn install_log_hook(hook: LogHook) {
    let _ = LOG_HOOK.set(hook);
}

fn fallback_label(path: &str) -> &str {
    match path.rfind("::") {
        Some(i) => &path[i + 2..],
        None => path,
    }
}

#[allow(clippy::print_stdout)]
fn fallback_host_log(label: &'static str, msg: &str) {
    let label = fallback_label(label);
    println!(
        "{} [pid:{}] [{label}] {msg}",
        chrono::Local::now().format(lucidos_gateway_constants::LOG_STAMP_FORMAT),
        std::process::id()
    );
}

pub fn warn_log(label: &'static str, msg: String) {
    if let Some(hook) = LOG_HOOK.get() {
        hook(label, msg);
    } else {
        fallback_host_log(label, &msg);
    }
}

#[macro_export]
macro_rules! warn_legacy {
    (@$label:ident, $($arg:tt)*) => {
        $crate::warn_log(stringify!($label), format!($($arg)*))
    };
    ($($arg:tt)*) => {
        $crate::warn_log(module_path!(), format!($($arg)*))
    };
}

pub struct EmitResult {
    pub event_id: Uuid,
    pub seq: i64,
    pub summary_version: Option<i64>,
}

pub struct HistoricalReplay<'a> {
    pub event_id: Uuid,
    pub aggregate: &'a str,
    pub aggregate_id: Option<&'a str>,
    pub event_type: &'a str,
    pub payload: &'a serde_json::Value,
    pub thread_id: Option<Uuid>,
    pub created: Option<DateTime<Utc>>,
    pub broadcast: bool,
}
