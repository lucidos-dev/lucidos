//! Cross-crate integration tests for `lucidos-chat` (Wave D Unit 3).
//!
//! Holds tests that assert contracts spanning `lucidos-chat` and peer crates
//! (`lucidos-api` / `agentic_loop` / `agent_session` / `agent_recovery` / `coding_agent`).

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

use axum::body::Body;
use axum::http::Request;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tower::ServiceExt as _;
use uuid::Uuid;

use lucidos_agent_loop::test_support::{
    build_tool_result_blocks, coding_agent_turn_open, emit_tool_called_for_test,
    sub_thread_route_overrides, switch_was_user_initiated, ToolOutput,
};
use lucidos_api::api::gateway_stamp::test_support::stamped_device_headers;
use lucidos_api::test_support::permission_requests_cases;
use lucidos_chat::test_support::{
    arm_followup_redirect, chat_turn_open, resolve_route_overrides, switch_resume_candidates,
};
use lucidos_engine::core::prefs;
use lucidos_engine::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use lucidos_engine::core::{ModelDefaults, ResolvedModelSelection};
use lucidos_engine::engine::context_curation::context_mode::{event_address, sweep_expired_pairs};
use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::ports::agent_session::mark_turn_boundary;
use lucidos_engine::engine::ports::chat::ProcessMessageRequest;
use lucidos_engine::engine::thread_events::{
    emit_response_aborted, AbortCause, ActorMode, EventChannel, EventMeta, MessageOrigin,
    ThreadEvent, ToolResultOutcome,
};
use lucidos_engine::engine::thread_hold::thread_hold;
use lucidos_engine::engine::thread_lifecycle::ThreadStatus;
use lucidos_engine::engine::types::{AgentSession, ChatImage, FollowUpUrgency};
use lucidos_engine::engine::{InjectedPrompt, InjectedPromptKind, LucidosEngine, SweepSchedule};
use lucidos_engine::llm::{ContentBlock, Message, MessageContent, ModelRegistry, ProviderKind};
use lucidos_engine::runtime::{AgentRegistry, CodingAgent};
use lucidos_engine::test_support::{
    boot_mock_engine_with_host, in_engine_child, message_received, run_on_engine_runtime,
    seed_coding_thread, seed_preference, seed_thread_event, teardown_test_db,
};
use lucidos_event_wait::EventWaitServiceImpl;

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}

fn register_chat_ports(engine: &Arc<LucidosEngine>) {
    api_threads_wiring::install_test_support();
    lucidos_engine_boot::register(engine);
    guard_wiring::register(engine);
    tools_wiring::register(engine);
    chat_wiring::register(engine);
    agent_session_wiring::register(engine);
    agent_loop_wiring::register(engine);
}

async fn boot_chat_engine(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
    let (engine, workspace) =
        boot_mock_engine_with_host(db, Arc::new(agent_host_wiring::EngineAgentHost)).await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    register_chat_ports(&engine);
    (engine, workspace)
}

fn human_orphan(text: &str, message_id: Uuid) -> InjectedPrompt {
    InjectedPrompt {
        text: text.into(),
        event_id: Some(message_id),
        mode: ActorMode::Human,
        spawning_event_id: None,
        images: None,
        origin: None,
        kind: InjectedPromptKind::UserText,
    }
}

async fn count_thread_events(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE aggregate_id = $1 AND event_type = $2")
        .bind(thread_id.to_string())
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn a_results_message_built_by_the_real_builder_leaves_nothing_behind() {
    let handle = Uuid::new_v4();
    let address = event_address(handle);
    let outputs = [ToolOutput {
        tool_use_id: "call-a".to_string(),
        text: "the screen".to_string(),
        outcome: ToolResultOutcome::Success,
        summary: None,
        event_id: Some(handle),
        answer_images: vec![ChatImage {
            base64: "AAAA".to_string(),
            mime_type: "image/png".to_string(),
        }],
        source: Default::default(),
    }];
    let request = Message {
        role: "user".to_string(),
        content: MessageContent::Text("Check that.".to_string()),
    };
    let assistant = Message {
        role: "assistant".to_string(),
        content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
            id: "call-a".to_string(),
            name: "read_file".to_string(),
            input: serde_json::json!({}),
            thought_signature: None,
        }]),
    };
    let user_results = Message {
        role: "user".to_string(),
        content: MessageContent::Blocks(build_tool_result_blocks(&outputs, "Results above.")),
    };
    let mut messages = vec![request, assistant, user_results];
    let seen: HashMap<String, usize> = [(address.clone(), 1)].into_iter().collect();
    let schedule = SweepSchedule::default();
    let sweep_round = schedule.sweep_every_rounds;

    let sweep = sweep_expired_pairs(&mut messages, &seen, sweep_round, schedule);

    assert_eq!(sweep.removed, vec![address]);
    assert_eq!(
        messages.len(),
        1,
        "every block the builder wrote was hollowed"
    );
}

fn sel(
    model: Option<&str>,
    reasoning_effort: Option<&str>,
    provider: Option<&str>,
) -> ResolvedModelSelection {
    ResolvedModelSelection {
        model: model.map(str::to_string),
        reasoning_effort: reasoning_effort.map(str::to_string),
        provider: provider.map(str::to_string),
    }
}

fn registry_with(model: &str, provider: ProviderKind) -> ModelRegistry {
    let mut map = HashMap::new();
    map.insert(
        model.to_string(),
        lucidos_engine::llm::model_registry::ModelRouting::single(provider, model),
    );
    Arc::new(RwLock::new(map))
}

async fn sub_thread_route(
    pool: &sqlx::PgPool,
    registry: &ModelRegistry,
    args: serde_json::Value,
    caller: ResolvedModelSelection,
) -> ResolvedModelSelection {
    let overrides = sub_thread_route_overrides(&args, &caller).expect("valid pins");
    resolve_route_overrides(
        pool,
        ModelDefaults {
            registry,
            fallback_model: "claude-sonnet-5",
        },
        |_| true,
        None,
        None,
        None,
        overrides,
    )
    .await
}

#[tokio::test]
async fn an_unpinned_child_runs_on_its_callers_route_not_the_chat_model() {
    let (pool, db_name) = setup_test_db().await;
    seed_preference(&pool, prefs::CHAT_MODEL.key(), "account-model")
        .await
        .unwrap();
    let efforts = serde_json::json!({ "account-model": "high" }).to_string();
    seed_preference(&pool, prefs::CHAT_REASONING_EFFORTS.key(), &efforts)
        .await
        .unwrap();
    let registry = registry_with("claude-sonnet-5", ProviderKind::Anthropic);

    let resolved = sub_thread_route(
        &pool,
        &registry,
        serde_json::json!({ "prompt": "p" }),
        sel(Some("claude-sonnet-5"), Some("low"), Some("anthropic")),
    )
    .await;

    assert_eq!(
        resolved,
        sel(Some("claude-sonnet-5"), Some("low"), Some("anthropic"))
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_childs_pinned_effort_is_clamped_to_the_inherited_route() {
    let (pool, db_name) = setup_test_db().await;
    let registry = registry_with("muse-glimmer:30b-mlx", ProviderKind::Local);

    let resolved = sub_thread_route(
        &pool,
        &registry,
        serde_json::json!({ "prompt": "p", "reasoning_effort": "xhigh" }),
        sel(Some("muse-glimmer:30b-mlx"), Some("low"), None),
    )
    .await;

    assert_eq!(resolved.model.as_deref(), Some("muse-glimmer:30b-mlx"));
    assert_eq!(
        resolved.reasoning_effort.as_deref(),
        Some("high"),
        "a local model cannot run xhigh, so the child must not stamp it"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn a_redirect_armed_inside_the_result_arm_does_not_outlive_its_turn() {
    let thread_id = Uuid::new_v4();
    let (mut session, _msg_rx) = AgentSession::for_test();
    session.is_waiting = false;
    session.process_exited = false;
    session.coding_agent = CodingAgent::Codex;
    session.can_steer = false;
    let mut sessions = HashMap::from([(thread_id, session)]);
    let origin = Some(MessageOrigin::Device {
        device_id: "d-1".into(),
    });

    assert!(arm_followup_redirect(
        &AgentRegistry::test_builtin(),
        &mut sessions,
        thread_id,
        true,
        false,
        &origin,
    )
    .is_some());

    let s = sessions.get_mut(&thread_id).unwrap();
    mark_turn_boundary(s);
    assert!(
        std::mem::take(&mut s.redirect_followup_pending),
        "the follow-up promise survives to the idle decision, which keeps the subprocess"
    );
    assert!(
        s.redirect_cause.is_none(),
        "the next real Stop would render as superseded"
    );
    assert_eq!(
        s.cancel_actor, None,
        "the next Stop would inherit this device"
    );
    assert!(
        futures::FutureExt::now_or_never(s.interrupt.notified()).is_none(),
        "the stored permit would interrupt the follow-up's own turn"
    );
}

#[tokio::test]
async fn restored_switch_aborts_never_resume_but_new_switches_do() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let device_actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };

    async fn seed_turn(bus: &EventBus, thread_id: Uuid) {
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "do the thing".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: ActorMode::Human,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
    }

    let old = Uuid::new_v4();
    seed_turn(&bus, old).await;
    emit_response_aborted(
        &bus,
        old,
        AbortCause::EngineShutdown,
        "interrupted".into(),
        vec![],
        None,
        None,
        EventMeta {
            actor: Some(device_actor.clone()),
            ..EventMeta::NONE
        },
        "chat_integration",
    )
    .await;
    sqlx::query(
        "INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) \
         SELECT $1, 'snapshot', now(), MAX(sequence) FROM events",
    )
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    for _ in 0..2 {
        assert!(!switch_resume_candidates(&pool).await.contains(&old));
        assert!(!switch_was_user_initiated(&pool, old).await);
    }

    let fresh = Uuid::new_v4();
    seed_turn(&bus, fresh).await;
    emit_response_aborted(
        &bus,
        fresh,
        AbortCause::EngineShutdown,
        "interrupted".into(),
        vec![],
        None,
        None,
        EventMeta {
            actor: Some(device_actor),
            ..EventMeta::NONE
        },
        "chat_integration",
    )
    .await;
    assert!(switch_resume_candidates(&pool).await.contains(&fresh));
    assert!(switch_was_user_initiated(&pool, fresh).await);

    sqlx::query("ALTER TABLE snapshot_restore_boundary RENAME TO hidden_restore_boundary")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!switch_resume_candidates(&pool).await.contains(&fresh));
    assert!(!switch_was_user_initiated(&pool, fresh).await);
    sqlx::query("ALTER TABLE hidden_restore_boundary RENAME TO snapshot_restore_boundary")
        .execute(&pool)
        .await
        .unwrap();

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn the_chat_and_coding_agent_rungs_agree_on_open_turn_statuses() {
    for status in ThreadStatus::ALL {
        assert_eq!(
            chat_turn_open(status),
            coding_agent_turn_open(status),
            "{status:?}"
        );
    }
}

#[test]
fn a_coding_agent_threads_orphan_reaches_its_coding_agent() {
    run_on_engine_runtime(
        "a_coding_agent_threads_orphan_reaches_its_coding_agent",
        coding_agent_orphan_case,
    );
}

async fn coding_agent_orphan_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_chat_engine(&db).await;
    let thread_id = seed_coding_thread(&engine.event_bus, None).await;
    let message_id = engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: message_received("carry on"),
            meta: EventMeta {
                channel: Some(EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id;
    let second_id = engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: message_received("then check"),
            meta: EventMeta {
                channel: Some(EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id;
    let (session, mut msg_rx) = AgentSession::for_test();
    engine
        .agent_sessions
        .lock()
        .await
        .insert(thread_id, session);

    lucidos_api_threads::process_orphan_chain(
        engine.clone(),
        thread_id,
        vec![
            human_orphan("carry on", message_id),
            human_orphan("then check", second_id),
        ],
    )
    .await;

    let input = msg_rx
        .try_recv()
        .expect("the coding agent's session receives the follow-up");
    assert_eq!(input.origin_event_id, Some(message_id));
    assert!(
        input.kind.writes_prompt_sent(),
        "the run names the message in a CodingAgentPromptSent, got {:?}",
        input.kind
    );
    let second = msg_rx
        .try_recv()
        .expect("the rest of the batch queues in the same run");
    assert_eq!(second.text, "then check");
    assert_eq!(second.origin_event_id, Some(second_id));
    assert!(second.kind.writes_prompt_sent());
    assert!(msg_rx.try_recv().is_err(), "each input queues once");
    let sessions = engine.agent_sessions.lock().await;
    let session = sessions.get(&thread_id).unwrap();
    assert!(session.unforwarded_inputs.contains(&message_id));
    assert!(session.unforwarded_inputs.contains(&second_id));
    drop(sessions);
    for chat_event in [
        "ResponseGenerated",
        "ResponseFailed",
        "ContextCaptured",
        "PromptInjected",
    ] {
        assert_eq!(
            count_thread_events(&pool, thread_id, chat_event).await,
            0,
            "no Lucidos Agent turn runs on a coding-agent thread: found {chat_event}"
        );
    }
    teardown_test_db(&db).await;
}

#[test]
fn a_caller_without_a_lane_reaches_the_threads_coding_agent() {
    run_on_engine_runtime(
        "a_caller_without_a_lane_reaches_the_threads_coding_agent",
        caller_without_a_lane_case,
    );
}

async fn caller_without_a_lane_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_chat_engine(&db).await;
    let thread_id = seed_coding_thread(&engine.event_bus, None).await;
    let (session, mut msg_rx) = AgentSession::for_test();
    engine
        .agent_sessions
        .lock()
        .await
        .insert(thread_id, session);

    engine
        .chat_port()
        .expect("ChatPort registered")
        .process_message_with_steps(
            &engine,
            ProcessMessageRequest {
                user_message: "carry on",
                model_override: None,
                app_context: None,
                file_context: None,
                reasoning_effort: None,
                provider_override: None,
                images: None,
                device_id: None,
                use_coding_agent: None,
                event_id: None,
                thread_id: Some(thread_id),
                conflict_change_id: None,
                repo_id: None,
                url_context: None,
                parent_thread_id: None,
                spawning_event_id: None,
                wake_mode: None,
                mode: ActorMode::Human,
                cc_model: None,
                coding_agent: None,
                pre_emitted_origin: None,
                title: None,
                origin: None,
                voice_session_id: None,
                urgency: FollowUpUrgency::Normal,
                input_turn: None,
                hook_args: None,
            },
        )
        .await
        .unwrap();

    let input = msg_rx
        .try_recv()
        .expect("the coding agent's session receives the message");
    assert_eq!(input.text, "carry on");
    for chat_event in ["ResponseGenerated", "ResponseFailed", "ContextCaptured"] {
        assert_eq!(
            count_thread_events(&pool, thread_id, chat_event).await,
            0,
            "no Lucidos Agent turn runs on a coding-agent thread: found {chat_event}"
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn thread_archive_honors_the_authority_reported_by_permission_requests() {
    if !in_engine_child("thread_archive_honors_the_authority_reported_by_permission_requests").await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_chat_engine(&db).await;
    permission_requests_cases::run_thread_archive_honors_permission_requests(
        engine.clone(),
        &pool,
        workspace.path().to_owned(),
    )
    .await;
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[derive(Clone, Copy, Debug)]
enum HoldCaller {
    Agent(Option<Uuid>),
    Owner,
}

#[tokio::test]
async fn hold_reach_and_resume_authority_through_the_router() {
    if !in_engine_child("hold_reach_and_resume_authority_through_the_router").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_chat_engine(&db).await;
    let bus = &engine.event_bus;
    let home = lucidos_engine::engine::home_thread::ensure_home_thread(bus, &pool)
        .await
        .unwrap();
    let unrelated = seed_coding_thread(bus, None).await;
    let target = seed_coding_thread(bus, None).await;
    let child = seed_coding_thread(bus, Some(unrelated)).await;
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    let app = lucidos_api::api::create_router(
        engine.clone(),
        pool.clone(),
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        engine.workspace_path().to_path_buf(),
        scheduler,
        chrono::Utc::now(),
        Arc::new(lucidos_event_hooks::WorkspaceHooks),
    );
    init_agent_origin_secret("thread-hold-test-secret".into());
    let call = |caller: HoldCaller, thread: Uuid, method: &'static str| {
        let app = app.clone();
        async move {
            let mut request = Request::builder()
                .method(method)
                .uri(format!("/api/v1/threads/{thread}/hold"))
                .header("content-type", "application/json");
            match caller {
                HoldCaller::Agent(source) => {
                    request = request.header(
                        HEADER_AGENT_ORIGIN_TOKEN,
                        mint_agent_origin_token(source, 0, None).unwrap(),
                    );
                }
                HoldCaller::Owner => {
                    for (name, value) in &stamped_device_headers("test-device") {
                        request = request.header(name, value);
                    }
                }
            }
            let response = app
                .oneshot(
                    request
                        .body(Body::from(r#"{"reason":"checkpoint"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            response.status().as_u16()
        }
    };
    for (caller, thread, expected) in [
        (HoldCaller::Agent(Some(unrelated)), target, 403),
        (HoldCaller::Agent(None), target, 403),
        (HoldCaller::Agent(Some(home)), target, 200),
        (HoldCaller::Agent(Some(unrelated)), unrelated, 200),
    ] {
        assert_eq!(call(caller, thread, "POST").await, expected, "{caller:?}");
    }
    let reached = thread_hold(&pool, child).await.unwrap().expect("reached");
    assert_eq!(reached.root_thread_id, unrelated);

    for caller in [
        HoldCaller::Agent(Some(home)),
        HoldCaller::Agent(Some(unrelated)),
        HoldCaller::Agent(Some(target)),
    ] {
        assert_eq!(call(caller, target, "DELETE").await, 403, "{caller:?}");
    }
    let mut owner_message = message_received("resume when ready");
    if let ThreadEvent::MessageReceived { origin, .. } = &mut owner_message {
        *origin = Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        });
    }
    seed_thread_event(bus, target, owner_message).await;
    assert_eq!(
        call(HoldCaller::Agent(Some(target)), target, "DELETE").await,
        200,
        "the thread's own agent resumes inside the owner's turn"
    );
    assert!(thread_hold(&pool, target).await.unwrap().is_none());

    assert_eq!(
        call(HoldCaller::Owner, child, "DELETE").await,
        400,
        "a reached sub-thread resumes from its root"
    );
    assert_eq!(call(HoldCaller::Owner, unrelated, "DELETE").await, 200);
    assert!(thread_hold(&pool, unrelated).await.unwrap().is_none());
    assert!(
        thread_hold(&pool, child).await.unwrap().is_none(),
        "Resume lifts the sub-thread its Hold reached"
    );
    drop(app);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_tool_called_row_never_carries_a_hardcoded_postgres_password() {
    if !in_engine_child("a_tool_called_row_never_carries_a_hardcoded_postgres_password").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_chat_engine(&db).await;
    let thread_id = Uuid::new_v4();
    let retired = "fixture-retired-opaque-access";
    let call = lucidos_engine::llm::provider::ToolCall {
        id: "call-1".to_string(),
        name: lucidos_engine::llm::tool_names::RUN_BASH.to_string(),
        arguments: serde_json::json!({
            "command": format!("echo {retired}; psql postgres://lucidos:hunter2@localhost:5432/lucidos -c 'select 1'")
        }),
        thought_signature: None,
    };

    let event_id = emit_tool_called_for_test(
        &engine,
        thread_id,
        &EventMeta::NONE,
        &call,
        1,
        5,
        &[retired.into()],
    )
    .await
    .expect("the ToolCalled row persists");

    let (description, args): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT payload->>'description', payload->>'args' FROM events WHERE id = $1",
    )
    .bind(event_id)
    .fetch_one(&pool)
    .await
    .expect("query");
    let (description, args) = (description.unwrap_or_default(), args.unwrap());
    assert!(args.contains("echo [REDACTED]"));
    assert!(!description.contains("fixture-retired"));
    assert!(!args.contains("hunter2"), "args leaked: {args}");
    assert!(args.contains("lucidos:***@localhost"), "args: {args}");
    assert!(
        !description.contains("hunter2"),
        "description leaked: {description}"
    );

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}
