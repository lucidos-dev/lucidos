use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use super::dispatch::{copilot_body_signals, forward_copilot, prepare_call};
use super::vertex::{forward, upstream_url, VertexTarget};
use super::*;
use crate::engine::ContextPurpose;
use crate::llm::github_copilot::{CopilotSessionToken, CopilotTokenError};
use crate::llm::model_registry::{ModelRegistry, ModelRouting, ProviderKind, RouteEntry};
use crate::llm::provider_factory::CopilotSessionAccess;
use crate::models::pi_model_options;
use crate::pi_session_keys::PiWireFamily;

const PROJECT: &str = "example-project";

fn target<'a>(
    registry: &'a ModelRegistry,
    project: &'a str,
    location: &'a str,
) -> VertexTarget<'a> {
    VertexTarget {
        registry,
        project,
        location,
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
                preferred: None,
                vision: true,
                default_effort: None,
                successor: None,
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
    let report = Report {
        admitted: keys.admit(key.value()).unwrap(),
        model: "gemini-4-neon".to_string(),
        provider: ProviderKind::Vertex.into(),
        started: Instant::now(),
        reader: UsageReader::new(false),
        capture: Box::new(move |thread_id, task| {
            recorded
                .lock()
                .unwrap()
                .push((thread_id, task.purpose, task.call));
        }),
    };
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
fn an_event_stream_is_read_for_its_last_running_total_across_any_chunking() {
    let stream = format!(
        "data: {}\r\n\r\ndata: {}\r\n\r\n",
        frame(100, 40, 3, 0),
        frame(100, 40, 9, 6)
    );
    for size in [1, 7, stream.len()] {
        let mut reader = UsageReader::new(true);
        for chunk in stream.as_bytes().chunks(size) {
            reader.read(chunk);
        }
        assert_eq!(reader.finish(), Some(used(100, 40, 15)), "chunks of {size}");
    }
}

#[test]
fn sse_usage_reader_extracts_anthropic_responses_and_completions_usage() {
    // Anthropic Messages: message_start carries input+cache, message_delta carries output
    let mut anthropic = UsageReader::new(true);
    anthropic.read(
        b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":20,\"cache_read_input_tokens\":80,\"cache_creation_input_tokens\":10,\"output_tokens\":1}}}\n\n\
          event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\n\n",
    );
    let got = anthropic.finish().unwrap();
    assert_eq!(got.input_tokens, 110);
    assert_eq!(got.cache_read_tokens, 80);
    assert_eq!(got.cache_creation_tokens, 10);
    assert_eq!(got.output_tokens, 42);

    // OpenAI Responses: response.completed carries response.usage
    let mut responses = UsageReader::new(true);
    responses.read(
        b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":90,\"output_tokens\":25,\"input_tokens_details\":{\"cached_tokens\":30}}}}\n\n",
    );
    assert_eq!(responses.finish(), Some(used(90, 30, 25)));

    // OpenAI Chat Completions: final chunk carries top-level usage
    let mut completions = UsageReader::new(true);
    completions.read(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
          data: {\"choices\":[],\"usage\":{\"prompt_tokens\":60,\"completion_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":15}}}\n\n\
          data: [DONE]\n\n",
    );
    assert_eq!(completions.finish(), Some(used(60, 15, 12)));
}

#[test]
fn a_whole_answer_is_read_for_its_usage_as_an_object_or_a_list() {
    let mut whole = UsageReader::new(false);
    whole.read(frame(50, 0, 4, 1).as_bytes());
    assert_eq!(whole.finish(), Some(used(50, 0, 5)));

    let mut list = UsageReader::new(false);
    list.read(format!("[{},{}]", frame(50, 0, 1, 0), frame(50, 0, 8, 0)).as_bytes());
    assert_eq!(list.finish(), Some(used(50, 0, 8)));
}

#[test]
fn an_answer_with_no_usage_reports_nothing() {
    let mut refused = UsageReader::new(false);
    refused.read(br#"{"error":{"code":429,"message":"quota"}}"#);
    assert_eq!(refused.finish(), None);
    assert_eq!(UsageReader::new(true).finish(), None);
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
        report.reader = UsageReader::new(true);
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
        if bytes > 0 {
            report.reader.last_byte_at = Some(now - Duration::from_secs(2));
        }
        let warning = report.finish(ending, now).expect_err("no usage");
        let owner = warning.render(Destination::Owner);
        assert!(owner.contains("WARNING"), "{owner}");
        assert!(owner.contains("gemini-4-neon"), "{owner}");
        assert!(owner.contains("github-copilot"), "{owner}");
        assert!(owner.contains(label), "{owner}");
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

#[test]
fn a_route_call_with_usage_has_no_no_usage_warning() {
    let keys = PiSessionKeys::default();
    let (mut report, _key, _calls, _) = report_for(&keys);
    report.reader.read(frame(100, 40, 9, 6).as_bytes());
    let usage = report.finish(StreamEnd::UpstreamFinished, Instant::now());
    assert_eq!(usage.ok(), Some(used(100, 40, 15)));
}

#[tokio::test]
async fn a_finished_answer_is_reported_to_the_holder_of_the_key() {
    use futures::StreamExt;
    let keys = PiSessionKeys::default();
    let (mut report, _key, mut calls, orphans) = report_for(&keys);
    report.reader = UsageReader::new(true);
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
    assert_eq!(reported[0].usage, used(100, 40, 15));
    assert!(orphans.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_caller_that_hangs_up_is_still_charged_what_vertex_produced() {
    use futures::StreamExt;
    let keys = PiSessionKeys::default();
    let (mut report, _key, mut calls, _orphans) = report_for(&keys);
    report.reader = UsageReader::new(true);
    let first = format!("data: {}\n\n", frame(100, 0, 3, 0));
    let mut metered = Metered {
        upstream: chunks(&[&first, "data: {\"candidates\":[]}\n\n"]),
        report: Some(report),
    };
    metered.next().await.unwrap().unwrap();
    drop(metered);

    let reported = calls.settled().await;
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].usage, used(100, 0, 3));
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
    assert_eq!(call.usage, used(50, 0, 5));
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
    let report = |model: &str, provider| Report {
        admitted: keys.admit(key.value()).unwrap(),
        model: model.to_owned(),
        provider,
        started: Instant::now() - Duration::from_secs(2),
        reader: UsageReader::new(false),
        capture: capture_on_route(bus.clone()),
    };
    let first = report("test-first", BillingProvider::ClaudeGateway);
    let late = report("test-late", BillingProvider::Vertex);
    let check = |frame: crate::engine::event_bus::EmittedEvent, model, provider, usage| {
        let BusEvent::Thread {
            thread_id: owner,
            event:
                ThreadEvent::ContextCaptured {
                    purpose,
                    model: captured_model,
                    provider: captured_provider,
                    usage: captured_usage,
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
        assert_eq!(captured_usage, Some(usage));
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
        used(41, 0, 7),
    );
    assert!(
        keys.admit(key.value()).is_some(),
        "the copy still holds the key"
    );

    drop(key);
    let _: Vec<_> = Metered {
        upstream: chunks(&[&frame(53, 0, 9, 0)]),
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
    check(
        captured,
        "test-late",
        BillingProvider::Vertex.into(),
        used(53, 0, 9),
    );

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
            vec![
                (ProviderKind::GitHubCopilot, "claude-opus-5.5"),
                (ProviderKind::Anthropic, "claude-opus-5-5"),
            ],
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
    assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(error.message.contains("no supported provider route"));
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
    let registry = crate::llm::model_registry::empty();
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
    let registry = crate::llm::model_registry::empty();
    for row in pi_model_options()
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
    let registry = crate::llm::model_registry::empty();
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

async fn upstream_stub(seen: Arc<Mutex<Seen>>, status: StatusCode) -> String {
    let app = Router::new().route(
        "/v1/model:streamGenerateContent",
        post(move |headers: HeaderMap, body: Bytes| {
            let seen = seen.clone();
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
                (
                    status,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    "data: {\"candidates\":[]}\n\n",
                )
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

#[tokio::test]
async fn copilot_refreshes_once_on_unauthorized_and_preserves_the_final_status() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    let registry = registry_with(vec![(
        "gpt-6.1-sol",
        vec![(ProviderKind::GitHubCopilot, "gpt-6.1-sol")],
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
    let url = upstream_stub(seen.clone(), StatusCode::OK).await;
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
    let url = upstream_stub(seen, StatusCode::TOO_MANY_REQUESTS).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let upstream = forward(&client, &url, "token", Bytes::new()).await.unwrap();
    let keys = PiSessionKeys::default();
    let (report, _key, mut calls, _orphans) = report_for(&keys);
    let response = streamed(upstream, report);
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(response);
    assert!(
        calls.settled().await.is_empty(),
        "a refused call used nothing"
    );
}

struct FlakyResolver {
    lookups: AtomicUsize,
    refused: std::net::SocketAddr,
    live: std::net::SocketAddr,
}

impl reqwest::dns::Resolve for FlakyResolver {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let address = if self.lookups.fetch_add(1, Ordering::SeqCst) < 2 {
            self.refused
        } else {
            self.live
        };
        Box::pin(async move { Ok(Box::new(std::iter::once(address)) as reqwest::dns::Addrs) })
    }
}

#[tokio::test]
async fn vertex_recovers_after_refused_connections() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let refused = listener.local_addr().unwrap();
    let live = serve_on_loopback(Router::new().route("/call", post(|| async { "answer" }))).await;
    drop(listener);
    let resolver = Arc::new(FlakyResolver {
        lookups: AtomicUsize::new(0),
        refused,
        live,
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let refused = forward(
        &client,
        &format!("http://{address}/v1/x"),
        "token",
        Bytes::new(),
    )
    .await;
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
    let context = crate::pi_install::tests::route_context(engine, pool.clone());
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
