//! What workspace storage asks of engine supervision. The binary implements
//! it over its own process table, so storage never reaches the supervisor.

use std::path::Path;

pub trait EngineControl: Send + Sync {
    /// Whether `pid` is a live engine process. An exited child is reaped.
    fn pid_is_live(&self, pid: u32) -> bool;

    /// Signals every engine still holding `resolved_dir` to drain and exit.
    fn reclaim_stale_engine(&self, resolved_dir: &Path);
}

/// An engine supervisor with no engines: every pid is dead and nothing is
/// reclaimed, but each reclaim request is recorded.
#[cfg(test)]
#[derive(Default)]
pub struct FakeEngineControl {
    pub live_pids: std::sync::Mutex<std::collections::BTreeSet<u32>>,
    pub reclaimed: std::sync::Mutex<Vec<std::path::PathBuf>>,
}

#[cfg(test)]
impl EngineControl for FakeEngineControl {
    fn pid_is_live(&self, pid: u32) -> bool {
        self.live_pids.lock().unwrap().contains(&pid)
    }

    fn reclaim_stale_engine(&self, resolved_dir: &Path) {
        self.reclaimed
            .lock()
            .unwrap()
            .push(resolved_dir.to_path_buf());
    }
}
