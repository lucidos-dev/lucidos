use lucidos_engine::core::changes::ChangeStatus;
use lucidos_engine::core::prefs;
use lucidos_engine::core::PreferenceStore;
use lucidos_engine::engine::event_bus::EventBus;
use lucidos_engine::engine::git_ops::LandingOrder;
use lucidos_engine::engine::thread_events::{MessageOrigin, ThreadEvent};
use lucidos_engine::engine::thread_hold::{
    bring_back_on_unarchive, hold_set_aside_changes, lift_hold_on_archive, place_hold, resume_hold,
    thread_hold, HoldChange, SET_ASIDE_HOLD_REASON,
};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::test_support::{
    boot_mock_engine, seed_idle_coding_thread, seed_thread_event, setup_test_db, teardown_test_db,
};
use lucidos_landing::LandingServiceImpl;
use uuid::Uuid;

fn device() -> Option<MessageOrigin> {
    Some(MessageOrigin::Device {
        device_id: "test-device".into(),
    })
}

async fn propose(bus: &EventBus, thread_id: Uuid) -> Uuid {
    let change_id = Uuid::new_v4();
    seed_thread_event(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: change_id.to_string(),
            description: Some("held work".into()),
            files: vec!["a.rs".into()],
            requires_restart: false,
            origin: None,
            commit_sha: None,
            branch_name: format!("claude-code/{change_id}"),
            repo_root: "/r".into(),
            hardened: true,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;
    change_id
}

async fn set_aside_by_no_hold(bus: &EventBus, thread_id: Uuid, change_id: Uuid) {
    seed_thread_event(
        bus,
        thread_id,
        ThreadEvent::ChangeSetAside {
            change_id: change_id.to_string(),
            hold_id: None,
        },
    )
    .await;
}

async fn status(engine: &LucidosEngine, change_id: Uuid) -> ChangeStatus {
    engine
        .changes()
        .get_by_id(change_id)
        .await
        .unwrap()
        .expect("change row")
        .status()
}

#[tokio::test]
async fn resume_brings_back_only_the_changes_its_hold_set_aside() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let root = seed_idle_coding_thread(bus, None).await;
    let child = seed_idle_coding_thread(bus, Some(root)).await;
    let older = propose(bus, root).await;
    set_aside_by_no_hold(bus, root, older).await;
    let pending_root = propose(bus, root).await;
    let pending_child = propose(bus, child).await;

    place_hold(&engine, root, "park", None, device())
        .await
        .unwrap();
    for change in [older, pending_root, pending_child] {
        assert_eq!(status(&engine, change).await, ChangeStatus::SetAside);
    }

    resume_hold(&engine, root, device()).await.unwrap();
    assert_eq!(status(&engine, pending_root).await, ChangeStatus::Pending);
    assert_eq!(status(&engine, pending_child).await, ChangeStatus::Pending);
    assert_eq!(
        status(&engine, older).await,
        ChangeStatus::SetAside,
        "a change set aside before the Hold stays set aside"
    );
    drop(pool);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_archive_lift_brings_nothing_back() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let thread = seed_idle_coding_thread(bus, None).await;
    let change = propose(bus, thread).await;
    place_hold(&engine, thread, "park", None, device())
        .await
        .unwrap();
    assert_eq!(
        lift_hold_on_archive(bus, thread, device()).await.unwrap(),
        HoldChange::Recorded
    );
    assert!(thread_hold(&pool, thread).await.unwrap().is_none());
    assert_eq!(status(&engine, change).await, ChangeStatus::SetAside);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_upgrade_holds_a_live_thread_with_a_set_aside_change() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let live = seed_idle_coding_thread(bus, None).await;
    let archived = seed_idle_coding_thread(bus, None).await;
    let live_change = propose(bus, live).await;
    let archived_change = propose(bus, archived).await;
    set_aside_by_no_hold(bus, live, live_change).await;
    set_aside_by_no_hold(bus, archived, archived_change).await;
    seed_thread_event(bus, archived, ThreadEvent::ThreadArchived).await;

    hold_set_aside_changes(bus, None).await;
    let hold = thread_hold(&pool, live)
        .await
        .unwrap()
        .expect("live thread held");
    assert_eq!(hold.reason, SET_ASIDE_HOLD_REASON);
    assert!(thread_hold(&pool, archived).await.unwrap().is_none());

    let events_before: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap();
    hold_set_aside_changes(bus, None).await;
    let events_after: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(events_before, events_after, "a second boot records nothing");

    resume_hold(&engine, live, device()).await.unwrap();
    assert_eq!(status(&engine, live_change).await, ChangeStatus::Pending);
    assert_eq!(
        status(&engine, archived_change).await,
        ChangeStatus::SetAside
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_set_aside_change_holds_its_thread() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let thread = seed_idle_coding_thread(bus, None).await;
    let change = propose(bus, thread).await;
    engine
        .set_aside_change(change, None, device())
        .await
        .unwrap();
    let hold = thread_hold(&pool, thread)
        .await
        .unwrap()
        .expect("thread held");
    assert_eq!(hold.root_thread_id, thread);
    resume_hold(&engine, thread, device()).await.unwrap();
    assert_eq!(status(&engine, change).await, ChangeStatus::Pending);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn unarchive_brings_back_the_kept_work() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    LandingServiceImpl::register(&engine);
    let bus = &engine.event_bus;
    let thread = seed_idle_coding_thread(bus, None).await;
    let change = propose(bus, thread).await;
    seed_thread_event(bus, thread, ThreadEvent::ThreadArchived).await;
    set_aside_by_no_hold(bus, thread, change).await;
    seed_thread_event(bus, thread, ThreadEvent::ThreadUnarchived).await;
    bring_back_on_unarchive(&engine, thread, device()).await;
    assert_eq!(status(&engine, change).await, ChangeStatus::Pending);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_landing_setting_reset_waits_for_the_landing_gate() {
    let (pool, db_name) = setup_test_db().await;
    pool.close().await;
    let (engine, _workspace) = boot_mock_engine(&db_name).await;
    LandingServiceImpl::register(&engine);
    let key = prefs::LANDING_SETTING.key();
    PreferenceStore::set(&engine.pool, &engine.event_bus, key, "another-host", None)
        .await
        .unwrap();

    let gate = engine
        .lock_landing_setting_gate()
        .await
        .expect("landing gate registered");
    let reset = tokio::spawn({
        let engine = engine.clone();
        async move { engine.apply_preference_reset(key, None).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !reset.is_finished(),
        "the reset ran past a held landing gate"
    );
    let stored = PreferenceStore::get_all(&engine.pool).await.unwrap();
    assert_eq!(stored.get(key).map(String::as_str), Some("another-host"));
    drop(gate);
    assert!(reset.await.unwrap().unwrap());
    drop(engine);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn landing_order_resolves_through_registered_service_without_recursing() {
    let (pool, db_name) = setup_test_db().await;
    pool.close().await;
    let (engine, _workspace) = boot_mock_engine(&db_name).await;
    LandingServiceImpl::register(&engine);
    // An unpaired test engine with no gateway port resolves to LocalFirst without recursing.
    assert_eq!(engine.landing_order().await, LandingOrder::LocalFirst);
    drop(engine);
    teardown_test_db(&db_name).await;
}
