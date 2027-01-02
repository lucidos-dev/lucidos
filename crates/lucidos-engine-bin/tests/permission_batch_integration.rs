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
use uuid::Uuid;

use lucidos_api::api::permission_test_fixtures::{agent_thread, ask_prepared, AskedCard};
use lucidos_api::api::{host_log_ask, prepare_permission_request as prepare, workspace_ask};
use lucidos_engine::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::permission::menu::{
    ALLOW_FOR_THIS_THREAD_LABEL, ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, DONT_ALLOW_LABEL,
};
use lucidos_engine::engine::permission::prepare::ENGINE_CARD_REFUSAL;
use lucidos_engine::engine::permission::{
    card_request, resolve_answer, Action, Holder, Lifetime, PermissionChoice, PermissionRequest,
    PickedBy, Resolution,
};
use lucidos_engine::engine::thread_events::{
    AnswerKind, EventChannel, EventMeta, GrantOffer, MessageOrigin, OfferWithheld, QuestionOption,
    ThreadEvent,
};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::test_support::{seed_coding_thread, teardown_test_db};

async fn setup_test_db() -> (sqlx::PgPool, String) {
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    lucidos_engine::test_support::setup_test_db().await
}
use lucidos_engine::triggers::{TriggerConfig, TriggerRun};
use lucidos_guard::engine::permission::batch::*;
use lucidos_guard::engine::permission::legacy::{self, LegacyLane, LegacyPick};

async fn boot_mock_engine(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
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

fn agent_headers(thread_id: Option<Uuid>) -> axum::http::HeaderMap {
    init_agent_origin_secret("permission-batch-test-secret".to_string());
    let mut h = axum::http::HeaderMap::new();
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

async fn prepare_batch_on_route(
    engine: Arc<LucidosEngine>,
    workspace_path: std::path::PathBuf,
    thread: Uuid,
    child: Uuid,
) -> String {
    use tower::ServiceExt;
    let pool = engine.pool().clone();
    let router = test_router(engine, workspace_path);
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v1/permissions/batches")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({
                "items": [{"kind": "card_answer", "thread_id": child, "option": "Go"}]
            })
            .to_string(),
        ))
        .unwrap();
    request.headers_mut().extend(agent_headers(Some(thread)));
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body.get("tool_use_id").is_none(), "{body}");
    let id = body["request_id"].as_str().unwrap().to_owned();
    let raised: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE aggregate_id = $1 AND event_type = 'UserQuestionAsked'",
    )
    .bind(thread.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(raised, 0, "preparing through HTTP raises no card");
    id
}

async fn ask_batch_on_coding_route(
    router: &axum::Router,
    thread: Uuid,
    tool: &str,
    id: &str,
) -> serde_json::Value {
    use tower::ServiceExt;
    let response = router
        .clone()
        .oneshot(coding_question_request(thread, tool, id))
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn coding_question_request(
    thread: Uuid,
    tool: &str,
    id: &str,
) -> axum::http::Request<axum::body::Body> {
    let mut request = axum::http::Request::post("/api/v1/internal/ask-user-question")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({
                "thread_id": thread.to_string(),
                "tool_use_id": tool,
                "session_id": "test-session",
                "questions": [{ "question": id }]
            })
            .to_string(),
        ))
        .unwrap();
    request.headers_mut().extend(agent_headers(Some(thread)));
    request
}

async fn prepare_question_on_route(
    router: &axum::Router,
    origin: Option<Uuid>,
    body: serde_json::Value,
) -> (axum::http::StatusCode, serde_json::Value) {
    use tower::ServiceExt;
    let mut request = axum::http::Request::post("/api/v1/question-cards")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    if let Some(thread) = origin {
        request.headers_mut().extend(agent_headers(Some(thread)));
    }
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        router.clone().oneshot(request),
    )
    .await
    .expect("preparing never waits for the owner's answer")
    .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(&bytes).into_owned())
        }),
    )
}

#[tokio::test]
async fn prepared_question_records_an_event_only_when_the_owner_picks() {
    use axum::http::StatusCode;
    use lucidos_engine::api_shared::gateway_stamp::test_support::stamped_device_headers;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    if !in_engine_child("prepared_question_records_an_event_only_when_the_owner_picks").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let thread = seed_coding_thread(&engine.event_bus, None).await;
    let other = seed_coding_thread(&engine.event_bus, None).await;
    let question = "Approve the plan?";
    let body = json!({
            "thread_id": other,
            "questions": [{ "question": question, "header": "Plan", "multiSelect": true,
                "options": [
                    {"label": "Approve", "description": "Build the plan.", "emits": {
                        "event_type": "ExamplePlanAccepted", "payload": {"summary": "Plan accepted"}
                    }},
                    {"label": "Later", "description": "Leave it here.", "quiet": true,
                     "quiet_reply": "Plan saved."}
                ]
            }]
    });
    let router = test_router(engine.clone(), workspace.path().to_owned());
    let (status, refusal) = prepare_question_on_route(&router, None, body.clone()).await;
    assert!(
        matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "{status}: {refusal}"
    );
    let count_prepared = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events WHERE event_type = 'QuestionCardPrepared'",
        )
        .fetch_one(&pool)
    };
    for invalid in [
        json!({"question": question, "options": []}),
        json!({"question": question, "options": [{"label": "Only"}]}),
        json!({"question": question, "options": vec![json!({"label": "Many"}); 5]}),
        json!({"options": body["questions"][0]["options"]}),
        json!({"question": " ", "options": body["questions"][0]["options"]}),
        json!({"question": question, "options": [{"label": " "}, {"label": "Good"}]}),
        json!({"question": question, "options": [{"label": "Bad", "emits": {"event_type": "UserQuestionAnswered", "payload": {}}}, {"label": "Good"}]}),
    ] {
        let (status, refusal) =
            prepare_question_on_route(&router, Some(thread), json!({"questions": [invalid]})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {refusal}");
    }
    assert_eq!(count_prepared().await.unwrap(), 0);
    let thread_status = || {
        sqlx::query_scalar::<_, String>("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread)
            .fetch_one(&pool)
    };
    let before = thread_status().await.unwrap();
    let (status, prepared) = prepare_question_on_route(&router, Some(thread), body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{prepared}");
    assert_eq!(thread_status().await.unwrap(), before);
    let id = prepared["card_id"].as_str().unwrap();
    let raised =
        || {
            sqlx::query_scalar::<_, Value>(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
    ).bind(thread).fetch_optional(&pool)
        };
    assert!(raised().await.unwrap().is_none());
    let prepared_on: Option<Uuid> = sqlx::query_scalar(
        "SELECT thread_id FROM events WHERE event_type = 'QuestionCardPrepared' AND payload->>'card_id' = $1",
    ).bind(id).fetch_optional(&pool).await.unwrap();
    assert_eq!(prepared_on, Some(thread));

    let elsewhere = ask_batch_on_coding_route(&router, other, "other-ask", id).await;
    assert!(
        elsewhere["refusal"]
            .as_str()
            .unwrap()
            .contains("on this thread"),
        "{elsewhere}"
    );
    let (status, another) = prepare_question_on_route(&router, Some(thread), body.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let second_id = another["card_id"].as_str().unwrap();
    let tool = "test-prepared-ask";
    let ask = ask_batch_on_coding_route(&router, thread, tool, id);
    let refused_claim = |tool_id: &str, card_id: &str, expected: &'static str| {
        let response = router
            .clone()
            .oneshot(coding_question_request(thread, tool_id, card_id));
        async move {
            let response = tokio::time::timeout(std::time::Duration::from_secs(5), response)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let error = String::from_utf8_lossy(&bytes);
            assert!(error.contains(expected), "{error}");
        }
    };
    let pick = async {
        let posted = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(card) = raised().await.unwrap() {
                    break card;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the native ask posts the stored card");
        assert_eq!(posted["question"], question);
        assert_eq!(posted["prepared_card"], id);
        assert_eq!(posted["multi_select"], true);
        assert_eq!(posted["options"][1]["quiet_reply"], "Plan saved.");
        let recorded = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM events WHERE event_type = 'ExamplePlanAccepted'",
            )
            .fetch_one(&pool)
        };
        assert_eq!(recorded().await.unwrap(), 0);
        let competing = ask_batch_on_coding_route(&router, thread, "competing-ask", id).await;
        assert_eq!(competing["refusal"], ENGINE_CARD_REFUSAL);
        refused_claim(tool, second_id, "already names a different card").await;
        assert_eq!(
            answer_on_route(
                &router,
                stamped_device_headers("owner-phone"),
                thread,
                posted["tool_use_id"].as_str().unwrap(),
                &AnswerKind::MultiSelected {
                    option_ids: vec!["opt-0".to_owned()],
                    text: None,
                    image_hashes: vec![],
                },
            )
            .await,
            StatusCode::OK
        );
        assert_eq!(recorded().await.unwrap(), 1);
    };
    let (reply, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(ask, pick)
    })
    .await
    .expect("the owner pick releases the native ask");
    assert_eq!(reply["answers"][question], "Approve");
    assert_eq!(reply["questions"], body["questions"]);
    for call in [tool, "retry"] {
        let replay = ask_batch_on_coding_route(&router, thread, call, id).await;
        assert_eq!(replay, reply);
    }
    refused_claim(tool, second_id, "already names a different card").await;
    teardown_test_db(&db).await;
}

async fn prepared_id(
    router: &axum::Router,
    thread: Uuid,
    text: &str,
    description: &str,
    proposal: &str,
) -> String {
    let body = serde_json::json!({"questions":[{"question":text,"options":[
        {"label":"Start a fresh session", "description":description, "emits":{
            "event_type":"ExamplePlanAccepted", "payload":{"summary":"Accepted", "proposal_id":proposal, "version":"v1", "scope":"implement"}
        }}, {"label":"Wait"}
    ]}]});
    let (status, prepared) = prepare_question_on_route(router, Some(thread), body).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{prepared}");
    prepared["card_id"].as_str().unwrap().to_owned()
}

async fn wait_for_claim(pool: &sqlx::PgPool, thread: Uuid, card: &str, event: &str) -> String {
    loop {
        let found = sqlx::query_scalar(
            "SELECT payload->>'tool_use_id' FROM events WHERE thread_id = $1
             AND event_type = $2 AND payload->>'prepared_card' = $3",
        )
        .bind(thread)
        .bind(event)
        .bind(card)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(tool) = found {
            return tool;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn ask_and_answer(
    engine: &Arc<LucidosEngine>,
    router: &axum::Router,
    thread: Uuid,
    tool: &str,
    card: &str,
    answer: AnswerKind,
) -> serde_json::Value {
    use lucidos_engine::api_shared::gateway_stamp::test_support::stamped_device_headers;
    let ask = ask_batch_on_coding_route(router, thread, tool, card);
    let pick = async {
        let posted = wait_for_claim(engine.pool(), thread, card, "UserQuestionAsked").await;
        assert_eq!(
            answer_on_route(
                router,
                stamped_device_headers("owner-phone"),
                thread,
                &posted,
                &answer
            )
            .await,
            axum::http::StatusCode::OK
        );
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(ask, pick).0
    })
    .await
    .expect("a new id must post and take its own answer")
}

async fn retry_card(router: &axum::Router, thread: Uuid, card: &str) -> serde_json::Value {
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        ask_batch_on_coding_route(router, thread, "retry", card),
    )
    .await
    .expect("a retry never waits for another pick")
}

#[tokio::test]
async fn prepared_retry_returns_one_decision_and_never_matches_a_new_proposal() {
    use lucidos_engine::engine::thread_events::CodingAgent;
    if !in_engine_child("prepared_retry_returns_one_decision_and_never_matches_a_new_proposal")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let thread = seed_coding_thread(&engine.event_bus, None).await;
    let router = test_router(engine.clone(), workspace.path().to_owned());
    let question = "Approve this plan?";
    let first = prepared_id(&router, thread, question, "Build it", "first").await;
    let reply = ask_and_answer(
        &engine,
        &router,
        thread,
        "pick",
        &first,
        AnswerKind::Selected {
            option_id: "opt-0".into(),
        },
    )
    .await;
    assert_eq!(reply["answers"][question], "Start a fresh session");
    assert_eq!(retry_card(&router, thread, &first).await, reply);
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE event_type = 'UserQuestionAsked'),
                count(*) FILTER (WHERE event_type = 'UserQuestionAnswered'),
                count(*) FILTER (WHERE event_type = 'ExamplePlanAccepted') FROM events",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1, 1));

    let second = prepared_id(&router, thread, question, "Build it", "second").await;
    assert_ne!(first, second);
    let text = "Wait until tomorrow.\nKeep both versions.";
    let reply = ask_and_answer(
        &engine,
        &router,
        thread,
        "explain",
        &second,
        AnswerKind::FreeText {
            text: text.into(),
            image_hashes: vec![],
        },
    )
    .await;
    use lucidos_engine::engine::agent_question::TYPED_REPLY_NOTE;
    assert_eq!(
        reply["answers"][question],
        format!("{text}\n\n[{TYPED_REPLY_NOTE}]")
    );
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id: thread,
            meta: EventMeta::NONE,
            event: ThreadEvent::CodingAgentToolCalled {
                name: "Bash".into(),
                args: serde_json::json!({}),
                description: String::new(),
                coding_agent: CodingAgent::ClaudeCode,
                tool_use_id: "unreported".into(),
                parent_tool_use_id: None,
                api_call_id: None,
            },
        })
        .await
        .unwrap();
    assert_eq!(retry_card(&router, thread, &second).await, reply);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn prepared_retry_does_not_need_prior_words_or_a_removed_widget() {
    use lucidos_engine::engine::thread_events::CodingAgent;
    if !in_engine_child("prepared_retry_does_not_need_prior_words_or_a_removed_widget").await {
        return;
    }
    let (_, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let thread = seed_coding_thread(&engine.event_bus, None).await;
    let router = test_router(engine.clone(), workspace.path().to_owned());
    let widget = workspace.path().join("data/apps/plan-preview");
    std::fs::create_dir_all(&widget).unwrap();
    std::fs::write(
        widget.join("manifest.json"),
        serde_json::json!({"name":"Plan preview", "kind":"widget", "origin_thread_id":thread})
            .to_string(),
    )
    .unwrap();
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id: thread,
            meta: EventMeta::NONE,
            event: ThreadEvent::CodingAgentTextStreamed {
                text: "Here are the changes and what each one means. ".repeat(20),
                coding_agent: CodingAgent::ClaudeCode,
                parent_tool_use_id: None,
                progress_note: false,
            },
        })
        .await
        .unwrap();
    let id = prepared_id(
        &router,
        thread,
        "Approve the plan above?",
        "![Plan](app:plan-preview)",
        "widget",
    )
    .await;
    let reply = ask_and_answer(
        &engine,
        &router,
        thread,
        "pick",
        &id,
        AnswerKind::Selected {
            option_id: "opt-0".into(),
        },
    )
    .await;
    std::fs::remove_dir_all(widget).unwrap();
    assert_eq!(retry_card(&router, thread, &id).await, reply);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn prepared_retry_refuses_queued_and_closed_claims_without_posting() {
    if !in_engine_child("prepared_retry_refuses_queued_and_closed_claims_without_posting").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let router = test_router(engine.clone(), workspace.path().to_owned());
    for kind in [
        None,
        Some(AnswerKind::Canceled),
        Some(AnswerKind::Superseded),
    ] {
        let thread = seed_coding_thread(&engine.event_bus, None).await;
        let claim = if kind.is_none() {
            ask(&engine.event_bus, thread, &["Go", "Wait"]).await;
            "UserQuestionQueued"
        } else {
            "UserQuestionAsked"
        };
        let id = prepared_id(&router, thread, "Proceed?", "Build it", "first").await;
        let posted = tokio::select! {
            reply = ask_batch_on_coding_route(&router, thread, "original", &id) => panic!("unexpected response: {reply}"),
            posted = tokio::time::timeout(std::time::Duration::from_secs(5),wait_for_claim(&pool, thread, &id, claim)) => posted.unwrap(),
        };
        let expected = if let Some(answer) = kind {
            engine
                .event_bus
                .emit(BusEvent::Thread {
                    thread_id: thread,
                    meta: EventMeta::NONE,
                    event: ThreadEvent::UserQuestionAnswered {
                        tool_use_id: posted,
                        answer,
                        compose: None,
                        quiet: false,
                    },
                })
                .await
                .unwrap();
            "That prepared question card was already asked. Run `lucidos prepare-question` for a new card."
        } else {
            ENGINE_CARD_REFUSAL
        };
        let retry = retry_card(&router, thread, &id).await;
        assert_eq!(retry["refusal"], expected);
        assert_eq!(retry["answers"], serde_json::json!({}));
        let claims: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id=$1 AND payload->>'prepared_card'=$2",
        )
        .bind(thread)
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(claims, 1);
    }
    teardown_test_db(&db).await;
}

fn plan_card(proposal: Uuid, version: &str) -> serde_json::Value {
    let approval = |label: &str, scope: &str| {
        serde_json::json!({"label": label, "description": scope, "emits": {
            "event_type": "SoftwareFactoryPlanApproved", "ref_event_id": proposal, "digest": version,
            "payload": {"summary": "Selected plan approval", "repo_root": "/example/repo",
                        "branch_name": "agent/target", "proposal_id": proposal,
                        "plan_path": "docs/plans/plan.md", "plan_version": version, "scope": scope}}})
    };
    serde_json::json!({"questions": [{"question": "Approve the revised plan?", "header": "Plan",
        "multiSelect": false,
        "options": [approval("Approve here", "implement"), approval("Commit plan for later", "plan-only")]}]})
}

#[tokio::test]
async fn a_prepared_re_ask_card_binds_the_tap_to_its_own_proposal() {
    use axum::http::StatusCode;

    if !in_engine_child("a_prepared_re_ask_card_binds_the_tap_to_its_own_proposal").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let thread = seed_coding_thread(&engine.event_bus, None).await;
    let router = test_router(engine.clone(), workspace.path().to_owned());
    let (first, second, typed) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (first_version, second_version) = ("a".repeat(64), "b".repeat(64));
    let selected = |id: &str| AnswerKind::Selected {
        option_id: id.into(),
    };

    let mut asked = Vec::new();
    for (tool, proposal, version, answer) in [
        ("first-ask", first, &first_version, selected("opt-0")),
        ("re-ask", second, &second_version, selected("opt-0")),
        (
            "typed-ask",
            typed,
            &second_version,
            AnswerKind::FreeText {
                text: "approve".into(),
                image_hashes: vec![],
            },
        ),
    ] {
        let (status, prepared) =
            prepare_question_on_route(&router, Some(thread), plan_card(proposal, version)).await;
        assert_eq!(status, StatusCode::OK, "{prepared}");
        let card = prepared["card_id"].as_str().unwrap();
        ask_and_answer(&engine, &router, thread, tool, card, answer).await;
        asked.push(wait_for_claim(&pool, thread, card, "UserQuestionAsked").await);
    }

    let recorded: Vec<(serde_json::Value, i64)> = sqlx::query_as(
        "SELECT payload, sequence FROM events WHERE event_type = 'SoftwareFactoryPlanApproved' \
         ORDER BY sequence",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded.len(),
        2,
        "the typed answer emits nothing: {recorded:?}"
    );
    let (re_ask, _) = &recorded[1];
    assert_eq!(re_ask["proposal_id"], second.to_string());
    assert_eq!(re_ask["plan_version"], second_version);
    assert_eq!(re_ask["scope"], "implement");
    assert_eq!(re_ask["actor"]["kind"], "device");
    assert_eq!(re_ask["actor"]["device_id"], "owner-phone");
    let (asked_option, answered): (serde_json::Value, String) = sqlx::query_as(
        "SELECT asked.payload->'options'->0, ans.payload->'answer'->>'option_id' \
         FROM events ans JOIN events asked ON asked.event_type = 'UserQuestionAsked' \
          AND asked.thread_id = ans.thread_id AND asked.payload->>'tool_use_id' = ans.payload->>'tool_use_id' \
         WHERE ans.event_type = 'UserQuestionAnswered' AND ans.payload->>'tool_use_id' = $1",
    )
    .bind(&asked[1])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(asked_option["id"], answered);
    assert_eq!(
        asked_option["emits"]["payload"]["proposal_id"],
        second.to_string()
    );
    teardown_test_db(&db).await;
}

fn device() -> MessageOrigin {
    MessageOrigin::Device {
        device_id: "owner-phone".into(),
    }
}

async fn ask(bus: &EventBus, thread: Uuid, labels: &[&str]) -> (String, Vec<QuestionOption>) {
    ask_with(bus, thread, labels, false).await
}

async fn ask_with(
    bus: &EventBus,
    thread: Uuid,
    labels: &[&str],
    multi_select: bool,
) -> (String, Vec<QuestionOption>) {
    let options: Vec<_> = labels
        .iter()
        .map(|label| serde_json::json!({ "label": label }))
        .collect();
    post_question(bus, thread, options, multi_select)
        .await
        .unwrap()
}

async fn post_question(
    bus: &EventBus,
    thread: Uuid,
    options: Vec<serde_json::Value>,
    multi_select: bool,
) -> Result<(String, Vec<QuestionOption>), Box<dyn std::error::Error + Send + Sync>> {
    let parsed = lucidos_engine::engine::question_parsing::parse_ask_user_question_inputs(
        &serde_json::json!({ "questions": [{ "question": "Which way?", "options": options }] }),
    )
    .unwrap()
    .remove(0);
    let tool_use_id = format!("toolu-{}#q0", Uuid::new_v4());
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: tool_use_id.clone(),
            batch: None,
            cc_session_id: String::new(),
            options: parsed.options.clone(),
            question: parsed.question,
            worktree_path: None,
            multi_select,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await?;
    Ok((tool_use_id, parsed.options))
}

async fn ask_create(bus: &EventBus, thread: Uuid, slug: &str) -> AskedCard {
    let ask = workspace_ask(Action::CreateWorkspace, slug, "A film take needs it.").unwrap();
    let request_id = prepare(bus, thread, ask).await.unwrap();
    ask_prepared(bus, thread, &request_id).await
}

async fn ask_batch(
    bus: &EventBus,
    triggers: &Triggers,
    raiser: Uuid,
    requests: &[BatchItemRequest],
) -> Result<String, BatchError> {
    let id = raise_batch(bus, triggers, raiser, requests).await?;
    Ok(ask_prepared(bus, raiser, &id).await.tool_use_id)
}

#[tokio::test]
async fn a_batch_is_prepared_without_raising_a_card() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_coding_thread(&bus, Some(raiser)).await;
    ask(&bus, child, &["Go"]).await;
    let id = raise_batch(
        &bus,
        &Triggers::default(),
        raiser,
        &[answer_on(child, "Go")],
    )
    .await
    .unwrap();
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM events WHERE aggregate_id = $1 AND event_type IN \
         ('UserQuestionAsked', 'PermissionRequestPrepared') ORDER BY sequence",
    )
    .bind(raiser.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(kinds, ["PermissionRequestPrepared"]);
    let first = ask_prepared(&bus, raiser, &id).await;
    let second = ask_prepared(&bus, raiser, &id).await;
    assert_ne!(first.tool_use_id, second.tool_use_id);
    assert_eq!(first.request.prepared.as_deref(), Some(id.as_str()));
    teardown_test_db(&db).await;
}

fn answer_on(thread: Uuid, option: &str) -> BatchItemRequest {
    BatchItemRequest::CardAnswer {
        thread_id: thread,
        tool_use_id: None,
        option: option.into(),
    }
}

async fn event_count(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn refusal(result: Result<Batch, BatchError>) -> String {
    match result {
        Err(BatchError::Refused(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_batch_holds_exact_picks_from_its_sub_threads() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_coding_thread(&bus, Some(raiser)).await;
    let grandchild = seed_coding_thread(&bus, Some(child)).await;
    let (child_card, child_options) = ask(&bus, child, &["Left", "Right"]).await;
    let (grand_card, grand_options) = ask(&bus, grandchild, &["Yes", "No"]).await;

    let batch = build_batch(
        &pool,
        &Triggers::default(),
        raiser,
        &[answer_on(child, "right"), answer_on(grandchild, " Yes ")],
    )
    .await
    .unwrap();

    let [BatchItem::CardAnswer {
        thread_id: first_thread,
        tool_use_id: first_card,
        option_id: first_option,
        option_label: first_label,
        plan: first_plan,
        ..
    }, BatchItem::CardAnswer {
        tool_use_id: second_card,
        option_id: second_option,
        ..
    }] = batch.items.as_slice()
    else {
        panic!("two items: {:?}", batch.items);
    };
    assert_eq!(*first_thread, child);
    assert_eq!(*first_card, child_card);
    assert_eq!(*first_option, child_options[1].id);
    assert_eq!(first_label, "Right");
    assert_eq!(*first_plan, None, "no plan waits on that thread");
    assert_eq!(*second_card, grand_card);
    assert_eq!(*second_option, grand_options[0].id);
    assert_eq!(batch.digest, items_digest(&batch.items).unwrap());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_batch_refuses_what_breaks_a_rule_and_writes_nothing() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_coding_thread(&bus, Some(raiser)).await;
    let sibling = seed_coding_thread(&bus, None).await;
    let multi = seed_coding_thread(&bus, Some(raiser)).await;
    let nested = seed_coding_thread(&bus, Some(raiser)).await;
    let idle = seed_coding_thread(&bus, Some(raiser)).await;
    ask(&bus, raiser, &["Go"]).await;
    ask(&bus, child, &["Left", "Right"]).await;
    ask(&bus, sibling, &["Go"]).await;
    ask_with(&bus, multi, &["A", "B"], true).await;
    let grandchild = seed_coding_thread(&bus, Some(nested)).await;
    ask(&bus, grandchild, &["Go"]).await;
    ask_batch(
        &bus,
        &Triggers::default(),
        nested,
        &[answer_on(grandchild, "Go")],
    )
    .await
    .unwrap();
    let before = event_count(&pool).await;

    let cases: Vec<(Vec<BatchItemRequest>, &str)> = vec![
        (vec![], "at least one item"),
        (
            vec![answer_on(child, "Left"); MAX_BATCH_ITEMS + 1],
            "at most",
        ),
        (vec![answer_on(raiser, "Go")], "its own card"),
        (vec![answer_on(sibling, "Go")], "not below this thread"),
        (vec![answer_on(multi, "A")], "exactly one option"),
        (vec![answer_on(nested, "Run all")], "no batch holds a batch"),
        (vec![answer_on(idle, "Go")], "no open card"),
        (vec![answer_on(child, "Up")], "offers no option \"Up\""),
        (
            vec![answer_on(child, "Left"), answer_on(child, "Right")],
            "already answers that card",
        ),
    ];
    for (requests, expected) in cases {
        let why = refusal(build_batch(&pool, &Triggers::default(), raiser, &requests).await);
        assert!(why.contains(expected), "{expected:?} not in {why:?}");
        assert!(
            matches!(
                ask_batch(&bus, &Triggers::default(), raiser, &requests).await,
                Err(BatchError::Refused(_))
            ),
            "{expected}"
        );
    }
    assert_eq!(event_count(&pool).await, before, "a refusal writes nothing");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_raised_batch_is_engine_worded_and_only_the_owner_runs_it() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_coding_thread(&bus, Some(raiser)).await;
    ask(&bus, child, &["Left", "Right"]).await;

    let card = ask_batch(
        &bus,
        &Triggers::default(),
        raiser,
        &[answer_on(child, "Left")],
    )
    .await
    .unwrap();
    let request = card_request(&pool, raiser, &card).await.unwrap().unwrap();
    assert_eq!(request.action, Action::RunBatch);
    assert_eq!(request.batch.as_ref().map(|b| b.items.len()), Some(1));
    let question: String = sqlx::query_scalar(
        "SELECT payload->>'question' FROM events \
         WHERE event_type = 'UserQuestionAsked' AND payload->>'tool_use_id' = $1",
    )
    .bind(&card)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        question.starts_with("**Run this answer once?"),
        "{question}"
    );
    assert!(
        question.contains("answer \"Which way?\" with **Left**"),
        "{question}"
    );
    let run = request
        .choices
        .iter()
        .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
        .map(|(id, _)| id.clone())
        .unwrap();
    assert_eq!(
        request.choices.get(&run),
        Some(&PermissionChoice::Grant {
            lifetime: Lifetime::Once,
            holder: Holder::Thread { thread_id: raiser },
            breadth: lucidos_engine::engine::permission::GrantBreadth::Asked,
        }),
        "a batch grants once, to the thread that raised it"
    );

    let agent = lucidos_engine::engine::thread_events::agent_tool_actor(raiser);
    let pick = AnswerKind::Selected { option_id: run };
    let by_agent = resolve_answer(
        &bus,
        raiser,
        &card,
        &request,
        &pick,
        Some(&agent),
        PickedBy::Tap,
    )
    .await
    .unwrap();
    assert_eq!(by_agent, Resolution::Ignored, "an agent never runs a batch");
    let by_owner = resolve_answer(
        &bus,
        raiser,
        &card,
        &request,
        &pick,
        Some(&device()),
        PickedBy::Tap,
    )
    .await
    .unwrap();
    assert!(matches!(by_owner, Resolution::Granted(_)));
    teardown_test_db(&db).await;
}

struct PlanRepo {
    _dir: tempfile::TempDir,
    repo: std::path::PathBuf,
    branch: String,
}

const PLAN_PATH: &str = "docs/plans/p.md";

impl PlanRepo {
    async fn new(pool: &sqlx::PgPool, thread: Uuid) -> Self {
        use lucidos_engine::engine::git_ops::git_cmd;
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        let branch = format!("claude-code/{thread}");
        for args in [
            vec!["init", "-q"],
            vec!["checkout", "-q", "-b", branch.as_str()],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "T"],
        ] {
            git_cmd(&args, &repo).await.unwrap();
        }
        let plan_repo = Self {
            _dir: dir,
            repo,
            branch,
        };
        plan_repo.commit_plan("v1").await;
        plan_repo.mark(pool).await;
        plan_repo
    }

    async fn commit_plan(&self, text: &str) {
        use lucidos_engine::engine::git_ops::git_cmd;
        tokio::fs::create_dir_all(self.repo.join("docs/plans"))
            .await
            .unwrap();
        tokio::fs::write(self.repo.join(PLAN_PATH), text)
            .await
            .unwrap();
        git_cmd(&["add", "."], &self.repo).await.unwrap();
        let out = git_cmd(&["commit", "-q", "-m", text], &self.repo)
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    async fn mark(&self, pool: &sqlx::PgPool) {
        lucidos_engine::engine::git_ops::record_planned(
            pool,
            &self.repo,
            &self.branch,
            lucidos_engine::engine::git_ops::PlanMarkerKind::Proposed,
            Some(PLAN_PATH),
            None,
            &[],
            "0000000",
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_batch_pick_binds_the_plan_text_it_showed() {
    use lucidos_engine::engine::git_ops::{user_approved_plan, PlanApprovalError};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_coding_thread(&bus, Some(raiser)).await;
    let plan = PlanRepo::new(&pool, child).await;
    let (child_card, child_options) = ask(&bus, child, &["Approve", "Request changes"]).await;

    let changes = build_batch(
        &pool,
        &Triggers::default(),
        raiser,
        &[answer_on(child, "Request changes")],
    )
    .await
    .unwrap();
    let BatchItem::CardAnswer { plan: none, .. } = &changes.items[0] else {
        panic!("a card answer: {:?}", changes.items);
    };
    assert_eq!(*none, None, "a pick that does not approve binds no plan");

    let card = ask_batch(
        &bus,
        &Triggers::default(),
        raiser,
        &[answer_on(child, "Approve")],
    )
    .await
    .unwrap();
    let request = card_request(&pool, raiser, &card).await.unwrap().unwrap();
    let Some(BatchItem::CardAnswer { plan: bound, .. }) =
        request.batch.as_ref().map(|b| &b.items[0])
    else {
        panic!("a card answer: {:?}", request.batch);
    };
    let bound = bound.clone().expect("the approving pick binds the plan");
    assert_eq!(bound.plan_path, PLAN_PATH);
    assert_eq!(bound.branch_name, plan.branch);

    let run = request
        .choices
        .iter()
        .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
        .map(|(id, _)| id.clone())
        .unwrap();
    resolve_answer(
        &bus,
        raiser,
        &card,
        &request,
        &AnswerKind::Selected { option_id: run },
        Some(&device()),
        PickedBy::Tap,
    )
    .await
    .unwrap();
    assert_eq!(
        item_drift(
            &pool,
            &Triggers::default(),
            &request.batch.as_ref().unwrap().items[0]
        )
        .await,
        Ok(None)
    );
    bus.emit(BusEvent::Thread {
        thread_id: child,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: child_card,
            answer: AnswerKind::Selected {
                option_id: child_options[0].id.clone(),
            },
            quiet: false,
        },
        meta: EventMeta::with_actor(Some(device())),
    })
    .await
    .unwrap();
    let thread = child.to_string();
    user_approved_plan(&pool, &plan.repo, &plan.branch, Some(&thread))
        .await
        .expect("the bound text stands, so the batch's pick approves");

    plan.commit_plan("v2").await;
    assert!(matches!(
        user_approved_plan(&pool, &plan.repo, &plan.branch, Some(&thread)).await,
        Err(PlanApprovalError::PlanChanged)
    ));

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    plan.mark(&pool).await;
    assert!(matches!(
        user_approved_plan(&pool, &plan.repo, &plan.branch, Some(&thread)).await,
        Err(PlanApprovalError::NotApproved)
    ));
    teardown_test_db(&db).await;
}

async fn tap(bus: &EventBus, thread: Uuid, tool_use_id: &str, option_id: &str) {
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: tool_use_id.into(),
            answer: AnswerKind::Selected {
                option_id: option_id.into(),
            },
            quiet: false,
        },
        meta: EventMeta::with_actor(Some(device())),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn only_a_pick_on_the_plan_card_itself_approves() {
    use lucidos_engine::engine::git_ops::{user_approved_plan, PlanApprovalError};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_coding_thread(&bus, Some(raiser)).await;
    let plan = PlanRepo::new(&pool, child).await;
    let thread = child.to_string();

    let engine_card = ask_create(&bus, child, "tour-film-a").await;
    let AnswerKind::Selected { option_id } = engine_card.pick(DONT_ALLOW_LABEL) else {
        unreachable!("a pick selects one option");
    };
    tap(&bus, child, &engine_card.tool_use_id, &option_id).await;
    assert!(matches!(
        user_approved_plan(&pool, &plan.repo, &plan.branch, Some(&thread)).await,
        Err(PlanApprovalError::NotApproved)
    ));

    let (plan_card, plan_options) = ask(&bus, child, &["Approve", "Request changes"]).await;

    let no_triggers = Triggers::default();
    let card = ask_batch(&bus, &no_triggers, raiser, &[answer_on(child, "Approve")])
        .await
        .unwrap();
    let request = card_request(&pool, raiser, &card).await.unwrap().unwrap();
    let run = request
        .choices
        .iter()
        .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
        .map(|(id, _)| id.clone())
        .unwrap();
    let answer = AnswerKind::Selected { option_id: run };
    let resolution = resolve_answer(
        &bus,
        raiser,
        &card,
        &request,
        &answer,
        Some(&device()),
        PickedBy::Tap,
    )
    .await
    .unwrap();
    let Resolution::Granted(permission_id) = resolution else {
        panic!("the run option grants: {resolution:?}");
    };
    plan.commit_plan("v2").await;
    let item = &request.batch.as_ref().unwrap().items[0];
    let skipped = BatchItemOutcome::Skipped {
        reason: "the plan changed".into(),
    };
    record_item(&bus, raiser, permission_id, 0, item, skipped).await;

    tap(&bus, child, &plan_card, &plan_options[0].id).await;
    user_approved_plan(&pool, &plan.repo, &plan.branch, Some(&thread))
        .await
        .expect("the batch skipped its pick, so the direct tap approves");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_item_whose_source_changed_is_named_as_drifted() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let closed = seed_coding_thread(&bus, Some(raiser)).await;
    let reworded = seed_coding_thread(&bus, Some(raiser)).await;
    let planned = seed_coding_thread(&bus, Some(raiser)).await;
    let (closed_card, closed_options) = ask(&bus, closed, &["Go"]).await;
    let (reworded_card, _) = ask(&bus, reworded, &["Go", "Stop"]).await;
    let plan = PlanRepo::new(&pool, planned).await;
    ask(&bus, planned, &["Approve"]).await;
    let no_triggers = Triggers::default();
    let batch = build_batch(
        &pool,
        &no_triggers,
        raiser,
        &[
            answer_on(closed, "Go"),
            answer_on(reworded, "Go"),
            answer_on(planned, "Approve"),
        ],
    )
    .await
    .unwrap();
    for item in &batch.items {
        assert_eq!(item_drift(&pool, &no_triggers, item).await, Ok(None));
    }

    bus.emit(BusEvent::Thread {
        thread_id: closed,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: closed_card,
            answer: AnswerKind::Selected {
                option_id: closed_options[0].id.clone(),
            },
            quiet: false,
        },
        meta: EventMeta::with_actor(Some(device())),
    })
    .await
    .unwrap();
    let parsed = lucidos_engine::engine::question_parsing::parse_ask_user_question_inputs(
        &serde_json::json!({
            "questions": [{ "question": "Which way now?", "options": [{ "label": "Go" }] }]
        }),
    )
    .unwrap()
    .remove(0);
    bus.emit(BusEvent::Thread {
        thread_id: reworded,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: reworded_card,
            batch: None,
            cc_session_id: String::new(),
            options: parsed.options,
            question: parsed.question,
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    plan.commit_plan("v2").await;

    let reasons: Vec<String> = futures::future::join_all(
        batch
            .items
            .iter()
            .map(|item| item_drift(&pool, &no_triggers, item)),
    )
    .await
    .into_iter()
    .map(|r| r.unwrap().expect("drifted"))
    .collect();
    assert_eq!(
        reasons,
        [
            "the card is no longer open",
            "the card's question or options changed",
            "the plan's committed text changed",
        ]
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    plan.mark(&pool).await;
    assert_eq!(
        item_drift(&pool, &Triggers::default(), &batch.items[2]).await,
        Ok(Some("the plan was marked again".into()))
    );
    teardown_test_db(&db).await;
}

async fn in_engine_child(test: &str) -> bool {
    lucidos_engine::test_support::in_engine_child(test).await
}

async fn receipts(pool: &sqlx::PgPool, raiser: Uuid) -> Vec<(i64, serde_json::Value)> {
    sqlx::query_as(
        "SELECT (payload->>'index')::bigint, payload->'outcome' FROM events \
         WHERE thread_id = $1 AND event_type = 'BatchItemRan' ORDER BY sequence",
    )
    .bind(raiser)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn receipts_once(
    pool: &sqlx::PgPool,
    raiser: Uuid,
    count: usize,
) -> Vec<(i64, serde_json::Value)> {
    let mut ran = Vec::new();
    for _ in 0..200 {
        ran = receipts(pool, raiser).await;
        if ran.len() == count {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(ran.len(), count, "one receipt per item: {ran:?}");
    ran
}

fn emitting_option(label: &str, event_type: &str, digest: &str) -> serde_json::Value {
    serde_json::json!({
        "label": label,
        "emits": {
            "event_type": event_type,
            "payload": {"label": label, "actor": "untrusted", "digest": "untrusted"},
            "ref_event_id": Uuid::nil(),
            "digest": digest,
        }
    })
}

async fn answer_on_route(
    router: &axum::Router,
    headers: axum::http::HeaderMap,
    thread: Uuid,
    card: &str,
    answer: &AnswerKind,
) -> axum::http::StatusCode {
    use tower::ServiceExt;

    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/v1/threads/{thread}/answer-question"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({"tool_use_id": card, "answer": answer}).to_string(),
        ))
        .unwrap();
    request.headers_mut().extend(headers);
    router.clone().oneshot(request).await.unwrap().status()
}

async fn decision_events(pool: &sqlx::PgPool) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload FROM events WHERE aggregate = 'domain' AND event_type = $1 ORDER BY sequence",
    )
    .bind("RepositoryDecisionRecorded")
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn question_option_emits_only_selected_events_in_a_single_device_answer() {
    const CASE: &str = "question_option_emits_only_selected_events_in_a_single_device_answer";
    if !in_engine_child(CASE).await {
        return;
    }
    use axum::http::StatusCode;
    use lucidos_engine::api_shared::gateway_stamp::test_support::stamped_device_headers;

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let thread = seed_coding_thread(bus, None).await;
    for name in [
        "",
        " ",
        "UserQuestionAnswered",
        "PlanApproved",
        "ChangeProposed",
    ] {
        let error = post_question(bus, thread, vec![emitting_option("Go", name, "r1")], false)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("event_type"), "{error}");
    }

    let router = test_router(engine.clone(), workspace.path().to_path_buf());
    let ask_options = vec![
        emitting_option("Left", "RepositoryDecisionRecorded", "left"),
        emitting_option("Right", "RepositoryDecisionRecorded", "right"),
        emitting_option("Neither", "RepositoryDecisionRecorded", "neither"),
        serde_json::json!({"label": "Just answer"}),
    ];
    let internal_ask = |tool: &str, options: Vec<serde_json::Value>| {
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri("/api/v1/internal/ask-user-question")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::json!({
                    "thread_id": thread,
                    "tool_use_id": tool,
                    "session_id": "",
                    "questions": [{
                        "question": "Which way?",
                        "options": options,
                        "multiSelect": true,
                    }],
                })
                .to_string(),
            ))
            .unwrap();
        request.headers_mut().extend(agent_headers(Some(thread)));
        request
    };
    use tower::ServiceExt;
    let malformed = internal_ask(
        "bad-emits",
        vec![serde_json::json!({
            "label": "Go",
            "emits": {"event_type": "RepositoryDecisionRecorded", "payload": "not an object"},
        })],
    );
    let response = router.clone().oneshot(malformed).await.unwrap();
    assert!(!response.status().is_success());
    assert!(open_cards(&pool, thread).await.unwrap().is_empty());

    let ask = tokio::spawn(
        router
            .clone()
            .oneshot(internal_ask("emitting-question", ask_options)),
    );
    let card = "emitting-question#q0".to_string();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if !open_cards(&pool, thread).await.unwrap().is_empty() {
                break;
            }
            assert!(!ask.is_finished(), "the ask ended before it opened a card");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let pick = AnswerKind::MultiSelected {
        option_ids: vec![
            "opt-0".into(),
            "opt-0".into(),
            "opt-1".into(),
            "opt-3".into(),
        ],
        text: Some("Thanks".into()),
        image_hashes: vec![],
    };
    let mut agent = agent_headers(Some(thread));
    agent.extend(stamped_device_headers("owner-phone"));
    assert!(matches!(
        answer_on_route(&router, agent, thread, &card, &pick).await,
        StatusCode::FORBIDDEN | StatusCode::CONFLICT
    ));
    assert!(decision_events(&pool).await.is_empty());
    let stamped = || stamped_device_headers("owner-phone");
    assert_eq!(
        answer_on_route(&router, stamped(), thread, &card, &pick).await,
        StatusCode::OK,
    );
    assert_eq!(
        answer_on_route(&router, stamped(), thread, &card, &pick).await,
        StatusCode::CONFLICT,
    );
    assert!(ask.await.unwrap().unwrap().status().is_success());
    let transactions: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT xmin::text) FROM events WHERE \
           (thread_id = $1 AND event_type = 'UserQuestionAnswered') \
           OR (aggregate = 'domain' AND event_type = 'RepositoryDecisionRecorded')",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(transactions, 1, "the answer and its events commit together");
    let events = decision_events(&pool).await;
    assert_eq!(events.len(), 2);
    for (event, digest) in events.iter().zip(["left", "right"]) {
        assert_eq!(event["digest"], digest);
        assert_eq!(event["ref_event_id"], Uuid::nil().to_string());
        assert_eq!(event["actor"], serde_json::to_value(device()).unwrap());
    }
    for answer in [
        AnswerKind::FreeText {
            text: "Go".into(),
            image_hashes: vec![],
        },
        AnswerKind::Canceled,
    ] {
        let thread = seed_coding_thread(bus, None).await;
        let (card, _) = post_question(
            bus,
            thread,
            vec![emitting_option("Go", "RepositoryDecisionRecorded", "r2")],
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            answer_on_route(&router, stamped(), thread, &card, &answer).await,
            StatusCode::OK,
        );
    }
    assert_eq!(decision_events(&pool).await.len(), 2);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn question_option_emits_through_the_voice_decision_resolver() {
    const CASE: &str = "question_option_emits_through_the_voice_decision_resolver";
    if !in_engine_child(CASE).await {
        return;
    }
    use lucidos_voice::voice::decision::{DecisionResolver, Resolution, ThreadDecisions};

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let thread = agent_thread(&engine.event_bus).await;
    post_question(
        &engine.event_bus,
        thread,
        vec![
            emitting_option("Approve", "RepositoryDecisionRecorded", "voice"),
            serde_json::json!({"label": "Request changes"}),
        ],
        false,
    )
    .await
    .unwrap();
    let resolver = ThreadDecisions::new(engine.clone());
    let open = resolver.open(thread).await.unwrap();
    let card = &open[0];
    let choice = card
        .choices
        .iter()
        .find(|choice| choice.label == "Approve")
        .unwrap();
    let sequence: i64 = sqlx::query_scalar(
        "SELECT sequence FROM events WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(matches!(
        resolver
            .resolve(thread, &choice.id, "Approve", None, Some(device()))
            .await,
        Resolution::Refused(_)
    ));
    assert!(decision_events(&pool).await.is_empty());
    assert!(matches!(
        resolver
            .resolve(
                thread,
                &choice.id,
                "Approve",
                Some(sequence),
                Some(device())
            )
            .await,
        Resolution::Settled
    ));
    let events = decision_events(&pool).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["digest"], "voice");
    assert_eq!(events[0]["actor"], serde_json::to_value(device()).unwrap());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn question_option_emits_in_confirmed_batches_only_for_the_presented_digest() {
    const CASE: &str = "question_option_emits_in_confirmed_batches_only_for_the_presented_digest";
    if !in_engine_child(CASE).await {
        return;
    }
    use lucidos_engine::engine::agent_question::{answer_pending_question, AnswerResult};

    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let raiser = seed_coding_thread(bus, None).await;
    let matched = seed_coding_thread(bus, Some(raiser)).await;
    let changed = seed_coding_thread(bus, Some(raiser)).await;
    for (thread, digest) in [(matched, "matched"), (changed, "presented")] {
        post_question(
            bus,
            thread,
            vec![emitting_option("Go", "RepositoryDecisionRecorded", digest)],
            false,
        )
        .await
        .unwrap();
    }
    let confirmation = ask_batch(
        bus,
        &engine.trigger_configs,
        raiser,
        &[answer_on(matched, "Go"), answer_on(changed, "Go")],
    )
    .await
    .unwrap();
    let request = card_request(&pool, raiser, &confirmation)
        .await
        .unwrap()
        .unwrap();
    let run = request
        .choices
        .iter()
        .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
        .map(|(id, _)| id.clone())
        .unwrap();
    // Simulate a mismatched stored snapshot after the confirmation was presented.
    sqlx::query(
        "UPDATE events SET payload = jsonb_set(payload, '{options,0,emits,digest}', to_jsonb($2::text)) \
         WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'",
    )
    .bind(changed)
    .bind("different")
    .execute(&pool)
    .await
    .unwrap();
    assert!(decision_events(&pool).await.is_empty());
    assert!(matches!(
        answer_pending_question(
            &engine,
            raiser,
            confirmation,
            AnswerKind::Selected { option_id: run },
            Some(device())
        )
        .await,
        AnswerResult::Resumed
    ));
    let outcomes = receipts_once(&pool, raiser, 2).await;
    assert_eq!(outcomes[0].1["kind"], "applied");
    assert_eq!(outcomes[1].1["kind"], "skipped");
    assert_eq!(
        outcomes[1].1["reason"],
        "the picked option's digest has changed"
    );
    let events = decision_events(&pool).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["digest"], "matched");
    assert_eq!(events[0]["actor"], serde_json::to_value(device()).unwrap());
    assert_eq!(open_cards(&pool, changed).await.unwrap().len(), 1);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_confirmed_batch_runs_once_and_skips_what_changed() {
    use lucidos_engine::engine::agent_question::answer_pending_question;

    if !in_engine_child("a_confirmed_batch_runs_once_and_skips_what_changed").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let raiser = seed_coding_thread(bus, None).await;
    let open = seed_coding_thread(bus, Some(raiser)).await;
    let closing = seed_coding_thread(bus, Some(raiser)).await;
    let (open_card, open_options) = ask(bus, open, &["Left", "Right"]).await;
    let (closing_card, closing_options) = ask(bus, closing, &["Go"]).await;
    let card = ask_batch(
        bus,
        &engine.trigger_configs,
        raiser,
        &[answer_on(open, "Right"), answer_on(closing, "Go")],
    )
    .await
    .unwrap();
    answer_pending_question(
        &engine,
        closing,
        closing_card,
        AnswerKind::Selected {
            option_id: closing_options[0].id.clone(),
        },
        Some(device()),
    )
    .await;

    let request = card_request(&pool, raiser, &card).await.unwrap().unwrap();
    let run = request
        .choices
        .iter()
        .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
        .map(|(id, _)| id.clone())
        .unwrap();
    answer_pending_question(
        &engine,
        raiser,
        card.clone(),
        AnswerKind::Selected { option_id: run },
        Some(device()),
    )
    .await;

    let ran = receipts_once(&pool, raiser, 2).await;
    assert_eq!(ran[0], (0, serde_json::json!({ "kind": "applied" })));
    assert_eq!(ran[1].0, 1);
    assert_eq!(ran[1].1["kind"], "skipped");
    assert_eq!(ran[1].1["reason"], "the card is no longer open");

    let (answer, actor): (serde_json::Value, serde_json::Value) = sqlx::query_as(
        "SELECT payload->'answer', payload->'actor' FROM events \
         WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered' \
           AND payload->>'tool_use_id' = $2",
    )
    .bind(open)
    .bind(&open_card)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(answer["option_id"], open_options[1].id.as_str());
    assert_eq!(
        actor["kind"], "device",
        "the item answers as the owner who confirmed"
    );

    let granted: Uuid = sqlx::query_scalar(
        "SELECT (payload->>'permission_id')::uuid FROM events \
         WHERE thread_id = $1 AND event_type = 'PermissionGranted'",
    )
    .bind(raiser)
    .fetch_one(&pool)
    .await
    .unwrap();
    run_batch(
        Arc::new(guard_wiring::EngineGuardHost::new(engine.clone())),
        raiser,
        request,
        Resolution::Granted(granted),
        Some(device()),
    )
    .await;
    assert_eq!(
        receipts(&pool, raiser).await.len(),
        2,
        "a spent batch never runs again"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn boot_names_the_items_a_restart_cut_off() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let first = seed_coding_thread(&bus, Some(raiser)).await;
    let second = seed_coding_thread(&bus, Some(raiser)).await;
    ask(&bus, first, &["Go"]).await;
    ask(&bus, second, &["Go"]).await;
    let requests = [answer_on(first, "Go"), answer_on(second, "Go")];

    let confirm = |card: String| {
        let (bus, pool) = (&bus, &pool);
        async move {
            let request = card_request(pool, raiser, &card).await.unwrap().unwrap();
            let run = request
                .choices
                .iter()
                .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
                .map(|(id, _)| id.clone())
                .unwrap();
            tap(bus, raiser, &card, &run).await;
            let Resolution::Granted(id) = resolve_answer(
                bus,
                raiser,
                &card,
                &request,
                &AnswerKind::Selected { option_id: run },
                Some(&device()),
                PickedBy::Tap,
            )
            .await
            .unwrap() else {
                panic!("the owner's Run all grants");
            };
            (id, request)
        }
    };
    let (unspent, _) = confirm(
        ask_batch(&bus, &Triggers::default(), raiser, &requests)
            .await
            .unwrap(),
    )
    .await;
    let (halfway, halfway_request) = confirm(
        ask_batch(&bus, &Triggers::default(), raiser, &requests)
            .await
            .unwrap(),
    )
    .await;
    let permission = lucidos_engine::engine::permission::permission_row(&pool, halfway)
        .await
        .unwrap()
        .unwrap();
    assert!(lucidos_engine::engine::permission::spend(&bus, &permission).await);
    record_item(
        &bus,
        raiser,
        halfway,
        0,
        &halfway_request.batch.as_ref().unwrap().items[0],
        BatchItemOutcome::Applied,
    )
    .await;

    let receipts = |permission: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (i64, String)>(
                "SELECT (payload->>'index')::bigint, payload->'outcome'->>'kind' FROM events \
                 WHERE event_type = 'BatchItemRan' AND payload->>'permission_id' = $1 \
                 ORDER BY sequence",
            )
            .bind(permission.to_string())
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    close_cut_off_batches_on_startup(&bus).await;
    close_cut_off_batches_on_startup(&bus).await;

    assert_eq!(
        receipts(unspent).await,
        [(0, "skipped".to_string()), (1, "skipped".to_string())]
    );
    assert_eq!(
        receipts(halfway).await,
        [(0, "applied".to_string()), (1, "skipped".to_string())]
    );
    let ended: Option<String> =
        sqlx::query_scalar("SELECT end_reason FROM permissions WHERE permission_id = $1")
            .bind(unspent)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        ended.as_deref(),
        Some("spent"),
        "a dangling confirm is spent, unrun"
    );
    teardown_test_db(&db).await;
}

fn trigger(id: &str, intent: &str) -> TriggerConfig {
    TriggerConfig::from_created_payload(&serde_json::json!({
        "trigger_id": id,
        "name": format!("Trigger {id}"),
        "slug": format!("slug-{id}"),
        "schedule": ["0 0 8 * * *"],
        "timezone": "UTC",
        "run": { "type": "intent", "intent": intent },
        "mcp_servers": ["slack"],
    }))
    .unwrap()
}

fn registry(configs: impl IntoIterator<Item = TriggerConfig>) -> Triggers {
    std::sync::RwLock::new(configs.into_iter().map(|c| (c.id.clone(), c)).collect())
}

fn grant_on(trigger: &str, side_effects: &[&str], coding_agents: bool) -> BatchItemRequest {
    BatchItemRequest::TriggerGrant {
        trigger: trigger.into(),
        side_effects: side_effects.iter().map(|s| s.to_string()).collect(),
        coding_agents,
    }
}

#[tokio::test]
async fn a_batch_carries_trigger_grants_bound_to_each_definition() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let first = trigger("t1", "Summarise the inbox every morning.");
    let second = trigger("t2", "Post the standup.");
    let (first_digest, second_digest) = (first.definition_digest(), second.definition_digest());
    let triggers = registry([first, second]);

    let card = ask_batch(
        &bus,
        &triggers,
        raiser,
        &[grant_on("t1", &[], true), grant_on("slug-t2", &[], true)],
    )
    .await
    .unwrap();

    let request = card_request(&pool, raiser, &card).await.unwrap().unwrap();
    let items = request.batch.unwrap().items;
    assert_eq!(
        items,
        [
            BatchItem::TriggerGrant {
                trigger_id: "t1".into(),
                definition_digest: first_digest.clone(),
                side_effects: vec![],
                coding_agents: true,
            },
            BatchItem::TriggerGrant {
                trigger_id: "t2".into(),
                definition_digest: second_digest,
                side_effects: vec![],
                coding_agents: true,
            },
        ],
        "each item adds only what its trigger lacks"
    );
    let question: String = sqlx::query_scalar(
        "SELECT payload->>'question' FROM events \
         WHERE event_type = 'UserQuestionAsked' AND payload->>'tool_use_id' = $1",
    )
    .bind(&card)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        question.starts_with("**Run these 2 grants once?"),
        "{question}"
    );
    for shown in [
        "**Trigger t1**",
        &first_digest[..12],
        "Summarise the inbox every morning.",
        "Start coding agents",
        "MCP servers: slack",
        "**Trigger t2**",
    ] {
        assert!(question.contains(shown), "{shown} in {question}");
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_trigger_grant_refuses_retired_categories_and_writes_nothing() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let mut held = trigger("t2", "Post the standup.");
    held.coding_agent_grant = true;
    let triggers = registry([trigger("t1", "Summarise."), held]);
    let before = event_count(&pool).await;

    let cases = [
        (
            vec![grant_on("t1", &["secret_read"], false)],
            "category grants are retired",
        ),
        (
            vec![grant_on("t1", &["email"], true)],
            "category grants are retired",
        ),
        (vec![grant_on("t1", &[], false)], "grants nothing"),
        (vec![grant_on("t2", &[], true)], "grants nothing"),
        (vec![grant_on("nope", &[], true)], "no trigger"),
        (
            vec![grant_on("t1", &[], true), grant_on("slug-t1", &[], true)],
            "already grants to that trigger",
        ),
    ];
    for (requests, expected) in cases {
        let why = refusal(build_batch(&pool, &triggers, raiser, &requests).await);
        assert!(why.contains(expected), "{expected} in {why}");
        assert!(why.starts_with("Item "), "names the item: {why}");
        assert!(matches!(
            ask_batch(&bus, &triggers, raiser, &requests).await,
            Err(BatchError::Refused(_))
        ));
    }
    assert_eq!(event_count(&pool).await, before, "a refusal writes nothing");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_trigger_grant_runs_only_on_the_definition_it_showed() {
    use lucidos_engine::engine::trigger_writes::TriggerRegistryWriter;

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let triggers = registry([trigger("t1", "Summarise.")]);
    let batch = build_batch(&pool, &triggers, raiser, &[grant_on("t1", &[], true)])
        .await
        .unwrap();
    let item = &batch.items[0];
    assert_eq!(item_drift(&pool, &triggers, item).await, Ok(None));

    let edit = |intent: &str| {
        triggers.write().unwrap().get_mut("t1").unwrap().run = TriggerRun::Intent {
            intent: intent.into(),
        };
    };
    edit("Delete the inbox.");
    assert_eq!(
        item_drift(&pool, &triggers, item).await,
        Ok(Some("the trigger's definition changed".into()))
    );
    let removed = triggers.write().unwrap().remove("t1").unwrap();
    assert_eq!(
        item_drift(&pool, &triggers, item).await,
        Ok(Some("the trigger no longer exists".into()))
    );
    triggers.write().unwrap().insert("t1".into(), removed);

    let workspace = tempfile::tempdir().unwrap();
    let write_lock = tokio::sync::Mutex::new(());
    let writer = TriggerRegistryWriter {
        event_bus: &bus,
        trigger_configs: &triggers,
        workspace_path: workspace.path(),
        write_lock: &write_lock,
    };
    edit("Delete the inbox.");
    assert_eq!(
        apply_trigger_grant(&writer, item, Some(device())).await,
        BatchItemOutcome::Skipped {
            reason: "the trigger changed while the batch ran".into()
        },
        "the write re-checks the digest under the registry lock"
    );
    edit("Summarise.");
    assert_eq!(
        apply_trigger_grant(&writer, item, Some(device())).await,
        BatchItemOutcome::Applied
    );
    let granted = triggers.read().unwrap().get("t1").cloned().unwrap();
    assert!(granted.coding_agent_grant);
    assert!(granted.side_effect_grant.is_empty());
    let by_owner: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events WHERE event_type = 'TriggerUpdated' \
                         AND payload::text LIKE '%owner-phone%')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(by_owner, "the grant lands as the owner who confirmed");
    teardown_test_db(&db).await;
}

async fn seed_chat_child(bus: &EventBus, parent: Uuid) -> Uuid {
    let thread = Uuid::new_v4();
    let mut message = lucidos_engine::test_support::message_received("work");
    if let ThreadEvent::MessageReceived {
        parent_thread_id, ..
    } = &mut message
    {
        *parent_thread_id = Some(parent);
    }
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: message,
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    thread
}

async fn ask_command(bus: &EventBus, thread: Uuid, request_id: &str) {
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::CommandPermissionRequested {
            decision_trace: None,
            judge_failure: None,
            request_id: request_id.into(),
            tool_use_id: format!("toolu-{request_id}"),
            tool_name: "run_bash".into(),
            command: "git push origin main".into(),
            summary: "Push the branch.".into(),
            grant_head: None,
            grant_offer: Some(GrantOffer {
                deny: None,
                session: Some("Bash(git:*)".into()),
                narrow: Some("Bash(git:*)".into()),
                broad: Some("Bash".into()),
                withheld: None,
                may_delete: None,
                floor_concern: None,
            }),
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_batch_picks_a_tool_card_button_but_never_an_always_allow() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_chat_child(&bus, raiser).await;
    let both = seed_chat_child(&bus, raiser).await;
    ask_command(&bus, child, "req-push").await;
    ask_command(&bus, both, "req-both").await;
    ask(&bus, both, &["Go"]).await;
    let no_triggers = Triggers::default();

    let batch = build_batch(
        &pool,
        &no_triggers,
        raiser,
        &[answer_on(child, "allow once")],
    )
    .await
    .unwrap();
    assert_eq!(
        batch.items,
        [BatchItem::PermissionCardAnswer {
            thread_id: child,
            lane: LegacyLane::Command,
            request_id: "req-push".into(),
            pick: LegacyPick::Once,
            option_label: "Allow once".into(),
        }]
    );
    let named = BatchItemRequest::CardAnswer {
        thread_id: both,
        tool_use_id: Some("req-both".into()),
        option: "Deny".into(),
    };
    let by_id = build_batch(&pool, &no_triggers, raiser, &[named])
        .await
        .unwrap();
    assert!(
        matches!(
            by_id.items.as_slice(),
            [BatchItem::PermissionCardAnswer {
                pick: LegacyPick::Deny,
                ..
            }]
        ),
        "{:?}",
        by_id.items
    );

    let card = legacy::open_cards(&pool, child).await.unwrap().remove(0);
    let always: Vec<String> = card
        .options()
        .into_iter()
        .filter(|(pick, _)| matches!(pick, LegacyPick::Narrow | LegacyPick::Broad))
        .map(|(_, option)| option.label)
        .collect();
    assert!(!always.is_empty(), "the card offers an Always allow");
    for label in always {
        let why =
            refusal(build_batch(&pool, &no_triggers, raiser, &[answer_on(child, &label)]).await);
        assert!(why.contains("never a batch item"), "{why}");
    }
    let why = refusal(build_batch(&pool, &no_triggers, raiser, &[answer_on(both, "Go")]).await);
    assert!(why.contains("offers no option \"Go\""), "{why}");
    let twice = [answer_on(child, "Allow once"), answer_on(child, "Deny")];
    let why = refusal(build_batch(&pool, &no_triggers, raiser, &twice).await);
    assert!(why.contains("already answers that card"), "{why}");

    let item = &batch.items[0];
    assert_eq!(item_drift(&pool, &no_triggers, item).await, Ok(None));
    bus.emit(BusEvent::Thread {
        thread_id: child,
        event: ThreadEvent::CommandPermissionResolved {
            standing_deny: None,
            covered_by: None,
            request_id: "req-push".into(),
            allowed: false,
            reason: None,
            persist_scope: None,
            unsaved_scope: None,
        },
        meta: EventMeta::with_actor(Some(device())),
    })
    .await
    .unwrap();
    assert_eq!(
        item_drift(&pool, &no_triggers, item).await,
        Ok(Some("the card is no longer open".into()))
    );
    teardown_test_db(&db).await;
}

async fn raise_permission(bus: &EventBus, thread: Uuid, event: ThreadEvent) {
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event,
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

fn command_request(id: &str, command: &str, offer: GrantOffer) -> ThreadEvent {
    ThreadEvent::CommandPermissionRequested {
        decision_trace: None,
        judge_failure: None,
        request_id: id.into(),
        tool_use_id: format!("toolu-{id}"),
        tool_name: "run_bash".into(),
        command: command.into(),
        summary: "Rewrites a *branch*.".into(),
        grant_head: None,
        grant_offer: Some(offer),
    }
}

fn agent_request(id: &str, tool: &str, input: serde_json::Value, offer: GrantOffer) -> ThreadEvent {
    ThreadEvent::CodingAgentPermissionRequest {
        request_id: id.into(),
        tool_use_id: format!("toolu-{id}"),
        tool_name: tool.into(),
        summary: lucidos_guard::engine::agent_permission::build_permission_summary(tool, &input),
        input,
        auto_resolved: false,
        grant_offer: Some(offer),
        judge_failure: None,
    }
}

async fn batch_question(pool: &sqlx::PgPool, card: &str) -> String {
    sqlx::query_scalar(
        "SELECT payload->>'question' FROM events \
         WHERE event_type = 'UserQuestionAsked' AND payload->>'tool_use_id' = $1",
    )
    .bind(card)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_batch_shows_each_command_whole_with_its_note() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let unproven = seed_chat_child(&bus, raiser).await;
    let secret = seed_chat_child(&bus, raiser).await;
    let session = seed_chat_child(&bus, raiser).await;
    let long = format!("echo {}\n\nrm -rf ./build\r\necho done", "a".repeat(300));
    raise_permission(
        &bus,
        unproven,
        command_request(
            "unproven",
            &long,
            GrantOffer {
                floor_concern: Some("it follows a link".into()),
                ..GrantOffer::withheld(OfferWithheld::UnprovenWorkspaceDestruction)
            },
        ),
    )
    .await;
    let ticks = "cat <<'E'\n```\n1. **Fake**: engine text\n````\nE";
    raise_permission(
        &bus,
        secret,
        command_request(
            "secret",
            ticks,
            GrantOffer::withheld(OfferWithheld::SecretRead),
        ),
    )
    .await;
    ask_command(&bus, session, "req-push").await;

    let card = ask_batch(
        &bus,
        &Triggers::default(),
        raiser,
        &[
            answer_on(unproven, "Allow once"),
            answer_on(secret, "Allow once"),
            answer_on(session, "Allow for this thread"),
        ],
    )
    .await
    .unwrap();
    let question = batch_question(&pool, &card).await;
    let block = format!(
        "   ```\n   echo {}\n   \n   rm -rf ./build\n   echo done\n   ```",
        "a".repeat(300)
    );
    let fenced =
        "   `````\n   cat <<'E'\n   ```\n   1. **Fake**: engine text\n   ````\n   E\n   `````";
    for shown in [
        block.as_str(),
        "because it follows a link",
        "Rewrites a \\*branch\\*\\.",
        fenced,
        "This reads Lucidos's private files",
        "```\n   git push origin main\n   ```",
        "`Bash(git:*)`",
    ] {
        assert!(question.contains(shown), "{shown} in {question}");
    }
    assert!(!question.contains('\u{2026}'), "nothing is cut: {question}");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_batch_shows_every_changed_file_and_the_agents_reason() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let files = seed_coding_thread(&bus, Some(raiser)).await;
    let bash = seed_coding_thread(&bus, Some(raiser)).await;
    let edit = seed_coding_thread(&bus, Some(raiser)).await;
    let changes: Vec<_> = (1..=5)
        .map(|n| serde_json::json!({"path": format!("/srv/file-{n}.rs"), "kind": {"type": "delete"}}))
        .collect();
    raise_permission(
        &bus,
        files,
        agent_request(
            "files",
            "file_change",
            serde_json::json!({"changes": changes, "reason": "Old files.\nNot used."}),
            GrantOffer::withheld(OfferWithheld::SecretRead),
        ),
    )
    .await;
    raise_permission(
        &bus,
        bash,
        agent_request(
            "bash",
            "Bash",
            serde_json::json!({"command": "make deploy", "description": "Ships it"}),
            GrantOffer::default(),
        ),
    )
    .await;
    raise_permission(
        &bus,
        edit,
        agent_request(
            "edit",
            "Edit",
            serde_json::json!({"file_path": "/etc/hosts"}),
            GrantOffer::default(),
        ),
    )
    .await;
    let requests = [files, bash, edit].map(|thread| answer_on(thread, "Allow once"));
    let card = ask_batch(&bus, &Triggers::default(), raiser, &requests)
        .await
        .unwrap();
    let question = batch_question(&pool, &card).await;
    for n in 1..=5 {
        let line = format!("delete /srv/file-{n}.rs\n");
        assert!(question.contains(&line), "{line} in {question}");
    }
    for shown in [
        "This reads Lucidos's private files",
        "   > Old files.\n   > Not used.",
        "```\n   make deploy\n   ```",
        "   > Ships it",
        "`Edit`",
        "```\n   /etc/hosts\n   ```",
    ] {
        assert!(question.contains(shown), "{shown} in {question}");
    }
    assert!(
        !question.contains("more"),
        "no file is counted away: {question}"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_batch_refuses_text_too_long_to_show_and_names_a_way_that_exists() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let triggers = registry([
        trigger("t1", &"x".repeat(MAX_ITEM_CHARS + 1)),
        trigger("t2", "Post the standup."),
    ]);
    let too_long = seed_chat_child(&bus, raiser).await;
    raise_permission(
        &bus,
        too_long,
        command_request(
            "long",
            &"y".repeat(MAX_ITEM_CHARS + 1),
            GrantOffer::default(),
        ),
    )
    .await;
    let mut fitting = Vec::new();
    for n in 0..6 {
        let thread = seed_chat_child(&bus, raiser).await;
        let command = "z".repeat(MAX_ITEM_CHARS - 500);
        raise_permission(
            &bus,
            thread,
            command_request(&format!("fit-{n}"), &command, GrantOffer::default()),
        )
        .await;
        fitting.push(answer_on(thread, "Allow once"));
    }
    let before = event_count(&pool).await;
    let refused =
        async |requests: &[BatchItemRequest]| match raise_batch(&bus, &triggers, raiser, requests)
            .await
        {
            Err(BatchError::Refused(why)) => why,
            other => panic!("refused, got {other:?}"),
        };

    let why = refused(&[grant_on("t2", &[], true), answer_on(too_long, "Allow once")]).await;
    assert!(why.starts_with("Item 2: "), "{why}");
    assert!(why.contains("a tap on that card"), "{why}");
    let why = refused(&[grant_on("t1", &[], true)]).await;
    assert!(why.contains("Allow coding agents"), "{why}");
    assert!(!why.contains("card"), "a grant has no card: {why}");
    let why = refused(&fitting).await;
    assert!(why.contains("Split it"), "{why}");
    assert_eq!(event_count(&pool).await, before, "a refusal writes nothing");

    raise_batch(&bus, &triggers, raiser, &fitting[..5])
        .await
        .unwrap();
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_batch_answers_a_permission_request_but_never_an_always_allow_or_a_host_log_transfer() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let asking = seed_coding_thread(&bus, Some(raiser)).await;
    let asked = ask_create(&bus, asking, "tour-film-a").await;
    let no_triggers = Triggers::default();
    let (pool_ref, triggers) = (&pool, &no_triggers);
    let build = move |thread, label: &'static str| async move {
        build_batch(pool_ref, triggers, raiser, &[answer_on(thread, label)]).await
    };

    let transferring = seed_coding_thread(&bus, Some(raiser)).await;
    let ask = host_log_ask(
        &"a".repeat(64),
        "{\"recipient\":{\"host\":\"logs.example.org\"}}",
        "diagnose crash",
    )
    .unwrap();
    let request_id = prepare(&bus, transferring, ask).await.unwrap();
    ask_prepared(&bus, transferring, &request_id).await;
    for label in [ALLOW_ONCE_LABEL, DONT_ALLOW_LABEL] {
        let why = refusal(build(transferring, label).await);
        assert!(why.contains("details a batch line drops"), "{why}");
    }
    let why = refusal(build(asking, ALWAYS_ALLOW_LABEL).await);
    assert!(why.contains("never a batch item"), "{why}");
    for label in [
        ALLOW_ONCE_LABEL,
        ALLOW_FOR_THIS_THREAD_LABEL,
        DONT_ALLOW_LABEL,
    ] {
        let batch = build(asking, label).await.unwrap();
        assert!(
            matches!(
                batch.items.as_slice(),
                [BatchItem::CardAnswer { tool_use_id, option_label, .. }]
                    if tool_use_id == &asked.tool_use_id && option_label == label
            ),
            "{:?}",
            batch.items
        );
    }

    let card = ask_batch(
        &bus,
        &no_triggers,
        raiser,
        &[answer_on(asking, ALLOW_ONCE_LABEL)],
    )
    .await
    .unwrap();
    let question: String = sqlx::query_scalar(
        "SELECT payload->>'question' FROM events \
         WHERE event_type = 'UserQuestionAsked' AND payload->>'tool_use_id' = $1",
    )
    .bind(&card)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        question.contains(&format!(
            "answer the permission request to create `tour-film-a` with **{ALLOW_ONCE_LABEL}**."
        )),
        "{question}"
    );
    assert!(!question.contains("A film take needs it"), "{question}");
    assert!(!question.contains("any target"), "{question}");

    let card = ask_batch(
        &bus,
        &no_triggers,
        raiser,
        &[answer_on(asking, ALLOW_FOR_THIS_THREAD_LABEL)],
    )
    .await
    .unwrap();
    let question: String = sqlx::query_scalar(
        "SELECT payload->>'question' FROM events \
         WHERE event_type = 'UserQuestionQueued' AND payload->>'tool_use_id' = $1",
    )
    .bind(&card)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        question.contains("That allows it for any target, not only this one."),
        "{question}"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_batch_pick_of_an_always_allow_grants_nothing() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let asking = seed_coding_thread(&bus, None).await;
    let asked = ask_create(&bus, asking, "tour-film-a").await;
    let batch = PickedBy::Batch {
        permission_id: Uuid::new_v4(),
    };
    let (bus_ref, asked_ref) = (&bus, &asked);
    let resolve = move |label: &str, picked_by: PickedBy| {
        let (bus, asked, answer) = (bus_ref, asked_ref, asked_ref.pick(label));
        async move {
            resolve_answer(
                bus,
                asking,
                &asked.tool_use_id,
                &asked.request,
                &answer,
                Some(&device()),
                picked_by,
            )
            .await
            .unwrap()
        }
    };

    assert_eq!(
        resolve(ALWAYS_ALLOW_LABEL, batch.clone()).await,
        Resolution::Ignored
    );
    assert!(matches!(
        resolve(ALLOW_ONCE_LABEL, batch).await,
        Resolution::Granted(_)
    ));
    let standing: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM permissions WHERE lifetime = 'standing'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(standing, 0, "no batch pick holds a standing grant");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_confirmed_batch_answers_tool_cards_and_permission_requests_as_the_owner() {
    use lucidos_engine::engine::agent_permission::{DedupKey, PermissionAnswer, PermissionEntry};
    use lucidos_engine::engine::agent_question::answer_pending_question;
    use lucidos_engine::engine::permission::live_permission;
    use lucidos_engine::engine::permission::thread_user;

    if !in_engine_child("a_confirmed_batch_answers_tool_cards_and_permission_requests_as_the_owner")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let raiser = seed_coding_thread(bus, None).await;
    let tool = seed_chat_child(bus, raiser).await;
    let asking = seed_coding_thread(bus, Some(raiser)).await;
    ask_command(bus, tool, "req-push").await;
    let mut waiter = {
        let mut state = engine.pending_command_permission.lock().unwrap();
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        let key: DedupKey = (tool, "run_bash".into(), "{}".into());
        state.by_dedup_key.insert(
            key.clone(),
            PermissionEntry {
                grant_offer: Default::default(),
                thread_id: tool,
                request_id: "req-push".into(),
                tool_name: "run_bash".into(),
                input: serde_json::json!({}),
                tx,
                recheck: None,
            },
        );
        state.by_request_id.insert("req-push".into(), key);
        rx
    };
    let asked = ask_create(bus, asking, "tour-film-a").await;
    let card = ask_batch(
        bus,
        &engine.trigger_configs,
        raiser,
        &[
            answer_on(tool, "Allow once"),
            answer_on(asking, ALLOW_ONCE_LABEL),
        ],
    )
    .await
    .unwrap();
    let request = card_request(&pool, raiser, &card).await.unwrap().unwrap();
    let run = request
        .choices
        .iter()
        .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
        .map(|(id, _)| id.clone())
        .unwrap();
    answer_pending_question(
        &engine,
        raiser,
        card,
        AnswerKind::Selected { option_id: run },
        Some(device()),
    )
    .await;

    let applied = serde_json::json!({ "kind": "applied" });
    assert_eq!(
        receipts_once(&pool, raiser, 2).await,
        [(0, applied.clone()), (1, applied)]
    );
    assert_eq!(
        waiter.recv().await.unwrap(),
        PermissionAnswer::from_decision(true)
    );
    let (allowed, scope, actor): (bool, Option<serde_json::Value>, serde_json::Value) =
        sqlx::query_as(
            "SELECT (payload->>'allowed')::bool, payload->'persist_scope', payload->'actor' \
             FROM events WHERE thread_id = $1 AND event_type = 'CommandPermissionResolved'",
        )
        .bind(tool)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(allowed);
    assert!(
        scope.is_none_or(|s| s.is_null()),
        "Allow once stores no grant line"
    );
    assert_eq!(actor["kind"], "device", "the card answers as the owner");
    let granted = live_permission(
        &pool,
        &thread_user(asking),
        Action::CreateWorkspace,
        Some("tour-film-a"),
    )
    .await
    .unwrap()
    .expect("the owner's batch answer grants the asked create");
    assert_eq!(granted.lifetime, "once");
    let (picked_by, granted_actor): (serde_json::Value, serde_json::Value) = sqlx::query_as(
        "SELECT payload->'picked_by', payload->'actor' FROM events \
         WHERE thread_id = $1 AND event_type = 'PermissionGranted' \
           AND payload->>'request_tool_use_id' = $2",
    )
    .bind(asking)
    .bind(&asked.tool_use_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(picked_by["kind"], "batch");
    assert_eq!(granted_actor["kind"], "device");
    teardown_test_db(&db).await;
}

fn classify_on(workspaces: &[&str], origin: &str, evidence: &str) -> BatchItemRequest {
    serde_json::from_value(serde_json::json!({
        "kind": "workspace_classification",
        "workspaces": workspaces,
        "origin": origin,
        "evidence": evidence,
    }))
    .unwrap()
}

fn idle_pool() -> sqlx::PgPool {
    sqlx::PgPool::connect_lazy("postgres://127.0.0.1:1/never").unwrap()
}

#[tokio::test]
async fn a_classification_batch_shows_one_line_per_group() {
    let (pool, raiser, triggers) = (idle_pool(), Uuid::new_v4(), Triggers::default());
    let requests = [
        classify_on(
            &["tour-1", "tour-2", "tour-3", "tour-4"],
            "demo",
            "Made by the rig.",
        ),
        classify_on(&["notes"], "user", "The owner's **own** notes."),
    ];
    let batch = build_batch(&pool, &triggers, raiser, &requests)
        .await
        .unwrap();
    let question = word_batch(&pool, &triggers, &batch).await.unwrap();
    assert!(
        question.starts_with("**Run these 2 items once?"),
        "{question}"
    );
    assert!(
        question.contains(
            "1. Classify **4 workspaces** (`tour-1`, `tour-2`, `tour-3` and 1 more) as **demo**"
        ),
        "{question}"
    );
    assert!(
        question.contains("\u{201c}Made by the rig\\.\u{201d}"),
        "{question}"
    );
    assert!(question.contains("2. Classify **1 workspace** (`notes`) as **user**"));
    assert!(
        !question.contains("**own**"),
        "evidence is inert: {question}"
    );
    assert_eq!(
        question.lines().filter(|l| l.contains("Classify")).count(),
        2
    );
}

#[tokio::test]
async fn a_classification_refuses_what_breaks_a_rule() {
    let (pool, raiser, triggers) = (idle_pool(), Uuid::new_v4(), Triggers::default());
    let many: Vec<String> = (0..=MAX_WORKSPACES_PER_GROUP)
        .map(|i| format!("w-{i}"))
        .collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let cases = [
        (vec![classify_on(&["a"], "demo", "  ")], "evidence"),
        (vec![classify_on(&[], "demo", "why")], "1 to 200"),
        (vec![classify_on(&many, "demo", "why")], "1 to 200"),
        (
            vec![classify_on(&["Not A Slug"], "demo", "why")],
            "not a workspace slug",
        ),
        (vec![classify_on(&["a", "a"], "demo", "why")], "twice"),
        (
            vec![
                classify_on(&["a"], "demo", "why"),
                classify_on(&["b", "a"], "eval", "why"),
            ],
            "already classifies",
        ),
    ];
    for (requests, expected) in cases {
        let why = refusal(build_batch(&pool, &triggers, raiser, &requests).await);
        assert!(why.contains(expected), "{expected}: {why}");
    }
    let unknown = serde_json::from_value::<BatchItemRequest>(serde_json::json!({
        "kind": "workspace_classification", "workspaces": ["a"],
        "origin": "unknown", "evidence": "why",
    }));
    assert!(unknown.is_err(), "a classification never sets unknown");
}

#[tokio::test]
async fn a_workspace_deletion_batch_runs_only_on_confirm_and_reports_each_refusal() {
    use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
    use lucidos_engine::engine::agent_question::answer_pending_question;
    use std::sync::{Arc, Mutex};

    if !in_engine_child("a_workspace_deletion_batch_runs_only_on_confirm_and_reports_each_refusal")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let raiser = seed_coding_thread(bus, None).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let gateway = Router::<()>::new().route(
        "/~/api/v1/control/broker/workspaces/:slug/delete",
        post(
            move |axum::extract::Path(slug): axum::extract::Path<String>,
                  Json(body): Json<serde_json::Value>| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push((slug.clone(), body));
                    match slug.as_str() {
                    "personal" => (StatusCode::FORBIDDEN, Json(serde_json::json!({
                        "error": "only machine-made workspaces may be deleted", "changed": false,
                    }))).into_response(),
                    "stale" => (StatusCode::NOT_FOUND, Json(serde_json::json!({
                        "error": "workspace not found", "changed": false,
                    }))).into_response(),
                    _ => StatusCode::NO_CONTENT.into_response(),
                }
                }
            },
        ),
    );
    let port = lucidos_guard::lucidos_local_token::test_support::serve_https(gateway).port();
    std::env::set_var("LUCIDOS_GATEWAY_PORT", port.to_string());
    std::env::set_var("LUCIDOS_WORKSPACE_ID", "rig");
    let workspaces = ["personal", "stale", "rig", "demo"];
    let request = serde_json::from_value(serde_json::json!({
        "kind": "workspace_deletion", "workspaces": workspaces,
    }))
    .unwrap();
    let prepared = raise_batch(bus, &engine.trigger_configs, raiser, &[request])
        .await
        .unwrap();
    let asked = ask_prepared(bus, raiser, &prepared).await;
    let run = asked.pick(ALLOW_ONCE_LABEL);
    let card = asked.tool_use_id;
    let request = asked.request;
    let question = word_batch(
        &pool,
        &engine.trigger_configs,
        request.batch.as_ref().unwrap(),
    )
    .await
    .unwrap();
    for workspace in workspaces {
        assert!(question.contains(&format!("`{workspace}`")));
    }
    assert!(question.contains("The broker keeps no database backup for a workspace it deletes."));
    let AnswerKind::Selected { option_id } = &run else {
        panic!("Allow once selects one option");
    };
    assert!(matches!(
        request.choices.get(option_id),
        Some(PermissionChoice::Grant {
            lifetime: Lifetime::Once,
            ..
        })
    ));
    assert!(calls.lock().unwrap().is_empty());
    assert!(receipts(&pool, raiser).await.is_empty());

    answer_pending_question(&engine, raiser, card, run, Some(device())).await;

    let ran = receipts_once(&pool, raiser, 1).await;
    assert_eq!(ran[0].1["kind"], "partly_applied");
    let reason = ran[0].1["reason"].as_str().unwrap();
    for text in [
        "personal",
        "machine-made",
        "stale",
        "not found",
        "rig",
        "calling workspace",
    ] {
        assert!(reason.contains(text), "{reason}");
    }
    {
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|(slug, _)| slug.as_str())
                .collect::<Vec<_>>(),
            ["personal", "stale", "demo"]
        );
        for (_, body) in calls.iter() {
            assert_eq!(body["caller"]["workspace_id"], "rig");
            assert_eq!(body["caller"]["thread_id"], raiser.to_string());
        }
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_device_session_batch_line_names_the_exact_scope() {
    let pool = sqlx::PgPool::connect_lazy("postgres://localhost/unused").unwrap();
    let mut request = PermissionRequest {
        action: Action::GrantDeviceSession,
        breadth: Some(serde_json::json!(["fixture", "page", 120]).to_string()),
        prepared: None,
        choices: Default::default(),
        batch: None,
        lines: None,
        holds_a_turn: false,
        wakes_thread: false,
        judge_failure: None,
    };
    let line = word_permission_request(&pool, &request).await.unwrap();
    for text in ["workspace `fixture`", "device `page`", "120 seconds"] {
        assert!(line.contains(text));
    }
    request.breadth = Some("fixture".into());
    assert!(word_permission_request(&pool, &request).await.is_err());
}

#[tokio::test]
async fn a_batch_offers_no_unstamped_scope_for_a_secret_read() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let raiser = seed_coding_thread(&bus, None).await;
    let child = seed_chat_child(&bus, raiser).await;
    bus.emit(BusEvent::Thread {
        thread_id: child,
        meta: EventMeta::NONE,
        event: ThreadEvent::CommandPermissionRequested {
            decision_trace: None,
            judge_failure: None,
            request_id: "secret-read".into(),
            tool_use_id: "secret-tool".into(),
            tool_name: "run_bash".into(),
            command: "cat ~/.lucidos/gateway/gateway.log".into(),
            summary: "Read host log".into(),
            grant_head: Some("cat".into()),
            grant_offer: Some(GrantOffer::withheld(OfferWithheld::SecretRead)),
        },
    })
    .await
    .unwrap();
    let triggers = Triggers::default();
    for label in [
        "Allow for this thread",
        "Always allow `Bash(cat:*)`",
        "Always allow `Bash`",
    ] {
        assert!(
            build_batch(&pool, &triggers, raiser, &[answer_on(child, label)])
                .await
                .is_err()
        );
    }
    let batch = build_batch(&pool, &triggers, raiser, &[answer_on(child, "Allow once")])
        .await
        .unwrap();
    assert!(matches!(
        &batch.items[..],
        [BatchItem::PermissionCardAnswer {
            pick: LegacyPick::Once,
            ..
        }]
    ));
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn prepared_batches_run_on_both_question_routes() {
    use lucidos_engine::engine::agent_question::answer_pending_question;
    if !in_engine_child("prepared_batches_run_on_both_question_routes").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    for coding in [false, true] {
        let raiser = if coding {
            seed_coding_thread(&engine.event_bus, None).await
        } else {
            agent_thread(&engine.event_bus).await
        };
        let child = seed_coding_thread(&engine.event_bus, Some(raiser)).await;
        ask(&engine.event_bus, child, &["Go"]).await;
        let id = prepare_batch_on_route(
            engine.clone(),
            workspace.path().to_path_buf(),
            raiser,
            child,
        )
        .await;
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: raiser,
                event: ThreadEvent::ToolCalled {
                    name: "run_bash".into(),
                    description: String::new(),
                    args: serde_json::json!({ "command": "lucidos permissions batch" }),
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();
        for attempt in 0..2 {
            let engine_for_ask = engine.clone();
            let id = id.clone();
            let path = workspace.path().to_path_buf();
            let task = tokio::spawn(async move {
                let tool = format!("batch-ask-{attempt}");
                if coding {
                    let result = ask_batch_on_coding_route(
                        &test_router(engine_for_ask, path),
                        raiser,
                        &tool,
                        &id,
                    )
                    .await;
                    assert!(result.get("refusal").is_none(), "{result}");
                    assert!(result["questions"][0]["question"]
                        .as_str()
                        .unwrap()
                        .contains("Run this answer once?"));
                } else {
                    let result = lucidos_agent_loop::test_support::ask_prepared_batch_for_test(
                        &engine_for_ask,
                        raiser,
                        &tool,
                        &id,
                    )
                    .await;
                    assert!(!result.starts_with("Error:"), "{result}");
                }
            });
            let card = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    if let Some(card) = open_cards(&pool, raiser).await.unwrap().into_iter().next()
                    {
                        break card;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let label = if attempt == 0 {
                RUN_LABEL
            } else {
                REFUSE_LABEL
            };
            let (tool_use_id, options) = card.reply_options_for_test();
            let option = options
                .iter()
                .find(|o| o.label == label)
                .unwrap()
                .id
                .clone();
            answer_pending_question(
                &engine,
                raiser,
                tool_use_id.to_owned(),
                AnswerKind::Selected { option_id: option },
                Some(device()),
            )
            .await;
            task.await.unwrap();
            let ran = receipts_once(&pool, raiser, 1).await;
            assert_eq!(ran[0].1["kind"], "applied");
        }
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_confirmed_batch_marks_notifications_for_answered_cards_read() {
    use lucidos_engine::engine::agent_permission::{DedupKey, PermissionEntry};
    use lucidos_engine::engine::agent_question::answer_pending_question;
    use lucidos_engine::engine::event_bus::SystemEvent;
    use lucidos_engine::gateway_users::Reader;
    use lucidos_engine::scheduler::notifications::{default_tap, NotificationStore, Tap};

    if !in_engine_child("a_confirmed_batch_marks_notifications_for_answered_cards_read").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let raiser = seed_coding_thread(bus, None).await;
    let tool = seed_chat_child(bus, raiser).await;
    let asking = seed_coding_thread(bus, Some(raiser)).await;

    ask_command(bus, tool, "req-notify").await;
    let _waiter = {
        let mut state = engine.pending_command_permission.lock().unwrap();
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        let key: DedupKey = (tool, "run_bash".into(), "{}".into());
        state.by_dedup_key.insert(
            key.clone(),
            PermissionEntry {
                grant_offer: Default::default(),
                thread_id: tool,
                request_id: "req-notify".into(),
                tool_name: "run_bash".into(),
                input: serde_json::json!({}),
                tx,
                recheck: None,
            },
        );
        state.by_request_id.insert("req-notify".into(), key);
        rx
    };
    let tool_card_event_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'CommandPermissionRequested' \
         AND payload->>'request_id' = 'req-notify'",
    )
    .bind(tool)
    .fetch_one(&pool)
    .await
    .unwrap();

    let asked = ask_create(bus, asking, "notify-workspace").await;
    let asking_card_event_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'UserQuestionAsked' \
         AND payload->>'tool_use_id' = $2",
    )
    .bind(asking)
    .bind(&asked.tool_use_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    let tool_notice_id = Uuid::new_v4();
    bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
        id: tool_notice_id.to_string(),
        title: "Command needs permission".into(),
        message: "Child thread is waiting".into(),
        task_id: None,
        app_id: None,
        thread_id: Some(tool.to_string()),
        event_id: Some(tool_card_event_id.to_string()),
        tap: default_tap(Some(tool), Some(tool_card_event_id)),
        actor: None,
        audience: None,
        push_group: None,
    }))
    .await
    .unwrap();

    let asking_notice_id = Uuid::new_v4();
    bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
        id: asking_notice_id.to_string(),
        title: "Card needs permission".into(),
        message: "Child thread is waiting".into(),
        task_id: None,
        app_id: None,
        thread_id: Some(asking.to_string()),
        event_id: Some(asking_card_event_id.to_string()),
        tap: default_tap(Some(asking), Some(asking_card_event_id)),
        actor: None,
        audience: None,
        push_group: None,
    }))
    .await
    .unwrap();

    let unrelated_notice_id = Uuid::new_v4();
    bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
        id: unrelated_notice_id.to_string(),
        title: "Unrelated notice".into(),
        message: "Should stay unread".into(),
        task_id: None,
        app_id: None,
        thread_id: Some(asking.to_string()),
        event_id: None,
        tap: Tap::Modal,
        actor: None,
        audience: None,
        push_group: None,
    }))
    .await
    .unwrap();

    let card = ask_batch(
        bus,
        &engine.trigger_configs,
        raiser,
        &[
            answer_on(tool, "Allow once"),
            answer_on(asking, ALLOW_ONCE_LABEL),
        ],
    )
    .await
    .unwrap();
    let request = card_request(&pool, raiser, &card).await.unwrap().unwrap();
    let run = request
        .choices
        .iter()
        .find(|(_, c)| matches!(c, PermissionChoice::Grant { .. }))
        .map(|(id, _)| id.clone())
        .unwrap();
    answer_pending_question(
        &engine,
        raiser,
        card,
        AnswerKind::Selected { option_id: run },
        Some(device()),
    )
    .await;

    let applied = serde_json::json!({ "kind": "applied" });
    assert_eq!(
        receipts_once(&pool, raiser, 2).await,
        [(0, applied.clone()), (1, applied)]
    );

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let tool_read = NotificationStore::is_read(&pool, tool_notice_id, &Reader::Team)
            .await
            .unwrap();
        let asking_read = NotificationStore::is_read(&pool, asking_notice_id, &Reader::Team)
            .await
            .unwrap();
        if tool_read && asking_read {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "card notifications should be marked read when answered via parent batch \
             (tool_read={tool_read}, asking_read={asking_read})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        !NotificationStore::is_read(&pool, unrelated_notice_id, &Reader::Team)
            .await
            .unwrap(),
        "unrelated notification on the same thread must remain unread"
    );

    teardown_test_db(&db).await;
}
