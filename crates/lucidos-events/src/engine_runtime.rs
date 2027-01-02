use std::num::NonZeroUsize;

/// INVARIANT: Worker-thread stack size for the Tokio runtime.
///
/// The engine polls deeply-nested async chains on a single worker thread. A
/// trigger fire descends the scheduler, the Thread Queue executor, the agentic
/// loop and a tool, all as one un-spawned future. Tokio's default 2 MiB worker
/// stack once overflowed on a deeper chain and aborted the engine.
///
/// 16 MiB is reserved virtual address space committed lazily per touched page,
/// so the headroom is effectively free. Shrinking it gains nothing.
pub const WORKER_THREAD_STACK_SIZE: usize = 16 * 1024 * 1024;

/// INVARIANT: The fewest worker threads the engine runtime runs with.
///
/// One worker parks on the I/O and timer driver while the others park on a
/// condvar. The stall probe's watchdog rescues a driver orphaned by a long
/// poll by waking an idle worker (ADR 0923). A runtime with one worker has no
/// idle worker to wake, so it keeps two even on a one-CPU host.
pub const MIN_WORKER_THREADS: usize = 2;

const WORKER_THREADS_ENV: &str = "TOKIO_WORKER_THREADS";

pub fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    build_runtime_with_override(std::env::var(WORKER_THREADS_ENV).ok().as_deref())
}

fn build_runtime_with_override(
    worker_override: Option<&str>,
) -> std::io::Result<tokio::runtime::Runtime> {
    let available = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads(worker_override, available))
        .enable_all()
        .thread_stack_size(WORKER_THREAD_STACK_SIZE)
        .build()
}

/// Resolve the worker count as Tokio does, then raise it to the floor.
///
/// A positive integer override wins, else the available parallelism. Tokio
/// panics on an invalid override; the engine falls back instead.
fn worker_threads(worker_override: Option<&str>, available: usize) -> usize {
    worker_override
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&count| count > 0)
        .unwrap_or(available)
        .max(MIN_WORKER_THREADS)
}

#[cfg(test)]
mod tests {
    use super::{
        build_runtime, build_runtime_with_override, worker_threads, MIN_WORKER_THREADS,
        WORKER_THREAD_STACK_SIZE,
    };

    #[test]
    fn worker_count_follows_tokio_resolution_with_a_floor_of_two() {
        assert_eq!(worker_threads(None, 1), MIN_WORKER_THREADS);
        assert_eq!(worker_threads(None, 8), 8);
        assert_eq!(worker_threads(Some("4"), 16), 4);
        assert_eq!(worker_threads(Some("1"), 16), MIN_WORKER_THREADS);
        assert_eq!(worker_threads(Some("0"), 6), 6);
        assert_eq!(worker_threads(Some("many"), 6), 6);
        assert_eq!(worker_threads(Some(""), 1), MIN_WORKER_THREADS);
    }

    #[test]
    fn built_runtime_applies_the_floor_and_keeps_a_larger_override() {
        let floored = build_runtime_with_override(Some("1")).expect("runtime builds");
        assert_eq!(floored.metrics().num_workers(), MIN_WORKER_THREADS);
        let kept = build_runtime_with_override(Some("4")).expect("runtime builds");
        assert_eq!(kept.metrics().num_workers(), 4);
    }

    #[inline(never)]
    fn consume_stack(depth: usize) -> u64 {
        let mut buf = [0u8; 64 * 1024];
        let idx = depth % buf.len();
        buf[idx] = depth as u8;
        std::hint::black_box(&buf);
        let deeper = if depth == 0 {
            0
        } else {
            consume_stack(depth - 1)
        };
        deeper.wrapping_add(buf[idx] as u64)
    }

    mod guard_tests {
        use super::WORKER_THREAD_STACK_SIZE;

        #[test]
        fn the_engine_test_script_gives_test_threads_the_worker_stack() {
            let script = include_str!("../../../scripts/test-engine.sh");
            assert!(
                script.contains(&format!("RUST_MIN_STACK:-{WORKER_THREAD_STACK_SIZE}")),
                "test-engine.sh must default RUST_MIN_STACK to WORKER_THREAD_STACK_SIZE"
            );
        }
    }

    #[test]
    fn worker_stack_holds_deep_nested_async_chain() {
        const {
            assert!(
                WORKER_THREAD_STACK_SIZE >= 8 * 1024 * 1024,
                "worker stack must exceed tokio's 2 MiB default with headroom"
            );
        }

        let rt = build_runtime().expect("runtime builds");
        let sum = rt.block_on(async {
            tokio::spawn(async { consume_stack(64) })
                .await
                .expect("deep-stack task joins without overflowing the worker stack")
        });
        let expected: u64 = (0..=64).sum();
        assert_eq!(
            sum, expected,
            "deep recursion ran every level to completion"
        );
    }
}
