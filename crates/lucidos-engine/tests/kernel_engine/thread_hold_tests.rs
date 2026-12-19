use super::*;
use crate::engine::thread_events::AutomationUnpauseCause;
use crate::test_support::{
    boot_mock_engine, seed_idle_coding_thread, seed_thread_event, setup_test_db, teardown_test_db,
};

fn device() -> Option<MessageOrigin> {
    Some(MessageOrigin::Device {
        device_id: "test-device".into(),
    })
}

async fn cards_raised(pool: &PgPool, thread_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 \
         AND event_type IN ('UserQuestionAsked', 'UserQuestionQueued')",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_hold_folds_from_events_and_reads_a_stored_pause() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_idle_coding_thread(&bus, None).await;
    assert!(thread_hold(&pool, thread).await.unwrap().is_none());
    assert!(may_start_turn(&pool, thread).await);

    let paused = seed_thread_event(
        &bus,
        thread,
        ThreadEvent::AutomationPaused {
            reason: "checkpoint".into(),
        },
    )
    .await;
    let hold = thread_hold(&pool, thread).await.unwrap().expect("held");
    assert_eq!(hold.hold_id, paused);
    assert_eq!(hold.root_thread_id, thread);
    assert_eq!(hold.reason, "checkpoint");
    assert!(!may_start_turn(&pool, thread).await);

    seed_thread_event(
        &bus,
        thread,
        ThreadEvent::AutomationUnpaused {
            cause: AutomationUnpauseCause::Unpause,
        },
    )
    .await;
    assert!(thread_hold(&pool, thread).await.unwrap().is_none());

    let hold_id = crate::test_support::seed_hold(&bus, thread).await;
    let (restarted, _rx) = EventBus::new(pool.clone());
    let hold = thread_hold(restarted.pool(), thread)
        .await
        .unwrap()
        .expect("held after a restart");
    assert_eq!(hold.hold_id, hold_id);
    assert!(!may_start_turn(&pool, thread).await);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn refusals_and_repeats_record_nothing() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let thread = seed_idle_coding_thread(&engine.event_bus, None).await;
    assert!(matches!(
        place_hold(&engine, thread, "  ", None, device()).await,
        Err(HoldError::Refused(_))
    ));
    assert!(matches!(
        place_hold(&engine, Uuid::new_v4(), "park", None, device()).await,
        Err(HoldError::NotFound)
    ));
    assert_eq!(
        place_hold(&engine, thread, " park it ", None, device())
            .await
            .unwrap(),
        HoldChange::Recorded
    );
    assert_eq!(
        place_hold(&engine, thread, "again", None, device())
            .await
            .unwrap(),
        HoldChange::Unchanged
    );
    let hold = thread_hold(&pool, thread).await.unwrap().unwrap();
    assert_eq!(hold.reason, "park it");
    assert_eq!(hold.placed_by, device());
    assert!(matches!(
        resume_hold(&engine, Uuid::new_v4(), device()).await,
        Err(HoldError::NotFound)
    ));
    let free = seed_idle_coding_thread(&engine.event_bus, None).await;
    assert_eq!(
        resume_hold(&engine, free, device()).await.unwrap(),
        HoldChange::Unchanged
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_repeat_finishes_a_partial_tree_placement() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let root = seed_idle_coding_thread(bus, None).await;
    let child = seed_idle_coding_thread(bus, Some(root)).await;
    let partial = crate::test_support::seed_hold(bus, root).await;
    assert!(thread_hold(&pool, child).await.unwrap().is_none());

    assert_eq!(
        place_hold(&engine, root, "again", None, device())
            .await
            .unwrap(),
        HoldChange::Recorded
    );
    let hold = thread_hold(&pool, child).await.unwrap().expect("finished");
    assert_eq!(hold.hold_id, partial, "the repeat joins the first hold");
    assert_eq!(
        place_hold(&engine, root, "again", None, device())
            .await
            .unwrap(),
        HoldChange::Unchanged
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn hold_reaches_the_tree_and_resume_lifts_exactly_what_it_placed() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let root = seed_idle_coding_thread(bus, None).await;
    let child = seed_idle_coding_thread(bus, Some(root)).await;
    let grandchild = seed_idle_coding_thread(bus, Some(child)).await;
    let held_before = seed_idle_coding_thread(bus, Some(root)).await;
    let earlier = crate::test_support::seed_hold(bus, held_before).await;

    place_hold(&engine, root, "park the tree", None, device())
        .await
        .unwrap();
    for thread in [root, child, grandchild] {
        let hold = thread_hold(&pool, thread).await.unwrap().expect("reached");
        assert_eq!(hold.root_thread_id, root, "{thread}");
        assert!(!may_start_turn(&pool, thread).await);
        assert_eq!(
            cards_raised(&pool, thread).await,
            0,
            "a hold raises no card"
        );
    }
    assert_eq!(
        thread_hold(&pool, held_before)
            .await
            .unwrap()
            .unwrap()
            .hold_id,
        earlier,
        "an earlier hold keeps its own id"
    );
    assert!(matches!(
        resume_hold(&engine, child, device()).await,
        Err(HoldError::Refused(_))
    ));

    let mut message = crate::test_support::message_received("still there?");
    if let ThreadEvent::MessageReceived { origin, .. } = &mut message {
        *origin = device();
    }
    seed_thread_event(bus, root, message).await;
    assert!(
        thread_hold(&pool, root).await.unwrap().is_some(),
        "a message does not resume"
    );

    resume_hold(&engine, root, device()).await.unwrap();
    for thread in [root, child, grandchild] {
        assert!(
            thread_hold(&pool, thread).await.unwrap().is_none(),
            "{thread}"
        );
    }
    assert_eq!(
        thread_hold(&pool, held_before)
            .await
            .unwrap()
            .unwrap()
            .hold_id,
        earlier,
        "Resume leaves an earlier hold"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_chat_thread_holds_too() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let chat = crate::test_support::seed_chat_thread(&engine.event_bus, "hello").await;
    place_hold(&engine, chat, "park", None, device())
        .await
        .unwrap();
    assert!(!may_start_turn(&pool, chat).await);
    teardown_test_db(&db).await;
}

async fn summary_hold(
    pool: &PgPool,
    thread_id: Uuid,
) -> Option<crate::core::store::thread_hold::ThreadHoldSummary> {
    crate::core::store::fetch_thread_aggregate(pool, thread_id)
        .await
        .unwrap()
        .expect("summary row")
        .hold
}

#[tokio::test]
async fn the_summary_hold_follows_hold_resume_and_a_stored_pause() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let root = seed_idle_coding_thread(bus, None).await;
    let child = seed_idle_coding_thread(bus, Some(root)).await;
    assert_eq!(summary_hold(&pool, root).await, None);

    place_hold(&engine, root, "park the tree", None, device())
        .await
        .unwrap();
    for thread in [root, child] {
        let hold = summary_hold(&pool, thread).await.expect("held summary");
        assert_eq!(hold.reason, "park the tree");
        assert_eq!(hold.root_thread_id, root.to_string());
        assert_eq!(hold.placed_by, device());
    }

    resume_hold(&engine, root, device()).await.unwrap();
    for thread in [root, child] {
        assert_eq!(summary_hold(&pool, thread).await, None, "{thread}");
    }

    seed_thread_event(
        bus,
        root,
        ThreadEvent::AutomationPaused {
            reason: "checkpoint".into(),
        },
    )
    .await;
    let hold = summary_hold(&pool, root).await.expect("a stored pause");
    assert_eq!(hold.root_thread_id, root.to_string());
    assert_eq!(hold.reason, "checkpoint");
    seed_thread_event(
        bus,
        root,
        ThreadEvent::AutomationUnpaused {
            cause: AutomationUnpauseCause::Unpause,
        },
    )
    .await;
    assert_eq!(summary_hold(&pool, root).await, None);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_backfill_matches_the_projection() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let held = seed_idle_coding_thread(bus, None).await;
    let lifted = seed_idle_coding_thread(bus, None).await;
    place_hold(&engine, held, "park", None, device())
        .await
        .unwrap();
    place_hold(&engine, lifted, "park", None, device())
        .await
        .unwrap();
    resume_hold(&engine, lifted, device()).await.unwrap();
    let projected = summary_hold(&pool, held).await.expect("held");

    sqlx::query("UPDATE thread_summaries SET hold = NULL")
        .execute(&pool)
        .await
        .unwrap();
    let migration = include_str!(
        "../../../lucidos-store/migrations/20261123190407_add_thread_summary_hold.sql"
    );
    sqlx::raw_sql(migration).execute(&pool).await.unwrap();
    assert_eq!(summary_hold(&pool, held).await, Some(projected));
    assert_eq!(summary_hold(&pool, lifted).await, None);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn resume_hold_delivers_pre_hold_offered_child_reports_for_idle_and_live_threads() {
    use crate::engine::agent_host::NoAgentHost;
    use crate::engine::thread_events::ChildCompletionStatus;
    use crate::engine::{AgentSession, PreEmittedOrigin};
    use crate::test_support::boot_mock_engine_with_host;
    use std::time::Duration;

    let (_pool, db) = setup_test_db().await;
    let (tx, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let host = Arc::new(NoAgentHost {
        process_message_tx: Some(tx),
        ..Default::default()
    });
    let (engine, _workspace) = boot_mock_engine_with_host(&db, host).await;
    let bus = &engine.event_bus;

    let offer = |thread_id: Uuid, summary: &'static str| async move {
        let card = seed_thread_event(
            bus,
            thread_id,
            ThreadEvent::ChildThreadCompleted {
                never_started: false,
                child_terminal_event_id: None,
                child_thread_id: Uuid::new_v4(),
                child_thread_title: Some("child".into()),
                status: ChildCompletionStatus::Success,
                summary: summary.into(),
                pending_change_ids: vec![],
                sub_thread_pending_changes: vec![],
                integrated_branch: None,
            },
        )
        .await;
        seed_thread_event(
            bus,
            thread_id,
            ThreadEvent::ChildReportTakeOffered {
                input_event_id: card,
            },
        )
        .await;
        card
    };

    // 1. Idle thread with two pre-hold offered reports: resume spawns one turn for the first.
    let idle = seed_idle_coding_thread(bus, None).await;
    let first = offer(idle, "first pre-hold report").await;
    let _second = offer(idle, "second pre-hold report").await;
    place_hold(&engine, idle, "pause", None, device())
        .await
        .unwrap();
    resume_hold(&engine, idle, device()).await.unwrap();

    let (started_thread, origin, text) =
        tokio::time::timeout(Duration::from_secs(2), starts.recv())
            .await
            .expect("idle hold-lift spawned turn")
            .expect("channel open");
    assert_eq!(started_thread, Some(idle));
    assert_eq!(origin, Some(PreEmittedOrigin::EngineReentry(first)));
    assert!(text.contains("first pre-hold report"), "{text}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        starts.try_recv().is_err(),
        "only the first owed offer spawns a turn; stranded_follow_ups carries the rest"
    );

    // 2. Live session with a pre-hold offered report: resume queues on msg_tx without spawning.
    let live = seed_idle_coding_thread(bus, None).await;
    let live_card = offer(live, "live pre-hold report").await;
    place_hold(&engine, live, "pause live", None, device())
        .await
        .unwrap();
    let (session, mut msg_rx) = AgentSession::for_test();
    engine.agent_sessions.lock().await.insert(live, session);
    resume_hold(&engine, live, device()).await.unwrap();

    let queued = msg_rx.try_recv().expect("queued on live session");
    assert_eq!(queued.origin_event_id, Some(live_card));
    assert!(queued.text.contains("live pre-hold report"));
    assert!(msg_rx.try_recv().is_err());

    // 3. Settled pre-hold offer: resume starts nothing.
    let settled = seed_idle_coding_thread(bus, None).await;
    let settled_card = offer(settled, "settled pre-hold report").await;
    seed_thread_event(
        bus,
        settled,
        ThreadEvent::ChildReportTaken {
            input_event_id: settled_card,
        },
    )
    .await;
    place_hold(&engine, settled, "pause settled", None, device())
        .await
        .unwrap();
    resume_hold(&engine, settled, device()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(starts.try_recv().is_err());

    teardown_test_db(&db).await;
}
