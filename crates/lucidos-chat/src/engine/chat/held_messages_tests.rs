use super::*;
use crate::engine::agent_question::answer_releases_held_messages;
use crate::engine::agent_question::aq_test_helpers::{cc_meta, emit_user_question, seed_cc_thread};
use crate::engine::event_bus::BusEvent;
use crate::engine::thread_events::AnswerKind;

use crate::test_support::{refuse_event_type, setup_test_db, teardown_test_db};

fn no_blobs() -> &'static Path {
    Path::new("/nonexistent-workspace")
}

async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: cc_meta(),
    })
    .await
    .expect("emit must not fail")
    .expect("thread events persist")
    .event_id
}

async fn hold(bus: &EventBus, thread_id: Uuid, text: &str) -> Uuid {
    emit(
        bus,
        thread_id,
        ThreadEvent::MessageHeld {
            text: text.into(),
            user_image_hashes: vec![],
            mode: ActorMode::Agent,
            origin: None,
        },
    )
    .await
}

async fn answer(bus: &EventBus, thread_id: Uuid, tool_use_id: &str) {
    emit(
        bus,
        thread_id,
        ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: tool_use_id.into(),
            quiet: false,
            answer: AnswerKind::FreeText {
                text: "yes".into(),
                image_hashes: vec![],
            },
        },
    )
    .await;
}

async fn count_releases(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE aggregate_id = $1 AND event_type = 'HeldMessageReleased'",
    )
    .bind(thread_id.to_string())
    .fetch_one(pool)
    .await
    .expect("count releases")
}

#[test]
fn a_human_followup_delivers_held_input_first_to_a_live_agent() {
    crate::test_support::run_on_engine_runtime(
        "engine::chat::held_messages::tests::a_human_followup_delivers_held_input_first_to_a_live_agent",
        || async {
            let (pool, db) = setup_test_db().await;
            let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
            let thread_id = Uuid::new_v4();
            seed_cc_thread(&engine.event_bus, thread_id).await;
            hold(&engine.event_bus, thread_id, "held input").await;
            let (session, mut inputs) = crate::engine::types::AgentSession::for_test();
            engine.agent_sessions.lock().await.insert(thread_id, session);

            let routed = tokio::time::timeout(
                Duration::from_secs(5),
                engine.process_message_with_steps(
                    "human follow-up",
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(true),
                    None,
                    Some(thread_id),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    ActorMode::Human,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    crate::engine::FollowUpUrgency::Normal,
                    None,
                    None,
                ),
            )
            .await;
            let releases = count_releases(&pool, thread_id).await;
            pool.close().await;
            teardown_test_db(&db).await;

            routed.expect("the human follow-up must not deadlock").unwrap();
            assert_eq!(releases, 1);
            assert_eq!(inputs.try_recv().unwrap().text, "held input");
            assert_eq!(inputs.try_recv().unwrap().text, "human follow-up");
            assert!(inputs.try_recv().is_err());
        },
    );
}

#[test]
fn a_human_followup_waits_for_an_already_claimed_held_delivery() {
    crate::test_support::run_on_engine_runtime(
        "engine::chat::held_messages::tests::a_human_followup_waits_for_an_already_claimed_held_delivery",
        || async {
            let (pool, db) = setup_test_db().await;
            let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
            let thread_id = Uuid::new_v4();
            seed_cc_thread(&engine.event_bus, thread_id).await;
            hold(&engine.event_bus, thread_id, "held input").await;
            let (session, mut inputs) = crate::engine::types::AgentSession::for_test();
            engine.agent_sessions.lock().await.insert(thread_id, session);

            let lock = delivery_lock(thread_id);
            let delivering = lock.lock().await;
            let released = claim_next_held_message(
                &engine.event_bus,
                &pool,
                &engine.workspace_path,
                thread_id,
            )
            .await
            .expect("claim held input");
            assert!(
                !has_unreleased_held_messages(&pool, thread_id)
                    .await
                    .unwrap(),
                "the held row is already claimed before the follow-up checks the backlog"
            );

            let engine_for_human = engine.clone();
            let human_task = tokio::spawn(async move {
                engine_for_human
                    .process_message_with_steps(
                        "human follow-up",
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(true),
                        None,
                        Some(thread_id),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        ActorMode::Human,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        crate::engine::FollowUpUrgency::Normal,
                        None,
                        None,
                    )
                    .await
            });

            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(
                inputs.try_recv().is_err(),
                "human follow-up must not overtake an in-flight held delivery"
            );

            tokio::time::timeout(
                Duration::from_secs(5),
                engine.deliver_held_message(thread_id, released),
            )
            .await
            .expect("held delivery must not block on the human follow-up");
            drop(delivering);

            let routed = tokio::time::timeout(Duration::from_secs(5), human_task)
                .await
                .expect("human follow-up must finish once delivery unlocks")
                .expect("human task must not panic");
            pool.close().await;
            teardown_test_db(&db).await;

            routed.unwrap();
            assert_eq!(inputs.try_recv().unwrap().text, "held input");
            assert_eq!(inputs.try_recv().unwrap().text, "human follow-up");
            assert!(inputs.try_recv().is_err());
        },
    );
}

#[test]
fn a_finished_dispatch_does_not_wait_for_an_agent_to_start() {
    crate::test_support::run_on_engine_runtime(
        "engine::chat::held_messages::tests::a_finished_dispatch_does_not_wait_for_an_agent_to_start",
        || async {
            let (pool, db) = setup_test_db().await;
            let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
            let thread_id = Uuid::new_v4();
            seed_cc_thread(&engine.event_bus, thread_id).await;
            hold(&engine.event_bus, thread_id, "held input").await;
            let released = claim_next_held_message(
                &engine.event_bus,
                &pool,
                &engine.workspace_path,
                thread_id,
            )
            .await
            .expect("claim the held input");
            engine.pool().close().await;

            let delivered = tokio::time::timeout(
                Duration::from_secs(5),
                engine.deliver_held_message(thread_id, released),
            )
            .await;
            assert!(
                engine
                    .agent_sessions
                    .lock()
                    .await
                    .get(&thread_id)
                    .is_none_or(|s| !s.is_live())
            );
            pool.close().await;
            teardown_test_db(&db).await;
            delivered.expect("a finished dispatch must not wait out the agent start grace period");
        },
    );
}

#[test]
fn only_the_held_dispatches_own_admission_releases_the_delivery_wait() {
    crate::test_support::run_on_engine_runtime(
        "engine::chat::held_messages::tests::only_the_held_dispatches_own_admission_releases_the_delivery_wait",
        || async {
            let (pool, db) = setup_test_db().await;
            let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
            let thread_id = Uuid::new_v4();
            let message_id = Uuid::new_v4();
            let (_guard, admitted_rx) = register_held_dispatch_admission(message_id);

            let (unrelated_replacement, _replacement_rx) =
                crate::engine::types::AgentSession::for_test();
            engine
                .agent_sessions
                .lock()
                .await
                .insert(thread_id, unrelated_replacement);

            let dispatch = tokio::spawn(async move {
                std::future::pending::<()>().await;
            });
            let mut wait = Box::pin(await_dispatch_or_admission(admitted_rx, dispatch));

            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut wait)
                    .await
                    .is_err(),
                "an unrelated replacement session must not release the held-delivery wait before this dispatch routes",
            );

            notify_held_dispatch_admitted(message_id);
            tokio::time::timeout(Duration::from_secs(3), &mut wait)
                .await
                .expect(
                    "this held dispatch's own admission signal must release the delivery wait while its turn runs",
                );

            pool.close().await;
            teardown_test_db(&db).await;
        },
    );
}

#[tokio::test]
async fn an_agent_message_is_held_behind_an_active_question() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-open#q0").await;

    assert!(message_is_held(&pool, thread_id, ActorMode::Agent, None).await);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn only_a_fresh_agent_message_is_held() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-open#q0").await;

    assert!(!message_is_held(&pool, thread_id, ActorMode::Human, None).await);
    for pre in [
        PreEmittedOrigin::Message(Uuid::new_v4()),
        PreEmittedOrigin::EngineReentry(Uuid::new_v4()),
        PreEmittedOrigin::WaitReentry(Uuid::new_v4()),
    ] {
        assert!(
            !message_is_held(&pool, thread_id, ActorMode::Agent, Some(pre)).await,
            "{pre:?} must not be held"
        );
    }

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_agent_message_is_not_held_behind_an_overtaken_question() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-open#q0").await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentToolCalled {
            name: "Bash".into(),
            args: serde_json::json!({"command": "ls"}),
            description: String::new(),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            tool_use_id: "toolu-sibling".into(),
            parent_tool_use_id: None,
            api_call_id: None,
        },
    )
    .await;

    assert!(!message_is_held(&pool, thread_id, ActorMode::Agent, None).await);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_agent_message_holds_behind_an_older_held_one() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-open#q0").await;
    let held = hold(&bus, thread_id, "first").await;
    answer(&bus, thread_id, "toolu-open#q0").await;

    assert!(message_is_held(&pool, thread_id, ActorMode::Agent, None).await);

    emit(
        &bus,
        thread_id,
        ThreadEvent::HeldMessageReleased {
            held_message_id: held,
        },
    )
    .await;
    assert!(!message_is_held(&pool, thread_id, ActorMode::Agent, None).await);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn claims_release_held_messages_one_at_a_time_oldest_first() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-open#q0").await;
    let first = hold(&bus, thread_id, "first").await;
    let second = hold(&bus, thread_id, "second").await;

    let next = claim_next_held_message(&bus, &pool, no_blobs(), thread_id)
        .await
        .expect("the oldest is claimed first");
    assert_eq!((next.held.id, next.held.text.as_str()), (first, "first"));
    assert_eq!(
        count_releases(&pool, thread_id).await,
        1,
        "one at a time, so a crash strands at most one message"
    );
    let next = claim_next_held_message(&bus, &pool, no_blobs(), thread_id)
        .await
        .expect("then the next");
    assert_eq!(next.held.id, second);

    assert!(claim_next_held_message(&bus, &pool, no_blobs(), thread_id)
        .await
        .is_none());
    assert_eq!(count_releases(&pool, thread_id).await, 2);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_refused_delivery_keeps_the_message_held() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-open#q0").await;
    let first = hold(&bus, thread_id, "first").await;
    let second = hold(&bus, thread_id, "second").await;
    refuse_event_type(&pool, "MessageReceived").await;

    let claimed = claim_next_held_message(&bus, &pool, no_blobs(), thread_id).await;

    assert!(claimed.is_none(), "nothing was delivered");
    let still_held: Vec<Uuid> = unreleased_held_messages(&pool, no_blobs(), thread_id)
        .await
        .expect("read the held messages")
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(still_held, vec![first, second]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_held_message_can_be_released_only_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let held = hold(&bus, thread_id, "first").await;
    let release = || BusEvent::Thread {
        thread_id,
        event: ThreadEvent::HeldMessageReleased {
            held_message_id: held,
        },
        meta: EventMeta::NONE,
    };

    bus.emit(release()).await.expect("the first release lands");
    assert!(
        bus.emit(release()).await.is_err(),
        "a second release of the same message must be refused"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_claim_that_loses_the_race_delivers_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    hold(&bus, thread_id, "only once").await;

    let (a, b) = tokio::join!(
        claim_next_held_message(&bus, &pool, no_blobs(), thread_id),
        claim_next_held_message(&bus, &pool, no_blobs(), thread_id),
    );

    assert_eq!(
        usize::from(a.is_some()) + usize::from(b.is_some()),
        1,
        "exactly one claim wins"
    );
    let deliveries: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE aggregate_id = $1 \
           AND event_type = 'MessageReceived' AND payload->>'text' = 'only once'",
    )
    .bind(thread_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("count deliveries");
    assert_eq!(deliveries, 1);
    assert_eq!(count_releases(&pool, thread_id).await, 1);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_release_the_store_keeps_refusing_ends_the_claim() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    hold(&bus, thread_id, "first").await;
    refuse_event_type(&pool, "HeldMessageReleased").await;

    let claimed = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        claim_next_held_message(&bus, &pool, no_blobs(), thread_id),
    )
    .await
    .expect("the claim must end, not retry the same message forever");
    assert!(claimed.is_none(), "a refused release delivers nothing");
    assert_eq!(count_releases(&pool, thread_id).await, 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn only_a_cancel_keeps_the_hold() {
    assert!(!answer_releases_held_messages(&AnswerKind::Canceled));
    for kind in [
        AnswerKind::FreeText {
            text: "yes".into(),
            image_hashes: vec![],
        },
        AnswerKind::Selected {
            option_id: "opt-0".into(),
        },
        AnswerKind::Superseded,
    ] {
        assert!(
            answer_releases_held_messages(&kind),
            "{kind:?} must release"
        );
    }
}

#[tokio::test]
async fn an_agent_message_is_held_behind_a_pending_permission_card() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentPermissionRequest {
            request_id: "req-1".into(),
            tool_use_id: "toolu-edit".into(),
            tool_name: "Edit".into(),
            input: serde_json::json!({"file_path": "/tmp/x"}),
            summary: "Edit /tmp/x".into(),
            auto_resolved: false,
            grant_offer: None,
            judge_failure: None,
        },
    )
    .await;

    assert!(message_is_held(&pool, thread_id, ActorMode::Agent, None).await);

    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentPermissionResolved {
            request_id: "req-1".into(),
            allowed: true,
            reason: None,
            persist_scope: None,
            unsaved_scope: None,
            standing_deny: None,
            covered_by: None,
        },
    )
    .await;
    assert!(!message_is_held(&pool, thread_id, ActorMode::Agent, None).await);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_workspace_read_lists_what_is_still_held() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let released = hold(&bus, thread_id, "already delivered").await;
    let waiting = hold(&bus, thread_id, &"é".repeat(250)).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::HeldMessageReleased {
            held_message_id: released,
        },
    )
    .await;

    let held = list_held_messages(&pool, "myws", 50)
        .await
        .expect("list held messages");
    assert_eq!(held.len(), 1, "a released message is no longer held");
    let row = &held[0];
    assert_eq!(row.held_message_id, waiting);
    assert_eq!(row.channel, "claude_code");
    assert_eq!(row.thread_id, thread_id.to_string());
    assert_eq!(row.link, format!("thread:myws/{thread_id}"));
    assert_eq!(row.preview.chars().count(), 200);
    assert_eq!(row.length, 250);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_workspace_read_sees_only_its_own_database() {
    let (pool_a, db_a) = setup_test_db().await;
    let (pool_b, db_b) = setup_test_db().await;
    let (bus_a, _rx) = EventBus::new(pool_a.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus_a, thread_id).await;
    hold(&bus_a, thread_id, "only in a").await;

    assert_eq!(list_held_messages(&pool_a, "a", 50).await.unwrap().len(), 1);
    assert!(list_held_messages(&pool_b, "b", 50)
        .await
        .unwrap()
        .is_empty());

    pool_a.close().await;
    teardown_test_db(&db_a).await;
    pool_b.close().await;
    teardown_test_db(&db_b).await;
}

#[tokio::test]
async fn a_queued_card_keeps_held_messages_blocked_until_answered() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-seq#q0").await;
    let _ = bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAsked {
                tool_use_id: "toolu-seq#q1".into(),
                batch: None,
                cc_session_id: "sess".into(),
                question: "Second?".into(),
                options: vec![],
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: None,
            },
            meta: cc_meta(),
        })
        .await
        .expect("second card should be queued by the card slot");
    let queued_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = 'UserQuestionQueued'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        queued_count, 1,
        "second card must be stored as UserQuestionQueued"
    );

    assert!(has_blocking_card(&pool, thread_id).await.unwrap());

    answer(&bus, thread_id, "toolu-seq#q0").await;
    assert!(
        has_blocking_card(&pool, thread_id).await.unwrap(),
        "a queued follow-up card must still block held-message release"
    );
    assert!(message_is_held(&pool, thread_id, ActorMode::Agent, None).await);

    emit_user_question(&bus, thread_id, "toolu-seq#q1").await;
    assert!(has_blocking_card(&pool, thread_id).await.unwrap());

    answer(&bus, thread_id, "toolu-seq#q1").await;
    assert!(!has_blocking_card(&pool, thread_id).await.unwrap());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_queued_engine_card_does_not_block_held_messages() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, "toolu-agent").await;
    let _ = bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAsked {
                tool_use_id: "hook-queued".into(),
                batch: None,
                cc_session_id: String::new(),
                question: "Pick a target".into(),
                options: vec![],
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: Some(Box::new(crate::core::event_hooks::HookInputCard {
                    starter_id: None,
                    hook: "test-hook".into(),
                    argument: "target".into(),
                    label: "Pick a target".into(),
                    create_label: None,
                    choices_timeout_secs: 5,
                    choices: vec![],
                })),
            },
            meta: cc_meta(),
        })
        .await
        .expect("engine card should be queued behind the open agent question");

    answer(&bus, thread_id, "toolu-agent").await;
    assert!(
        !has_blocking_card(&pool, thread_id).await.unwrap(),
        "a queued engine-raised card must not block held-message release"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}
