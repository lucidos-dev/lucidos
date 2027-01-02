//! Every response and socket still open under somebody's access, so losing that
//! access ends it (ADR 0958).
//!
//! INVARIANT: No connection outlives the access it was opened under. It
//! registers first and then re-checks. A revoke removes the access first and
//! then aborts. Whichever runs second sees the other.

use std::collections::HashMap;
use std::fmt;
use std::future::{poll_fn, Future, Pending};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use axum::response::Response;
use futures::future::{AbortHandle, Abortable};

/// The largest body of known size that is left alone: an answer, not a stream.
/// It keeps the answer to a device revoking itself whole.
const WHOLE_ANSWER_BYTES: u64 = 64 * 1024;

/// What a connection was opened under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// A device, by the id this gateway knows it under. A relayed device's id
    /// is namespaced by its pairing.
    Device(String),
    /// A gateway paired here, by pairing id.
    Pairing(String),
    /// This gateway's own pairing with a remote gateway.
    Remote { name: String, pairing_id: String },
}

struct Live {
    access: Vec<Access>,
    end: AbortHandle,
}

#[derive(Default)]
pub struct LiveConnections {
    live: Mutex<HashMap<u64, Live>>,
    next_id: AtomicU64,
}

/// One tracked connection. Dropping it stops the tracking.
pub struct Registration {
    connections: Arc<LiveConnections>,
    id: u64,
    ended: Abortable<Pending<()>>,
}

impl Registration {
    fn poll_ended(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        Pin::new(&mut self.ended).poll(cx).map(|_| ())
    }

    /// Resolves once the connection has lost its access.
    pub async fn ended(&mut self) {
        poll_fn(|cx| self.poll_ended(cx)).await
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.connections.lock().remove(&self.id);
    }
}

impl LiveConnections {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Live>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Track a connection opened under every one of `access`, then end it at
    /// once if that access is already gone.
    pub fn register(
        self: &Arc<Self>,
        access: Vec<Access>,
        still_held: impl FnOnce() -> bool,
    ) -> Registration {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (end, signal) = AbortHandle::new_pair();
        let live = Live {
            access,
            end: end.clone(),
        };
        self.lock().insert(id, live);
        if !still_held() {
            end.abort();
        }
        Registration {
            connections: self.clone(),
            id,
            ended: Abortable::new(std::future::pending(), signal),
        }
    }

    /// Tie the rest of a response to `access`. Losing it fails the body rather
    /// than finishing it, so a cut download never passes as a whole one.
    pub fn hold(
        self: &Arc<Self>,
        access: Access,
        response: Response,
        still_held: impl FnOnce() -> bool,
    ) -> Response {
        let size = response.body().size_hint().exact();
        if size.is_some_and(|bytes| bytes <= WHOLE_ANSWER_BYTES) {
            return response;
        }
        let registration = self.register(vec![access], still_held);
        response.map(|body| Body::new(Held { body, registration }))
    }

    /// End every connection of a device that was just revoked.
    pub fn abort_device(&self, device_id: &str) -> usize {
        self.abort_where(|access| matches!(access, Access::Device(id) if id == device_id))
    }

    /// End every connection of an ended gateway pairing, its relayed devices'
    /// included.
    pub fn abort_pairing(&self, pairing_id: &str) -> usize {
        let relayed = crate::relay::namespaced_device_id(pairing_id, "");
        self.abort_where(|access| match access {
            Access::Pairing(id) => id == pairing_id,
            Access::Device(id) => id.starts_with(&relayed),
            Access::Remote { .. } => false,
        })
    }

    /// End every connection through a remote gateway that was forgotten or
    /// paired again.
    pub fn abort_remote(&self, name: &str, pairing_id: &str) -> usize {
        let lost = Access::Remote {
            name: name.to_owned(),
            pairing_id: pairing_id.to_owned(),
        };
        self.abort_where(|access| *access == lost)
    }

    fn abort_where(&self, lost: impl Fn(&Access) -> bool) -> usize {
        let mut ended = Vec::new();
        self.lock().retain(|_, live| {
            let keep = !live.access.iter().any(&lost);
            if !keep {
                ended.push(live.end.clone());
            }
            keep
        });
        for end in &ended {
            end.abort();
        }
        ended.len()
    }

    #[cfg(test)]
    pub fn count(&self, device_id: &str) -> usize {
        let device = Access::Device(device_id.to_owned());
        let live = self.lock();
        live.values().filter(|l| l.access.contains(&device)).count()
    }
}

#[derive(Debug)]
struct AccessEnded;

impl fmt::Display for AccessEnded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the access this response was opened under has ended")
    }
}

impl std::error::Error for AccessEnded {}

struct Held {
    body: Body,
    registration: Registration,
}

impl HttpBody for Held {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        if self.registration.poll_ended(cx).is_ready() {
            // Dropping the source closes the connection it came over.
            self.body = Body::empty();
            return Poll::Ready(Some(Err(axum::Error::new(AccessEnded))));
        }
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
#[path = "live_connections_tests.rs"]
mod tests;
