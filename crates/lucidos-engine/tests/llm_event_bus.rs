use lucidos_core::test_support::{aux_captures, setup_test_db, teardown_test_db, ScriptedProvider};
use lucidos_engine::engine::event_bus::{spend_cap, BusEvent, EventBus, SystemEvent};
use lucidos_engine::engine::model_call::{turn_chat, AuxCapture, CallDetail};
use lucidos_engine::engine::thread_events::{ContextPurpose, EventMeta, MessageOrigin};
use lucidos_engine::llm::metered;
use lucidos_engine::llm::provider::{
    LlmProvider, LlmResponse, Message, MessageContent, ModelSelection, TokenCallback,
    ToolDefinition,
};
use lucidos_engine::llm::spend_cap::{SpendCapHoldEndCause, SpendCapReached};
use lucidos_engine::llm::ProviderKind;
use uuid::Uuid;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn ask(text: &str) -> Vec<Message> {
    vec![Message {
        role: "user".to_string(),
        content: MessageContent::Text(text.to_string()),
    }]
}

async fn marked_home(pool: &sqlx::PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT thread_id FROM thread_summaries WHERE is_home")
        .fetch_all(pool)
        .await
        .expect("read the home marker")
}

#[tokio::test]
async fn a_call_with_no_thread_records_on_the_home_thread() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let capture = AuxCapture::for_thread_or_home(&bus, None, ContextPurpose::Memory);

    capture
        .record_usage_detailed("gemini-3-flash-preview", 120, None, CallDetail::default())
        .await;
    capture
        .record_usage_detailed("gemini-3-flash-preview", 80, None, CallDetail::default())
        .await;

    let homes = marked_home(&pool).await;
    assert_eq!(homes.len(), 1, "both records share one home thread");
    assert_eq!(aux_captures(&pool, homes[0], "memory").await.len(), 2);
    assert_eq!(
        lucidos_engine::engine::home_thread::home_thread_id(&pool)
            .await
            .unwrap(),
        Some(homes[0]),
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_call_records_on_its_own_thread_and_reuses_home() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let home = lucidos_engine::engine::home_thread::ensure_home_thread(&bus, &pool)
        .await
        .unwrap();
    let thread = Uuid::new_v4();

    AuxCapture::for_thread_or_home(&bus, None, ContextPurpose::Title)
        .record_usage_detailed("gpt-5.4", 10, None, CallDetail::default())
        .await;
    AuxCapture::new(&bus, thread, ContextPurpose::Title)
        .record_usage_detailed("gpt-5.4", 10, None, CallDetail::default())
        .await;

    assert_eq!(marked_home(&pool).await, vec![home]);
    assert_eq!(aux_captures(&pool, home, "title").await.len(), 1);
    assert_eq!(aux_captures(&pool, thread, "title").await.len(), 1);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn provider_spend_cap_holds_gate_auxiliary_calls_and_allow_turn_probes() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Provider {
        kind: ProviderKind,
        refuse: AtomicBool,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl LlmProvider for Provider {
        fn resolved_provider_kind(
            &self,
            _: &ModelSelection<'_>,
        ) -> Result<Option<ProviderKind>, BoxError> {
            Ok(Some(self.kind))
        }
        fn default_model(&self) -> &str {
            "fixture-model"
        }
        async fn chat(
            &self,
            messages: Vec<Message>,
            tools: Vec<ToolDefinition>,
            selection: ModelSelection<'_>,
            system: Option<&str>,
            tokens: Option<TokenCallback>,
            call: metered::CallToken,
        ) -> Result<LlmResponse, BoxError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.refuse.load(Ordering::SeqCst) {
                return Err(SpendCapReached {
                    provider: self.kind,
                    resets_at: None,
                    message: "spent".into(),
                }
                .into());
            }
            ScriptedProvider::new("fixture-model", vec!["answer"])
                .chat(messages, tools, selection, system, tokens, call)
                .await
        }
    }
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let aux = AuxCapture::new(&bus, thread, ContextPurpose::Title);
    let held = Provider {
        kind: ProviderKind::ClaudeGateway,
        refuse: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    };
    let other = Provider {
        kind: ProviderKind::OpenAi,
        refuse: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    };
    for _ in 0..2 {
        let error = aux
            .chat(
                &held,
                ask("title"),
                vec![],
                ModelSelection::model("fixture-model"),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(error.is::<SpendCapReached>());
    }
    assert_eq!(held.calls.load(Ordering::SeqCst), 1);
    assert_eq!(spend_cap::status(&bus).await.len(), 1);
    aux.chat(
        &other,
        ask("title"),
        vec![],
        ModelSelection::model("fixture-model"),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(other.calls.load(Ordering::SeqCst), 1);
    assert!(turn_chat(
        &bus,
        thread,
        EventMeta::NONE,
        0,
        &held,
        ask("probe"),
        vec![],
        ModelSelection::model("fixture-model"),
        None,
        None
    )
    .await
    .is_err());
    assert_eq!(held.calls.load(Ordering::SeqCst), 2);
    held.refuse.store(false, Ordering::SeqCst);
    turn_chat(
        &bus,
        thread,
        EventMeta::NONE,
        0,
        &held,
        ask("probe"),
        vec![],
        ModelSelection::model("fixture-model"),
        None,
        None,
    )
    .await
    .unwrap();
    assert!(spend_cap::status(&bus).await.is_empty());
    aux.chat(
        &held,
        ask("title"),
        vec![],
        ModelSelection::model("fixture-model"),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(held.calls.load(Ordering::SeqCst), 4);
    let changes: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM events \
         WHERE event_type IN ('ModelSpendCapReached', 'ModelSpendCapHoldEnded') \
         ORDER BY sequence",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(changes, ["ModelSpendCapReached", "ModelSpendCapHoldEnded"]);

    spend_cap::failed(
        &bus,
        &SpendCapReached {
            provider: held.kind,
            resets_at: None,
            message: "spent".into(),
        },
    )
    .await;
    spend_cap::clear(
        &bus,
        held.kind,
        MessageOrigin::Device {
            device_id: "test-device".into(),
        },
    )
    .await;
    assert!(spend_cap::status(&bus).await.is_empty());
    let cleared: serde_json::Value = sqlx::query_scalar(
        "SELECT payload->'data' FROM events \
         WHERE event_type = 'ModelSpendCapHoldEnded' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(cleared["cause"], "cleared");
    assert_eq!(cleared["actor"]["device_id"], "test-device");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_provider_hold_announces_its_reset_without_another_call_or_status_read() {
    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    let mut events = bus.subscribe();
    spend_cap::failed(
        &bus,
        &SpendCapReached {
            provider: ProviderKind::OpenAi,
            resets_at: Some(chrono::Utc::now() + chrono::Duration::milliseconds(150)),
            message: "spent".into(),
        },
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            if let BusEvent::System(SystemEvent::ModelSpendCapHoldEnded { cause, .. }) = event.typed
            {
                assert_eq!(cause, SpendCapHoldEndCause::Reset);
                break;
            }
        }
    })
    .await
    .expect("the expiry timer announces without a read");
    assert!(bus
        .spend_cap_holds()
        .lock()
        .await
        .refusal(ProviderKind::OpenAi)
        .is_none());
    teardown_test_db(&db).await;
}
