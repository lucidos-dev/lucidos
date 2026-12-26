use lucidos_engine::boot_report::{BootStageTimer, TeardownReport};
use lucidos_engine::log_legacy;
use std::path::{Path, PathBuf};

/// Times each shutdown step and rewrites the record after every step,
/// so a teardown its deadline cuts off still leaves the steps it finished.
pub struct TeardownRecorder {
    path: PathBuf,
    timer: BootStageTimer,
}

impl TeardownRecorder {
    pub fn start(workspace: &Path) -> Self {
        Self {
            path: lucidos_owner_lock::engine::teardown_report_path(workspace),
            timer: BootStageTimer::start(),
        }
    }

    pub fn step(&mut self, name: &'static str) {
        self.timer.lap(name);
        self.flush();
    }

    pub fn record(&mut self, name: &'static str, duration: std::time::Duration) {
        self.timer.record(name, duration);
        self.flush();
    }

    fn flush(&self) {
        let report = TeardownReport {
            total_ms: self.timer.total_ms(),
            steps: self.timer.stages().to_vec(),
            recorded_at: chrono::Utc::now(),
        };
        if let Err(e) = write_atomically(&self.path, &report) {
            log_legacy!("[Shutdown] Could not record the teardown timings: {e}");
        }
    }
}

fn write_atomically(path: &Path, report: &TeardownReport) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, report)?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Reads and removes the previous engine's teardown record.
pub fn take_previous(workspace: &Path) -> Option<TeardownReport> {
    let path = lucidos_owner_lock::engine::teardown_report_path(workspace);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            log_legacy!("[Startup] Could not read the previous teardown timings: {e}");
            return None;
        }
    };
    if let Err(e) = std::fs::remove_file(&path) {
        log_legacy!("[Startup] Could not remove the previous teardown timings: {e}");
    }
    serde_json::from_slice(&bytes)
        .inspect_err(|e| log_legacy!("[Startup] The previous teardown timings are unreadable: {e}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_boot_reads_each_finished_step_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".lucidos")).unwrap();
        let mut recorder = TeardownRecorder::start(dir.path());
        recorder.step("abort in-flight turns");
        recorder.step("agent sessions");

        let report = take_previous(dir.path()).expect("the record survives the exit");
        let names: Vec<&str> = report.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["abort in-flight turns", "agent sessions"]);
        assert!(report.total_ms >= report.steps.iter().map(|s| s.duration_ms).sum::<u64>());
        assert_eq!(take_previous(dir.path()), None, "a record is read once");
    }

    #[test]
    fn a_boot_with_no_previous_teardown_reports_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take_previous(dir.path()), None);
    }

    #[test]
    fn concurrent_steps_record_individual_durations_without_inflating_wall_total() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".lucidos")).unwrap();
        let mut recorder = TeardownRecorder::start(dir.path());
        recorder.step("abort in-flight turns");
        recorder.record("background tasks", std::time::Duration::from_millis(250));
        recorder.record("terminals", std::time::Duration::from_millis(120));
        recorder.record("agent sessions", std::time::Duration::from_millis(400));
        recorder.step("active threads");

        let report = take_previous(dir.path()).expect("the record survives the exit");
        let steps: Vec<(&str, u64)> = report
            .steps
            .iter()
            .map(|s| (s.name.as_str(), s.duration_ms))
            .collect();
        assert_eq!(
            steps.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            [
                "abort in-flight turns",
                "background tasks",
                "terminals",
                "agent sessions",
                "active threads",
            ]
        );
        assert_eq!(steps[1].1, 250);
        assert_eq!(steps[2].1, 120);
        assert_eq!(steps[3].1, 400);
        // Wall time was instantaneous in this test, well below the 770ms sum of recorded branches.
        assert!(
            report.total_ms < 250,
            "total_ms should reflect wall time, not sum of concurrent steps: {}",
            report.total_ms
        );
    }
}
