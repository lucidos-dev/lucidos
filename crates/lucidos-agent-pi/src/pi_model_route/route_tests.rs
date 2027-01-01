use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::Value;

use super::dispatch::{
    copilot_body_signals, forward_chatgpt_plan_to, forward_copilot, forward_openai,
    prepare_call as prepare_pinned_call,
};
use super::vertex::{forward, upstream_url, VertexTarget};
use super::*;
use crate::engine::{ApiUsage, ContextPurpose};
use crate::llm::github_copilot::{CopilotSessionToken, CopilotTokenError};
use crate::llm::model_registry::{ModelRegistry, ModelRouting, ProviderKind, RouteEntry};
use crate::llm::model_registry_db::migrated_test_registry;
use crate::llm::openai_wire::{
    prompt_cache_key_of, thread_affinity_key, CLIENT_REQUEST_ID_HEADER, PROMPT_CACHE_KEY_FIELD,
    SESSION_ID_HEADER,
};
use crate::llm::provider_factory::{ChatGptPlanAccess, ChatGptPlanTokens, CopilotSessionAccess};
use crate::models::pi_model_options;
use crate::pi_session_keys::PiWireFamily;
use uuid::Uuid;

fn prepare_call(
    registry: &ModelRegistry,
    configured: &[ProviderKind],
    family: PiWireFamily,
    body: Bytes,
) -> Result<super::dispatch::PreparedCall, Refusal> {
    prepare_pinned_call(registry, configured, family, body, None, None, Uuid::nil())
}

#[test]
fn workspace_override_cannot_redirect_a_pinned_pi_call() {
    let registry = migrated_test_registry();
    let id = "gpt-6.3-astra";
    registry
        .write()
        .unwrap()
        .get_mut(id)
        .unwrap()
        .routes
        .iter_mut()
        .find(|r| r.provider == ProviderKind::OpenAi)
        .unwrap()
        .wire_id = "gpt-6.2-sol".into();
    let call = prepare_pinned_call(
        &registry,
        &[ProviderKind::OpenAi],
        PiWireFamily::OpenAiResponses,
        Bytes::from(json!({"model":id}).to_string()),
        Some(id),
        Some(ProviderKind::OpenAi),
        Uuid::nil(),
    );
    assert_eq!(status_of(call), StatusCode::FORBIDDEN);
}

#[test]
fn approved_route_survives_a_new_chat_preference() {
    let id = "gemini-4-neon";
    let registry = registry_with(vec![(
        id,
        vec![
            (ProviderKind::Vertex, id),
            (ProviderKind::GitHubCopilot, id),
        ],
    )]);
    registry.write().unwrap().get_mut(id).unwrap().preferred = Some(ProviderKind::GitHubCopilot);
    let mut vertex = target(&registry, PROJECT, "global");
    vertex.pinned_model = Some(id);
    vertex.approved = Some(ProviderKind::Vertex);
    assert!(upstream_url(&vertex, &format!("{id}:generateContent"), None).is_ok());
    registry.write().unwrap().get_mut(id).unwrap().preferred = Some(ProviderKind::Vertex);
    let call = prepare_pinned_call(
        &registry,
        &[ProviderKind::Vertex, ProviderKind::GitHubCopilot],
        PiWireFamily::for_provider_model(ProviderKind::GitHubCopilot, id),
        Bytes::from(json!({"model":id}).to_string()),
        Some(id),
        Some(ProviderKind::GitHubCopilot),
        Uuid::nil(),
    )
    .unwrap();
    assert_eq!(call.route.provider, ProviderKind::GitHubCopilot);
}

#[test]
fn retired_model_requires_the_matching_session_pin() {
    let registry = migrated_test_registry();
    let model = "gpt-6.1-sol";
    let body = Bytes::from(json!({"model": model, "input": []}).to_string());
    let call = |pin| {
        prepare_pinned_call(
            &registry,
            &[ProviderKind::OpenAi],
            PiWireFamily::OpenAiResponses,
            body.clone(),
            pin,
            None,
            Uuid::nil(),
        )
    };
    assert_eq!(status_of(call(None)), StatusCode::FORBIDDEN);
    assert_eq!(status_of(call(Some("gpt-6.2-sol"))), StatusCode::FORBIDDEN);
    assert_eq!(call(Some(model)).unwrap().model, model);
}

const PROJECT: &str = "example-project";

fn target<'a>(
    registry: &'a ModelRegistry,
    project: &'a str,
    location: &'a str,
) -> VertexTarget<'a> {
    VertexTarget {
        approved: None,
        registry,
        project,
        location,
        pinned_model: None,
    }
}

fn keyed(key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(KEY_HEADER, HeaderValue::from_str(key).unwrap());
    headers
}

fn anthropic_keyed(key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", HeaderValue::from_str(key).unwrap());
    headers
}

fn bearer_keyed(key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {key}")).unwrap(),
    );
    headers
}

fn status_of<T>(refused: Result<T, Refusal>) -> StatusCode {
    match refused {
        Ok(_) => panic!("the call should be refused"),
        Err(refusal) => refusal.status,
    }
}

fn registry_with(entries: Vec<(&str, Vec<(ProviderKind, &str)>)>) -> ModelRegistry {
    let mut map = HashMap::new();
    for (model, routes) in entries {
        map.insert(
            model.to_string(),
            ModelRouting {
                routes: routes
                    .into_iter()
                    .map(|(provider, wire_id)| RouteEntry::new(provider, wire_id))
                    .collect(),
                vision: true,
                enabled: true,
                is_builtin: true,
                ..ModelRouting::default()
            },
        );
    }
    Arc::new(RwLock::new(map))
}

type Orphans = Arc<Mutex<Vec<(uuid::Uuid, ContextPurpose, RouteCall)>>>;

/// A report for one call under a new key of `keys`, with the orphans it records.
fn report_for(
    keys: &PiSessionKeys,
) -> (
    Report,
    crate::pi_session_keys::PiSessionKey,
    crate::pi_session_keys::RouteCalls,
    Orphans,
) {
    let (key, calls) = keys.mint(uuid::Uuid::new_v4());
    let orphans = Orphans::default();
    let recorded = orphans.clone();
    let report = Report::new(
        keys.admit(key.value()).unwrap(),
        "gemini-4-neon".to_string(),
        ProviderKind::Vertex.into(),
        Box::new(move |thread_id, task| {
            recorded
                .lock()
                .unwrap()
                .push((thread_id, task.purpose, task.call));
        }),
    );
    (report, key, calls, orphans)
}

fn frame(prompt: u32, cached: u32, candidates: u32, thoughts: u32) -> String {
    json!({
        "candidates": [],
        "usageMetadata": {
            "promptTokenCount": prompt,
            "cachedContentTokenCount": cached,
            "candidatesTokenCount": candidates,
            "thoughtsTokenCount": thoughts,
        },
    })
    .to_string()
}

fn used(input_tokens: u32, cache_read_tokens: u32, output_tokens: u32) -> ApiUsage {
    ApiUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        ..ApiUsage::default()
    }
}

fn chunks(parts: &[&str]) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Unpin {
    futures::stream::iter(
        parts
            .iter()
            .map(|part| Ok(Bytes::copy_from_slice(part.as_bytes())))
            .collect::<Vec<_>>(),
    )
}

#[test]
fn a_no_usage_warning_describes_why_the_relay_ended() {
    use lucidos_diagnostic_log::Destination;

    let keys = PiSessionKeys::default();
    for (ending, label) in [
        (StreamEnd::CallerHungUp, "caller hung up"),
        (StreamEnd::UpstreamError, "upstream error"),
        (StreamEnd::UpstreamFinished, "upstream finished"),
    ] {
        let (mut report, _key, _calls, _) = report_for(&keys);
        report.provider = ProviderKind::GitHubCopilot.into();
        report.content_type = Some(HeaderValue::from_static("application/json"));
        let partial = r#"data: {"choices":[{"delta":{},"finish_reason":"error"}]}"#;
        let bytes = if matches!(ending, StreamEnd::UpstreamFinished) {
            let (first, last) = partial.as_bytes().split_at(20);
            report.reader.read(first);
            report.reader.read(last);
            partial.len()
        } else {
            0
        };
        let now = Instant::now();
        report.started = now - Duration::from_secs(9);
        let mut read = std::mem::take(&mut report.reader).finish();
        if bytes > 0 {
            read.last_byte_at = Some(now - Duration::from_secs(2));
        }
        assert_eq!(read.usage, CallUsage::CostUnknown);
        let warning = report.no_usage_warning(&read, &ending, now);
        let owner = warning.render(Destination::Owner);
        assert!(owner.contains("WARNING"), "{owner}");
        assert!(owner.contains("gemini-4-neon"), "{owner}");
        assert!(owner.contains("github-copilot"), "{owner}");
        assert!(owner.contains(label), "{owner}");
        assert!(owner.contains("content_type=application/json"), "{owner}");
        assert!(owner.contains("duration_ms=9000"), "{owner}");
        assert!(owner.contains(&format!("bytes_relayed={bytes}")), "{owner}");
        let idle = if bytes > 0 { 2000 } else { 9000 };
        assert!(owner.contains(&format!("idle_ms={idle}")), "{owner}");
        assert!(
            owner.contains(&format!("finish_reason_error={}", bytes > 0)),
            "{owner}"
        );
    }
}

#[tokio::test]
async fn a_finished_answer_is_reported_to_the_holder_of_the_key() {
    use futures::StreamExt;
    let keys = PiSessionKeys::default();
    let (report, _key, mut calls, orphans) = report_for(&keys);
    let body = format!("data: {}\n\n", frame(100, 40, 9, 6));
    let passed: Vec<_> = Metered {
        upstream: chunks(&[&body]),
        report: Some(report),
    }
    .collect()
    .await;

    assert_eq!(passed.len(), 1, "the answer passes through unchanged");
    assert_eq!(passed[0].as_ref().unwrap(), body.as_bytes());
    let reported = calls.settled().await;
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].model, "gemini-4-neon");
    assert_eq!(reported[0].usage, CallUsage::Known(used(100, 40, 15)));
    assert!(orphans.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_caller_that_hangs_up_is_still_charged_what_vertex_produced() {
    use futures::StreamExt;
    let keys = PiSessionKeys::default();
    let (report, _key, mut calls, _orphans) = report_for(&keys);
    let first = format!("data: {}\n\n", frame(100, 0, 3, 0));
    let mut metered = Metered {
        upstream: chunks(&[&first, "data: {\"candidates\":[]}\n\n"]),
        report: Some(report),
    };
    metered.next().await.unwrap().unwrap();
    drop(metered);

    let reported = calls.settled().await;
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].usage, CallUsage::Known(used(100, 0, 3)));
}

#[tokio::test]
async fn a_call_that_outlives_its_session_is_recorded_by_the_route() {
    use futures::StreamExt;
    let keys = PiSessionKeys::default();
    let (report, key, calls, orphans) = report_for(&keys);
    let thread_id = report.admitted.thread_id();
    drop(calls);
    drop(key);
    let _: Vec<_> = Metered {
        upstream: chunks(&[&frame(50, 0, 4, 1)]),
        report: Some(report),
    }
    .collect()
    .await;

    let orphans = orphans.lock().unwrap();
    assert_eq!(orphans.len(), 1);
    let (owner, purpose, call) = &orphans[0];
    assert_eq!((*owner, *purpose), (thread_id, ContextPurpose::Proxy));
    assert_eq!(call.provider, BillingProvider::Vertex);
    assert_eq!(call.usage, CallUsage::Known(used(50, 0, 5)));
}

#[tokio::test]
async fn side_question_calls_are_captured_before_the_copy_exits_and_if_they_outlive_it() {
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::ThreadEvent;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use futures::StreamExt;

    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    let mut events = bus.subscribe();
    let keys = PiSessionKeys::default();
    let thread_id = uuid::Uuid::new_v4();
    let (key, captures) = keys.mint_side_question(thread_id);
    let report = |model: &str, provider| {
        let mut report = Report::new(
            keys.admit(key.value()).unwrap(),
            model.to_owned(),
            provider,
            capture_on_route(bus.clone()),
        );
        report.started -= Duration::from_secs(2);
        report
    };
    let first = report("test-first", BillingProvider::ClaudeGateway);
    let late = report("test-late", BillingProvider::Vertex);
    let check = |frame: crate::engine::event_bus::EmittedEvent,
                 model,
                 provider,
                 usage: Option<ApiUsage>| {
        let BusEvent::Thread {
            thread_id: owner,
            event:
                ThreadEvent::ContextCaptured {
                    purpose,
                    model: captured_model,
                    provider: captured_provider,
                    usage: captured_usage,
                    cost_unknown,
                    duration_ms,
                    telemetry_owned_by_cli,
                    ..
                },
            ..
        } = frame.typed
        else {
            panic!("expected a call capture");
        };
        assert_eq!(owner, thread_id);
        assert_eq!(purpose, ContextPurpose::SideQuestion);
        assert_eq!(captured_model, model);
        assert_eq!(captured_provider, Some(provider));
        assert_eq!(captured_usage, usage);
        assert_eq!(cost_unknown, usage.is_none());
        assert!(duration_ms.unwrap() >= 2_000);
        assert!(!telemetry_owned_by_cli);
    };
    let _: Vec<_> = Metered {
        upstream: chunks(&[&frame(41, 0, 7, 0)]),
        report: Some(first),
    }
    .collect()
    .await;
    let captured = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    check(
        captured,
        "test-first",
        BillingProvider::ClaudeGateway.into(),
        Some(used(41, 0, 7)),
    );
    assert!(
        keys.admit(key.value()).is_some(),
        "the copy still holds the key"
    );

    drop(key);
    let _: Vec<_> = Metered {
        upstream: chunks(&["data: [DONE]\n\n"]),
        report: Some(late),
    }
    .collect()
    .await;
    captures.settled().await;
    let persisted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ContextCaptured'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(persisted, 2, "settled waits until route captures commit");
    let captured = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    check(captured, "test-late", BillingProvider::Vertex.into(), None);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_refusal_is_answered_in_the_shape_pi_reads() {
    let response = refusal(StatusCode::FORBIDDEN, "Pi does not offer model 'x'").into_response();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body,
        json!({ "error": { "code": 403, "message": "Pi does not offer model 'x'" } })
    );
}

#[test]
fn only_the_key_of_a_running_session_is_let_in_across_all_auth_headers() {
    let keys = PiSessionKeys::default();
    let thread_id = uuid::Uuid::new_v4();
    let (key, _calls) = keys.mint(thread_id);
    let value = key.value().to_string();

    assert_eq!(
        authorize(&keys, &keyed(&value)).unwrap().thread_id(),
        thread_id
    );
    assert_eq!(
        authorize(&keys, &anthropic_keyed(&value))
            .unwrap()
            .thread_id(),
        thread_id
    );
    assert_eq!(
        authorize(&keys, &bearer_keyed(&value)).unwrap().thread_id(),
        thread_id
    );
    assert_eq!(
        status_of(authorize(&keys, &HeaderMap::new())),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(authorize(&keys, &keyed("not-a-key"))),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(authorize(&keys, &anthropic_keyed("not-a-key"))),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(authorize(&keys, &bearer_keyed("not-a-key"))),
        StatusCode::UNAUTHORIZED
    );

    drop(key);
    assert_eq!(
        status_of(authorize(&keys, &keyed(&value))),
        StatusCode::UNAUTHORIZED,
        "a key outlived its session"
    );
}

#[test]
fn prepare_call_enforces_pi_menu_wire_family_and_rewrites_wire_id() {
    let registry = registry_with(vec![
        (
            "claude-opus-5-5",
            vec![(ProviderKind::GitHubCopilot, "claude-opus-5.5")],
        ),
        (
            "gpt-6.1-sol",
            vec![(ProviderKind::GitHubCopilot, "gpt-6.1-sol")],
        ),
        (
            "gemini-4-argon",
            vec![(ProviderKind::GitHubCopilot, "gemini-4-argon")],
        ),
    ]);
    let configured = vec![ProviderKind::GitHubCopilot];

    // Unlisted model is refused with 403 across all wire families.
    for family in [
        PiWireFamily::Anthropic,
        PiWireFamily::OpenAiResponses,
        PiWireFamily::OpenAiCompletions,
    ] {
        let body = Bytes::from(json!({"model": "unlisted-model"}).to_string());
        assert_eq!(
            status_of(prepare_call(&registry, &configured, family, body)),
            StatusCode::FORBIDDEN
        );
    }

    // Claude on Copilot routes to Anthropic and rewrites model to wire_id `claude-opus-5.5`.
    let body = Bytes::from(
        json!({"model": "claude-opus-5-5", "messages": [{"role": "user", "content": "hi"}]})
            .to_string(),
    );
    let prepared = prepare_call(&registry, &configured, PiWireFamily::Anthropic, body).unwrap();
    assert_eq!(prepared.model, "claude-opus-5-5");
    assert_eq!(prepared.route.provider, ProviderKind::GitHubCopilot);
    let rewritten: Value = serde_json::from_slice(&prepared.body).unwrap();
    assert_eq!(rewritten["model"], "claude-opus-5.5");

    // Wrong wire family is refused with 403.
    let body = Bytes::from(json!({"model": "claude-opus-5-5"}).to_string());
    assert_eq!(
        status_of(prepare_call(
            &registry,
            &configured,
            PiWireFamily::OpenAiResponses,
            body
        )),
        StatusCode::FORBIDDEN
    );

    // GPT on Copilot routes to OpenAiResponses.
    let body = Bytes::from(json!({"model": "gpt-6.1-sol", "input": []}).to_string());
    let prepared =
        prepare_call(&registry, &configured, PiWireFamily::OpenAiResponses, body).unwrap();
    assert_eq!(prepared.route.provider, ProviderKind::GitHubCopilot);

    // Gemini on Copilot routes to OpenAiCompletions.
    let body = Bytes::from(json!({"model": "gemini-4-argon", "messages": []}).to_string());
    let prepared = prepare_call(
        &registry,
        &configured,
        PiWireFamily::OpenAiCompletions,
        body,
    )
    .unwrap();
    assert_eq!(prepared.route.provider, ProviderKind::GitHubCopilot);
}

#[test]
fn a_pi_model_without_a_supported_route_is_not_sent_to_vertex() {
    let model = "claude-opus-5-5";
    let registry = registry_with(vec![(model, vec![])]);
    let body = Bytes::from(json!({"model": model}).to_string());
    let Err(error) = prepare_call(
        &registry,
        &[ProviderKind::Vertex],
        PiWireFamily::Anthropic,
        body,
    ) else {
        panic!("a model without supported routes must not be sent");
    };
    assert_eq!(error.status, StatusCode::FORBIDDEN);
    assert!(error.message.contains("does not offer model"));
    assert!(!error.message.contains("Vertex"));
}

#[test]
fn copilot_body_signals_detect_agent_turns_and_images() {
    // Anthropic: user text -> (false, false)
    let user_msg =
        json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]});
    assert_eq!(
        copilot_body_signals(&user_msg, PiWireFamily::Anthropic),
        (false, false)
    );
    // Anthropic: tool_result-only user message with earlier image -> (true, true)
    let tool_msg = json!({"messages": [
        {"role": "user", "content": [{"type": "image", "source": {}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "1"}]}
    ]});
    assert_eq!(
        copilot_body_signals(&tool_msg, PiWireFamily::Anthropic),
        (true, true)
    );
    // OpenAI Responses: function_call_output + input_image -> (true, true)
    let resp_msg = json!({"input": [
        {"role": "user", "content": [{"type": "input_image", "image_url": "data:..."}]},
        {"type": "function_call_output", "call_id": "1", "output": "ok"}
    ]});
    assert_eq!(
        copilot_body_signals(&resp_msg, PiWireFamily::OpenAiResponses),
        (true, true)
    );
    // OpenAI Completions: tool role + image_url -> (true, true)
    let comp_msg = json!({"messages": [
        {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:..."}}]},
        {"role": "tool", "content": "ok"}
    ]});
    assert_eq!(
        copilot_body_signals(&comp_msg, PiWireFamily::OpenAiCompletions),
        (true, true)
    );
}

#[test]
fn claude_on_vertex_uses_anthropic_wire_family_and_keeps_mid_session_stability() {
    let registry = registry_with(vec![
        (
            "claude-haiku-5-5",
            vec![
                (ProviderKind::GitHubCopilot, "claude-haiku-5.5"),
                (ProviderKind::Vertex, "claude-haiku-5-5"),
            ],
        ),
        (
            "gemini-4-neon",
            vec![
                (ProviderKind::GitHubCopilot, "gemini-4-neon"),
                (ProviderKind::Vertex, "gemini-4-neon"),
            ],
        ),
    ]);
    let vertex_only = vec![ProviderKind::Vertex];
    let body = Bytes::from(
        serde_json::to_vec(&json!({
            "model": "claude-haiku-5-5",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap(),
    );
    let prepared = prepare_call(
        &registry,
        &vertex_only,
        PiWireFamily::Anthropic,
        body.clone(),
    )
    .unwrap();
    assert_eq!(prepared.route.provider, ProviderKind::Vertex);

    let both = vec![ProviderKind::GitHubCopilot, ProviderKind::Vertex];
    let fallback = prepare_call(
        &registry,
        &both,
        PiWireFamily::Anthropic,
        Bytes::from(
            serde_json::to_vec(&json!({
                "model": "claude-haiku-5-5",
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .unwrap(),
        ),
    )
    .unwrap();
    assert_eq!(fallback.route.provider, ProviderKind::GitHubCopilot);

    let gemini_body = Bytes::from(
        serde_json::to_vec(&json!({
            "model": "gemini-4-neon",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap(),
    );
    let mid_session_vertex =
        prepare_call(&registry, &both, PiWireFamily::Vertex, gemini_body).unwrap();
    assert_eq!(mid_session_vertex.route.provider, ProviderKind::Vertex);
}

#[test]
fn pi_effort_vocabulary_stays_within_pi_accepted_thinking_levels() {
    let vocab = crate::models::pi_effort_vocabulary();
    assert!(!vocab.contains(&"none"), "pi rejects --thinking none");
    assert!(!vocab.contains(&"max"), "pi rejects --thinking max");
    assert!(vocab.contains(&"high"));
}

#[test]
fn a_gemini_4_call_goes_to_the_global_location_whatever_the_region() {
    let registry = migrated_test_registry();
    for location in ["global", "europe-west1", "eu"] {
        let (model, url) = upstream_url(
            &target(&registry, PROJECT, location),
            "gemini-4-neon:streamGenerateContent",
            Some("alt=sse"),
        )
        .unwrap();
        assert_eq!(model, "gemini-4-neon");
        assert_eq!(
            url,
            "https://aiplatform.googleapis.com/v1/projects/example-project/locations/global\
             /publishers/google/models/gemini-4-neon:streamGenerateContent?alt=sse",
            "{location}"
        );
    }
}

#[test]
fn every_gemini_model_on_the_pi_menu_has_a_vertex_url() {
    let registry = migrated_test_registry();
    for row in pi_model_options(&registry)
        .iter()
        .filter(|row| row.value.starts_with("gemini-"))
    {
        let call = format!("{}:{}", row.value, llm_vertex::GENERATE_CONTENT);
        let (_, url) = upstream_url(&target(&registry, PROJECT, "global"), &call, None).unwrap();
        assert!(url.ends_with(&call), "{url}");
    }
}

#[test]
fn a_call_outside_the_pi_menu_is_refused() {
    let registry = migrated_test_registry();
    let at = target(&registry, PROJECT, "global");
    for (call, status) in [
        (
            "gemini-4-unlisted:streamGenerateContent",
            StatusCode::FORBIDDEN,
        ),
        (
            "claude-opus-5-5:streamGenerateContent",
            StatusCode::FORBIDDEN,
        ),
        ("gemini-4-neon:countTokens", StatusCode::BAD_REQUEST),
        ("gemini-4-neon:predict", StatusCode::BAD_REQUEST),
        ("gemini-4-neon", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(status_of(upstream_url(&at, call, None)), status, "{call}");
    }
    assert_eq!(
        status_of(upstream_url(
            &target(&registry, "", "global"),
            "gemini-4-neon:streamGenerateContent",
            None
        )),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[derive(Default)]
struct Seen {
    authorization: Option<String>,
    key: Option<String>,
    body: Vec<u8>,
}

async fn upstream_stub(
    seen: Arc<Mutex<Seen>>,
    status: StatusCode,
    content_type: Option<&'static str>,
    reply: Vec<u8>,
) -> String {
    let app = Router::new().route(
        "/v1/model:streamGenerateContent",
        post(move |headers: HeaderMap, body: Bytes| {
            let seen = seen.clone();
            let reply = reply.clone();
            async move {
                let text = |name: &str| {
                    headers
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_string)
                };
                *seen.lock().unwrap() = Seen {
                    authorization: text("authorization"),
                    key: text(KEY_HEADER),
                    body: body.to_vec(),
                };
                let mut answer = Response::new(Body::from(reply));
                *answer.status_mut() = status;
                if let Some(content_type) = content_type {
                    answer
                        .headers_mut()
                        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
                }
                answer
            }
        }),
    );
    let address = serve_on_loopback(app).await;
    format!("http://{address}/v1/model:streamGenerateContent?alt=sse")
}

async fn serve_on_loopback(app: Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

struct CopilotTestSession {
    base_url: String,
    refreshes: AtomicUsize,
}

#[async_trait::async_trait]
impl CopilotSessionAccess for CopilotTestSession {
    async fn get_session_token(
        &self,
        _: &sqlx::PgPool,
    ) -> Result<CopilotSessionToken, CopilotTokenError> {
        Ok(CopilotSessionToken {
            token: format!("fixture-session-{}", self.refreshes.load(Ordering::SeqCst)),
            api_base_url: self.base_url.clone(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(10),
        })
    }

    async fn invalidate(&self) {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
    }
}

struct PlanTestTokens;

#[async_trait::async_trait]
impl ChatGptPlanTokens for PlanTestTokens {
    async fn access_token(&self) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok("fixture-plan-token".into())
    }

    async fn after_rejection(
        &self,
        _: &str,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        panic!("the loopback server accepts the fixture plan token")
    }
}

#[tokio::test]
async fn pi_responses_affinity_follows_the_admitted_thread_only_on_direct_openai() {
    let model = "gpt-6.2-sol";
    let providers = [
        ProviderKind::ChatGptPlan,
        ProviderKind::OpenAi,
        ProviderKind::GitHubCopilot,
    ];
    let registry = registry_with(vec![(
        model,
        providers.into_iter().map(|p| (p, model)).collect(),
    )]);
    let family = PiWireFamily::OpenAiResponses;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new().route(
        "/responses",
        axum::routing::post({
            let seen = seen.clone();
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                seen.lock().unwrap().push((headers, body));
                async { StatusCode::OK }
            }
        }),
    );
    let address = serve_on_loopback(app).await;
    let base = format!("http://{address}");
    let plan = ChatGptPlanAccess {
        tokens: Arc::new(PlanTestTokens),
        pause: Arc::new(crate::llm::chatgpt_plan_pause::LimitPause::unannounced()),
    };
    let copilot = CopilotTestSession {
        base_url: base.clone(),
        refreshes: AtomicUsize::new(0),
    };
    let keys = PiSessionKeys::default();
    let thread = Uuid::new_v4();
    let other = Uuid::new_v4();
    for provider in providers {
        for (thread_id, has_client_key) in [(thread, true), (thread, false), (other, true)] {
            // A new process may hold a new key for the same thread.
            let (session, _calls) = keys.mint(thread_id);
            let mut headers = HeaderMap::new();
            headers.insert(KEY_HEADER, session.value().parse().unwrap());
            for header in [SESSION_ID_HEADER, CLIENT_REQUEST_ID_HEADER] {
                headers.insert(header, HeaderValue::from_static("client-supplied"));
            }
            let admitted = authorize(&keys, &headers).unwrap();
            let content = thread_id.to_string();
            let mut body = json!({"model": model, "input": [{"role":"user", "content":content}]});
            if has_client_key {
                body[PROMPT_CACHE_KEY_FIELD] = json!("client-supplied");
            }
            let prepared = prepare_pinned_call(
                &registry,
                &[provider],
                family,
                Bytes::from(body.to_string()),
                admitted.pinned_model(),
                admitted.approved_route_provider(),
                admitted.thread_id(),
            )
            .unwrap();
            let response = match provider {
                ProviderKind::ChatGptPlan => {
                    forward_chatgpt_plan_to(&client, &base, &plan, &prepared, None).await
                }
                ProviderKind::OpenAi => {
                    forward_openai(&client, &base, "fixture-api-key", family, &prepared, None).await
                }
                ProviderKind::GitHubCopilot => {
                    forward_copilot(
                        &client,
                        &pool,
                        Some(&copilot),
                        family,
                        &headers,
                        &prepared,
                        None,
                    )
                    .await
                }
                _ => unreachable!(),
            }
            .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let (sent_headers, sent_body) = seen.lock().unwrap().pop().unwrap();
            assert!(!sent_headers.contains_key(KEY_HEADER));
            if provider == ProviderKind::GitHubCopilot {
                assert!(!sent_headers.contains_key(SESSION_ID_HEADER));
                assert!(!sent_headers.contains_key(CLIENT_REQUEST_ID_HEADER));
                assert_eq!(sent_body, body);
            } else {
                let key = prompt_cache_key_of(&sent_body).expect("direct Responses cache key");
                assert_eq!(key, thread_affinity_key(thread_id));
                assert!(!key.contains(&thread_id.to_string()));
                assert!(!key.contains(&thread_id.simple().to_string()));
                assert_eq!(sent_headers[SESSION_ID_HEADER], key);
                assert_eq!(sent_headers[CLIENT_REQUEST_ID_HEADER], key);
                body[PROMPT_CACHE_KEY_FIELD] = json!(key);
                assert_eq!(sent_body, body);
            }
        }
    }
}

#[tokio::test]
async fn copilot_refreshes_once_on_unauthorized_and_preserves_the_final_status() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    let registry = registry_with(vec![(
        "gpt-6.1-sol",
        vec![
            (ProviderKind::GitHubCopilot, "gpt-6.1-sol"),
            (ProviderKind::OpenAi, "gpt-6.1-sol"),
        ],
    )]);
    let family = PiWireFamily::OpenAiResponses;
    let prepared = prepare_call(
        &registry,
        &[ProviderKind::GitHubCopilot],
        family,
        Bytes::from_static(br#"{"model":"gpt-6.1-sol","input":[]}"#),
    )
    .unwrap();

    for (statuses, expected_status) in [
        (
            vec![StatusCode::UNAUTHORIZED, StatusCode::OK],
            StatusCode::OK,
        ),
        (
            vec![StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED],
            StatusCode::UNAUTHORIZED,
        ),
        (
            vec![StatusCode::TOO_MANY_REQUESTS],
            StatusCode::TOO_MANY_REQUESTS,
        ),
    ] {
        let expected_requests = statuses.len();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().route(
            "/responses",
            axum::routing::post({
                let seen = seen.clone();
                move |headers: HeaderMap| {
                    let mut seen = seen.lock().unwrap();
                    let status = statuses[seen.len()];
                    seen.push(headers[header::AUTHORIZATION].to_str().unwrap().to_owned());
                    async move { status }
                }
            }),
        );
        let address = serve_on_loopback(app).await;
        let cache = CopilotTestSession {
            base_url: format!("http://{address}"),
            refreshes: AtomicUsize::new(0),
        };
        let response = forward_copilot(
            &client,
            &pool,
            Some(&cache),
            family,
            &HeaderMap::new(),
            &prepared,
            None,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), expected_status);
        assert_eq!(
            cache.refreshes.load(Ordering::SeqCst),
            expected_requests - 1
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), expected_requests);
        for (index, authorization) in seen.iter().enumerate() {
            assert_eq!(authorization, &format!("Bearer fixture-session-{index}"));
        }
    }
}

#[tokio::test]
async fn a_call_is_forwarded_under_the_workspace_credential_and_streamed_back() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let url = upstream_stub(
        seen.clone(),
        StatusCode::OK,
        Some("text/event-stream"),
        b"data: {\"candidates\":[]}\n\n".to_vec(),
    )
    .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let upstream = forward(
        &client,
        &url,
        "workspace-token",
        Bytes::from_static(b"{\"contents\":[]}"),
    )
    .await
    .unwrap();
    let keys = PiSessionKeys::default();
    let (report, _key, _calls, _orphans) = report_for(&keys);
    let response = streamed(upstream, report);

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"data: {\"candidates\":[]}\n\n");

    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.authorization.as_deref(),
        Some("Bearer workspace-token")
    );
    assert_eq!(seen.key, None, "the session key must stop at the engine");
    assert_eq!(seen.body, b"{\"contents\":[]}");
}

#[tokio::test]
async fn a_refusal_from_vertex_reaches_pi_as_it_came() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let reply = b"data: {\"error\":\"quota\"}\n\n";
    let url = upstream_stub(
        seen,
        StatusCode::TOO_MANY_REQUESTS,
        Some("text/event-stream"),
        reply.to_vec(),
    )
    .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let upstream = forward(&client, &url, "token", Bytes::new()).await.unwrap();
    let keys = PiSessionKeys::default();
    let (report, _key, mut calls, _orphans) = report_for(&keys);
    let response = streamed(upstream, report);
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .as_ref(),
        reply
    );
    assert!(
        calls.settled().await.is_empty(),
        "a refused call used nothing"
    );
}

#[tokio::test]
async fn usage_follows_the_stream_body_not_the_headers() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for content_type in [Some("text/event-stream"), None, Some("application/json")] {
        let reply = format!("data: {}\n\n", frame(50, 0, 4, 1)).into_bytes();
        let url = upstream_stub(Arc::default(), StatusCode::OK, content_type, reply.clone()).await;
        let upstream = forward(&client, &url, "token", Bytes::new()).await.unwrap();
        let keys = PiSessionKeys::default();
        let (report, _key, mut calls, _orphans) = report_for(&keys);
        let response = streamed(upstream, report);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .as_ref(),
            reply.as_slice()
        );
        let calls = calls.settled().await;
        assert_eq!(calls.len(), 1, "content_type={content_type:?}");
        assert_eq!(calls[0].usage, CallUsage::Known(used(50, 0, 5)));
    }
}

#[tokio::test]
async fn a_finished_answer_with_no_usage_is_reported_to_the_holder() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply = b"data: {\"candidates\":[]}\n\n";
    let url = upstream_stub(Arc::default(), StatusCode::OK, None, reply.to_vec()).await;
    let upstream = forward(&client, &url, "token", Bytes::new()).await.unwrap();
    let keys = PiSessionKeys::default();
    let (report, _key, mut calls, _orphans) = report_for(&keys);
    let response = streamed(upstream, report);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .as_ref(),
        reply
    );
    let calls = calls.settled().await;
    assert_eq!(calls.len(), 1, "unknown cost must not drop the call");
    assert_eq!(calls[0].usage, CallUsage::CostUnknown);
}

struct FlakyResolver {
    lookups: AtomicUsize,
    live: Option<std::net::SocketAddr>,
}

impl reqwest::dns::Resolve for FlakyResolver {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let address = if self.lookups.fetch_add(1, Ordering::SeqCst) < 2 {
            None
        } else {
            self.live
        };
        Box::pin(async move {
            let address = address
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::ConnectionRefused))?;
            Ok(Box::new(std::iter::once(address)) as reqwest::dns::Addrs)
        })
    }
}

#[tokio::test]
async fn vertex_recovers_after_refused_connections() {
    let live = serve_on_loopback(Router::new().route("/call", post(|| async { "answer" }))).await;
    let resolver = Arc::new(FlakyResolver {
        lookups: AtomicUsize::new(0),
        live: Some(live),
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(resolver.clone())
        .build()
        .unwrap();

    let upstream = forward(&client, "http://vertex.test/call", "token", Bytes::new())
        .await
        .unwrap();
    assert_eq!(upstream.text().await.unwrap(), "answer");
    assert_eq!(resolver.lookups.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn vertex_passes_through_gateway_timeout_without_replay() {
    let calls = Arc::new(AtomicUsize::new(0));
    let address = serve_on_loopback(Router::new().route(
        "/call",
        post({
            let calls = calls.clone();
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (StatusCode::GATEWAY_TIMEOUT, "upstream timed out")
            }
        }),
    ))
    .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let upstream = forward(
        &client,
        &format!("http://{address}/call"),
        "token",
        Bytes::new(),
    )
    .await
    .unwrap();
    assert_eq!(upstream.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(upstream.text().await.unwrap(), "upstream timed out");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unreachable_vertex_is_a_bad_gateway() {
    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(FlakyResolver {
            lookups: AtomicUsize::new(0),
            live: None,
        }))
        .build()
        .unwrap();
    let refused = forward(&client, "http://vertex.test/v1/x", "token", Bytes::new()).await;
    assert_eq!(status_of(refused), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn a_vertex_that_never_answers_is_a_gateway_timeout() {
    let app = Router::new().route("/v1/x", post(std::future::pending::<()>));
    let address = serve_on_loopback(app).await;
    let client = upstream_client(Duration::from_millis(200))
        .no_proxy()
        .build()
        .unwrap();
    let refused = forward(
        &client,
        &format!("http://{address}/v1/x"),
        "token",
        Bytes::new(),
    )
    .await;
    assert_eq!(status_of(refused), StatusCode::GATEWAY_TIMEOUT);
}

/// Over HTTP, as pi calls the route: the engine must end a broken answer as broken.
#[tokio::test]
async fn a_vertex_stream_that_goes_silent_breaks_the_answer_off_for_its_caller() {
    use futures::StreamExt;
    const FIRST: &str = "data: {\"candidates\":[]}\n\n";
    let calls = Arc::new(AtomicUsize::new(0));
    let vertex = Router::new().route(
        "/v1/model:streamGenerateContent",
        post({
            let calls = calls.clone();
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let frames = futures::stream::once(async { Ok::<_, std::io::Error>(FIRST) })
                    .chain(futures::stream::pending());
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(frames),
                )
            }
        }),
    );
    let url = format!(
        "http://{}/v1/model:streamGenerateContent?alt=sse",
        serve_on_loopback(vertex).await
    );
    let client = upstream_client(Duration::from_secs(1))
        .no_proxy()
        .build()
        .unwrap();
    let route = Router::new().route(
        "/call",
        post(move || async move {
            let upstream = forward(&client, &url, "token", Bytes::new()).await.unwrap();
            let (report, _key, _calls, _orphans) = report_for(&PiSessionKeys::default());
            streamed(upstream, report)
        }),
    );
    let engine = serve_on_loopback(route).await;

    let caller = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut answer = caller
        .post(format!("http://{engine}/call"))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        answer.chunk().await.unwrap().as_deref(),
        Some(FIRST.as_bytes())
    );
    assert!(
        answer.chunk().await.is_err(),
        "a silent Vertex must never read as an answer that ended"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_router_serves_the_routes_the_gate_exempts() {
    use crate::test_support::{
        boot_mock_engine_with_host, in_engine_child, setup_test_db, teardown_test_db,
    };
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    if !in_engine_child("pi_model_route::tests::the_router_serves_the_routes_the_gate_exempts")
        .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine_with_host(
        &db,
        std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let context = AgentRouteContext {
        engine,
        pool: pool.clone(),
        vertex_fallback_cache: std::sync::Arc::default(),
    };
    let app = router(context, PiSessionKeys::default());
    for route in crate::pi_session_keys::ALL_CALL_ROUTES {
        let response = app
            .clone()
            .oneshot(
                Request::post(route.replace(":call", "example:generateContent"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{route}");
    }
    drop(app);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn admitted_call_verify_approved_billing_enforces_pinned_model_and_provider_fail_closed() {
    use crate::llm::billing_provider::BillingProvider;

    let keys = PiSessionKeys::default();
    let thread_id = uuid::Uuid::new_v4();

    // Unpinned key accepts any model/provider (backward-compatible for unit tests).
    let (unpinned, _calls) = keys.mint(thread_id);
    let admitted = keys.admit(unpinned.value()).expect("admitted");
    assert!(admitted
        .verify_approved_billing("gemini-3.8-flash", BillingProvider::Vertex)
        .is_ok());

    // Key pinned to (model, billing_provider) enforces exact match on both.
    let (pinned, _calls2) = keys.mint(thread_id);
    pinned.pin_model("gemini-3.8-flash");
    pinned.pin_billing_provider(BillingProvider::Vertex);
    let admitted = keys.admit(pinned.value()).expect("admitted");
    assert_eq!(
        admitted.approved_billing_provider(),
        Some(BillingProvider::Vertex)
    );
    assert!(admitted
        .verify_approved_billing("gemini-3.8-flash", BillingProvider::Vertex)
        .is_ok());
    assert!(
        admitted
            .verify_approved_billing("gemini-3.8-flash", BillingProvider::XAi)
            .is_err(),
        "mismatched billing provider must fail closed"
    );
    assert!(
        admitted
            .verify_approved_billing("gemini-3.8-flash", BillingProvider::GithubCopilot)
            .is_err(),
        "plan vs metered drift must fail closed"
    );
    assert!(
        admitted
            .verify_approved_billing("grok-4.6", BillingProvider::Vertex)
            .is_err(),
        "mismatched model must fail closed"
    );

    // Side-question keys also enforce the billing pin.
    let (sq_key, _captures) = keys.mint_side_question(thread_id);
    sq_key.pin_model("claude-opus-5-5");
    sq_key.pin_billing_provider(BillingProvider::AnthropicSubscription);
    let sq_admitted = keys.admit(sq_key.value()).expect("admitted");
    assert!(sq_admitted
        .verify_approved_billing("claude-opus-5-5", BillingProvider::AnthropicSubscription)
        .is_ok());
    assert!(
        sq_admitted
            .verify_approved_billing("claude-opus-5-5", BillingProvider::Anthropic)
            .is_err(),
        "subscription-to-API-key drift must fail closed on side questions too"
    );
}

#[tokio::test]
async fn a_request_that_cannot_be_built_is_not_an_unreachable_model() {
    use crate::engine::model_reachability::{model_is_unreachable, PI_ROUTE_UNREACHABLE};
    let request = reqwest::Client::new()
        .get("http://127.0.0.1:9/")
        .header("bad header", "value");
    let Err(refused) = super::dispatch::send_upstream(ProviderKind::OpenAi, request).await else {
        panic!("a request with an invalid header name was sent");
    };
    assert!(
        !refused.message.contains(PI_ROUTE_UNREACHABLE),
        "{}",
        refused.message
    );
    assert!(
        !model_is_unreachable(&refused.message, None),
        "{}",
        refused.message
    );
}

#[tokio::test]
async fn a_url_that_says_certificate_does_not_make_a_refusal_a_certificate_failure() {
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let refused = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!(
            "http://127.0.0.1:{closed_port}/certificate-test/v1"
        ))
        .send()
        .await
        .expect_err("nothing listens on the released port");
    assert!(refused.is_connect(), "{refused}");
    assert!(!super::dispatch::names_a_certificate(&refused), "{refused}");
}
