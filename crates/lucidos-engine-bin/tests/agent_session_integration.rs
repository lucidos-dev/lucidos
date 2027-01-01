//! Cross-crate integration tests exercising `lucidos-agent-session`
//! (`AgentSessionPort`) wired onto `LucidosEngine` alongside `ChatPort`,
//! `AgentLoopPort`, `ToolRegistryPort`, `GuardPort`, `EventWaitPort`, and
//! `EngineAgentHost` (Wave D Unit 4).

#[allow(dead_code)]
#[path = "../src/wiring/agent_host.rs"]
mod agent_host_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_loop.rs"]
mod agent_loop_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_session.rs"]
mod agent_session_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/chat.rs"]
mod chat_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/guard.rs"]
mod guard_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/tools.rs"]
mod tools_wiring;

use std::sync::Arc;

use lucidos_agent_loop::test_support::cc_categorized_commands_for_test;
use lucidos_engine::engine::continuation_reason::AUTO_HARDEN_MESSAGE;
use lucidos_engine::engine::event_bus::BusEvent;
use lucidos_engine::engine::session_claim::RequestedRung;
use lucidos_engine::engine::session_follow_ups::{drain_lost_followups, lost_followups_to_orphans};
use lucidos_engine::engine::thread_events::{ActorMode, EventMeta, ThreadEvent};
use lucidos_engine::engine::{
    AgentInputKind, AgentSession, AgentUserInput, InjectedPromptKind, LucidosEngine,
};
use lucidos_engine::runtime::CodingAgent;
use lucidos_engine::test_support::{
    boot_mock_engine_with_host, in_engine_child, run_on_engine_runtime, seed_coding_thread,
    teardown_test_db,
};
use lucidos_event_wait::EventWaitServiceImpl;
use uuid::Uuid;

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

async fn boot_agent_session_engine(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
    let (engine, workspace) =
        boot_mock_engine_with_host(db, Arc::new(agent_host_wiring::EngineAgentHost)).await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    lucidos_engine_boot::register(&engine);
    guard_wiring::register(&engine);
    tools_wiring::register(&engine);
    chat_wiring::register(&engine);
    agent_session_wiring::register(&engine);
    agent_loop_wiring::register(&engine);
    (engine, workspace)
}

#[test]
fn unread_continuation_payloads_reach_the_coding_agent() {
    run_on_engine_runtime(
        "unread_continuation_payloads_reach_the_coding_agent",
        unread_continuation_payloads_case,
    );
}

async fn unread_continuation_payloads_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_agent_session_engine(&db).await;
    let thread_id = seed_coding_thread(&engine.event_bus, None).await;
    let payloads = [
        "The user answered the pending question: Approve the implementation.",
        AUTO_HARDEN_MESSAGE,
        "Continue.",
    ];
    let mut anchors = Vec::new();
    for reason in [
        "answered_after_idle",
        "harden_requested",
        "user_clicked_continue",
    ] {
        let persisted = engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ContinuationRequested {
                    reason: reason.into(),
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap()
            .unwrap();
        anchors.push(persisted.event_id);
    }
    let before: i64 =
        sqlx::query_scalar("SELECT max(sequence) FROM events WHERE aggregate_id = $1")
            .bind(thread_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    let (old_tx, mut old_rx) = tokio::sync::mpsc::unbounded_channel();
    for (text, anchor) in payloads.iter().zip(anchors.iter().copied()) {
        old_tx
            .send(AgentUserInput::continuation((*text).into(), anchor))
            .unwrap();
    }
    let orphans = lost_followups_to_orphans(drain_lost_followups(&mut old_rx));
    assert_eq!(orphans.len(), payloads.len());
    for orphan in &orphans {
        assert_eq!(orphan.mode, ActorMode::Agent);
        assert!(matches!(orphan.kind, InjectedPromptKind::ReentryFromEngine));
    }
    let (session, mut rx) = AgentSession::for_test();
    engine
        .agent_sessions
        .lock()
        .await
        .insert(thread_id, session);
    engine
        .agent_host()
        .process_orphan_chain(&engine, thread_id, orphans)
        .await;
    for (text, anchor) in payloads.iter().zip(anchors.iter().copied()) {
        let delivered = rx
            .try_recv()
            .expect("unread continuation reaches the coding agent");
        assert_eq!(delivered.text, *text);
        assert_eq!(delivered.origin_event_id, Some(anchor));
        assert!(matches!(delivered.kind, AgentInputKind::ReentryFromEngine));
        assert_eq!(delivered.user_origin(), None);
        assert!(!delivered.kind.writes_prompt_sent());
    }
    assert!(rx.try_recv().is_err(), "each instruction queues once");
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM events WHERE aggregate_id = $1 AND sequence > $2 ORDER BY sequence",
    )
    .bind(thread_id.to_string())
    .bind(before)
    .fetch_all(&pool)
    .await
    .unwrap();
    for forbidden in [
        "MessageReceived",
        "CodingAgentPromptSent",
        "PromptInjected",
        "ResponseGenerated",
        "ResponseFailed",
        "ContextCaptured",
    ] {
        assert!(
            !events.iter().any(|event| event == forbidden),
            "unexpected {forbidden}: {events:?}"
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_commands_route_reports_the_claimed_rung_before_the_turn_opens() {
    if !in_engine_child("the_commands_route_reports_the_claimed_rung_before_the_turn_opens").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_agent_session_engine(&db).await;
    let thread = Uuid::new_v4();
    let claim = engine
        .claim_thread_for_spawn_at(
            thread,
            Some(CodingAgent::ClaudeCode),
            RequestedRung {
                model: Some("opus"),
                effort: Some("high"),
            },
        )
        .await
        .unwrap()
        .expect("a free thread is claimed");

    let commands =
        cc_categorized_commands_for_test(&engine, thread, &CodingAgent::ClaudeCode.agent_id())
            .await;
    assert!(commands.has_active_session);
    assert_eq!(commands.current_model.as_deref(), Some("opus"));
    assert_eq!(commands.current_reasoning_effort.as_deref(), Some("high"));

    drop(claim);
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_session_learns_its_repository_id_only_when_the_name_is_shared() {
    run_on_engine_runtime(
        "a_session_learns_its_repository_id_only_when_the_name_is_shared",
        repository_reference_case,
    );
}

async fn repository_reference_case() {
    use lucidos_engine::core::repositories::RepositoryStore;
    use lucidos_engine::engine::thread_events::MessageOrigin;
    use lucidos_engine::test_support::message_received;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_agent_session_engine(&db).await;
    let checkouts = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let mut ids = Vec::new();
    for (checkout, name) in checkouts.iter().zip(["shared", "shared", "alone"]) {
        let git = |args: &[&str]| {
            let ran = std::process::Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .current_dir(checkout.path())
                .status()
                .unwrap();
            assert!(ran.success(), "git {args:?}");
        };
        git(&["init", "-q", "--initial-branch=main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "initial"]);
        let path = checkout.path().to_string_lossy().into_owned();
        let repo =
            RepositoryStore::register(&pool, &engine.event_bus, name, &path, None, None, None)
                .await
                .unwrap();
        ids.push(repo.id.to_string());
    }

    for (id, expected) in [(&ids[1], ids[1].as_str()), (&ids[2], "alone")] {
        let thread_id = seed_coding_thread(&engine.event_bus, None).await;
        let mut started = message_received("Do it");
        if let ThreadEvent::MessageReceived { origin, .. } = &mut started {
            *origin = Some(MessageOrigin::Device {
                device_id: "owner-phone".into(),
            });
        }
        let starter = engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: started,
                meta: EventMeta::NONE,
            })
            .await
            .unwrap()
            .unwrap()
            .event_id;
        let mut claim = engine.claim_thread_or_refuse(thread_id).await.unwrap();
        let outcome = engine
            .agent_host()
            .run_direct_agent(
                &engine,
                &mut claim,
                starter,
                "Do it",
                None,
                starter,
                &[],
                None,
                &Default::default(),
                None,
                None,
                Some(id.clone()),
                None,
                None,
                None,
                None,
                None,
            )
            .await;
        let refused = outcome
            .expect_err("the test driver never spawns")
            .to_string();
        assert!(
            refused.contains(&format!("in repo {:?}", Some(expected))),
            "{refused}"
        );
    }
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
