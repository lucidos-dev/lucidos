//! The compactor's CPU-bound passes run off the runtime worker.
//!
//! Each test runs on a current-thread runtime. The handshake holds every
//! off-worker pass until a runtime timer fires, which happens only while the
//! one worker is free. A pass run inline would starve that timer.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;

use super::compactor_tests::{run_to_rest, seed_workspace, snapshot};
use super::{deps, deps_with, seed, EchoProvider};
use crate::engine::event_bus::EventBus;
use crate::engine::summary_tree::compactor::{Compactor, Drained};
use crate::engine::summary_tree::log::ThreadKind;
use crate::engine::summary_tree::off_worker::{
    off_worker, RuntimeTimerHandshake, OFF_WORKER_HANDSHAKE,
};
use crate::engine::summary_tree::{store, SummaryScope};
use crate::engine::thread_events::EventChannel;
use crate::test_support::{setup_test_db, teardown_test_db};

/// Runs `fut` with every off-worker pass held on the handshake, and releases
/// each pass after a runtime timer.
async fn released<F: Future>(handshake: &Arc<RuntimeTimerHandshake>, fut: F) -> F::Output {
    OFF_WORKER_HANDSHAKE
        .scope(handshake.clone(), async {
            tokio::select! {
                out = fut => out,
                never = handshake.release_steps_after_runtime_timer() => match never {},
            }
        })
        .await
}

#[tokio::test]
async fn a_thread_log_is_parsed_and_projected_off_the_worker() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    seed(
        &bus,
        thread,
        EventChannel::Chat,
        vec![
            json!({"type": "MessageReceived", "text": "paint the door", "mode": "human"}),
            json!({"type": "ResponseGenerated", "text": "The door is blue."}),
        ],
    )
    .await;

    let handshake = Arc::new(RuntimeTimerHandshake::default());
    let log = released(
        &handshake,
        store::load_thread_log_now(&pool, thread, ThreadKind::LucidosAgent),
    )
    .await
    .unwrap();

    assert_eq!(log.entries.len(), 2);
    assert_eq!(handshake.steps(), 1);
    assert!(!handshake.starved(), "the thread log was projected inline");
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_thread_drain_loads_and_sets_up_its_build_off_the_worker() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let c = Compactor::new(pool.clone(), bus.clone(), deps(EchoProvider::new()));

    let handshake = Arc::new(RuntimeTimerHandshake::default());
    let outcome = released(
        &handshake,
        c.drain(SummaryScope::Thread(fixture.chat), false),
    )
    .await
    .unwrap();

    assert_eq!(outcome, Drained::Complete);
    assert_eq!(
        handshake.steps(),
        2,
        "one thread-log load and one build setup"
    );
    assert!(!handshake.starved(), "a pass ran inline on the worker");
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_workspace_drain_dropped_during_its_build_setup_reloads_the_cached_nodes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let model = Arc::new(EchoProvider::new());
    let c = Compactor::new(pool.clone(), bus.clone(), deps_with(model.clone()));
    run_to_rest(&c).await;
    let built = snapshot(&pool).await;
    let calls = model.calls.load(Ordering::SeqCst);

    let handshake = Arc::new(RuntimeTimerHandshake::default());
    let drain = c.drain(SummaryScope::Workspace, false);
    let dropped = OFF_WORKER_HANDSHAKE
        .scope(handshake.clone(), async {
            tokio::select! {
                _ = drain => false,
                () = handshake.step_announced() => true,
            }
        })
        .await;
    assert!(
        dropped,
        "the drain finished before its build setup was held"
    );
    assert_eq!(handshake.steps(), 1);

    let outcome = released(&handshake, c.drain(SummaryScope::Workspace, false))
        .await
        .unwrap();

    assert_eq!(outcome, Drained::Complete);
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        calls,
        "an emptied node cache rebuilt the tree"
    );
    assert_eq!(snapshot(&pool).await, built);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
#[should_panic(expected = "the pass failed")]
async fn a_panic_off_the_worker_is_raised_in_the_caller() {
    off_worker(|| panic!("the pass failed")).await
}
