use crate::llm::model_registry::{ModelRegistry, ModelRouting, RouteEntry};
use crate::llm::provider::{LlmResponse, Message, MessageContent, ModelSelection};
use crate::llm::{
    AnthropicProvider, LlmProvider, ModelNotServed, OpenAiProvider, ProviderKind, RoutingBackends,
    RoutingProvider, VertexProvider,
};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

use concrete_lineage::lineage_router;

struct NoTokens;

#[async_trait::async_trait]
impl crate::llm::claude_gateway::GatewayAccess for NoTokens {
    async fn bearer(&self) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Err("not signed in".into())
    }

    async fn renew_rejected(
        &self,
        _rejected: &str,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.bearer().await
    }

    async fn managed_settings(
        &self,
    ) -> Result<
        Option<crate::llm::claude_gateway::gateway_managed_settings::GatewayManagedSettings>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        Err("not signed in".into())
    }
}

fn gateway_only_router() -> RoutingProvider {
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "claude-opus-5-5".to_string(),
        ModelRouting {
            routes: vec![
                RouteEntry::new(ProviderKind::Vertex, "claude-opus-5-5"),
                RouteEntry::new(ProviderKind::Anthropic, "claude-opus-5-5"),
                RouteEntry::new(ProviderKind::ClaudeGateway, "claude-opus-5-5"),
            ],
            ..ModelRouting::default()
        },
    )])));
    let gateway = AnthropicProvider::claude_gateway(
        crate::llm::provider_factory::GatewayOrigin::parse("https://gateway.example").unwrap(),
        Arc::new(NoTokens),
        "claude-opus-5-5".to_string(),
    )
    .expect("build the gateway provider");
    RoutingProvider::new(
        RoutingBackends {
            claude_gateway: Some(Arc::new(gateway)),
            ..RoutingBackends::default()
        },
        registry,
        "claude-opus-5-5".to_string(),
    )
}

#[test]
fn a_claude_model_runs_on_the_gateway_and_a_pin_elsewhere_is_refused() {
    let router = gateway_only_router();
    assert_eq!(
        router.configured_providers(),
        Some(vec![ProviderKind::ClaudeGateway])
    );
    let route = router
        .route_for("claude-opus-5-5", None)
        .expect("the gateway serves it");
    assert_eq!(route.provider, ProviderKind::ClaudeGateway);
    let Err(err) = router.route_for("claude-opus-5-5", Some(ProviderKind::Anthropic)) else {
        panic!("a pin to an unconfigured backend must refuse");
    };
    assert!(err.to_string().contains("Anthropic credential"), "{err}");
}

#[test]
fn a_pinned_provider_is_honoured_or_refused_but_never_substituted() {
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "claude-opus-5".to_string(),
        ModelRouting {
            routes: vec![
                RouteEntry::new(ProviderKind::Vertex, "claude-opus-5"),
                RouteEntry::new(ProviderKind::Anthropic, "claude-opus-5"),
            ],
            ..ModelRouting::default()
        },
    )])));
    let router = RoutingProvider::new(
        RoutingBackends {
            anthropic: Some(Arc::new(
                AnthropicProvider::new(
                    crate::llm::AnthropicAuth::ApiKey("k".to_string()),
                    "claude-opus-5".to_string(),
                )
                .expect("build the anthropic provider"),
            )),
            ..RoutingBackends::default()
        },
        registry,
        "claude-opus-5".to_string(),
    );

    let route = router
        .route_for("claude-opus-5", None)
        .expect("anthropic serves it");
    assert_eq!(route.provider, ProviderKind::Anthropic);

    let Err(err) = router.route_for("claude-opus-5", Some(ProviderKind::Vertex)) else {
        panic!("a pin to an unconfigured backend must refuse");
    };
    assert!(err.to_string().contains("Vertex AI"), "{err}");

    let resolved = crate::core::ResolvedModelSelection {
        model: Some("claude-opus-5".to_string()),
        reasoning_effort: None,
        provider: Some("vertex".to_string()),
    };
    let refused = futures::executor::block_on(router.chat(
        vec![],
        vec![],
        resolved.as_selection(),
        None,
        None,
        crate::llm::metered::CallToken::for_test(),
    ));
    let Err(err) = refused else {
        panic!("a turn pinned to an unconfigured backend must refuse");
    };
    assert!(err.to_string().contains("Vertex AI"), "{err}");
}

#[tokio::test]
async fn the_attempt_cap_crosses_the_router_to_the_leaf() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let local = OpenAiProvider::new_with_base_url(
        crate::llm::ProviderKind::OpenAi,
        String::new(),
        "local-model".to_string(),
        &format!("http://{addr}/v1"),
        Vec::new(),
        true,
    )
    .expect("build the local provider");
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "local-model".to_string(),
        ModelRouting::single(ProviderKind::Local, "local-model"),
    )])));
    let router = RoutingProvider::new(
        RoutingBackends {
            local: Some(Arc::new(local)),
            ..RoutingBackends::default()
        },
        registry,
        "local-model".to_string(),
    );
    let cap = std::time::Duration::from_millis(100);
    let call = router.chat(
        vec![],
        vec![],
        ModelSelection::model("local-model").with_attempt_timeout(Some(cap)),
        None,
        None,
        crate::llm::metered::CallToken::for_test(),
    );
    let backoff: std::time::Duration = (1..=crate::llm::MAX_RETRIES)
        .map(|attempt| crate::llm::retry_delay(attempt, 1))
        .sum();
    let bound = backoff + std::time::Duration::from_secs(10);
    let outcome = tokio::time::timeout(bound, call)
        .await
        .expect("each attempt must end at the cap, not the header bound");
    assert!(outcome.is_err(), "the backend never answers");
}

async fn answering_backend(
    status: &'static str,
    body: &'static str,
) -> (OpenAiProvider, Arc<std::sync::atomic::AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut request = [0u8; 16 * 1024];
            let _ = stream.read(&mut request).await;
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    let provider = OpenAiProvider::new_with_base_url(
        crate::llm::ProviderKind::OpenAi,
        "k".to_string(),
        "unused".to_string(),
        &format!("http://{addr}/v1"),
        Vec::new(),
        true,
    )
    .expect("build the stub provider");
    (provider, hits)
}

#[tokio::test]
async fn the_response_names_the_route_that_served_it() {
    let (local, _hits) = answering_backend(
        "200 OK",
        concat!(
            r#"data: {"choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}],"#,
            r#""usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
            "\n\ndata: [DONE]\n\n"
        ),
    )
    .await;
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "local-model".to_string(),
        ModelRouting::single(ProviderKind::Local, "local-model"),
    )])));
    let router = RoutingProvider::new(
        RoutingBackends {
            local: Some(Arc::new(local)),
            ..RoutingBackends::default()
        },
        registry,
        "local-model".to_string(),
    );
    let response = router
        .chat(
            vec![],
            vec![],
            ModelSelection::model("local-model"),
            None,
            None,
            crate::llm::metered::CallToken::for_test(),
        )
        .await
        .expect("the backend answers");
    assert_eq!(response.provider, Some(ProviderKind::Local));
    assert!(
        response.prefill.is_none(),
        "a local model cannot be prefilled"
    );
}

#[tokio::test]
async fn a_requested_ttl_survives_only_on_a_route_that_honours_it() {
    const MODEL: &str = "anthropic/claude-opus-5-5";
    for (kind, kept) in [
        (ProviderKind::OpenRouter, true),
        (ProviderKind::Local, false),
        (ProviderKind::OpenAi, false),
    ] {
        let (backend, _hits) = answering_backend(
            "200 OK",
            concat!(
                r#"data: {"choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}],"#,
                r#""usage":{"prompt_tokens":900,"completion_tokens":1,"#,
                r#""prompt_tokens_details":{"cached_tokens":0,"cache_write_tokens":880}}}"#,
                "\n\ndata: [DONE]\n\n"
            ),
        )
        .await;
        let mut backends = RoutingBackends::default();
        match kind {
            ProviderKind::OpenRouter => backends.openrouter = Some(Arc::new(backend)),
            ProviderKind::Local => backends.local = Some(Arc::new(backend)),
            _ => backends.openai = Some(Arc::new(backend)),
        }
        let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
            MODEL.to_string(),
            ModelRouting::single(kind, MODEL),
        )])));
        let router = RoutingProvider::new(backends, registry, MODEL.to_string());
        let response = router
            .chat(
                vec![crate::llm::Message {
                    role: "user".to_string(),
                    content: crate::llm::MessageContent::Text("hello".to_string()),
                }],
                vec![],
                ModelSelection::model(MODEL),
                Some("system"),
                None,
                crate::llm::metered::CallToken::for_test(),
            )
            .await
            .expect("the backend answers");
        let expected = kept.then_some(crate::llm::cache_lifetime::CacheLifetime::FiveMinutes);
        assert_eq!(
            response.usage.and_then(|u| u.cache_creation_requested_ttl),
            expected,
            "{kind:?}"
        );
    }
}

fn prefill_body(provider: Option<ProviderKind>) -> crate::llm::prefill::PrefillBody {
    crate::llm::prefill::PrefillBody {
        provider,
        model: "local-model".to_string(),
        reasoning_effort: None,
        stable_prefix_fingerprint: None,
        output_cap: Some(0),
        reply: crate::llm::prefill::ReplyShape::Json,
        wire_model: "local-model".to_string(),
        betas: Vec::new(),
        body: std::sync::Arc::from(&b"{}"[..]),
    }
}

#[tokio::test]
async fn a_beat_goes_only_to_the_backend_that_served_its_turn() {
    let (local, hits) = answering_backend("200 OK", "{}").await;
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::new()));
    let router = RoutingProvider::new(
        RoutingBackends {
            local: Some(Arc::new(local)),
            ..RoutingBackends::default()
        },
        registry,
        "local-model".to_string(),
    );
    let beat = |provider| {
        let router = &router;
        async move {
            router
                .prefill(
                    &prefill_body(provider),
                    crate::llm::metered::CallToken::for_test(),
                )
                .await
                .expect_err("no beat lands here")
                .to_string()
        }
    };
    assert!(beat(None).await.contains("cannot prefill"));
    assert_eq!(
        beat(Some(ProviderKind::Vertex)).await,
        lucidos_engine::llm::routing::unconfigured_message(ProviderKind::Vertex)
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(beat(Some(ProviderKind::Local))
        .await
        .contains("no usage block"));
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

async fn recording_openai() -> (OpenAiProvider, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (sent, bodies) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = vec![0u8; 256 * 1024];
            let n = stream.read(&mut request).await.unwrap_or(0);
            let _ = sent.send(String::from_utf8_lossy(&request[..n]).to_string());
            let body = r#"{"error":{"message":"refused for the test"}}"#;
            let reply = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    let openai = OpenAiProvider::new_with_base_url(
        crate::llm::ProviderKind::OpenAi,
        "k".to_string(),
        "unused".to_string(),
        &format!("http://{addr}/v1"),
        Vec::new(),
        false,
    )
    .expect("build the stub provider");
    (openai, bodies)
}

fn message_with_an_image() -> Message {
    Message {
        role: "user".to_string(),
        content: crate::llm::MessageContent::Blocks(vec![
            crate::llm::ContentBlock::Text {
                text: "what is in this picture?".to_string(),
            },
            crate::llm::ContentBlock::Image {
                source_type: "base64".to_string(),
                media_type: "image/png".to_string(),
                data: "iVBORw0KGgo".to_string(),
            },
        ]),
    }
}

async fn body_sent(
    router: &RoutingProvider,
    bodies: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    model: &str,
) -> String {
    let outcome = router
        .chat(
            vec![message_with_an_image()],
            vec![],
            ModelSelection::model(model),
            None,
            None,
            crate::llm::metered::CallToken::for_test(),
        )
        .await;
    assert!(outcome.is_err(), "the backend refuses");
    bodies.recv().await.expect("the leaf sent a request")
}

async fn vision_router(
    rows: &[(&str, bool, Option<&str>)],
) -> (
    RoutingProvider,
    tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    let (openai, bodies) = recording_openai().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(
        rows.iter()
            .map(|(id, vision, successor)| {
                let routing = ModelRouting {
                    vision: *vision,
                    successor: successor.map(str::to_string),
                    ..ModelRouting::single(ProviderKind::OpenAi, *id)
                };
                (id.to_string(), routing)
            })
            .collect::<HashMap<_, _>>(),
    ));
    let router = RoutingProvider::new(
        RoutingBackends {
            openai: Some(Arc::new(openai)),
            ..RoutingBackends::default()
        },
        registry,
        "gpt-4.1".to_string(),
    );
    (router, bodies)
}

fn carries_the_image(request: &str) -> bool {
    request.contains(r#""type":"image_url""#) && request.contains("iVBORw0KGgo")
}

#[tokio::test]
async fn only_a_text_only_row_has_its_images_withheld() {
    let (router, mut bodies) = vision_router(&[
        ("gpt-4.1-looker", true, None),
        ("gpt-4.1-text", false, None),
    ])
    .await;
    for model in ["gpt-4.1-looker", "gpt-4.1"] {
        let request = body_sent(&router, &mut bodies, model).await;
        assert!(carries_the_image(&request), "{model}: {request}");
        assert!(!request.contains("Image not sent"), "{model}: {request}");
    }
    let request = body_sent(&router, &mut bodies, "gpt-4.1-text").await;
    assert!(!request.contains("image_url"), "{request}");
    assert!(!request.contains("iVBORw0KGgo"), "{request}");
    assert!(
        request.contains("[Image not sent: gpt-4.1-text does not read images."),
        "{request}"
    );
    assert!(
        request.contains("what is in this picture?"),
        "the text around the image survives: {request}"
    );
}

#[tokio::test]
async fn the_gate_reads_the_successor_not_the_retired_id() {
    let (router, mut bodies) = vision_router(&[
        ("gpt-4.1-old-text", false, Some("gpt-4.1-new-looker")),
        ("gpt-4.1-new-looker", true, None),
        ("gpt-4.1-old-looker", true, Some("gpt-4.1-new-text")),
        ("gpt-4.1-new-text", false, None),
    ])
    .await;
    let request = body_sent(&router, &mut bodies, "gpt-4.1-old-text").await;
    assert!(carries_the_image(&request), "{request}");
    let request = body_sent(&router, &mut bodies, "gpt-4.1-old-looker").await;
    assert!(!carries_the_image(&request), "{request}");
    assert!(
        request.contains("gpt-4.1-new-text does not read images"),
        "{request}"
    );
}

#[tokio::test]
async fn the_service_tier_and_cache_mode_cross_the_router_to_the_leaf() {
    let (openai, mut bodies) = recording_openai().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "gpt-6.1-sol".to_string(),
        ModelRouting::single(ProviderKind::OpenAi, "gpt-6.1-sol"),
    )])));
    let router = RoutingProvider::new(
        RoutingBackends {
            openai: Some(Arc::new(openai)),
            ..RoutingBackends::default()
        },
        registry,
        "gpt-6.1-sol".to_string(),
    );
    let outcome = router
        .chat(
            vec![Message {
                role: "user".to_string(),
                content: crate::llm::MessageContent::Text("hi".to_string()),
            }],
            vec![],
            ModelSelection::model("gpt-6.1-sol")
                .with_service_tier(Some(crate::llm::ServiceTier::Flex))
                .with_cache_mode(crate::llm::CacheMode::Explicit),
            None,
            None,
            crate::llm::metered::CallToken::for_test(),
        )
        .await;
    assert!(outcome.is_err(), "the backend refuses");
    let request = bodies.recv().await.expect("the leaf sent a request");
    assert!(request.contains(r#""service_tier":"flex""#), "{request}");
    assert!(
        request.contains(r#""prompt_cache_options":{"mode":"explicit"}"#),
        "{request}"
    );
}

#[tokio::test]
async fn a_not_served_model_never_moves_to_the_next_route() {
    let (openrouter, refused) = answering_backend(
        "404 Not Found",
        r#"{"error":{"message":"No endpoints found for vendor/some-chat.","code":404}}"#,
    )
    .await;
    let (local, untouched) = answering_backend("200 OK", "{}").await;
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "some-model".to_string(),
        ModelRouting {
            routes: vec![
                RouteEntry::new(ProviderKind::OpenRouter, "vendor/some-chat"),
                RouteEntry::new(ProviderKind::Local, "some-model"),
            ],
            ..ModelRouting::default()
        },
    )])));
    let router = RoutingProvider::new(
        RoutingBackends {
            openrouter: Some(Arc::new(openrouter)),
            local: Some(Arc::new(local)),
            ..RoutingBackends::default()
        },
        registry,
        "some-model".to_string(),
    );
    let err = router
        .chat(
            vec![],
            vec![],
            ModelSelection::model("some-model"),
            None,
            None,
            crate::llm::metered::CallToken::for_test(),
        )
        .await
        .expect_err("the first route refused the model");
    assert!(err.is::<crate::llm::ModelNotServed>(), "{err}");
    assert_eq!(refused.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(untouched.load(std::sync::atomic::Ordering::SeqCst), 0);
}

async fn chat_on(
    router: &RoutingProvider,
    selection: ModelSelection<'_>,
) -> Result<LlmResponse, BoxError> {
    let message = Message {
        role: "user".to_string(),
        content: MessageContent::Text("hi".to_string()),
    };
    router
        .chat(
            vec![message],
            vec![],
            selection,
            None,
            None,
            crate::llm::metered::CallToken::for_test(),
        )
        .await
}

fn requests(seen: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
    seen.lock().unwrap().clone()
}

#[tokio::test]
async fn a_refused_successor_falls_back_within_the_call_and_is_then_skipped() {
    let (router, seen) = lineage_router(&["new"]).await;
    chat_on(&router, ModelSelection::model("old"))
        .await
        .expect("the retired model serves the retry");
    assert_eq!(requests(&seen), ["new", "old"]);
    chat_on(&router, ModelSelection::model("old"))
        .await
        .expect("the retired model serves");
    assert_eq!(requests(&seen), ["new", "old", "old"]);
    assert!(router
        .not_served_ledger()
        .expect("the router keeps a ledger")
        .refused(ProviderKind::Local, "new"));
}

#[tokio::test]
async fn a_reachable_successor_still_wins() {
    let (router, seen) = lineage_router(&[]).await;
    chat_on(&router, ModelSelection::model("old"))
        .await
        .expect("the successor serves");
    assert_eq!(requests(&seen), ["new"]);
}

#[tokio::test]
async fn only_a_stored_pick_steps_back() {
    let (router, seen) = lineage_router(&["new"]).await;
    let default = ModelSelection::model("new")
        .with_generation_rule(crate::llm::model_registry::GenerationRule::NamedOrNewer);
    let err = chat_on(&router, default)
        .await
        .expect_err("a default does not step back");
    let refusal = err
        .downcast_ref::<ModelNotServed>()
        .expect("the refusal stays typed");
    assert_eq!(refusal.refusal(), Some((ProviderKind::Local, "new")));
    assert_eq!(requests(&seen), ["new"]);
    chat_on(&router, ModelSelection::model("new"))
        .await
        .expect("the stored pick steps back to the retired model");
    assert_eq!(requests(&seen), ["new", "old"]);
}

#[tokio::test]
async fn a_call_retries_at_most_once() {
    let (router, seen) = lineage_router(&["new", "old"]).await;
    let err = chat_on(&router, ModelSelection::model("old"))
        .await
        .expect_err("nothing in the lineage serves");
    let refusal = err
        .downcast_ref::<ModelNotServed>()
        .expect("the refusal stays typed");
    assert_eq!(refusal.refusal(), Some((ProviderKind::Local, "old")));
    assert_eq!(requests(&seen), ["new", "old"]);
}

#[tokio::test]
async fn a_pinned_call_never_reaches_another_version() {
    let (router, seen) = lineage_router(&["new"]).await;
    let pinned = |model| ModelSelection::model(model).with_pinned_model(Some("new"));
    let refused = crate::llm::not_served::GenerationStepRefused {
        pinned: "new".to_string(),
        next: "old".to_string(),
    };
    for _ in 0..2 {
        let err = chat_on(&router, pinned("new"))
            .await
            .expect_err("only the earlier version serves");
        assert_eq!(err.downcast_ref(), Some(&refused));
    }
    assert_eq!(requests(&seen), ["new"], "the earlier version saw nothing");
}

#[tokio::test]
async fn a_pinned_call_with_no_other_version_stays_not_served() {
    let (router, _) = lineage_router(&["new", "old"]).await;
    let _ = chat_on(&router, ModelSelection::model("old")).await;
    let err = chat_on(
        &router,
        ModelSelection::model("old").with_pinned_model(Some("new")),
    )
    .await
    .expect_err("nothing in the lineage serves");
    assert!(err.is::<ModelNotServed>(), "{err}");
}

#[test]
fn a_retired_model_is_sent_as_its_successor() {
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([
        (
            "gemini-3.5-flash".to_string(),
            ModelRouting {
                successor: Some("gemini-3.8-flash".to_string()),
                ..ModelRouting::single(ProviderKind::Vertex, "gemini-3.5-flash")
            },
        ),
        (
            "gemini-3.8-flash".to_string(),
            ModelRouting::single(ProviderKind::Vertex, "gemini-3.8-flash"),
        ),
    ])));
    let router = RoutingProvider::new(
        RoutingBackends {
            vertex: Some(Arc::new(
                VertexProvider::new("my-project".into(), "eu".into(), "gemini-3.8-flash".into())
                    .expect("build the vertex provider"),
            )),
            ..RoutingBackends::default()
        },
        registry,
        "claude-opus-5".to_string(),
    );
    let selection = ModelSelection::model("gemini-3.5-flash").with_effort(Some("none"));
    let (model, route) = router
        .model_and_route_for_test(&selection)
        .expect("vertex serves it");
    assert_eq!(model, "gemini-3.8-flash");
    assert_eq!(route.wire_id, "gemini-3.8-flash");
    assert_eq!(router.effort_sent(&selection).as_deref(), Some("low"));
}

#[test]
fn the_route_decides_the_id_on_the_wire() {
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "claude-opus-5-5".to_string(),
        ModelRouting {
            routes: vec![RouteEntry::new(
                ProviderKind::OpenRouter,
                "anthropic/claude-opus-5-5",
            )],
            ..ModelRouting::default()
        },
    )])));
    let router = RoutingProvider::new(
        RoutingBackends {
            openrouter: Some(Arc::new(
                OpenAiProvider::new_with_base_url(
                    crate::llm::ProviderKind::OpenAi,
                    "k".to_string(),
                    "x".to_string(),
                    crate::llm::OPENROUTER_BASE_URL,
                    Vec::new(),
                    true,
                )
                .expect("build the openrouter provider"),
            )),
            ..RoutingBackends::default()
        },
        registry,
        "claude-opus-5-5".to_string(),
    );
    let route = router
        .route_for("claude-opus-5-5", None)
        .expect("openrouter serves it");
    assert_eq!(route.wire_id, "anthropic/claude-opus-5-5");
    assert_eq!(
        router.effort_for_route("claude-opus-5-5", &route, Some("xhigh")),
        Some("high")
    );
}

#[test]
fn the_effort_sent_is_the_routed_one() {
    let local = OpenAiProvider::new_with_base_url(
        crate::llm::ProviderKind::OpenAi,
        String::new(),
        "local-model".to_string(),
        "http://127.0.0.1:9/v1",
        Vec::new(),
        true,
    )
    .expect("build the local provider");
    let mut row = ModelRouting::single(ProviderKind::Local, "local-model");
    row.default_effort = Some("medium");
    let registry: ModelRegistry = Arc::new(RwLock::new(HashMap::from([(
        "local-model".to_string(),
        row,
    )])));
    let router = RoutingProvider::new(
        RoutingBackends {
            local: Some(Arc::new(local)),
            ..RoutingBackends::default()
        },
        registry,
        "local-model".to_string(),
    );
    let sent = |effort| router.effort_sent(&ModelSelection::default().with_effort(effort));
    assert_eq!(sent(None).as_deref(), Some("medium"));
    assert_eq!(sent(Some("max")).as_deref(), Some("high"));
}

#[cfg(test)]
mod concrete_lineage {
    use super::*;
    use crate::llm::OpenAiProvider;

    pub(crate) async fn lineage_backend(
        refused: &'static [&'static str],
    ) -> (OpenAiProvider, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = vec![0u8; 64 * 1024];
                let n = stream.read(&mut request).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..n]).to_string();
                let model = request
                    .split(r#""model":""#)
                    .nth(1)
                    .and_then(|rest| rest.split('"').next())
                    .unwrap_or_default()
                    .to_string();
                let (status, body) = match refused.contains(&model.as_str()) {
                    true => (
                        "404 Not Found",
                        format!(r#"{{"error":{{"message":"model \"{model}\" not found"}}}}"#),
                    ),
                    false => (
                        "200 OK",
                        concat!(
                            r#"data: {"choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}],"#,
                            r#""usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
                            "\n\ndata: [DONE]\n\n"
                        )
                        .to_string(),
                    ),
                };
                log.lock().unwrap().push(model);
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        let provider = OpenAiProvider::new_with_base_url(
            crate::llm::ProviderKind::OpenAi,
            String::new(),
            "unused".to_string(),
            &format!("http://{addr}/v1"),
            Vec::new(),
            true,
        )
        .expect("build the stub provider");
        (provider, seen)
    }

    pub async fn lineage_router(
        refused: &'static [&'static str],
    ) -> (RoutingProvider, Arc<std::sync::Mutex<Vec<String>>>) {
        let (local, seen) = lineage_backend(refused).await;
        let router = RoutingProvider::new(
            RoutingBackends {
                local: Some(Arc::new(local)),
                ..RoutingBackends::default()
            },
            lineage_registry(),
            "old".to_string(),
        );
        (router, seen)
    }

    use lucidos_engine::llm::routing::lineage_stub::lineage_registry;
}
