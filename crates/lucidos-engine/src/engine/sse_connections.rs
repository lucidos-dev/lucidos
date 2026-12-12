use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Default, Clone)]
pub struct SseConnectionCounter {
    count: Arc<AtomicUsize>,
}

impl SseConnectionCounter {
    pub fn new() -> Self {
        Self::default()
    }

    /// INVARIANT: Register a new SSE connection. The returned guard decrements the count
    /// on drop — tie it to the SSE response stream's lifetime so the count
    /// tracks open connections exactly (the stream is dropped when the client
    /// disconnects).
    #[must_use]
    pub fn connect(&self) -> SseConnectionGuard {
        self.count.fetch_add(1, Ordering::SeqCst);
        SseConnectionGuard {
            count: self.count.clone(),
        }
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

pub struct SseConnectionGuard {
    count: Arc<AtomicUsize>,
}

impl Drop for SseConnectionGuard {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}
