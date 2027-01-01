use super::*;
use crate::engine::build_watch_restart::{OutcomeKind, RestartRecord, RECORD_FILE};

fn repo_scripts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts")
}

/// A checkout with an app directory at `crates/lucidos-app`, so the
/// app-relative script paths resolve inside the sandbox.
struct Fixture {
    _root: tempfile::TempDir,
    app: WatchedApp,
}

impl Fixture {
    /// The scripts are the real ones. Every one takes the build-watch
    /// directory as an argument, so nothing reaches this checkout.
    fn with_real_scripts() -> Self {
        let fixture = Self::bare();
        let root = fixture.app.join("../..");
        std::os::unix::fs::symlink(repo_scripts(), root.join("scripts")).unwrap();
        fixture
    }

    fn bare() -> Self {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("crates/lucidos-app");
        std::fs::create_dir_all(build_watch::dir(&app)).unwrap();
        let app = WatchedApp::at(&app, VersionTracking::PinnedToBuild).unwrap();
        Self { _root: root, app }
    }

    fn dir(&self) -> PathBuf {
        build_watch::dir(&self.app)
    }

    fn write_record(&self, record: &RestartRecord) {
        std::fs::write(
            self.dir().join(RECORD_FILE),
            serde_json::to_string(record).unwrap(),
        )
        .unwrap();
    }

    fn record(&self) -> RestartRecord {
        read_record(&self.dir()).expect("a restart record")
    }
}

fn now_ms() -> i64 {
    crate::engine::now_epoch_millis()
}

#[test]
fn a_running_watcher_shows_no_notice() {
    assert_eq!(notice_for(Derived::Running, Some((1, None)), "7@1"), None);
}

#[test]
fn a_stop_shows_only_once_its_report_is_due() {
    assert_eq!(notice_for(Derived::Stopped, None, "7@1"), None);
    assert_eq!(
        notice_for(
            Derived::Stopped,
            Some((5_000, Some("sigterm".into()))),
            "7@1"
        ),
        Some(FrontendBuildWatch::Stopped {
            notice_id: "stop:7@1".into(),
            since_ms: 5_000,
            cause: Some("sigterm".into()),
            acknowledged: false,
        })
    );
}

#[test]
fn restart_notices_are_keyed_by_their_restart() {
    assert_eq!(
        notice_for(
            Derived::Restarting {
                restart_id: "r1".into(),
                deadline_ms: 9,
            },
            None,
            "none"
        ),
        Some(FrontendBuildWatch::Restarting {
            restart_id: "r1".into(),
            deadline_ms: 9,
        })
    );
    let failed = notice_for(
        Derived::FirstBuildFailed {
            restart_id: "r1".into(),
        },
        None,
        "none",
    )
    .unwrap();
    assert_eq!(failed.notice_id(), Some("restart:r1"));
    let failed = notice_for(
        Derived::RestartFailed {
            restart_id: "r2".into(),
            reason: "timed_out".into(),
        },
        None,
        "none",
    )
    .unwrap();
    assert_eq!(failed.notice_id(), Some("restart:r2"));
}

fn arrange_interrupted_publish(app: &Path) {
    let prev = app.join("dist.prev");
    std::fs::create_dir_all(&prev).unwrap();
    std::fs::write(prev.join("index.html"), "last good").unwrap();
}

#[test]
fn a_free_watch_lock_lets_the_last_good_dist_come_back() {
    let fixture = Fixture::bare();
    arrange_interrupted_publish(&fixture.app);
    restore_last_good_dist(&fixture.app);
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("dist/index.html")).unwrap(),
        "last good"
    );
    assert!(!fixture.app.join("dist.prev").exists());
}

#[test]
fn a_held_watch_lock_leaves_dist_to_its_watcher() {
    let fixture = Fixture::bare();
    arrange_interrupted_publish(&fixture.app);
    let _watcher = OwnerLock::acquire(&build_watch::watch_lock_path(&fixture.app)).unwrap();
    restore_last_good_dist(&fixture.app);
    assert!(!fixture.app.join("dist").exists());
    assert!(fixture.app.join("dist.prev/index.html").is_file());
}

#[test]
fn a_servable_dist_is_never_replaced() {
    let fixture = Fixture::bare();
    arrange_interrupted_publish(&fixture.app);
    std::fs::create_dir_all(fixture.app.join("dist")).unwrap();
    std::fs::write(fixture.app.join("dist/index.html"), "current").unwrap();
    restore_last_good_dist(&fixture.app);
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("dist/index.html")).unwrap(),
        "current"
    );
}

#[tokio::test]
async fn the_start_script_runs_in_its_own_process_group() {
    let fixture = Fixture::bare();
    let scripts = fixture.app.join("../../scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("build-watch-start.sh"),
        "pgid=$(ps -o pgid= -p $$ | tr -d ' ')\n\
         echo \"$$ $pgid $LUCIDOS_BUILD_WATCH_RESTART_ID\" > \"$1/.build-watch/started.tmp\"\n\
         mv \"$1/.build-watch/started.tmp\" \"$1/.build-watch/started\"\n",
    )
    .unwrap();
    spawn_start(
        &fixture.app,
        &BuildWatchRestart {
            restart_id: "r-group".into(),
            deadline_ms: now_ms() + 60_000,
        },
    );
    let report = fixture.dir().join("started");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !report.is_file() {
        assert!(Instant::now() < deadline, "the start stub never ran");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let text = std::fs::read_to_string(report).unwrap();
    let fields: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "{text:?}");
    assert_eq!(fields[0], fields[1], "the start script leads its own group");
    let own_group = unsafe { libc::getpgrp() }.to_string();
    assert_ne!(fields[1], own_group);
    assert_eq!(fields[2], "r-group");
}

#[tokio::test]
async fn a_start_that_never_recorded_a_watcher_settles_as_exited() {
    let fixture = Fixture::with_real_scripts();
    let requested = now_ms() - 20_000;
    fixture.write_record(&RestartRecord {
        restart_id: "r-gone".into(),
        requested_at_ms: requested,
        deadline_ms: requested + 180_000,
        ..RestartRecord::default()
    });

    settle_restart(&fixture.app).await.unwrap();

    let outcome = fixture.record().outcome.expect("settled");
    assert_eq!(outcome.kind, OutcomeKind::RestartFailed);
    assert_eq!(outcome.reason.as_deref(), Some("watcher_exited"));
    assert_eq!(outcome.leader_state.as_deref(), Some("gone"));
    assert_eq!(outcome.stop_id.as_deref(), Some("none"));
    let obs = observe(&fixture.app, None).await;
    assert_eq!(
        derive(Some(&fixture.record()), &obs),
        Derived::RestartFailed {
            restart_id: "r-gone".into(),
            reason: "watcher_exited".into(),
        }
    );
}

#[tokio::test]
async fn a_lock_held_outside_the_record_settles_as_held_outside() {
    let fixture = Fixture::with_real_scripts();
    let _outside = OwnerLock::acquire(&build_watch::watch_lock_path(&fixture.app)).unwrap();
    let requested = now_ms() - 20_000;
    fixture.write_record(&RestartRecord {
        restart_id: "r-held".into(),
        requested_at_ms: requested,
        deadline_ms: requested + 180_000,
        ..RestartRecord::default()
    });

    let obs = observe(&fixture.app, None).await;
    assert_eq!(obs.leader, LeaderState::HeldOutside);
    settle_restart(&fixture.app).await.unwrap();

    let outcome = fixture.record().outcome.expect("settled");
    assert_eq!(outcome.reason.as_deref(), Some("held_outside"));
}

#[tokio::test]
async fn a_restart_past_its_deadline_claims_then_settles_the_timeout() {
    let fixture = Fixture::with_real_scripts();
    let requested = now_ms() - 200_000;
    fixture.write_record(&RestartRecord {
        restart_id: "r-late".into(),
        requested_at_ms: requested,
        deadline_ms: requested + 180_000,
        ..RestartRecord::default()
    });

    settle_restart(&fixture.app).await.unwrap();

    let record = fixture.record();
    assert!(record.timing_out.is_some(), "the claim is kept as history");
    let outcome = record.outcome.expect("settled");
    assert_eq!(outcome.reason.as_deref(), Some("timed_out"));
}

#[tokio::test]
async fn a_settled_restart_is_left_alone() {
    let fixture = Fixture::with_real_scripts();
    let requested = now_ms() - 200_000;
    fixture.write_record(&RestartRecord {
        restart_id: "r-done".into(),
        requested_at_ms: requested,
        deadline_ms: requested + 180_000,
        outcome: Some(crate::engine::build_watch_restart::Outcome {
            kind: OutcomeKind::Running,
            reason: None,
            settled_at_ms: requested + 1,
            watcher_token: None,
            leader_state: None,
            stop_id: None,
        }),
        ..RestartRecord::default()
    });
    let before = std::fs::read_to_string(fixture.dir().join(RECORD_FILE)).unwrap();

    settle_restart(&fixture.app).await.unwrap();

    let after = std::fs::read_to_string(fixture.dir().join(RECORD_FILE)).unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn ok_on_a_stop_notice_hides_it_now_and_after_a_restart() {
    use lucidos_engine::test_support::{boot_mock_engine, setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db_name).await;
    crate::engine::service::register(&engine);
    let stop = FrontendBuildWatch::Stopped {
        notice_id: "stop:41@5000".into(),
        since_ms: 1_000,
        cause: None,
        acknowledged: false,
    };
    engine.publish_build_watch(Some(stop.clone())).await;

    engine
        .acknowledge_build_watch_notice(
            "stop:41@5000".into(),
            MessageOrigin::Device {
                device_id: "test-device".into(),
            },
        )
        .await
        .expect("the ack saves");

    let mut acknowledged = stop;
    acknowledged.acknowledge();
    assert_eq!(
        *boot_service(&engine).frontend_build_watch.lock().unwrap(),
        Some(acknowledged)
    );
    assert!(engine.build_watch_notice_acknowledged("stop:41@5000").await);
    assert!(!engine.build_watch_notice_acknowledged("stop:52@9000").await);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db_name).await;
}
