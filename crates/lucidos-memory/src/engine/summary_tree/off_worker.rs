//! Runs a compactor's CPU-bound pass on Tokio's blocking pool.
//!
//! A drain walks a whole tree or thread log at once. Run inside a poll, that
//! held a runtime worker for seconds, and the engine's timers and sockets
//! waited with it. A panic in the pass is re-raised in the caller, so failure
//! behaves as if it ran inline.

pub(super) async fn off_worker<T, F>(f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    #[cfg(test)]
    let handshake = test_hooks::OFF_WORKER_HANDSHAKE.try_with(Clone::clone).ok();

    let joined = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        if let Some(handshake) = handshake {
            handshake.wait_for_timer();
        }
        f()
    })
    .await;
    match joined {
        Ok(value) => value,
        Err(e) => match e.try_into_panic() {
            Ok(payload) => std::panic::resume_unwind(payload),
            Err(e) => panic!("the off-worker pass was cancelled: {e}"),
        },
    }
}

#[cfg(test)]
pub(super) use test_hooks::{RuntimeTimerHandshake, OFF_WORKER_HANDSHAKE};

#[cfg(test)]
mod test_hooks {
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    tokio::task_local! {
        pub(crate) static OFF_WORKER_HANDSHAKE: Arc<RuntimeTimerHandshake>;
    }

    /// A handshake between each off-worker pass and a Tokio timer on the
    /// test's runtime. A pass announces itself, then waits until a timer that
    /// started after the announcement has fired. On a current-thread runtime
    /// that timer runs only while the worker is free. A pass run inline would
    /// block it, so the wait times out and records starvation.
    #[derive(Debug, Default)]
    pub(crate) struct RuntimeTimerHandshake {
        steps_started: AtomicUsize,
        step_started: tokio::sync::Notify,
        steps_released: Mutex<usize>,
        released_changed: Condvar,
        starved: AtomicBool,
    }

    impl RuntimeTimerHandshake {
        const STARVATION_TIMEOUT: Duration = Duration::from_secs(5);

        /// Releases each announced pass after a runtime timer fires. Race it
        /// against the future under test with `tokio::select!`.
        pub(crate) async fn release_steps_after_runtime_timer(&self) -> Infallible {
            loop {
                self.step_started.notified().await;
                tokio::time::sleep(Duration::from_millis(1)).await;
                *self.steps_released.lock().unwrap() = self.steps_started.load(Ordering::SeqCst);
                self.released_changed.notify_all();
            }
        }

        /// Resolves once a pass has announced itself and is held.
        pub(crate) async fn step_announced(&self) {
            self.step_started.notified().await;
        }

        pub(crate) fn steps(&self) -> usize {
            self.steps_started.load(Ordering::SeqCst)
        }

        pub(crate) fn starved(&self) -> bool {
            self.starved.load(Ordering::SeqCst)
        }

        pub(super) fn wait_for_timer(&self) {
            if self.starved() {
                return;
            }
            let step = self.steps_started.fetch_add(1, Ordering::SeqCst) + 1;
            self.step_started.notify_one();
            let released = self.steps_released.lock().unwrap();
            let (_released, wait) = self
                .released_changed
                .wait_timeout_while(released, Self::STARVATION_TIMEOUT, |released| {
                    *released < step
                })
                .unwrap();
            if wait.timed_out() {
                self.starved.store(true, Ordering::SeqCst);
            }
        }
    }
}
