use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::response::Response;
use tokio::sync::watch;

use crate::relay_probe_cache::{ProbeKey, Verdict};

pub(crate) const WAIT_HEADER: &str = "x-lucidos-splash-wait";
/// Tests open documents on a contended runner, where a cold open can pass
/// 250 ms. Tests that want the splash hold B, so a longer delay only widens
/// the margin for everything else.
pub(crate) const SPLASH_DELAY: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_millis(250)
};
const HANDOVER_TTL: Duration = Duration::from_secs(30);
const MAX_HANDOVERS: usize = 16;

#[derive(Eq, Hash, PartialEq)]
pub(crate) struct Key {
    pub probe: ProbeKey,
    pub generation: u64,
    pub device: String,
    pub target: String,
}

pub(crate) enum Prepared {
    Terminal(Response),
    Shell {
        verdict: Verdict,
        response: Response,
    },
}

impl Prepared {
    pub fn into_response(self) -> Response {
        match self {
            Self::Terminal(response) | Self::Shell { response, .. } => response,
        }
    }
}

struct Ready {
    prepared: Prepared,
    armed: bool,
}

struct Slot {
    started: Instant,
    ready: Mutex<Option<Ready>>,
    completion: watch::Receiver<()>,
}

impl Slot {
    fn is_current(&self) -> bool {
        self.started.elapsed() < HANDOVER_TTL
    }
}

pub(crate) struct Opening {
    slot: Arc<Slot>,
    completion: watch::Sender<()>,
}

impl Opening {
    pub fn finish(self, prepared: Prepared) {
        *self.slot.ready.lock().unwrap() = Some(Ready {
            prepared,
            armed: false,
        });
        drop(self.completion);
    }
}

#[derive(Default)]
pub(crate) struct Handovers {
    slots: Mutex<HashMap<Key, Arc<Slot>>>,
}

impl Handovers {
    pub fn reserve(&self, key: Key) -> Option<Opening> {
        let mut slots = self.slots.lock().unwrap();
        slots.retain(|_, slot| slot.is_current());
        if slots.len() >= MAX_HANDOVERS || slots.contains_key(&key) {
            return None;
        }
        let (completion, receiver) = watch::channel(());
        let slot = Arc::new(Slot {
            started: Instant::now(),
            ready: Mutex::new(None),
            completion: receiver,
        });
        slots.insert(key, slot.clone());
        Some(Opening { slot, completion })
    }

    pub async fn wait(&self, key: &Key) -> bool {
        let slot = self.slots.lock().unwrap().get(key).cloned();
        let Some(slot) = slot.filter(|slot| slot.is_current()) else {
            return false;
        };
        // Closure wakes every waiter, even if the worker never wrote a result.
        let _ = slot.completion.clone().changed().await;
        let mut ready = slot.ready.lock().unwrap();
        if let Some(ready) = ready.as_mut().filter(|_| slot.is_current()) {
            ready.armed = true;
            return true;
        }
        false
    }

    pub fn take(&self, key: &Key) -> Option<Prepared> {
        let mut slots = self.slots.lock().unwrap();
        let slot = slots.get(key).filter(|slot| slot.is_current())?;
        let mut ready = slot.ready.lock().unwrap();
        if !ready.as_ref()?.armed {
            return None;
        }
        let prepared = ready.take()?.prepared;
        drop(ready);
        slots.remove(key);
        Some(prepared)
    }
}
