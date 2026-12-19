use super::*;
use serde_json::json;

fn args(on: Value, timeout: Value, reason: &str) -> Value {
    json!({ "on": on, "timeout_secs": timeout, "reason": reason })
}

#[test]
fn a_well_formed_subscription_list_parses() {
    let subs = parse_subscriptions(&json!({
        "on": [
            {"event_type": "ChangeProposed"},
            {"event_type": "ResponseGenerated", "condition": {"thread_id": "abc"}},
        ]
    }))
    .expect("valid");
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[0].event_type, "ChangeProposed");
    assert!(subs[0].condition.is_none());
    assert_eq!(subs[1].condition, Some(json!({"thread_id": "abc"})));
}

#[test]
fn an_empty_on_list_is_refused_because_nothing_could_match_it() {
    let err = parse_subscriptions(&json!({ "on": [] })).unwrap_err();
    assert!(err.contains("nothing could ever match"), "{err}");
}

#[test]
fn a_missing_on_list_is_refused() {
    let err = parse_subscriptions(&json!({})).unwrap_err();
    assert!(err.contains("`on`"), "{err}");
}

#[test]
fn a_streaming_event_is_refused_with_something_to_do_instead() {
    let err = parse_subscriptions(&json!({ "on": [{"event_type": "TextStreamed"}] })).unwrap_err();
    assert!(err.contains("per-token streaming"), "{err}");
    assert!(
        err.contains("ResponseGenerated"),
        "names a usable alternative: {err}"
    );
}

#[test]
fn the_event_wait_family_is_refused_as_self_satisfying() {
    for name in ["EventWaitStarted", "EventWaitDelivered", "EventWaitExpired"] {
        let err = parse_subscriptions(&json!({ "on": [{"event_type": name}] })).unwrap_err();
        assert!(err.contains("satisfy itself"), "{name}: {err}");
    }
}

#[test]
fn a_persisted_system_event_is_accepted() {
    for name in ["NotificationCreated", "BackupCompleted"] {
        let subs = parse_subscriptions(&json!({ "on": [{"event_type": name}] }))
            .expect("persisted means awaitable");
        assert_eq!(subs[0].event_type, name);
    }
}

#[test]
fn a_transient_system_frame_is_refused_and_names_the_terminal_event() {
    let err =
        parse_subscriptions(&json!({ "on": [{"event_type": "BackupProgress"}] })).unwrap_err();
    assert!(err.contains("transient"), "{err}");
    assert!(
        err.contains("BackupCompleted"),
        "names what to wait on instead: {err}"
    );
}

#[test]
fn an_unknown_name_is_accepted_because_it_may_be_a_domain_event() {
    let subs = parse_subscriptions(&json!({ "on": [{"event_type": "ReleasePublished"}] }))
        .expect("accepted");
    assert_eq!(subs[0].event_type, "ReleasePublished");
}

#[test]
fn one_blocked_entry_refuses_the_whole_list() {
    let err = parse_subscriptions(&json!({
        "on": [{"event_type": "ChangeProposed"}, {"event_type": "ThoughtStreamed"}]
    }))
    .unwrap_err();
    assert!(err.contains("ThoughtStreamed"), "{err}");
}

#[test]
fn timeout_secs_is_required_and_says_why() {
    let err = parse_timeout_secs(&json!({})).unwrap_err();
    assert!(err.contains("required"), "{err}");
    assert!(err.contains("no unbounded wait"), "{err}");
}

#[test]
fn timeout_secs_is_bounded_at_both_ends() {
    assert!(parse_timeout_secs(&json!({"timeout_secs": 0}))
        .unwrap_err()
        .contains("at least 1"));
    let over = parse_timeout_secs(&json!({"timeout_secs": MAX_TIMEOUT_SECS + 1})).unwrap_err();
    assert!(over.contains("24 hours"), "{over}");
    assert!(
        over.contains("trigger"),
        "for a longer wait the right shape is a trigger: {over}"
    );
    assert_eq!(
        parse_timeout_secs(&json!({"timeout_secs": MAX_TIMEOUT_SECS})).unwrap(),
        MAX_TIMEOUT_SECS,
        "the cap itself is allowed"
    );
}

#[test]
fn timeout_secs_must_be_a_whole_number() {
    let err = parse_timeout_secs(&json!({"timeout_secs": "an hour"})).unwrap_err();
    assert!(err.contains("whole number"), "{err}");
}

#[test]
fn describe_subscriptions_reads_as_the_or_it_is() {
    use crate::core::event_subscription::EventSubscription;
    let on = vec![
        EventSubscription {
            event_type: "ChangeProposed".into(),
            condition: None,
        },
        EventSubscription {
            event_type: "ResponseGenerated".into(),
            condition: Some(json!({"thread_id": "abc"})),
        },
    ];
    let text = describe_subscriptions(&on);
    assert!(
        text.contains("ChangeProposed or ResponseGenerated"),
        "{text}"
    );
    assert!(text.contains("where"), "{text}");
}

#[tokio::test]
async fn a_delivered_event_is_excluded_from_the_lookback() {
    use crate::engine::event_bus::EventBus;
    use crate::engine::thread_events::ThreadEvent;
    use crate::test_support::{seed_thread_event, setup_test_db, teardown_test_db};

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = uuid::Uuid::new_v4();

    assert!(
        delivered_event_ids(&pool, thread_id, ARMING_LOOKBACK_SECS)
            .await
            .unwrap()
            .is_empty(),
        "a thread handed nothing excludes nothing"
    );

    let handed = uuid::Uuid::new_v4();
    seed_thread_event(
        &bus,
        thread_id,
        ThreadEvent::EventWaitDelivered {
            wait_id: uuid::Uuid::new_v4(),
            event_id: handed,
            event_type: "ChangeProposed".into(),
            payload: json!({}),
            matched_index: 0,
        },
    )
    .await;

    let excluded = delivered_event_ids(&pool, thread_id, ARMING_LOOKBACK_SECS)
        .await
        .unwrap();
    assert!(
        excluded.contains(&handed),
        "the delivery names the exact event the thread saw"
    );
    assert_eq!(excluded.len(), 1, "and only that one");

    assert!(
        delivered_event_ids(&pool, uuid::Uuid::new_v4(), ARMING_LOOKBACK_SECS)
            .await
            .unwrap()
            .is_empty(),
        "the exclusion is per-thread"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn only_a_delivery_suppresses_and_only_the_event_it_named() {
    use crate::engine::event_bus::EventBus;
    use crate::engine::thread_events::ThreadEvent;
    use crate::test_support::{seed_thread_event, setup_test_db, teardown_test_db};

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = uuid::Uuid::new_v4();
    let wait_id = uuid::Uuid::new_v4();

    for event in [
        ThreadEvent::EventWaitStarted {
            background_timing: None,
            wait_id,
            tool_use_id: "toolu_x".into(),
            on: vec![crate::core::event_subscription::EventSubscription {
                event_type: "ChangeProposed".into(),
                condition: None,
            }],
            reason: "waiting".into(),
            armed_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
            watermark: 0,
        },
        ThreadEvent::EventWaitExpired { wait_id },
    ] {
        seed_thread_event(&bus, thread_id, event).await;
    }

    assert!(
        delivered_event_ids(&pool, thread_id, ARMING_LOOKBACK_SECS)
            .await
            .unwrap()
            .is_empty(),
        "a registration and an expiry handed the thread nothing, so they \
         suppress nothing: a floor here is what hid the missed event twice"
    );

    let other = uuid::Uuid::new_v4();
    seed_thread_event(
        &bus,
        thread_id,
        ThreadEvent::EventWaitDelivered {
            wait_id,
            event_id: other,
            event_type: "ChildThreadCompleted".into(),
            payload: json!({}),
            matched_index: 0,
        },
    )
    .await;

    let excluded = delivered_event_ids(&pool, thread_id, ARMING_LOOKBACK_SECS)
        .await
        .unwrap();
    assert_eq!(
        excluded.len(),
        1,
        "one delivery excludes one event, not a span of the timeline"
    );
    assert!(excluded.contains(&other));
    assert!(
        !excluded.contains(&uuid::Uuid::new_v4()),
        "and says nothing about any event it did not name"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn a_missing_reason_is_caught_by_the_same_pass_as_the_rest() {
    let a = args(json!([{"event_type": "ChangeProposed"}]), json!(60), "   ");
    assert!(parse_subscriptions(&a).is_ok());
    assert!(parse_timeout_secs(&a).is_ok());
    assert!(
        a.get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or_default()
            .is_empty(),
        "whitespace is not a reason"
    );
}

#[tokio::test]
async fn concurrent_registrations_of_the_same_subscription_arm_only_once() {
    use crate::test_support::{
        boot_mock_engine, setup_test_db, teardown_test_db, wait_until_blocked_on_locks,
    };

    let (pool, db_name) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db_name).await;
    let _event_wait = crate::EventWaitServiceImpl::register(&engine).await;
    let thread_id = Uuid::new_v4();
    let body = args(
        json!([{"event_type": "ChangeProposed"}]),
        json!(600),
        "the build to finish",
    );

    let append_tx = engine.event_bus.begin_append_for_test().await.unwrap();

    let first = tokio::spawn({
        let engine = engine.clone();
        let body = body.clone();
        async move { engine.register_event_wait(thread_id, "tool-1", &body).await }
    });
    wait_until_blocked_on_locks(&pool, 1).await;

    let second = tokio::spawn({
        let engine = engine.clone();
        let body = body.clone();
        async move { engine.register_event_wait(thread_id, "tool-2", &body).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    append_tx.commit().await.unwrap();

    let outcomes = [first.await.unwrap(), second.await.unwrap()];
    let registered = outcomes
        .iter()
        .filter(|o| matches!(o, AwaitEventOutcome::Registered(_)))
        .count();
    let refused: Vec<&str> = outcomes
        .iter()
        .filter_map(|o| match o {
            AwaitEventOutcome::Refused(msg) => Some(msg.as_str()),
            AwaitEventOutcome::Registered(_) => None,
        })
        .collect();
    assert_eq!(
        registered, 1,
        "expected exactly one registration to succeed"
    );
    assert_eq!(refused.len(), 1, "expected the racing call to be refused");
    assert!(
        refused[0].contains("already waiting on exactly this"),
        "expected duplicate refusal, got: {}",
        refused[0]
    );

    let live = engine.live_waits.for_thread(thread_id).await;
    assert_eq!(live.len(), 1, "expected one live wait, got {}", live.len());

    let started: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'EventWaitStarted'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(started, 1, "expected one EventWaitStarted row");

    drop(engine);
    pool.close().await;
    teardown_test_db(&db_name).await;
}
