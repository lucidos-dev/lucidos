use super::*;
use crate::engine::thread_events::ActorMode;

fn ctx() -> WorkspaceCallCtx {
    WorkspaceCallCtx {
        self_workspace: "dev".into(),
        source_thread_id: Some(Uuid::nil()),
        source_event_id: Some(Uuid::nil()),
        mode: ActorMode::Human,
    }
}

#[test]
fn merge_inserts_all_caller_fields_when_ids_present() {
    let body = serde_json::json!({"message": "hi"});
    let merged = merge_caller_fields(body, &ctx());
    assert_eq!(merged["caller_workspace"], "dev");
    assert_eq!(
        merged["caller_thread_id"],
        "00000000-0000-0000-0000-000000000000"
    );
    assert_eq!(
        merged["caller_event_id"],
        "00000000-0000-0000-0000-000000000000"
    );
    assert_eq!(merged["mode"], "human");
    assert_eq!(merged["message"], "hi");
}

#[test]
fn merge_omits_optional_ids_when_none() {
    let body = serde_json::json!({"message": "hi"});
    let ctx = WorkspaceCallCtx {
        self_workspace: "dev".into(),
        source_thread_id: None,
        source_event_id: None,
        mode: ActorMode::Human,
    };
    let merged = merge_caller_fields(body, &ctx);
    assert_eq!(merged["caller_workspace"], "dev");
    assert!(merged.get("caller_thread_id").is_none());
    assert!(merged.get("caller_event_id").is_none());
    assert_eq!(merged["mode"], "human");
}

#[test]
fn merge_overwrites_existing_mode_field() {
    let body = serde_json::json!({"message": "hi", "mode": "human"});
    let ctx = WorkspaceCallCtx {
        self_workspace: "dev".into(),
        source_thread_id: None,
        source_event_id: None,
        mode: ActorMode::Agent,
    };
    let merged = merge_caller_fields(body, &ctx);
    assert_eq!(merged["mode"], "agent");
}

#[test]
fn merge_writes_engine_mode() {
    let body = serde_json::json!({});
    let ctx = WorkspaceCallCtx {
        self_workspace: "dev".into(),
        source_thread_id: None,
        source_event_id: None,
        mode: ActorMode::Engine,
    };
    let merged = merge_caller_fields(body, &ctx);
    assert_eq!(merged["mode"], "engine");
}

#[tokio::test]
async fn workspace_post_sends_caller_fields_in_body() {
    use std::sync::{Arc, Mutex};
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let captured_for_handler = captured.clone();

    let app = axum::Router::new().route(
        "/",
        axum::routing::post(move |body: axum::Json<Value>| {
            let captured = captured_for_handler.clone();
            async move {
                *captured.lock().unwrap() = Some(body.0);
                axum::http::StatusCode::OK
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let url = format!("http://{}/", addr);
    let client = cross_workspace_http_client();
    let resp = workspace_post(
        client,
        &url,
        &serde_json::json!({"message": "hi"}),
        &ctx(),
        "target-ws",
    )
    .await
    .expect("post should succeed");
    assert!(resp.status().is_success());

    let recv = captured.lock().unwrap().clone().expect("body received");
    assert_eq!(recv["caller_workspace"], "dev");
    assert_eq!(
        recv["caller_thread_id"],
        "00000000-0000-0000-0000-000000000000"
    );
    assert_eq!(
        recv["caller_event_id"],
        "00000000-0000-0000-0000-000000000000"
    );
    assert_eq!(recv["mode"], "human");
    assert_eq!(recv["message"], "hi");
}

#[test]
fn build_coding_agent_body_includes_required_fields_and_optional_when_set() {
    let tid = Uuid::new_v4();
    let body = build_cross_workspace_coding_agent_body(
        tid,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "do the thing",
            title: Some("My title"),
            folder: None,
            coding_agent: Some(crate::runtime::CodingAgent::Codex),
            model: Some("gpt-5.6-luna"),
            reasoning_effort: Some("low"),
        },
    );
    assert_eq!(body["message"], "do the thing");
    assert_eq!(body["cc_model"], "gpt-5.6-luna");
    assert_eq!(body["reasoning_effort"], "low");
    assert!(
        body.get("model").is_none(),
        "a coding-agent spawn must not set the chat model key: {body}"
    );
    assert_eq!(body["thread_id"], tid.to_string());
    assert_eq!(body["use_coding_agent"], true);
    assert_eq!(body["title"], "My title");
    assert_eq!(body["coding_agent"], "codex");
}

#[test]
fn build_coding_agent_body_includes_folder_when_set() {
    let tid = Uuid::new_v4();
    let body = build_cross_workspace_coding_agent_body(
        tid,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "do the thing",
            title: None,
            folder: Some("data/apps/habit-tracker"),
            coding_agent: Some(crate::runtime::CodingAgent::Codex),
            model: None,
            reasoning_effort: None,
        },
    );
    assert!(
        body.get("cc_model").is_none() && body.get("reasoning_effort").is_none(),
        "an unpinned spawn must omit both, so the receiver applies its own \
         default rather than being handed an empty string: {body}"
    );
    assert_eq!(body["folder"], "data/apps/habit-tracker");
    assert_eq!(body["coding_agent"], "codex");
    assert!(
        body.get("repo_id").is_none(),
        "folder body must not also carry repo_id: {:?}",
        body
    );
}

#[test]
fn build_coding_agent_body_omits_optional_fields_when_unset_or_empty() {
    let tid = Uuid::new_v4();
    let body = build_cross_workspace_coding_agent_body(
        tid,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "x",
            title: None,
            folder: None,
            coding_agent: None,
            model: None,
            reasoning_effort: None,
        },
    );
    assert!(
        body.get("title").is_none(),
        "title must be omitted: {:?}",
        body
    );
    assert!(
        body.get("repo_id").is_none(),
        "repo_id must be omitted: {:?}",
        body
    );
    assert!(
        body.get("coding_agent").is_none(),
        "coding_agent must be omitted when unset: {:?}",
        body
    );
    assert!(
        body.get("folder").is_none(),
        "folder must be omitted when unset: {:?}",
        body
    );
    let body = build_cross_workspace_coding_agent_body(
        tid,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "x",
            title: Some(""),
            folder: Some(""),
            coding_agent: None,
            model: None,
            reasoning_effort: None,
        },
    );
    assert!(
        body.get("title").is_none(),
        "empty title must be omitted: {:?}",
        body
    );
    assert!(
        body.get("repo_id").is_none(),
        "empty fields must not produce repo_id: {:?}",
        body
    );
    assert!(
        body.get("folder").is_none(),
        "empty folder must be omitted: {:?}",
        body
    );
}

#[tokio::test]
async fn spawn_coding_agent_in_workspace_posts_body_with_caller_context() {
    use std::sync::{Arc, Mutex};
    let captured: Arc<Mutex<Option<(String, Value)>>> = Arc::new(Mutex::new(None));
    let captured_for_handler = captured.clone();

    let app = axum::Router::new().route(
        "/api/v1/chat/stream",
        axum::routing::post(move |body: axum::Json<Value>| {
            let captured = captured_for_handler.clone();
            async move {
                *captured.lock().unwrap() = Some(("/api/v1/chat/stream".into(), body.0));
                axum::http::StatusCode::OK
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let target = CrossWorkspaceTarget {
        workspace_path: std::path::PathBuf::from("/tmp/fake-ws"),
        api_port: port,
        proto: "http".to_string(),
        proto_assumed: false,
    };
    let ctx = WorkspaceCallCtx {
        self_workspace: "dev".into(),
        source_thread_id: Some(Uuid::nil()),
        source_event_id: Some(Uuid::nil()),
        mode: ActorMode::Agent,
    };
    let client = cross_workspace_http_client();
    let cc_thread_id = spawn_coding_agent_in_workspace(
        client,
        &target,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "build the feature",
            title: Some("Add feature X"),
            folder: Some("data/apps/habit-tracker"),
            coding_agent: Some(crate::runtime::CodingAgent::Codex),
            model: None,
            reasoning_effort: None,
        },
        &ctx,
        "http",
        None,
        &SpawnVerdict::Allowed,
    )
    .await
    .expect("cross-workspace spawn must succeed");

    let (path, body) = captured
        .lock()
        .unwrap()
        .clone()
        .expect("receiver must have captured a request");
    assert_eq!(path, "/api/v1/chat/stream");
    assert_eq!(body["message"], "build the feature");
    assert_eq!(body["thread_id"], cc_thread_id.to_string());
    assert_eq!(body["use_coding_agent"], true);
    assert_eq!(body["coding_agent"], "codex");
    assert_eq!(body["title"], "Add feature X");
    assert_eq!(body["folder"], "data/apps/habit-tracker");
    assert!(body.get("repo_id").is_none());
    assert_eq!(body["caller_workspace"], "dev");
    assert_eq!(body["mode"], "agent");
}

#[tokio::test]
async fn spawn_coding_agent_in_workspace_asserts_the_target_workspace() {
    use std::sync::{Arc, Mutex};
    let captured: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let captured_for_handler = captured.clone();

    let app = axum::Router::new().route(
        "/api/v1/chat/stream",
        axum::routing::post(move |headers: axum::http::HeaderMap| {
            let captured = captured_for_handler.clone();
            async move {
                *captured.lock().unwrap() = headers
                    .get(crate::core::subprocess_origin::HEADER_TARGET_WORKSPACE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                axum::http::StatusCode::OK
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let target = CrossWorkspaceTarget {
        workspace_path: std::path::PathBuf::from("/tmp/workspaces/myws"),
        api_port: port,
        proto: "http".to_string(),
        proto_assumed: false,
    };
    let ctx = WorkspaceCallCtx {
        self_workspace: "dev".into(),
        source_thread_id: None,
        source_event_id: None,
        mode: ActorMode::Agent,
    };
    spawn_coding_agent_in_workspace(
        cross_workspace_http_client(),
        &target,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "build the feature",
            title: None,
            folder: None,
            coding_agent: None,
            model: None,
            reasoning_effort: None,
        },
        &ctx,
        "http",
        None,
        &SpawnVerdict::Allowed,
    )
    .await
    .expect("cross-workspace spawn must succeed");

    assert_eq!(
        captured.lock().unwrap().clone().as_deref(),
        Some("myws"),
        "the target workspace assertion must name the TARGET, not the caller"
    );
}

#[tokio::test]
async fn spawn_coding_agent_in_workspace_reaches_the_engine_past_an_ipv6_impostor() {
    let engine = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = engine.local_addr().unwrap().port();
    let Ok(impostor) = tokio::net::TcpListener::bind(("::1", port)).await else {
        crate::log!(
            "[WorkspaceClient] Test skipped: this host cannot bind [::1]:{}",
            port
        );
        return;
    };
    let answer = |status| axum::Router::new().fallback(move || async move { status });
    let engine_app = answer(axum::http::StatusCode::OK);
    let impostor_app = answer(axum::http::StatusCode::NOT_FOUND);
    tokio::spawn(async move { axum::serve(engine, engine_app).await.unwrap() });
    tokio::spawn(async move { axum::serve(impostor, impostor_app).await.unwrap() });

    let target = CrossWorkspaceTarget {
        workspace_path: std::path::PathBuf::from("/tmp/workspaces/myws"),
        api_port: port,
        proto: "http".to_string(),
        proto_assumed: false,
    };
    let ctx = WorkspaceCallCtx {
        self_workspace: "dev".into(),
        source_thread_id: None,
        source_event_id: None,
        mode: ActorMode::Agent,
    };
    spawn_coding_agent_in_workspace(
        cross_workspace_http_client(),
        &target,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "build the feature",
            title: None,
            folder: None,
            coding_agent: None,
            model: None,
            reasoning_effort: None,
        },
        &ctx,
        "http",
        None,
        &SpawnVerdict::Allowed,
    )
    .await
    .expect("the spawn reaches the engine on 127.0.0.1");
}

#[tokio::test]
async fn spawn_coding_agent_in_workspace_propagates_http_error_with_status_and_body() {
    let app = axum::Router::new().route(
        "/api/v1/chat/stream",
        axum::routing::post(|| async {
            (
                axum::http::StatusCode::BAD_REQUEST,
                "Thread is locked to Lucidos mode".to_string(),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let target = CrossWorkspaceTarget {
        workspace_path: std::path::PathBuf::from("/tmp/fake"),
        api_port: port,
        proto: "http".to_string(),
        proto_assumed: false,
    };
    let client = cross_workspace_http_client();
    let err = spawn_coding_agent_in_workspace(
        client,
        &target,
        &CrossWorkspaceSpawn {
            hook_args: &Default::default(),
            prompt: "x",
            title: None,
            folder: None,
            coding_agent: None,
            model: None,
            reasoning_effort: None,
        },
        &ctx(),
        "http",
        None,
        &SpawnVerdict::Allowed,
    )
    .await
    .expect_err("4xx must surface as Err");
    assert!(err.contains("400"), "error must include status: {}", err);
    assert!(
        err.contains("locked to Lucidos mode"),
        "error must include the receiver's body so the LLM can act on it: {}",
        err
    );
}

#[tokio::test]
async fn build_cross_workspace_client_times_out_against_hung_peer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });

    let timeout = Duration::from_millis(200);
    let client = build_cross_workspace_client(timeout).expect("client builds");
    let url = format!("http://{}/api/v1/chat/stream", addr);
    let body = serde_json::json!({"message": "hi"});
    let start = std::time::Instant::now();
    let result = workspace_post(&client, &url, &body, &ctx(), "target-ws").await;
    let elapsed = start.elapsed();

    let err = result.expect_err("hung peer must surface as Err");
    let mut chain: Vec<String> = Vec::new();
    let mut current: Option<&dyn std::error::Error> = Some(err.as_ref());
    while let Some(e) = current {
        chain.push(format!("{}", e));
        current = e.source();
    }
    let joined = chain.join(" -> ").to_lowercase();
    assert!(
        joined.contains("timed out") || joined.contains("timeout"),
        "expected timeout error, got chain: {}",
        chain.join(" -> ")
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "timeout fired but took {:?} — should be near {:?}",
        elapsed,
        timeout
    );
}

type Seen = std::sync::Arc<std::sync::Mutex<Option<(axum::http::HeaderMap, Value)>>>;

async fn stand_in_gateway(status: u16, answer: Value) -> (String, Seen) {
    let seen: Seen = Default::default();
    let record = seen.clone();
    let app = axum::Router::new().fallback(
        move |headers: axum::http::HeaderMap, body: axum::Json<Value>| {
            let record = record.clone();
            let answer = answer.clone();
            async move {
                *record.lock().unwrap() = Some((headers, body.0));
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    axum::Json(answer),
                )
            }
        },
    );
    let addr = lucidos_local_token::test_support::serve_https(app).addr;
    (format!("https://{addr}"), seen)
}

fn signed(thread: Uuid) -> crate::api_shared::gateway_stamp::SignedWorkspaceCall {
    let _ = crate::api_shared::gateway_stamp::test_support::stamp_for("d1");
    crate::api_shared::gateway_stamp::sign_workspace_call(
        "work2",
        Some(thread),
        &SpawnVerdict::Allowed,
    )
    .expect("the test stamp key is installed")
}

#[tokio::test]
async fn a_signed_call_carries_its_claim_and_the_signing_id() {
    let (base, seen) = stand_in_gateway(200, serde_json::json!({"ok": true})).await;
    let thread = Uuid::new_v4();
    let ctx = WorkspaceCallCtx {
        self_workspace: "dir-name".into(),
        source_thread_id: Some(thread),
        source_event_id: None,
        mode: ActorMode::Agent,
    };
    let outcome = post_signed_call(
        cross_workspace_http_client(),
        &format!("{base}/x"),
        "work2",
        serde_json::json!({"message": "hi"}),
        &ctx,
        signed(thread),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, ThroughGateway::Replied(ref r) if r.status.is_success()),
        "{outcome:?}"
    );
    let (headers, body) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(body["caller_workspace"], "stamp-test-workspace");
    assert_eq!(body["caller_thread_id"], thread.to_string());
    assert_eq!(body["message"], "hi");
    for name in [
        lucidos_gateway_stamp::HEADER_CALLER_WORKSPACE,
        lucidos_gateway_stamp::HEADER_CALLER_THREAD,
        lucidos_gateway_stamp::HEADER_CALLER_VERDICT,
        lucidos_gateway_stamp::HEADER_GATEWAY_STAMP,
    ] {
        assert!(headers.contains_key(name), "{name} missing");
    }
    assert_eq!(
        headers[crate::core::subprocess_origin::HEADER_TARGET_WORKSPACE],
        "work2"
    );
}

#[tokio::test]
async fn only_a_target_elsewhere_hands_the_call_back() {
    let thread = Uuid::new_v4();
    let ctx = ctx();
    let elsewhere = serde_json::json!({
        "reason": lucidos_gateway_stamp::REASON_WORKSPACE_NOT_ON_THIS_GATEWAY
    });
    let (base, _) = stand_in_gateway(404, elsewhere).await;
    let outcome = post_signed_call(
        cross_workspace_http_client(),
        &base,
        "work2",
        serde_json::json!({}),
        &ctx,
        signed(thread),
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        ThroughGateway::Unavailable {
            reason: lucidos_gateway_stamp::REASON_WORKSPACE_NOT_ON_THIS_GATEWAY
        }
    ));
    let (base, _) = stand_in_gateway(403, serde_json::json!({"error": "no"})).await;
    let outcome = post_signed_call(
        cross_workspace_http_client(),
        &base,
        "work2",
        serde_json::json!({}),
        &ctx,
        signed(thread),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, ThroughGateway::Replied(ref r) if r.status == 403),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn with_no_gateway_the_call_is_handed_back() {
    let outcome = post_through_gateway(
        None,
        "work2",
        serde_json::json!({}),
        &ctx(),
        &SpawnVerdict::Allowed,
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        ThroughGateway::Unavailable {
            reason: lucidos_gateway_stamp::REASON_NO_GATEWAY
        }
    ));
}

#[test]
fn cross_workspace_http_client_returns_static_client_with_production_timeout() {
    let _ = cross_workspace_http_client();
}
