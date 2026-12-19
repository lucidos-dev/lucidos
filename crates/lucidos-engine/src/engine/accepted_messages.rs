//! INVARIANT: A message's client event id is accepted once.
//!
//! A client that loses the reply to `POST /api/v1/chat/stream` cannot tell
//! whether its message arrived, so it may post the same body again. The handler
//! answers a repeat with the original ack and starts nothing. The events table
//! cannot answer alone: a coding-agent message is recorded after the ack, so a
//! fast repeat finds no row yet. This record covers that window.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use uuid::Uuid;

/// INVARIANT: How long an accepted id is remembered. Long enough for a user to press
/// Retry, and far longer than a coding-agent turn takes to record its message.
#[doc(hidden)]
pub const REMEMBERED_FOR: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct AcceptedMessages {
    #[doc(hidden)]
    pub accepted_at: Mutex<HashMap<Uuid, Instant>>,
}

impl AcceptedMessages {
    pub fn contains(&self, event_id: Uuid) -> bool {
        lock(&self.accepted_at)
            .get(&event_id)
            .is_some_and(|at| at.elapsed() < REMEMBERED_FOR)
    }

    pub fn admit(&self, event_id: Uuid) -> bool {
        self.admit_at(event_id, Instant::now())
    }

    pub fn forget(&self, event_id: Uuid) {
        lock(&self.accepted_at).remove(&event_id);
    }

    #[doc(hidden)]
    pub fn admit_at(&self, event_id: Uuid, now: Instant) -> bool {
        let mut accepted = lock(&self.accepted_at);
        accepted.retain(|_, at| now.duration_since(*at) < REMEMBERED_FOR);
        if accepted.contains_key(&event_id) {
            return false;
        }
        accepted.insert(event_id, now);
        true
    }
}

/// INVARIANT: Is a message with this client event id already recorded? It counts as its
/// own events row, or as a spawn request still in the Thread Queue. A queued
/// request writes no row of its own until a slot frees, however long that is.
pub async fn chat_event_id_is_recorded(
    pool: &sqlx::PgPool,
    event_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM events WHERE id = $1) \
             OR EXISTS(SELECT 1 FROM thread_queue \
                       WHERE lower(request->>'event_id') = $1::text)",
    )
    .bind(event_id)
    .fetch_one(pool)
    .await
}

#[doc(hidden)]
pub fn lock(map: &Mutex<HashMap<Uuid, Instant>>) -> MutexGuard<'_, HashMap<Uuid, Instant>> {
    map.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
