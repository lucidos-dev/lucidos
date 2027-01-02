//! Integration tests exercising `lucidos-event-wait` wired onto `LucidosEngine`
//! and `lucidos-api` (Wave C).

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
#[path = "../src/wiring/api_threads.rs"]
mod api_threads_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/chat.rs"]
mod chat_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/guard.rs"]
mod guard_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/tools.rs"]
mod tools_wiring;

#[path = "agent_loop_integration/draft_submission_event_wait_cases.rs"]
mod draft_submission_cases;
#[path = "event_wait_integration/review_coverage.rs"]
mod review_coverage;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use lucidos_agent_session::test_support::{
    reap_ended_work, spawn_gate_remote_start_cases, start_background_task_for_agent_for_test,
    WORK_ENDING_EVENT_TYPES,
};
use lucidos_api::api::gateway_stamp::test_support::stamped_device_headers;
use lucidos_api::test_support::{permission_requests_cases, workspace_operations_cases};
use lucidos_engine::core::event_hooks::{hook_reply_key, EventHookAsker, HookAsk, HookVerdict};
use lucidos_engine::core::{AuthType, InheritedSecrets};
use lucidos_engine::engine::bash_background::{CompletionDelivery, TaskSpec};
use lucidos_engine::engine::event_bus::{BusEvent, LagReplay, ReplayScope};
use lucidos_engine::engine::permission::menu::{ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL};
use lucidos_engine::engine::thread_events::{EventChannel, EventMeta, MessageOrigin, ThreadEvent};
use lucidos_engine::engine::thread_queue::{ExecutableEntry, ThreadQueueRequest};
use lucidos_engine::runtime::agent_sandbox::Sandbox;
use lucidos_engine::test_support::{
    arm_hook, boot_mock_engine_with_host, flood_past_bus_capacity, in_engine_child,
    run_on_engine_runtime, seed_chat_thread, seed_coding_thread, seed_credential,
    seed_thread_event, teardown_test_db, wait_until_blocked_on_locks,
};
use lucidos_event_wait::EventWaitServiceImpl;
use lucidos_tools::test_support::persisted_drain;
use serde_json::json;
use tower::ServiceExt as _;
use uuid::Uuid;

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

async fn boot_event_wait_engine(
    db: &str,
) -> (
    Arc<lucidos_engine::engine::LucidosEngine>,
    tempfile::TempDir,
) {
    api_threads_wiring::install_test_support();
    let (engine, workspace) =
        boot_mock_engine_with_host(db, Arc::new(agent_host_wiring::EngineAgentHost)).await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    lucidos_engine_boot::register(&engine);
    tools_wiring::register(&engine);
    chat_wiring::register(&engine);
    agent_session_wiring::register(&engine);
    agent_loop_wiring::register(&engine);
    (engine, workspace)
}

async fn router_for(
    engine: &Arc<lucidos_engine::engine::LucidosEngine>,
    pool: &sqlx::PgPool,
) -> axum::Router {
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    lucidos_api::api::create_router(
        engine.clone(),
        pool.clone(),
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        engine.workspace_path().to_path_buf(),
        scheduler,
        chrono::Utc::now(),
        Arc::new(lucidos_event_hooks::WorkspaceHooks),
    )
}

async fn send_with_headers(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: serde_json::Value,
    extra_headers: axum::http::HeaderMap,
) -> (u16, serde_json::Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/v1{uri}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request
        .headers_mut()
        .extend(stamped_device_headers("device-abc"));
    request.headers_mut().extend(extra_headers);
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
    (status, value)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    send_with_headers(app, method, uri, body, axum::http::HeaderMap::new()).await
}

#[tokio::test]
async fn an_archive_lost_to_a_lag_still_kills_the_threads_task() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let bus = &engine.event_bus;
    let registry = &engine.bash_background;
    let thread_id = seed_chat_thread(bus, "run the suite").await;
    seed_thread_event(
        bus,
        thread_id,
        ThreadEvent::ResponseGenerated {
            text: "started".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
    )
    .await;
    let (task_id, _rx) = registry
        .spawn(
            "sleep 30",
            60,
            std::path::Path::new("/tmp"),
            &[],
            Some(thread_id),
            None,
        )
        .await
        .expect("spawn");
    let (mut rx, mut replay) = LagReplay::subscribe(
        bus,
        ReplayScope::Workspace,
        Some(WORK_ENDING_EVENT_TYPES.to_vec()),
    );

    seed_thread_event(bus, thread_id, ThreadEvent::ThreadArchived).await;
    flood_past_bus_capacity(bus);

    assert!(reap_ended_work(rx.recv().await, &mut replay, registry, &pool).await);
    assert_eq!(
        registry.kill_for_thread(thread_id).await,
        0,
        "the archived thread's task {task_id} must already be stopped"
    );

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_lag_leaves_a_task_running_on_a_thread_archived_without_an_archive_event() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let bus = &engine.event_bus;
    let registry = &engine.bash_background;
    let thread_id = seed_chat_thread(bus, "nightly sync").await;
    sqlx::query("UPDATE thread_summaries SET archive_state = 'archived' WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();
    registry
        .spawn(
            "sleep 30",
            60,
            std::path::Path::new("/tmp"),
            &[],
            Some(thread_id),
            None,
        )
        .await
        .expect("spawn");
    let (mut rx, mut replay) = LagReplay::subscribe(
        bus,
        ReplayScope::Workspace,
        Some(WORK_ENDING_EVENT_TYPES.to_vec()),
    );
    flood_past_bus_capacity(bus);

    assert!(reap_ended_work(rx.recv().await, &mut replay, registry, &pool).await);
    assert_eq!(
        registry.kill_for_thread(thread_id).await,
        1,
        "the task must still be running, so this cleanup is what stops it"
    );

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_stored_row_holding_a_credential_drains_with_it_masked() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let secret = "opaque-stored-credential-value";
    seed_credential(
        &pool,
        "example-api",
        "https://api.example.com",
        AuthType::ApiKey,
        secret,
    )
    .await;
    let thread_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id) \
         VALUES ($1, 'thread', $2, 'BackgroundBashCompleted', $3, NOW(), $2::uuid)",
    )
    .bind(Uuid::new_v4())
    .bind(thread_id.to_string())
    .bind(serde_json::json!({
        "task_id": "task-old",
        "command": "env",
        "exit_code": 0,
        "stdout": format!("CRED_EXAMPLE_API={secret}\nbuild ok"),
        "stderr": format!("warning: echoed {secret}"),
        "timed_out": false,
        "killed": false,
    }))
    .execute(&pool)
    .await
    .expect("insert a pre-fix completion row");

    let out = persisted_drain(
        &pool,
        &engine.bash_background,
        thread_id,
        "task-old",
        std::time::Instant::now(),
    )
    .await
    .expect("the drain reads the store")
    .expect("the row is found");

    assert!(!out.contains(secret), "credential replayed: {out}");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("json result");
    assert!(parsed["stdout"].as_str().unwrap().contains("build ok"));
    assert!(parsed["stderr"]
        .as_str()
        .unwrap()
        .starts_with("warning: echoed"));
    assert_eq!(parsed["exit_code"], 0);

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_persisted_read_marks_the_result_read() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let registry = &engine.bash_background;
    let thread_id = Uuid::new_v4();
    let spec = TaskSpec {
        timeout_secs: 60,
        description: None,
        delivery: CompletionDelivery::Poll,
        inherited: InheritedSecrets::Keep,
    };
    let (task_id, _rx) = registry
        .spawn_task(
            &Sandbox::unsandboxed(),
            "true",
            std::path::Path::new("/tmp"),
            &[],
            Some(thread_id),
            spec,
        )
        .await
        .expect("spawn");
    assert!(
        registry
            .wait_until_finished(&task_id, Duration::from_secs(10))
            .await
    );
    assert_eq!(registry.unread_results_for_thread(thread_id).len(), 1);
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id) \
         VALUES ($1, 'thread', $2, 'BackgroundBashCompleted', $3, NOW(), $2::uuid)",
    )
    .bind(Uuid::new_v4())
    .bind(thread_id.to_string())
    .bind(serde_json::json!({ "task_id": task_id, "command": "true", "exit_code": 0 }))
    .execute(&pool)
    .await
    .expect("insert the completion row");

    persisted_drain(
        &pool,
        registry,
        thread_id,
        &task_id,
        std::time::Instant::now(),
    )
    .await
    .expect("the drain reads the store")
    .expect("the row is found");
    assert!(registry.unread_results_for_thread(thread_id).is_empty());

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn background_task_guard_refuses_before_spawning() {
    use lucidos_engine::engine::permission::{standing_deny, tool_grants::AnsweredBy};

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    guard_wiring::register(&engine);
    let thread_id = seed_coding_thread(&engine.event_bus, None).await;
    let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut session = lucidos_engine::engine::AgentSession::for_test_with_sender(msg_tx);
    session.worktree_path = Some(workspace.path().to_path_buf());
    engine
        .agent_sessions
        .lock()
        .await
        .insert(thread_id, session);

    let registered = lucidos_engine::paths::RegisteredWorkspace::registered_for_test();
    let delete = format!("rm -rf {}", registered.dir.display());
    let named = format!(
        "Refused: It may delete the workspace “{}”.",
        registered.name
    );
    for (command, refusal) in [
        ("rm -rf /", "Refused: the command is"),
        (delete.as_str(), named.as_str()),
        ("find ~ -delete", "Refused: It may delete your home folder."),
        ("find / -delete", "Refused: It may delete the whole disk."),
        (
            "cat ~/.lucidos/local-token",
            "Refused: background tasks cannot read Lucidos secrets.",
        ),
    ] {
        let err = start_background_task_for_agent_for_test(
            &engine,
            thread_id,
            command,
            None,
            None,
            CompletionDelivery::Poll,
        )
        .await
        .expect_err(command);
        assert!(err.starts_with(refusal), "{command}: {err}");
    }

    let rule = "Bash(printf:*)";
    standing_deny::record(&engine, thread_id, rule.to_string(), AnsweredBy::tap(None))
        .await
        .expect("record the standing deny");
    for delivery in [CompletionDelivery::Poll, CompletionDelivery::EventWait] {
        let err = start_background_task_for_agent_for_test(
            &engine,
            thread_id,
            "printf '%s' 'standing deny fixture'",
            None,
            None,
            delivery,
        )
        .await
        .expect_err("a standing deny must prevent spawn");
        assert!(err.starts_with("Refused by a standing deny:"), "{err}");
        assert!(err.contains(rule), "{err}");
    }
    assert_eq!(
        count_thread_events(&engine, thread_id, "BackgroundBashStarted", None).await,
        0
    );

    engine.pool().close().await;
    let err = start_background_task_for_agent_for_test(
        &engine,
        thread_id,
        "true",
        None,
        None,
        CompletionDelivery::Poll,
    )
    .await
    .expect_err("an unavailable standing deny lookup must prevent spawn");
    assert!(
        err.contains("the standing denies could not be read"),
        "{err}"
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn batched_background_task_waits_in_one_turn_skip_blocking() {
    use lucidos_engine::engine::ports::agent_session::BackgroundTaskStart;
    use std::time::{Duration, Instant};

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    guard_wiring::register(&engine);
    let thread_id = seed_coding_thread(&engine.event_bus, None).await;
    let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut session = lucidos_engine::engine::AgentSession::for_test_with_sender(msg_tx);
    session.worktree_path = Some(workspace.path().to_path_buf());
    let wait_gate = session.background_wait_gate.clone();
    engine
        .agent_sessions
        .lock()
        .await
        .insert(thread_id, session);

    let agent_port = engine
        .agent_session_port()
        .expect("agent session port registered");
    let started = agent_port
        .start_background_task_for_agent(
            &engine,
            thread_id,
            "sleep 30",
            Some("sleep fixture"),
            Some(60),
            CompletionDelivery::Poll,
        )
        .await
        .expect("start polled task");
    let task_id = match started {
        BackgroundTaskStart::Polled { task_id, .. } => task_id,
        other => panic!("expected Polled start, got {other:?}"),
    };

    // Assistant turn 1: a zero-second poll leaves the blocking slot free.
    // The first blocking wait runs for 1 s; a second skips blocking instead of
    // waiting 30 s.
    wait_gate.observe_tool_use("t1", None, Some("msg_1"));
    let zero_poll = agent_port
        .background_task_wait_for_agent(&engine, thread_id, &task_id, Some(0), None)
        .await
        .expect("zero-second poll");
    assert!(!zero_poll.duplicate_in_turn);

    let first = agent_port
        .background_task_wait_for_agent(&engine, thread_id, &task_id, Some(1), None)
        .await
        .expect("first wait");
    assert!(!first.duplicate_in_turn);
    let first_json: serde_json::Value = serde_json::from_str(&first.output).expect("json");
    assert_eq!(first_json["finished"], false);

    let dup_started = Instant::now();
    let second = agent_port
        .background_task_wait_for_agent(&engine, thread_id, &task_id, Some(30), None)
        .await
        .expect("duplicate wait returns without blocking for 30 s");
    assert!(
        dup_started.elapsed() < Duration::from_secs(5),
        "duplicate wait must not block, took {:?}",
        dup_started.elapsed()
    );
    assert!(second.duplicate_in_turn);
    let second_json: serde_json::Value = serde_json::from_str(&second.output).expect("json");
    assert_eq!(second_json["finished"], false);

    // Assistant turn 2: if the HTTP wait precedes msg_2 by 300 ms, the grace
    // window catches the new step. That wait comes out of the 1-second budget.
    let gate_bg = wait_gate.clone();
    let advance = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        gate_bg.observe_tool_use("t2", None, Some("msg_2"));
    });
    let third_started = Instant::now();
    let third = agent_port
        .background_task_wait_for_agent(&engine, thread_id, &task_id, Some(1), None)
        .await
        .expect("next turn wait");
    let third_elapsed = third_started.elapsed();
    advance.await.expect("advance");
    assert!(!third.duplicate_in_turn);
    assert!(
        third_elapsed < Duration::from_millis(1250),
        "grace wait must come out of the 1 s budget, took {:?}",
        third_elapsed
    );
    let third_json: serde_json::Value = serde_json::from_str(&third.output).expect("json");
    assert_eq!(third_json["waited_secs"], 1);

    let _ = agent_port
        .stop_background_task_for_agent(&engine, thread_id, &task_id)
        .await;
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn count_thread_events(
    engine: &lucidos_engine::engine::LucidosEngine,
    thread_id: Uuid,
    event_type: &str,
    anchor: Option<Uuid>,
) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = $2 \
         AND ($3::uuid IS NULL OR id = $3 OR payload->>'request_event_id' = $3::text)",
    )
    .bind(thread_id)
    .bind(event_type)
    .bind(anchor)
    .fetch_one(engine.pool())
    .await
    .unwrap()
}

#[test]
fn a_typed_message_waits_for_the_permission_answer_and_runs_once() {
    run_on_engine_runtime(
        "a_typed_message_waits_for_the_permission_answer_and_runs_once",
        permission_held_case,
    );
}

async fn permission_held_case() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let thread_id = seed_chat_thread(&engine.event_bus, "hello").await;
    let message = Uuid::new_v4();
    let request_id = Uuid::new_v4().to_string();
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CommandPermissionRequested {
                request_id: request_id.clone(),
                tool_use_id: "permission-tool".into(),
                tool_name: "bash".into(),
                command: "pwd".into(),
                summary: "Read the working directory".into(),
                decision_trace: None,
                judge_failure: None,
                grant_head: None,
                grant_offer: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();

    let request: ThreadQueueRequest = serde_json::from_value(json!({
        "type": "agent-chat",
        "thread_id": thread_id,
        "event_id": message,
        "message": "Please check the totals",
        "mode": "human",
        "use_coding_agent": false,
        "origin": MessageOrigin::Device { device_id: "test-device".into() },
    }))
    .unwrap();
    let task = tokio::spawn(engine.clone().execute_thread_queue_entry(ExecutableEntry {
        id: Uuid::new_v4(),
        request,
    }));
    tokio::time::timeout(Duration::from_secs(5), async {
        while count_thread_events(&engine, thread_id, "MessageReceived", Some(message)).await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the message becomes visible while the card waits");
    assert!(!task.is_finished());
    assert_eq!(
        count_thread_events(&engine, thread_id, "CommandPermissionResolved", None).await,
        0
    );
    assert_eq!(
        count_thread_events(
            &engine,
            thread_id,
            "ChatTurnSettingsResolved",
            Some(message),
        )
        .await,
        0
    );

    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CommandPermissionResolved {
                request_id,
                allowed: false,
                reason: None,
                persist_scope: None,
                unsaved_scope: None,
                standing_deny: None,
                covered_by: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .expect("answering releases the send")
        .unwrap()
        .unwrap();
    assert_eq!(
        count_thread_events(&engine, thread_id, "MessageReceived", Some(message)).await,
        1
    );
    assert_eq!(
        count_thread_events(&engine, thread_id, "ResponseGenerated", Some(message)).await,
        1
    );
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_parked_hook_accepts_a_positioned_composer_reply() {
    if !in_engine_child("a_parked_hook_accepts_a_positioned_composer_reply").await {
        return;
    }
    struct AskForTeam;
    impl EventHookAsker for AskForTeam {
        fn ask<'life0, 'life1, 'async_trait>(
            &'life0 self,
            ask: HookAsk<'life1>,
        ) -> Pin<Box<dyn Future<Output = HookVerdict> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let verdict = if ask
                .arguments
                .get(&hook_reply_key("gate", "team"))
                .map(String::as_str)
                == Some("Platform")
            {
                HookVerdict::allowed(vec![])
            } else {
                HookVerdict::NeedsInput {
                    argument: "team".into(),
                    label: "Choose a team".into(),
                    create_label: None,
                    choices_timeout_secs: 5,
                    choices: vec![],
                }
            };
            Box::pin(async move { verdict })
        }
    }

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(AskForTeam))
        .await
        .unwrap();
    arm_hook(&engine.event_bus, "gate", "MessageReceived").await;
    let app = router_for(&engine, &pool).await;
    let thread = Uuid::new_v4();
    let starter = Uuid::new_v4();
    let chain = Uuid::new_v4();
    let (status, body) = send(
        &app,
        "POST",
        "/chat/stream",
        json!({
            "thread_id": thread, "message": "Search is slow", "mode": "human", "new_thread": true,
            "event_id": starter, "input_chain": chain, "input_seq": 1,
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (card, epoch): (Uuid, i64) = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(row) = sqlx::query_as(
                "SELECT p.card_id, t.compose_epoch FROM parked_hook_starts p
                 JOIN thread_summaries t USING (thread_id) WHERE p.thread_id=$1",
            )
            .bind(thread)
            .fetch_optional(&pool)
            .await
            .unwrap()
            {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the accepted message must open a hook card");
    let shown: (String, bool) = sqlx::query_as(
        "SELECT p.payload #>> '{starter,text}', p.sequence < q.sequence
         FROM events p JOIN events q ON q.id = $2
         WHERE p.thread_id = $1 AND p.event_type = 'HookStartParked'",
    )
    .bind(thread)
    .bind(card)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(shown, ("Search is slow".into(), true));
    let answer_path = format!("/threads/{thread}/answer-question");
    let answer = lucidos_engine::engine::thread_events::AnswerKind::FreeText {
        text: "Platform".into(),
        image_hashes: vec![],
    };
    let reply = json!({
        "tool_use_id": card, "answer": { "kind": "FreeText", "text": "Platform" },
        "event_id": Uuid::new_v4(), "input_chain": chain, "input_seq": 2, "compose_epoch": epoch,
    });
    let mut app_headers = axum::http::HeaderMap::new();
    app_headers.insert("referer", "https://example.com/app/test/".parse().unwrap());
    let (status, body) =
        send_with_headers(&app, "POST", &answer_path, reply.clone(), app_headers).await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = send(&app, "POST", &answer_path, reply.clone()).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        body.get("reason").and_then(|v| v.as_str()),
        Some(
            lucidos_api::test_support::lucidos_gateway_stamp::owner_approval::REASON_APPROVAL_ATTESTATION_REQUIRED
        ),
        "{body}"
    );
    let thread_str = thread.to_string();
    let card_str = card.to_string();
    let decision = answer.canonical_approval_decision();
    let binding =
        lucidos_api::test_support::lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding {
            card_kind:
                lucidos_api::test_support::lucidos_gateway_stamp::owner_approval::OwnerApprovalCardKind::AnswerQuestion,
            thread_id: &thread_str,
            card_or_request_id: &card_str,
            decision: &decision,
            persist_scope: "",
            always_deny: false,
        };
    let mut owner_headers = axum::http::HeaderMap::new();
    lucidos_api::api::gateway_stamp::test_support::insert_owner_approval_stamp(
        &mut owner_headers,
        "device-abc",
        "ak_hook_test",
        &binding,
    );
    let (status, body) = send_with_headers(&app, "POST", &answer_path, reply, owner_headers).await;
    assert_eq!(status, 200, "{body}");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let messages: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM events WHERE thread_id=$1 AND event_type='MessageReceived'",
            )
            .bind(thread)
            .fetch_all(&pool)
            .await
            .unwrap();
            if !messages.is_empty() {
                assert_eq!(messages, [starter]);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the typed answer must resume the original message");

    drop(app);
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_wait_is_canceled_only_through_its_own_threads_path() {
    if !in_engine_child("a_wait_is_canceled_only_through_its_own_threads_path").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let app = router_for(&engine, &pool).await;
    let mine = seed_coding_thread(&engine.event_bus, None).await;
    let theirs = seed_coding_thread(&engine.event_bus, None).await;

    let outcome = engine
        .register_event_wait(
            mine,
            "tool-1",
            &json!({
                "on": [{"event_type": "ChangeProposed"}],
                "timeout_secs": 600,
                "reason": "the build to finish",
            }),
        )
        .await;
    assert!(
        matches!(
            outcome,
            lucidos_engine::engine::event_wait::AwaitEventOutcome::Registered(_)
        ),
        "the wait must register for this test to mean anything"
    );
    let wait_id = engine.list_event_waits_for_thread(mine).await[0].wait_id;

    let (status, _) = send(
        &app,
        "POST",
        &format!("/threads/{theirs}/event-waits/{wait_id}/cancel"),
        json!({}),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(engine.list_event_waits_for_thread(mine).await.len(), 1);

    let (status, _) = send(
        &app,
        "POST",
        &format!("/threads/{mine}/event-waits/{wait_id}/cancel"),
        json!({}),
    )
    .await;
    assert_eq!(status, 200);
    assert!(engine.list_event_waits_for_thread(mine).await.is_empty());

    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn dropping_an_event_wait_request_still_finishes_arming_persisted_and_live() {
    if !in_engine_child("dropping_an_event_wait_request_still_finishes_arming_persisted_and_live")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let app = router_for(&engine, &pool).await;
    let thread = seed_coding_thread(&engine.event_bus, None).await;

    let append_tx = engine.event_bus.begin_append_for_test().await.unwrap();
    let body = json!({
        "on": [{"event_type": "ChangeProposed"}],
        "timeout_secs": 600,
        "reason": "the build to finish",
    });
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/threads/{thread}/event-waits"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request
        .headers_mut()
        .extend(stamped_device_headers("device-abc"));

    tokio::select! {
        res = app.clone().oneshot(request) => {
            panic!("request finished before the append lock released: {res:?}");
        }
        _ = wait_until_blocked_on_locks(&pool, 1) => {}
    }

    append_tx.commit().await.unwrap();

    let mut live = Vec::new();
    for _ in 0..80 {
        live = engine.list_event_waits_for_thread(thread).await;
        if !live.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let started_ids: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'wait_id' FROM events \
         WHERE thread_id = $1 AND event_type = 'EventWaitStarted'",
    )
    .bind(thread)
    .fetch_all(&pool)
    .await
    .unwrap();

    assert_eq!(
        live.len(),
        1,
        "detached registration must insert into the live cache"
    );
    assert_eq!(
        started_ids.len(),
        1,
        "detached registration must persist one EventWaitStarted row"
    );
    assert_eq!(
        started_ids[0],
        live[0].wait_id.to_string(),
        "persisted and live waits must match"
    );

    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn routed_spawns_reserve_the_new_thread_while_queued() {
    if !in_engine_child("routed_spawns_reserve_the_new_thread_while_queued").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    workspace_operations_cases::run_routed_spawns_reserve_the_new_thread_while_queued(
        engine.clone(),
        &pool,
        workspace.path().into(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_spawn_posted_to_the_read_route_is_refused_without_spending_its_nonce() {
    if !in_engine_child("a_spawn_posted_to_the_read_route_is_refused_without_spending_its_nonce")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    workspace_operations_cases::run_a_spawn_posted_to_the_read_route_is_refused_without_spending_its_nonce(
        engine.clone(),
        workspace.path().into(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_owning_agent_follows_up_and_dismisses_but_never_approves_a_permission_card() {
    if !in_engine_child(
        "an_owning_agent_follows_up_and_dismisses_but_never_approves_a_permission_card",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    workspace_operations_cases::run_an_owning_agent_follows_up_and_dismisses_but_never_approves_a_permission_card(
        engine.clone(),
        &pool,
        workspace.path().into(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn trigger_program_grant_uses_only_observed_calls_and_asks_in_the_callers_thread() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    guard_wiring::register(&engine);
    permission_requests_cases::run_asked_ahead_program_card(
        engine.clone(),
        &pool,
        workspace.path().to_owned(),
        ALWAYS_ALLOW_LABEL,
        false,
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn always_deny_on_the_asked_ahead_program_card_denies_only_the_shown_program() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    guard_wiring::register(&engine);
    permission_requests_cases::run_asked_ahead_program_card(
        engine.clone(),
        &pool,
        workspace.path().to_owned(),
        ALWAYS_DENY_LABEL,
        false,
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn always_deny_survives_an_edit_to_the_trigger_before_the_answer() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    guard_wiring::register(&engine);
    permission_requests_cases::run_asked_ahead_program_card(
        engine.clone(),
        &pool,
        workspace.path().to_owned(),
        ALWAYS_DENY_LABEL,
        true,
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn trigger_folder_grant_uses_a_recorded_refusal_and_saves_only_the_shown_folder() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    permission_requests_cases::run_asked_ahead_folder_card(
        engine.clone(),
        workspace.path().to_owned(),
        ALWAYS_ALLOW_LABEL,
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn always_deny_on_the_asked_ahead_folder_card_denies_only_the_shown_folder() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    permission_requests_cases::run_asked_ahead_folder_card(
        engine.clone(),
        workspace.path().to_owned(),
        ALWAYS_DENY_LABEL,
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn home_asks_for_named_folders_and_only_the_owners_tap_saves_them() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    permission_requests_cases::run_home_asks_for_named_folders_and_only_the_owners_tap_saves_them(
        engine.clone(),
        &pool,
        workspace.path().to_owned(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn trigger_grant_requested_at_creation_commits_with_its_answer() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    permission_requests_cases::run_trigger_grant_requested_at_creation_commits_with_its_answer(
        engine.clone(),
        &pool,
        workspace.path().to_owned(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_grant_only_trigger_update_asks_the_owner() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    permission_requests_cases::run_a_grant_only_trigger_update_asks_the_owner(
        engine.clone(),
        &pool,
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn engine_permission_card_can_wake_on_a_non_trigger_choice() {
    waking_engine_permission(false).await;
}

#[tokio::test]
async fn engine_permission_card_reports_a_failed_wake_after_recording_the_choice() {
    waking_engine_permission(true).await;
}

async fn waking_engine_permission(fail_wake: bool) {
    use lucidos_engine::engine::agent_question::{answer_pending_question, AnswerResult};
    use lucidos_engine::engine::permission::{
        parsed_options, Action, PermissionChoice, RequestCard, RequestOption,
    };
    use lucidos_engine::engine::thread_events::AnswerKind;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let thread_id = seed_chat_thread(&engine.event_bus, "Review permission").await;
    seed_thread_event(
        &engine.event_bus,
        thread_id,
        ThreadEvent::ResponseGenerated {
            text: "Waiting for the permission choice.".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
    )
    .await;
    let (words, mut request) = RequestCard {
        question: "Allow this action?".into(),
        header: "Permission",
        action: Action::Apply,
        breadth: None,
        options: vec![RequestOption {
            label: "Deny".into(),
            description: "Do not grant permission.".into(),
            choice: PermissionChoice::Refuse,
        }],
        batch: None,
    }
    .into_parts();
    request.wakes_thread = true;
    let options = parsed_options(&words);
    let option_id = options[0].id.clone();
    let tool_use_id = format!("permission-request:{}", Uuid::new_v4());
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAsked {
                tool_use_id: tool_use_id.clone(),
                cc_session_id: String::new(),
                question: words.question,
                options,
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: Some(request),
                prepared_card: None,
                hook_input: None,
                batch: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
    if fail_wake {
        sqlx::query("ALTER TABLE events ADD CHECK (event_type <> 'ContinuationStarted')")
            .execute(&pool)
            .await
            .unwrap();
    }
    assert!(matches!(
        answer_pending_question(
            &engine,
            thread_id,
            tool_use_id.clone(),
            AnswerKind::Selected { option_id },
            Some(MessageOrigin::Device {
                device_id: "test-owner".into()
            }),
        )
        .await,
        AnswerResult::Resumed
    ));
    let quiet: bool = sqlx::query_scalar(
        "SELECT COALESCE((payload->>'quiet')::bool, false) FROM events WHERE thread_id = $1
         AND event_type = 'UserQuestionAnswered' AND payload->>'tool_use_id' = $2",
    )
    .bind(thread_id)
    .bind(tool_use_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!quiet);
    if fail_wake {
        let error: String = sqlx::query_scalar(
            "SELECT payload->>'error' FROM events WHERE thread_id = $1 AND event_type = 'ResponseFailed'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .expect("a wake failure is visible after the answer lands");
        assert!(error.contains("Permission choice recorded"));
    } else {
        let reason: Option<String> = sqlx::query_scalar(
            "SELECT payload->>'reason' FROM events WHERE thread_id = $1 AND event_type = 'ContinuationStarted'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            reason.as_deref(),
            Some(lucidos_engine::engine::continuation_reason::PERMISSION_CARD_ANSWERED_REASON)
        );
        let note: String = sqlx::query_scalar(
            "SELECT payload->>'text' FROM events WHERE thread_id = $1 AND event_type = 'PromptInjected'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(note, "[Engine note: permission card answered] The owner picked \"Deny\". The permission was not granted.");
    }
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn allow_once_on_an_older_trigger_grant_card_saves_nothing() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    permission_requests_cases::run_allow_once_on_an_older_trigger_grant_card_saves_nothing(
        engine.clone(),
        &pool,
        workspace.path().to_owned(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn allow_once_runs_the_parked_turn_and_no_model_call_happens_before() {
    run_on_engine_runtime(
        "allow_once_runs_the_parked_turn_and_no_model_call_happens_before",
        || async {
            let (_pool, db) = setup_test_db().await;
            let (engine, _workspace) = boot_event_wait_engine(&db).await;
            spawn_gate_remote_start_cases::run_allow_once_runs_the_parked_turn_and_nothing_before(
                engine.clone(),
            )
            .await;
            engine.pool().close().await;
            teardown_test_db(&db).await;
        },
    );
}

#[test]
fn dont_allow_ends_a_remote_start_unstarted() {
    run_on_engine_runtime("dont_allow_ends_a_remote_start_unstarted", || async {
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_event_wait_engine(&db).await;
        spawn_gate_remote_start_cases::run_dont_allow_ends_the_thread_unstarted(engine.clone())
            .await;
        engine.pool().close().await;
        teardown_test_db(&db).await;
    });
}

#[test]
fn stop_cancels_a_parked_start_and_no_turn_runs() {
    run_on_engine_runtime("stop_cancels_a_parked_start_and_no_turn_runs", || async {
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_event_wait_engine(&db).await;
        spawn_gate_remote_start_cases::run_stop_cancels_a_parked_start(engine.clone()).await;
        engine.pool().close().await;
        teardown_test_db(&db).await;
    });
}

#[test]
fn an_allowed_coding_agent_start_resumes_the_coding_agent_not_a_chat_turn() {
    run_on_engine_runtime(
        "an_allowed_coding_agent_start_resumes_the_coding_agent_not_a_chat_turn",
        || async {
            let (_pool, db) = setup_test_db().await;
            let (engine, _workspace) = boot_event_wait_engine(&db).await;
            spawn_gate_remote_start_cases::run_an_allowed_coding_agent_start_resumes_the_coding_agent(
                engine.clone(),
            )
            .await;
            engine.pool().close().await;
            teardown_test_db(&db).await;
        },
    );
}

#[test]
fn spawn_gate_chat_tool_waits_for_trigger_permission_before_submitting() {
    run_on_engine_runtime(
        "spawn_gate_chat_tool_waits_for_trigger_permission_before_submitting",
        chat_tool_trigger_permission_case,
    );
}

async fn chat_tool_trigger_permission_case() {
    use lucidos_agent_loop::engine::agentic_loop::run_coding_agent_for_test;
    use lucidos_api::api::gateway_stamp::test_support::insert_owner_approval_stamp;
    use lucidos_api::test_support::lucidos_gateway_stamp::owner_approval::{
        OwnerApprovalBinding, OwnerApprovalCardKind,
    };
    use lucidos_engine::core::PreferenceStore;
    use lucidos_engine::engine::permission::menu::{ALLOW_FOR_THIS_THREAD_LABEL, DONT_ALLOW_LABEL};
    use lucidos_engine::engine::ports::agent_session::ALWAYS_ALLOW_TRIGGER_START_LABEL;
    use lucidos_engine::engine::ports::tools::ToolExecutionOutcome;
    use lucidos_engine::engine::thread_events::{AnswerKind, EngineReason};
    use lucidos_engine::engine::trigger_writes::TriggerWrite;
    use lucidos_engine::runtime::CodingAgent;
    use std::os::unix::fs::PermissionsExt;

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    let app = router_for(&engine, &pool).await;
    let agent = workspace.path().join("claude");
    std::fs::write(&agent, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let key = engine
        .agent_registry()
        .binary_path_pref_key(&CodingAgent::ClaudeCode.agent_id())
        .unwrap();
    PreferenceStore::set(&pool, &engine.event_bus, key, agent.to_str().unwrap(), None)
        .await
        .unwrap();
    let folder = workspace.path().join("data/apps/sample");
    std::fs::create_dir_all(&folder).unwrap();

    let submissions = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events WHERE event_type = 'ThreadQueued'",
        )
        .fetch_one(&pool)
    };
    let owner = Some(MessageOrigin::Device {
        device_id: "test-device".into(),
    });
    for (trigger_id, label, allow, standing) in [
        ("trig-denied", DONT_ALLOW_LABEL, false, false),
        ("trig-scoped", ALLOW_FOR_THIS_THREAD_LABEL, true, false),
        (
            "trig-standing",
            ALWAYS_ALLOW_TRIGGER_START_LABEL,
            true,
            true,
        ),
    ] {
        let before = submissions().await.unwrap();
        engine
            .emit_trigger_write(
                TriggerWrite::Created,
                trigger_id,
                json!({
                    "trigger_id": trigger_id,
                    "name": "Nightly review",
                    "schedule": ["0 0 3 * * *"],
                    "run": { "type": "intent", "intent": "Run a coding agent" },
                }),
                owner.clone(),
            )
            .await
            .unwrap();
        let thread_id = Uuid::new_v4();
        let mut input = lucidos_engine::test_support::message_received("Run a coding agent");
        if let ThreadEvent::MessageReceived { origin, mode, .. } = &mut input {
            let scheduler = MessageOrigin::engine(EngineReason::Scheduler {
                trigger_id: trigger_id.into(),
                trigger_name: None,
                actor_email: None,
            });
            *mode = scheduler.mode();
            *origin = Some(scheduler);
        }
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: input,
                meta: EventMeta {
                    channel: Some(EventChannel::Chat),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();

        let args = json!({"prompt": "Review the changes", "folder": folder, "coding_agent": "claude-code"});
        let mut tool = std::pin::pin!(run_coding_agent_for_test(&engine, thread_id, args));
        let (card, option_id): (String, String) = tokio::select! {
            outcome = &mut tool => panic!("the tool returned before asking: {outcome:?}"),
            card = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let card = sqlx::query_as::<_, (String, String)>(
                        "SELECT payload->>'tool_use_id', opt->>'id' FROM events,
                         jsonb_array_elements(payload->'options') opt
                         WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'
                           AND payload #>> '{permission_request,action}' = 'start-trigger-coding-agent'
                           AND opt->>'label' = $2",
                    )
                    .bind(thread_id)
                    .bind(label)
                    .fetch_optional(&pool)
                    .await
                    .unwrap();
                    if let Some(card) = card {
                        break card;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }) => card.expect("the calling chat should open its permission card"),
        };
        assert_eq!(submissions().await.unwrap(), before);
        let answer = AnswerKind::Selected { option_id };
        let path = format!("/threads/{thread_id}/answer-question");
        let body = json!({"tool_use_id": card, "answer": answer});
        let (status, response) = send(&app, "POST", &path, body.clone()).await;
        assert_eq!(status, 403, "{response}");
        assert_eq!(submissions().await.unwrap(), before);

        let mut headers = axum::http::HeaderMap::new();
        insert_owner_approval_stamp(
            &mut headers,
            "device-abc",
            "ak_trigger_start_test",
            &OwnerApprovalBinding {
                card_kind: OwnerApprovalCardKind::AnswerQuestion,
                thread_id: &thread_id.to_string(),
                card_or_request_id: &card,
                decision: &answer.canonical_approval_decision(),
                persist_scope: "",
                always_deny: false,
            },
        );
        let (status, response) = send_with_headers(&app, "POST", &path, body, headers).await;
        assert_eq!(status, 200, "{response}");
        let outcome = tokio::time::timeout(Duration::from_secs(10), tool)
            .await
            .expect("the tool should complete after the owner's answer");
        if allow {
            assert!(
                matches!(outcome, ToolExecutionOutcome::Success(_)),
                "{outcome:?}"
            );
        } else {
            assert!(
                matches!(outcome, ToolExecutionOutcome::Error { text, .. } if text.contains("declined"))
            );
        }
        assert_eq!(submissions().await.unwrap(), before + i64::from(allow));
        assert_eq!(
            engine.trigger_configs.read().unwrap()[trigger_id].coding_agent_grant,
            standing
        );
    }

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn spawn_gate_trigger_cards_check_every_trigger() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    spawn_gate_remote_start_cases::run_trigger_start_cards_check_every_trigger(engine.clone())
        .await;
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn spawn_gate_overtaken_trigger_start_releases_the_card_slot() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    spawn_gate_remote_start_cases::run_overtaken_trigger_start_releases_the_card_slot(
        engine.clone(),
    )
    .await;
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn spawn_gate_trigger_answers_recover_for_the_parked_attempt() {
    use lucidos_engine::engine::event_bus::{EventBus, SpawnRequest};
    use lucidos_engine::engine::ports::agent_session::SpawnDispatcher;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let (thread_id, continuation) =
        spawn_gate_remote_start_cases::run_trigger_start_answers_recover_for_the_parked_attempt(
            engine.clone(),
        )
        .await;

    let (restarted_bus, _rx) = EventBus::new(pool.clone());
    let restarted_bus = Arc::new(restarted_bus);
    lucidos_agent_loop::engine::agent_recovery::settle_orphaned_live_threads(
        &pool,
        &restarted_bus,
        &Default::default(),
    )
    .await;
    let (dispatcher, mut requests) = SpawnDispatcher::spawn(pool.clone(), restarted_bus);
    let Some(SpawnRequest::Continue {
        thread_id: resumed_thread,
        event_id,
    }) = tokio::time::timeout(Duration::from_secs(5), requests.recv())
        .await
        .unwrap()
    else {
        panic!("the parked start must be redispatched after boot");
    };
    assert_eq!((resumed_thread, event_id), (thread_id, continuation));
    dispatcher.abort();
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn accepted_saved_chat_executes_with_original_identity_and_saved_provenance() {
    if !in_engine_child("accepted_saved_chat_executes_with_original_identity_and_saved_provenance")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    draft_submission_cases::run_accepted_saved_chat_executes_with_original_identity_and_saved_provenance(
        engine.clone(),
        pool.clone(),
        workspace.path(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn follow_up_retires_the_question_that_raced_message_routing() {
    use lucidos_agent_session::test_support::emit_follow_up_prompt_for_test;
    use lucidos_engine::engine::thread_events::AnswerKind;
    use lucidos_engine::engine::{AgentInputKind, AgentUserInput};
    use lucidos_engine::runtime::CodingAgent;
    use lucidos_engine::test_support::start_cc_session;

    if !in_engine_child("follow_up_retires_the_question_that_raced_message_routing").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let thread_id = Uuid::new_v4();
    start_cc_session(&engine.event_bus, thread_id, "test/raced-question", None).await;
    let input = engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "Use the default".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: lucidos_engine::engine::thread_events::ActorMode::Human,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap()
        .expect("user message persisted")
        .event_id;
    let tool_use_id = "raced-question";
    let mut waiter = engine
        .question_wait_registry
        .register(thread_id, tool_use_id)
        .await;
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAsked {
                question: "Which format?".into(),
                options: vec![],
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: None,
                tool_use_id: tool_use_id.into(),
                batch: None,
                cc_session_id: "test-session".into(),
                worktree_path: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap()
        .expect("question persisted");

    let mut follow_up = AgentUserInput {
        text: "Use the default".into(),
        images: None,
        origin_event_id: Some(input),
        kind: AgentInputKind::ReentryFromEngine,
        completion: None,
    };
    assert!(emit_follow_up_prompt_for_test(
        &engine,
        thread_id,
        CodingAgent::ClaudeCode,
        &EventMeta::NONE,
        &follow_up
    )
    .await
    .is_none());
    assert!(
        engine
            .question_wait_registry
            .has_waiter(thread_id, tool_use_id)
            .await
    );
    follow_up.kind = AgentInputKind::User;
    let prompt_id = emit_follow_up_prompt_for_test(
        &engine,
        thread_id,
        CodingAgent::ClaudeCode,
        &EventMeta::NONE,
        &follow_up,
    )
    .await
    .expect("recorded follow-up");
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT event_type, payload->'answer'->>'kind' FROM events WHERE thread_id = $1 \
         AND (event_type = 'UserQuestionAnswered' OR id = $2) ORDER BY sequence",
    )
    .bind(thread_id)
    .bind(prompt_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("UserQuestionAnswered".into(), Some("Superseded".into())),
            ("CodingAgentPromptSent".into(), None),
        ]
    );
    let answer = waiter.try_recv().expect("hook released before forwarding");
    assert_eq!(
        answer.answers,
        serde_json::to_value(AnswerKind::Superseded).unwrap()
    );
    assert!(
        !engine
            .question_wait_registry
            .has_waiter(thread_id, tool_use_id)
            .await
    );
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn recover_stuck_retires_agent_cards_before_continuing() {
    use lucidos_agent_session::test_support::recover_stuck_for_test;
    use lucidos_engine::engine::types::AgentSession;
    use lucidos_engine::runtime::CodingAgent;
    use lucidos_engine::test_support::start_cc_session;

    if !in_engine_child("recover_stuck_retires_agent_cards_before_continuing").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    let thread_id = Uuid::new_v4();
    start_cc_session(&engine.event_bus, thread_id, "claude-code/test", None).await;
    let question = |id: &str, hook_input| ThreadEvent::UserQuestionAsked {
        question: "Which format?".into(),
        options: vec![],
        multi_select: false,
        owner_approval: None,
        permission_request: None,
        prepared_card: None,
        hook_input,
        tool_use_id: id.into(),
        batch: None,
        cc_session_id: "sid-test".into(),
        worktree_path: None,
    };
    let engine_card = lucidos_engine::core::event_hooks::HookInputCard {
        starter_id: None,
        hook: "select-format".into(),
        argument: "format".into(),
        label: "Format".into(),
        create_label: None,
        choices_timeout_secs: 10,
        choices: vec![],
    };
    for event in [
        question("posted", None),
        ThreadEvent::CodingAgentPromptSent {
            input_event_id: None,
            text: "Use the default".into(),
            coding_agent: CodingAgent::ClaudeCode,
            origin: None,
        },
        question("engine", Some(Box::new(engine_card))),
        question("queued", None),
    ] {
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event,
                meta: EventMeta::NONE,
            })
            .await
            .unwrap()
            .expect("fixture event persisted");
    }
    let (session, _msg_rx) = AgentSession::for_test();
    let mut waiter = engine
        .question_wait_registry
        .register(thread_id, "posted")
        .await;
    recover_stuck_for_test(&engine, thread_id, session).await;
    assert_eq!(
        waiter.try_recv().expect("dead hook released").answers["kind"],
        "Canceled"
    );
    assert!(
        !engine
            .question_wait_registry
            .has_waiter(thread_id, "posted")
            .await
    );

    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT event_type, payload->>'tool_use_id', payload->'answer'->>'kind' \
         FROM events WHERE thread_id = $1 AND event_type IN ('UserQuestionAnswered', 'ContinuationRequested') \
         ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "UserQuestionAnswered".into(),
                Some("queued".into()),
                Some("Canceled".into())
            ),
            (
                "UserQuestionAnswered".into(),
                Some("posted".into()),
                Some("Canceled".into())
            ),
            ("ContinuationRequested".into(), None, None),
        ]
    );
    let cards = lucidos_engine::engine::question_park_sql::open_cards(&pool, thread_id)
        .await
        .unwrap();
    assert_eq!(
        cards.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        vec!["engine"]
    );
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn review_spawn_returns_409_at_round_cap_unless_max_rounds_raises_it() {
    if !in_engine_child("review_spawn_returns_409_at_round_cap_unless_max_rounds_raises_it").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    lucidos_api::test_support::review_event_wait_cases::review_spawn_returns_409_at_round_cap_unless_max_rounds_raises_it(
        engine.clone(),
        workspace.path().to_path_buf(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn review_spawn_resolves_external_repo_commits_and_reports_roster() {
    if !in_engine_child("review_spawn_resolves_external_repo_commits_and_reports_roster").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    lucidos_api::test_support::review_event_wait_cases::review_spawn_resolves_external_repo_commits_and_reports_roster(
        engine.clone(),
        workspace.path().to_path_buf(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn review_spawn_enforces_tier_floor_upward_override_and_review_coverage() {
    if !in_engine_child("review_spawn_enforces_tier_floor_upward_override_and_review_coverage")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_event_wait_engine(&db).await;
    lucidos_api::test_support::review_event_wait_cases::review_spawn_enforces_tier_floor_upward_override_and_review_coverage(
        engine.clone(),
        workspace.path().to_path_buf(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}
