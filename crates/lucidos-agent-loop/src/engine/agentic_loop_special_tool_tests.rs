use super::*;
use serde_json::json;

#[test]
fn a_removed_repo_alias_is_rejected_with_a_rename_error() {
    assert_eq!(
        removed_repo_alias_error(&json!({ "repo": "Lucidos" })),
        Some("Error: `repo` was renamed to `folder`. Pass `folder` instead.")
    );
    assert!(removed_repo_alias_error(&json!({ "folder": "data/apps/x" })).is_none());
    assert!(removed_repo_alias_error(&json!({ "repo": "" })).is_none());
    assert!(removed_repo_alias_error(&json!({ "repo": "  " })).is_none());
}

#[test]
fn mcp_arguments_summary_redacts_a_postgres_password() {
    let args = json!({
        "conn": "postgresql://app:hunter2@db.example.com/prod",
        "nested": { "url": "postgres://u:s3cr3t@h/db" },
        "sql": "SELECT 1",
    });
    let summary = mcp_arguments_summary(&args, &[]);
    assert!(!summary.contains("hunter2"), "{summary}");
    assert!(!summary.contains("s3cr3t"), "{summary}");
    assert!(summary.contains("app:***@"), "{summary}");
    assert!(summary.contains("SELECT 1"), "{summary}");
}

#[test]
fn an_mcp_card_shows_long_arguments_whole() {
    let args = json!({ "note": "æ".repeat(6_000), "then": "delete everything" });
    let summary = mcp_arguments_summary(&args, &[]);
    assert!(summary.starts_with('{'), "{summary}");
    assert!(summary.contains("delete everything"));
    assert!(summary.ends_with('}'));
}

#[test]
fn an_mcp_card_over_the_limit_says_so_on_its_first_line() {
    let args = json!({ "note": "æ".repeat(30_000) });
    let summary = mcp_arguments_summary(&args, &[]);
    let (notice, shown) = summary.split_once('\n').unwrap();
    assert!(
        notice.starts_with("Showing the first 20000 of 300"),
        "{notice}"
    );
    assert!(notice.contains("Tap the step"), "{notice}");
    assert_eq!(shown.chars().count(), MCP_CARD_ARGUMENT_CHARS);
}

#[tokio::test]
async fn an_mcp_card_masks_every_secret_the_step_masks_or_shows_nothing() {
    use crate::core::credentials::{AuthType, CredentialStore};
    crate::core::secret_store::key_store::install_test_key_store();
    let (pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    CredentialStore::upsert(
        &pool,
        &engine.event_bus,
        "fixture",
        &[],
        AuthType::ApiKey,
        "sk-stored-fixture-value",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let args = json!({
        "body": "b".repeat(700),
        "key": "sk-stored-fixture-value",
        "old": "fixture-retired-access",
    });
    let masks = ["fixture-retired-access".to_string()];
    let shown = engine.mcp_card_arguments(&args, &masks).await.unwrap();
    assert!(!shown.contains("sk-stored-fixture-value"), "{shown}");
    assert!(!shown.contains("fixture-retired-access"), "{shown}");
    assert_eq!(shown.matches("[REDACTED]").count(), 2, "{shown}");

    sqlx::query("ALTER TABLE credentials RENAME TO credentials_gone")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(engine.mcp_card_arguments(&args, &masks).await, None);
    drop(engine);
    pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
}

#[test]
fn parse_coding_agent_leaves_an_omitted_agent_unnamed() {
    let registry = crate::runtime::AgentRegistry::test_builtin();
    assert_eq!(parse_coding_agent(&registry, &json!({})).unwrap(), None);
    assert_eq!(
        parse_coding_agent(&registry, &json!({"coding_agent": null})).unwrap(),
        None
    );
}

#[test]
fn parse_coding_agent_accepts_codex() {
    let registry = crate::runtime::AgentRegistry::test_builtin();
    assert_eq!(
        parse_coding_agent(&registry, &json!({"coding_agent": "codex"})).unwrap(),
        Some(crate::runtime::CodingAgent::Codex)
    );
}

#[test]
fn an_omitted_agent_prefers_claude_code_when_both_are_installed() {
    use crate::runtime::CodingAgent;
    assert_eq!(
        pick_installed_coding_agent(None, &CodingAgent::ALL, |_| true),
        Ok(CodingAgent::ClaudeCode)
    );
}

#[test]
fn an_omitted_agent_falls_back_to_the_installed_one() {
    use crate::runtime::CodingAgent;
    assert_eq!(
        pick_installed_coding_agent(None, &CodingAgent::ALL, |a| a == CodingAgent::Codex),
        Ok(CodingAgent::Codex)
    );
}

#[test]
fn an_explicit_installed_agent_is_kept() {
    use crate::runtime::CodingAgent;
    assert_eq!(
        pick_installed_coding_agent(Some(CodingAgent::Codex), &CodingAgent::ALL, |_| true),
        Ok(CodingAgent::Codex)
    );
}

#[test]
fn an_explicit_missing_agent_is_refused_and_names_the_installed_one() {
    use crate::runtime::CodingAgent;
    let err = pick_installed_coding_agent(Some(CodingAgent::ClaudeCode), &CodingAgent::ALL, |a| {
        a == CodingAgent::Codex
    })
    .unwrap_err();
    assert!(err.contains("Claude Code is not installed"), "{err}");
    assert!(err.contains("\"codex\""), "{err}");
}

#[test]
fn no_installed_agent_refuses_an_omitted_or_explicit_request() {
    use crate::runtime::CodingAgent;
    for requested in [None, Some(CodingAgent::Codex)] {
        let err = pick_installed_coding_agent(requested, &CodingAgent::ALL, |_| false).unwrap_err();
        assert!(err.contains("No coding agent is installed"), "{err}");
    }
}

#[test]
fn parse_coding_agent_rejects_unknown_backend() {
    let registry = crate::runtime::AgentRegistry::test_builtin();
    let err = parse_coding_agent(&registry, &json!({"coding_agent": "cc"})).unwrap_err();
    assert!(
        err.contains("coding_agent")
            && err.contains("\"claude-code\"")
            && err.contains("\"codex\""),
        "error should name the invalid field and valid ids: {err}"
    );
}

#[test]
fn codex_success_text_names_codex() {
    let tid = Uuid::nil();
    let text = Relation::Top.run_coding_agent_success_text(
        tid,
        "dev",
        crate::runtime::CodingAgent::Codex,
        false,
    );
    assert!(text.contains("Codex session"), "{text}");
    assert!(!text.contains("Claude Code"), "{text}");
}

fn caller() -> crate::core::ResolvedModelSelection {
    route(Some("claude-sonnet-5"), Some("low"), Some("anthropic"))
}

fn route(
    model: Option<&str>,
    effort: Option<&str>,
    provider: Option<&str>,
) -> crate::core::ResolvedModelSelection {
    crate::core::ResolvedModelSelection {
        model: model.map(str::to_string),
        reasoning_effort: effort.map(str::to_string),
        provider: provider.map(str::to_string),
    }
}

fn overrides(args: serde_json::Value) -> crate::core::ResolvedModelSelection {
    sub_thread_route_overrides(&args, &caller()).expect("valid pins")
}

#[test]
fn run_thread_without_pins_inherits_the_whole_caller_route() {
    assert_eq!(overrides(json!({"prompt": "summarize this"})), caller());
}

#[test]
fn run_thread_model_pin_drops_the_inherited_effort_and_provider() {
    assert_eq!(
        overrides(json!({"prompt": "p", "model": "claude-opus-5"})),
        route(Some("claude-opus-5"), None, None)
    );
}

#[test]
fn run_thread_pinning_the_callers_own_model_keeps_its_route() {
    assert_eq!(
        overrides(json!({"prompt": "p", "model": "claude-sonnet-5"})),
        caller()
    );
}

#[test]
fn run_thread_effort_pin_wins_over_the_inherited_effort() {
    assert_eq!(
        overrides(json!({"prompt": "p", "reasoning_effort": "high"})),
        route(Some("claude-sonnet-5"), Some("high"), Some("anthropic"))
    );
}

#[test]
fn run_thread_takes_both_pins_together() {
    assert_eq!(
        overrides(json!({
            "prompt": "p",
            "model": "claude-opus-5",
            "reasoning_effort": "none",
        })),
        route(Some("claude-opus-5"), Some("none"), None)
    );
}

#[test]
fn run_thread_rejects_an_unknown_reasoning_effort_and_names_it() {
    let err = sub_thread_route_overrides(
        &json!({"prompt": "p", "reasoning_effort": "cheap"}),
        &caller(),
    )
    .unwrap_err();
    assert!(err.contains("cheap"), "error names the bad value: {err}");
    assert!(
        err.contains("none, low, medium, high, xhigh, max"),
        "error lists the tiers: {err}"
    );
}

#[test]
fn run_thread_passes_an_unknown_model_id_through_unchecked() {
    assert_eq!(
        overrides(json!({"prompt": "p", "model": "claude-imaginary-9"})).model,
        Some("claude-imaginary-9".to_string())
    );
}

#[test]
fn run_thread_reads_a_blank_or_null_pin_as_inheriting() {
    for args in [
        json!({"prompt": "p", "model": "   "}),
        json!({"prompt": "p", "model": null, "reasoning_effort": null}),
        json!({"prompt": "p", "reasoning_effort": "  "}),
    ] {
        assert_eq!(overrides(args.clone()), caller(), "{args}");
    }
}

#[test]
fn run_thread_rejects_a_non_string_pin() {
    for args in [
        json!({"prompt": "p", "model": 5}),
        json!({"prompt": "p", "reasoning_effort": ["low"]}),
    ] {
        let err = sub_thread_route_overrides(&args, &caller())
            .expect_err("a non-string pin must be refused");
        assert!(
            err.contains("must be a string"),
            "error states the contract: {err}"
        );
    }
}

#[test]
fn top_spawn_carries_no_callback_linkage() {
    let spawning_thread = Uuid::new_v4();
    let tool_call = Uuid::new_v4();
    assert_eq!(
        Relation::Top.spawn_linkage(spawning_thread, Some(tool_call)),
        (None, None)
    );
}

#[test]
fn child_spawn_carries_the_callback_linkage() {
    let spawning_thread = Uuid::new_v4();
    let tool_call = Uuid::new_v4();
    assert_eq!(
        Relation::Child(WakeMode::Wake).spawn_linkage(spawning_thread, Some(tool_call)),
        (Some(spawning_thread), Some(tool_call))
    );
}

#[test]
fn every_spawn_is_attributed_to_its_spawning_thread() {
    use crate::engine::thread_events::{MessageOrigin, ThreadDirection};
    let spawning_thread = Uuid::new_v4();
    let tool_call = Uuid::new_v4();
    let expected = MessageOrigin::ThreadLink {
        thread_id: spawning_thread,
        title: None,
        spawning_event_id: Some(tool_call),
        mode: ActorMode::Agent,
        direction: ThreadDirection::Parent,
    };
    assert_eq!(
        spawn_origin(spawning_thread, Some(tool_call)),
        Some(expected)
    );
}

#[test]
fn spawn_origin_mode_matches_the_agent_emit_sites() {
    let origin = spawn_origin(Uuid::new_v4(), None).expect("always Some");
    assert_eq!(origin.mode(), ActorMode::Agent);
}

#[test]
fn child_spawn_origin_equals_what_legacy_synthesis_produced() {
    use crate::engine::thread_events::ThreadEvent;
    let spawning_thread = Uuid::new_v4();
    let tool_call = Uuid::new_v4();
    let workspace = std::path::Path::new("/tmp/lucidos-test-ws");
    let (parent_thread_id, spawning_event_id) =
        Relation::Child(WakeMode::Wake).spawn_linkage(spawning_thread, Some(tool_call));

    let synthesized = crate::engine::message_events::make_message_received(
        workspace,
        "do the thing",
        None,
        None,
        parent_thread_id,
        spawning_event_id,
        None,
        ActorMode::Agent,
        None,
        None,
        None,
        None,
        None,
    );
    let explicit = crate::engine::message_events::make_message_received(
        workspace,
        "do the thing",
        None,
        None,
        parent_thread_id,
        spawning_event_id,
        None,
        ActorMode::Agent,
        None,
        None,
        None,
        spawn_origin(spawning_thread, Some(tool_call)),
        None,
    );
    let (
        ThreadEvent::MessageReceived { origin: a, .. },
        ThreadEvent::MessageReceived { origin: b, .. },
    ) = (&synthesized, &explicit)
    else {
        panic!("make_message_received returns MessageReceived");
    };
    assert_eq!(a, b, "a child spawn's persisted origin must be unchanged");
}

#[test]
fn run_thread_text_states_the_callback_contract_and_the_workspace_link() {
    let thread = Uuid::new_v4();
    let link = crate::core::store::thread_link("dev", thread);

    let child = Relation::Child(WakeMode::Wake).run_thread_success_text(thread, "dev");
    assert!(
        child.contains(child_report_contract(WakeMode::Wake)),
        "a child spawn must state its wake contract: {child}"
    );
    assert!(!child.contains("workspace"), "{child}");
    assert!(child.contains(&format!("(thread_id: {thread})")), "{child}");
    assert!(child.contains(&format!("[Open thread]({link})")), "{child}");

    let top = Relation::Top.run_thread_success_text(thread, "dev");
    assert!(
        top.contains("will NOT report back"),
        "a top spawn must say it never calls back: {top}"
    );
    assert!(!top.contains("workspace"), "{top}");
    assert!(top.contains(&format!("(thread_id: {thread})")), "{top}");
    assert!(top.contains(&format!("[Open thread]({link})")), "{top}");
}

#[test]
fn cross_workspace_routed_spawn_carries_model_effort_and_provenance() {
    use crate::runtime::CodingAgent;

    let thread = Uuid::new_v4();
    let caller = Uuid::new_v4();
    let event = Uuid::new_v4();
    let ctx = WorkspaceCallCtx {
        self_workspace: "source".into(),
        source_thread_id: Some(caller),
        source_event_id: Some(event),
        mode: ActorMode::Agent,
    };
    let hook_args = [("target".into(), "fixture".into())].into();
    for model in [" neon ", " future-model "] {
        let request = remote_coding_agent_request(
            "target@pairing",
            thread,
            CrossWorkspaceSpawn {
                hook_args: &hook_args,
                prompt: "Review this change",
                title: Some("Review change"),
                folder: Some("fixture-repo"),
                coding_agent: Some(CodingAgent::Pi),
                model: Some(model),
                reasoning_effort: Some(" future-tier "),
            },
            &ctx,
        );
        assert_eq!(request.via, None);
        assert_eq!(request.to.as_deref(), Some("target@pairing"));
        let WorkspaceOperation::Spawn { body } = request.operation else {
            panic!("expected a spawn operation");
        };
        assert_eq!(
            body,
            json!({
                "thread_id": thread,
                "message": "Review this change",
                "mode": "agent",
                "use_coding_agent": true,
                "coding_agent": "pi",
                "cc_model": model.trim(),
                "reasoning_effort": "future-tier",
                "title": "Review change",
                "folder": "fixture-repo",
                "hook_args": {"target": "fixture"},
                "caller_workspace": "source",
                "caller_thread_id": caller,
                "caller_event_id": event,
            })
            .as_object()
            .unwrap()
            .clone()
        );
    }
}

fn success_text(outcome: ToolExecutionOutcome) -> String {
    let ToolExecutionOutcome::Success(text) = outcome else {
        panic!("expected success, got {outcome:?}");
    };
    text
}

fn error_text(outcome: ToolExecutionOutcome) -> String {
    let ToolExecutionOutcome::Error { text, .. } = outcome else {
        panic!("expected failure, got {outcome:?}");
    };
    text
}

#[test]
fn cross_workspace_routed_spawn_checks_the_ack_and_links_pending_threads() {
    use crate::runtime::CodingAgent;
    use axum::http::StatusCode;

    let thread = Uuid::new_v4();
    let result = |ack: serde_json::Value| {
        remote_coding_agent_reply(
            StatusCode::OK,
            &ack,
            "target@pairing",
            thread,
            CodingAgent::Pi,
        )
    };
    let link = format!("thread:target@pairing/{thread}");
    let success = success_text(result(
        json!({"thread_id": thread, "remote_start": "Started."}),
    ));
    assert!(
        success.contains(&format!("[Open thread]({link})"))
            && success.contains("thread accepted in workspace 'target@pairing'"),
        "{success}"
    );

    let waiting = success_text(result(
        json!({"thread_id": thread, "remote_start": "Waiting for the owner."}),
    ));
    assert!(
        waiting.contains(&link) && waiting.contains("Waiting for the owner."),
        "{waiting}"
    );
    assert!(!waiting.contains("session started"), "{waiting}");

    let mismatched = error_text(result(json!({"thread_id": Uuid::new_v4()})));
    assert!(
        mismatched.starts_with("Error:") && mismatched.contains(&link),
        "{mismatched}"
    );

    let unverified = error_text(remote_coding_agent_reply(
        StatusCode::BAD_GATEWAY,
        &json!({"error": "private upstream response"}),
        "target@pairing",
        thread,
        CodingAgent::Pi,
    ));
    assert!(!unverified.contains("private upstream response"));
    assert!(
        unverified.contains(&link) && unverified.contains("before retrying"),
        "{unverified}"
    );
}

#[test]
fn cross_workspace_routed_spawn_enforces_relation_and_source_verdict() {
    crate::test_support::run_on_engine_runtime(
        "engine::agentic_loop::special_tool::tests::cross_workspace_routed_spawn_enforces_relation_and_source_verdict",
        routed_spawn_gate_case,
    );
}

fn owner_device() -> crate::engine::thread_events::MessageOrigin {
    crate::engine::thread_events::MessageOrigin::Device {
        device_id: "owner-phone".into(),
    }
}

async fn open_turn(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    origin: crate::engine::thread_events::MessageOrigin,
) {
    let mode = match origin {
        crate::engine::thread_events::MessageOrigin::Device { .. } => ActorMode::Human,
        _ => ActorMode::Agent,
    };
    bus.emit(crate::engine::event_bus::BusEvent::Thread {
        thread_id,
        event: crate::engine::thread_events::ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "work".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode,
            model: None,
            reasoning_effort: None,
            origin: Some(origin),
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

async fn routed_spawn_gate_case() {
    use crate::engine::thread_events::MessageOrigin;

    let (pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let child = run_coding_agent_result(
        &engine,
        json!({"prompt": "do it", "workspace": "target@pairing", "relation": "child"}),
    )
    .await;
    assert!(child.contains("requires relation=\"top\""), "{child}");
    let invalid = run_coding_agent_result(
        &engine,
        json!({"prompt": "do it", "workspace": "target@bad@pairing", "relation": "top"}),
    )
    .await;
    assert!(invalid.contains("invalid routed workspace"), "{invalid}");
    let alias = run_coding_agent_result(
        &engine,
        json!({"prompt": "do it", "workspace": "my.workspace@pairing", "relation": "top"}),
    )
    .await;
    assert!(alias.contains("Use the workspace slug"), "{alias}");

    let with_images = run_coding_agent_result(
        &engine,
        json!({
            "prompt": "do it", "workspace": "target@pairing", "relation": "top",
            "images": ["thread:1"],
        }),
    )
    .await;
    assert!(
        with_images.starts_with("Error:") && with_images.contains("--image"),
        "{with_images}"
    );

    let thread_id = Uuid::new_v4();
    open_turn(&engine.event_bus, thread_id, MessageOrigin::System).await;
    let result = engine
        .handle_special_tool(
            tn::RUN_CODING_AGENT,
            &json!({
                "prompt": "do it", "workspace": "target@pairing", "relation": "top",
                "coding_agent": "pi", "model": "future-model", "reasoning_effort": "future-tier",
            }),
            thread_id,
            None,
            None,
            None,
            "tu-1",
            &EventMeta::NONE,
            &crate::tokio_util::sync::CancellationToken::new(),
            &caller(),
            &[],
        )
        .await
        .unwrap();
    let result = error_text(result);
    assert!(
        result.starts_with("Error:") && result.contains("the host system"),
        "{result}"
    );

    let root = tempfile::tempdir().unwrap();
    std::env::set_var("LUCIDOS_WORKSPACES_ROOT", root.path());
    let target_state = root.path().join("target/.lucidos");
    std::fs::create_dir_all(&target_state).unwrap();
    std::fs::write(target_state.join("ports"), "API_PORT=1\nPROTO=http\n").unwrap();
    let agent_bin = fake_agent_binary(root.path());
    point_agents_at(&engine, &agent_bin, "/nonexistent/codex").await;
    let app_folder = engine.workspace_path().join("data/apps/sample");
    std::fs::create_dir_all(&app_folder).unwrap();
    for args in [
        json!({"prompt": "do it", "folder": app_folder, "coding_agent": "claude-code"}),
        json!({"prompt": "do it", "workspace": "target", "relation": "top", "coding_agent": "pi"}),
    ] {
        let result = engine
            .handle_special_tool(
                tn::RUN_CODING_AGENT,
                &args,
                thread_id,
                None,
                None,
                None,
                "tu-2",
                &EventMeta::NONE,
                &crate::tokio_util::sync::CancellationToken::new(),
                &caller(),
                &[],
            )
            .await
            .unwrap();
        assert!(error_text(result).contains("the host system"));
    }
    let persisted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events
         WHERE event_type = 'UserQuestionAsked'
            OR (event_type = 'MessageReceived' AND thread_id <> $1))",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!persisted);
    drop(engine);
    pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
}

#[test]
fn cross_workspace_routed_spawn_dispatches_a_signed_operation() {
    crate::test_support::run_on_engine_runtime(
        "engine::agentic_loop::special_tool::tests::cross_workspace_routed_spawn_dispatches_a_signed_operation",
        routed_spawn_dispatch_case,
    );
}

async fn routed_spawn_dispatch_case() {
    use axum::{routing::post, Json, Router};
    use lucidos_gateway_stamp::workspace_operation::{
        SignedOperation, PROTOCOL_HEADER, PROTOCOL_VERSION,
    };

    let (pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let source = Uuid::new_v4();
    open_turn(&engine.event_bus, source, owner_device()).await;
    crate::api_shared::gateway_stamp::test_support::stamp_for("owner-phone");

    let gateway = Router::new().route(
        "/~/api/v1/workspace-operations",
        post(move |Json(signed): Json<SignedOperation>| async move {
            let envelope = signed.envelope;
            assert!(!signed.stamp.is_empty());
            assert_eq!(envelope.caller_thread_id, source.to_string());
            assert_eq!(envelope.verdict, SpawnVerdict::Allowed.to_header());
            assert_eq!(envelope.request.to.as_deref(), Some("target@pairing"));
            let WorkspaceOperation::Spawn { body } = envelope.request.operation else {
                panic!("expected a spawn operation");
            };
            assert_eq!(body["cc_model"], "future-model");
            assert_eq!(body["reasoning_effort"], "future-tier");
            assert_eq!(body["coding_agent"], "pi");
            (
                [(PROTOCOL_HEADER, PROTOCOL_VERSION)],
                Json(json!({
                    "thread_id": body["thread_id"],
                    "remote_start": REMOTE_START_STARTED,
                })),
            )
        }),
    );
    let gateway = lucidos_local_token::test_support::serve_https(gateway);
    std::env::set_var("LUCIDOS_GATEWAY_PORT", gateway.port().to_string());
    let result = engine
        .handle_special_tool(
            tn::RUN_CODING_AGENT,
            &json!({
                "prompt": "do it", "workspace": "target@pairing", "relation": "top",
                "coding_agent": "pi", "model": "future-model", "reasoning_effort": "future-tier",
            }),
            source,
            None,
            None,
            None,
            "tu-1",
            &EventMeta::NONE,
            &crate::tokio_util::sync::CancellationToken::new(),
            &caller(),
            &[],
        )
        .await
        .unwrap();
    let result = success_text(result);
    assert!(
        result.contains("[Open thread](thread:target@pairing/"),
        "{result}"
    );
    assert!(result.contains("thread accepted"), "{result}");
    drop(engine);
    pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
}

async fn run_coding_agent_result(
    engine: &std::sync::Arc<LucidosEngine>,
    args: serde_json::Value,
) -> String {
    let outcome = engine
        .handle_special_tool(
            tn::RUN_CODING_AGENT,
            &args,
            Uuid::new_v4(),
            None,
            None,
            None,
            "tu-1",
            &EventMeta::NONE,
            &crate::tokio_util::sync::CancellationToken::new(),
            &caller(),
            &[],
        )
        .await
        .expect("run_coding_agent is handled by this dispatcher");
    error_text(outcome)
}

async fn point_agents_at(engine: &std::sync::Arc<LucidosEngine>, claude: &str, codex: &str) {
    use crate::core::PreferenceStore;
    let registry = engine.agent_registry();
    let claude_key = registry
        .binary_path_pref_key(&crate::runtime::CodingAgent::ClaudeCode.agent_id())
        .expect("claude path pref key");
    let codex_key = registry
        .binary_path_pref_key(&crate::runtime::CodingAgent::Codex.agent_id())
        .expect("codex path pref key");
    for (key, value) in [(claude_key, claude), (codex_key, codex)] {
        PreferenceStore::set(engine.pool(), &engine.event_bus, key, value, None)
            .await
            .unwrap();
    }
}

fn fake_agent_binary(dir: &std::path::Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("claude");
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn run_coding_agent_refuses_the_arguments_it_cannot_honour() {
    crate::test_support::run_on_engine_runtime(
        "engine::agentic_loop::special_tool::tests::run_coding_agent_refuses_the_arguments_it_cannot_honour",
        refuses_unhonoured_args_case,
    );
}

async fn refuses_unhonoured_args_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;

    let allowlist = run_coding_agent_result(
        &engine,
        json!({ "prompt": "do it", "allowed_tools": ["Bash"] }),
    )
    .await;
    assert!(
        allowlist.starts_with("Error:")
            && allowlist.contains("`allowed_tools`")
            && allowlist.contains("Settings"),
        "{allowlist}"
    );

    let system_prompt = run_coding_agent_result(
        &engine,
        json!({ "prompt": "do it", "append_system_prompt": "be brief" }),
    )
    .await;
    assert!(
        system_prompt.starts_with("Error:") && system_prompt.contains("`append_system_prompt`"),
        "{system_prompt}"
    );
}

#[test]
fn run_coding_agent_refuses_a_straggler_repo_argument_before_spawning() {
    crate::test_support::run_on_engine_runtime(
        "engine::agentic_loop::special_tool::tests::run_coding_agent_refuses_a_straggler_repo_argument_before_spawning",
        straggler_repo_case,
    );
}

async fn straggler_repo_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let bin_dir = tempfile::tempdir().unwrap();
    point_agents_at(
        &engine,
        &fake_agent_binary(bin_dir.path()),
        "/nonexistent/codex",
    )
    .await;

    let result =
        run_coding_agent_result(&engine, json!({ "prompt": "do it", "repo": "Lucidos" })).await;

    assert_eq!(
        result,
        "Error: `repo` was renamed to `folder`. Pass `folder` instead."
    );
}

#[test]
fn a_cross_workspace_spawn_does_not_need_a_local_agent_install() {
    crate::test_support::run_on_engine_runtime(
        "engine::agentic_loop::special_tool::tests::a_cross_workspace_spawn_does_not_need_a_local_agent_install",
        cross_workspace_without_install_case,
    );
}

async fn cross_workspace_without_install_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    point_agents_at(&engine, "/nonexistent/claude", "/nonexistent/codex").await;

    let result = run_coding_agent_result(
        &engine,
        json!({ "prompt": "do it", "workspace": "no-such-workspace-xyz", "relation": "top" }),
    )
    .await;

    assert!(
        result.contains("cannot resolve workspace"),
        "the target workspace's own engine judges installation, so this must reach it: {result}"
    );
    let local = run_coding_agent_result(&engine, json!({ "prompt": "do it" })).await;
    assert!(
        local.contains("No coding agent is installed"),
        "a same-workspace spawn must be refused here: {local}"
    );
}

#[test]
fn a_model_pin_is_checked_locally_but_not_before_the_cross_workspace_branch() {
    crate::test_support::run_on_engine_runtime(
        "engine::agentic_loop::special_tool::tests::a_model_pin_is_checked_locally_but_not_before_the_cross_workspace_branch",
        model_pin_order_case,
    );
}

async fn model_pin_order_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let bin_dir = tempfile::tempdir().unwrap();
    point_agents_at(
        &engine,
        &fake_agent_binary(bin_dir.path()),
        "/nonexistent/codex",
    )
    .await;
    let bad_model = "no-such-model-id";
    let local_error = engine
        .agent_registry()
        .validate_model(
            &crate::runtime::CodingAgent::ClaudeCode.agent_id(),
            Some(bad_model),
        )
        .expect_err("this engine's Claude Code list does not offer the id");

    let local =
        run_coding_agent_result(&engine, json!({ "prompt": "do it", "model": bad_model })).await;
    assert_eq!(local, format!("Error: {local_error}"));

    let cross = run_coding_agent_result(
        &engine,
        json!({
            "prompt": "do it",
            "model": bad_model,
            "workspace": "no-such-workspace-xyz",
            "relation": "top",
        }),
    )
    .await;
    assert!(
        cross.contains("cannot resolve workspace"),
        "this engine's list is not the target's, so the pin must go through: {cross}"
    );
}

#[test]
fn run_coding_agent_never_picks_between_two_repositories_of_one_name() {
    crate::test_support::run_on_engine_runtime(
        "engine::agentic_loop::special_tool::tests::run_coding_agent_never_picks_between_two_repositories_of_one_name",
        shared_repository_name_case,
    );
}

async fn shared_repository_name_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let bin_dir = tempfile::tempdir().unwrap();
    point_agents_at(
        &engine,
        &fake_agent_binary(bin_dir.path()),
        "/nonexistent/codex",
    )
    .await;
    let mut ids = Vec::new();
    for path in ["/srv/one", "/srv/two"] {
        let repo = crate::core::repositories::RepositoryStore::register(
            engine.pool(),
            &engine.event_bus,
            "Example",
            path,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        ids.push(repo.id.to_string());
    }

    for folder in ["Example", "example"] {
        let refused =
            run_coding_agent_result(&engine, json!({ "prompt": "do it", "folder": folder })).await;
        for id in &ids {
            assert!(refused.contains(id), "{folder}: {refused}");
        }
    }
    let missing =
        run_coding_agent_result(&engine, json!({ "prompt": "do it", "folder": "absent" })).await;
    assert!(missing.contains("could not be resolved"), "{missing}");
}
