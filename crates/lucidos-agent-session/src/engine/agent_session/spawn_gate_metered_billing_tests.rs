use uuid::Uuid;

use super::*;
use crate::engine::event_bus::BusEvent;
use crate::engine::open_question::OpenRequest;
use crate::engine::ports::event_wait::answered_question_recap;
use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingMode, BillingProvider, RecordedProvider,
};
use crate::engine::thread_events::{
    AnswerKind, CodingAgent, ContextPurpose, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::engine::undelivered_input::parked_start_source;
use crate::llm::model_registry::ModelRouting;
use crate::llm::ProviderKind;
use crate::test_support::{
    boot_mock_engine, message_received, setup_test_db, start_cc_session, teardown_test_db,
};

fn device_actor() -> MessageOrigin {
    MessageOrigin::Device {
        device_id: "dev-owner".into(),
    }
}

fn configure_route(
    engine: &LucidosEngine,
    model_id: &str,
    label: &str,
    provider: ProviderKind,
    wire_id: &str,
) {
    let mut routing = ModelRouting::single(provider, wire_id);
    routing.label = label.to_string();
    engine
        .model_registry()
        .write()
        .unwrap()
        .insert(model_id.to_string(), routing);
}

fn pi_capture(model: &str, purpose: ContextPurpose, provider: BillingProvider) -> ThreadEvent {
    ThreadEvent::ContextCaptured {
        producer: crate::engine::thread_events::ContextProducer::CodingAgent(
            CodingAgent::Pi.agent_id(),
        ),
        model: model.to_string(),
        context_window: 200_000,
        sections: Vec::new(),
        tools: Vec::new(),
        estimated_total_tokens: 100,
        usage: None,
        cost_unknown: false,
        trimmed: false,
        trim_passes: Vec::new(),
        purpose,
        reconstructed: false,
        parent_tool_use_id: None,
        api_call_id: None,
        reasoning_effort: Some("medium".to_string()),
        duration_ms: Some(10),
        stable_prefix_fingerprint: None,
        served_model: None,
        provider: Some(RecordedProvider::Known(provider)),
        telemetry_owned_by_cli: false,
        ttft_ms: None,
        request_id: None,
        session: None,
    }
}

async fn emit_served_pi_turn(
    engine: &LucidosEngine,
    thread_id: Uuid,
    req_id: Uuid,
    settings_model: &str,
    obs_model: Option<&str>,
    capture_model: &str,
    provider: BillingProvider,
) {
    let has_session: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events WHERE thread_id = $1 AND event_type = 'SessionStarted')",
    )
    .bind(thread_id)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    if !has_session {
        start_cc_session(&engine.event_bus, thread_id, "test/pi-billing", None).await;
    }
    let meta = EventMeta {
        request_event_id: Some(req_id),
        channel: Some(EventChannel::CODING_AGENT),
        ..EventMeta::NONE
    };
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CodingAgentSettingsChanged {
                model: Some(settings_model.to_string()),
                reasoning_effort: Some("medium".to_string()),
                coding_agent: CodingAgent::Pi,
                cc_session_id: None,
                claude_config_dir: None,
                claude_config_dir_explicit: None,
            },
            meta: meta.clone(),
        })
        .await
        .unwrap();
    let attr = BillingAttribution::known(provider, BillingEvidenceSource::PiModelRoute);
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CodingAgentBillingObserved {
                coding_agent: CodingAgent::Pi,
                launch_id: Uuid::new_v4(),
                attribution: attr.clone(),
                billing_mode: attr.billing_mode(),
                model: obs_model.map(str::to_owned),
            },
            meta: meta.clone(),
        })
        .await
        .unwrap();
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: pi_capture(capture_model, ContextPurpose::Turn, provider),
            meta,
        })
        .await
        .unwrap();
}

async fn find_open_card(
    pool: &PgPool,
    thread_id: Uuid,
) -> Option<(
    String,
    PermissionRequest,
    Vec<crate::engine::thread_events::QuestionOption>,
)> {
    let row: Option<(String, Value, Value)> = sqlx::query_as(
        "SELECT q.payload->>'tool_use_id', q.payload->'permission_request', q.payload->'options'
           FROM events q
          WHERE q.thread_id = $1
            AND q.event_type = 'UserQuestionAsked'
            AND q.payload->'permission_request'->>'action' = 'continue-on-metered-billing'
            AND NOT EXISTS (
                SELECT 1 FROM events a
                 WHERE a.thread_id = $1
                   AND a.event_type = 'UserQuestionAnswered'
                   AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id')
          ORDER BY q.sequence DESC
          LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap();
    row.map(|(id, req, opts)| {
        (
            id,
            serde_json::from_value(req).unwrap(),
            serde_json::from_value(opts).unwrap(),
        )
    })
}

#[tokio::test]
async fn metered_billing_action_properties_and_recap_exclusion() {
    assert!(!Action::ContinueOnMeteredBilling.proposable());
    assert!(Action::ContinueOnMeteredBilling.needs_own_tap());

    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();
    let msg_id = Uuid::new_v4();

    configure_route(
        &engine,
        "gemini-3.8-flash",
        "Gemini 3.8 Flash",
        ProviderKind::Vertex,
        "gemini-3.8-flash",
    );
    emit_served_pi_turn(
        &engine,
        thread_id,
        Uuid::new_v4(),
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::GithubCopilot,
    )
    .await;

    let err = gate(
        &engine,
        thread_id,
        msg_id,
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        None,
    )
    .await
    .unwrap_err();
    assert!(crate::engine::start_failure::awaits_owner(err.as_ref()));

    let (tool_use_id, req, _opts) = find_open_card(&pool, thread_id)
        .await
        .expect("billing card raised");
    assert!(!req.words_answer());
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events
          WHERE thread_id = $1 AND event_type = 'UserQuestionAsked'
            AND payload->>'tool_use_id' = $2",
    )
    .bind(thread_id)
    .bind(&tool_use_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!OpenRequest::of(&payload).unwrap().words_answer);

    // Answer the card and verify answered_question_recap excludes it.
    let grant_opt = req
        .choices
        .iter()
        .find_map(|(id, choice)| {
            matches!(choice, PermissionChoice::Grant { .. }).then(|| id.clone())
        })
        .expect("grant option");
    engine
        .event_bus
        .emit_card_answer(
            thread_id,
            ThreadEvent::UserQuestionAnswered {
                tool_use_id,
                answer: AnswerKind::Selected {
                    option_id: grant_opt,
                },
                quiet: false,
                compose: None,
            },
            EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                actor: Some(device_actor()),
                ..EventMeta::NONE
            },
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    assert!(
        answered_question_recap(&pool, engine.workspace_path(), thread_id)
            .await
            .is_none(),
        "ContinueOnMeteredBilling card must be excluded from answered_question_recap"
    );

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn metered_billing_legacy_wire_id_model_matching_and_mid_turn_pick_isolation() {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();
    let req1 = Uuid::new_v4();

    // Pinned ID `claude-opus-5-5` maps to upstream wire ID `claude-opus-5.5`.
    configure_route(
        &engine,
        "claude-opus-5-5",
        "Claude Opus 5.5",
        ProviderKind::Vertex,
        "claude-opus-5.5",
    );

    // Emit a LEGACY CodingAgentBillingObserved (model = None) whose ContextCaptured
    // stored the upstream wire ID `claude-opus-5.5` instead of pinned `claude-opus-5-5`.
    emit_served_pi_turn(
        &engine,
        thread_id,
        req1,
        "claude-opus-5-5",
        None,
        "claude-opus-5.5",
        BillingProvider::GithubCopilot,
    )
    .await;

    // A mid-turn rung pick (no request_event_id) must NOT corrupt attribution.
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CodingAgentSettingsChanged {
                model: Some("other-model".into()),
                reasoning_effort: None,
                coding_agent: CodingAgent::Pi,
                cc_session_id: None,
                claude_config_dir: None,
                claude_config_dir_explicit: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();

    let prior = latest_served_billing_for_model(
        &pool,
        engine.model_registry(),
        thread_id,
        "claude-opus-5-5",
    )
    .await
    .unwrap();
    assert_eq!(
        prior,
        Some((BillingProvider::GithubCopilot, BillingMode::Plan))
    );

    // Gate must fire for `claude-opus-5-5`.
    let err = gate(
        &engine,
        thread_id,
        Uuid::new_v4(),
        CodingAgent::Pi,
        Some("claude-opus-5-5"),
        None,
    )
    .await
    .unwrap_err();
    assert!(crate::engine::start_failure::awaits_owner(err.as_ref()));

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn metered_billing_ignores_startup_only_row_with_competing_side_question_and_rejected_dispatch(
) {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();

    configure_route(
        &engine,
        "gemini-3.8-flash",
        "Gemini 3.8 Flash",
        ProviderKind::Vertex,
        "gemini-3.8-flash",
    );

    // 1. Older served Plan turn on GitHub Copilot.
    emit_served_pi_turn(
        &engine,
        thread_id,
        Uuid::new_v4(),
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::GithubCopilot,
    )
    .await;

    // 2. Newer startup-only metered row (rejected before serving) + competing SideQuestion capture.
    let failed_req = Uuid::new_v4();
    let attr =
        BillingAttribution::known(BillingProvider::Vertex, BillingEvidenceSource::PiModelRoute);
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CodingAgentBillingObserved {
                coding_agent: CodingAgent::Pi,
                launch_id: Uuid::new_v4(),
                attribution: attr.clone(),
                billing_mode: attr.billing_mode(),
                model: Some("gemini-3.8-flash".into()),
            },
            meta: EventMeta {
                request_event_id: Some(failed_req),
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: pi_capture(
                "gemini-3.8-flash",
                ContextPurpose::SideQuestion,
                BillingProvider::Vertex,
            ),
            meta: EventMeta {
                request_event_id: Some(failed_req),
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();

    // Must still resolve to the older served Plan row and fire the gate on retry!
    let prior = latest_served_billing_for_model(
        &pool,
        engine.model_registry(),
        thread_id,
        "gemini-3.8-flash",
    )
    .await
    .unwrap();
    assert_eq!(
        prior,
        Some((BillingProvider::GithubCopilot, BillingMode::Plan))
    );

    let err = gate(
        &engine,
        thread_id,
        Uuid::new_v4(),
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        None,
    )
    .await
    .unwrap_err();
    assert!(crate::engine::start_failure::awaits_owner(err.as_ref()));

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn metered_billing_confirm_drift_recovery_effort_replay_and_no_repeat() {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();

    configure_route(
        &engine,
        "gemini-3.8-flash",
        "Gemini 3.8 Flash",
        ProviderKind::Vertex,
        "gemini-3.8-flash",
    );
    emit_served_pi_turn(
        &engine,
        thread_id,
        Uuid::new_v4(),
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::GithubCopilot,
    )
    .await;
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::CodingAgentSettingsChanged {
                model: Some("other-model".to_string()),
                reasoning_effort: Some("medium".to_string()),
                coding_agent: CodingAgent::Pi,
                cc_session_id: None,
                claude_config_dir: None,
                claude_config_dir_explicit: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();

    // Emit the user's MessageReceived with an explicit per-message reasoning_effort override.
    let msg_res = engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: message_received("Resume this task"),
            meta: EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap();
    let msg_id = msg_res.event_id;

    // Park on Vertex with explicit effort override "high".
    let err = gate(
        &engine,
        thread_id,
        msg_id,
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        Some("high"),
    )
    .await
    .unwrap_err();
    assert!(crate::engine::start_failure::awaits_owner(err.as_ref()));

    let (card1_id, req1, _opts1) = find_open_card(&pool, thread_id).await.expect("card 1");
    let grant1 = req1
        .choices
        .iter()
        .find_map(|(id, c)| matches!(c, PermissionChoice::Grant { .. }).then(|| id.clone()))
        .unwrap();

    // Owner taps Continue on Vertex, then simulate restart before settle -> recover_answers!
    engine
        .event_bus
        .emit_card_answer(
            thread_id,
            ThreadEvent::UserQuestionAnswered {
                tool_use_id: card1_id.clone(),
                answer: AnswerKind::Selected { option_id: grant1 },
                quiet: false,
                compose: None,
            },
            EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                actor: Some(device_actor()),
                ..EventMeta::NONE
            },
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    recover_answers(&engine).await;

    let cont1_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM events
          WHERE thread_id = $1 AND event_type = 'ContinuationRequested'
          ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    // Verify parked_start_source recovers the original message AND explicit effort override.
    let source1 = parked_start_source(&pool, thread_id, cont1_id)
        .await
        .unwrap();
    assert_eq!(
        source1.input.as_ref().map(|i| i.text.as_str()),
        Some("Resume this task")
    );
    assert_eq!(source1.reasoning_effort_override.as_deref(), Some("high"));
    assert_eq!(
        source1.model_override.as_deref(),
        Some("gemini-3.8-flash"),
        "the replay runs on the model the owner approved, not the thread's current pin"
    );

    // Now simulate target drift BEFORE continuation runs: Vertex -> xAI!
    configure_route(
        &engine,
        "gemini-3.8-flash",
        "Gemini 3.8 Flash",
        ProviderKind::XAi,
        "gemini-3.8-flash",
    );

    // Live gate on cont1_id MUST NOT accept Vertex approval for xAI; it raises replacement card 2.
    let err2 = gate(
        &engine,
        thread_id,
        cont1_id,
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        source1.reasoning_effort_override.as_deref(),
    )
    .await
    .unwrap_err();
    assert!(crate::engine::start_failure::awaits_owner(err2.as_ref()));

    let (card2_id, req2, _opts2) = find_open_card(&pool, thread_id).await.expect("card 2");
    assert_ne!(card2_id, card1_id);
    let target2 = MeteredBillingTarget::from_breadth(req2.breadth.as_deref().unwrap()).unwrap();
    assert_eq!(target2.target_provider, "xai");
    assert_eq!(target2.reasoning_effort_override.as_deref(), Some("high"));

    // Owner taps Continue on xAI.
    let grant2 = req2
        .choices
        .iter()
        .find_map(|(id, c)| matches!(c, PermissionChoice::Grant { .. }).then(|| id.clone()))
        .unwrap();
    engine
        .event_bus
        .emit_card_answer(
            thread_id,
            ThreadEvent::UserQuestionAnswered {
                tool_use_id: card2_id.clone(),
                answer: AnswerKind::Selected { option_id: grant2 },
                quiet: false,
                compose: None,
            },
            EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                actor: Some(device_actor()),
                ..EventMeta::NONE
            },
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    settle_answer(&engine, thread_id, &card2_id).await;

    let cont2_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM events
          WHERE thread_id = $1 AND event_type = 'ContinuationRequested'
          ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_ne!(cont2_id, cont1_id);

    // Live gate on cont2_id now passes with approved_billing_provider = Some(XAi)!
    let approved = gate(
        &engine,
        thread_id,
        cont2_id,
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        Some("high"),
    )
    .await
    .unwrap();
    assert_eq!(approved, Some(BillingProvider::XAi));

    // After serving on xAI, subsequent turns proceed without asking again.
    emit_served_pi_turn(
        &engine,
        thread_id,
        cont2_id,
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::XAi,
    )
    .await;
    let next_approved = gate(
        &engine,
        thread_id,
        Uuid::new_v4(),
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(next_approved, Some(BillingProvider::XAi));

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn grant_open_card(engine: &LucidosEngine, pool: &PgPool, thread_id: Uuid) -> String {
    let (card_id, request, _) = find_open_card(pool, thread_id).await.expect("an open card");
    let grant = request
        .choices
        .iter()
        .find_map(|(id, c)| matches!(c, PermissionChoice::Grant { .. }).then(|| id.clone()))
        .unwrap();
    engine
        .event_bus
        .emit_card_answer(
            thread_id,
            ThreadEvent::UserQuestionAnswered {
                tool_use_id: card_id.clone(),
                answer: AnswerKind::Selected { option_id: grant },
                quiet: false,
                compose: None,
            },
            EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                actor: Some(device_actor()),
                ..EventMeta::NONE
            },
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    settle_answer(engine, thread_id, &card_id).await;
    card_id
}

async fn latest_continuation(pool: &PgPool, thread_id: Uuid) -> Uuid {
    sqlx::query_scalar(
        "SELECT id FROM events
          WHERE thread_id = $1 AND event_type = 'ContinuationRequested'
          ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn gate_awaits_owner(engine: &LucidosEngine, thread_id: Uuid, origin_id: Uuid) {
    let err = gate(
        engine,
        thread_id,
        origin_id,
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        None,
    )
    .await
    .unwrap_err();
    assert!(crate::engine::start_failure::awaits_owner(err.as_ref()));
}

#[tokio::test]
async fn an_older_grant_does_not_outrank_the_owners_newest_answer() {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();
    let route_gemini_on = |provider| {
        configure_route(
            &engine,
            "gemini-3.8-flash",
            "Gemini 3.8 Flash",
            provider,
            "gemini-3.8-flash",
        )
    };

    route_gemini_on(ProviderKind::Vertex);
    emit_served_pi_turn(
        &engine,
        thread_id,
        Uuid::new_v4(),
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::GithubCopilot,
    )
    .await;
    let message_id = engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: message_received("Resume this task"),
            meta: EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id;

    gate_awaits_owner(&engine, thread_id, message_id).await;
    let vertex_card = grant_open_card(&engine, &pool, thread_id).await;
    let after_vertex_grant = latest_continuation(&pool, thread_id).await;

    route_gemini_on(ProviderKind::XAi);
    gate_awaits_owner(&engine, thread_id, after_vertex_grant).await;
    route_gemini_on(ProviderKind::Vertex);
    let xai_card = grant_open_card(&engine, &pool, thread_id).await;
    assert_ne!(xai_card, vertex_card);
    let after_xai_grant = latest_continuation(&pool, thread_id).await;

    gate_awaits_owner(&engine, thread_id, after_xai_grant).await;
    let (_, replacement, _) = find_open_card(&pool, thread_id)
        .await
        .expect("the newest answer named xAI, so Vertex asks again");
    let target =
        MeteredBillingTarget::from_breadth(replacement.breadth.as_deref().unwrap()).unwrap();
    assert_eq!(target.target_provider, "vertex");

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn metered_billing_cancel_and_model_repick_retire_card_and_return_status_to_idle() {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();

    configure_route(
        &engine,
        "gemini-3.8-flash",
        "Gemini 3.8 Flash",
        ProviderKind::Vertex,
        "gemini-3.8-flash",
    );
    emit_served_pi_turn(
        &engine,
        thread_id,
        Uuid::new_v4(),
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::GithubCopilot,
    )
    .await;

    // 1. Cancel path.
    let msg1 = Uuid::new_v4();
    let _ = gate(
        &engine,
        thread_id,
        msg1,
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        None,
    )
    .await
    .unwrap_err();
    let (card1_id, req1, _) = find_open_card(&pool, thread_id).await.unwrap();
    let cancel_opt = req1
        .choices
        .iter()
        .find_map(|(id, c)| matches!(c, PermissionChoice::Refuse).then(|| id.clone()))
        .unwrap();
    engine
        .event_bus
        .emit_card_answer(
            thread_id,
            ThreadEvent::UserQuestionAnswered {
                tool_use_id: card1_id.clone(),
                answer: AnswerKind::Selected {
                    option_id: cancel_opt,
                },
                quiet: false,
                compose: None,
            },
            EventMeta {
                channel: Some(EventChannel::CODING_AGENT),
                actor: Some(device_actor()),
                ..EventMeta::NONE
            },
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    settle_answer(&engine, thread_id, &card1_id).await;
    let status1: String =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status1, "idle");

    // 2. Re-pick model while card is open.
    let msg2 = Uuid::new_v4();
    let _ = gate(
        &engine,
        thread_id,
        msg2,
        CodingAgent::Pi,
        Some("gemini-3.8-flash"),
        None,
    )
    .await
    .unwrap_err();
    assert!(find_open_card(&pool, thread_id).await.is_some());

    // Picking the same model (e.g. effort change) keeps the card open.
    assert!(!retire_open_for_model_change(
        &engine,
        thread_id,
        "gemini-3.8-flash",
        Some(device_actor()),
    )
    .await
    .unwrap());
    assert!(find_open_card(&pool, thread_id).await.is_some());

    // Picking a different model retires the card and emits ResponseCanceled -> idle.
    assert!(retire_open_for_model_change(
        &engine,
        thread_id,
        "claude-opus-5-5",
        Some(device_actor()),
    )
    .await
    .unwrap());
    assert!(find_open_card(&pool, thread_id).await.is_none());
    let status2: String =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status2, "idle");

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn metered_billing_side_question_gating_copilot_only_passthrough_and_non_pi_exclusion() {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let thread_id = Uuid::new_v4();

    // Unapproved Plan -> TokenMetered thread refuses side questions fail-closed.
    configure_route(
        &engine,
        "gemini-3.8-flash",
        "Gemini 3.8 Flash",
        ProviderKind::Vertex,
        "gemini-3.8-flash",
    );
    emit_served_pi_turn(
        &engine,
        thread_id,
        Uuid::new_v4(),
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::GithubCopilot,
    )
    .await;
    assert_eq!(
        check_side_question(
            &engine,
            thread_id,
            &CodingAgent::Pi.agent_id(),
            Some("gemini-3.8-flash")
        )
        .await,
        Err(SideQuestionFailure::Refused(SIDE_QUESTION_REFUSAL))
    );
    assert_eq!(
        check_side_question(
            &engine,
            thread_id,
            &CodingAgent::ClaudeCode.agent_id(),
            Some("gemini-3.8-flash"),
        )
        .await,
        Ok(None),
        "an agent on its own CLI account never reaches the side-question gate"
    );

    // Native ClaudeCode and Codex are excluded from the pre-spawn gate (ADR 0906).
    assert_eq!(
        gate(
            &engine,
            thread_id,
            Uuid::new_v4(),
            CodingAgent::ClaudeCode,
            Some("gemini-3.8-flash"),
            None,
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        gate(
            &engine,
            thread_id,
            Uuid::new_v4(),
            CodingAgent::Codex,
            Some("gemini-3.8-flash"),
            None,
        )
        .await
        .unwrap(),
        None
    );

    // Ordinary metered side question (already TokenMetered) passes with approved provider.
    let metered_thread = Uuid::new_v4();
    emit_served_pi_turn(
        &engine,
        metered_thread,
        Uuid::new_v4(),
        "gemini-3.8-flash",
        Some("gemini-3.8-flash"),
        "gemini-3.8-flash",
        BillingProvider::Vertex,
    )
    .await;
    assert_eq!(
        check_side_question(
            &engine,
            metered_thread,
            &CodingAgent::Pi.agent_id(),
            Some("gemini-3.8-flash")
        )
        .await,
        Ok(Some(BillingProvider::Vertex))
    );

    // ADR 0836: Copilot-only model row stays Plan and never triggers the metered-billing gate.
    configure_route(
        &engine,
        "copilot-only-model",
        "Copilot Only",
        ProviderKind::GitHubCopilot,
        "copilot-only-model",
    );
    let copilot_thread = Uuid::new_v4();
    emit_served_pi_turn(
        &engine,
        copilot_thread,
        Uuid::new_v4(),
        "copilot-only-model",
        Some("copilot-only-model"),
        "copilot-only-model",
        BillingProvider::GithubCopilot,
    )
    .await;
    assert_eq!(
        gate(
            &engine,
            copilot_thread,
            Uuid::new_v4(),
            CodingAgent::Pi,
            Some("copilot-only-model"),
            None,
        )
        .await
        .unwrap(),
        Some(BillingProvider::GithubCopilot)
    );
    assert!(find_open_card(&pool, copilot_thread).await.is_none());

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn unverifiable_billing_after_plan_history_refuses_instead_of_launching_unpinned() {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let model = "gemini-3.8-flash";
    configure_route(
        &engine,
        model,
        "Gemini 3.8 Flash",
        ProviderKind::GitHubCopilot,
        model,
    );
    let plan_thread = Uuid::new_v4();
    emit_served_pi_turn(
        &engine,
        plan_thread,
        Uuid::new_v4(),
        model,
        Some(model),
        model,
        BillingProvider::GithubCopilot,
    )
    .await;
    let unroutable = ModelRouting {
        label: "Gemini 3.8 Flash".to_string(),
        ..ModelRouting::default()
    };
    engine
        .model_registry()
        .write()
        .unwrap()
        .insert(model.to_string(), unroutable);

    let refusal = gate(
        &engine,
        plan_thread,
        Uuid::new_v4(),
        CodingAgent::Pi,
        Some(model),
        None,
    )
    .await
    .unwrap_err();
    assert!(!crate::engine::start_failure::awaits_owner(
        refusal.as_ref()
    ));
    assert!(
        refusal
            .to_string()
            .contains(BillingProvider::GithubCopilot.label()),
        "{refusal}"
    );
    assert!(find_open_card(&pool, plan_thread).await.is_none());
    assert_eq!(
        check_side_question(
            &engine,
            plan_thread,
            &CodingAgent::Pi.agent_id(),
            Some(model)
        )
        .await,
        Err(SideQuestionFailure::Refused(
            SIDE_QUESTION_UNVERIFIED_REFUSAL
        ))
    );

    let no_history = Uuid::new_v4();
    assert_eq!(
        gate(
            &engine,
            no_history,
            Uuid::new_v4(),
            CodingAgent::Pi,
            Some(model),
            None,
        )
        .await
        .unwrap(),
        None,
        "with no plan history, unresolved billing is not a plan-to-metered move"
    );

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_versioned_served_model_id_still_counts_as_served_plan_history() {
    let (pool, db) = setup_test_db().await;
    let (engine, _ws) = boot_mock_engine(&db).await;
    let model = "gemini-3.8-flash";
    configure_route(
        &engine,
        model,
        "Gemini 3.8 Flash",
        ProviderKind::GitHubCopilot,
        model,
    );
    let thread_id = Uuid::new_v4();
    emit_served_pi_turn(
        &engine,
        thread_id,
        Uuid::new_v4(),
        model,
        Some(model),
        "gemini-3.8-flash-001",
        BillingProvider::GithubCopilot,
    )
    .await;
    configure_route(
        &engine,
        model,
        "Gemini 3.8 Flash",
        ProviderKind::Vertex,
        model,
    );

    let err = gate(
        &engine,
        thread_id,
        Uuid::new_v4(),
        CodingAgent::Pi,
        Some(model),
        None,
    )
    .await
    .unwrap_err();
    assert!(crate::engine::start_failure::awaits_owner(err.as_ref()));
    assert!(find_open_card(&pool, thread_id).await.is_some());

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}
