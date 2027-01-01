//! Runs synchronous guard work on Tokio's blocking pool, so a guard step never
//! stalls the runtime worker that drives every other task.

pub(crate) async fn run_blocking_guard<T, F>(f: F) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    #[cfg(test)]
    let hook = BLOCKING_TEST_STATE
        .try_with(|state| {
            let index = state
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (state.hook.clone(), index)
        })
        .ok();

    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        if let Some((hook, index)) = hook {
            hook.run(index);
        }
        f()
    })
    .await
}

#[cfg(test)]
pub(crate) use test_hooks::{
    BlockingTestHook, BlockingTestState, RuntimeTimerHandshake, BLOCKING_TEST_STATE,
};

#[cfg(test)]
mod test_hooks {
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    #[derive(Clone, Debug)]
    pub(crate) enum BlockingTestHook {
        FailAt(usize),
        WaitForRuntimeTimer(Arc<RuntimeTimerHandshake>),
    }

    impl BlockingTestHook {
        pub(super) fn run(&self, index: usize) {
            match self {
                Self::FailAt(target) if index == *target => {
                    panic!("injected blocking guard failure at step {index}");
                }
                Self::FailAt(_) => {}
                Self::WaitForRuntimeTimer(handshake) => handshake.wait_for_timer(),
            }
        }
    }

    pub(crate) struct BlockingTestState {
        pub(crate) hook: BlockingTestHook,
        pub(crate) calls: AtomicUsize,
    }

    tokio::task_local! {
        pub(crate) static BLOCKING_TEST_STATE: Arc<BlockingTestState>;
    }

    /// A handshake between each blocking guard step and a Tokio timer on the
    /// test's runtime. A step announces itself, then waits until a timer that
    /// started after the announcement has fired. That timer runs only while
    /// the runtime worker is free. A step that blocks the worker times out
    /// and records starvation, whatever the host's load.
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

        /// Releases each announced step after a runtime timer fires. Race it
        /// against the guarded future with `tokio::select!`.
        pub(crate) async fn release_steps_after_runtime_timer(&self) -> Infallible {
            loop {
                self.step_started.notified().await;
                tokio::time::sleep(Duration::from_millis(1)).await;
                *self.steps_released.lock().unwrap() = self.steps_started.load(Ordering::SeqCst);
                self.released_changed.notify_all();
            }
        }

        pub(crate) fn starved(&self) -> bool {
            self.starved.load(Ordering::SeqCst)
        }

        fn wait_for_timer(&self) {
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
