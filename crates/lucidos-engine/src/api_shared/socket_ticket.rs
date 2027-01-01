//! Socket tickets: how a browser socket names its device.
//!
//! A browser `WebSocket` sets no header and sends no `Referer`. So a `fetch`
//! mints a ticket under the strict reveal rule. The handshake redeems it once,
//! for the one socket it names.

use crate::core::subprocess_origin::QUERY_SOCKET_TICKET;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::Uri;
use uuid::Uuid;

pub const TICKET_TTL: Duration = Duration::from_secs(30);

/// A minted ticket as a client sees it.
#[derive(serde::Serialize)]
pub struct SocketTicketView {
    ticket: String,
    expires_in_secs: u64,
}

impl SocketTicketView {
    pub fn new(ticket: String) -> SocketTicketView {
        SocketTicketView {
            ticket,
            expires_in_secs: TICKET_TTL.as_secs(),
        }
    }
}

/// The one socket a ticket opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketTarget {
    Call { thread_id: Uuid },
    Terminal { thread_id: Uuid, terminal_id: Uuid },
}

#[doc(hidden)]
pub struct SocketTicket {
    device_id: String,
    target: SocketTarget,
    pub expires_at: Instant,
    generation: Option<Uuid>,
}

#[derive(Clone, Default)]
pub struct SocketTickets {
    #[doc(hidden)]
    pub inner: Arc<Mutex<HashMap<String, SocketTicket>>>,
}

impl SocketTickets {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mint(
        &self,
        device_id: &str,
        target: SocketTarget,
        generation: Option<Uuid>,
    ) -> Option<String> {
        let ticket = super::secret_reveal::fresh_token();
        let mut guard = self.inner.lock().ok()?;
        let now = Instant::now();
        guard.retain(|_, t| t.expires_at > now);
        guard.insert(
            ticket.clone(),
            SocketTicket {
                device_id: device_id.to_string(),
                target,
                generation,
                expires_at: now + TICKET_TTL,
            },
        );
        Some(ticket)
    }

    pub fn peek_device(&self, ticket: &str, generation: Option<Uuid>) -> Option<String> {
        let guard = self.inner.lock().ok()?;
        guard
            .get(ticket)
            .filter(|t| t.expires_at > Instant::now() && t.generation == generation)
            .map(|t| t.device_id.clone())
    }

    /// Spend the ticket. It names its device only for the socket it was
    /// minted for, and a wrong target spends it all the same.
    pub fn redeem(
        &self,
        ticket: &str,
        target: SocketTarget,
        generation: Option<Uuid>,
    ) -> Option<String> {
        let entry = self.inner.lock().ok()?.remove(ticket)?;
        (entry.expires_at > Instant::now()
            && entry.target == target
            && entry.generation == generation)
            .then_some(entry.device_id)
    }
}

pub fn ticket_in(uri: &Uri) -> Option<String> {
    let axum::extract::Query(mut query) =
        axum::extract::Query::<HashMap<String, String>>::try_from_uri(uri).ok()?;
    query.remove(QUERY_SOCKET_TICKET)
}

/// INVARIANT: A ticket redeems only beside the device it names.
///
/// The gateway's authenticated header wins over the ticket: a header naming
/// another device refuses the socket.
pub fn header_agrees(headers: &axum::http::HeaderMap, device_id: &str) -> bool {
    headers
        .get(crate::core::subprocess_origin::HEADER_DEVICE_ID)
        .and_then(|v| v.to_str().ok())
        .is_none_or(|header| header == device_id)
}
