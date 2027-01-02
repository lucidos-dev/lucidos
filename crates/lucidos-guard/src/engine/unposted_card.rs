use std::sync::Mutex;

use crate::ports::guard::{PermissionAnswer, PermissionState};

pub(crate) const UNPOSTED_CARD_REASON: &str =
    "Could not show the permission card. Try again later.";

/// A registered card nobody can see yet. Dropped before [`Self::posted`], it
/// refuses every call that waits on it, so none waits for a card that never came.
pub(crate) struct UnpostedCard<'a> {
    pending: &'a Mutex<PermissionState>,
    request_id: Option<String>,
}

impl<'a> UnpostedCard<'a> {
    pub(crate) fn new(pending: &'a Mutex<PermissionState>, request_id: String) -> Self {
        Self {
            pending,
            request_id: Some(request_id),
        }
    }

    pub(crate) fn posted(mut self) {
        self.request_id = None;
    }
}

impl Drop for UnpostedCard<'_> {
    fn drop(&mut self) {
        let Some(request_id) = self.request_id.take() else {
            return;
        };
        if let Some(entry) = self.pending.lock().unwrap().take(&request_id) {
            let _ = entry
                .tx
                .send(PermissionAnswer::Refused(UNPOSTED_CARD_REASON.into()));
        }
    }
}
