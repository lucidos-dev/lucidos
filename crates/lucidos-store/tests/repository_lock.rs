use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use lucidos_store::core::repository_lock::MAIN_LOCKS;

#[tokio::test(start_paused = true)]
async fn main_locks_serialize_time_out_and_name_their_holders() {
    a_bounded_repo_wait_times_out_and_leaves_the_lock_available().await;
    the_merge_lock_serializes_concurrent_access().await;
    named_and_caller_holders_track_and_clear_on_drop().await;
    lock_main_preserves_merge_then_repo_order_and_handoff_names().await;
}

async fn a_bounded_repo_wait_times_out_and_leaves_the_lock_available() {
    let held = MAIN_LOCKS.lock_repo().await;
    let wait = Duration::from_secs(20);
    let started = tokio::time::Instant::now();
    assert!(MAIN_LOCKS.lock_repo_with_timeout(wait).await.is_none());
    let elapsed = started.elapsed();
    assert!((wait..wait + Duration::from_millis(10)).contains(&elapsed));

    drop(held);
    assert!(MAIN_LOCKS.lock_repo_with_timeout(wait).await.is_some());
    assert_eq!(started.elapsed(), elapsed);
}

async fn the_merge_lock_serializes_concurrent_access() {
    let counter = Arc::new(AtomicU32::new(0));
    let max_concurrent = Arc::new(AtomicU32::new(0));
    let handles: Vec<_> = (0..5)
        .map(|_| {
            let counter = counter.clone();
            let max_concurrent = max_concurrent.clone();
            tokio::spawn(async move {
                let _guard = MAIN_LOCKS.lock_merge().await;
                let active = counter.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(active, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                counter.fetch_sub(1, Ordering::SeqCst);
            })
        })
        .collect();
    for handle in handles {
        handle.await.unwrap();
    }
    assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
}

async fn named_and_caller_holders_track_and_clear_on_drop() {
    assert_eq!(MAIN_LOCKS.describe_holders(), "merge=free, repo=free");

    let name = "landing_lane:publish_clean_pass";
    let merge = MAIN_LOCKS.lock_merge_named(name).await;
    assert_eq!(MAIN_LOCKS.merge_holder().as_deref(), Some(name));
    assert_eq!(MAIN_LOCKS.repo_holder(), None);
    assert_eq!(
        MAIN_LOCKS.describe_holders(),
        format!("merge={name}, repo=free")
    );

    let repo = MAIN_LOCKS.lock_repo().await;
    let caller = MAIN_LOCKS.repo_holder().expect("repo holder must be set");
    assert!(caller.contains("tests/repository_lock.rs:"), "got {caller}");

    drop(repo);
    assert_eq!(MAIN_LOCKS.repo_holder(), None);
    assert_eq!(MAIN_LOCKS.merge_holder().as_deref(), Some(name));

    drop(merge);
    assert_eq!(MAIN_LOCKS.describe_holders(), "merge=free, repo=free");
}

async fn lock_main_preserves_merge_then_repo_order_and_handoff_names() {
    let held_repo = MAIN_LOCKS.lock_repo_named("data_write").await;
    let name = "apply:repo_clean_check";

    let main_task = tokio::spawn(async move {
        let main_lock = MAIN_LOCKS.lock_main_named(name).await;
        let snapshot = MAIN_LOCKS.describe_holders();
        drop(main_lock);
        snapshot
    });

    while MAIN_LOCKS.merge_holder().as_deref() != Some(name) {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        MAIN_LOCKS.describe_holders(),
        format!("merge={name}, repo=data_write")
    );

    drop(held_repo);
    let held_both = main_task.await.unwrap();
    assert_eq!(held_both, format!("merge={name}, repo={name}"));
    assert_eq!(MAIN_LOCKS.describe_holders(), "merge=free, repo=free");
}
