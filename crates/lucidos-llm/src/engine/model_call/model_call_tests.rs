use super::*;
use crate::llm::provider::MessageContent;
use crate::test_support::{
    aux_captures, setup_test_db, teardown_test_db, MockEventEmitter, ScriptedProvider,
};

fn ask(text: &str) -> Vec<Message> {
    vec![Message {
        role: "user".to_string(),
        content: MessageContent::Text(text.to_string()),
    }]
}

struct AffinityEcho;

#[async_trait::async_trait]
impl LlmProvider for AffinityEcho {
    async fn chat(
        &self,
        _messages: Vec<Message>,
        _tools: Vec<ToolDefinition>,
        selection: ModelSelection<'_>,
        _system_prompt: Option<&str>,
        _on_token: Option<TokenCallback>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        Ok(LlmResponse {
            content: selection.cache_affinity.map(str::to_owned),
            ..LlmResponse::default()
        })
    }
}

#[tokio::test]
async fn the_thread_affinity_reaches_the_routed_provider() {
    use crate::llm::model_registry::ModelRouting;
    use crate::llm::routing::{RoutingBackends, RoutingProvider};
    use crate::llm::ProviderKind;
    use std::sync::RwLock;

    let bus = MockEventEmitter::new();
    let model = "test-model";
    let route = ModelRouting::single(ProviderKind::OpenAi, model);
    let provider = RoutingProvider::new(
        RoutingBackends {
            openai: Some(Arc::new(AffinityEcho)),
            ..RoutingBackends::default()
        },
        Arc::new(RwLock::new([(model.to_owned(), route)].into())),
        model.to_owned(),
    );
    let thread = Uuid::new_v4();
    let (response, capture) = turn_chat(
        &bus,
        thread,
        EventMeta::NONE,
        1,
        &provider,
        ask("hi"),
        vec![],
        ModelSelection::model(model),
        None,
        None,
    )
    .await
    .unwrap();
    capture.finish(turn_row(model)).await;
    let turn_key = response.content.expect("the turn has affinity");

    let aux_key = async |thread_id| {
        AuxCapture::for_thread_or_home(&bus, thread_id, ContextPurpose::Title)
            .chat(
                &provider,
                ask("title"),
                vec![],
                ModelSelection::model(model),
                None,
                None,
            )
            .await
            .unwrap()
            .content
    };
    assert_eq!(
        aux_key(Some(thread)).await.as_deref(),
        Some(turn_key.as_str())
    );
    assert_ne!(
        aux_key(Some(Uuid::new_v4()))
            .await
            .expect("thread affinity"),
        turn_key
    );
    assert_eq!(aux_key(None).await, None);
}

#[tokio::test]
async fn each_chat_attempt_records_one_row() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let capture = AuxCapture::new(&bus, thread, ContextPurpose::Title);
    let provider = ScriptedProvider::new("title-model", vec!["one", "two"]);

    for text in ["first", "second"] {
        let selection = ModelSelection::model("title-model").with_effort(Some("low"));
        capture
            .chat(
                &provider,
                ask(text),
                vec![],
                selection,
                Some("system"),
                None,
            )
            .await
            .expect("the scripted model answers");
    }

    let rows = aux_captures(&pool, thread, "title").await;
    assert_eq!(rows.len(), 2, "one row per attempt");
    for row in &rows {
        assert_eq!(row["model"], "title-model");
        assert_eq!(row["provider"], "unknown");
        assert_eq!(row["reasoning_effort"], "low");
        assert!(row["duration_ms"].is_u64(), "{row}");
        assert!(row["usage"]["input_tokens"].is_u64(), "{row}");
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_capture_still_records() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let provider = ScriptedProvider::new("turn-model", vec!["hello"]);

    let (_, capture) = turn_chat(
        &bus,
        thread,
        EventMeta::NONE,
        1,
        &provider,
        ask("hi"),
        vec![],
        ModelSelection::model("turn-model"),
        None,
        None,
    )
    .await
    .expect("the scripted model answers");
    drop(capture);

    let mut rows: Vec<serde_json::Value> = Vec::new();
    for _ in 0..50 {
        rows = sqlx::query_scalar(
            "SELECT payload FROM events WHERE thread_id = $1 \
               AND event_type = 'ContextCaptured' AND payload->>'producer' = 'main_llm'",
        )
        .bind(thread)
        .fetch_all(&pool)
        .await
        .expect("read the turn rows");
        if !rows.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(rows.len(), 1, "the dropped capture recorded once");
    assert_eq!(rows[0]["model"], "turn-model");
    assert_eq!(rows[0]["producer"], "main_llm");
    assert!(rows[0]["usage"]["input_tokens"].is_u64());
    teardown_test_db(&db).await;
}

struct Rerouting(ScriptedProvider);

#[async_trait::async_trait]
impl LlmProvider for Rerouting {
    async fn chat(
        &self,
        messages: Vec<Message>,
        tools: Vec<ToolDefinition>,
        selection: ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        let response = self
            .0
            .chat(messages, tools, selection, system_prompt, on_token, call)
            .await?;
        Ok(LlmResponse {
            served_model: Some("gemini-3.6-flash".to_string()),
            provider: Some(crate::llm::ProviderKind::ClaudeGateway),
            ..response
        })
    }
}

#[tokio::test]
async fn a_capture_records_the_model_that_served_the_call() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let provider = Rerouting(ScriptedProvider::new("gemini-3.5-flash", vec!["a", "b"]));

    AuxCapture::new(&bus, thread, ContextPurpose::Title)
        .chat(
            &provider,
            ask("title"),
            vec![],
            ModelSelection::model("gemini-3.5-flash"),
            None,
            None,
        )
        .await
        .expect("the scripted model answers");
    let rows = aux_captures(&pool, thread, "title").await;
    assert_eq!(rows[0]["model"], "gemini-3.5-flash");
    assert_eq!(rows[0]["served_model"], "gemini-3.6-flash");
    assert_eq!(rows[0]["provider"], "claude-gateway");

    let (_, capture) = turn_chat(
        &bus,
        thread,
        EventMeta::NONE,
        1,
        &provider,
        ask("hi"),
        vec![],
        ModelSelection::model("gemini-3.5-flash"),
        None,
        None,
    )
    .await
    .expect("the scripted model answers");
    capture.finish(turn_row("gemini-3.5-flash")).await;
    let turn: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 \
           AND event_type = 'ContextCaptured' AND payload->>'producer' = 'main_llm'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .expect("read the turn row");
    assert_eq!(turn["served_model"], "gemini-3.6-flash");
    assert_eq!(turn["provider"], "claude-gateway");
    teardown_test_db(&db).await;
}

fn turn_row(model: &str) -> impl FnOnce(TurnReport) -> ThreadEvent + '_ {
    move |report| ThreadEvent::ContextCaptured {
        producer: ContextProducer::MainLlm,
        model: model.to_string(),
        context_window: 0,
        sections: Vec::new(),
        tools: Vec::new(),
        estimated_total_tokens: 0,
        cost_unknown: report.usage.is_none(),
        usage: report.usage,
        trimmed: false,
        trim_passes: Vec::new(),
        purpose: ContextPurpose::Turn,
        reconstructed: false,
        parent_tool_use_id: None,
        api_call_id: None,
        reasoning_effort: report.detail.reasoning_effort,
        duration_ms: report.detail.duration_ms,
        served_model: report.detail.served_model,
        provider: report.detail.provider,
        stable_prefix_fingerprint: report.stable_prefix_fingerprint,
        ttft_ms: report.detail.ttft_ms,
        request_id: report.detail.request_id,
        telemetry_owned_by_cli: false,
        session: None,
    }
}

struct CacheReporting(ScriptedProvider);

#[async_trait::async_trait]
impl LlmProvider for CacheReporting {
    async fn chat(
        &self,
        messages: Vec<Message>,
        tools: Vec<ToolDefinition>,
        selection: ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        let response = self
            .0
            .chat(messages, tools, selection, system_prompt, on_token, call)
            .await?;
        Ok(LlmResponse {
            usage: Some(crate::llm::api_usage::ApiUsage {
                input_tokens: 50_000,
                cache_creation_tokens: 40_000,
                cache_creation_1h_tokens: Some(0),
                ..response.usage.unwrap_or_default()
            }),
            stable_prefix_fingerprint: Some("0123456789abcdef".to_string()),
            ..response
        })
    }
}

#[tokio::test]
async fn a_turn_row_carries_what_its_call_reported() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let provider = CacheReporting(ScriptedProvider::new("claude-opus-5-5", vec!["a"]));

    let (_, capture) = turn_chat(
        &bus,
        thread,
        EventMeta::NONE,
        1,
        &provider,
        ask("hi"),
        vec![],
        ModelSelection::model("claude-opus-5-5").with_effort(Some("high")),
        None,
        None,
    )
    .await
    .expect("the scripted model answers");
    capture.finish(turn_row("claude-opus-5-5")).await;
    let turn: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ContextCaptured'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .expect("read the turn row");
    assert_eq!(turn["producer"], "main_llm");
    assert!(turn["duration_ms"].is_u64(), "the call was timed: {turn}");
    assert_eq!(turn["reasoning_effort"], "high");
    assert_eq!(turn["usage"]["cache_creation_1h_tokens"], 0);
    assert_eq!(turn["stable_prefix_fingerprint"], "0123456789abcdef");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn only_round_one_keeps_the_stable_prefix_fingerprint() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let provider = CacheReporting(ScriptedProvider::new("claude-opus-5-5", vec!["a", "b"]));

    for round in [1, 2] {
        let (_, capture) = turn_chat(
            &bus,
            Uuid::new_v4(),
            EventMeta::NONE,
            round,
            &provider,
            ask("hi"),
            vec![],
            ModelSelection::model("claude-opus-5-5"),
            None,
            None,
        )
        .await
        .expect("the scripted model answers");
        let mut fingerprint = None;
        capture
            .finish(|report| {
                fingerprint = report.stable_prefix_fingerprint.clone();
                turn_row("claude-opus-5-5")(report)
            })
            .await;
        assert_eq!(
            fingerprint.is_some(),
            round == 1,
            "round {round}: {fingerprint:?}"
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_row_still_records_the_call_time() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let provider = CacheReporting(ScriptedProvider::new("claude-opus-5-5", vec!["a"]));

    let (_, capture) = turn_chat(
        &bus,
        thread,
        EventMeta::NONE,
        1,
        &provider,
        ask("hi"),
        vec![],
        ModelSelection::model("claude-opus-5-5"),
        None,
        None,
    )
    .await
    .expect("the scripted model answers");
    drop(capture);
    let mut turn = None;
    for _ in 0..50 {
        turn = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ContextCaptured'",
        )
        .bind(thread)
        .fetch_optional(&pool)
        .await
        .expect("read the turn row");
        if turn.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let turn = turn.expect("Drop recorded the row");
    assert!(turn["duration_ms"].is_u64(), "the call was timed: {turn}");
    assert!(
        turn.get("stable_prefix_fingerprint").is_none(),
        "Drop cannot tell round 1, so it records no fingerprint"
    );
    teardown_test_db(&db).await;
}

#[test]
fn every_billable_provider_method_takes_a_call_token() {
    let traits = [
        (
            include_str!("../../../../lucidos-events/src/llm/provider.rs"),
            "pub trait LlmProvider",
            "async fn chat(",
        ),
        (
            include_str!("../../../../lucidos-llm/src/llm/judgment/mod.rs"),
            "pub trait JudgmentProvider",
            "async fn ask(",
        ),
        (
            include_str!("../../../../lucidos-llm/src/llm/provider_factory.rs"),
            "pub trait ImageProvider",
            "async fn generate(",
        ),
        (
            include_str!("../../../../lucidos-llm/src/llm/web_search/mod.rs"),
            "pub trait WebSearchProvider",
            "async fn search(",
        ),
    ];
    for (source, name, method) in traits {
        let body = source.split(name).nth(1).expect("the trait is defined");
        let signature = body
            .split(method)
            .nth(1)
            .and_then(|rest| rest.split(';').next())
            .unwrap_or_else(|| panic!("{name} has {method}"));
        assert!(
            signature.contains("CallToken"),
            "{name}'s {method}..) takes no CallToken, so it can be called \
             without the model call service recording it"
        );
    }
}

struct Slow {
    delay: std::time::Duration,
    inner: ScriptedProvider,
}

#[async_trait::async_trait]
impl LlmProvider for Slow {
    async fn chat(
        &self,
        messages: Vec<Message>,
        tools: Vec<ToolDefinition>,
        selection: ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, BoxError> {
        tokio::time::sleep(self.delay).await;
        self.inner
            .chat(messages, tools, selection, system_prompt, on_token, call)
            .await
    }
}

#[tokio::test]
async fn a_deadline_bounds_the_call_never_its_record() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let capture = AuxCapture::new(&bus, thread, ContextPurpose::Title);
    let slow = Slow {
        delay: std::time::Duration::from_millis(300),
        inner: ScriptedProvider::new("title-model", vec!["late", "on time"]),
    };
    let soon = tokio::time::Instant::now() + std::time::Duration::from_millis(20);

    let late = capture
        .until(soon)
        .chat(
            &slow,
            ask("hi"),
            vec![],
            ModelSelection::default(),
            None,
            None,
        )
        .await
        .expect_err("the call outran its deadline");
    assert!(late.is::<tokio::time::error::Elapsed>(), "{late}");
    assert!(aux_captures(&pool, thread, "title").await.is_empty());

    let later = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    capture
        .until(later)
        .chat(
            &slow,
            ask("hi"),
            vec![],
            ModelSelection::default(),
            None,
            None,
        )
        .await
        .expect("the call answered in time");
    assert_eq!(aux_captures(&pool, thread, "title").await.len(), 1);
    teardown_test_db(&db).await;
}

async fn failure_rows(pool: &sqlx::PgPool, thread: Uuid) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload FROM events \
         WHERE thread_id = $1 AND event_type = 'ModelCallFailed' ORDER BY sequence ASC",
    )
    .bind(thread)
    .fetch_all(pool)
    .await
    .expect("read the failure rows")
}

async fn capture_count(pool: &sqlx::PgPool, thread: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ContextCaptured'",
    )
    .bind(thread)
    .fetch_one(pool)
    .await
    .expect("count the captures")
}

#[tokio::test]
async fn a_failed_call_records_facts_and_never_a_capture() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let capture = AuxCapture::new(&bus, thread, ContextPurpose::Title);
    let provider = crate::test_support::JudgmentChatStub::failing("body echoed the SECRET prompt");

    let error = capture
        .chat(
            &provider,
            ask("hi"),
            vec![],
            ModelSelection::model("title-model").with_effort(Some("low")),
            None,
            None,
        )
        .await
        .expect_err("the provider failed");
    assert!(error.to_string().contains("SECRET"), "the caller keeps it");

    let rows = failure_rows(&pool, thread).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["model"], "title-model");
    assert_eq!(row["purpose"], "title");
    assert_eq!(row["reasoning_effort"], "low");
    assert_eq!(row["failure"], "other", "no send, no status, no deadline");
    assert_eq!(row["attempts"], 0);
    assert!(row["duration_ms"].is_u64(), "{row}");
    assert!(!row.to_string().contains("SECRET"), "{row}");
    assert_eq!(
        capture_count(&pool, thread).await,
        0,
        "a failure bills nothing"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_route_resolution_failure_still_records_the_failed_call() {
    struct Unresolved;
    #[async_trait::async_trait]
    impl LlmProvider for Unresolved {
        fn default_model(&self) -> &str {
            "unconfigured-model"
        }

        fn resolved_provider_kind(
            &self,
            _: &ModelSelection<'_>,
        ) -> Result<Option<crate::llm::ProviderKind>, BoxError> {
            Err("No provider configured for requested model".into())
        }

        async fn chat(
            &self,
            _: Vec<Message>,
            _: Vec<ToolDefinition>,
            selection: ModelSelection<'_>,
            _: Option<&str>,
            _: Option<TokenCallback>,
            _: metered::CallToken,
        ) -> Result<LlmResponse, BoxError> {
            self.resolved_provider_kind(&selection)?;
            unreachable!("the route cannot resolve")
        }
    }

    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let error = AuxCapture::new(&bus, thread, ContextPurpose::Title)
        .chat(
            &Unresolved,
            ask("title"),
            vec![],
            ModelSelection::model("unconfigured-model"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("No provider configured"));
    let rows = failure_rows(&pool, thread).await;
    assert_eq!(rows.len(), 1, "route failures retain their failure record");
    assert_eq!(rows[0]["model"], "unconfigured-model");
    assert_eq!(rows[0]["purpose"], "title");
    assert_eq!(rows[0]["attempts"], 0);
    assert_eq!(capture_count(&pool, thread).await, 0);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_call_past_its_deadline_fails_as_a_timeout() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let slow = Slow {
        delay: std::time::Duration::from_millis(300),
        inner: ScriptedProvider::new("title-model", vec!["late"]),
    };
    AuxCapture::new(&bus, thread, ContextPurpose::Title)
        .until(tokio::time::Instant::now() + std::time::Duration::from_millis(20))
        .chat(
            &slow,
            ask("hi"),
            vec![],
            ModelSelection::default(),
            None,
            None,
        )
        .await
        .expect_err("the call outran its deadline");

    let rows = failure_rows(&pool, thread).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["failure"], "timeout");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_failed_turn_call_keeps_the_turns_request() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let origin = Uuid::new_v4();
    let meta = EventMeta {
        request_event_id: Some(origin),
        ..EventMeta::NONE
    };
    let provider = crate::test_support::JudgmentChatStub::failing("down");

    turn_chat(
        &bus,
        thread,
        meta,
        1,
        &provider,
        ask("hi"),
        vec![],
        ModelSelection::model("turn-model"),
        None,
        None,
    )
    .await
    .err()
    .expect("the provider failed");

    let rows = failure_rows(&pool, thread).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["request_event_id"], origin.to_string());
    assert!(rows[0].get("purpose").is_none(), "a turn writes no purpose");
    assert_eq!(capture_count(&pool, thread).await, 0);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_unfinished_turn_row_keeps_the_turns_request() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let origin = Uuid::new_v4();
    let meta = EventMeta {
        request_event_id: Some(origin),
        ..EventMeta::NONE
    };
    let provider = ScriptedProvider::new("turn-model", vec!["hello"]);

    let (_, capture) = turn_chat(
        &bus,
        thread,
        meta,
        1,
        &provider,
        ask("hi"),
        vec![],
        ModelSelection::model("turn-model"),
        None,
        None,
    )
    .await
    .expect("the scripted model answers");
    drop(capture);

    let mut row = None;
    for _ in 0..50 {
        row = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ContextCaptured'",
        )
        .bind(thread)
        .fetch_optional(&pool)
        .await
        .expect("read the turn row");
        if row.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let row = row.expect("Drop recorded the row");
    assert_eq!(row["request_event_id"], origin.to_string());
    teardown_test_db(&db).await;
}

struct Answering;

#[async_trait::async_trait]
impl crate::llm::web_search::WebSearchProvider for Answering {
    async fn search(
        &self,
        _query: &str,
        _max_results: usize,
        _call: crate::llm::metered::CallToken,
    ) -> Result<crate::llm::web_search::WebSearchResult, BoxError> {
        Ok(crate::llm::web_search::WebSearchResult {
            answer: crate::llm::web_search::SearchAnswer::Data("found it".into()),
            recovery: None,
            usage: Some(crate::llm::api_usage::ApiUsage {
                input_tokens: 70,
                output_tokens: 9,
                ..Default::default()
            }),
            model: "search-model".to_string(),
            provider: Some(crate::llm::billing_provider::BillingProvider::Vertex),
        })
    }

    fn id(&self) -> &'static str {
        "answering"
    }
}

#[tokio::test]
async fn a_web_search_records_the_backend_that_answered() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let chain = WebSearchChain::new(vec![std::sync::Arc::new(Answering)]);

    let text = AuxCapture::new(&bus, thread, ContextPurpose::WebSearch)
        .search(&chain, "weather in Oslo", 5)
        .await
        .expect("the backend answers");

    assert_eq!(text.answer.as_str(), "found it");
    assert!(text.recovery.is_none());
    let rows = aux_captures(&pool, thread, "web_search").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["model"], "search-model");
    assert_eq!(rows[0]["provider"], "vertex");
    assert_eq!(rows[0]["usage"]["input_tokens"], 70);
    teardown_test_db(&db).await;
}

struct FailedSearch;

#[async_trait::async_trait]
impl crate::llm::web_search::WebSearchProvider for FailedSearch {
    async fn search(
        &self,
        _: &str,
        _: usize,
        _: crate::llm::metered::CallToken,
    ) -> Result<crate::llm::web_search::WebSearchResult, BoxError> {
        crate::llm::call_trace::routed_to(crate::llm::ProviderKind::Vertex);
        crate::llm::call_trace::attempt_began();
        crate::llm::call_trace::response_received(503, Some("failed-request"));
        Err("unavailable".into())
    }
    fn id(&self) -> &'static str {
        "failed"
    }
}

struct SearchFallback(Option<crate::llm::billing_provider::BillingProvider>);

#[async_trait::async_trait]
impl crate::llm::web_search::WebSearchProvider for SearchFallback {
    async fn search(
        &self,
        query: &str,
        max: usize,
        call: crate::llm::metered::CallToken,
    ) -> Result<crate::llm::web_search::WebSearchResult, BoxError> {
        let mut result = Answering.search(query, max, call).await?;
        result.provider = self.0;
        Ok(result)
    }
    fn id(&self) -> &'static str {
        "fallback"
    }
}

#[tokio::test]
async fn a_web_search_fallback_keeps_only_its_own_billing_evidence() {
    use crate::llm::billing_provider::BillingProvider;
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    for provider in [
        Some(BillingProvider::Anthropic),
        Some(BillingProvider::AnthropicSubscription),
        Some(BillingProvider::Openai),
        None,
    ] {
        let thread = Uuid::new_v4();
        let chain = WebSearchChain::new(vec![
            std::sync::Arc::new(FailedSearch),
            std::sync::Arc::new(SearchFallback(provider)),
        ]);
        let text = AuxCapture::new(&bus, thread, ContextPurpose::WebSearch)
            .search(&chain, "query", 5)
            .await
            .unwrap();
        assert_eq!(text.answer.as_str(), "found it");
        assert!(text.recovery.is_some());
        let rows = aux_captures(&pool, thread, "web_search").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["provider"], provider.map_or("unknown", |p| p.id()));
        assert!(rows[0]["request_id"].is_null());
        assert_eq!(rows[0]["usage"]["input_tokens"], 70);
        assert_eq!(rows[0]["model"], "search-model");
    }
    teardown_test_db(&db).await;
}

struct Routed {
    route: crate::llm::ProviderKind,
    authenticated_as: Option<crate::llm::billing_provider::BillingProvider>,
}

#[async_trait::async_trait]
impl crate::llm::judgment::JudgmentProvider for Routed {
    async fn ask(
        &self,
        _state: serde_json::Value,
        _questions: Vec<(String, crate::llm::judgment::Question)>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<crate::llm::judgment::Judgment, BoxError> {
        crate::llm::call_trace::routed_to(self.route);
        if let Some(provider) = self.authenticated_as {
            crate::llm::call_trace::billed_to(provider);
        }
        Ok(crate::llm::judgment::Judgment {
            provider: self.authenticated_as.map(|_| self.route.into()),
            model: Some("gemini-3.5-flash".to_string()),
            served_model: Some("gemini-3.6-flash".to_string()),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn a_judgment_records_its_time_backend_and_served_model() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    for (route, authenticated_as) in [
        (crate::llm::ProviderKind::ClaudeGateway, None),
        (
            crate::llm::ProviderKind::Anthropic,
            Some(crate::llm::billing_provider::BillingProvider::AnthropicSubscription),
        ),
    ] {
        let thread = Uuid::new_v4();
        let judge = Routed {
            route,
            authenticated_as,
        };
        AuxCapture::new(&bus, thread, ContextPurpose::CommandJudge)
            .judge(&judge, serde_json::json!({}), vec![])
            .await
            .expect("the judge answers");

        let rows = aux_captures(&pool, thread, "command_judge").await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["duration_ms"].is_u64(), "row: {}", rows[0]);
        assert_eq!(
            rows[0]["provider"],
            authenticated_as.unwrap_or_else(|| route.into()).id()
        );
        assert_eq!(rows[0]["served_model"], "gemini-3.6-flash");
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_web_search_records_its_time() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread = Uuid::new_v4();
    let chain = WebSearchChain::new(vec![std::sync::Arc::new(Answering)]);

    AuxCapture::new(&bus, thread, ContextPurpose::WebSearch)
        .search(&chain, "weather in Oslo", 5)
        .await
        .expect("the backend answers");

    let rows = aux_captures(&pool, thread, "web_search").await;
    assert!(rows[0]["duration_ms"].is_u64(), "row: {}", rows[0]);
    teardown_test_db(&db).await;
}

mod guard_tests {
    fn engine_sources() -> Vec<(String, String)> {
        crate::test_support::source_scan::production_sources()
            .into_iter()
            .filter(|(path, _)| !path.starts_with("llm/") && path != "test_support.rs")
            .collect()
    }

    fn workspace_rust_sources() -> Vec<(String, String)> {
        let crates_root = crate::test_support::source_scan::src_root()
            .join("../..")
            .canonicalize()
            .expect("crates dir");
        let mut out = Vec::new();
        for crate_entry in std::fs::read_dir(&crates_root)
            .expect("read crates dir")
            .flatten()
        {
            let crate_dir = crate_entry.path();
            if !crate_dir.is_dir() || crate_entry.file_name() == "vendor" {
                continue;
            }
            let src_dir = crate_dir.join("src");
            if !src_dir.is_dir() {
                continue;
            }
            let mut stack = vec![src_dir];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                        continue;
                    }
                    let rel = path
                        .strip_prefix(&crates_root)
                        .expect("under crates")
                        .to_string_lossy()
                        .replace('\\', "/");
                    let is_test = rel.split('/').any(|part| {
                        let base = part.strip_suffix(".rs").unwrap_or(part);
                        base == "tests" || base.ends_with("_test") || base.ends_with("_tests")
                    });
                    if is_test {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path)
                        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                    out.push((rel, text));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn no_engine_source_mints_the_eval_token() {
        const CALL_TOKEN_DEF: &str = "lucidos-events/src/llm/call_token.rs";
        const METERED_CALLER: &str = "lucidos-llm/src/llm/metered.rs";
        const EVAL_HARNESS_PREFIX: &str = "lucidos-engine-bin/src/bin/lucidos-eval/";

        let sources = workspace_rust_sources();
        assert!(
            sources.iter().any(|(path, _)| path == CALL_TOKEN_DEF),
            "guard missed {CALL_TOKEN_DEF}"
        );
        assert!(
            sources.iter().any(|(path, _)| path == METERED_CALLER),
            "guard missed {METERED_CALLER}"
        );

        let illegal_internal: Vec<String> = sources
            .iter()
            .filter(|(path, body)| {
                path != CALL_TOKEN_DEF && path != METERED_CALLER && body.contains("mint_internal")
            })
            .map(|(path, _)| path.clone())
            .collect();
        assert!(
            illegal_internal.is_empty(),
            "production sources outside metered.rs call mint_internal: {illegal_internal:?}"
        );

        let illegal_eval: Vec<String> = sources
            .iter()
            .filter(|(path, body)| {
                path != CALL_TOKEN_DEF
                    && !path.starts_with(EVAL_HARNESS_PREFIX)
                    && body.contains("for_eval_harness")
            })
            .map(|(path, _)| path.clone())
            .collect();
        assert!(
            illegal_eval.is_empty(),
            "production sources outside lucidos-eval call for_eval_harness: {illegal_eval:?}"
        );
    }

    #[test]
    fn the_only_embedders_run_in_process() {
        let found: Vec<String> = engine_sources()
            .into_iter()
            .filter(|(_, body)| body.contains("impl EmbeddingProvider for"))
            .map(|(path, _)| path)
            .collect();
        assert_eq!(
            found,
            vec!["memory/fastembed.rs", "ports/memory.rs"],
            "an embedding provider was added or moved. One calling a remote \
         endpoint spends real tokens, so it needs a ContextPurpose and a \
         CallToken on its method"
        );
    }
}
