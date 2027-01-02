use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use lucidos_agent_loop::test_support::reqwest;
use lucidos_engine::core::draft_submission::{
    DraftSubmissionAuthority, SavedDraftRow, SavedDraftSnapshot, SubmitDraftRequest,
    SAVED_DRAFT_COLS,
};
use lucidos_engine::engine::event_bus::{BusEvent, EventBus, PreparedDraftSubmission};
use lucidos_engine::engine::thread_events::{ActorMode, EventMeta, MessageOrigin, ThreadEvent};
use lucidos_engine::engine::thread_queue::{ExecutableEntry, ThreadQueueRequest};
use lucidos_engine::engine::LucidosEngine;

async fn refresh_snapshot(pool: &PgPool, prepared: &mut PreparedDraftSubmission) {
    let raw: SavedDraftRow = sqlx::query_as(&format!(
        "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
    ))
    .bind(prepared.request.thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    prepared.snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    prepared.request.expected_revision = prepared.snapshot.draft_revision();
    prepared.request.expected_epoch = prepared.snapshot.report().compose_epoch;
}

async fn fixture(pool: &PgPool) -> PreparedDraftSubmission {
    let thread = Uuid::new_v4();
    let caller = Uuid::new_v4();
    let instruction_event_id = open_turn(
        pool,
        caller,
        MessageOrigin::Device {
            device_id: "test-owner".into(),
        },
    )
    .await;
    sqlx::query("INSERT INTO thread_summaries (thread_id,title,source,message_count,last_activity,has_response,compose_text) VALUES ($1,'Saved draft','chat',0,now(),false,'saved text')")
        .bind(thread).execute(pool).await.unwrap();
    let sql = format!("SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1");
    let raw: SavedDraftRow = sqlx::query_as(&sql)
        .bind(thread)
        .fetch_one(pool)
        .await
        .unwrap();
    let snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    let request = SubmitDraftRequest {
        thread_id: thread,
        expected_revision: snapshot.draft_revision(),
        expected_epoch: snapshot.report().compose_epoch,
        retry_key: Uuid::new_v4(),
    };
    let actor = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(caller),
        emitting_trigger_id: None,
    };
    let queue_request = ThreadQueueRequest::AgentChat {
        hook_args: Default::default(),
        user_addressing: None,
        message: "saved text".into(),
        thread_id: thread,
        depth: 0,
        event_id: Some(Uuid::new_v4().to_string()),
        image_hashes: vec![],
        device_id: None,
        app_context: None,
        file_context: None,
        url_context: None,
        conflict_change_id: None,
        model: None,
        reasoning_effort: None,
        provider: None,
        use_coding_agent: Some(false),
        repo_id: None,
        cc_model: None,
        coding_agent: None,
        title: None,
        mode: ActorMode::Human,
        origin: None,
        parent_thread_id: None,
        spawning_event_id: None,
        wake_mode: None,
        app_id: None,
        integrated: false,
        review: None,
        spawning_trigger_id: None,
    };
    PreparedDraftSubmission {
        request,
        snapshot,
        queue_request,
        actor,
        authority: DraftSubmissionAuthority::StandingInstruction {
            instruction_event_id,
        },
    }
}

fn copy(prepared: &PreparedDraftSubmission) -> PreparedDraftSubmission {
    PreparedDraftSubmission {
        request: prepared.request.clone(),
        snapshot: prepared.snapshot.clone(),
        queue_request: prepared.queue_request.clone(),
        actor: prepared.actor.clone(),
        authority: prepared.authority.clone(),
    }
}

async fn open_turn(pool: &PgPool, caller: Uuid, origin: MessageOrigin) -> Uuid {
    EventBus::new(pool.clone())
        .0
        .emit(BusEvent::Thread {
            thread_id: caller,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "instruction".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: origin.mode(),
                model: None,
                reasoning_effort: None,
                origin: Some(origin),
            },
            meta: EventMeta {
                channel: Some(lucidos_engine::engine::thread_events::EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id
}

pub async fn run_accepted_saved_chat_executes_with_original_identity_and_saved_provenance(
    engine: Arc<LucidosEngine>,
    pool: PgPool,
    workspace_path: &Path,
) {
    let registry = lucidos_engine::llm::model_registry::empty();
    registry.write().unwrap().insert(
        "mock".into(),
        lucidos_engine::llm::model_registry::ModelRouting::single(
            lucidos_engine::llm::ProviderKind::OpenAi,
            "mock",
        ),
    );
    let service = lucidos_agent_loop::engine::draft_submission::DraftSubmissionService {
        bus: &engine.event_bus,
        pool: &pool,
        trigger_configs: &engine.trigger_configs,
        workspace: workspace_path,
        defaults: lucidos_engine::core::ModelDefaults {
            registry: &registry,
            fallback_model: "mock",
        },
        configured: &[lucidos_engine::llm::ProviderKind::OpenAi],
    };
    let image_hashes: Vec<String> = [1, 2]
        .into_iter()
        .map(|color| {
            let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                1,
                1,
                image::Rgba([color, 0, 0, 255]),
            ));
            let mut bytes = std::io::Cursor::new(Vec::new());
            image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            lucidos_engine::core::blobs::write_blob_for_test(workspace_path, &bytes.into_inner())
                .unwrap()
                .hash
        })
        .collect();
    for (state, text, hashes, lose_image) in [
        ("composing", "saved text", vec![], false),
        ("active", "saved text", vec![], false),
        ("composing", "", image_hashes.clone(), false),
        (
            "active",
            "saved text\n",
            vec![
                image_hashes[1].clone(),
                image_hashes[0].clone(),
                image_hashes[1].clone(),
            ],
            false,
        ),
        ("active", "saved text", image_hashes.clone(), true),
    ] {
        let mut prepared = fixture(&pool).await;
        sqlx::query("UPDATE thread_summaries SET state=$2,compose_mode='lucidos',compose_text=$3,compose_images=$4 WHERE thread_id=$1")
            .bind(prepared.request.thread_id)
            .bind(state)
            .bind(text)
            .bind(json!(hashes))
            .execute(&pool)
            .await
            .unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let retry = copy(&prepared);
        let receipt = service
            .submit(prepared.request, prepared.actor, prepared.authority)
            .await
            .unwrap();
        let queued: serde_json::Value =
            sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                .bind(receipt.queue_entry_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let message_id = Uuid::parse_str(queued["event_id"].as_str().unwrap()).unwrap();
        if lose_image {
            let blob =
                lucidos_engine::core::blobs::resolve_blob(workspace_path, &hashes[0]).unwrap();
            std::fs::remove_file(blob.path.real()).unwrap();
        }
        engine
            .clone()
            .execute_thread_queue_entry(ExecutableEntry {
                id: receipt.queue_entry_id,
                request: serde_json::from_value(queued).unwrap(),
            })
            .await
            .unwrap();
        let messages: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
            "SELECT id,payload FROM events WHERE aggregate_id=$1 AND event_type='MessageReceived' ORDER BY sequence"
        ).bind(receipt.thread_id.to_string()).fetch_all(&pool).await.unwrap();
        assert_eq!(messages.len(), 1, "{state}: exactly one accepted message");
        assert_eq!(messages[0].0, message_id);
        assert_eq!(messages[0].1["text"], text);
        assert_eq!(
            messages[0]
                .1
                .get("user_image_hashes")
                .cloned()
                .unwrap_or_else(|| json!([])),
            json!(hashes)
        );
        assert_eq!(messages[0].1["mode"], "human");
        assert_eq!(messages[0].1["origin"]["kind"], "saved_draft");
        assert_eq!(
            messages[0].1["origin"]["submission_event_id"],
            json!(receipt.event_id)
        );
        assert!(messages[0].1["device_id"].is_null());
        let responses: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE aggregate_id=$1 AND event_type='ResponseGenerated'",
        )
        .bind(receipt.thread_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            responses,
            i64::from(!lose_image),
            "{state}: the real mock-backed chat turn completes"
        );
        let failures: Vec<Option<Uuid>> = sqlx::query_scalar(
            "SELECT (payload->>'request_event_id')::uuid FROM events WHERE aggregate_id=$1 AND event_type='ResponseFailed'",
        )
        .bind(receipt.thread_id.to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            failures,
            if lose_image {
                vec![Some(message_id)]
            } else {
                vec![]
            }
        );
        assert_eq!(
            service
                .submit(retry.request, retry.actor, retry.authority)
                .await
                .unwrap(),
            receipt
        );
    }
    let context_thread = Uuid::new_v4();
    let request = json!({
        "type": "agent-chat", "message": "Use the selected context", "mode": "human",
        "thread_id": context_thread, "event_id": Uuid::new_v4().to_string(),
        "model": "mock", "provider": "openai",
        "app_context": {"app_id": "sample-app"},
        "file_context": "[repo:sample] src/lib.rs:3-8",
        "url_context": {"url": "https://example.com", "title": "Reference", "content": "Selected page"},
    });
    engine
        .clone()
        .execute_thread_queue_entry(ExecutableEntry {
            id: Uuid::new_v4(),
            request: serde_json::from_value(request).unwrap(),
        })
        .await
        .unwrap();
    let captures: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload FROM events WHERE aggregate_id=$1 AND event_type='ContextCaptured'",
    )
    .bind(context_thread.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    for name in ["App Context", "File Context", "URL Context"] {
        assert!(
            captures.iter().any(
                |capture| capture["sections"]
                    .as_array()
                    .is_some_and(
                        |sections| sections.iter().any(|section| section["name"] == name
                            && section["content_chars"]
                                .as_u64()
                                .is_some_and(|size| size > 0))
                    )
            ),
            "queued execution lost {name}: {captures:?}"
        );
    }
    sqlx::raw_sql(
        "CREATE FUNCTION reject_queued_message_for_test() RETURNS trigger AS $$
         BEGIN IF NEW.event_type = 'MessageReceived' THEN
             RAISE EXCEPTION 'simulated message append failure';
         END IF; RETURN NEW; END; $$ LANGUAGE plpgsql;
         CREATE TRIGGER reject_queued_message_for_test BEFORE INSERT ON events
         FOR EACH ROW EXECUTE FUNCTION reject_queued_message_for_test();",
    )
    .execute(&pool)
    .await
    .unwrap();
    let failed = engine
        .clone()
        .execute_thread_queue_entry(ExecutableEntry {
            id: Uuid::new_v4(),
            request: serde_json::from_value(json!({
                "type":"agent-chat", "message":"ordinary failed append", "mode":"human",
                "thread_id":Uuid::new_v4(), "event_id":Uuid::new_v4(),
                "model":"mock", "provider":"openai",
            }))
            .unwrap(),
        })
        .await;
    assert!(
        failed.is_err(),
        "ordinary queue executor swallowed an append failure"
    );
    sqlx::raw_sql("DROP TRIGGER reject_queued_message_for_test ON events; DROP FUNCTION reject_queued_message_for_test();")
        .execute(&pool).await.unwrap();
    verify_ordinary_http_acceptance(engine.clone()).await;
    lucidos_api::test_support::verify_submit_draft_transports_for_test(engine.clone()).await;
    engine.mark_shutting_down();
    drop(engine);
    pool.close().await;
}

async fn verify_ordinary_http_acceptance(engine: std::sync::Arc<LucidosEngine>) {
    let pool = engine.pool().clone();
    let device = "ordinary-http-test-device";
    sqlx::query("INSERT INTO devices (id) VALUES ($1)")
        .bind(device)
        .execute(&pool)
        .await
        .unwrap();
    let mut policy = engine.thread_queue.policy().await;
    policy.max_concurrent_total = engine.thread_queue.user_entries().await.len() + 1;
    policy.reserved_background = 0;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        engine.thread_queue.set_policy(policy, None),
    )
    .await
    .expect("HTTP fixture policy drain finishes")
    .unwrap();
    let guard = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        engine
            .thread_queue
            .acquire_user_slot(Uuid::new_v4(), "hold synthetic capacity".into()),
    )
    .await
    .expect("HTTP fixture acquires its only user slot");
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    let app = lucidos_api::api::create_router(
        engine.clone(),
        pool.clone(),
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        engine.workspace_path().to_path_buf(),
        scheduler,
        chrono::Utc::now(),
        lucidos_api::test_support::no_event_hooks(),
    );
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!(
        "http://{}/api/v1/chat/stream",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    let fit_url = url.replace("/chat/stream", "/widgets/fit-report");
    let request_id = Uuid::new_v4().to_string();
    let answer = lucidos_engine::engine::pending_answers::await_answer(
        &engine.pending_widget_fits,
        &request_id,
        Some(device),
    );
    let fit_body = json!({"request_id": request_id, "device_id": device, "boxes": []});
    let mut unsigned = axum::http::HeaderMap::new();
    unsigned.insert("x-lucidos-device-id", device.parse().unwrap());
    let wrong =
        lucidos_api::api::gateway_stamp::test_support::session_device_headers("other-device");
    for headers in [unsigned, wrong] {
        let response = client
            .post(&fit_url)
            .headers(headers)
            .json(&fit_body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 409);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["reason"],
            "fit-check-for-another-device"
        );
    }
    let session = lucidos_api::api::gateway_stamp::test_support::session_device_headers(device);
    let response = client
        .post(&fit_url)
        .headers(session)
        .json(&fit_body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert!(answer.await.unwrap().is_empty());

    let people_thread = Uuid::new_v4();
    let people_id = Uuid::new_v4();
    let people_actor = MessageOrigin::Device {
        device_id: device.into(),
    };
    let people_request: ThreadQueueRequest = serde_json::from_value(json!({
        "type":"agent-chat", "mode":"human", "thread_id":people_thread,
        "event_id":people_id, "message":"synthetic user-only message", "origin":people_actor,
        "user_addressing":{"mentions":["synthetic-recipient"], "agent_mentioned":false},
    }))
    .unwrap();
    let people_intent = lucidos_engine::engine::event_bus::OrdinarySubmissionIntent::new(
        people_thread,
        people_id,
        &people_request,
    )
    .unwrap();
    engine
        .event_bus
        .accept_ordinary_submission(
            people_request,
            people_actor,
            &engine.input_order,
            None,
            None,
            people_intent,
        )
        .await
        .unwrap();
    engine.thread_queue.drain().await;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let posted: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE id=$1 AND event_type='UserOnlyMessagePosted')")
                .bind(people_id).fetch_one(&pool).await.unwrap();
            if posted { break; }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await.expect("people-only content bypasses full agent capacity");
    let headers = lucidos_api::api::gateway_stamp::test_support::stamped_device_headers(device);
    let thread = Uuid::new_v4();
    let message = Uuid::new_v4();
    let body = json!({"mode":"human", "message":"ordinary accepted content", "thread_id":thread,
        "event_id":message, "new_thread":true, "input_chain":Uuid::new_v4(), "input_seq":1});
    let response = client
        .post(&url)
        .headers(headers.clone())
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let ack: serde_json::Value = response.json().await.unwrap();
    assert_eq!(status, 200, "{ack}");
    assert_eq!(ack["event_id"], message.to_string());
    let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_queue WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        pending, 1,
        "the ack owns durable membership before dispatch"
    );
    let recorded: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE id=$1)")
        .bind(message)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !recorded,
        "capacity holds message recording, not acceptance"
    );
    sqlx::query("INSERT INTO thread_summaries (thread_id,title,source,message_count,last_activity,has_response,compose_text,compose_epoch) VALUES ($1,'Synthetic HTTP thread','chat',0,now(),false,'later draft',17)")
        .bind(thread).execute(&pool).await.unwrap();
    let replay = client
        .post(&url)
        .headers(headers.clone())
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<serde_json::Value>().await.unwrap(), ack);
    let mut changed = body.clone();
    changed["message"] = json!("different content under the same identity");
    assert_eq!(
        client
            .post(&url)
            .headers(headers.clone())
            .json(&changed)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let mut stale = body.clone();
    stale["event_id"] = json!(Uuid::new_v4());
    stale["input_seq"] = json!(2);
    stale["compose_epoch"] = json!(16);
    let refused = client
        .post(&url)
        .headers(headers)
        .json(&stale)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 409);
    assert_eq!(
        refused.json::<serde_json::Value>().await.unwrap()["reason"],
        "compose_snapshot_stale"
    );
    let draft: (String, i64) = sqlx::query_as(
        "SELECT compose_text,compose_epoch FROM thread_summaries WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(draft, ("later draft".into(), 17));
    let (legacy_thread, legacy_message): (Uuid, Uuid) = sqlx::query_as(
        "SELECT aggregate_id::uuid,id FROM events WHERE event_type='MessageReceived' AND payload->>'text'='Use the selected context'",
    ).fetch_one(&pool).await.unwrap();
    let legacy = client
        .post(&url)
        .headers(lucidos_api::api::gateway_stamp::test_support::stamped_device_headers(device))
        .json(&json!({"mode":"human", "message":"Use the selected context", "thread_id":legacy_thread, "event_id":legacy_message}))
        .send().await.unwrap();
    assert_eq!(legacy.status(), 200);
    let legacy_ack: serde_json::Value = legacy.json().await.unwrap();
    assert_eq!(legacy_ack["event_id"], legacy_message.to_string());
    assert!(legacy_ack["compose"].is_null());
    let legacy_accepts: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type='OrdinarySubmissionAccepted' AND payload->'data'->>'message_event_id'=$1")
        .bind(legacy_message.to_string()).fetch_one(&pool).await.unwrap();
    assert_eq!(
        legacy_accepts, 0,
        "a pre-receipt message retry creates no new acceptance"
    );
    verify_urgent_question_http(&engine, &client, &url, device).await;
    drop(guard);
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let pending: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM thread_queue WHERE thread_id=$1)")
                    .bind(thread)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            if !pending {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("accepted HTTP input completes through the real executor");
    let content: String = sqlx::query_scalar("SELECT payload->>'text' FROM events WHERE id=$1")
        .bind(message)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(content, "ordinary accepted content");
    server.abort();
}

async fn verify_urgent_question_http(
    engine: &std::sync::Arc<LucidosEngine>,
    client: &reqwest::Client,
    chat_url: &str,
    device: &str,
) {
    use lucidos_engine::engine::thread_events::{AnswerKind, EventChannel};
    let pool = engine.pool();
    let thread = Uuid::new_v4();
    let actor = MessageOrigin::Device {
        device_id: device.into(),
    };
    open_turn(pool, thread, actor.clone()).await;
    let parsed = lucidos_engine::engine::question_parsing::parse_ask_user_question_inputs(&json!({
        "questions": [{ "question":"Synthetic question", "options":[{"label":"Continue"},{"label":"Stop"}] }]
    })).unwrap().remove(0);
    let tool = format!("synthetic-question-{}", Uuid::new_v4());
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::UserQuestionAsked {
                tool_use_id: tool.clone(),
                batch: None,
                cc_session_id: String::new(),
                question: parsed.question,
                options: parsed.options,
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                actor: Some(actor),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();
    let epoch: i64 = sqlx::query_scalar("UPDATE thread_summaries SET compose_text='synthetic answer' WHERE thread_id=$1 RETURNING compose_epoch").bind(thread).fetch_one(pool).await.unwrap();
    let _waiting_turn = engine.input_order.join(thread);
    let mut waiter = engine.question_wait_registry.register(thread, &tool).await;
    let url = format!(
        "{}/threads/{thread}/answer-question",
        chat_url.strip_suffix("/chat/stream").unwrap()
    );
    let id = Uuid::new_v4();
    let mut body = json!({"tool_use_id":tool,"event_id":id,"compose_epoch":epoch + 1,
        "answer":AnswerKind::FreeText {text:"synthetic answer".into(),image_hashes:vec![]}});
    let response = client
        .post(&url)
        .headers(lucidos_api::api::gateway_stamp::test_support::stamped_device_headers(device))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["reason"],
        "compose_snapshot_stale"
    );
    let answers: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(answers, 0);
    body["compose_epoch"] = json!(epoch);
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client
            .post(&url)
            .headers(lucidos_api::api::gateway_stamp::test_support::stamped_device_headers(device))
            .json(&body)
            .send(),
    )
    .await
    .expect("urgent question answer cannot wait for capacity or predecessors")
    .unwrap();
    assert_eq!(response.status(), 200);
    let receipt: serde_json::Value = response.json().await.unwrap();
    assert_eq!(receipt["compose"]["compose_epoch"], epoch + 1);
    let recorded: String = sqlx::query_scalar("SELECT event_type FROM events WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(recorded, "UserQuestionAnswered");
    waiter
        .try_recv()
        .expect("the urgent answer wakes its live question waiter");
    sqlx::query("UPDATE thread_summaries SET compose_text='newer answer draft' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await
        .unwrap();
    let response = client
        .post(&url)
        .headers(lucidos_api::api::gateway_stamp::test_support::stamped_device_headers(device))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    let draft: (String, i64) = sqlx::query_as(
        "SELECT compose_text,compose_epoch FROM thread_summaries WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(draft, ("newer answer draft".into(), epoch + 1));
    lucidos_engine::engine::thread_events::emit_response_canceled(
        &engine.event_bus,
        pool,
        thread,
        lucidos_engine::engine::thread_events::CancelCause::UserStop,
        String::new(),
        vec![],
        None,
        None,
        EventMeta::NONE,
        "Synthetic question teardown",
    )
    .await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        status, "idle",
        "the synthetic asking turn releases its capacity"
    );
}
