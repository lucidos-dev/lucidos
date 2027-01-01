mod common;
pub use lucidos_core::{core, engine, ports};

use chrono::Utc;
use common::{seed_chat_thread, setup_test_db, start_cc_session, teardown_test_db};
use lucidos_core::engine::event_bus::{
    BusEvent, EventBus, EventBusEmitter, HistoricalReplay, OrdinarySubmissionIntent, SystemEvent,
};
use lucidos_core::engine::thread_events::{AnswerKind, EventMeta, ThreadEvent};
use lucidos_store::core::secret_store::{OAuthAccessToken, OAuthRefreshToken, Secret};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

const ACCESS: &str = "fixture-opaque-access-value";
const REFRESH: &str = "fixture-opaque-refresh-value";

fn domain(payload: Value) -> SystemEvent {
    SystemEvent::DomainEvent {
        event_type: "FixtureRecorded".into(),
        payload,
        depth: 0,
        transient: false,
        actor: None,
    }
}

async fn fixture_account(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO oauth_accounts (provider, access_token, refresh_token, scopes) \
         VALUES ('fixture', $1, $2, '')",
    )
    .bind(Secret::<OAuthAccessToken>::new(ACCESS))
    .bind(Secret::<OAuthRefreshToken>::new(REFRESH))
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn oauth_redaction_is_shared_by_live_frames_and_durable_rows_across_rotation() {
    let (pool, db) = setup_test_db().await;
    fixture_account(&pool).await;
    let (bus, _parent_callbacks) = EventBus::new(pool.clone());
    let mut live = bus.subscribe();
    let input = json!({
        "summary": REFRESH,
        "nested": [{(ACCESS): format!("text {REFRESH}"), "[REDACTED]": "keep this"}],
        "n": 3,
    });
    let expected = json!({
        "summary": "[REDACTED]",
        "nested": [{"[REDACTED] (2)": "text [REDACTED]", "[REDACTED]": "keep this"}],
        "n": 3,
    });
    let single = bus
        .emit(BusEvent::System(domain(input.clone())))
        .await
        .unwrap()
        .unwrap();
    bus.emit_system_batch(vec![
        domain(input.clone()),
        domain(json!({"summary": "safe"})),
    ])
    .await
    .unwrap();
    let historical_id = Uuid::new_v4();
    bus.replay_historical_event(HistoricalReplay {
        event_id: historical_id,
        aggregate: "fixture",
        aggregate_id: Some("fixture"),
        event_type: "FixtureRecorded",
        payload: &input,
        thread_id: None,
        created: None,
        broadcast: true,
    })
    .await
    .unwrap()
    .unwrap();

    sqlx::query("UPDATE oauth_accounts SET access_token = $1, refresh_token = NULL")
        .bind(Secret::<OAuthAccessToken>::new("fixture-new-access-value"))
        .execute(&pool)
        .await
        .unwrap();

    let mut observed = Vec::new();
    for _ in 0..4 {
        let frame = live.try_recv().unwrap();
        let BusEvent::System(event) = frame.typed else {
            panic!("expected system frame");
        };
        let stored: (i64, String, Value) =
            sqlx::query_as("SELECT sequence, event_type, payload FROM events WHERE id = $1")
                .bind(frame.event_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        observed.push((frame.event_id, frame.seq, event.to_payload(), stored));
    }
    pool.close().await;
    teardown_test_db(&db).await;

    assert_eq!(observed[0].0, single.event_id);
    assert_eq!(observed[3].0, historical_id);
    for (i, (_, sequence, live, (stored_sequence, event_type, stored))) in
        observed.into_iter().enumerate()
    {
        assert_eq!(sequence, Some(stored_sequence));
        assert_eq!(event_type, "FixtureRecorded");
        assert_eq!(live, stored);
        if i == 2 {
            assert_eq!(stored, json!({"summary": "safe"}));
        } else {
            assert_eq!(stored, expected);
        }
    }
}

#[tokio::test]
async fn oauth_redaction_preserves_thread_event_linkage() {
    use lucidos_core::engine::thread_events::{ActorMode, CodingAgent, MessageOrigin};

    let (pool, db) = setup_test_db().await;
    fixture_account(&pool).await;
    let (bus, _parent_callbacks) = EventBus::new(pool.clone());
    let thread_id = seed_chat_thread(&bus, "fixture request").await;
    start_cc_session(&bus, thread_id, "fixture", None).await;
    let request_event_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'MessageReceived'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut live = bus.subscribe();
    let caller_id = Uuid::new_v4();
    let meta = EventMeta {
        request_event_id: Some(request_event_id),
        event_id: Some(caller_id),
        actor: Some(MessageOrigin::Api {
            user_agent: Some(ACCESS.into()),
            mode: ActorMode::Agent,
            source_thread_id: Some(thread_id),
            emitting_trigger_id: None,
        }),
        ..EventMeta::NONE
    };
    let results = bus
        .emit_atomically(
            thread_id,
            vec![(
                ThreadEvent::CodingAgentToolCalled {
                    name: "Bash".into(),
                    args: json!({"command": format!("fixture {ACCESS}"), (REFRESH): [REFRESH]}),
                    description: format!("fixture {REFRESH}"),
                    coding_agent: CodingAgent::ClaudeCode,
                    tool_use_id: "fixture-invocation".into(),
                    parent_tool_use_id: Some("fixture-parent".into()),
                    api_call_id: None,
                },
                meta,
            )],
        )
        .await
        .unwrap()
        .unwrap();
    let frame = live.try_recv().unwrap();
    let BusEvent::Thread {
        event,
        meta,
        thread_id: live_thread_id,
    } = frame.typed
    else {
        panic!("expected typed thread frame");
    };
    let (stored_type, stored): (String, Value) =
        sqlx::query_as("SELECT event_type, payload FROM events WHERE id = $1")
            .bind(caller_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    teardown_test_db(&db).await;

    assert_eq!(stored_type, "CodingAgentToolCalled");
    assert_eq!(results[0].event_id, caller_id);
    assert_eq!(frame.event_id, caller_id);
    assert_eq!(live_thread_id, thread_id);
    assert_eq!(meta.request_event_id, Some(request_event_id));
    assert_eq!(event.to_payload(&meta), stored);
    assert_eq!(stored["name"], "Bash");
    assert_eq!(stored["tool_use_id"], "fixture-invocation");
    assert_eq!(stored["parent_tool_use_id"], "fixture-parent");
    assert_eq!(stored["description"], "fixture [REDACTED]");
    assert_eq!(stored["actor"]["user_agent"], "[REDACTED]");
    assert_eq!(stored["actor"]["source_thread_id"], thread_id.to_string());
    assert_eq!(
        stored["args"],
        json!({"command": "fixture [REDACTED]", "[REDACTED]": ["[REDACTED]"]})
    );
}

#[tokio::test]
async fn oauth_redaction_covers_live_aggregates_and_transient_text() {
    let (pool, db) = setup_test_db().await;
    fixture_account(&pool).await;
    let (bus, _parent_callbacks) = EventBus::new(pool.clone());
    let thread_id = seed_chat_thread(&bus, "fixture request").await;
    sqlx::query(
        "UPDATE thread_summaries SET title = NULL, first_message = $2 WHERE thread_id = $1",
    )
    .bind(thread_id)
    .bind(format!("{}{REFRESH}", "a".repeat(29)))
    .execute(&pool)
    .await
    .unwrap();
    let mut live = bus.subscribe();
    let emit = |event| BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta::NONE,
    };
    bus.emit(emit(ThreadEvent::ThreadReadRequested {
        parent_report: false,
    }))
    .await
    .unwrap();
    let frame = live.try_recv().unwrap();
    let title = frame.aggregate.unwrap().title;
    assert!(
        !title.contains("fixture"),
        "title used raw preview: {title}"
    );
    assert_eq!(title, format!("{}[REDACTED]", "a".repeat(29)));

    bus.emit(emit(ThreadEvent::LlmCallRetried {
        reason: REFRESH.into(),
    }))
    .await
    .unwrap();
    let frame = live.try_recv().unwrap();
    assert!(
        matches!(frame.typed, BusEvent::Thread { event: ThreadEvent::LlmCallRetried { reason }, .. } if reason == "[REDACTED]")
    );
    assert!(frame.seq.is_none());

    sqlx::query("ALTER TABLE oauth_accounts RENAME TO unavailable_oauth_accounts")
        .execute(&pool)
        .await
        .unwrap();
    let reason = lucidos_core::core::oauth_event_content::MASK_LOOKUP_FAILURE;
    let failure = bus
        .emit(emit(ThreadEvent::ResponseFailed {
            error: reason.into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        }))
        .await
        .unwrap()
        .unwrap();
    let stored: String = sqlx::query_scalar("SELECT payload->>'error' FROM events WHERE id = $1")
        .bind(failure.event_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, reason);
    let frame = live.try_recv().unwrap();
    assert!(frame.aggregate.is_none());
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn oauth_redaction_sanitizes_typed_system_content_and_skips_empty_and_schema_only_batches() {
    let (pool, db) = setup_test_db().await;
    fixture_account(&pool).await;
    for sql in [
        "ALTER TABLE oauth_accounts RENAME TO fixture_oauth_accounts",
        "CREATE SEQUENCE fixture_oauth_lookups",
        "CREATE VIEW oauth_accounts AS SELECT provider, created_at, refresh_token, \
         CASE WHEN nextval('fixture_oauth_lookups') > 0 THEN access_token END AS access_token \
         FROM fixture_oauth_accounts",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    let (bus, _parent_callbacks) = EventBus::new(pool.clone());
    let queue_completion = || SystemEvent::ThreadQueueCompleted {
        entry_id: Uuid::new_v4(),
    };
    bus.emit_system_batch(vec![]).await.unwrap();
    bus.emit_system_batch(vec![queue_completion(), queue_completion()])
        .await
        .unwrap();
    let before: bool = sqlx::query_scalar("SELECT is_called FROM fixture_oauth_lookups")
        .fetch_one(&pool)
        .await
        .unwrap();

    let mut live = bus.subscribe();
    bus.emit_system_batch(vec![
        SystemEvent::MemoryCorrected {
            search_query: format!("find {ACCESS}"),
            wrong_fact: REFRESH.into(),
            removed: vec![],
            correction: Some("unrelated".into()),
            recorded_at: Utc::now(),
            actor: None,
        },
        domain(json!({"summary": REFRESH})),
        queue_completion(),
    ])
    .await
    .unwrap();
    let after: i64 = sqlx::query_scalar("SELECT last_value FROM fixture_oauth_lookups")
        .fetch_one(&pool)
        .await
        .unwrap();
    let frame = live.try_recv().unwrap();
    let BusEvent::System(event) = frame.typed else {
        panic!("expected typed system frame");
    };
    let stored: Value = sqlx::query_scalar("SELECT payload FROM events WHERE id = $1")
        .bind(frame.event_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    teardown_test_db(&db).await;

    assert!(!before);
    assert_eq!(after, 1);
    assert_eq!(event.event_type(), "MemoryCorrected");
    assert_eq!(stored, event.to_payload());
    assert_eq!(stored["data"]["search_query"], "find [REDACTED]");
    assert_eq!(stored["data"]["wrong_fact"], "[REDACTED]");
    assert_eq!(stored["data"]["correction"], "unrelated");
}

#[tokio::test]
async fn oauth_redaction_refuses_an_acceptance_when_the_immutable_intent_would_leak() {
    use lucidos_core::engine::thread_events::{input_order::InputOrder, MessageOrigin};
    let (pool, db) = setup_test_db().await;
    fixture_account(&pool).await;
    let (bus, _parent_callbacks) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let id = Uuid::new_v4();
    let actor = MessageOrigin::Device {
        device_id: "fixture-owner".into(),
    };
    let request = serde_json::from_value(json!({
        "type": "agent-chat", "thread_id": thread, "event_id": id,
        "message": format!("request {ACCESS}"), "mode": "human", "origin": actor,
    }))
    .unwrap();
    let intent = OrdinarySubmissionIntent::new(thread, id, &request).unwrap();
    let order = InputOrder::default();
    let mut live = bus.subscribe();
    let refusal = bus
        .accept_ordinary_submission(request, actor, &order, None, None, intent)
        .await;
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM events WHERE event_type = 'OrdinarySubmissionAccepted'), \
                (SELECT count(*) FROM thread_queue)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;
    teardown_test_db(&db).await;

    let error = refusal
        .err()
        .expect("an immutable intent cannot be rewritten")
        .to_string();
    assert!(!error.contains(ACCESS));
    assert!(error.contains("OAuth"));
    assert_eq!(counts, (0, 0));
    assert!(live.try_recv().is_err());
}

#[tokio::test]
async fn oauth_redaction_consumes_the_original_compose_answer_before_persisting_the_masked_copy() {
    let (pool, db) = setup_test_db().await;
    fixture_account(&pool).await;
    let (bus, _parent_callbacks) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let text = format!("fixture {ACCESS}");
    let epoch: i64 = sqlx::query_scalar(
        "INSERT INTO thread_summaries (thread_id,title,source,message_count,last_activity,has_response,compose_text) \
         VALUES ($1,'Fixture draft','chat',0,now(),false,$2) RETURNING compose_epoch",
    ).bind(thread).bind(&text).fetch_one(&pool).await.unwrap();
    bus.emit_question_answer(
        thread,
        ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: "fixture-question".into(),
            answer: AnswerKind::FreeText {
                text,
                image_hashes: vec![],
            },
            quiet: false,
        },
        EventMeta::NONE,
        None,
        Some(epoch),
    )
    .await
    .unwrap()
    .expect("the answer must persist");
    let stored: Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'UserQuestionAnswered'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    let compose: String =
        sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id = $1")
            .bind(thread)
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    teardown_test_db(&db).await;

    assert!(
        compose.is_empty(),
        "the compose slot still holds its submitted text"
    );
    assert_eq!(stored["answer"]["text"], "fixture [REDACTED]");
}
