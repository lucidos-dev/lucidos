//! How long the periodic checks leave an origin alone after a failure.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::AccessFinding;

const FIRST: Duration = Duration::from_secs(300);
const LONGEST: Duration = Duration::from_secs(3600);
const REMEMBERED: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    Tip(String),
    Denied(AccessFinding),
    /// The origin said nothing about access.
    Unanswered,
    /// It let Lucidos in, and the fetch failed all the same.
    FetchFailed,
}

#[derive(Default)]
pub(super) struct Retry {
    last: Option<(Instant, Outcome)>,
    delay: Duration,
}

impl Retry {
    pub(super) fn finish(&mut self, now: Instant, outcome: Outcome) {
        self.delay = match outcome {
            Outcome::Tip(_) => Duration::ZERO,
            Outcome::Unanswered => FIRST,
            _ => (self.delay * 2).clamp(FIRST, LONGEST),
        };
        self.last = Some((now, outcome));
    }

    /// The last answer, for a check that began before it or during its delay.
    pub(super) fn reusable(&self, started: Instant) -> Option<Outcome> {
        let (end, outcome) = self.last.as_ref()?;
        (started <= *end || started < *end + self.delay).then(|| outcome.clone())
    }
}

/// The store, the address and the credential's revision, never the secret.
type Key = (PathBuf, String, Option<String>);
type Slots = Vec<(Key, Arc<tokio::sync::Mutex<Retry>>)>;
static READS: LazyLock<Mutex<Slots>> = LazyLock::new(Mutex::default);

/// `None` when every remembered slot is busy.
pub(super) fn slot(key: Key) -> Option<Arc<tokio::sync::Mutex<Retry>>> {
    let mut slots = READS.lock().ok()?;
    if let Some(i) = slots.iter().position(|(k, _)| k == &key) {
        let found = slots.remove(i);
        let state = Arc::clone(&found.1);
        slots.push(found);
        return Some(state);
    }
    if slots.len() >= REMEMBERED {
        let idle = slots
            .iter()
            .position(|(_, state)| Arc::strong_count(state) == 1)?;
        slots.remove(idle);
    }
    let state = Arc::default();
    slots.push((key, Arc::clone(&state)));
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_reads_share_an_answer_and_the_delay_caps_and_resets() {
        let mut now = Instant::now();
        let mut state = Retry::default();
        assert_eq!(state.reusable(now), None);
        let refused = Outcome::Denied(AccessFinding::Refused);
        for seconds in [300, 600, 1200, 2400, 3600, 3600] {
            state.finish(now, refused.clone());
            now += Duration::from_secs(seconds);
            let before = now - Duration::from_secs(1);
            assert_eq!(state.reusable(before), Some(refused.clone()));
            assert_eq!(state.reusable(now), None);
        }
        state.finish(now, Outcome::Tip("tip".into()));
        assert!(state.reusable(now - Duration::from_nanos(1)).is_some());
        assert!(state.reusable(now + Duration::from_nanos(1)).is_none());
        for _ in 0..3 {
            state.finish(now, Outcome::Unanswered);
            assert_eq!(state.delay, FIRST, "an outage does not add up");
        }
    }
}
