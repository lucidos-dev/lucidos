#[tokio::test]
async fn automatic_build_policy_is_workspace_persistent_and_defaults_to_auto() {
    use lucidos_core::core::prefs;
    use lucidos_engine::engine::LucidosEngine;
    use lucidos_engine::test_support::{seed_preference, setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    assert!(LucidosEngine::automatic_source_builds_enabled_for_pool(&pool).await);
    seed_preference(&pool, prefs::FOLLOW_MAIN_BUILD.key(), "on-switch")
        .await
        .unwrap();
    assert!(!LucidosEngine::automatic_source_builds_enabled_for_pool(&pool).await);
    seed_preference(&pool, prefs::FOLLOW_MAIN_BUILD.key(), "auto")
        .await
        .unwrap();
    assert!(LucidosEngine::automatic_source_builds_enabled_for_pool(&pool).await);
    teardown_test_db(&db).await;
}

#[test]
fn following_never_restarts_the_engine() {
    let source = include_str!("follow_main.rs");
    let code = source.split("#[cfg(test)]").next().unwrap();
    for forbidden in ["restart", "request_switch", "exit("] {
        let calls = code
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .any(|l| l.contains(forbidden));
        assert!(!calls, "follow_main.rs must not call {forbidden}");
    }
    assert!(code.contains("automatic_background_rebuild().await"));
}

#[tokio::test]
async fn a_waiting_change_counts_before_its_handoff_is_recorded() {
    use super::{handoff_recorded, waits_for_another_host, LandingSetting, LaneSnapshot};
    use lucidos_engine::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let lane = |setting, waiting| LaneSnapshot {
        setting,
        waiting,
        ..LaneSnapshot::default()
    };
    let queued = vec![uuid::Uuid::new_v4()];
    let another = lane(LandingSetting::AnotherHost, queued.clone());
    assert!(waits_for_another_host(&pool, &another).await);
    assert!(
        !handoff_recorded(&pool, &another).await,
        "a lagging snapshot never sets the landing order"
    );
    let idle = lane(LandingSetting::AnotherHost, Vec::new());
    assert!(!waits_for_another_host(&pool, &idle).await);
    let here = lane(LandingSetting::Here, queued);
    assert!(!waits_for_another_host(&pool, &here).await);
    teardown_test_db(&db).await;
}

#[test]
fn the_landing_order_reads_the_recorded_handoff_only() {
    let source = include_str!("follow_main.rs");
    let host = source
        .split_once("impl FollowHost for LucidosEngine")
        .unwrap()
        .1;
    let body = host.split_once("async fn landing_order").unwrap().1;
    let body = body.split_once("fn follow_nudge").unwrap().0;
    assert!(body.contains("handoff_recorded("));
    assert!(!body.contains("changes_handed_off("));
    assert!(!body.contains("waits_for_another_host("));
}
