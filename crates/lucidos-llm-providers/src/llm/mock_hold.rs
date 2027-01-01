//! Test controls shared by the fake token endpoints: holding a request after
//! the fake has acted on it, and cutting a reply mid-body.

#![cfg_attr(not(test), allow(dead_code))]

use std::sync::{Arc, Mutex};

use axum::response::IntoResponse;

/// INVARIANT: Holds a request after the fake endpoint has acted on it, until the test
/// releases it. Its state, such as a rotated refresh token, is already
/// changed when [`Hold::arrived`] returns.
#[derive(Clone)]
pub(crate) struct Hold {
    arrived: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}

impl Hold {
    pub(crate) fn new() -> Self {
        Self {
            arrived: Arc::new(tokio::sync::Semaphore::new(0)),
            release: Arc::new(tokio::sync::Semaphore::new(0)),
        }
    }

    /// Waits until a held request has arrived.
    pub(crate) async fn arrived(&self) {
        self.arrived.acquire().await.unwrap().forget();
    }

    /// Lets one held request answer.
    pub(crate) fn release(&self) {
        self.release.add_permits(1);
    }

    pub(crate) async fn hold(&self) {
        self.arrived.add_permits(1);
        self.release.acquire().await.unwrap().forget();
    }
}

pub(crate) type HoldSlot = Arc<Mutex<Option<Hold>>>;

pub(crate) fn held(slot: &HoldSlot) -> Option<Hold> {
    slot.lock().unwrap().clone()
}

/// A reply that starts a body, then cuts the connection, like one lost in
/// transit.
pub(crate) fn aborted_reply() -> axum::response::Response {
    let chunks: Vec<Result<&'static str, std::io::Error>> = vec![
        Ok("{\"access_token\": "),
        Err(std::io::Error::other("connection cut")),
    ];
    axum::body::Body::from_stream(futures::stream::iter(chunks)).into_response()
}
