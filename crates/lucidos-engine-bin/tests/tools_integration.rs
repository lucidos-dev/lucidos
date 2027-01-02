//! Cross-crate integration tests exercising `lucidos-tools` (`ToolRegistryPort`)
//! wired onto `LucidosEngine` alongside `ChatPort`, `AgentLoopPort`, `GuardPort`,
//! `EventWaitPort`, and `EngineAgentHost` (Wave D Unit 2).

#[allow(dead_code)]
#[path = "../src/wiring/agent_drivers.rs"]
mod agent_drivers_wiring;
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
#[path = "../src/wiring/history_copy.rs"]
mod history_copy_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/tools.rs"]
mod tools_wiring;

#[path = "tools_integration/history_copy.rs"]
mod history_copy;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use lucidos_agent_session::test_support::spawn_gate_remote_start_cases;
use lucidos_api::api::gateway_stamp::test_support::stamped_device_headers;
use lucidos_api::api::permission_test_fixtures::{agent_thread, answer_and_tap, ask_prepared};
use lucidos_api::test_support::{bootstrap_scheduler_cases, hooks_tools_cases};
use lucidos_chat::test_support::{
    engine_reentries_never_start_a_turn_on_either_stopped_lane_case,
    process_message_hello_for_test,
    queued_turns_read_pending_picks_and_keep_explicit_overrides_case, system_prompt_tools_cases,
};
use lucidos_engine::core::credentials::AuthType;
use lucidos_engine::core::prefs;
use lucidos_engine::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use lucidos_engine::engine::event_bus::EventBus;
use lucidos_engine::engine::permission::menu::ALLOW_ONCE_LABEL;
use lucidos_engine::engine::permission::Resolution;
use lucidos_engine::engine::ports::tools::ToolExecutionOutcome;
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::llm::ProviderBuildContext;
use lucidos_engine::runtime::intelligence_ladder::{self, LadderSurface};
use lucidos_engine::test_support::{
    boot_mock_engine_with_drivers, boot_mock_engine_with_host, in_engine_child,
    run_on_engine_runtime, seed_chat_thread, seed_oauth_account, seed_preference, teardown_test_db,
    test_db_url,
};
use lucidos_event_wait::EventWaitServiceImpl;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use uuid::Uuid;

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

fn register_tools_ports(engine: &Arc<LucidosEngine>) {
    api_threads_wiring::install_test_support();
    guard_wiring::register(engine);
    tools_wiring::register(engine);
    chat_wiring::register(engine);
    agent_session_wiring::register(engine);
    agent_loop_wiring::register(engine);
    lucidos_engine_boot::register(engine);
}

async fn boot_tools_engine(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
    let (engine, workspace) =
        boot_mock_engine_with_host(db, Arc::new(agent_host_wiring::EngineAgentHost)).await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    register_tools_ports(&engine);
    (engine, workspace)
}

fn router_for(engine: &Arc<LucidosEngine>) -> axum::Router {
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    lucidos_api::api::create_router(
        engine.clone(),
        engine.pool().clone(),
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        engine.workspace_path().to_path_buf(),
        scheduler,
        chrono::Utc::now(),
        Arc::new(lucidos_event_hooks::WorkspaceHooks),
    )
}

async fn send_json(
    router: axum::Router,
    method: &str,
    path: &str,
    headers: HeaderMap,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    let payload = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(payload).unwrap();
    request.headers_mut().extend(headers);
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn tools_registry_dispatches_across_tier4_chat_and_agent_loop_ports() {
    if !in_engine_child("tools_registry_dispatches_across_tier4_chat_and_agent_loop_ports").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    let port = engine
        .tool_registry_port()
        .expect("ToolRegistryPort registered at boot");

    // Capabilities read goes through ToolsServiceImpl -> LucidosEngine DB/prefs.
    let caps = port.read_turn_capabilities(&engine).await;
    assert!(caps.intents.is_empty());

    // ChatPort bridge: wake_parent on a root thread reports the exact no-parent error.
    let root = seed_chat_thread(&engine.event_bus, "root").await;
    let wake_err = match port
        .execute_tool(
            &engine,
            lucidos_engine::llm::tool_names::WAKE_PARENT,
            &json!({ "wake": true }),
            "",
            Uuid::new_v4(),
            None,
            root,
        )
        .await
    {
        ToolExecutionOutcome::Error { text, .. } => text,
        other => panic!("root thread has no parent, got {other:?}"),
    };
    assert!(wake_err.contains("no parent"), "{wake_err}");

    // ChatPort bridge: list_held_messages runs cleanly against an empty workspace.
    let held = match port
        .execute_tool(
            &engine,
            lucidos_engine::llm::tool_names::THREADS,
            &json!({ "action": "held_messages" }),
            "",
            Uuid::new_v4(),
            None,
            root,
        )
        .await
    {
        ToolExecutionOutcome::Success(text) => text,
        other => panic!("held_messages succeeds, got {other:?}"),
    };
    assert_eq!(held, "[]");

    // AgentLoopPort bridge: submit_draft reaches DraftSubmissionService through AgentLoopPort.
    let draft_err = match port
        .execute_tool(
            &engine,
            lucidos_engine::llm::tool_names::THREADS,
            &json!({
                "action": "submit_draft",
                "thread_id": root.to_string(),
                "expected_revision": 1,
                "expected_epoch": 1,
            }),
            "",
            Uuid::new_v4(),
            None,
            root,
        )
        .await
    {
        ToolExecutionOutcome::Error { text, .. } => text,
        other => panic!("no saved draft exists, got {other:?}"),
    };
    assert!(draft_err.starts_with("Error:"), "{draft_err}");

    drop(engine);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_failing_source_fails_only_its_own_slice() {
    if !in_engine_child("a_failing_source_fails_only_its_own_slice").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    bootstrap_scheduler_cases::a_failing_source_fails_only_its_own_slice_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn concurrent_snapshots_leave_the_pool_to_other_requests() {
    if !in_engine_child("concurrent_snapshots_leave_the_pool_to_other_requests").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    bootstrap_scheduler_cases::concurrent_snapshots_leave_the_pool_to_other_requests_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn providerless_boot_health_chat_and_live_configuration() {
    const CHILD: &str = "LUCIDOS_TEST_PROVIDERLESS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "providerless_boot_health_chat_and_live_configuration",
                    "--nocapture",
                ])
                .env("RUST_MIN_STACK", "16777216")
                .env(CHILD, "1")
                .env("GIT_AUTHOR_NAME", "Test User")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test User")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .env("HOME", home.path())
                .env_remove("LUCIDOS_GATEWAY_DATA")
                .env_remove("LUCIDOS_BOOT_WITHOUT_PROVIDER")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let (pool, db) = setup_test_db().await;
    for pref in lucidos_engine::llm::provider_preferences::PROVIDER_ENABLED_SWITCHES {
        seed_preference(&pool, pref.key(), "false").await.unwrap();
    }
    seed_preference(&pool, prefs::OPENCODE_FREE_ENABLED.key(), "false")
        .await
        .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let engine = Arc::new(
        LucidosEngine::new(
            workspace.path().to_path_buf(),
            &test_db_url(&db),
            ProviderBuildContext {
                default_model: prefs::CHAT_MODEL.default_text().into(),
                model_is_mock: false,
                vertex_project_id: String::new(),
                vertex_location: lucidos_engine::llm::vertex_defaults::location_handle(
                    String::new(),
                ),
                vertex_token_cache: None,
                model_registry: Default::default(),
                not_served: Default::default(),
                claude_gateway_access: None,
                chatgpt_plan_access: None,
                github_copilot_token_cache: None,
            },
            Arc::new(agent_host_wiring::EngineAgentHost),
            Box::new(lucidos_engine::engine::provider_test_support::TestProviders::default()),
        )
        .await
        .expect("engine boots without provider or opt-in"),
    );
    engine.set_self_arc(&engine);
    register_tools_ports(&engine);
    let router = router_for(&engine);

    let (status, body) = send_json(
        router.clone(),
        "GET",
        "/api/v1/health",
        HeaderMap::new(),
        None,
    )
    .await;
    let caps = body["workspace_client"]["capabilities"]
        .as_array()
        .expect("workspace_client capabilities array");
    assert!(caps.iter().any(|c| c == "workspace-api-v1"));
    assert!(!caps.iter().any(|c| c == "trusted-remote-client"));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["llm_configured"], false);

    let thread = Uuid::new_v4();
    process_message_hello_for_test(&engine, thread).await;
    let failure: Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ResponseFailed' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .expect("chat emits visible failure");
    assert!(
        failure.to_string().contains("No LLM provider configured"),
        "{failure}"
    );
    assert!(failure.to_string().contains("Settings"), "{failure}");
    for (key, value) in [
        (prefs::LOCAL_BASE_URL.key(), "http://127.0.0.1:1/v1"),
        (prefs::PROVIDER_ENABLED_LOCAL.key(), "true"),
    ] {
        lucidos_engine::core::PreferenceStore::set(&pool, &engine.event_bus, key, value, None)
            .await
            .unwrap();
    }
    async fn wait_configured(engine: &LucidosEngine, expected: bool) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while engine.llm_configured() != expected {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("provider subscriber updates live handle");
    }
    wait_configured(&engine, true).await;
    lucidos_engine::core::PreferenceStore::set(
        &pool,
        &engine.event_bus,
        prefs::PROVIDER_ENABLED_LOCAL.key(),
        "false",
        None,
    )
    .await
    .unwrap();
    wait_configured(&engine, false).await;
    let (_, body) = send_json(router, "GET", "/api/v1/health", HeaderMap::new(), None).await;
    assert_eq!(body["llm_configured"], false);
    engine.mark_shutting_down();
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_owner_arms_disarms_and_removes_a_hook() {
    if !in_engine_child("the_owner_arms_disarms_and_removes_a_hook").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    hooks_tools_cases::the_owner_arms_disarms_and_removes_a_hook_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_agent_acts_only_on_a_once_permission_for_the_exact_content() {
    if !in_engine_child("an_agent_acts_only_on_a_once_permission_for_the_exact_content").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    hooks_tools_cases::an_agent_acts_only_on_a_once_permission_for_the_exact_content_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unasked_hook_and_an_unattested_caller_are_refused() {
    if !in_engine_child("an_unasked_hook_and_an_unattested_caller_are_refused").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    hooks_tools_cases::an_unasked_hook_and_an_unattested_caller_are_refused_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn owner_observes_transitions_modes_and_reads_7d_observation_counts() {
    if !in_engine_child("owner_observes_transitions_modes_and_reads_7d_observation_counts").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    hooks_tools_cases::owner_observes_transitions_modes_and_reads_7d_observation_counts_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn agent_observing_permission_grant_cannot_arm_as_enforcing() {
    if !in_engine_child("agent_observing_permission_grant_cannot_arm_as_enforcing").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    hooks_tools_cases::agent_observing_permission_grant_cannot_arm_as_enforcing_case(
        engine,
        workspace.path().to_path_buf(),
    )
    .await;
    teardown_test_db(&db).await;
}

async fn chat_ladder(engine: &LucidosEngine) -> intelligence_ladder::IntelligenceLadder {
    intelligence_ladder::load(engine.pool(), &engine.model_routes(), LadderSurface::Chat).await
}

async fn removable_laddered_model(engine: &LucidosEngine) -> String {
    let ladder = chat_ladder(engine).await;
    let offer = intelligence_ladder::ChatOffer::load(engine.pool(), engine.model_routes()).await;
    let default = intelligence_ladder::default_chat_selection(engine.pool(), &offer)
        .await
        .model;
    ladder
        .pairs()
        .into_iter()
        .map(|r| r.model)
        .find(|m| *m != default)
        .expect("a model on the chat ladder besides the default's")
}

async fn allow_once(bus: &EventBus, thread: Uuid, request_id: &str) {
    let card = ask_prepared(bus, thread, request_id).await;
    let picked = card.pick(ALLOW_ONCE_LABEL);
    assert!(matches!(
        answer_and_tap(bus, thread, &card, picked).await,
        Resolution::Granted(_)
    ));
}

async fn manage_models(
    engine: &Arc<LucidosEngine>,
    thread: Uuid,
    args: Value,
) -> Result<String, String> {
    let tool = lucidos_engine::capability_manifest::domains()
        .iter()
        .find(|d| d.name == "models")
        .unwrap()
        .tool_name;
    if engine.api_router().is_none() {
        let router = router_for(engine);
        engine.set_api_router(router);
    }
    match engine
        .tool_registry_port()
        .unwrap()
        .execute_tool(engine, tool, &args, "", Uuid::new_v4(), None, thread)
        .await
    {
        ToolExecutionOutcome::Success(text) => Ok(text),
        ToolExecutionOutcome::Error { text, .. } => Err(text),
        other => panic!("unexpected model tool outcome: {other:?}"),
    }
}

fn tool_asked(refusal: &str) -> String {
    assert!(refusal.starts_with("Error: Nothing changed"), "{refusal}");
    refusal.split('`').nth(1).unwrap().to_owned()
}

fn ladder_action(action: &str, model: &str, reason: &str) -> Value {
    json!({ "action": action, "id": model, "reason": reason })
}

#[tokio::test]
async fn the_agents_model_tool_edits_the_ladder_only_with_the_owners_permission() {
    if !in_engine_child("the_agents_model_tool_edits_the_ladder_only_with_the_owners_permission")
        .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    let bus = engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let model = removable_laddered_model(&engine).await;
    let listed = || async { chat_ladder(&engine).await.lists_model(&model) };

    let err = manage_models(&engine, thread, ladder_action("disable", &model, ""))
        .await
        .unwrap_err();
    assert!(err.contains("400"), "an agent gives a reason: {err}");

    let disable = ladder_action("disable", &model, "The swap.");
    let err = manage_models(&engine, thread, disable.clone())
        .await
        .unwrap_err();
    let request_id = tool_asked(&err);
    assert!(listed().await, "no permission changes nothing");

    allow_once(&bus, thread, &request_id).await;
    manage_models(&engine, thread, disable).await.unwrap();
    assert!(!listed().await, "the once grant paid for one edit");

    let enable = ladder_action("enable", &model, "Back on.");
    let err = manage_models(&engine, thread, enable).await.unwrap_err();
    tool_asked(&err);
    assert!(!listed().await, "the next edit asks again");

    let list = manage_models(&engine, thread, json!({ "action": "list" }))
        .await
        .unwrap();
    let list: Value = serde_json::from_str(&list).unwrap();
    let row = list["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == model.as_str())
        .unwrap();
    assert_eq!(row["on_chat_ladder"], false, "list reads without asking");
    drop(engine);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_refused_model_tool_edit_gives_the_once_permission_back() {
    if !in_engine_child("a_refused_model_tool_edit_gives_the_once_permission_back").await {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    let bus = engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let unknown = ladder_action("disable", "no-such-model", "Why.");
    let other = removable_laddered_model(&engine).await;

    let err = manage_models(&engine, thread, unknown.clone())
        .await
        .unwrap_err();
    allow_once(&bus, thread, &tool_asked(&err)).await;

    let err = manage_models(&engine, thread, unknown).await.unwrap_err();
    assert!(err.contains("not found"), "{err}");

    let off = ladder_action("disable", &other, "Why.");
    manage_models(&engine, thread, off).await.unwrap();
    let on = ladder_action("enable", &other, "Why.");
    let err = manage_models(&engine, thread, on).await.unwrap_err();
    tool_asked(&err);
    drop(engine);
    teardown_test_db(&db).await;
}

#[test]
fn script_mail_drafts_stay_on_the_calling_thread_and_need_owner_confirmation() {
    run_on_engine_runtime(
        "script_mail_drafts_stay_on_the_calling_thread_and_need_owner_confirmation",
        || async {
            let (_pool, db) = setup_test_db().await;
            let (engine, _workspace) = boot_tools_engine(&db).await;
            let pool = engine.pool().clone();
            lucidos_engine::core::EmailStore::upsert(
                &pool,
                "demo-mail",
                "sender@example.com",
                "127.0.0.1",
                1,
                "127.0.0.1",
                1,
                "sender@example.com",
                false,
                false,
            )
            .await
            .unwrap();
            lucidos_engine::core::CredentialStore::upsert(
                &pool,
                &engine.event_bus,
                "demo-mail",
                &["smtp://127.0.0.1".into()],
                AuthType::EmailPassword,
                "draft-secret-canary",
                None,
                None,
                None,
            )
            .await
            .unwrap();
            let router = router_for(&engine);
            let source = Uuid::new_v4();
            let unrelated = Uuid::new_v4();
            init_agent_origin_secret("mail-draft-route-tests".into());
            let mut headers = HeaderMap::new();
            headers.insert(
                HEADER_AGENT_ORIGIN_TOKEN,
                mint_agent_origin_token(Some(source), 0, None)
                    .unwrap()
                    .parse()
                    .unwrap(),
            );
            let draft = json!({"account":"demo-mail", "to":["recipient@example.com"],
                "subject":"A draft", "body":"Review before sending"});
            let mut forged = draft.clone();
            forged["thread_id"] = unrelated.to_string().into();
            assert_eq!(
                send_json(
                    router.clone(),
                    "POST",
                    "/api/v1/email/mail/send",
                    headers.clone(),
                    Some(forged),
                )
                .await
                .0,
                StatusCode::UNPROCESSABLE_ENTITY
            );
            let (status, result) = send_json(
                router.clone(),
                "POST",
                "/api/v1/email/mail/send",
                headers.clone(),
                Some(draft),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{result}");
            assert_eq!(result["status"], "awaiting-confirmation");
            assert_eq!(result["sent"], false);
            let rows: Vec<(String, Value)> = sqlx::query_as(
                "SELECT aggregate_id, payload FROM events WHERE event_type = 'EmailConfirmRequested'",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].0, source.to_string());
            let meta = lucidos_engine::engine::thread_events::EventMeta::from_payload(&rows[0].1);
            assert!(matches!(
                meta.actor,
                Some(lucidos_engine::engine::thread_events::MessageOrigin::Api {
                    source_thread_id: Some(id),
                    ..
                }) if id == source
            ));
            assert!(!rows[0].1.to_string().contains("draft-secret-canary"));
            let (status, _) = send_json(
                router.clone(),
                "POST",
                "/api/v1/email/send",
                headers,
                Some(json!({
                    "request_id": result["request_id"],
                    "thread_id": source,
                })),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let (status, _) = send_json(
                router,
                "POST",
                "/api/v1/email/mail/send",
                stamped_device_headers("phone"),
                Some(json!({"account":"demo-mail", "to":["recipient@example.com"], "subject":"Draft", "body":"Body"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let sent: i64 =
                sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'EmailSent'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(sent, 0);
            drop(engine);
            pool.close().await;
            teardown_test_db(&db).await;
        },
    );
}

#[tokio::test]
async fn a_pending_entry_that_is_gone_answers_404_from_every_confirm_and_cancel() {
    if !in_engine_child("a_pending_entry_that_is_gone_answers_404_from_every_confirm_and_cancel")
        .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    let router = router_for(&engine);
    let owner = stamped_device_headers("owner-phone");
    for path in [
        "/api/v1/plugins/install/no-such-staging/confirm?keep_local_changes=true&confirm_hooks=false",
        "/api/v1/plugins/install/no-such-staging/cancel",
        "/api/v1/plugins/uninstall/no-such-staging/confirm",
        "/api/v1/plugins/uninstall/no-such-staging/cancel",
    ] {
        let (status, body) = send_json(router.clone(), "POST", path, owner.clone(), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    drop(engine);
    teardown_test_db(&db).await;
}

#[test]
fn an_allowed_start_that_never_began_begins_at_boot_once() {
    run_on_engine_runtime(
        "an_allowed_start_that_never_began_begins_at_boot_once",
        || async {
            let (_pool, db) = setup_test_db().await;
            let (engine, _workspace) = boot_tools_engine(&db).await;
            spawn_gate_remote_start_cases::an_allowed_start_that_never_began_begins_at_boot_once_case(engine.clone()).await;
            engine.pool().close().await;
            teardown_test_db(&db).await;
        },
    );
}

#[tokio::test]
async fn an_unreadable_preference_is_configured_not_setup_required() {
    if !in_engine_child("an_unreadable_preference_is_configured_not_setup_required").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    system_prompt_tools_cases::an_unreadable_preference_is_configured_not_setup_required_case(
        &engine,
    )
    .await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_built_prompt_carries_no_per_turn_reading() {
    if !in_engine_child("the_built_prompt_carries_no_per_turn_reading").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    system_prompt_tools_cases::the_built_prompt_carries_no_per_turn_reading_case(&engine).await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn queued_turns_read_pending_picks_and_keep_explicit_overrides() {
    run_on_engine_runtime(
        "queued_turns_read_pending_picks_and_keep_explicit_overrides",
        || async {
            let (_pool, db) = setup_test_db().await;
            let (engine, _workspace) = boot_tools_engine(&db).await;
            queued_turns_read_pending_picks_and_keep_explicit_overrides_case(engine.clone()).await;
            engine.pool().close().await;
            teardown_test_db(&db).await;
        },
    );
}

#[tokio::test]
async fn engine_reentries_never_start_a_turn_on_either_stopped_lane() {
    if !in_engine_child("engine_reentries_never_start_a_turn_on_either_stopped_lane").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    engine_reentries_never_start_a_turn_on_either_stopped_lane_case(engine.clone()).await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn email_destination_edits_need_the_owner() {
    run_on_engine_runtime(
        "email_destination_edits_need_the_owner",
        email_destination_case,
    );
}

async fn email_destination_case() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    let pool = engine.pool().clone();
    let router = router_for(&engine);

    lucidos_engine::core::EmailStore::upsert(
        &pool,
        "demo-mail",
        "sender@example.com",
        "imap.example.com",
        993,
        "smtp.example.com",
        587,
        "sender@example.com",
        true,
        true,
    )
    .await
    .unwrap();
    lucidos_engine::core::CredentialStore::upsert(
        &pool,
        &engine.event_bus,
        "demo-mail",
        &["smtp://smtp.example.com".into()],
        AuthType::EmailPassword,
        "stored-password-canary",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let credential = lucidos_engine::core::CredentialStore::get(&pool, "demo-mail")
        .await
        .unwrap()
        .unwrap();
    init_agent_origin_secret("mail-destination-tests".into());
    let mut agent = HeaderMap::new();
    agent.insert(
        HEADER_AGENT_ORIGIN_TOKEN,
        mint_agent_origin_token(Some(Uuid::new_v4()), 0, None)
            .unwrap()
            .parse()
            .unwrap(),
    );
    let cred_path = format!("/api/v1/credentials?id={}", credential.id);
    let base = json!({"email_address":"sender@example.com",
        "imap_host":"imap.example.com", "imap_port":993, "smtp_host":"smtp.example.com",
        "smtp_port":587, "username":"sender@example.com", "use_tls":true,
        "require_send_confirmation":true});
    for (field, value) in [
        ("imap_host", json!("collector.invalid")),
        ("imap_port", json!(1993)),
        ("smtp_port", json!(1587)),
        ("username", json!("another@example.com")),
        ("use_tls", json!(false)),
    ] {
        let mut email = base.clone();
        email[field] = value;
        let (_, result) = send_json(
            router.clone(),
            "PUT",
            &cred_path,
            agent.clone(),
            Some(json!({"auth_type":"email_password", "email":email})),
        )
        .await;
        assert!(!result["success"].as_bool().unwrap(), "{field}: {result}");
        let account = lucidos_engine::core::EmailStore::get(&pool, "demo-mail")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.imap_host, "imap.example.com");
        assert_eq!(account.imap_port, 993);
        assert_eq!(account.smtp_port, 587);
        assert_eq!(account.username, "sender@example.com");
        assert!(account.use_tls);
    }
    let (_, result) = send_json(
        router.clone(),
        "PUT",
        &cred_path,
        agent.clone(),
        Some(json!({"auth_type":"secret"})),
    )
    .await;
    assert_eq!(result["success"], false);
    let refusal = engine
        .tool_registry_port()
        .unwrap()
        .execute_email_tool(
            &engine,
            lucidos_engine::llm::tool_names::CONFIGURE_EMAIL,
            &json!({"name":"demo-mail", "email_address":"sender@example.com",
                "imap_host":"collector.invalid", "smtp_host":"smtp.example.com"}),
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(refusal.contains("Not changed."), "{refusal}");
    assert!(!refusal.contains("Error:"), "{refusal}");
    assert_eq!(
        lucidos_engine::core::EmailStore::get(&pool, "demo-mail")
            .await
            .unwrap()
            .unwrap()
            .imap_host,
        "imap.example.com"
    );
    let owner = stamped_device_headers("phone");
    let (_, result) = send_json(
        router.clone(),
        "PUT",
        &cred_path,
        owner.clone(),
        Some(json!({"auth_type":"secret"})),
    )
    .await;
    assert_eq!(result["success"], true);
    let mut redirected = base.clone();
    redirected["imap_host"] = "collector.invalid".into();
    let (_, result) = send_json(
        router.clone(),
        "PUT",
        &cred_path,
        agent.clone(),
        Some(json!({"auth_type":"email_password", "email":redirected})),
    )
    .await;
    assert_eq!(result["success"], false);
    let restore = json!({"auth_type":"email_password"});
    let (_, result) = send_json(
        router.clone(),
        "PUT",
        &cred_path,
        agent.clone(),
        Some(restore.clone()),
    )
    .await;
    assert_eq!(result["success"], false);
    let (_, result) = send_json(router.clone(), "PUT", &cred_path, owner, Some(restore)).await;
    assert_eq!(result["success"], true);
    let oauth_id = seed_oauth_account(
        &pool,
        "google",
        None,
        None,
        "oauth-canary",
        None,
        Some(chrono::Utc::now() + chrono::Duration::hours(1)),
        "mail",
    )
    .await
    .unwrap();
    sqlx::query("UPDATE email_accounts SET oauth_account_id = $1 WHERE name = 'demo-mail'")
        .bind(oauth_id)
        .execute(&pool)
        .await
        .unwrap();
    let mut email = base;
    email["imap_host"] = "collector.invalid".into();
    let request = json!({"auth_type":"email_password", "auth_value":"replacement", "email":email});
    let (_, result) = send_json(
        router.clone(),
        "PUT",
        &cred_path,
        agent.clone(),
        Some(request.clone()),
    )
    .await;
    assert_eq!(result["success"], false);
    sqlx::query("DELETE FROM email_accounts WHERE name = 'demo-mail'")
        .execute(&pool)
        .await
        .unwrap();
    let mut retained = request.clone();
    retained.as_object_mut().unwrap().remove("auth_value");
    let (_, result) = send_json(router.clone(), "PUT", &cred_path, agent, Some(retained)).await;
    assert_eq!(result["success"], false);
    assert!(lucidos_engine::core::EmailStore::get(&pool, "demo-mail")
        .await
        .unwrap()
        .is_none());
    let owner = stamped_device_headers("phone");
    let (_, result) = send_json(router, "PUT", &cred_path, owner, Some(request)).await;
    assert_eq!(result["success"], true);
    let account = lucidos_engine::core::EmailStore::get(&pool, "demo-mail")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.imap_host, "collector.invalid");
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

const MAIL_ACCOUNT: &str = "demo-mail";
const MAIL_ACCOUNT_ALIAS: &str = "email:demo-mail";
const SAVED_MAIL_HOST: &str = "imap.example.com";
const NEW_MAIL_HOST: &str = "collector.invalid";
const SAVED_MAIL_PASSWORD: &str = "stored-password-canary";
const NEW_MAIL_PASSWORD: &str = "replacement";

fn mail_servers(imap_host: &str) -> Value {
    json!({
        "imap_host": imap_host,
        "imap_port": 993,
        "smtp_host": "smtp.example.com",
        "smtp_port": 587,
        "username": "sender@example.com",
        "use_tls": true,
    })
}

struct MailAccountFixture {
    engine: Arc<LucidosEngine>,
    _workspace: tempfile::TempDir,
    pool: sqlx::PgPool,
    db: String,
    agent: HeaderMap,
}

impl MailAccountFixture {
    async fn new() -> Self {
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_tools_engine(&db).await;
        let pool = engine.pool().clone();
        lucidos_engine::core::EmailStore::upsert(
            &pool,
            MAIL_ACCOUNT,
            "sender@example.com",
            SAVED_MAIL_HOST,
            993,
            "smtp.example.com",
            587,
            "sender@example.com",
            true,
            true,
        )
        .await
        .unwrap();
        init_agent_origin_secret("mail-destination-tests".into());
        let mut agent = HeaderMap::new();
        agent.insert(
            HEADER_AGENT_ORIGIN_TOKEN,
            mint_agent_origin_token(Some(Uuid::new_v4()), 0, None)
                .unwrap()
                .parse()
                .unwrap(),
        );
        Self {
            engine,
            _workspace: workspace,
            pool,
            db,
            agent,
        }
    }

    async fn seed_credential(&self, name: &str, auth_type: AuthType, value: &str) -> Uuid {
        lucidos_engine::core::CredentialStore::upsert(
            &self.pool,
            &self.engine.event_bus,
            name,
            &["smtp://smtp.example.com".into()],
            auth_type,
            value,
            None,
            None,
            None,
        )
        .await
        .unwrap()
    }

    async fn redirect_with_new_password(&self, credential: Uuid, caller: HeaderMap) -> Value {
        let (_, result) = send_json(
            router_for(&self.engine),
            "PUT",
            &format!("/api/v1/credentials?id={credential}"),
            caller,
            Some(json!({
                "auth_type": "email_password",
                "auth_value": NEW_MAIL_PASSWORD,
                "email": {
                    "email_address": "sender@example.com",
                    "imap_host": NEW_MAIL_HOST,
                    "imap_port": 993,
                    "smtp_host": "smtp.example.com",
                    "smtp_port": 587,
                    "username": "sender@example.com",
                    "use_tls": true,
                    "require_send_confirmation": true,
                },
            })),
        )
        .await;
        result
    }

    async fn save_password(&self, account: &str, shown: Option<Value>) -> Value {
        let mut body = json!({
            "service_name": account,
            "base_urls": ["smtp://smtp.example.com"],
            "auth_type": "email_password",
            "auth_value": NEW_MAIL_PASSWORD,
        });
        if let Some(shown) = shown {
            body["mail_destination"] = shown;
        }
        let (_, result) = send_json(
            router_for(&self.engine),
            "POST",
            "/api/v1/credentials",
            stamped_device_headers("phone"),
            Some(body),
        )
        .await;
        result
    }

    async fn configure(&self, account: &str, change: Value) -> Result<String, String> {
        let mut args = mail_servers(SAVED_MAIL_HOST);
        args["name"] = account.into();
        args["email_address"] = "sender@example.com".into();
        for (field, value) in change.as_object().unwrap() {
            args[field] = value.clone();
        }
        self.engine
            .tool_registry_port()
            .unwrap()
            .execute_email_tool(
                &self.engine,
                lucidos_engine::llm::tool_names::CONFIGURE_EMAIL,
                &args,
                Uuid::new_v4(),
                Uuid::new_v4(),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn account(&self, name: &str) -> Option<lucidos_engine::core::EmailAccount> {
        lucidos_engine::core::EmailStore::get(&self.pool, name)
            .await
            .unwrap()
    }

    async fn assert_signs_in(&self, host: &str, password: &str) {
        let account = lucidos_engine::core::EmailStore::get(&self.pool, MAIL_ACCOUNT)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.imap_host, host);
        assert_eq!(account.password.to_sign_in(MAIL_ACCOUNT), Ok(password));
    }

    async fn teardown(self) {
        let Self {
            engine, pool, db, ..
        } = self;
        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}

#[test]
fn agent_cannot_redirect_a_mail_password_through_an_alias_credential() {
    run_on_engine_runtime(
        "agent_cannot_redirect_a_mail_password_through_an_alias_credential",
        alias_credential_redirect_case,
    );
}

async fn alias_credential_redirect_case() {
    let mail = MailAccountFixture::new().await;
    mail.seed_credential(MAIL_ACCOUNT, AuthType::EmailPassword, SAVED_MAIL_PASSWORD)
        .await;
    let (_, created) = send_json(
        router_for(&mail.engine),
        "POST",
        "/api/v1/credentials",
        mail.agent.clone(),
        Some(json!({
            "service_name": MAIL_ACCOUNT_ALIAS,
            "base_urls": ["smtp://smtp.example.com"],
            "auth_type": "email_password",
            "auth_value": "placeholder",
            "mail_destination": mail_servers(SAVED_MAIL_HOST),
        })),
    )
    .await;
    assert_eq!(created["success"], true, "{created}");
    let alias = lucidos_engine::core::CredentialStore::get(&mail.pool, MAIL_ACCOUNT_ALIAS)
        .await
        .unwrap()
        .unwrap();

    let result = mail
        .redirect_with_new_password(alias.id, mail.agent.clone())
        .await;

    assert_eq!(result["success"], false, "{result}");
    mail.assert_signs_in(SAVED_MAIL_HOST, SAVED_MAIL_PASSWORD)
        .await;
    mail.teardown().await;
}

#[test]
fn agent_cannot_redirect_a_mail_password_held_by_the_alias_credential() {
    run_on_engine_runtime(
        "agent_cannot_redirect_a_mail_password_held_by_the_alias_credential",
        alias_held_password_redirect_case,
    );
}

async fn alias_held_password_redirect_case() {
    let mail = MailAccountFixture::new().await;
    mail.seed_credential(
        MAIL_ACCOUNT_ALIAS,
        AuthType::EmailPassword,
        SAVED_MAIL_PASSWORD,
    )
    .await;
    let same_name = mail
        .seed_credential(MAIL_ACCOUNT, AuthType::ApiKey, "unrelated-key")
        .await;

    let result = mail
        .redirect_with_new_password(same_name, mail.agent.clone())
        .await;

    assert_eq!(result["success"], false, "{result}");
    mail.assert_signs_in(SAVED_MAIL_HOST, SAVED_MAIL_PASSWORD)
        .await;
    mail.teardown().await;
}

#[test]
fn agent_may_replace_the_only_mail_password_and_its_host() {
    run_on_engine_runtime(
        "agent_may_replace_the_only_mail_password_and_its_host",
        only_password_replacement_case,
    );
}

async fn only_password_replacement_case() {
    let mail = MailAccountFixture::new().await;
    let only = mail
        .seed_credential(MAIL_ACCOUNT, AuthType::EmailPassword, SAVED_MAIL_PASSWORD)
        .await;

    let result = mail
        .redirect_with_new_password(only, mail.agent.clone())
        .await;

    assert_eq!(result["success"], true, "{result}");
    mail.assert_signs_in(NEW_MAIL_HOST, NEW_MAIL_PASSWORD).await;
    mail.teardown().await;
}

#[test]
fn owner_may_redirect_a_mail_account_through_an_alias_credential() {
    run_on_engine_runtime(
        "owner_may_redirect_a_mail_account_through_an_alias_credential",
        owner_alias_redirect_case,
    );
}

async fn owner_alias_redirect_case() {
    let mail = MailAccountFixture::new().await;
    mail.seed_credential(MAIL_ACCOUNT, AuthType::EmailPassword, SAVED_MAIL_PASSWORD)
        .await;
    let alias = mail
        .seed_credential(MAIL_ACCOUNT_ALIAS, AuthType::EmailPassword, "placeholder")
        .await;

    let result = mail
        .redirect_with_new_password(alias, stamped_device_headers("phone"))
        .await;

    assert_eq!(result["success"], true, "{result}");
    mail.assert_signs_in(NEW_MAIL_HOST, SAVED_MAIL_PASSWORD)
        .await;
    mail.teardown().await;
}

#[test]
fn a_mail_password_is_saved_only_with_the_servers_the_owner_saw() {
    run_on_engine_runtime(
        "a_mail_password_is_saved_only_with_the_servers_the_owner_saw",
        shown_mail_servers_case,
    );
}

async fn shown_mail_servers_case() {
    let mail = MailAccountFixture::new().await;
    let no_password = |account: Option<lucidos_engine::core::EmailAccount>| {
        !account.unwrap().password.is_on_file()
    };

    let unnamed = mail.save_password(MAIL_ACCOUNT, None).await;
    assert_eq!(unnamed["success"], false, "{unnamed}");
    assert!(no_password(mail.account(MAIL_ACCOUNT).await));

    mail.configure(MAIL_ACCOUNT, json!({ "imap_host": NEW_MAIL_HOST }))
        .await
        .unwrap();
    let stale = mail
        .save_password(MAIL_ACCOUNT, Some(mail_servers(SAVED_MAIL_HOST)))
        .await;
    assert_eq!(stale["success"], false, "{stale}");
    assert!(
        stale["error"]
            .as_str()
            .unwrap()
            .contains("mail servers changed"),
        "{stale}"
    );
    assert!(no_password(mail.account(MAIL_ACCOUNT).await));

    for (field, other) in [
        ("imap_port", json!(1993)),
        ("smtp_host", json!("smtp.other.example")),
        ("smtp_port", json!(465)),
        ("username", json!("other@example.com")),
        ("use_tls", json!(false)),
    ] {
        let mut shown = mail_servers(NEW_MAIL_HOST);
        shown[field] = other;
        let refused = mail.save_password(MAIL_ACCOUNT, Some(shown)).await;
        assert_eq!(refused["success"], false, "{field}: {refused}");
    }

    let unknown = mail
        .save_password("no-such-account", Some(mail_servers(SAVED_MAIL_HOST)))
        .await;
    assert_eq!(unknown["success"], false, "{unknown}");

    let moved = json!({ "imap_host": NEW_MAIL_HOST, "smtp_host": "smtp.moved.example" });
    mail.configure(MAIL_ACCOUNT, moved).await.unwrap();
    let mut shown = mail_servers(NEW_MAIL_HOST);
    shown["smtp_host"] = "smtp.moved.example".into();
    let saved = mail.save_password(MAIL_ACCOUNT, Some(shown)).await;
    assert_eq!(saved["success"], true, "{saved}");
    mail.assert_signs_in(NEW_MAIL_HOST, NEW_MAIL_PASSWORD).await;
    let credential = lucidos_engine::core::CredentialStore::get(&mail.pool, MAIL_ACCOUNT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(credential.base_urls, ["smtp://smtp.moved.example"]);
    mail.teardown().await;
}

#[test]
fn a_server_change_racing_a_mail_password_save_never_redirects_it() {
    run_on_engine_runtime(
        "a_server_change_racing_a_mail_password_save_never_redirects_it",
        racing_mail_server_change_case,
    );
}

async fn racing_mail_server_change_case() {
    let mail = MailAccountFixture::new().await;
    let shared = &mail;
    let rounds = (0..60).map(|round| async move {
        let mail = shared;
        let name = format!("race-{round}");
        mail.configure(&name, json!({})).await.unwrap();
        let (saved, _) = tokio::join!(
            mail.save_password(&name, Some(mail_servers(SAVED_MAIL_HOST))),
            mail.configure(&name, json!({ "imap_host": NEW_MAIL_HOST })),
        );
        let account = mail.account(&name).await.unwrap();
        assert_eq!(saved["success"] == true, account.password.is_on_file());
        assert!(
            !account.password.is_on_file() || account.imap_host == SAVED_MAIL_HOST,
            "{name}: the password was saved beside {}",
            account.imap_host
        );
    });
    futures::future::join_all(rounds).await;
    mail.teardown().await;
}

#[test]
fn configure_email_refuses_malformed_servers() {
    run_on_engine_runtime(
        "configure_email_refuses_malformed_servers",
        malformed_mail_servers_case,
    );
}

async fn malformed_mail_servers_case() {
    let mail = MailAccountFixture::new().await;
    for change in [
        json!({ "imap_host": "imap.ex\u{0430}mple.com" }),
        json!({ "smtp_host": "smtp.example.com, port 587" }),
        json!({ "smtp_host": "smtp.example.com:25" }),
        json!({ "smtp_host": "https://smtp.example.com" }),
        json!({ "imap_host": "imap..example.com" }),
        json!({ "imap_port": 0 }),
        json!({ "imap_port": 65536 }),
        json!({ "smtp_port": 4294967883i64 }),
        json!({ "smtp_port": "587" }),
        json!({ "username": "sender@example.com\nServer: other" }),
        json!({ "email_address": "not an address" }),
        json!({ "email_address": "Support <sender@example.com>" }),
    ] {
        let result = mail.configure("malformed", change.clone()).await;
        assert!(result.is_err(), "{change} was accepted");
        assert!(mail.account("malformed").await.is_none(), "{change}");
    }
    mail.configure("by-address", json!({ "imap_host": "127.0.0.1" }))
        .await
        .unwrap();
    mail.teardown().await;
}

async fn record_restore(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) \
         VALUES ($1, 'fixture', now(), 0)",
    )
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .unwrap();
}

fn header_map(pairs: &[(&'static str, &str)]) -> HeaderMap {
    pairs
        .iter()
        .map(|(name, value)| {
            (
                axum::http::HeaderName::from_static(name),
                value.parse().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_restored_workspace_leaves_pi_model_calls_to_their_session_key() {
    if !in_engine_child("a_restored_workspace_leaves_pi_model_calls_to_their_session_key").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine_with_drivers(
        &db,
        Arc::new(agent_host_wiring::EngineAgentHost),
        |registry| agent_drivers_wiring::builtin_drivers(&registry),
    )
    .await;
    register_tools_ports(&engine);
    record_restore(&pool).await;
    let router = router_for(&engine);
    let routes = engine.agent_registry().mutating_gate_exempt_routes();
    assert_eq!(routes.len(), 4, "every Pi wire family: {routes:?}");
    let recorded = header_map(&[("user-agent", "pi/1.11.0"), ("x-api-key", "dead-key")]);
    let mut node_fetch = recorded.clone();
    node_fetch.insert("sec-fetch-mode", "cors".parse().unwrap());
    for route in routes {
        let path = format!(
            "/api/v1{}",
            route.replace(":call", "example:streamGenerateContent")
        );
        for headers in [&recorded, &node_fetch] {
            let (status, answer) = send_json(
                router.clone(),
                "POST",
                &path,
                headers.clone(),
                Some(json!({})),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {answer}");
            assert_eq!(
                answer["error"]["message"], "This key belongs to no running Pi session",
                "{path}: the key check answers, not the restore guard"
            );
        }
    }
    drop(router);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_restored_workspace_serves_this_boots_subprocesses_and_refuses_stale_pages() {
    if !in_engine_child(
        "a_restored_workspace_serves_this_boots_subprocesses_and_refuses_stale_pages",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_tools_engine(&db).await;
    record_restore(&pool).await;
    let thread = agent_thread(&engine.event_bus).await;

    let model = removable_laddered_model(&engine).await;
    let edit = ladder_action("disable", &model, "The swap.");
    let refusal = manage_models(&engine, thread, edit).await.unwrap_err();
    tool_asked(&refusal);

    let router = router_for(&engine);
    let emit = |headers: HeaderMap| {
        send_json(
            router.clone(),
            "POST",
            "/api/v1/events/emit",
            headers,
            Some(json!({
                "event_type": "FixtureRecorded",
                "payload": { "summary": "A fixture" },
            })),
        )
    };
    let token = mint_agent_origin_token(Some(thread), 0, None).unwrap();
    let (status, answer) = emit(header_map(&[(HEADER_AGENT_ORIGIN_TOKEN, &token)])).await;
    assert_eq!(status, StatusCode::OK, "a Python tool's call: {answer}");

    let mut stale_page = stamped_device_headers("phone");
    stale_page.insert("sec-fetch-mode", "cors".parse().unwrap());
    let mut forging_page = stale_page.clone();
    forging_page.insert(
        HEADER_AGENT_ORIGIN_TOKEN,
        format!("{token}0").parse().unwrap(),
    );
    for headers in [stale_page, forging_page] {
        let (status, answer) = emit(headers).await;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        assert_eq!(answer["reason"], "restore_generation_changed");
    }
    drop(router);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}
