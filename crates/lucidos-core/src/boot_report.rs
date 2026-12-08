pub use lucidos_gateway_stamp::restart_span::GatewayRestartSpan;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootStageTiming {
    pub name: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub concurrent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub substages: Vec<BootStageTiming>,
}

/// The previous engine's shutdown steps, recorded as it ran them.
/// A teardown cut off by its deadline lists only the steps that finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeardownReport {
    pub total_ms: u64,
    pub steps: Vec<BootStageTiming>,
    pub recorded_at: chrono::DateTime<chrono::Utc>,
}

pub struct BootStageTimer {
    started: Instant,
    last_lap: Instant,
    last_sublap: Instant,
    stages: Vec<BootStageTiming>,
    substages: Vec<BootStageTiming>,
}

impl BootStageTimer {
    pub fn start() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last_lap: now,
            last_sublap: now,
            stages: Vec::new(),
            substages: Vec::new(),
        }
    }

    pub fn lap(&mut self, name: &'static str) {
        let now = Instant::now();
        self.stages.push(BootStageTiming {
            name: name.into(),
            duration_ms: millis(now - self.last_lap),
            concurrent: false,
            substages: std::mem::take(&mut self.substages),
        });
        self.last_lap = now;
        self.last_sublap = now;
    }

    /// Record a directly measured duration, such as a concurrent branch.
    /// Advances the lap cursor to now so later sequential laps do not double-count
    /// it, while `total_ms` tracks wall-clock elapsed time.
    pub fn record(&mut self, name: &'static str, duration: Duration) {
        let now = Instant::now();
        self.stages.push(BootStageTiming {
            name: name.into(),
            duration_ms: millis(duration),
            concurrent: false,
            substages: std::mem::take(&mut self.substages),
        });
        self.last_lap = now;
        self.last_sublap = now;
    }

    /// Time part of the current stage without closing it or adding to its total.
    pub fn sublap(&mut self, name: &'static str) {
        let now = Instant::now();
        self.substages.push(BootStageTiming {
            name: name.into(),
            duration_ms: millis(now - self.last_sublap),
            concurrent: false,
            substages: Vec::new(),
        });
        self.last_sublap = now;
    }

    pub fn record_concurrent(&mut self, name: &'static str, timer: Self) {
        self.substages.push(BootStageTiming {
            name: name.into(),
            duration_ms: timer.total_ms(),
            concurrent: true,
            substages: timer.into_stages(),
        });
    }

    pub fn total_ms(&self) -> u64 {
        millis(self.last_lap - self.started)
    }

    pub fn stages(&self) -> &[BootStageTiming] {
        &self.stages
    }

    pub fn into_stages(self) -> Vec<BootStageTiming> {
        self.stages
    }

    pub fn summary(&self) -> String {
        format!(
            "{}ms total: {}",
            self.total_ms(),
            format_stages(&self.stages)
        )
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn format_stages(stages: &[BootStageTiming]) -> String {
    stages
        .iter()
        .map(|stage| {
            let concurrent = if stage.concurrent {
                " (concurrent)"
            } else {
                ""
            };
            let timing = format!("{} {}ms{concurrent}", stage.name, stage.duration_ms);
            if stage.substages.is_empty() {
                timing
            } else {
                format!("{timing} [{}]", format_stages(&stage.substages))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub const MIGRATING: &str = "migrating";
pub const RECOVERING: &str = "recovering";

pub fn report(phase: &str) {
    let (Ok(port), Ok(id)) = (
        std::env::var("LUCIDOS_GATEWAY_PORT"),
        std::env::var("LUCIDOS_WORKSPACE_ID"),
    ) else {
        return;
    };
    // INVARIANT: Detached so a slow/unreachable gateway can never stall the boot. We're
    // inside the async startup, so a runtime exists; guard anyway so a stray
    // call off-runtime is a no-op rather than a panic.
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let phase = phase.to_string();
    handle.spawn(async move {
        let client = match crate::gateway_auth::client_builder()
            .timeout(Duration::from_secs(2))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let url = format!(
            "{}/~/api/v1/control/workspaces/{id}/boot-phase",
            lucidos_local_token::client::origin(&port)
        );
        let _ = client
            .post(&url)
            .json(&serde_json::json!({ "phase": phase }))
            .send()
            .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_summary_lists_every_stage_in_order_after_the_total() {
        let mut timer = BootStageTimer::start();
        timer.lap("pre-recovery setup");
        timer.sublap("scan");
        timer.sublap("classification");
        timer.lap("worktree recovery");
        let [setup, worktree] = timer.stages.as_slice() else {
            panic!("expected two stages");
        };
        assert_eq!(
            timer.summary(),
            format!(
                "{}ms total: pre-recovery setup {}ms, worktree recovery {}ms [scan {}ms, classification {}ms]",
                timer.total_ms(), setup.duration_ms, worktree.duration_ms,
                worktree.substages[0].duration_ms, worktree.substages[1].duration_ms,
            )
        );
    }

    #[test]
    fn a_lap_records_the_time_since_the_previous_lap() {
        let mut timer = BootStageTimer::start();
        timer.lap("first");
        std::thread::sleep(Duration::from_millis(5));
        timer.lap("second");
        let names: Vec<&str> = timer
            .stages
            .iter()
            .map(|stage| stage.name.as_str())
            .collect();
        assert_eq!(names, ["first", "second"]);
        assert!(timer.stages[1].duration_ms >= 5);
    }

    #[test]
    fn concurrent_work_is_reported_without_extending_the_serial_timeline() {
        let now = Instant::now();
        let mut timer = BootStageTimer::start();
        let started = now - Duration::from_millis(100);
        let mut concurrent = BootStageTimer {
            started,
            last_lap: started,
            last_sublap: started,
            stages: Vec::new(),
            substages: Vec::new(),
        };
        concurrent.lap("replay");
        timer.sublap("join");
        let join = timer.last_sublap;
        timer.record_concurrent("trigger setup", concurrent);
        assert_eq!(timer.last_sublap, join);
        timer.lap("recovery");
        assert_eq!(timer.total_ms(), timer.stages[0].duration_ms);
        let replay = &timer.stages[0].substages[1];
        assert!(replay.concurrent);
        assert!(replay.duration_ms >= 100);
        assert_eq!(replay.duration_ms, replay.substages[0].duration_ms);
        assert!(timer.summary().contains("(concurrent) [replay"));
    }
}
