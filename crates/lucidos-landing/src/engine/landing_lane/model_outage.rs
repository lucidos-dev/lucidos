use std::time::Duration;
use uuid::Uuid;

const RETRY_PAUSES_MINUTES: [u64; 4] = [1, 2, 5, 10];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Outage {
    batch_id: Uuid,
    thread_id: Uuid,
    failures: usize,
    /// INVARIANT: Set only between two runs. Its id makes every older timer stale.
    wait: Option<Wait>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Wait {
    id: Uuid,
    reason: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct WaitBegun {
    pub(super) id: Uuid,
    pub(super) pause: Duration,
    /// INVARIANT: True for the first failure of an outage, so one outage notifies once.
    pub(super) opens_outage: bool,
}

/// INVARIANT: What the lane knows about a lane thread that cannot reach the model. An
/// outage lasts from the first such failure until a turn ends in any other way.
#[derive(Debug, Default)]
pub(super) struct ModelOutage {
    outage: Option<Outage>,
    runs_started: u64,
}

impl ModelOutage {
    pub(super) fn begin_wait(
        &mut self,
        batch_id: Uuid,
        thread_id: Uuid,
        reason: String,
    ) -> WaitBegun {
        let earlier = self
            .outage
            .take()
            .filter(|outage| outage.batch_id == batch_id)
            .map_or(0, |outage| outage.failures);
        let failures = earlier + 1;
        let id = Uuid::new_v4();
        self.outage = Some(Outage {
            batch_id,
            thread_id,
            failures,
            wait: Some(Wait { id, reason }),
        });
        WaitBegun {
            id,
            pause: retry_pause(failures),
            opens_outage: earlier == 0,
        }
    }

    /// INVARIANT: The batch, lane thread and pause of wait `id`, or `None` once it ended.
    pub(super) fn waiting_on(&self, id: Uuid) -> Option<(Uuid, Uuid, Duration)> {
        self.outage
            .as_ref()
            .filter(|outage| outage.wait.as_ref().is_some_and(|wait| wait.id == id))
            .map(|outage| {
                (
                    outage.batch_id,
                    outage.thread_id,
                    retry_pause(outage.failures),
                )
            })
    }

    pub(super) fn reason(&self, batch_id: Uuid) -> Option<&str> {
        self.outage
            .as_ref()
            .filter(|outage| outage.batch_id == batch_id)
            .and_then(|outage| outage.wait.as_ref())
            .map(|wait| wait.reason.as_str())
    }

    #[cfg(test)]
    pub(super) fn wait_id(&self) -> Option<Uuid> {
        self.outage.as_ref()?.wait.as_ref().map(|wait| wait.id)
    }

    /// INVARIANT: Ends the wait and keeps the outage, so the next failure pauses longer.
    pub(super) fn end_wait(&mut self) {
        if let Some(outage) = &mut self.outage {
            outage.wait = None;
        }
    }

    pub(super) fn end(&mut self) {
        self.outage = None;
    }

    pub(super) fn run_started(&mut self) {
        self.runs_started += 1;
        self.end_wait();
    }

    pub(super) fn runs_started(&self) -> u64 {
        self.runs_started
    }
}

fn retry_pause(failures: usize) -> Duration {
    let step = failures.clamp(1, RETRY_PAUSES_MINUTES.len()) - 1;
    Duration::from_secs(RETRY_PAUSES_MINUTES[step] * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BATCH: Uuid = Uuid::from_bytes([9; 16]);
    const LANE_THREAD: Uuid = Uuid::from_bytes([8; 16]);

    fn fail(outage: &mut ModelOutage, batch: Uuid) -> WaitBegun {
        outage.begin_wait(batch, LANE_THREAD, "no answer".into())
    }

    #[test]
    fn the_pauses_grow_to_ten_minutes_and_a_finished_turn_resets_them() {
        let mut outage = ModelOutage::default();
        let minutes = |outage: &mut ModelOutage| fail(outage, BATCH).pause.as_secs() / 60;
        let grown: Vec<u64> = (0..6).map(|_| minutes(&mut outage)).collect();
        assert_eq!(grown, [1, 2, 5, 10, 10, 10]);
        outage.end();
        assert_eq!(minutes(&mut outage), 1);
    }

    #[test]
    fn one_outage_opens_once_and_another_batch_opens_its_own() {
        let mut outage = ModelOutage::default();
        assert!(fail(&mut outage, BATCH).opens_outage);
        outage.run_started();
        assert!(!fail(&mut outage, BATCH).opens_outage);
        let other = fail(&mut outage, Uuid::new_v4());
        assert!(other.opens_outage);
        assert_eq!(other.pause, retry_pause(1));
    }

    #[test]
    fn a_started_run_ends_the_wait_and_makes_its_timer_stale() {
        let mut outage = ModelOutage::default();
        let wait = fail(&mut outage, BATCH);
        assert_eq!(outage.reason(BATCH), Some("no answer"));
        assert_eq!(outage.reason(Uuid::new_v4()), None);
        assert_eq!(
            outage.waiting_on(wait.id),
            Some((BATCH, LANE_THREAD, wait.pause))
        );
        outage.run_started();
        assert_eq!(outage.runs_started(), 1);
        assert_eq!(outage.reason(BATCH), None);
        assert_eq!(outage.waiting_on(wait.id), None);
        let next = fail(&mut outage, BATCH);
        assert_eq!(outage.waiting_on(wait.id), None);
        assert!(outage.waiting_on(next.id).is_some());
    }
}
