//! Integration tests exercising `lucidos-guard` wired onto `LucidosEngine`,
//! `lucidos-api`, and `lucidos-agent-pi` (Wave C).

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

use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use lucidos_api::api::permission_test_fixtures::agent_thread;
use lucidos_engine::core::event_hooks::HookVerdict;
use lucidos_engine::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN, HEADER_DEVICE_ID,
};
use lucidos_engine::engine::event_bus::BusEvent;
use lucidos_engine::engine::permission::tool_grants::AnsweredBy;
use lucidos_engine::engine::ports::tools::ToolExecutionOutcome;
use lucidos_engine::engine::thread_events::{
    AllowScope, AnswerKind, EventMeta, McpEnablementSource, ThreadEvent,
};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::runtime::agent_driver::CanonicalTool;
use lucidos_engine::runtime::{AgentId, AgentRegistry, StubAgentDriver};
use lucidos_engine::test_support::{
    arm_hook, run_on_engine_runtime, seed_chat_thread, seed_coding_thread, teardown_test_db,
    FakeHookAsker,
};

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}
use lucidos_guard::engine::agent_permission::worktree_write_auto_allowed;
use lucidos_guard::engine::coding_command_grants::{
    derive_allow_pattern_with_registry, input_touches_protected_path_with_registry,
};
use lucidos_guard::engine::command_guard::{
    static_classify, CommandSite, RiskLane, StaticVerdict, TrustedHeads,
};
use lucidos_mcp::mcp::McpManager;
use lucidos_scheduler::tokio_util::sync::CancellationToken;
use serde_json::json;
use tower::ServiceExt as _;
use uuid::Uuid;

async fn boot_guard_engine(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
    api_threads_wiring::install_test_support();
    let (engine, workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        db,
        Arc::new(agent_host_wiring::EngineAgentHost),
    )
    .await;
    let _event_wait = lucidos_event_wait::EventWaitServiceImpl::register(&engine).await;
    lucidos_engine_boot::register(&engine);
    guard_wiring::register(&engine);
    tools_wiring::register(&engine);
    chat_wiring::register(&engine);
    agent_session_wiring::register(&engine);
    agent_loop_wiring::register(&engine);
    (engine, workspace)
}

#[test]
fn bash_tools_receive_the_environment_captured_for_permission_checks() {
    run_on_engine_runtime(
        "bash_tools_receive_the_environment_captured_for_permission_checks",
        async || {
            use lucidos_engine::core::shell::BashDirectoryResolution;
            use lucidos_engine::core::EnvironmentVariableStore;
            use lucidos_engine::llm::tool_names::{RUN_BASH, RUN_BASH_BACKGROUND};
            use lucidos_engine::runtime::agent_sandbox::Sandbox;

            let (pool, db) = setup_test_db().await;
            let (engine, _workspace) = boot_guard_engine(&db).await;
            let thread = seed_chat_thread(&engine.event_bus, "check tools").await;
            let sandbox = Sandbox::unsandboxed();
            let args = json!({"command": "printf '%s' \"$CDPATH\""});
            let set =
                |value| EnvironmentVariableStore::upsert(&engine.event_bus, "CDPATH", value, None);
            set("first-directory").await.unwrap();
            let launch = engine.capture_bash_tool_environment(thread).await;
            assert_ne!(
                launch.directory_resolution(),
                BashDirectoryResolution::CurrentDirectory
            );
            set("second-directory").await.unwrap();
            let retry = engine.capture_bash_tool_environment(thread).await;
            let tools = engine.tool_registry_port().unwrap();

            for (env, expected) in [(&launch, "first-directory"), (&retry, "second-directory")] {
                for tool in [RUN_BASH, RUN_BASH_BACKGROUND] {
                    let result = match tools
                        .execute_tool_in_sandbox(
                            &engine,
                            tool,
                            &args,
                            "",
                            Uuid::new_v4(),
                            None,
                            thread,
                            Some(&sandbox),
                            Some(env),
                        )
                        .await
                    {
                        ToolExecutionOutcome::Success(text) => text,
                        other => panic!("expected success for {tool}, got {other:?}"),
                    };
                    let stdout = if tool == RUN_BASH_BACKGROUND {
                        let payload: serde_json::Value = serde_json::from_str(&result).unwrap();
                        let task = payload["task_id"].as_str().unwrap();
                        engine
                            .bash_background
                            .read_output_in_memory_wait(task, Duration::from_secs(5))
                            .await
                            .unwrap()
                            .stdout
                    } else {
                        result
                    };
                    assert_eq!(stdout, expected, "{tool}");
                }
            }
            drop(engine);
            pool.close().await;
            teardown_test_db(&db).await;
        },
    );
}

fn agent_headers(thread_id: Option<Uuid>) -> HeaderMap {
    init_agent_origin_secret("guard-integration-test-secret".to_string());
    let mut h = HeaderMap::new();
    let token = mint_agent_origin_token(thread_id, 0, None)
        .expect("the secret is installed above, so minting cannot fail");
    h.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    h
}

fn test_router(engine: Arc<LucidosEngine>, workspace_path: std::path::PathBuf) -> axum::Router {
    let pool = engine.pool().clone();
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    lucidos_api::api::create_router(
        engine.clone(),
        pool,
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        workspace_path,
        scheduler,
        chrono::Utc::now(),
        Arc::new(lucidos_event_hooks::WorkspaceHooks),
    )
}

async fn emit_thread(engine: &LucidosEngine, thread_id: Uuid, event: ThreadEvent) {
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
}

async fn ask_question(engine: &LucidosEngine, thread_id: Uuid, id: &str) {
    emit_thread(
        engine,
        thread_id,
        ThreadEvent::UserQuestionAsked {
            tool_use_id: id.into(),
            batch: None,
            cc_session_id: String::new(),
            question: "Pick one".into(),
            options: Vec::new(),
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
    )
    .await;
}

async fn mcp_request_ids(engine: &LucidosEngine, thread_id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload->>'request_id' FROM events \
         WHERE aggregate_id = $1 AND event_type = 'McpPermissionRequested' ORDER BY sequence",
    )
    .bind(thread_id.to_string())
    .fetch_all(engine.pool())
    .await
    .unwrap()
}

async fn wait_for_mcp_requests(engine: &LucidosEngine, thread_id: Uuid, count: usize) {
    for _ in 0..200 {
        if mcp_request_ids(engine, thread_id).await.len() >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the thread never held {count} MCP permission requests");
}

fn ask_mcp(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    tool: &'static str,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<lucidos_engine::engine::mcp_permission::McpAsk> {
    let engine = engine.clone();
    tokio::spawn(async move {
        engine
            .ask_mcp_permission(
                "files",
                "Files",
                tool,
                &format!("mcp__files__{tool}"),
                &json!({}),
                "{}",
                thread_id,
                &format!("tu-{tool}"),
                &EventMeta::NONE,
                &cancel,
            )
            .await
    })
}

async fn allow_mcp(engine: &LucidosEngine, request_id: String) {
    assert!(
        lucidos_engine::engine::mcp_permission::resolve_mcp_permission(
            engine,
            request_id,
            true,
            None,
            AnsweredBy::tap(None),
            "test",
        )
        .await
    );
}

async fn boot_chat_with_open_question(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir, Uuid) {
    let (engine, workspace) = boot_guard_engine(db).await;
    let thread_id = seed_chat_thread(&engine.event_bus, "use files").await;
    ask_question(&engine, thread_id, "a").await;
    (engine, workspace, thread_id)
}

async fn cancel_question(engine: &LucidosEngine, thread_id: Uuid, tool_use_id: &str) {
    emit_thread(
        engine,
        thread_id,
        ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: tool_use_id.into(),
            answer: AnswerKind::Canceled,
            quiet: false,
        },
    )
    .await;
}

#[tokio::test]
async fn mcp_prompts_wait_for_the_open_card_and_show_one_at_a_time() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace, thread_id) = boot_chat_with_open_question(&db).await;

    let cancel = CancellationToken::new();
    let read = ask_mcp(&engine, thread_id, "read", cancel.clone());
    let write = ask_mcp(&engine, thread_id, "write", cancel.clone());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        mcp_request_ids(&engine, thread_id).await.is_empty(),
        "no prompt shows while the question is open"
    );

    cancel_question(&engine, thread_id, "a").await;
    wait_for_mcp_requests(&engine, thread_id, 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let shown = mcp_request_ids(&engine, thread_id).await;
    assert_eq!(shown.len(), 1, "one prompt at a time");

    allow_mcp(&engine, shown[0].clone()).await;
    wait_for_mcp_requests(&engine, thread_id, 2).await;
    allow_mcp(
        &engine,
        mcp_request_ids(&engine, thread_id).await[1].clone(),
    )
    .await;

    for waiter in [read, write] {
        let ask = tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("both calls get an answer")
            .unwrap();
        assert!(matches!(
            ask,
            lucidos_engine::engine::mcp_permission::McpAsk::Proceed
        ));
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_prompt_canceled_while_it_waits_leaves_no_card() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace, thread_id) = boot_chat_with_open_question(&db).await;

    let cancel = CancellationToken::new();
    let read = ask_mcp(&engine, thread_id, "read", cancel.clone());
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();
    let ask = tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .expect("a cancel ends the wait")
        .unwrap();
    assert!(matches!(
        ask,
        lucidos_engine::engine::mcp_permission::McpAsk::Refuse(_)
    ));

    cancel_question(&engine, thread_id, "a").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(mcp_request_ids(&engine, thread_id).await.is_empty());
    assert!(engine
        .pending_mcp_permission
        .lock()
        .unwrap()
        .by_request_id
        .is_empty());
    teardown_test_db(&db).await;
}

#[test]
fn registry_delegates_coding_command_grants_and_protected_paths() {
    let alpha = AgentId::new("alpha-agent").unwrap();
    let registry = AgentRegistry::new(
        vec![
            Arc::new(
                StubAgentDriver::new("alpha-agent")
                    .with_protected_path_markers(&[".alpha/", ".shared/"])
                    .with_allowed_tools_renderer(|grants| {
                        Some(format!("alpha-base,{}", grants.join(",")))
                    }),
            ),
            Arc::new(
                StubAgentDriver::new("beta-agent")
                    .with_protected_path_markers(&[".shared/", ".beta/"])
                    .with_tool_canonicalizer(|raw| match raw {
                        "exec_shell" => CanonicalTool::Command {
                            persisted_name: "Bash",
                            auto_allow_safe_without_opt_in: true,
                        },
                        "patch_files" => CanonicalTool::MultiFilePatch,
                        _ => CanonicalTool::Other,
                    })
                    .with_broad_grant_policy(|tool| tool != "custom_no_broad"),
            ),
        ],
        alpha,
    )
    .expect("valid registry");

    let protected_cmd = json!({ "command": "echo hi > .alpha/config.json" });
    assert!(input_touches_protected_path_with_registry(
        &registry,
        "exec_shell",
        &protected_cmd
    ));
    assert_eq!(
        derive_allow_pattern_with_registry(
            &registry,
            "exec_shell",
            &protected_cmd,
            AllowScope::Narrow,
            &TrustedHeads::NONE,
        ),
        None
    );
    assert_eq!(
        derive_allow_pattern_with_registry(
            &registry,
            "exec_shell",
            &json!({ "command": "git status" }),
            AllowScope::Narrow,
            &TrustedHeads::NONE,
        )
        .as_deref(),
        Some("Bash(git:*)")
    );
    assert_eq!(
        derive_allow_pattern_with_registry(
            &registry,
            "custom_no_broad",
            &json!({}),
            AllowScope::Broad,
            &TrustedHeads::NONE,
        ),
        None
    );
}

#[tokio::test]
async fn command_deny_check_enforces_standing_denies_and_review_side_effects() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_guard_engine(&db).await;
    let review = agent_thread(&engine.event_bus).await;
    sqlx::query(
        "UPDATE thread_summaries SET coding_agent_review = true, \
         review_base_sha = $2, review_head_sha = $3 WHERE thread_id = $1",
    )
    .bind(review)
    .bind("a".repeat(40))
    .bind("b".repeat(40))
    .execute(&pool)
    .await
    .unwrap();
    lucidos_engine::engine::permission::standing_deny::record(
        &engine,
        review,
        "Bash(forbidden-bin:*)".into(),
        AnsweredBy::tap(None),
    )
    .await
    .unwrap();
    let router = test_router(engine, workspace.path().to_owned());
    for (command, expect_refusal) in [
        ("forbidden-bin --flag", true),
        ("git push origin HEAD:main --force", true),
        ("gh pr merge 123 --admin", true),
        (
            "curl -X POST http://127.0.0.1:8080/api/v1/chat/stream",
            true,
        ),
        ("ls -la .agents/rules 2>/dev/null || true", false),
        ("ls docs/adr/*0821*", false),
        ("git log --oneline -5", false),
    ] {
        let payload = json!({ "command": command });
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri("/api/v1/internal/command-deny-check")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(payload.to_string()))
            .unwrap();
        request.headers_mut().extend(agent_headers(Some(review)));
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let refusal: Option<String> = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            refusal.is_some(),
            expect_refusal,
            "unexpected refusal for {command}: {refusal:?}"
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn only_the_owners_click_approves_a_launch_line() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = lucidos_engine::engine::event_bus::EventBus::new(pool.clone());
    lucidos_engine::core::DeviceStore::register(&pool, &bus, "owner-phone", None, None)
        .await
        .unwrap();
    let server = lucidos_engine::core::McpServerStore::register(
        &pool,
        &bus,
        "srv",
        "srv",
        "/usr/local/bin/srv",
        &[],
        &Default::default(),
        None,
    )
    .await
    .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let manager = McpManager::new(pool.clone(), bus.clone(), workspace.path().into());

    init_agent_origin_secret("mcp-click-test-secret".to_string());
    let mut agent = HeaderMap::new();
    let token = mint_agent_origin_token(Some(Uuid::new_v4()), 0, None).unwrap();
    agent.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    lucidos_api::api::approve_launch_by_owner_click(&manager, &pool, &bus, &agent, &server)
        .await
        .unwrap();
    assert!(!manager.is_launch_approved(&server).await.unwrap());

    let mut typed = HeaderMap::new();
    typed.insert(HEADER_DEVICE_ID, "owner-phone".parse().unwrap());
    lucidos_api::api::approve_launch_by_owner_click(&manager, &pool, &bus, &typed, &server)
        .await
        .unwrap();
    assert!(
        !manager.is_launch_approved(&server).await.unwrap(),
        "a typed device id with no gateway stamp is not the owner's click"
    );

    let owner =
        lucidos_api::api::gateway_stamp::test_support::stamped_device_headers("owner-phone");
    lucidos_api::api::approve_launch_by_owner_click(&manager, &pool, &bus, &owner, &server)
        .await
        .unwrap();
    assert!(manager.is_launch_approved(&server).await.unwrap());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_launch_audit_line_states_approval_and_the_static_verdict() {
    use lucidos_engine::core::McpLaunchLine;
    use lucidos_tools::engine::tools::mcp::launch_audit_line;
    let (_pool, db) = setup_test_db().await;
    let (engine, ws) = boot_guard_engine(&db).await;
    let root = ws.path();
    let audit = |shown: &str, full: &str, approved| {
        let line = McpLaunchLine::new(shown.to_string(), full.to_string());
        launch_audit_line(&engine, Some(&line), approved, root)
    };
    let line = audit("npx -y server", "npx -y server", false);
    assert!(line.contains("not approved"), "{line}");
    assert!(line.contains("needs a judgment at start"), "{line}");
    assert!(line.ends_with("npx -y server\n"), "{line}");
    let line = audit("echo hi", "echo hi", true);
    assert!(line.contains("(approved, static check: safe)"), "{line}");
    let line = audit("echo '[REDACTED]'", "rm -rf /", false);
    assert!(
        line.contains("catastrophic"),
        "the verdict reads the whole command: {line}"
    );
    assert!(line.ends_with("echo '[REDACTED]'\n"), "{line}");
    assert!(launch_audit_line(&engine, None, false, root).contains("unknown"));
    teardown_test_db(&db).await;
}

#[test]
fn no_parallel_safe_tool_has_a_command_guard_lane() {
    let destructive = json!({ "command": "rm -rf /", "code": "import shutil; shutil.rmtree('/')" });
    for name in lucidos_agent_loop::test_support::PARALLEL_SAFE_TOOLS {
        assert_eq!(
            static_classify(name, &destructive, CommandSite::TextOnly { root: None }),
            StaticVerdict::Settled(RiskLane::Safe),
            "{name} is classified by the command guard, so it cannot skip it in a parallel run"
        );
    }
}

#[test]
fn a_child_whose_first_message_a_hook_allows_inherits_its_parents_servers() {
    run_on_engine_runtime(
        "a_child_whose_first_message_a_hook_allows_inherits_its_parents_servers",
        allowed_child_case,
    );
}

async fn allowed_child_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_guard_engine(&db).await;
    lucidos_engine::core::McpServerStore::register(
        &pool,
        &engine.event_bus,
        "stub",
        "stub",
        "/usr/local/bin/stub",
        &[],
        &Default::default(),
        None,
    )
    .await
    .unwrap();
    let parent = seed_chat_thread(&engine.event_bus, "fan out").await;
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id: parent,
            event: ThreadEvent::ThreadMcpServerEnabled {
                server_id: "stub".into(),
                by: McpEnablementSource::Agent,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
    let asker = FakeHookAsker::new(HookVerdict::allowed(Vec::new()));
    engine
        .event_bus
        .install_event_hook_asker(asker.clone())
        .await
        .unwrap();
    arm_hook(&engine.event_bus, "office-hours", "MessageReceived").await;
    let child = Uuid::new_v4();

    let turn = tokio::spawn({
        let engine = engine.clone();
        async move {
            lucidos_chat::test_support::spawn_child_chat_turn_for_test(
                &engine,
                child,
                parent,
                "check the stub",
            )
            .await;
        }
    });
    let inherited = tokio::time::timeout(Duration::from_secs(10), async {
        while !engine
            .mcp_manager()
            .enabled_servers(child)
            .await
            .contains("stub")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    turn.abort();

    assert!(
        inherited.is_ok(),
        "the child never inherited its parent's server"
    );
    assert_eq!(asker.asked().len(), 1, "the hook judged the first message");
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_pi_bash_call_asks_under_the_name_a_stored_bash_line_covers() {
    use lucidos_agent_pi::lucidos_pi_tools::{permission_ask, PiTool};

    let registry = AgentRegistry::new(
        vec![Arc::new(lucidos_agent_pi::PiDriver::new())],
        lucidos_engine::runtime::CodingAgent::Pi.agent_id(),
    )
    .unwrap();
    let ask = permission_ask(
        PiTool::Bash,
        &json!({ "command": "git push origin main" }),
        std::path::Path::new("/home/user/worktree"),
    )
    .expect("a readable bash call")
    .expect("bash needs permission");
    assert_eq!(ask.tool_name, "command_execution");
    for (scope, stored) in [
        (AllowScope::Narrow, "Bash(git:*)"),
        (AllowScope::Broad, "Bash"),
    ] {
        assert_eq!(
            derive_allow_pattern_with_registry(
                &registry,
                ask.tool_name,
                &ask.input,
                scope,
                &TrustedHeads::NONE,
            )
            .as_deref(),
            Some(stored)
        );
    }
}

#[test]
fn every_pi_file_tool_asks_under_a_name_the_worktree_fast_path_reads() {
    use lucidos_agent_pi::lucidos_pi_tools::{permission_ask, PiTool};

    let root = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(root.path()).unwrap();
    for (tool, input) in [
        (PiTool::Write, json!({ "path": "src/a.rs", "content": "x" })),
        (
            PiTool::Edit,
            json!({ "path": "a.rs", "edits": [{ "oldText": "a", "newText": "b" }] }),
        ),
        (
            PiTool::Edit,
            json!({ "path": "a.rs", "edits": [
                { "oldText": "a", "newText": "b" },
                { "oldText": "c", "newText": "d" },
            ] }),
        ),
    ] {
        let inside = permission_ask(tool, &input, &root).unwrap().unwrap();
        assert!(
            worktree_write_auto_allowed(inside.tool_name, &inside.input, Some(&root)),
            "{} inside the worktree needs no card",
            inside.tool_name
        );
        let mut escaping = input.clone();
        escaping["path"] = serde_json::Value::from("../outside/a.rs");
        let outside = permission_ask(tool, &escaping, &root).unwrap().unwrap();
        assert!(
            !worktree_write_auto_allowed(outside.tool_name, &outside.input, Some(&root)),
            "{} outside the worktree must reach the card",
            outside.tool_name
        );
    }
}

#[tokio::test]
async fn unregistered_guard_facades_fail_closed() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(agent_host_wiring::EngineAgentHost),
    )
    .await;

    let mut judge_cache = std::collections::HashMap::new();
    let mut ctx = lucidos_engine::engine::command_permission::CommandGuardCtx {
        enabled: true,
        judge_enabled: false,
        judge_cache: &mut judge_cache,
        bash_directory_resolution: None,
    };
    let cancel = CancellationToken::new();
    let decision = engine
        .command_guard_decision(
            &mut ctx,
            "run_bash",
            &json!({ "command": "echo hi" }),
            Uuid::new_v4(),
            "tool-1",
            &EventMeta::NONE,
            &cancel,
            None,
        )
        .await;
    assert!(
        matches!(
            decision,
            lucidos_engine::engine::command_guard::GuardDecision::Refuse(_)
        ),
        "expected Refuse when guard service is unregistered, got {decision:?}"
    );
    assert!(
        lucidos_engine::engine::command_guard::review_side_effect_refusal(&engine, "ls").is_some()
    );
    assert!(
        lucidos_engine::engine::command_guard::catastrophic_reason_for_command(&engine, "ls")
            .is_some()
    );
    assert!(lucidos_engine::engine::command_guard::command_reads_secret(&engine, "echo hi").await);
    assert!(
        lucidos_engine::engine::command_guard::tool_reads_secret(
            &engine,
            None,
            "run_bash",
            &json!({ "command": "echo hi" }),
        )
        .await
    );
    assert_eq!(
        lucidos_engine::engine::command_guard::static_classify(
            &engine,
            "run_bash",
            &json!({ "command": "echo hi" }),
            CommandSite::TextOnly { root: None },
        ),
        StaticVerdict::Settled(RiskLane::Catastrophic),
    );

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_copilot_bash_call_maps_to_stored_bash_grants_and_protects_copilot_dir() {
    let registry = AgentRegistry::new(
        vec![Arc::new(lucidos_agent_copilot::CopilotDriver::new())],
        lucidos_engine::runtime::CodingAgent::Copilot.agent_id(),
    )
    .unwrap();
    let input = json!({ "command": "git push origin main" });
    for (scope, stored) in [
        (AllowScope::Narrow, "Bash(git:*)"),
        (AllowScope::Broad, "Bash"),
    ] {
        assert_eq!(
            derive_allow_pattern_with_registry(
                &registry,
                "bash",
                &input,
                scope,
                &TrustedHeads::NONE,
            )
            .as_deref(),
            Some(stored)
        );
    }
    assert_eq!(
        derive_allow_pattern_with_registry(
            &registry,
            "bash",
            &json!({ "command": "echo x > .copilot/config.json" }),
            AllowScope::Narrow,
            &TrustedHeads::NONE,
        ),
        None,
        "narrow grant must not cover writes under .copilot/"
    );
    assert_eq!(
        derive_allow_pattern_with_registry(
            &registry,
            "edit",
            &json!({ "file_path": "/repo/src/lib.rs" }),
            AllowScope::Broad,
            &TrustedHeads::NONE,
        ),
        None,
        "Copilot file write tools must not allow broad grants"
    );
}

#[tokio::test]
async fn claude_codes_other_shell_tools_are_judged_as_commands() {
    use lucidos_guard::engine::agent_permission::{
        prompt_coding_agent_permission, PermissionPromptContext,
    };

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_guard_engine(&db).await;
    let registry = AgentRegistry::new(
        vec![Arc::new(lucidos_agent_claude_code::ClaudeCodeDriver::new())],
        lucidos_engine::runtime::CodingAgent::ClaudeCode.agent_id(),
    )
    .unwrap();
    let thread = seed_coding_thread(&engine.event_bus, None).await;
    lucidos_engine::engine::permission::standing_deny::record(
        &engine,
        thread,
        "Bash(forbidden-bin:*)".into(),
        AnsweredBy::tap(None),
    )
    .await
    .unwrap();
    let pending = std::sync::Mutex::default();
    let ask = |tool: &str, input: serde_json::Value| {
        prompt_coding_agent_permission(
            PermissionPromptContext {
                pool: &pool,
                event_bus: &engine.event_bus,
                pending: &pending,
                workspace_path: workspace.path(),
                worktree_path: None,
                registry: &registry,
                host: None,
            },
            lucidos_guard::ports::guard::CodingAgentPermissionInput {
                thread_id: thread,
                tool_use_id: Uuid::new_v4().to_string(),
                tool_name: tool.into(),
                input,
            },
        )
    };
    let offer = async |tool: &str, input: serde_json::Value| {
        tokio::select! {
            outcome = ask(tool, input) => panic!("{tool} must card, got {:?}", outcome.reason),
            offer = async {
                loop {
                    let waiting = pending.lock().unwrap().by_request_id.keys().next().cloned();
                    if let Some(id) = waiting {
                        break pending.lock().unwrap().take(&id).unwrap().grant_offer;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => offer,
        }
    };

    for tool in ["Monitor", "PowerShell"] {
        for (command, why) in [
            ("rm -rf /", "Refused by the command guard"),
            ("forbidden-bin --watch", "forbidden-bin"),
        ] {
            let asked = ask(tool, json!({ "command": command }));
            let outcome = tokio::time::timeout(Duration::from_secs(20), asked)
                .await
                .unwrap_or_else(|_| panic!("{tool} carded {command} instead of refusing it"));
            let reason = outcome.reason.unwrap_or_default();
            assert!(!outcome.allowed && reason.contains(why), "{tool}: {reason}");
        }

        let secret = offer(tool, json!({ "command": "cat ~/.lucidos/secret-keys/db" })).await;
        assert!(secret.withheld.is_some(), "{tool}: {secret:?}");
        assert_eq!(
            (&secret.broad, &secret.narrow, &secret.session),
            (&None, &None, &None)
        );

        let plain = offer(tool, json!({ "command": "git push origin main" })).await;
        assert_eq!(plain.narrow.as_deref(), Some("Bash(git:*)"), "{tool}");
        for pattern in [&plain.broad, &plain.narrow, &plain.session] {
            assert_ne!(
                pattern.as_deref(),
                Some(tool),
                "a bare name covers every command"
            );
        }

        let socket = offer(tool, json!({ "ws": { "url": "wss://example.com" } })).await;
        assert_eq!(
            (&socket.broad, &socket.narrow, &socket.session),
            (&None, &None, &None)
        );
    }

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

const IMAGE_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","serverInfo":{"name":"pics","version":"1"}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"fetch","description":"Fetch pictures","inputSchema":{"type":"object","properties":{}}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$(cat "$PICS_RESULT_FILE")"
      ;;
  esac
done
"#;

fn png_base64(width: u32, height: u32, shade: u8) -> String {
    use base64::Engine as _;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, height, image::Rgba([shade, shade, shade, 255]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
}

/// A thread that may call the `pics` server, whose `fetch` answers `result`.
async fn thread_with_pics_server(
    pool: &sqlx::PgPool,
    engine: &LucidosEngine,
    dir: &std::path::Path,
    result: &serde_json::Value,
) -> Uuid {
    use lucidos_engine::core::McpServerStore;

    let script = dir.join("pics.sh");
    lucidos_engine::runtime::stub_executable::write_stub_executable(&script, IMAGE_SERVER);
    let result_file = dir.join("result.json");
    std::fs::write(&result_file, result.to_string()).unwrap();
    let env = std::collections::HashMap::from([(
        "PICS_RESULT_FILE".to_string(),
        lucidos_engine::core::McpEnvValue::Plain(result_file.display().to_string()),
    )]);
    let command = script.display().to_string();
    let bus = &engine.event_bus;
    let server = McpServerStore::register(pool, bus, "pics", "Pics", &command, &[], &env, None)
        .await
        .unwrap();
    McpServerStore::set_auto_approve(pool, bus, "pics", true, None)
        .await
        .unwrap();
    let manager = engine.mcp_manager();
    manager.approve_launch(&server, None).await.unwrap();
    manager.start_server("pics").await.unwrap();
    let thread_id = seed_chat_thread(bus, "fetch pictures").await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ThreadMcpServerEnabled {
            server_id: "pics".into(),
            by: McpEnablementSource::User,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    thread_id
}

#[test]
fn a_local_mcp_call_keeps_earlier_edits_and_says_when_it_could_not() {
    run_on_engine_runtime(
        "a_local_mcp_call_keeps_earlier_edits_and_says_when_it_could_not",
        mcp_keeps_edits_case,
    );
}

async fn mcp_keeps_edits_case() {
    use lucidos_engine::llm::mock::MOCK_TOOL_CALL_SENTINEL;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_guard_engine(&db).await;
    let dir = tempfile::tempdir().unwrap();
    let answer = |is_error: bool| json!({"content": [{"type": "text", "text": "answered"}], "isError": is_error});
    let parent = thread_with_pics_server(&pool, &engine, dir.path(), &answer(false)).await;
    let root = engine.workspace_path().to_path_buf();
    let note = root.join("data/artifacts/note.md");
    let call = || async {
        let child = Uuid::new_v4();
        let prompt = format!("{MOCK_TOOL_CALL_SENTINEL} mcp__pics__fetch {{}}");
        tokio::time::timeout(
            Duration::from_secs(60),
            lucidos_chat::test_support::spawn_child_chat_turn_for_test(
                &engine, child, parent, &prompt,
            ),
        )
        .await
        .expect("the turn finishes");
        sqlx::query_scalar::<_, String>(
            "SELECT payload->>'result' FROM events \
             WHERE thread_id = $1 AND event_type = 'ToolResult' \
             AND payload->>'name' = 'mcp__pics__fetch'",
        )
        .bind(child)
        .fetch_one(&pool)
        .await
        .unwrap()
    };

    std::fs::write(&note, "an edit nobody committed").unwrap();
    let result = call().await;
    assert!(result.contains("answered"), "{result}");
    assert!(!result.contains("may not be in history"), "{result}");
    let texts = lucidos_engine::test_support::git_history(&root, "data/artifacts/note.md");
    assert_eq!(texts, ["an edit nobody committed"]);

    std::fs::write(&note, "staged by the user").unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "data/artifacts/note.md"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(staged.success());
    for is_error in [false, true] {
        std::fs::write(dir.path().join("result.json"), answer(is_error).to_string()).unwrap();
        let result = call().await;
        assert!(result.contains("answered"), "{result}");
        assert!(result.contains("may not be in history"), "{result}");
    }

    engine.mcp_manager().stop_server("pics").await.unwrap();
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_commit_made_before_an_mcp_call_survives_its_wipe() {
    run_on_engine_runtime(
        "a_commit_made_before_an_mcp_call_survives_its_wipe",
        mcp_wipe_case,
    );
}

async fn mcp_wipe_case() {
    use lucidos_engine::core::history_copy::HistoryCopy;
    use lucidos_engine::core::repository_lock::{lock_workspace_repo, MAIN_LOCKS};
    use lucidos_engine::llm::mock::MOCK_TOOL_CALL_SENTINEL;

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_guard_engine(&db).await;
    let root = engine.workspace_path().to_path_buf();
    let dir = tempfile::tempdir().unwrap();
    let answer = json!({"content": [{"type": "text", "text": "answered"}]});
    let parent = thread_with_pics_server(&pool, &engine, dir.path(), &answer).await;
    let (copy, mut reports) = HistoryCopy::new(root.clone());
    MAIN_LOCKS.protect(copy);
    let sh = |script: &str| {
        let done = std::process::Command::new("sh")
            .args(["-ec", script])
            .current_dir(&root)
            .status();
        assert!(done.unwrap().success(), "{script}");
    };
    sh("echo late > data/artifacts/late.md && git add data && \
        git -c user.name=T -c user.email=t@example.com commit -qm late");
    let result_file = dir.path().join("result.json");
    std::fs::remove_file(&result_file).unwrap();
    sh(&format!("mkfifo '{}'", result_file.display()));

    let child = Uuid::new_v4();
    let prompt = format!("{MOCK_TOOL_CALL_SENTINEL} mcp__pics__fetch {{}}");
    let turn =
        lucidos_chat::test_support::spawn_child_chat_turn_for_test(&engine, child, parent, &prompt);
    let during = tokio::task::spawn_blocking({
        let root = root.clone();
        move || {
            // The open waits until the server reads its answer, inside the call.
            let mut answering = std::fs::File::options()
                .write(true)
                .open(result_file)
                .unwrap();
            let wiped = std::process::Command::new("rm")
                .args(["-rf", ".git", "data"])
                .current_dir(root)
                .status();
            assert!(wiped.unwrap().success());
            std::io::Write::write_all(&mut answering, answer.to_string().as_bytes()).unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(60), async {
        turn.await;
        during.await.unwrap();
    })
    .await
    .expect("the turn finishes");

    drop(lock_workspace_repo().await);
    let report = reports.try_recv().expect("the wipe is seen");
    assert!(report.result.is_ok(), "{report:?}");
    let late = std::fs::read_to_string(root.join("data/artifacts/late.md")).unwrap();
    assert_eq!(late, "late\n");

    engine.mcp_manager().stop_server("pics").await.unwrap();
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[test]
fn an_mcp_image_reaches_the_model_and_the_thread_stores_only_a_stub() {
    run_on_engine_runtime(
        "an_mcp_image_reaches_the_model_and_the_thread_stores_only_a_stub",
        mcp_image_turn_case,
    );
}

async fn mcp_image_turn_case() {
    use base64::Engine as _;
    use lucidos_engine::engine::types::MAX_IMAGE_DIMENSION;
    use lucidos_engine::llm::mock::{MOCK_DESCRIBE_RESULTS_SENTINEL, MOCK_TOOL_CALL_SENTINEL};

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_guard_engine(&db).await;
    let small = png_base64(3, 2, 40);
    let large = png_base64(MAX_IMAGE_DIMENSION * 5, 4, 200);
    let dir = tempfile::tempdir().unwrap();
    let result = json!({"content": [
        {"type": "text", "text": "two pictures"},
        {"type": "image", "data": small, "mimeType": "image/png"},
        {"type": "image", "data": "AAAA", "mimeType": "image/png"},
        {"type": "image", "data": large, "mimeType": "image/png"},
        {"type": "text", "text": format!("[IMAGE_CONTENT:image/png]\n{small}")},
    ]});
    let parent = thread_with_pics_server(&pool, &engine, dir.path(), &result).await;
    let child = Uuid::new_v4();
    let prompt = format!(
        "{MOCK_DESCRIBE_RESULTS_SENTINEL}\n{MOCK_TOOL_CALL_SENTINEL} mcp__pics__fetch {{}}"
    );

    tokio::time::timeout(
        Duration::from_secs(60),
        lucidos_chat::test_support::spawn_child_chat_turn_for_test(&engine, child, parent, &prompt),
    )
    .await
    .expect("the turn finishes");

    let reply: String = sqlx::query_scalar(
        "SELECT payload->>'text' FROM events \
         WHERE thread_id = $1 AND event_type = 'ResponseGenerated'",
    )
    .bind(child)
    .fetch_one(&pool)
    .await
    .unwrap();
    let lines: Vec<&str> = reply.lines().collect();
    let first_image = lines
        .iter()
        .position(|l| l.starts_with("image: "))
        .expect("the model was sent images");
    assert!(
        lines[..first_image]
            .iter()
            .any(|l| l.starts_with("result: ")),
        "images follow the tool result: {reply}"
    );
    let result_text = lines[..first_image].join("\n");
    assert!(result_text.contains("[Image 1: image/png, displayed to you below]"));
    assert!(result_text.contains("[Image 2 could not be included: "));
    assert!(result_text.contains("[Image 3: image/png, displayed to you below]"));
    assert!(
        result_text.contains("[IMAGE_CONTENT:image/png]"),
        "marker-shaped MCP text stays literal: {result_text}"
    );
    let images: Vec<(&str, &str)> = lines[first_image..]
        .iter()
        .map(|l| {
            let mut fields = l.trim_start_matches("image: ").splitn(2, ' ');
            (fields.next().unwrap(), fields.next().unwrap())
        })
        .collect();
    assert_eq!(images.len(), 2, "only the two decodable images: {reply}");
    assert_eq!(images[0], ("image/png", small.as_str()));
    let fitted = base64::engine::general_purpose::STANDARD
        .decode(images[1].1)
        .unwrap();
    let fitted = image::load_from_memory(&fitted).unwrap();
    assert!(
        fitted.width() <= MAX_IMAGE_DIMENSION,
        "the large image is fitted"
    );

    let stored: String = sqlx::query_scalar(
        "SELECT payload->>'result' FROM events \
         WHERE thread_id = $1 AND event_type = 'ToolResult' AND payload->>'name' = 'mcp__pics__fetch'",
    )
    .bind(child)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(stored.contains("[Image 1: image/png, "), "{stored}");
    assert!(stored.contains("not stored in the thread]"), "{stored}");
    assert!(!stored.contains("displayed to you below"), "{stored}");
    assert!(!stored.contains(&large), "no image data is stored");
    let stored_images: serde_json::Value = sqlx::query_scalar(
        "SELECT payload->'images' FROM events \
         WHERE thread_id = $1 AND event_type = 'ToolResult' AND payload->>'name' = 'mcp__pics__fetch'",
    )
    .bind(child)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_images, json!([]), "the event carries no images");

    engine.mcp_manager().stop_server("pics").await.unwrap();
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[test]
fn the_agent_learns_where_the_safety_copy_is_on_every_outcome() {
    run_on_engine_runtime(
        "the_agent_learns_where_the_safety_copy_is_on_every_outcome",
        safety_copy_case,
    );
}

/// Run one scripted tool call as a real chat turn, and return its stored result.
/// `cancel_after` names a file whose deletion stops the turn.
async fn tool_turn(
    engine: &Arc<LucidosEngine>,
    parent: Uuid,
    tool: &str,
    args: serde_json::Value,
    cancel_after: Option<&std::path::Path>,
) -> (Uuid, serde_json::Value) {
    use lucidos_engine::llm::mock::MOCK_TOOL_CALL_SENTINEL;

    let thread = Uuid::new_v4();
    let prompt = format!("{MOCK_TOOL_CALL_SENTINEL} {tool} {args}");
    let turn =
        lucidos_chat::test_support::spawn_child_chat_turn_for_test(engine, thread, parent, &prompt);
    let cancel = async {
        if let Some(path) = cancel_after {
            while path.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            engine.cancel_thread(thread, None);
        }
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(turn, cancel)
    })
    .await
    .expect("the turn finishes");
    let payload = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ToolResult'",
    )
    .bind(thread)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    (thread, payload)
}

#[test]
fn a_background_command_keeps_earlier_edits_and_says_when_it_could_not() {
    run_on_engine_runtime(
        "a_background_command_keeps_earlier_edits_and_says_when_it_could_not",
        background_keeps_edits_case,
    );
}

async fn background_keeps_edits_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_guard_engine(&db).await;
    let root = workspace.path();
    let note = root.join("data/artifacts/note.md");
    let parent = seed_chat_thread(&engine.event_bus, "run in the background").await;
    let start = || async {
        let args = json!({ "command": "true" });
        let (_, result) = tool_turn(&engine, parent, "run_bash_background", args, None).await;
        let text = result["result"].as_str().unwrap().to_string();
        assert!(text.contains("task_id"), "{text}");
        text
    };

    std::fs::write(&note, "an edit nobody committed").unwrap();
    let text = start().await;
    assert!(!text.contains("may not be in history"), "{text}");
    let texts = lucidos_engine::test_support::git_history(root, "data/artifacts/note.md");
    assert_eq!(texts, ["an edit nobody committed"]);

    std::fs::write(&note, "staged by the user").unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "data/artifacts/note.md"])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(staged.success());
    let text = start().await;
    assert!(text.contains("may not be in history"), "{text}");

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn safety_copy_case() {
    use lucidos_engine::core::{prefs, PreferenceStore};
    use lucidos_engine::engine::git_ops::command_checkpoint_ref;

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_guard_engine(&db).await;
    let root = workspace.path();
    for (key, value) in [
        (prefs::COMMAND_GUARD.key(), "true"),
        (prefs::COMMAND_GUARD_JUDGE.key(), "false"),
    ] {
        PreferenceStore::set(&pool, &engine.event_bus, key, value, None)
            .await
            .unwrap();
    }
    let parent = seed_chat_thread(&engine.event_bus, "clean up").await;
    std::fs::create_dir_all(root.join("data")).unwrap();

    let git_dir = root.join(".git");
    let set_aside = root.join("git-set-aside");
    std::fs::rename(&git_dir, &set_aside).unwrap();
    // Stop Git discovering a checkout above the test workspace.
    std::fs::write(&git_dir, "gitdir: missing-test-repository\n").unwrap();
    std::fs::write(root.join("data/uncopied.txt"), "x").unwrap();
    let (_, result) = tool_turn(
        &engine,
        parent,
        "run_bash",
        json!({ "command": "rm data/uncopied.txt" }),
        None,
    )
    .await;
    assert!(
        !root.join("data/uncopied.txt").exists(),
        "the command still runs"
    );
    let text = result["result"].as_str().unwrap();
    assert!(text.contains("could NOT save a copy"), "{text}");
    std::fs::remove_file(&git_dir).unwrap();
    std::fs::rename(&set_aside, &git_dir).unwrap();

    for (name, tool, tail) in [
        ("success", "run_bash", ""),
        ("failure", "run_bash", "; exit 3"),
        ("cancel", "run_bash", "; sleep 60"),
        ("background", "run_bash_background", ""),
    ] {
        let file = format!("data/{name}.txt");
        let seen = root.join(format!("data/{name}.refs"));
        std::fs::write(root.join(&file), name).unwrap();
        // The command records the refs first, so the copy provably predates it.
        let command =
            format!("ls .git/refs/lucidos/command-checkpoints > data/{name}.refs; rm {file}{tail}");
        let (_, result) = tool_turn(
            &engine,
            parent,
            tool,
            json!({ "command": command }),
            (name == "cancel").then(|| root.join(&file)).as_deref(),
        )
        .await;
        let text = result["result"].as_str().unwrap();
        let prefix = command_checkpoint_ref("");
        let id: String = text
            .split(&prefix)
            .nth(1)
            .unwrap_or_else(|| panic!("{name}: the result names no copy: {text}"))
            .chars()
            .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
            .collect();
        assert!(
            text.contains("Git-ignored files are not in the copy"),
            "{text}"
        );
        tokio::time::timeout(Duration::from_secs(20), async {
            while root.join(&file).exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the command deletes its file");
        let refs = std::fs::read_to_string(&seen).unwrap();
        assert!(
            refs.lines().any(|line| line == id),
            "{name}: the copy existed before the command ran: {refs}"
        );
        let restore = text
            .split('`')
            .find(|code| code.starts_with("git --literal-pathspecs restore"))
            .expect("the note carries a restore command")
            .replace("<path>", &file);
        let (thread, result) = tool_turn(
            &engine,
            parent,
            "run_bash",
            json!({ "command": restore }),
            None,
        )
        .await;
        assert_eq!(
            std::fs::read_to_string(root.join(&file)).ok().as_deref(),
            Some(name),
            "{result}"
        );
        let cards: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events \
             WHERE thread_id = $1 AND event_type = 'CommandPermissionRequested'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(cards, 0, "{name}: a restore asks nothing");
    }

    engine.pool().close().await;
    teardown_test_db(&db).await;
}
