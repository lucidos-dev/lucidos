use super::*;
use crate::engine::event_bus::BusEvent;
use crate::engine::thread_events::ThreadEvent;
use crate::test_support::{setup_test_db, teardown_test_db};
use axum::body::Bytes;
use axum::http::header::CONTENT_TYPE;
use axum::http::Method;
use std::time::Duration;

#[test]
fn only_a_model_provider_loses_the_callers_accept_encoding() {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT_ENCODING, "gzip, br".parse().unwrap());
    let mut model = headers.clone();
    prepare_request(Some(Upstream::Builtin(BillingProvider::Openai)), &mut model);
    assert!(model.get(ACCEPT_ENCODING).is_none());
    prepare_request(
        Upstream::direct("https://api.cloudflare.com/client/v4"),
        &mut headers,
    );
    assert_eq!(headers[ACCEPT_ENCODING], "gzip, br");
}

fn origin_headers(token: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        crate::core::subprocess_origin::HEADER_AGENT_ORIGIN_TOKEN,
        token.parse().unwrap(),
    );
    h
}

#[test]
fn only_a_verified_origin_token_names_the_cost_thread() {
    use crate::core::subprocess_origin::{init_agent_origin_secret, mint_agent_origin_token};
    let thread = uuid::Uuid::new_v4();
    init_agent_origin_secret("secret-for-actor-tests".into());
    let token = mint_agent_origin_token(Some(thread), 0, None).expect("the secret is installed");
    let owner = cost_owner(&origin_headers(&token));
    assert_eq!((owner.thread, owner.trigger), (Some(thread), None));
    assert_eq!(
        cost_owner(&origin_headers("forged.00ff")),
        CostOwner::default()
    );
    assert_eq!(cost_owner(&HeaderMap::new()), CostOwner::default());
}

#[test]
fn a_trigger_fires_token_names_the_cost_trigger() {
    use crate::core::subprocess_origin::{init_agent_origin_secret, mint_agent_origin_token};
    init_agent_origin_secret("secret-for-actor-tests".into());
    let token = mint_agent_origin_token(None, 1, Some("trg-hourly")).expect("installed");
    let owner = cost_owner(&origin_headers(&token));
    assert_eq!(owner.thread, None);
    assert_eq!(owner.trigger.as_deref(), Some("trg-hourly"));
}

#[tokio::test]
async fn configured_anthropic_usage_uses_only_the_auth_forwarded_on_the_wire() {
    use axum::http::{HeaderName, HeaderValue};
    use BillingProvider::{Anthropic, AnthropicSubscription};

    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    let mut events = bus.subscribe();
    let thread = uuid::Uuid::new_v4();
    let reply = r#"{"model":"test-model","usage":{"input_tokens":7,"output_tokens":3}}"#;
    let app = axum::Router::new().fallback(move || async move { reply });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let target = Upstream::direct(crate::llm::ANTHROPIC_API_BASE_URL);
    let key = ("x-api-key", "test-key");
    let bearer = ("authorization", "bEaReR test-bearer");
    let basic = ("authorization", "Basic test-basic");
    let cases = [
        (&[][..], &[][..], None),
        (&[], &[key], Some(Anthropic)),
        (&[], &[bearer], Some(AnthropicSubscription)),
        (&[basic], &[bearer], Some(AnthropicSubscription)),
        (&[bearer], &[basic], None),
        (&[key], &[bearer], None),
        (&[], &[key, key], None),
        (&[], &[("authorization", "Bearer")], None),
    ];
    let to_header = |(name, value)| {
        (
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        )
    };
    for (caller, injected, expected) in cases {
        let response = crate::api::proxy::forward_request(
            Method::POST,
            &url,
            &url,
            caller.iter().copied().map(to_header).collect(),
            injected.iter().copied().map(to_header).collect(),
            Bytes::new(),
            crate::api::proxy::Transport::Verified,
            crate::api::proxy_timeout::default_wait(),
            &crate::api::proxy::Attempt::Retrying,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        record_model_call(
            &bus,
            CostOwner {
                thread: Some(thread),
                trigger: None,
            },
            target,
            "/v1/messages",
            b"{}",
            response,
        )
        .await;
        let captured = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        let BusEvent::Thread {
            event: ThreadEvent::ContextCaptured {
                provider, usage, ..
            },
            ..
        } = captured.typed
        else {
            panic!("expected ContextCaptured");
        };
        assert_eq!(provider, Some(expected.map(Into::into).unwrap_or_default()));
        let usage = usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (7, 3));
    }
    server.abort();
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn proxy_persists_known_and_unknown_calls_without_changing_the_reply() {
    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    let mut events = bus.subscribe();
    let thread = uuid::Uuid::new_v4();
    let known = "data: {\"model\":\"served-model\",\"usage\":{\"prompt_tokens\":9}}\n\n";
    let unknown = "data: [DONE]\n\n";
    for (status, path, method, content_type, reply, expected) in [
        (
            StatusCode::OK,
            "/chat/completions",
            Method::POST,
            Some("text/event-stream"),
            known,
            Some(false),
        ),
        (
            StatusCode::OK,
            "/chat/completions",
            Method::POST,
            None,
            known,
            Some(false),
        ),
        (
            StatusCode::OK,
            "/chat/completions",
            Method::POST,
            Some("application/json"),
            known,
            Some(false),
        ),
        (
            StatusCode::OK,
            "/api/v1/chat/completions",
            Method::POST,
            None,
            unknown,
            Some(true),
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            "/chat/completions",
            Method::POST,
            None,
            unknown,
            None,
        ),
        (
            StatusCode::OK,
            "/v1/responses",
            Method::GET,
            None,
            unknown,
            None,
        ),
        (
            StatusCode::OK,
            "/v1/threads/thread-test/messages",
            Method::POST,
            None,
            unknown,
            None,
        ),
        (
            StatusCode::OK,
            "/models/test-model:countTokens",
            Method::POST,
            None,
            unknown,
            None,
        ),
    ] {
        let app = axum::Router::new().fallback(move || async move {
            let mut response = Response::new(Body::from(reply));
            *response.status_mut() = status;
            if let Some(content_type) = content_type {
                response
                    .headers_mut()
                    .insert(CONTENT_TYPE, content_type.parse().unwrap());
            }
            response
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}{path}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let request = Bytes::from_static(br#"{"model":"test-model"}"#);
        let response = crate::api::proxy::forward_request(
            method,
            &url,
            &url,
            HeaderMap::new(),
            Vec::new(),
            request.clone(),
            crate::api::proxy::Transport::Verified,
            crate::api::proxy_timeout::default_wait(),
            &crate::api::proxy::Attempt::Retrying,
        )
        .await;
        server.abort();
        let response = record_model_call(
            &bus,
            CostOwner {
                thread: Some(thread),
                trigger: None,
            },
            Some(Upstream::Builtin(BillingProvider::Openai)),
            path,
            &request,
            response,
        )
        .await;
        assert_eq!(response.status(), status);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|header| header.to_str().ok()),
            content_type
        );
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .as_ref(),
            reply.as_bytes()
        );
        if let Some(unknown) = expected {
            let captured = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap()
                .unwrap();
            let BusEvent::Thread {
                thread_id,
                event:
                    ThreadEvent::ContextCaptured {
                        cost_unknown,
                        usage,
                        model,
                        served_model,
                        ..
                    },
                ..
            } = captured.typed
            else {
                panic!("expected ContextCaptured");
            };
            assert_eq!(thread_id, thread);
            assert_eq!(model, "test-model");
            assert_eq!(cost_unknown, unknown);
            assert_eq!(usage.map(|u| u.input_tokens), (!unknown).then_some(9));
            assert_eq!(
                served_model.as_deref(),
                (!unknown).then_some("served-model")
            );
        }
    }
    let persisted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ContextCaptured'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(persisted, 4);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), events.recv())
            .await
            .is_err(),
        "an unrelated or refused request should not record spend"
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn forward_request_hands_back_a_streamed_upstream_reply_as_one_buffer() {
    use futures::StreamExt;
    let app = axum::Router::new().fallback(|| async {
        let chunks = futures::stream::iter([0u8, 1]).then(|i| async move {
            if i == 1 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Ok::<_, std::io::Error>(Bytes::from(if i == 0 { "ab" } else { "cd" }))
        });
        Body::from_stream(chunks)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/x", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let response = crate::api::proxy::forward_request(
        Method::GET,
        &url,
        &url,
        HeaderMap::new(),
        Vec::new(),
        Bytes::new(),
        crate::api::proxy::Transport::Verified,
        crate::api::proxy_timeout::default_wait(),
        &crate::api::proxy::Attempt::Retrying,
    )
    .await;
    let chunks: Vec<_> = response.into_body().into_data_stream().collect().await;
    server.abort();
    assert_eq!(chunks.len(), 1, "the reply must arrive whole");
    assert_eq!(chunks[0].as_ref().unwrap().as_ref(), b"abcd");
}
