use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;

use super::*;
use crate::llm::model_registry::{load_from_db, GenerationRule, ProviderKind};
use crate::llm::not_served::NotServedLedger;
use crate::llm::provider::{LlmResponse, Message, ModelSelection, TokenCallback, ToolDefinition};
use crate::test_support::{aux_captures, setup_test_db, teardown_test_db, MockEventEmitter};

struct StubRouter {
    configured: Vec<ProviderKind>,
    default_model: &'static str,
    refusing: Vec<&'static str>,
    seen: Mutex<Vec<(Option<String>, Option<Duration>)>>,
    rules: Mutex<Vec<GenerationRule>>,
    forced_tools: Mutex<Vec<Option<String>>>,
    ledger: NotServedLedger,
}

impl StubRouter {
    fn holding(configured: &[ProviderKind]) -> Arc<Self> {
        Self::defaulting_to(configured, "claude-opus-5-5")
    }

    fn defaulting_to(configured: &[ProviderKind], model: &'static str) -> Arc<Self> {
        Arc::new(Self {
            configured: configured.to_vec(),
            default_model: model,
            refusing: Vec::new(),
            seen: Mutex::default(),
            rules: Mutex::default(),
            forced_tools: Mutex::default(),
            ledger: NotServedLedger::default(),
        })
    }

    fn refusing(configured: &[ProviderKind], models: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            configured: configured.to_vec(),
            default_model: "claude-opus-5-5",
            refusing: models.to_vec(),
            seen: Mutex::default(),
            rules: Mutex::default(),
            forced_tools: Mutex::default(),
            ledger: NotServedLedger::default(),
        })
    }
}

#[async_trait]
impl LlmProvider for StubRouter {
    async fn chat(
        &self,
        _messages: Vec<Message>,
        tools: Vec<ToolDefinition>,
        selection: ModelSelection<'_>,
        _system_prompt: Option<&str>,
        _on_token: Option<TokenCallback>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, Box<dyn std::error::Error + Send + Sync>> {
        self.seen.lock().unwrap().push((
            selection.model.map(str::to_string),
            selection.attempt_timeout,
        ));
        self.rules.lock().unwrap().push(selection.generation_rule);
        self.forced_tools
            .lock()
            .unwrap()
            .push(selection.forced_tool.map(str::to_string));
        if let Some(model) = selection.model.filter(|m| self.refusing.contains(m)) {
            let provider = self.configured[0];
            self.ledger.mark(provider, model);
            return Err(Box::new(
                crate::llm::ModelNotServed::new(format!("Vertex has no `{model}`"))
                    .refused_by(provider, model),
            ));
        }
        Ok(LlmResponse {
            content: Some(if tools.iter().any(|tool| tool.name == "submit_facts") {
                "[]".to_string()
            } else {
                "A summary.".to_string()
            }),
            usage: Some(crate::llm::api_usage::ApiUsage {
                input_tokens: 120,
                output_tokens: 8,
                ..Default::default()
            }),
            ..LlmResponse::default()
        })
    }

    fn default_model(&self) -> &str {
        self.default_model
    }

    fn configured_providers(&self) -> Option<Vec<ProviderKind>> {
        Some(self.configured.clone())
    }

    fn not_served_ledger(&self) -> Option<NotServedLedger> {
        Some(self.ledger.clone())
    }
}

async fn run_aux_chat(
    provider: &dyn LlmProvider,
    reasoning_effort: Option<&str>,
    capture: &crate::engine::AuxCapture,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let messages = vec![Message {
        role: "user".to_string(),
        content: crate::llm::MessageContent::Text("turns".to_string()),
    }];
    let response = capture
        .chat(
            provider,
            messages,
            vec![],
            ModelSelection {
                reasoning_effort,
                ..ModelSelection::default()
            },
            None,
            None,
        )
        .await?;
    Ok(response.content.unwrap_or_default())
}

#[tokio::test]
async fn an_install_without_vertex_runs_and_records_the_model_it_ran() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let router = StubRouter::holding(&[ProviderKind::Anthropic]);
    let purpose = ContextPurpose::ConversationSummary;

    let call = AuxCall::resolve(&pool, &registry, router.clone(), purpose).await;
    assert_eq!(call.selection().model, "claude-sonnet-5-6");
    assert_eq!(call.selection().source, ModelSource::Default);
    assert!(call.selection().reachable);

    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread_id = uuid::Uuid::new_v4();
    let capture = crate::engine::AuxCapture::new(&bus, thread_id, purpose);
    run_aux_chat(call.provider().as_ref(), call.reasoning(), &capture)
        .await
        .expect("the stub answers");

    assert_eq!(
        router.seen.lock().unwrap().as_slice(),
        [(
            Some("claude-sonnet-5-6".to_string()),
            Some(budget_for(purpose).attempt_timeout)
        )]
    );
    let captures = aux_captures(&pool, thread_id, "conversation_summary").await;
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0]["model"], "claude-sonnet-5-6");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_retired_default_moves_on_and_the_next_call_starts_there() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let (refused, next) = (prefs::BACKGROUND_MODEL, "gemini-4-hydrogen");
    let router = StubRouter::refusing(&[ProviderKind::Vertex], &[refused]);
    let purpose = ContextPurpose::Title;
    let bus = MockEventEmitter::with_pool(pool.clone());

    let call = AuxCall::resolve(&pool, &registry, router.clone(), purpose)
        .await
        .reporting_to(&bus, &pool, &registry, purpose);
    assert_eq!(call.selection().model, refused);
    assert_eq!(call.selection().fallback.as_deref(), Some(next));

    let thread_id = uuid::Uuid::new_v4();
    let capture = crate::engine::AuxCapture::new(&bus, thread_id, purpose);
    run_aux_chat(call.provider().as_ref(), None, &capture)
        .await
        .expect("the fallback answers");
    let seen: Vec<_> = router
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.0.clone())
        .collect();
    assert_eq!(seen, [Some(refused.to_string()), Some(next.to_string())]);
    assert!(
        router
            .rules
            .lock()
            .unwrap()
            .iter()
            .all(|rule| *rule == GenerationRule::NamedOrNewer),
        "a default never steps back"
    );
    let captures = aux_captures(&pool, thread_id, "title").await;
    assert_eq!(
        captures[0]["model"], next,
        "the cost names the model that ran"
    );
    let moved: Option<String> = sqlx::query_scalar(
        "SELECT payload->'data'->>'moved_to' FROM events \
         WHERE event_type = 'ModelNotServedObserved'",
    )
    .fetch_one(&pool)
    .await
    .expect("the observation");
    assert_eq!(moved.as_deref(), Some(next));

    let following = AuxCall::resolve(&pool, &registry, router.clone(), purpose).await;
    assert_eq!(following.selection().model, next);
    assert_eq!(following.selection().source, ModelSource::Default);
    assert_eq!(following.selection().not_served, [refused]);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_retired_stored_pick_fails_without_moving() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let lite = "gemini-3.1-flash-lite";
    crate::core::PreferenceStore::set_row_for_test(&pool, prefs::MODEL_COMMAND_JUDGE.key(), lite)
        .await
        .unwrap();
    let router = StubRouter::refusing(&[ProviderKind::Vertex], &[lite]);
    let purpose = ContextPurpose::CommandJudge;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let call = AuxCall::resolve(&pool, &registry, router.clone(), purpose)
        .await
        .reporting_to(&bus, &pool, &registry, purpose);
    assert_eq!(call.selection().fallback, None);

    let capture = crate::engine::AuxCapture::new(&bus, uuid::Uuid::new_v4(), purpose);
    let err = run_aux_chat(call.provider().as_ref(), None, &capture)
        .await
        .expect_err("a stored pick is refused, not substituted");
    assert!(err.is::<crate::llm::ModelNotServed>(), "{err}");
    assert_eq!(router.seen.lock().unwrap().len(), 1);
    assert_eq!(
        router.rules.lock().unwrap().as_slice(),
        [GenerationRule::NamedOrNewer]
    );
    let notified: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'NotificationCreated'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        notified, 0,
        "the judge sends its own judge-failing notification"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_swapped_router_moves_the_next_call() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let purpose = ContextPurpose::Title;

    let before = AuxCall::resolve(
        &pool,
        &registry,
        StubRouter::holding(&[ProviderKind::OpenAi]),
        purpose,
    )
    .await;
    let after = AuxCall::resolve(
        &pool,
        &registry,
        StubRouter::holding(&[ProviderKind::OpenAi, ProviderKind::Vertex]),
        purpose,
    )
    .await;
    assert_eq!(before.selection().model, "gpt-6-luna");
    assert_eq!(after.selection().model, prefs::BACKGROUND_MODEL);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_mock_engine_runs_on_its_mock() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let mock: Arc<dyn LlmProvider> = Arc::new(crate::llm::mock::MockProvider::new(
        crate::llm::MOCK_MODEL.to_string(),
    ));
    for purpose in [
        ContextPurpose::Title,
        ContextPurpose::Memory,
        ContextPurpose::CommandJudge,
        ContextPurpose::SummaryCompaction,
        ContextPurpose::ImageDescribe,
    ] {
        let call = AuxCall::resolve(&pool, &registry, mock.clone(), purpose).await;
        assert_eq!(
            call.selection().model,
            crate::llm::MOCK_MODEL,
            "{purpose:?}"
        );
        assert_eq!(call.selection().source, ModelSource::ChatModel);
        assert_eq!(call.provider().default_model(), crate::llm::MOCK_MODEL);
        assert_eq!(call.selection().refusal(), None, "{purpose:?}");
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_last_resort_is_the_model_turns_run_on() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let router = StubRouter::defaulting_to(&[ProviderKind::XAi], "grok-4.6");
    let call = AuxCall::resolve(&pool, &registry, router, ContextPurpose::Title).await;
    assert_eq!(call.selection().model, "grok-4.6");
    assert_eq!(call.selection().source, ModelSource::ChatModel);
    assert!(call.selection().reachable);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn image_description_refuses_a_text_only_chat_model() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let router = StubRouter::defaulting_to(&[ProviderKind::XAi], "grok-4.6");
    let call = AuxCall::resolve(
        &pool,
        &registry,
        router.clone(),
        ContextPurpose::ImageDescribe,
    )
    .await;
    assert_eq!(call.selection().model, "grok-4.6");
    assert_eq!(call.selection().source, ModelSource::ChatModel);
    assert!(!call.selection().vision);
    let refusal = call.selection().refusal().expect("refused");
    assert!(refusal.contains("'grok-4.6' cannot read them"), "{refusal}");

    let title = AuxCall::resolve(&pool, &registry, router, ContextPurpose::Title).await;
    assert_eq!(title.selection().refusal(), None);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn image_description_runs_on_a_chat_model_that_reads_images() {
    let (pool, db_name) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let looker = crate::core::models::ModelFields {
        label: "Looker".to_string(),
        routes: vec![crate::core::models::Route::bare("local")],
        preferred_provider: None,
        vision: true,
        sort_order: 1000,
    };
    crate::core::ModelStore::create(&pool, &bus, "local-looker", &looker, None)
        .await
        .unwrap();
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let router = StubRouter::defaulting_to(&[ProviderKind::Local], "local-looker");
    let call = AuxCall::resolve(&pool, &registry, router, ContextPurpose::ImageDescribe).await;
    assert_eq!(call.selection().model, "local-looker");
    assert_eq!(call.selection().source, ModelSource::ChatModel);
    assert_eq!(call.selection().refusal(), None);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stored_text_only_pick_is_refused_by_name() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    crate::core::PreferenceStore::set_row_for_test(
        &pool,
        prefs::MODEL_IMAGE_DESCRIPTION.key(),
        "z-ai/glm-5.2",
    )
    .await
    .unwrap();
    let router = StubRouter::holding(&[ProviderKind::OpenRouter]);
    let call = AuxCall::resolve(&pool, &registry, router, ContextPurpose::ImageDescribe).await;
    assert_eq!(call.selection().model, "z-ai/glm-5.2");
    assert_eq!(call.selection().source, ModelSource::Preference);
    assert!(call.selection().reachable);
    let refusal = call.selection().refusal().expect("refused");
    assert!(refusal.contains("chosen model 'z-ai/glm-5.2'"), "{refusal}");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stored_default_reads_as_unset() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    crate::core::PreferenceStore::set_row_for_test(&pool, prefs::MODEL_TITLE.key(), "default")
        .await
        .unwrap();
    let router = StubRouter::holding(&[ProviderKind::Anthropic]);
    let call = AuxCall::resolve(&pool, &registry, router, ContextPurpose::Title).await;
    assert_eq!(call.selection().model, prefs::BACKGROUND_MODEL);
    assert_eq!(call.selection().source, ModelSource::Default);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stored_memory_pair_binds_extraction_alone() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    for (key, value) in [
        (prefs::MODEL_MEMORY.key(), "gemini-4-hydrogen"),
        (prefs::REASONING_MEMORY.key(), "high"),
    ] {
        crate::core::PreferenceStore::set_row_for_test(&pool, key, value)
            .await
            .unwrap();
    }
    let router = StubRouter::holding(&[ProviderKind::Vertex]);
    let resolve = |purpose| {
        let router: Arc<dyn LlmProvider> = router.clone();
        let (pool, registry) = (&pool, &registry);
        async move { resolve_selection(pool, registry, router.as_ref(), purpose).await }
    };

    let extraction = resolve(ContextPurpose::Memory).await;
    assert_eq!(extraction.model, "gemini-4-hydrogen");
    assert_eq!(extraction.source, ModelSource::Preference);
    assert_eq!(extraction.reasoning.as_deref(), Some("high"));

    for purpose in [
        ContextPurpose::QueryClassification,
        ContextPurpose::ConversationSummary,
        ContextPurpose::MemoryFind,
    ] {
        let selection = resolve(purpose).await;
        let pair = model_source(purpose).prefs().expect("prefs");
        assert_eq!(
            selection.model,
            recommended(purpose, &registry)
                .into_iter()
                .find(|m| {
                    Reach::configured(&[ProviderKind::Vertex]).serves(
                        &registry,
                        m,
                        ModelSource::Default.generation_rule(),
                    )
                })
                .expect("Vertex serves a recommended model"),
            "{purpose:?}"
        );
        assert_eq!(selection.source, ModelSource::Default, "{purpose:?}");
        assert_eq!(
            selection.reasoning.as_deref(),
            pair.reasoning.map(|r| r.default_text()),
            "{purpose:?}"
        );
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_task_tier_binds_only_its_recommended_models() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let router = StubRouter::holding(&ProviderKind::ALL);
    let title = || resolve_selection(&pool, &registry, router.as_ref(), ContextPurpose::Title);

    let on_its_own = title().await;
    assert!(recommended(ContextPurpose::Title, &registry).contains(&on_its_own.model));
    assert_eq!(on_its_own.reasoning.as_deref(), Some("none"));

    let set_model = |model: &'static str| {
        let pool = pool.clone();
        async move {
            crate::core::PreferenceStore::set_row_for_test(&pool, prefs::MODEL_TITLE.key(), model)
                .await
                .unwrap();
        }
    };
    set_model("claude-opus-5-5").await;
    assert_eq!(title().await.reasoning.as_deref(), Some("medium"));
    set_model("my-local-model").await;
    assert_eq!(title().await.reasoning, None);

    crate::core::PreferenceStore::set_row_for_test(&pool, prefs::REASONING_TITLE.key(), "high")
        .await
        .unwrap();
    assert_eq!(
        title().await.reasoning.as_deref(),
        Some("high"),
        "stored wins"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn judge_unresolved(
    pool: &sqlx::PgPool,
    registry: &ModelRegistry,
    router: &dyn crate::llm::LlmProvider,
) -> Option<String> {
    let selection = resolve_selection(pool, registry, router, ContextPurpose::CommandJudge).await;
    unresolved_judge(pool, &selection, registry).await
}

#[tokio::test]
async fn the_judge_is_unresolved_only_without_a_judge_model() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let xai = StubRouter::defaulting_to(&[ProviderKind::XAi], "grok-4.6");
    let reason = judge_unresolved(&pool, &registry, xai.as_ref())
        .await
        .expect("no judge model reaches xAI");
    assert!(
        reason.contains("Settings → Models → Background tasks → Command judge"),
        "{reason}"
    );
    assert!(!reason.contains("grok-4.6"), "{reason}");
    let anthropic = StubRouter::holding(&[ProviderKind::Anthropic]);
    assert_eq!(
        judge_unresolved(&pool, &registry, anthropic.as_ref()).await,
        None
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_picked_system_one_judge_resolves_without_a_chat_judge_model() {
    use crate::core::AuthType;
    use crate::llm::judgment::endpoint::TYPESAFE_CREDENTIAL_SERVICE;
    use crate::llm::judgment::JudgmentSite;
    use crate::test_support::{seed_credential, seed_preference};
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let xai = StubRouter::defaulting_to(&[ProviderKind::XAi], "grok-4.6");
    seed_credential(
        &pool,
        TYPESAFE_CREDENTIAL_SERVICE,
        "https://api.typesafe.ai/v1",
        AuthType::Bearer,
        "test-key",
    )
    .await;
    let site = JudgmentSite::CommandGuard.preference_key().key();
    seed_preference(&pool, site, "jev").await.unwrap();
    assert_eq!(judge_unresolved(&pool, &registry, xai.as_ref()).await, None);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_unserved_judge_pick_is_named() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    crate::core::PreferenceStore::set_row_for_test(
        &pool,
        prefs::MODEL_COMMAND_JUDGE.key(),
        "gemini-3.1-flash-lite",
    )
    .await
    .unwrap();
    let anthropic = StubRouter::holding(&[ProviderKind::Anthropic]);
    let reason = judge_unresolved(&pool, &registry, anthropic.as_ref())
        .await
        .expect("Anthropic does not serve the pick");
    assert!(reason.contains("'gemini-3.1-flash-lite'"), "{reason}");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_mock_engine_always_resolves_the_judge() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let mock = crate::llm::mock::MockProvider::new(crate::llm::MOCK_MODEL.to_string());
    assert_eq!(judge_unresolved(&pool, &registry, &mock).await, None);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failing_judge_default_is_never_skipped_or_retried_on_another_model() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    let purpose = ContextPurpose::CommandJudge;
    let healthy = StubRouter::holding(&[ProviderKind::Vertex]);
    let first = AuxCall::resolve(&pool, &registry, healthy, purpose).await;
    let judge: &'static str = Box::leak(first.selection().model.clone().into_boxed_str());
    let router = StubRouter::refusing(&[ProviderKind::Vertex], &[judge]);
    let bus = MockEventEmitter::with_pool(pool.clone());
    let thread_id = uuid::Uuid::new_v4();
    for _ in 0..2 {
        let call = AuxCall::resolve(&pool, &registry, router.clone(), purpose).await;
        assert_eq!(
            call.selection().model,
            judge,
            "a past refusal moves nothing"
        );
        assert_eq!(call.selection().fallback, None);
        assert_eq!(
            call.selection().generation_rule,
            GenerationRule::NamedOrNewer
        );
        let capture = crate::engine::AuxCapture::new(&bus, thread_id, purpose);
        run_aux_chat(call.provider().as_ref(), None, &capture)
            .await
            .expect_err("the judge model is not served");
    }
    let seen: Vec<_> = router
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(m, _)| m.clone())
        .collect();
    assert_eq!(seen, vec![Some(judge.to_string()), Some(judge.to_string())]);
    assert!(router
        .rules
        .lock()
        .unwrap()
        .iter()
        .all(|rule| *rule == GenerationRule::NamedOrNewer));
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stored_judge_pick_never_steps_back_to_a_predecessor() {
    let (pool, db_name) = setup_test_db().await;
    let registry: ModelRegistry = Arc::new(RwLock::new(load_from_db(&pool).await));
    crate::core::PreferenceStore::set_row_for_test(
        &pool,
        prefs::MODEL_COMMAND_JUDGE.key(),
        "claude-haiku-5-5",
    )
    .await
    .unwrap();
    let router = StubRouter::holding(&[ProviderKind::Anthropic]);
    let call = AuxCall::resolve(&pool, &registry, router, ContextPurpose::CommandJudge).await;
    assert_eq!(call.selection().source, ModelSource::Preference);
    assert_eq!(
        call.selection().generation_rule,
        GenerationRule::NamedOrNewer
    );
    assert!(!matches!(
        call.selection().generation,
        Some(GenerationStep::Predecessor { .. })
    ));
    pool.close().await;
    teardown_test_db(&db_name).await;
}
