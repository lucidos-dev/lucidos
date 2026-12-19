use super::common::*;
use crate::engine::event_bus::EventBus;
use crate::engine::worktree_cleanup::DiskReading;
use crate::test_support::{setup_test_db, teardown_test_db};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use uuid::Uuid;

const LOW_DISK_TITLE: &str = "Low disk space on your machine";

async fn low_disk_alerts(
    rx: tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
) -> Vec<CapturedNotification> {
    drain_notifications(rx, Duration::from_millis(200))
        .await
        .into_iter()
        .filter(|n| n.title == LOW_DISK_TITLE)
        .collect()
}

#[tokio::test]
async fn soft_pressure_wakes_cleanup_without_sending_an_alert() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let (probe, _reading) = settable_probe(Some(48 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);
    let wake = monitor.cleanup_wake.clone();

    let rx = bus.subscribe();
    monitor.check_once().await;
    assert!(was_woken(&wake).await, "soft pressure must wake cleanup");
    monitor.check_once().await;
    monitor.check_once().await;

    let alerts = low_disk_alerts(rx).await;
    assert!(
        alerts.is_empty(),
        "48 GB free is soft pressure only and must never notify: {alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn critical_reading_waits_one_tick_for_cleanup_before_alerting() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let (probe, reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);
    let wake = monitor.cleanup_wake.clone();

    let rx = bus.subscribe();
    monitor.check_once().await;
    assert!(was_woken(&wake).await, "first critical tick wakes cleanup");
    assert!(
        low_disk_alerts(rx).await.is_empty(),
        "first critical tick waits for cleanup before alerting"
    );

    *reading.lock().unwrap() = Some(25 * GB);
    let rx = bus.subscribe();
    monitor.check_once().await;
    assert!(
        low_disk_alerts(rx).await.is_empty(),
        "recovering above hard on the next tick suppresses the alert"
    );

    *reading.lock().unwrap() = Some(15 * GB);
    let rx = bus.subscribe();
    monitor.check_once().await;
    assert!(
        low_disk_alerts(rx).await.is_empty(),
        "a fresh critical drop still gives cleanup one tick"
    );

    let rx = bus.subscribe();
    monitor.check_once().await;
    let alerts = low_disk_alerts(rx).await;
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    let body = &alerts[0].message;
    assert!(body.contains("Only 15.0 GB free"), "{body}");
    assert!(
        body.contains("volume hosting"),
        "body must call out the volume, not Lucidos itself: {body}"
    );
    assert_eq!(alerts[0].settings_view(), Some("disk-usage"));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stale_critical_reading_followed_by_recovery_sends_no_alert() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let mut monitor = make_monitor(
        bus.clone(),
        root,
        scripted_probe(&[15 * GB, 15 * GB, 232 * GB, 14 * GB, 14 * GB]),
    );

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    let after_recovery = low_disk_alerts(rx).await;
    assert!(
        after_recovery.is_empty(),
        "no alert when the fresh reading is above hard: {after_recovery:?}"
    );

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    let alerts = low_disk_alerts(rx).await;
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(
        alerts[0].message.contains("Only 14.0 GB free"),
        "{alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn staying_below_soft_does_not_re_alert() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let (probe, reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    for free in [
        Some(14 * GB),
        None,
        Some(25 * GB),
        Some(49 * GB),
        Some(15 * GB),
        Some(15 * GB),
    ] {
        *reading.lock().unwrap() = free;
        monitor.check_once().await;
    }

    let alerts = low_disk_alerts(rx).await;
    assert_eq!(
        alerts.len(),
        1,
        "one alert until recovery above soft: {alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_alert_re_arms_only_after_recovery_above_soft_and_cooldown() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let (probe, reading) = settable_probe(Some(15 * GB));
    let (clock, now) = settable_clock(1_000_000);
    let mut monitor = make_monitor(bus.clone(), root, probe);
    monitor.clock = clock;
    let soft = super::FREE_DISK_SOFT_BYTES;
    let cooldown = super::disk_monitor::ALERT_COOLDOWN.as_secs();

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;

    // Recover above soft, then drop again while still inside the 12-hour cooldown.
    *now.lock().unwrap() += cooldown - 60;
    *reading.lock().unwrap() = Some(soft + GB);
    monitor.check_once().await;
    *reading.lock().unwrap() = Some(15 * GB);
    monitor.check_once().await;
    monitor.check_once().await;
    assert_eq!(
        low_disk_alerts(rx).await.len(),
        1,
        "cooldown must suppress a second alert even after full recovery"
    );

    // Once the 12-hour cooldown passes after recovery above soft, a new critical episode alerts.
    let rx = bus.subscribe();
    *now.lock().unwrap() += 120;
    *reading.lock().unwrap() = Some(soft + GB);
    monitor.check_once().await;
    *reading.lock().unwrap() = Some(15 * GB);
    monitor.check_once().await;
    monitor.check_once().await;
    assert_eq!(
        low_disk_alerts(rx).await.len(),
        1,
        "a new critical episode after recovery and cooldown must alert"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_restarted_monitor_respects_the_persisted_volume_state() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let (clock, now) = settable_clock(2_000_000);

    let (probe1, _reading1) = settable_probe(Some(15 * GB));
    let mut first = make_monitor(bus.clone(), root.clone(), probe1);
    first.clock = clock.clone();

    let rx = bus.subscribe();
    first.check_once().await;
    first.check_once().await;
    assert_eq!(low_disk_alerts(rx).await.len(), 1);

    // Simulate an engine restart 5 minutes later while disk is still critical.
    *now.lock().unwrap() += 300;
    let (probe2, _reading2) = settable_probe(Some(15 * GB));
    let mut restarted = make_monitor(bus.clone(), root, probe2);
    restarted.clock = clock;

    let rx = bus.subscribe();
    restarted.check_once().await;
    restarted.check_once().await;
    assert!(
        low_disk_alerts(rx).await.is_empty(),
        "a restarted monitor must not resend while the volume state is disarmed or in cooldown"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn two_workspaces_on_the_same_volume_send_only_one_alert() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp_a, ws_dev) = fresh_workspace().await;
    let (_tmp_b, ws_personal) = fresh_workspace().await;
    let shared_state = ws_dev.join(".lucidos/shared-disk-alert-state.json");
    let (clock, _now) = settable_clock(3_000_000);

    let (probe_dev, _r1) = settable_probe(Some(15 * GB));
    let mut dev_monitor = make_monitor(bus.clone(), ws_dev, probe_dev);
    dev_monitor.alert_state_path = shared_state.clone();
    dev_monitor.volume_key = "dev-shared".to_string();
    dev_monitor.clock = clock.clone();

    let (probe_personal, _r2) = settable_probe(Some(15 * GB));
    let mut personal_monitor = make_monitor(bus.clone(), ws_personal, probe_personal);
    personal_monitor.alert_state_path = shared_state;
    personal_monitor.volume_key = "dev-shared".to_string();
    personal_monitor.clock = clock;

    let rx = bus.subscribe();
    dev_monitor.check_once().await;
    personal_monitor.check_once().await;
    dev_monitor.check_once().await;
    personal_monitor.check_once().await;

    let alerts = low_disk_alerts(rx).await;
    assert_eq!(
        alerts.len(),
        1,
        "only one workspace on a shared volume may alert: {alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_unwritable_state_file_falls_back_to_in_memory_gating() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    // Point alert_state_path through a regular file so parent creation fails.
    let blocker = root.join(".lucidos/not-a-dir");
    std::fs::create_dir_all(blocker.parent().unwrap()).unwrap();
    std::fs::write(&blocker, b"x").unwrap();

    let (probe, _reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);
    monitor.alert_state_path = blocker.join("disk-alert-state.json");

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    monitor.check_once().await;

    let alerts = low_disk_alerts(rx).await;
    assert_eq!(
        alerts.len(),
        1,
        "an unwritable state path must still alert once via in-memory fallback: {alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn ample_free_disk_sends_no_alert() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let (probe, _reading) = settable_probe(Some(232 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;

    let notifications = drain_notifications(rx, Duration::from_millis(200)).await;
    assert!(notifications.is_empty(), "{notifications:?}");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_small_volume_alerts_only_below_scaled_hard_threshold() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    // 20 GB volume -> soft = 5 GB, hard = 2 GB.
    let volume = |free| DiskReading {
        free_bytes: free,
        total_bytes: 20 * GB,
    };
    let (probe, reading) = settable_probe(None);
    let mut monitor = make_monitor(bus.clone(), root, probe);
    monitor.free_disk = {
        let reading = reading.clone();
        Arc::new(move || (*reading.lock().unwrap()).map(volume))
    };

    // Soft pressure (3 GB free, between 2 GB hard and 5 GB soft) sends no alert.
    *reading.lock().unwrap() = Some(3 * GB);
    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    assert!(drain_notifications(rx, Duration::from_millis(200))
        .await
        .is_empty());

    // Critical pressure (1.5 GB free, below 2 GB hard) alerts after confirmation tick.
    *reading.lock().unwrap() = Some(15 * GB / 10);
    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    let alerts = low_disk_alerts(rx).await;
    assert_eq!(alerts.len(), 1, "{alerts:?}");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_tiny_workspace_footprint_names_other_workspaces_or_apps() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let (probe, _reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;

    let alerts = low_disk_alerts(rx).await;
    assert_eq!(alerts.len(), 1);
    assert!(
        alerts[0].message.contains("other workspaces or apps"),
        "{alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_large_lucidos_footprint_suggests_cleanup() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let _wt = add_worktree_for_thread(&root, Uuid::new_v4(), true).await;
    let (probe, _reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);
    monitor.large_footprint_bytes = 1;

    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;

    let alerts = low_disk_alerts(rx).await;
    assert_eq!(alerts.len(), 1);
    assert!(
        alerts[0].message.contains("Settings → System → Disk Usage"),
        "{alerts:?}"
    );
    assert!(alerts[0].message.contains("clean idle ones"), "{alerts:?}");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stalled_emit_is_bounded_and_retried_with_a_fresh_reading() {
    let (_tmp, root) = fresh_workspace().await;
    let (stalled_bus, _stalled_rx) = EventBus::new(unresponsive_pool().await);
    let (probe, reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(Arc::new(stalled_bus), root, probe);
    let default_timeout = monitor.emit_timeout;
    monitor.emit_timeout = Duration::from_millis(200);

    // First tick enters PendingConfirmation; second tick attempts emit and times out.
    monitor.check_once().await;
    let started = Instant::now();
    monitor.check_once().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a stalled emit must not hold the monitor: took {:?}",
        started.elapsed()
    );

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    monitor.bus = bus.clone();
    monitor.emit_timeout = default_timeout;
    *reading.lock().unwrap() = Some(14 * GB);

    let rx = bus.subscribe();
    monitor.check_once().await;
    let alerts = low_disk_alerts(rx).await;
    assert_eq!(alerts.len(), 1, "the failed alert must retry: {alerts:?}");
    assert!(
        alerts[0].message.contains("Only 14.0 GB free"),
        "{alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_cleanup_cycle_stalled_on_the_database_does_not_delay_the_alert() {
    let (_tmp, root) = fresh_workspace().await;
    std::fs::create_dir_all(crate::engine::git_ops::worktrees_dir(&root).join("thread-deadbeef"))
        .unwrap();
    let stalled_pool = unresponsive_pool().await;
    let (stalled_bus, _stalled_rx) = EventBus::new(stalled_pool.clone());
    let mut worker = make_worker(stalled_pool, Arc::new(stalled_bus), root.clone());
    worker.soft_cap_bytes = u64::MAX;
    let cycle = tokio::spawn(async move { worker.run_once().await });

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (probe, _reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);

    let rx = bus.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        monitor.check_once().await;
        monitor.check_once().await;
    })
    .await
    .expect("the monitor must not wait on the stalled cycle");
    let alerts = low_disk_alerts(rx).await;
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(
        !cycle.is_finished(),
        "the cleanup cycle should still be blocked on the hung database"
    );

    cycle.abort();
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_monitor_wakes_cleanup_once_per_worsening() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_tmp, root) = fresh_workspace().await;
    let (probe, reading) = settable_probe(None);
    let mut monitor = make_monitor(Arc::new(bus), root, probe);
    let wake = monitor.cleanup_wake.clone();

    let mut woken = Vec::new();
    for free in [
        Some(100 * GB),
        Some(30 * GB),
        Some(30 * GB),
        None,
        Some(3 * GB),
        Some(3 * GB),
        Some(30 * GB),
        Some(100 * GB),
        Some(30 * GB),
    ] {
        *reading.lock().unwrap() = free;
        monitor.check_once().await;
        woken.push(was_woken(&wake).await);
    }
    assert_eq!(
        woken,
        [false, true, false, false, true, false, false, false, true]
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_monitor_wakes_cleanup_while_the_database_is_stalled() {
    let (_tmp, root) = fresh_workspace().await;
    let (stalled_bus, _stalled_rx) = EventBus::new(unresponsive_pool().await);
    let (probe, _reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(Arc::new(stalled_bus), root, probe);
    monitor.emit_timeout = Duration::from_millis(200);
    let wake = monitor.cleanup_wake.clone();

    tokio::time::timeout(Duration::from_secs(5), monitor.check_once())
        .await
        .expect("a stalled emit must not hold the monitor");
    assert!(was_woken(&wake).await);
}

#[tokio::test]
async fn in_flight_claim_that_fails_does_not_disarm_peer_workspace() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp_a, root_a) = fresh_workspace().await;
    let (_tmp_b, root_b) = fresh_workspace().await;
    let state_dir = TempDir::new().unwrap();
    let state_path = state_dir.path().join("disk-alert-state.json");
    let (clock, _now) = settable_clock(100_000);

    let (stalled_bus, _stalled_rx) = EventBus::new(unresponsive_pool().await);
    let (probe_a, _) = settable_probe(Some(15 * GB));
    let mut monitor_a = make_monitor(Arc::new(stalled_bus), root_a, probe_a);
    monitor_a.alert_state_path = state_path.clone();
    monitor_a.volume_key = "dev-peer-race".to_string();
    monitor_a.clock = clock.clone();
    monitor_a.emit_timeout = Duration::from_millis(300);

    let (probe_b, _) = settable_probe(Some(15 * GB));
    let mut monitor_b = make_monitor(bus.clone(), root_b, probe_b);
    monitor_b.alert_state_path = state_path.clone();
    monitor_b.volume_key = "dev-peer-race".to_string();
    monitor_b.clock = clock;

    // Both enter PendingConfirmation on tick 1.
    monitor_a.check_once().await;
    monitor_b.check_once().await;

    // A claims and stalls; while A holds the provisional claim, B ticks and skips without disarming.
    let rx = bus.subscribe();
    let a_tick = tokio::spawn(async move {
        monitor_a.check_once().await;
        monitor_a
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    monitor_b.check_once().await;
    let _monitor_a = a_tick.await.unwrap();
    assert!(
        low_disk_alerts(rx).await.is_empty(),
        "B should defer while A's provisional claim is active"
    );

    // After A's emit fails and releases the claim, B must alert on its next tick.
    let rx = bus.subscribe();
    monitor_b.check_once().await;
    let alerts = low_disk_alerts(rx).await;
    assert_eq!(
        alerts.len(),
        1,
        "peer must still alert after A's failed claim is released: {alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn expired_provisional_claim_from_crashed_engine_allows_alert() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let state_dir = TempDir::new().unwrap();
    let state_path = state_dir.path().join("disk-alert-state.json");
    let (clock, now) = settable_clock(100_000);

    // Simulate a process that crashed after writing a provisional claim.
    std::fs::write(
        &state_path,
        r#"{"dev-crashed":{"armed":true,"last_alerted_at":null,"claim_expires_at":100040}}"#,
    )
    .unwrap();

    let (probe, _) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);
    monitor.alert_state_path = state_path;
    monitor.volume_key = "dev-crashed".to_string();
    monitor.clock = clock;

    // Tick 1 enters PendingConfirmation; tick 2 sees active lease and defers.
    monitor.check_once().await;
    let rx = bus.subscribe();
    monitor.check_once().await;
    assert!(low_disk_alerts(rx).await.is_empty());

    // Once the lease expires, the alert goes out without waiting for soft recovery.
    *now.lock().unwrap() = 100_041;
    let rx = bus.subscribe();
    monitor.check_once().await;
    assert_eq!(low_disk_alerts(rx).await.len(), 1);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn recovery_on_final_reprobe_resets_pressure_level_for_next_wake() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let probe = scripted_probe(&[
        15 * GB, // tick 1: enter Hard -> PendingConfirmation (wake #1)
        15 * GB, // tick 2 start: still Hard
        30 * GB, // tick 2 final re-probe: recovered to Soft
        15 * GB, // tick 3: drops back to Hard -> must wake again
    ]);
    let mut monitor = make_monitor(bus.clone(), root, probe);
    let wake = monitor.cleanup_wake.clone();

    monitor.check_once().await;
    assert!(was_woken(&wake).await);

    let rx = bus.subscribe();
    monitor.check_once().await;
    assert!(low_disk_alerts(rx).await.is_empty());
    assert!(!was_woken(&wake).await);

    monitor.check_once().await;
    assert!(
        was_woken(&wake).await,
        "dropping back to Hard after a final-reprobe recovery must wake cleanup"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[cfg(unix)]
#[tokio::test]
async fn failed_rearm_write_does_not_let_stale_shared_disarm_suppress_after_cooldown() {
    use std::os::unix::fs::PermissionsExt;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let bus = Arc::new(bus);
    let (_tmp, root) = fresh_workspace().await;
    let state_dir = TempDir::new().unwrap();
    let state_path = state_dir.path().join("disk-alert-state.json");
    let (clock, now) = settable_clock(100_000);
    let (probe, reading) = settable_probe(Some(15 * GB));
    let mut monitor = make_monitor(bus.clone(), root, probe);
    monitor.alert_state_path = state_path.clone();
    monitor.volume_key = "dev-readonly".to_string();
    monitor.clock = clock;

    // Send first alert while directory is writable.
    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    assert_eq!(low_disk_alerts(rx).await.len(), 1);

    // Make the lock file read-only while leaving the JSON file readable so shared writes fail.
    let lock_path = state_path.with_extension("lock");
    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o444)).unwrap();

    // Recover above soft: local state re-arms, shared write fails.
    *reading.lock().unwrap() = Some(60 * GB);
    monitor.check_once().await;
    let persisted = std::fs::read_to_string(&state_path).unwrap();
    assert!(
        persisted.contains("\"armed\":false"),
        "shared state should still hold stale armed=false after failed write: {persisted}"
    );

    // Advance past cooldown and drop critical again: must still alert via in-memory fallback.
    *now.lock().unwrap() += 12 * 60 * 60 + 1;
    *reading.lock().unwrap() = Some(15 * GB);
    let rx = bus.subscribe();
    monitor.check_once().await;
    monitor.check_once().await;
    let alerts = low_disk_alerts(rx).await;

    // Restore permissions before TempDir cleanup.
    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert_eq!(
        alerts.len(),
        1,
        "stale readable shared disarm must not override local recovery after write failure: {alerts:?}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}
